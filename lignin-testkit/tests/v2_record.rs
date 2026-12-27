//! Nothing is missing from a record of the new store's spine page.
//!
//! Every workload of the suite is applied to a grove on RocksDB, once under
//! each `GroveVersion`. Each record Merk stored is then read as RocksDB
//! holds it and taken apart by Merk's own decoder. The node is written as a
//! record of a spine page beside the records of its children, a value of
//! more than 128 bytes into a value page and the pages of a long value, and
//! from those pages alone, read by the format's own readers, Merk's record
//! is made again. What must come out as Merk has it:
//!
//! - the bytes of Merk's record, every one of them;
//! - its length, which a fetch is charged, by the record's own lengths and
//!   with no value page read;
//! - the same length in the entry of a value that lies in a value page,
//!   which a range's row is charged with no record read;
//! - the kv hash, made from the key and the value hash;
//! - the value hash, which the record keeps, or which is made from the value
//!   where the record leaves it out;
//! - what a write is charged for the old value: by the lengths alone for a
//!   kind of element whose cost its value does not define, and the two bytes
//!   of the kind say which kinds those are.
//!
//! Merk's record names the keys of the children and a record of the spine
//! page does not: the keys come from the children's own records. A link
//! has two forms, one for a child in the node's own page and one for a
//! child in another page, so every node is written and read with its
//! children beside it, with both in another spine page, and with one on
//! each side of that ([`Lies`]).
//!
//! One node has one record of Merk whatever the grove version, so the
//! length a fetch is charged for it is one length: every record is read
//! by Merk's decoder under each version, and written again it is the same
//! bytes ([`one_record_under_every_version`]).
//!
//! A record leaves the value hash out for the kinds of element whose value
//! hash Merk makes from the value alone, on every version: an item, a sum
//! item and an item with a sum, wrapped or not ([`leaves_the_value_hash_out`],
//! [`OF_THE_VALUE_ALONE`]). The test holds every record of such a kind to
//! it. Other kinds keep the hash, also where it happens to be that of the
//! value: the test prints those. On the grove versions 1 and 2 the workload
//! `conversions` leaves two such records, of a count sum tree and of a
//! provable count sum tree. They are trees, their records keep the hash as
//! every tree's does, and the line the test prints for them names the rule
//! at work and no fault.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    thread,
};

use grovedb::{Element, GroveDb};
use grovedb_merk::{
    ed::Encode,
    element::costs::ElementCostExtensions,
    tree::{
        hash::{kv_digest_to_kv_hash, value_hash},
        kv::{ValueDefinedCostType, KV},
        AggregateData, Link as MerkLink, TreeFeatureType, TreeNode,
    },
};
use grovedb_storage::{RawIterator, Storage, StorageContext};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_format::v2::{
    long::{INDEX_ENTRIES, LONG_ROOM},
    long_index_page, long_page,
    spine::INLINE_VALUE_MAX,
    value::{is_whole, list_level, ENTRY_HEAD, MAX_ENTRY},
    EntryValue, Found, Generation, Heights, HostedMerk, HostedMerks, Hosting, Identity, Image,
    Link, LongIndexPage, LongPage, MerkLen, Node, NodePlace, PageList, PageNumber, Place, Slot,
    SpineBuilder, SpinePage, Value, ValueBuilder, ValueEntry, ValueKind, ValuePage,
};
use lignin_testkit::{
    layout_sim::{simulate, Observer, Run},
    workload::{Features, Workload},
};

const SEED: u64 = 1;

/// Deep nesting recurses once per level inside GroveDB.
const STACK_BYTES: usize = 64 << 20;

type NoValueDefinedCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

type Hash = [u8; 32];

/// The number of the spine page the record under test lies in.
const OWN: u32 = 7;
/// The spine page of the children that do not lie beside their parent.
const CHILDREN: u32 = 8;
/// A page that the children's own links name; it is never read.
const AWAY: u32 = 9;
/// The number of the value page.
const VALUES: u32 = 20;
/// The numbers of the pages of a long value begin behind this.
const LONG: u32 = 100;

fn number(raw: u32) -> PageNumber {
    PageNumber::new(raw).expect("a page number")
}

fn slot(index: usize) -> Slot {
    Slot::new(index).expect("a slot")
}

fn identity(raw: u64) -> Identity {
    Identity::new(raw).expect("an identity")
}

/// Every page of the test lies in file 1 at the index of its number.
fn place_of(number: PageNumber) -> Place {
    Place::new(1, number.get()).expect("a place")
}

/// One link of Merk's record, in the bytes Merk writes each part with.
struct LinkParts {
    key: Vec<u8>,
    hash: Hash,
    heights: [u8; 2],
    aggregate: Vec<u8>,
}

/// What Merk's decoder gives of one stored record.
struct Parts {
    key: Vec<u8>,
    links: [Option<LinkParts>; 2],
    feature: Vec<u8>,
    kv_hash: Hash,
    value_hash: Hash,
    value: Vec<u8>,
    /// What a write is charged for this value when it is replaced.
    old_cost: u32,
    /// The same by the lengths of the key and the value alone.
    cost_by_lengths: u32,
}

fn parts(key: &[u8], record: &[u8], grove_version: &GroveVersion) -> Parts {
    let tree = TreeNode::decode_raw(
        record,
        key.to_vec(),
        None::<NoValueDefinedCost>,
        grove_version,
    )
    .expect("Merk decodes its own record");
    assert_eq!(tree.encoding_length(), record.len());
    let link = |left: bool| {
        tree.link(left).map(|link| {
            // A link is the child's key behind its length, the child's
            // hash, two heights and the aggregate.
            let bytes = link.encode().expect("a stored link encodes");
            let key_len = usize::from(bytes[0]);
            LinkParts {
                key: bytes[1..1 + key_len].to_vec(),
                hash: bytes[1 + key_len..33 + key_len].try_into().expect("a hash"),
                heights: [bytes[33 + key_len], bytes[34 + key_len]],
                aggregate: bytes[35 + key_len..].to_vec(),
            }
        })
    };
    let value = tree.value_as_slice().to_vec();
    let node_type = tree.node_type();
    Parts {
        key: key.to_vec(),
        links: [link(true), link(false)],
        feature: tree.feature_type().encode().expect("a feature encodes"),
        kv_hash: *tree.kv_hash(),
        value_hash: *tree.value_hash(),
        old_cost: Element::specialized_costs_for_key_value(key, &value, node_type, grove_version)
            .expect("an old value has a cost"),
        cost_by_lengths: KV::node_value_byte_cost_size(
            key.len() as u32,
            value.len() as u32,
            node_type,
        ),
        value,
    }
}

/// The node of `parts` as a record of a spine page has it, with its
/// children at `children`.
fn node<'a>(
    parts: &'a Parts,
    identity: Identity,
    children: [Option<NodePlace>; 2],
    keeps_value_hash: bool,
    hosted: &'a [HostedMerk],
) -> Node<'a> {
    let link = |side: usize| {
        parts.links[side].as_ref().map(|link| Link {
            child: children[side].expect("a place for each child"),
            heights: Heights {
                left: link.heights[0],
                right: link.heights[1],
            },
            key_len: link.key.len() as u8,
            hash: &link.hash,
            aggregate: &link.aggregate,
        })
    };
    Node {
        identity,
        key: &parts.key,
        left: link(0),
        right: link(1),
        feature: &parts.feature,
        value_hash: keeps_value_hash.then_some(&parts.value_hash),
        hosting: match HostedMerks::new(hosted) {
            Some(merks) => Hosting::Merks(merks),
            None => Hosting::Nothing,
        },
        value: match parts.value.len() {
            0..=INLINE_VALUE_MAX => Value::Inline(&parts.value),
            len => Value::Outside {
                page: number(VALUES),
                len: len as u32,
                kind: ValueKind([parts.value[0], parts.value[1]]),
            },
        },
    }
}

/// Pages by their numbers.
#[derive(Default)]
struct Pages(BTreeMap<u32, Image>);

impl Pages {
    fn put(&mut self, number: PageNumber, image: Image) {
        assert!(self.0.insert(number.get(), image).is_none());
    }

    fn image(&self, number: PageNumber) -> &Image {
        self.0.get(&number.get()).expect("the page was written")
    }

    /// Writes the value of the node `identity` into the value page: whole,
    /// or as the pages of a long value with their numbers in the entry.
    /// The entry states `merk_len`, the length of Merk's record of the
    /// node.
    fn put_value(&mut self, identity: Identity, merk_len: MerkLen, key: &[u8], value: &[u8]) {
        let mut builder = ValueBuilder::shared(number(VALUES));
        if is_whole(key.len(), value.len()) {
            let entry = ValueEntry {
                identity,
                merk_len,
                key,
                value: EntryValue::Whole(value),
            };
            builder.push(&entry).expect("a whole value fits a page");
        } else {
            let len = value.len() as u32;
            let level = list_level(key.len(), len);
            // The bytes behind the last full page stay in the entry where
            // they fit beside the list.
            let mut tail = value.len() % LONG_ROOM;
            let listed = |tail: usize| {
                let pages = (value.len() - tail).div_ceil(LONG_ROOM);
                match level {
                    0 => pages,
                    1 => pages.div_ceil(INDEX_ENTRIES),
                    _ => pages.div_ceil(INDEX_ENTRIES).div_ceil(INDEX_ENTRIES),
                }
            };
            if ENTRY_HEAD + key.len() + 6 + 4 * listed(tail) + tail > MAX_ENTRY {
                tail = 0;
            }
            let (body, tail) = value.split_at(value.len() - tail);
            let mut next = LONG;
            let mut fresh = || {
                next += 1;
                number(next)
            };
            let mut numbers: Vec<PageNumber> = Vec::new();
            for bytes in body.chunks(LONG_ROOM) {
                let number = fresh();
                self.put(
                    number,
                    long_page(number, bytes, place_of(number)).expect("a long page"),
                );
                numbers.push(number);
            }
            for index_level in 1..=level {
                let mut above = Vec::new();
                for named in numbers.chunks(INDEX_ENTRIES) {
                    let number = fresh();
                    let image = long_index_page(number, index_level, named, place_of(number));
                    self.put(number, image.expect("an index page"));
                    above.push(number);
                }
                numbers = above;
            }
            let list = PageList::encode(&numbers);
            let entry = ValueEntry {
                identity,
                merk_len,
                key,
                value: EntryValue::Long {
                    len,
                    level,
                    list: PageList::new(&list).expect("whole numbers"),
                    tail,
                },
            };
            builder
                .push(&entry)
                .expect("the entry of a long value fits");
        }
        let values = number(VALUES);
        self.put(
            values,
            builder.finish(place_of(values)).expect("a value page"),
        );
    }

    /// The value of the node `identity`, from the value page and the pages
    /// its entry names, and the length of Merk's record that the entry
    /// states.
    fn value(&self, page: PageNumber, identity: Identity) -> (Vec<u8>, MerkLen) {
        let opened = ValuePage::open(self.image(page), page, place_of(page)).expect("a value page");
        opened.check().expect("the value page is in its one form");
        let (_, entry) = (opened.find(identity))
            .expect("the page reads")
            .expect("the value is in its page");
        let value = match entry.value {
            EntryValue::Whole(value) => value.to_vec(),
            EntryValue::Long {
                len,
                level,
                list,
                tail,
            } => {
                let mut numbers: Vec<PageNumber> = list
                    .iter()
                    .map(|number| number.expect("a number"))
                    .collect();
                for index_level in (1..=level).rev() {
                    let mut below = Vec::new();
                    for number in numbers {
                        let image = self.image(number);
                        let index = LongIndexPage::open(image, number, place_of(number))
                            .expect("an index page");
                        index.check().expect("the index page is in its one form");
                        assert_eq!(index.level(), index_level);
                        below.extend(index.pages().iter().map(|number| number.expect("a number")));
                    }
                    numbers = below;
                }
                let mut value = Vec::with_capacity(len as usize);
                for number in numbers {
                    let long = LongPage::open(self.image(number), number, place_of(number))
                        .expect("a long page");
                    long.check().expect("the long page is in its one form");
                    value.extend_from_slice(long.bytes());
                }
                value.extend_from_slice(tail);
                assert_eq!(value.len(), len as usize);
                value
            }
        };
        (value, entry.merk_len)
    }
}

/// Where the record of a child lies: in its parent's page, or in another
/// spine page. The parent's link has another form for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lies {
    Beside,
    Away,
}

impl Lies {
    /// The place of the child on `side` of the node under test.
    fn place(self, side: usize) -> NodePlace {
        match self {
            Self::Beside => NodePlace::new(number(OWN), slot(1 + side)),
            Self::Away => NodePlace::new(number(CHILDREN), slot(3 + side)),
        }
    }
}

/// Writes the node of `parts` as the first record of a spine page, with the
/// record of each child where `lies` says, and its value into a value page
/// where the record does not hold it.
fn store(
    parts: &Parts,
    children: [Option<&Parts>; 2],
    lies: [Lies; 2],
    keeps_value_hash: bool,
    hosted: &[HostedMerk],
) -> Pages {
    let own = number(OWN);
    let mut builder = SpineBuilder::new(own);
    let mut elsewhere = SpineBuilder::new(number(CHILDREN));
    let place = |side: usize| children[side].map(|_| lies[side].place(side));
    let record = node(
        parts,
        identity(1),
        [place(0), place(1)],
        keeps_value_hash,
        hosted,
    );
    builder
        .push(slot(0), &record)
        .expect("a record fits an empty page");
    let mut away_children = 0;
    for (side, child) in children.iter().enumerate() {
        let Some(child) = child else { continue };
        // The child's own children lie in another page, and so does a value
        // it does not hold: nothing of either is read.
        let away = |index: usize| {
            (child.links[index].as_ref()).map(|_| NodePlace::new(number(AWAY), slot(index)))
        };
        let record = node(
            child,
            identity(2 + side as u64),
            [away(0), away(1)],
            true,
            &[],
        );
        let at = lies[side].place(side);
        let page = match lies[side] {
            Lies::Beside => &mut builder,
            Lies::Away => {
                away_children += 1;
                &mut elsewhere
            }
        };
        (page.push(at.slot(), &record)).expect("three records fit a page");
    }
    let mut pages = Pages::default();
    pages.put(own, builder.finish(place_of(own)).expect("a spine page"));
    if away_children > 0 {
        let page = number(CHILDREN);
        let image = elsewhere.finish(place_of(page)).expect("a spine page");
        pages.put(page, image);
    }
    if parts.value.len() > INLINE_VALUE_MAX {
        // The entry states what the record states: the builder of the
        // record makes it from the same lengths.
        let merk_len = MerkLen::of(record.lengths().merk_record_len());
        pages.put_value(identity(1), merk_len, &parts.key, &parts.value);
    }
    pages
}

/// Merk's record of the node in the first slot of the spine page, made
/// again from the pages alone, with its kv hash and its value hash. Each
/// child is found where the node's link says, which is where `lies` put it.
fn remade(pages: &Pages, lies: [Lies; 2]) -> (Vec<u8>, Hash, Hash) {
    let own = number(OWN);
    let page = SpinePage::open(pages.image(own), own, place_of(own)).expect("a spine page");
    page.check().expect("the spine page is in its one form");
    let record = page
        .record(slot(0))
        .expect("a record")
        .expect("in its slot");
    let node = record.node().expect("the node reads");
    let mut merk = Vec::new();
    let places = [record.left_child(), record.right_child()];
    for (side, link) in [node.left, node.right].into_iter().enumerate() {
        let Some(link) = link else {
            assert_eq!(places[side], Ok(None));
            merk.push(0);
            continue;
        };
        // The link names the child's place in the form of where it lies,
        // read whole and as the one field.
        let at = lies[side].place(side);
        assert_eq!(link.child, at, "the {side} link");
        assert_eq!(places[side], Ok(Some(at)));
        // The child's key is in the child's own record, in the node's page
        // or in the page the link names.
        let elsewhere;
        let child_page = match lies[side] {
            Lies::Beside => &page,
            Lies::Away => {
                let number = at.page();
                elsewhere = SpinePage::open(pages.image(number), number, place_of(number))
                    .expect("the children's page");
                elsewhere.check().expect("in its one form");
                &elsewhere
            }
        };
        let child = (child_page.record(at.slot()))
            .expect("the child's record")
            .expect("in its slot");
        let key = child.key().expect("the child's key");
        assert_eq!(key.len(), usize::from(link.key_len));
        // A search from the node towards the child's key ends at the
        // child's record, or leaves the page for its place. (A record that
        // a test made by hand may have its keys in any order.)
        let on_its_side = match side {
            0 => key < node.key,
            _ => key > node.key,
        };
        if on_its_side {
            let found = page.find(slot(0), key).expect("a way");
            match lies[side] {
                Lies::Beside => assert_eq!(found, Found::Here(at.slot())),
                Lies::Away => assert_eq!(found, Found::Elsewhere(at)),
            }
        }
        merk.extend_from_slice(&[1, link.key_len]);
        merk.extend_from_slice(key);
        merk.extend_from_slice(link.hash);
        merk.extend_from_slice(&[link.heights.left, link.heights.right]);
        merk.extend_from_slice(link.aggregate);
    }
    merk.extend_from_slice(node.feature);
    let (value, stated) = match node.value {
        Value::Inline(value) => (value.to_vec(), None),
        Value::Outside { page, len, kind } => {
            let (value, stated) = pages.value(page, node.identity);
            assert_eq!(value.len(), len as usize);
            assert_eq!(kind.0, value[..2]);
            (value, Some(stated))
        }
    };
    let value_hash = match node.value_hash {
        Some(kept) => *kept,
        None => value_hash(&value).unwrap(),
    };
    let kv_hash = kv_digest_to_kv_hash(node.key, &value_hash).unwrap();
    merk.extend_from_slice(&kv_hash);
    merk.extend_from_slice(&value_hash);
    // The length a fetch is charged comes from the record alone, before
    // the value is in hand.
    assert_eq!(
        record.merk_record_len(),
        Ok((merk.len() + value.len()) as u64)
    );
    assert_eq!(
        record.lengths().map(|lengths| lengths.merk_record_len()),
        record.merk_record_len()
    );
    assert_eq!(
        record.merk_record_len_by_arithmetic(),
        record.merk_record_len()
    );
    // The entry of a value that lies outside states the same length, in
    // two bytes: the length itself below 65,535 bytes, and `FF FF` for
    // every length from there on.
    if let Some(stated) = stated {
        let merk_len = (merk.len() + value.len()) as u64;
        assert_eq!(stated, MerkLen::of(merk_len));
        assert_eq!(stated.get(), (merk_len < 65_535).then_some(merk_len));
    }
    merk.extend_from_slice(&value);
    (merk, kv_hash, value_hash)
}

/// Whether a record of `element` leaves the value hash out, where it holds
/// the value: Merk makes the value hash of these kinds from the value
/// alone. A wrapper around one of them changes nothing of it.
///
/// An item, a sum item or an item with a sum that takes backward
/// references is not among them: its value hash is that of its bytes
/// without the list of its referrers.
fn leaves_the_value_hash_out(element: &Element) -> bool {
    matches!(
        element.underlying(),
        Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)
    )
}

/// What the checks counted, by the kind of element.
#[derive(Default)]
struct Tally {
    /// Records that leave the value hash out, and records that keep it.
    by_kind: BTreeMap<String, [u64; 2]>,
    /// Records that keep a value hash which is that of the value alone,
    /// with the first one met of each kind.
    kept_though_of_the_value: BTreeMap<String, (u64, String)>,
    /// The first two bytes of the values whose cost the lengths give, and
    /// of those whose cost the value defines.
    cost_by_lengths: BTreeSet<[u8; 2]>,
    cost_by_value: BTreeSet<[u8; 2]>,
    nodes: u64,
    /// Links that were written and read in the form for another page.
    away_links: u64,
    outside: u64,
    long: u64,
    /// Values outside their records whose entries state `FF FF`: Merk's
    /// record of the node has 65,535 bytes or more.
    by_arithmetic: u64,
    written_out: u64,
    hosts: u64,
    most_hosted: usize,
}

/// Reads `record` by Merk's decoder under every grove version and writes
/// it again: the same bytes, and so the same length, under each.
fn one_record_under_every_version(whence: &str, key: &[u8], record: &[u8]) {
    for (index, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let tree = TreeNode::decode_raw(
            record,
            key.to_vec(),
            None::<NoValueDefinedCost>,
            grove_version,
        )
        .expect("Merk decodes its record under every version");
        let name = || format!("{whence}: the key {key:02x?} under version {}", index + 1);
        assert_eq!(tree.encoding_length(), record.len(), "{}", name());
        assert_eq!(tree.encode(), record, "{}", name());
    }
}

/// Checks one record of Merk against the pages made of it. `children` are
/// Merk's records of its children, `hosted` the roots of the Merks its
/// element hosts.
fn check_record(
    whence: &str,
    key: &[u8],
    record: &[u8],
    children: impl Fn(&[u8]) -> Vec<u8>,
    hosted: &[bool],
    grove_version: &GroveVersion,
    tally: &mut Tally,
) {
    one_record_under_every_version(whence, key, record);
    let node = parts(key, record, grove_version);
    let child = |side: usize| {
        (node.links[side].as_ref())
            .map(|link| parts(&link.key, &children(&link.key), grove_version))
    };
    let children = [child(0), child(1)];
    let element =
        Element::deserialize(&node.value, grove_version).expect("a Merk value is an element");
    let kind = element.type_str().to_string();
    let of_the_value = value_hash(&node.value).unwrap() == node.value_hash;
    let leaves_out = leaves_the_value_hash_out(&element);
    assert!(
        of_the_value || !leaves_out,
        "{whence}: the value hash of {kind} under the key {key:02x?} is not that of its value"
    );
    // A record leaves the value hash out for those kinds, where the value
    // lies in the record.
    let keeps_value_hash = !leaves_out || node.value.len() > INLINE_VALUE_MAX;
    assert!(hosted.len() <= 4, "{kind} hosts {} Merks", hosted.len());
    let hosted: Vec<HostedMerk> = (hosted.iter().enumerate())
        .map(|(index, has_root)| HostedMerk {
            tree_type: index as u8,
            generation: Generation::MIN,
            root: has_root.then(|| NodePlace::new(number(AWAY), slot(10 + index))),
            unlinked: false,
            own_value_pages: false,
        })
        .collect();
    let name = || format!("{kind} under the key {key:02x?}");
    // With the children beside the node, with both in another page, and
    // with one on each side of that: by turns the left one and the right.
    let mixed = match tally.nodes % 2 {
        0 => [Lies::Beside, Lies::Away],
        _ => [Lies::Away, Lies::Beside],
    };
    for lies in [[Lies::Beside; 2], [Lies::Away; 2], mixed] {
        let pages = store(
            &node,
            [children[0].as_ref(), children[1].as_ref()],
            lies,
            keeps_value_hash,
            &hosted,
        );
        let (merk, kv_hash, made_value_hash) = remade(&pages, lies);
        assert_eq!(kv_hash, node.kv_hash, "the kv hash of {}", name());
        assert_eq!(
            made_value_hash,
            node.value_hash,
            "the value hash of {}",
            name()
        );
        assert_eq!(merk, record, "Merk's record of {}, {lies:?}", name());
    }
    tally.away_links += (children.iter().flatten().count() as u64) * 2;
    // What a write is charged for the old value.
    let first_two = [node.value[0], *node.value.get(1).unwrap_or(&0)];
    match Element::value_defined_cost_for_serialized_value(&node.value, grove_version) {
        None => {
            assert_eq!(
                node.old_cost,
                node.cost_by_lengths,
                "the cost of {}",
                name()
            );
            tally.cost_by_lengths.insert(first_two);
        }
        Some(_) => {
            tally.cost_by_value.insert(first_two);
        }
    }
    if of_the_value && !leaves_out {
        let met = (tally.kept_though_of_the_value.entry(kind.clone()))
            .or_insert_with(|| (0, format!("{whence}, the key {key:02x?}")));
        met.0 += 1;
    }
    tally.by_kind.entry(kind).or_default()[usize::from(!leaves_out)] += 1;
    tally.nodes += 1;
    tally.outside += u64::from(node.value.len() > INLINE_VALUE_MAX);
    tally.long += u64::from(!is_whole(key.len(), node.value.len()));
    tally.by_arithmetic += u64::from(node.value.len() > INLINE_VALUE_MAX && record.len() >= 65_535);
    let plain =
        node.feature == [0] && (node.links.iter().flatten()).all(|link| link.aggregate == [0]);
    tally.written_out += u64::from(!plain);
    tally.hosts += u64::from(!hosted.is_empty());
    tally.most_hosted = tally.most_hosted.max(hosted.len());
}

/// Checks every record of every Merk of `db`.
fn check_grove(
    whence: &str,
    db: &GroveDb,
    grove_version: &'static GroveVersion,
    tally: &mut Tally,
) {
    check_grove_where(whence, db, grove_version, tally, &mut |_, _| true);
}

/// Checks the records of the Merks of `db` that `wanted` takes, which is
/// given each record's key and Merk's bytes of it.
fn check_grove_where(
    whence: &str,
    db: &GroveDb,
    grove_version: &'static GroveVersion,
    tally: &mut Tally,
    wanted: &mut dyn FnMut(&[u8], &[u8]) -> bool,
) {
    let transaction = db.start_transaction();
    let mut observer = Observer::new(grove_version);
    observer.observe(db, &transaction);
    observer
        .verify(db, &transaction)
        .expect("the observer read every record");
    let grove = observer.grove();
    for (id, merk) in grove.merks().filter(|(_, merk)| merk.live) {
        let context = db
            .raw_storage()
            .get_transactional_storage_context_by_subtree_prefix(merk.prefix, None, &transaction)
            .unwrap();
        let mut records: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let mut iterator = context.raw_iter();
        iterator.seek_to_first().unwrap();
        while iterator.valid().unwrap() {
            let key = iterator.key().unwrap().expect("a valid key").to_vec();
            let record = iterator.value().unwrap().expect("a valid record").to_vec();
            records.insert(key, record);
            iterator.next().unwrap();
        }
        for (key, record) in &records {
            if !wanted(key, record) {
                continue;
            }
            let node = grove.find(id, key).expect("the observer has the node");
            let hosted: Vec<bool> = (grove.node(node).hosted.iter())
                .map(|hosted| grove.merk(*hosted).root.is_some())
                .collect();
            let children = |key: &[u8]| records.get(key).expect("the child is stored").clone();
            check_record(whence, key, record, children, &hosted, grove_version, tally);
        }
    }
}

fn on_a_big_stack<T: Send>(body: impl FnOnce() -> T + Send) -> T {
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, body)
            .expect("spawn")
            .join()
            .expect("the run ends")
    })
}

/// Applies every workload of the suite under `grove_version`, each to a
/// grove of its own, and checks every record Merk stored.
fn check_version(grove_version: &'static GroveVersion) -> Tally {
    let only = std::env::var("WORKLOAD_ONLY").ok();
    let mut tally = Tally::default();
    for workload in Workload::suite(Features::for_grove_version(grove_version)) {
        let name = workload.name();
        if only.as_deref().is_some_and(|only| only != name) {
            continue;
        }
        on_a_big_stack(|| {
            let dir = tempfile::tempdir().expect("temp dir");
            let db = GroveDb::open(dir.path()).expect("open");
            simulate(
                name,
                &db,
                workload.stream(SEED),
                grove_version,
                &[],
                Run {
                    sample_every: 0,
                    check_every: 0,
                    verify_mirror: false,
                },
                |_, _, _| {},
            );
            let before = tally.nodes;
            check_grove(name, &db, grove_version, &mut tally);
            println!("{name}: {} records", tally.nodes - before);
        });
    }
    tally
}

/// The kinds of element the suite stores whose records leave the value
/// hash out, by the names GroveDB gives them.
const OF_THE_VALUE_ALONE: &[&str] = &[
    "item",
    "item with sum item",
    "non_counted item",
    "non_counted sum item",
    "sum item",
];

#[test]
fn nothing_is_missing_from_a_record_on_any_grove_version() {
    let mut of_the_value: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut otherwise: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (index, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        let tally = check_version(grove_version);
        println!(
            "grove version {}: {} records, {} with features written out, {} with the value \
             outside, {} of them long, {} whose entry states FF FF, {} that host a Merk, at \
             most {} Merks",
            index + 1,
            tally.nodes,
            tally.written_out,
            tally.outside,
            tally.long,
            tally.by_arithmetic,
            tally.hosts,
            tally.most_hosted,
        );
        for (kind, (records, first)) in &tally.kept_though_of_the_value {
            println!(
                "  kept though it is that of the value: {kind}, {records} records; the first in \
                 {first}"
            );
        }
        for (kind, [left_out, kept]) in &tally.by_kind {
            println!("  {kind}: value hash left out of {left_out}, kept in {kept}");
            if *left_out > 0 {
                of_the_value
                    .entry(kind.clone())
                    .or_default()
                    .insert(index + 1);
            }
            if *kept > 0 {
                otherwise.entry(kind.clone()).or_default().insert(index + 1);
            }
        }
        // The two bytes of the kind say whether the lengths give the cost.
        let both: Vec<_> = (tally.cost_by_lengths.intersection(&tally.cost_by_value)).collect();
        assert!(both.is_empty(), "version {}: {both:02x?}", index + 1);
        println!(
            "  cost by the lengths: {:02x?}; by the value: {:02x?}",
            tally.cost_by_lengths, tally.cost_by_value
        );
        assert!(tally.nodes > 1000 && tally.outside > 0 && tally.written_out > 0);
        assert!(tally.away_links > 1000, "{}", tally.away_links);
        assert!(tally.long > 0 && tally.hosts > 0);
    }
    println!("the value hash is left out: {of_the_value:?}");
    println!("the value hash is kept: {otherwise:?}");
    // A kind is of one sort or the other, and of the same on every version.
    for (kind, versions) in &of_the_value {
        assert!(!otherwise.contains_key(kind), "{kind} is of both sorts");
        assert_eq!(versions.len(), GROVE_VERSIONS.len(), "{kind}");
    }
    let found: Vec<&str> = of_the_value.keys().map(String::as_str).collect();
    assert_eq!(found, OF_THE_VALUE_ALONE);
}

/// What a run over a grove that is kept on disk counted.
struct Kept {
    /// The grove's root hash, in hexadecimal.
    root_hash: String,
    /// The records of the grove.
    records: u64,
    /// Those of them whose value lies outside the record.
    outside: u64,
    /// Of each value that was checked: its length, and the length of
    /// Merk's record of its node.
    found: Vec<(usize, usize)>,
    /// What the checks of those values counted.
    tally: Tally,
}

impl Kept {
    /// How many of the checked values have `low` bytes or more and less
    /// than `high`, and how many of those have an entry that states
    /// `FF FF`: Merk's record of the node has 65,535 bytes or more.
    fn within(&self, low: usize, high: usize) -> (usize, usize) {
        let of = || (self.found.iter()).filter(|(value, _)| (low..high).contains(value));
        (
            of().count(),
            of().filter(|(_, record)| *record >= 65_535).count(),
        )
    }
}

/// Opens the grove on RocksDB in `dir` and checks each record of it whose
/// value lies outside the record and has `from` bytes or more, as every
/// record of the suite is checked: the value is written into a value page
/// and the pages of a long value, read back, and held to Merk's own bytes
/// of the record, the value and the length of Merk's record that its
/// entry states. A value that lies in its record has no entry and is not
/// taken, whatever `from` is.
///
/// The grove's root hash is taken and printed before anything is counted,
/// and held to `root` where one is given: the hash in hexadecimal, or its
/// first and its last digits with `..` between them.
fn check_kept_grove(dir: &Path, from: usize, root: Option<&str>) -> Kept {
    let grove_version = GROVE_VERSIONS.last().expect("a grove version");
    let db = GroveDb::open(dir).expect("the grove opens");
    let root_hash = db.root_hash(None, grove_version).unwrap();
    let root_hash: String = (root_hash.expect("the root hash").iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!("the root hash of the grove: {root_hash}");
    if let Some(expected) = root {
        let (first, last) = expected.split_once("..").unwrap_or((expected, ""));
        assert!(
            root_hash.starts_with(first) && root_hash.ends_with(last),
            "the grove is not the one with the root hash {expected}"
        );
    }
    let mut tally = Tally::default();
    let mut found: Vec<(usize, usize)> = Vec::new();
    let (mut records, mut outside) = (0u64, 0u64);
    check_grove_where(
        "the kept grove",
        &db,
        grove_version,
        &mut tally,
        &mut |key, record| {
            let value_len = parts(key, record, grove_version).value.len();
            records += 1;
            if value_len <= INLINE_VALUE_MAX {
                return false;
            }
            outside += 1;
            if value_len < from {
                return false;
            }
            found.push((value_len, record.len()));
            true
        },
    );
    // Each value that was taken was checked, lies outside its record, and
    // its entry states `FF FF` exactly where the record has 65,535 bytes
    // or more. A record is its value and 66 bytes at the least.
    let by_arithmetic = found.iter().filter(|(_, record)| *record >= 65_535).count();
    assert_eq!(tally.nodes, found.len() as u64);
    assert_eq!(tally.outside, found.len() as u64);
    assert_eq!(tally.by_arithmetic, by_arithmetic as u64);
    assert!(found.iter().all(|(value, record)| record - value >= 66));
    Kept {
        root_hash,
        records,
        outside,
        found,
        tally,
    }
}

/// The long values of a grove that is kept on disk: each record whose
/// value lies outside it and has `LIGNIN_V2_RECORD_FROM` bytes or more
/// (4,096 where it is not set) is checked by [`check_kept_grove`].
///
/// `LIGNIN_V2_RECORD_GROVE` is the directory of a grove on RocksDB. It is
/// opened as GroveDB opens it, which writes to it: give it a copy. The
/// grove's root hash is held to `LIGNIN_V2_RECORD_ROOT` where that is set.
#[test]
#[ignore = "reads a copy of a grove on RocksDB, named in LIGNIN_V2_RECORD_GROVE"]
fn the_long_values_of_a_kept_grove_state_the_length_of_merks_record() {
    let dir = std::env::var("LIGNIN_V2_RECORD_GROVE").expect("the directory of a grove");
    let from: usize = match std::env::var("LIGNIN_V2_RECORD_FROM") {
        Ok(from) => from.parse().expect("a number of bytes"),
        Err(_) => 4096,
    };
    let root = std::env::var("LIGNIN_V2_RECORD_ROOT").ok();
    on_a_big_stack(|| {
        let kept = check_kept_grove(Path::new(&dir), from, root.as_deref());
        println!(
            "{} records, {} with the value outside",
            kept.records, kept.outside
        );
        for (name, low, high) in [
            ("less than 4 KiB", 0, 4 << 10),
            ("4 KiB to 16 KiB", 4 << 10, 16 << 10),
            ("16 KiB to 64 KiB", 16 << 10, 64 << 10),
            ("64 KiB or more", 64 << 10, usize::MAX),
        ] {
            let (values, by_arithmetic) = kept.within(low, high);
            println!("values of {name}: {values}, {by_arithmetic} of them state FF FF");
        }
        println!("of them longer than a page's entry: {}", kept.tally.long);
        let (values, by_arithmetic) = kept.within(0, usize::MAX);
        let shortest = kept.found.iter().min().expect("a value of that length");
        let longest = kept.found.iter().max().expect("a value of that length");
        println!(
            "values outside their records of {from} bytes or more: {values}, each written, \
             read back and held to Merk's bytes in three layouts; {by_arithmetic} state FF FF; \
             the shortest has {} bytes in a record of {}, the longest {} in a record of {}",
            shortest.0, shortest.1, longest.0, longest.1
        );
    });
}

/// The run over a kept grove, on the grove that the workload of large
/// values leaves in a directory: from whatever length it starts, it takes
/// the values that lie outside their records and no other, and it holds
/// the grove to a root hash it is given.
#[test]
fn the_run_over_a_kept_grove_takes_the_values_outside_their_records() {
    let grove_version = GROVE_VERSIONS.last().expect("a grove version");
    let dir = tempfile::tempdir().expect("temp dir");
    on_a_big_stack(|| {
        let workload = (Workload::suite(Features::for_grove_version(grove_version)).into_iter())
            .find(|workload| workload.name() == "large-values")
            .expect("the workload of large values");
        {
            let db = GroveDb::open(dir.path()).expect("open");
            simulate(
                workload.name(),
                &db,
                workload.stream(SEED),
                grove_version,
                &[],
                Run {
                    sample_every: 0,
                    check_every: 0,
                    verify_mirror: false,
                },
                |_, _, _| {},
            );
        }
        // From no length at all: every value outside its record, and none
        // of those that lie in their records.
        let all = check_kept_grove(dir.path(), 0, None);
        println!(
            "{} records, {} with the value outside, {} of them long, {} state FF FF",
            all.records, all.outside, all.tally.long, all.tally.by_arithmetic
        );
        assert!(all.records > all.outside, "no value lies in its record");
        assert_eq!(all.found.len() as u64, all.outside);
        assert!(all.found.iter().all(|(value, _)| *value > INLINE_VALUE_MAX));
        // The grove holds values that are whole in a page, long values, and
        // records on both sides of what two bytes state.
        assert!(all.tally.long > 0 && all.outside > all.tally.long);
        assert!(all.tally.by_arithmetic > 0 && all.tally.long > all.tally.by_arithmetic);
        let (values, by_arithmetic) = all.within(0, usize::MAX);
        assert_eq!(
            (values as u64, by_arithmetic as u64),
            (all.outside, all.tally.by_arithmetic)
        );
        // From a page on, under the root hash of the first run, whole and
        // by its first and last digits: the same values, less the shorter.
        let ends = format!("{}..{}", &all.root_hash[..8], &all.root_hash[60..]);
        for root in [all.root_hash.as_str(), ends.as_str()] {
            let long = check_kept_grove(dir.path(), 4096, Some(root));
            assert_eq!((long.records, long.outside), (all.records, all.outside));
            let expected: Vec<_> = (all.found.iter().copied())
                .filter(|(value, _)| *value >= 4096)
                .collect();
            assert_eq!(long.found, expected);
            assert!(!long.found.is_empty() && long.found.len() < all.found.len());
            assert_eq!(long.tally.long, long.found.len() as u64);
        }
    });
}

/// A record of Merk with `feature` and two links with `aggregates`, as
/// Merk's own encoders write it.
fn merk_record(
    feature: TreeFeatureType,
    aggregates: [AggregateData; 2],
    child_keys: [&[u8]; 2],
    value: &[u8],
    key: &[u8],
) -> Vec<u8> {
    let mut record = Vec::new();
    for (aggregate_data, child_key) in aggregates.into_iter().zip(child_keys) {
        let link = MerkLink::Reference {
            hash: [0x5A; 32],
            child_heights: (2, 1),
            key: child_key.to_vec(),
            aggregate_data,
        };
        record.push(1);
        link.encode_into(&mut record).expect("a link encodes");
    }
    feature.encode_into(&mut record).expect("a feature encodes");
    let value_hash = value_hash(value).unwrap();
    record.extend_from_slice(&kv_digest_to_kv_hash(key, &value_hash).unwrap());
    record.extend_from_slice(&value_hash);
    record.extend_from_slice(value);
    record
}

#[test]
fn the_length_of_merks_record_holds_at_each_border_of_a_varint() {
    // The borders of a varint of one to ten bytes, for a count and, with
    // its sign folded in, for a sum.
    let mut counts = vec![0u64, 1, u64::MAX];
    let mut sums = vec![0i64, 1, -1, i64::MAX, i64::MIN];
    for bits in (7..64).step_by(7) {
        counts.extend([(1 << bits) - 1, 1 << bits]);
        let border = 1i64 << (bits - 1);
        sums.extend([border - 1, border, -border, -border - 1]);
    }
    let big_sums = [0i128, 1, -1, i128::MAX, i128::MIN, 1 << 64];
    let mut cases: Vec<(TreeFeatureType, AggregateData)> = Vec::new();
    for &count in &counts {
        cases.push((
            TreeFeatureType::CountedMerkNode(count),
            AggregateData::Count(count),
        ));
        cases.push((
            TreeFeatureType::ProvableCountedMerkNode(count),
            AggregateData::ProvableCount(count),
        ));
        for &sum in &sums {
            cases.push((
                TreeFeatureType::CountedSummedMerkNode(count, sum),
                AggregateData::CountAndSum(count, sum),
            ));
        }
    }
    for &sum in &sums {
        cases.push((
            TreeFeatureType::SummedMerkNode(sum),
            AggregateData::Sum(sum),
        ));
    }
    for &sum in &big_sums {
        cases.push((
            TreeFeatureType::BigSummedMerkNode(sum),
            AggregateData::BigSum(sum),
        ));
    }
    cases.push((
        TreeFeatureType::BasicMerkNode,
        AggregateData::NoAggregateData,
    ));
    let grove_version = GroveVersion::latest();
    let mut tally = Tally::default();
    let mut lengths = BTreeSet::new();
    let leaf = |key: &[u8]| {
        merk_record(
            TreeFeatureType::BasicMerkNode,
            [AggregateData::NoAggregateData; 2],
            [b"x", b"y"],
            b"\x00\x00\x00",
            key,
        )
    };
    for (feature, aggregate) in &cases {
        // The aggregate on one side only, on the other, and on both: each
        // length stands in the record by itself.
        for aggregates in [
            [*aggregate, AggregateData::NoAggregateData],
            [AggregateData::NoAggregateData, *aggregate],
            [*aggregate, *aggregate],
        ] {
            let element = Element::new_item(vec![7; 40]);
            let value = element.serialize(grove_version).expect("an item");
            let record = merk_record(
                *feature,
                aggregates,
                [b"left", b"right key"],
                &value,
                b"key",
            );
            lengths.insert(record.len());
            check_record(
                "a made record",
                b"key",
                &record,
                leaf,
                &[],
                grove_version,
                &mut tally,
            );
        }
    }
    assert_eq!(tally.nodes, 3 * cases.len() as u64);
    assert!(lengths.len() > 20, "{lengths:?}");
}
