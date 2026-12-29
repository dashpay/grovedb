//! The lower half of the reader on the pages of the new store.
//!
//! The pages are those of one state of the store's table
//! ([`lignin_store::v2::Pages`]): every read is of one state. A node is
//! named by the place of its record, a page number and a slot, which a
//! link and a host's record hold, and is read in its page: no node is
//! built.
//!
//! - **One pin a page.** The page of the last record stays pinned, and a
//!   descent by key goes through the records of a page in that page
//!   (`v2-spine-page.md`, R10) and asks the store for a page only where
//!   the way leaves it. A walk of keys holds a page for as long as it is
//!   in it or below it.
//! - **One parse a record.** A record that is handed out holds a pin of
//!   its page and what the upper half asks of every record: where its key
//!   lies, the places of its children, the length of Merk's record of the
//!   node and where its value is. What a proof or an aggregate asks beside
//!   that is read from the record when it is asked for.
//! - **The rows of a range from the value pages.** Where every value of a
//!   Merk lies in value pages of the Merk's own, a walk of its values
//!   reads the way to its first row in the spine and then the entries of
//!   those pages, one behind the other: an entry holds the key, the value
//!   and the length of Merk's record of its node. No record of a row is
//!   read, but where an entry does not hold the length. A range that is
//!   read in passes goes on in the value page where the pass before
//!   ended.
//!
//! A Merk is reached from the root Merk, whose root the entry of its
//! namespace names (`v2-flat-page.md`, 8.1), and a Merk that an element
//! hosts from the record of its host (`v2-spine-page.md`, 2.5).
//!
//! What it leaves to Merk's path ([`Stop::Passed`]): a grove with no root
//! Merk, a tree that keeps flat records, a namespace under a path that no
//! element hosts a Merk at, a miss by key or a range in a Merk that holds
//! a record which no node links, and a cursor that left the keys of its
//! Merk.

use std::{cmp::Ordering, ops::Deref, sync::OnceLock};

use ed::Decode;
use grovedb_storage::prefix::build_prefix;
use integer_encoding::VarInt;
use lignin_format::v2::{
    flat::{self, FlatBranch, FlatLeaf},
    long::{LongIndexPage, LongPage, PageList},
    page::PageKind,
    rows::{Column, NamespaceEntry},
    spine::{Found, Hosting, SpinePage, SpineRecord, Value, DEEPEST, SHORT_FEATURE},
    value::{EntryValue, ValuePage},
    Epoch, Generation, Identity, Image, NodePlace, PageNumber, Slot,
};
use lignin_store::v2::{Error as StoreError, Pages};
use lignin_tree::{
    flat_rows::FlatRows,
    fringe::{self, Fringe},
};

use super::{
    super::refused,
    hosts::{Root, Walk},
    pages::{FLAT_RECORDS, NOT_HOSTED, NO_BASE, UNLINKED},
    seam::{
        Answer, Hangs, HashOf, Hosts, Hung, Lower, Named, Names, Record, Row, Scan, Span, Stop,
        Visit,
    },
    too_deep, walked,
};
use crate::{
    merk::defaults::ROOT_KEY_KEY,
    tree::{
        hash::{kv_digest_to_kv_hash, value_hash},
        AggregateData,
    },
    CryptoHash, Error, Link, TreeFeatureType, TreeType,
};

/// The prefix of the Merk that no element hosts.
const BASE: [u8; 32] = [0; 32];

/// What a record says that keeps its value, in a Merk whose host says
/// that every value lies in value pages of the Merk's own.
const IN_ITS_RECORD: &str =
    "a value lies in its record in a Merk whose values all lie in value pages of its own";

fn unread(error: impl std::fmt::Display) -> Stop {
    Stop::Failed(refused(&error.to_string()))
}

fn fault(error: impl std::fmt::Display) -> Error {
    refused(&error.to_string())
}

/// The name of a Merk on the pages of the new store: the place of its
/// root, and what its host's record or the entry of its namespace says of
/// it.
#[derive(Debug, Clone, Copy)]
pub struct SpineMerk {
    root: Option<NodePlace>,
    /// The Merk holds a record that no node links.
    unlinked: bool,
    /// Every value of the Merk lies in value pages of the Merk's own.
    own_value_pages: bool,
}

impl SpineMerk {
    /// Whether the rows of a walk of the Merk's values are read from
    /// value pages of the Merk's own: its host, or the entry of its
    /// namespace, says that every value of the Merk lies in such pages
    /// (`v2-spine-page.md`, 2.5).
    pub fn rows_from_value_pages(&self) -> bool {
        self.own_value_pages
    }
}

/// A walk of the keys of a Merk on the pages of the new store.
#[derive(Debug, Clone)]
pub struct SpineKeys {
    root: Option<NodePlace>,
    /// Every value of the Merk lies in value pages of the Merk's own: its
    /// rows are read from those pages.
    own_value_pages: bool,
    /// Where the last pass of the walk ended, in such a Merk.
    left_at: Option<LeftAt>,
}

/// The place of a walk of the keys of a Merk whose rows are read from its
/// value pages: the last row that a pass showed, the value page that the
/// row's entry lies in and its position there, and the state of the table
/// that the page was read of.
///
/// It is good for the walk it was left by and for that state. A pass goes
/// on at it only where its span begins at the row's key, the pages are of
/// that state still, and the entry at the position is the row's: where
/// the page is another image now, the place is dropped and the pass
/// begins with the read by key.
#[derive(Debug, Clone)]
struct LeftAt {
    key: Vec<u8>,
    page: PageNumber,
    position: usize,
    epoch: Epoch,
}

/// Where the value of a record is.
#[derive(Debug, Clone, Copy)]
enum Kept {
    /// In the record: where it begins in the image, and its length.
    Here { at: u16, len: u16 },
    /// In a value page, under the identity of the node.
    Outside {
        page: PageNumber,
        len: u32,
        identity: Identity,
    },
}

/// The record of a node on the pages of the new store: a pin of its page,
/// its slot, and what one reading of the record gave.
#[derive(Debug, Clone)]
pub struct SpineNode<Pin> {
    pin: Pin,
    slot: Slot,
    /// Where the key begins in the image.
    key_at: u16,
    key_len: u8,
    left: Option<NodePlace>,
    right: Option<NodePlace>,
    /// The length of Merk's record of the node.
    merk_len: u32,
    value: Kept,
}

/// The length of Merk's record of the node of `record`: what a read of
/// the node, and of a row of a range, is charged by. Every length that
/// this lower half answers is this one, read here.
fn merk_len_of(record: &SpineRecord<'_>) -> Result<u32, Error> {
    let len = record.merk_record_len().map_err(fault)?;
    u32::try_from(len).map_err(|_| refused("Merk's record of a node is longer than four gigabytes"))
}

/// The kv hash of a node as Merk makes it (`kv_digest_to_kv_hash`): the
/// hash of the length of the key as a varint, the key and the hash of the
/// value. The three are put together and hashed in one call, since a
/// record keeps no kv hash and a proof asks for one of every node on its
/// way.
fn kv_hash(key: &[u8], value_hash: &CryptoHash) -> CryptoHash {
    // The key of a record is 255 bytes long at most, and so its length
    // is two bytes at most.
    let mut bytes = [0; 2 + 255 + 32];
    let head = key.len().encode_var(&mut bytes);
    let key_end = head + key.len();
    let Some(hashed) = bytes.get_mut(..key_end + value_hash.len()) else {
        return kv_digest_to_kv_hash(key, value_hash).unwrap();
    };
    hashed[head..key_end].copy_from_slice(key);
    hashed[key_end..].copy_from_slice(value_hash);
    *blake3::hash(hashed).as_bytes()
}

/// Where `part`, a part of `image`, begins in it.
fn offset_in(image: &Image, part: &[u8]) -> Result<u16, Error> {
    let at = (part.as_ptr() as usize).wrapping_sub(image.as_ptr() as usize);
    match at.checked_add(part.len()) {
        Some(end) if end <= image.len() => Ok(at as u16),
        _ => Err(refused("a field of a record lies outside its page")),
    }
}

impl<Pin: Deref<Target = Image> + Clone> SpineNode<Pin> {
    /// The record `record` in `slot` of the page that `pin` holds.
    fn read(pin: &Pin, record: &SpineRecord<'_>, slot: Slot) -> Result<Self, Error> {
        let key = record.key().map_err(fault)?;
        let children = [
            record.left_child().map_err(fault)?,
            record.right_child().map_err(fault)?,
        ];
        Self::with(pin, record, slot, key, children)
    }

    /// [`Self::read`] of a record whose key and whose children's places
    /// were read of it: `key` and `children`, the left one first.
    fn with(
        pin: &Pin,
        record: &SpineRecord<'_>,
        slot: Slot,
        key: &[u8],
        children: [Option<NodePlace>; 2],
    ) -> Result<Self, Error> {
        let value = match record.value().map_err(fault)? {
            Value::Inline(value) => Kept::Here {
                at: offset_in(pin, value)?,
                len: value.len() as u16,
            },
            Value::Outside { page, len, .. } => Kept::Outside {
                page,
                len,
                identity: record.identity().map_err(fault)?,
            },
        };
        let merk_len = merk_len_of(record)?;
        let [left, right] = children;
        Ok(Self {
            slot,
            key_at: offset_in(pin, key)?,
            key_len: key.len() as u8,
            left,
            right,
            merk_len,
            value,
            pin: pin.clone(),
        })
    }

    /// The record in its page, for a field that was not kept.
    fn record(&self) -> Result<SpineRecord<'_>, Error> {
        let page = SpinePage::from_opened(&self.pin).map_err(fault)?;
        (page.record(self.slot).map_err(fault)?)
            .ok_or_else(|| refused("a record left its pinned page"))
    }
}

/// The aggregate that Merk's link holds in `bytes`, read by Merk's own
/// reader of a link.
fn aggregate_of(bytes: &[u8]) -> Result<AggregateData, Error> {
    if bytes == SHORT_FEATURE {
        return Ok(AggregateData::NoAggregateData);
    }
    // A link of Merk with a key of no bytes, a hash and heights of zeros,
    // and these bytes behind them.
    let mut link = [0; 35 + 255];
    let aggregate = (link[35..].get_mut(..bytes.len()))
        .ok_or_else(|| refused("an aggregate of more than 255 bytes"))?;
    aggregate.copy_from_slice(bytes);
    let link = Link::decode(&link[..35 + bytes.len()]).map_err(fault)?;
    Ok(link.aggregate_data())
}

impl<Pin: Deref<Target = Image> + Clone> Record for SpineNode<Pin> {
    type Link = NodePlace;

    fn key(&self) -> &[u8] {
        let at = usize::from(self.key_at);
        &self.pin[at..at + usize::from(self.key_len)]
    }

    fn value_len(&self) -> u32 {
        match self.value {
            Kept::Here { len, .. } => u32::from(len),
            Kept::Outside { len, .. } => len,
        }
    }

    fn record_len(&self) -> Result<usize, Error> {
        Ok(self.merk_len as usize)
    }

    fn feature(&self) -> Result<TreeFeatureType, Error> {
        let feature = self.record()?.feature().map_err(fault)?;
        if feature == SHORT_FEATURE {
            return Ok(TreeFeatureType::BasicMerkNode);
        }
        TreeFeatureType::decode(feature).map_err(fault)
    }

    fn is_plain(&self) -> bool {
        (self.record())
            .and_then(|record| record.feature().map_err(fault))
            .is_ok_and(|feature| feature == SHORT_FEATURE)
    }

    fn child(&self, left: bool) -> Option<NodePlace> {
        match left {
            true => self.left,
            false => self.right,
        }
    }

    fn has_child(&self, left: bool) -> bool {
        self.child(left).is_some()
    }

    fn child_aggregate(&self, left: bool) -> Result<Option<AggregateData>, Error> {
        if self.child(left).is_none() {
            return Ok(None);
        }
        let record = self.record()?;
        let link = match left {
            true => record.left(),
            false => record.right(),
        };
        let link = link.map_err(fault)?;
        link.map(|link| aggregate_of(link.aggregate)).transpose()
    }
}

/// What a lower half read of the root Merk of one state: the entry of
/// its namespace with its generation, and its root key. A lower half that
/// is made on the same state with it ([`Spine::on`]) reads neither again.
/// The fringe of the state is kept here too, where a lower half made one
/// in memory, and the Merks of the state by their prefixes, where a
/// lower half was asked for one by its prefix. All of it is let go with
/// this.
#[derive(Debug)]
pub struct SpineBase {
    entry: OnceLock<Option<(Generation, NamespaceEntry)>>,
    root_key: OnceLock<Option<Vec<u8>>>,
    fringe: OnceLock<Fringe>,
    /// How many prefixes an end of that fringe keeps.
    fringe_length: usize,
    merks: OnceLock<walked::ByPrefix<SpineMerk>>,
}

impl SpineBase {
    /// What is kept of a state whose fringe in memory, where a lower
    /// half makes one, keeps `length` prefixes at each end of a line:
    /// the length is its maker's to say. A state that keeps the rows of
    /// a fringe is answered from those, whatever their count.
    pub fn with_a_fringe_of(length: usize) -> Self {
        Self {
            entry: OnceLock::new(),
            root_key: OnceLock::new(),
            fringe: OnceLock::new(),
            fringe_length: length,
            merks: OnceLock::new(),
        }
    }
}

/// The lower half of the reader on the pages of one state of the new
/// store.
pub struct Spine<'v, P: Pages> {
    pages: &'v P,
    /// The root of the flat tree of that state, where it has one.
    flat_root: Option<PageNumber>,
    /// The page of the last record that was read by its place or by its
    /// key, with its number.
    page: Option<(PageNumber, P::Pin<'v>)>,
    /// The value page of the last value that was read outside its record.
    value_page: Option<(PageNumber, P::Pin<'v>)>,
    /// The last value that was longer than a page, put together.
    long: Vec<u8>,
    /// The Merk that no element hosts, once it was looked for: its
    /// generation and the entry of its namespace.
    base: Option<Option<(Generation, NamespaceEntry)>>,
    /// What is kept of that Merk for every lower half on this state.
    kept: Option<&'v SpineBase>,
}

impl<P: Pages> std::fmt::Debug for Spine<'_, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spine").finish_non_exhaustive()
    }
}

impl<'v, P: Pages> Spine<'v, P>
where
    P::Pin<'v>: Clone,
{
    /// The lower half on `pages`, one state of the store's table, whose
    /// flat tree has the root `flat_root`.
    pub fn new(pages: &'v P, flat_root: Option<PageNumber>) -> Self {
        Self {
            pages,
            flat_root,
            page: None,
            value_page: None,
            long: Vec::new(),
            base: None,
            kept: None,
        }
    }

    /// [`Self::new`], with what the lower halves on this state keep of
    /// its root Merk: `kept` is of this state and of no other.
    pub fn on(pages: &'v P, flat_root: Option<PageNumber>, kept: &'v SpineBase) -> Self {
        Self {
            kept: Some(kept),
            ..Self::new(pages, flat_root)
        }
    }

    /// Appends to `out` the bytes of the long pages that `list` names: the
    /// pages themselves at the level 0, and above it the index pages that
    /// list them (`v2-value-page.md`, section 5).
    fn gather(pages: &P, list: &PageList<'_>, level: u8, out: &mut Vec<u8>) -> Result<(), Stop> {
        for number in list.iter() {
            let pin = pages.page(number.map_err(unread)?).map_err(unread)?;
            if level == 0 {
                out.extend_from_slice(LongPage::from_opened(&pin).map_err(unread)?.bytes());
                continue;
            }
            let index = LongIndexPage::from_opened(&pin).map_err(unread)?;
            if index.level() != level {
                return Err(unread("an index page of a long value is of another level"));
            }
            Self::gather(pages, &index.pages(), level - 1, out)?;
        }
        Ok(())
    }

    /// The value of an entry, into `out` where it is longer than a page.
    fn whole<'r>(pages: &P, value: EntryValue<'r>, out: &'r mut Vec<u8>) -> Result<&'r [u8], Stop> {
        let (len, level, list, tail) = match value {
            EntryValue::Whole(value) => return Ok(value),
            EntryValue::Long {
                len,
                level,
                list,
                tail,
            } => (len, level, list, tail),
        };
        out.clear();
        Self::gather(pages, &list, level, out)?;
        out.extend_from_slice(tail);
        match out.len() == len as usize {
            true => Ok(out),
            false => Err(unread(
                "a long value has another length than its entry says",
            )),
        }
    }

    /// Makes `number` the page that is kept pinned, where it is not.
    fn turn_to(&mut self, number: PageNumber) -> Result<(), Stop> {
        if !matches!(&self.page, Some((kept, _)) if *kept == number) {
            self.page = Some((number, self.pages.page(number).map_err(unread)?));
        }
        Ok(())
    }

    /// A pin of the page `number`, which is the page that is kept from
    /// then on: the store is asked only where another page was kept.
    fn pin_of(&mut self, number: PageNumber) -> Result<P::Pin<'v>, Stop> {
        self.turn_to(number)?;
        match &self.page {
            Some((_, pin)) => Ok(pin.clone()),
            None => Err(unread("no page is kept")),
        }
    }

    /// The record at `place`.
    fn node(&mut self, place: NodePlace) -> Result<SpineNode<P::Pin<'v>>, Stop> {
        self.turn_to(place.page())?;
        let Some((_, pin)) = &self.page else {
            return Err(unread("no page is kept"));
        };
        let page = SpinePage::from_opened(pin).map_err(unread)?;
        let record = (page.record(place.slot()).map_err(unread)?)
            .ok_or_else(|| unread("a link names a slot that holds no record"))?;
        Ok(SpineNode::read(pin, &record, place.slot())?)
    }

    /// The first row of the flat tree whose key is not below `key`: its
    /// key and its value.
    fn row_from(&self, key: &[u8]) -> Result<Option<(Vec<u8>, Vec<u8>)>, Stop> {
        let Some(mut number) = self.flat_root else {
            return Ok(None);
        };
        let mut key = key;
        // The page whose rows follow those of the page the way goes down
        // to: the child behind the one taken, at the lowest branch that
        // has one, with that branch's level.
        let mut behind = None;
        // The level of the branch that named the page the way is at. A
        // branch lies below the one that names it, so a way ends.
        let mut above = None;
        loop {
            let pin = self.pages.page(number).map_err(unread)?;
            match PageKind::from_code(pin[0]).map_err(unread)? {
                PageKind::FlatBranch => {
                    let branch = FlatBranch::from_opened(&pin).map_err(unread)?;
                    let level = branch.level();
                    if above.is_some_and(|above| level >= above) {
                        return Err(unread(
                            "a branch of the flat tree is not below the branch that names it",
                        ));
                    }
                    above = Some(level);
                    let index = branch.child_index(key).map_err(unread)?;
                    if let Some(next) = branch.child(index + 1).map_err(unread)? {
                        behind = Some((next, level));
                    }
                    number = (branch.child(index).map_err(unread)?)
                        .ok_or_else(|| unread("a branch of the flat tree names no child"))?;
                }
                PageKind::FlatLeaf => {
                    let leaf = FlatLeaf::from_opened(&pin).map_err(unread)?;
                    let (Ok(at) | Err(at)) = leaf.search(key).map_err(unread)?;
                    match (leaf.entry(at).map_err(unread)?, behind.take()) {
                        (Some(entry), _) => {
                            let mut long = Vec::new();
                            let value = Self::whole(self.pages, entry.value, &mut long)?;
                            let row = [leaf.prefix(), entry.suffix].concat();
                            return Ok(Some((row, value.to_vec())));
                        }
                        // Every row of the page behind is above the key:
                        // its first row is the one.
                        (None, Some((next, level))) => {
                            number = next;
                            above = Some(level);
                            key = &[];
                        }
                        (None, None) => return Ok(None),
                    }
                }
                _ => return Err(unread("a page of the flat tree is of another kind")),
            }
        }
    }

    /// The entry of the namespace under `prefix`, with its generation,
    /// where the namespaces have one.
    fn namespace(&self, prefix: &[u8; 32]) -> Result<Option<(Generation, NamespaceEntry)>, Stop> {
        // The rows of a prefix are behind the key that ends with it.
        let mut head = [0; 33];
        head[0] = Column::Namespaces.code();
        head[1..].copy_from_slice(prefix);
        let Some((key, value)) = self.row_from(&head)? else {
            return Ok(None);
        };
        match flat::split_name(&key) {
            Some((column, found, generation, _)) if column == head[0] && found == prefix => {
                let entry = NamespaceEntry::read(&value).map_err(unread)?;
                Ok(Some((generation, entry)))
            }
            _ => Ok(None),
        }
    }

    /// The Merk that no element hosts: its generation and the entry of
    /// its namespace.
    fn base_entry(&mut self) -> Result<(Generation, NamespaceEntry), Stop> {
        let base = match (self.base, self.kept.and_then(|kept| kept.entry.get())) {
            (Some(base), _) => base,
            (None, Some(kept)) => *self.base.insert(*kept),
            (None, None) => {
                let read = self.namespace(&BASE)?;
                if let Some(kept) = self.kept {
                    // Another lower half on the state may have read it
                    // meanwhile: the same entry.
                    let _ = kept.entry.set(read);
                }
                *self.base.insert(read)
            }
        };
        base.ok_or(Stop::Passed(NO_BASE))
    }

    /// The record of the node under `key` among the nodes from `root`
    /// down, where one of them has the key.
    fn under(
        &mut self,
        root: Option<NodePlace>,
        key: &[u8],
    ) -> Result<Option<SpineNode<P::Pin<'v>>>, Stop> {
        let mut at = root;
        // A way passes a record in every page it comes to, so it comes
        // to no more pages than a Merk is deep.
        let mut pages = 0;
        while let Some(place) = at {
            pages += 1;
            if pages > DEEPEST {
                return Err(too_deep());
            }
            self.turn_to(place.page())?;
            let Some((_, pin)) = &self.page else {
                return Err(unread("no page is kept"));
            };
            let page = SpinePage::from_opened(pin).map_err(unread)?;
            match page.find(place.slot(), key).map_err(unread)? {
                Found::Here(slot) => {
                    let record = (page.record(slot).map_err(unread)?)
                        .ok_or_else(|| unread("a search ended at a slot that holds no record"))?;
                    return Ok(Some(SpineNode::read(pin, &record, slot)?));
                }
                Found::Elsewhere(next) => at = Some(next),
                Found::Nowhere(_) => at = None,
            }
        }
        Ok(None)
    }

    /// The record of the first node in the order of `span` among the
    /// nodes from `root` down whose keys are at the start of the span or
    /// behind it in that order, or behind it alone with `past`. With no
    /// start it is the first node in that order.
    fn first_of(
        &mut self,
        root: NodePlace,
        span: &Span<'_>,
        past: bool,
    ) -> Result<Option<SpineNode<P::Pin<'v>>>, Stop> {
        let mut at = Some(root);
        let mut first = None;
        // As in a descent by key, a way comes to no more pages than a
        // Merk is deep.
        let mut pages = 0;
        'pages: while let Some(mut place) = at.take() {
            pages += 1;
            if pages > DEEPEST {
                return Err(too_deep());
            }
            self.turn_to(place.page())?;
            let Some((_, pin)) = &self.page else {
                return Err(unread("no page is kept"));
            };
            let page = SpinePage::from_opened(pin).map_err(unread)?;
            // A way that passes more records than the page has slots goes
            // round.
            for _ in 0..=page.slots() {
                let record = (page.record(place.slot()).map_err(unread)?)
                    .ok_or_else(|| unread("a link names a slot that holds no record"))?;
                let own = match span.from {
                    Some(from) => record.key().map_err(unread)?.cmp(from),
                    // With no start every key is behind it.
                    None if span.ascending => Ordering::Greater,
                    None => Ordering::Less,
                };
                let within = match own {
                    Ordering::Equal => !past,
                    _ => (own == Ordering::Greater) == span.ascending,
                };
                if within {
                    first = Some(place);
                    if own == Ordering::Equal {
                        break 'pages;
                    }
                }
                // From a node within, the first is that node or one
                // before it in the walk's order; from any other, one
                // behind it.
                let child = match within == span.ascending {
                    true => record.left_child(),
                    false => record.right_child(),
                };
                match child.map_err(unread)? {
                    None => break 'pages,
                    Some(child) if child.page() != page.number() => {
                        at = Some(child);
                        continue 'pages;
                    }
                    Some(child) => place = child,
                }
            }
            return Err(unread("the links of a spine page go round"));
        }
        first.map(|place| self.node(place)).transpose()
    }

    /// A pin of the value page `number`, which is the value page that is
    /// kept from then on.
    fn value_pin(&mut self, number: PageNumber) -> Result<P::Pin<'v>, Stop> {
        if !matches!(&self.value_page, Some((kept, _)) if *kept == number) {
            self.value_page = Some((number, self.pages.page(number).map_err(unread)?));
        }
        match &self.value_page {
            Some((_, pin)) => Ok(pin.clone()),
            None => Err(unread("no value page is kept")),
        }
    }

    /// The number of the page before `page` among the value pages of the
    /// Merk whose root is at `root`, or `None` where `page` is the first
    /// of them (`v2-value-page.md`, V5). The page that `page` names as the
    /// one before is taken where its next page is `page`. Where it is not,
    /// its next page is asked the same, which is the page before after one
    /// split. Where neither holds, the page before is the one that holds
    /// the value of the last node before the first key of `page`, which
    /// is found through the spine.
    fn page_before(
        &mut self,
        root: NodePlace,
        page: &ValuePage<'_>,
    ) -> Result<Option<PageNumber>, Stop> {
        let own = page.number();
        let mut hint = page.before();
        for _ in 0..2 {
            let Some(number) = hint.filter(|number| *number != own) else {
                break;
            };
            match self.pages.page(number) {
                Ok(pin) if matches!(PageKind::from_code(pin[0]), Ok(PageKind::ValueOwn)) => {
                    let hinted = ValuePage::from_opened(&pin).map_err(unread)?;
                    if hinted.is_before(own) {
                        // The walk goes on in it: it is the value page
                        // that is kept.
                        self.value_page = Some((number, pin));
                        return Ok(Some(number));
                    }
                    hint = hinted.next();
                }
                // The number was given to a page of another kind, or the
                // state has no page of it.
                Ok(_) | Err(StoreError::NoPage { .. }) => break,
                Err(error) => return Err(unread(error)),
            }
        }
        let first = (page.entry(0).map_err(unread)?)
            .ok_or_else(|| unread("a value page holds no entry"))?;
        let back = Span {
            from: Some(first.key),
            to: None,
            ascending: false,
        };
        match self.first_of(root, &back, true)? {
            None => Ok(None),
            Some(node) => match node.value {
                Kept::Outside { page, .. } => Ok(Some(page)),
                Kept::Here { .. } => Err(unread(IN_ITS_RECORD)),
            },
        }
    }

    /// Shows `visit` the rows of `span` of the Merk whose root is at
    /// `root` and whose values all lie in value pages of its own
    /// (`v2-spine-page.md`, 2.5), from those pages, and answers whether
    /// the walk went through. An entry of such a page holds the key, the
    /// value and the length of Merk's record of its node, and the entries
    /// of a page and the pages one behind the other are in the order of
    /// the keys (`v2-value-page.md`, V2, V4, V12, R13).
    ///
    /// The walk relies on V4, as a read by key relies on the links of
    /// the records: a value page does not say which Merk it is of, so no
    /// entry is held to its node but that of the first row and one whose
    /// length the record gives.
    ///
    /// The spine is read for the way to the first row, whose record names
    /// the page of its value; for the record of a node whose entry does
    /// not hold the length (`FF FF`); and, in a descending walk, where the
    /// hint at the page before does not hold ([`Self::page_before`]).
    ///
    /// `left_at` is the place of the walk ([`LeftAt`]). A pass whose span
    /// begins at the key of the place goes on there and reads no way
    /// through the spine. Every other pass begins with the read by key.
    /// A pass that the visit ends at a row with a value leaves the place
    /// of that row, and any other pass leaves none.
    fn rows_of_value_pages(
        &mut self,
        root: NodePlace,
        span: &Span<'_>,
        left_at: &mut Option<LeftAt>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        let epoch = self.pages.epoch();
        let before = left_at.take();
        let mut at = None;
        if let (Some(left), Some(from)) = (&before, span.from)
            && left.epoch == epoch
            && left.key == from
            && let Ok(pin) = self.value_pin(left.page)
        {
            let kept = (ValuePage::from_opened(&pin).ok())
                .filter(|page| page.is_own())
                .and_then(|page| page.entry(left.position).ok().flatten());
            if kept.is_some_and(|entry| entry.key == from) {
                at = Some((left.page, left.position));
            }
        }
        let (mut number, mut position) = match at {
            Some(at) => at,
            None => {
                let Some(first) = self.first_of(root, span, false)? else {
                    return Ok(true);
                };
                let (number, identity) = match first.value {
                    Kept::Outside { page, identity, .. } => (page, identity),
                    Kept::Here { .. } => return Err(unread(IN_ITS_RECORD)),
                };
                drop(first);
                let pin = self.value_pin(number)?;
                let page = ValuePage::from_opened(&pin).map_err(unread)?;
                match page.find(identity).map_err(unread)? {
                    Some((position, _)) => (number, position),
                    None => {
                        return Err(unread(
                            "a value page holds no value of the node that names it",
                        ))
                    }
                }
            }
        };
        // The key of the place, in the buffer of the place before.
        let mut key = before.map(|left| left.key).unwrap_or_default();
        // The key of the last row of the page that the walk left, and
        // whether the walk enters the next page at its last entry.
        let mut crossed = Vec::new();
        let (mut entered, mut from_the_end) = (false, false);
        loop {
            let pin = self.value_pin(number)?;
            let page = ValuePage::from_opened(&pin).map_err(unread)?;
            if !page.is_own() {
                return Err(unread(
                    "a value of a Merk whose values lie in pages of its own lies in a shared page",
                ));
            }
            let count = page.count();
            if from_the_end {
                position = count.saturating_sub(1);
            }
            loop {
                let entry = (page.entry(position).map_err(unread)?)
                    .ok_or_else(|| unread("a value page holds no entry at a position it has"))?;
                // The pages of a Merk follow each other in the order of
                // its keys: one that does not is no page of this walk.
                if entered {
                    let behind = match span.ascending {
                        true => entry.key > crossed.as_slice(),
                        false => entry.key < crossed.as_slice(),
                    };
                    if !behind {
                        return Err(unread(
                            "the value pages of a Merk are not in the order of its keys",
                        ));
                    }
                    entered = false;
                }
                if span.is_past(entry.key) {
                    visit(Row {
                        key: entry.key,
                        value: None,
                        record_len: 0,
                    })?;
                    return Ok(false);
                }
                let record_len = match entry.merk_len.get() {
                    Some(len) => len as usize,
                    // The entry says that the record holds the length.
                    None => match self.under(Some(root), entry.key)? {
                        Some(node) => node.merk_len as usize,
                        None => return Err(unread(
                            "a value page holds a value under a key that its Merk has no node of",
                        )),
                    },
                };
                let value = Self::whole(self.pages, entry.value, &mut self.long)?;
                let row = Row {
                    key: entry.key,
                    value: Some(value),
                    record_len,
                };
                if !visit(row)? {
                    key.clear();
                    key.extend_from_slice(entry.key);
                    *left_at = Some(LeftAt {
                        key,
                        page: number,
                        position,
                        epoch,
                    });
                    return Ok(false);
                }
                position = match span.ascending {
                    true if position + 1 < count => position + 1,
                    false if position > 0 => position - 1,
                    _ => {
                        crossed.clear();
                        crossed.extend_from_slice(entry.key);
                        break;
                    }
                };
            }
            let other = match span.ascending {
                true => page.next(),
                false => self.page_before(root, &page)?,
            };
            match other {
                Some(other) => {
                    number = other;
                    position = 0;
                    (entered, from_the_end) = (true, !span.ascending);
                }
                None => return Ok(true),
            }
        }
    }

    /// The value of `node`.
    fn value_of<'r>(&'r mut self, node: &'r SpineNode<P::Pin<'v>>) -> Result<&'r [u8], Stop> {
        let (number, len, identity) = match node.value {
            Kept::Here { at, len } => {
                let at = usize::from(at);
                return Ok(&node.pin[at..at + usize::from(len)]);
            }
            Kept::Outside {
                page,
                len,
                identity,
            } => (page, len, identity),
        };
        if !matches!(&self.value_page, Some((kept, _)) if *kept == number) {
            self.value_page = Some((number, self.pages.page(number).map_err(unread)?));
        }
        let Some((_, pin)) = &self.value_page else {
            return Err(unread("no value page is kept"));
        };
        let page = ValuePage::from_opened(pin).map_err(unread)?;
        let (_, entry) = (page.find(identity).map_err(unread)?)
            .ok_or_else(|| unread("a value page holds no value of the node that names it"))?;
        let value = Self::whole(self.pages, entry.value, &mut self.long)?;
        match value.len() == len as usize {
            true => Ok(value),
            false => Err(unread("a value has another length than its record says")),
        }
    }

    /// Shows `visit` the node in `slot` of `page`, which `pin` holds, and
    /// the nodes below it that are at or after `from` in the order of
    /// `span`, and answers whether the walk goes on. The node is the
    /// `depth`th record on its way from the root of its Merk, the root's
    /// being the first: a way of more records than a Merk is deep fails
    /// the read.
    #[allow(clippy::too_many_arguments)]
    fn visit_from(
        &mut self,
        pin: &P::Pin<'v>,
        page: &SpinePage<'_>,
        slot: Slot,
        depth: usize,
        from: Option<&[u8]>,
        span: &Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        if depth > DEEPEST {
            return Err(too_deep());
        }
        let record = (page.record(slot).map_err(unread)?)
            .ok_or_else(|| unread("a link names a slot that holds no record"))?;
        let key = record.key().map_err(unread)?;
        let (left, right) = (
            record.left_child().map_err(unread)?,
            record.right_child().map_err(unread)?,
        );
        // The side the walk comes from, and the side it goes on to.
        let (before, after) = match span.ascending {
            true => (left, right),
            false => (right, left),
        };
        let own = key.cmp(from.unwrap_or_default());
        let within = from.is_none()
            || own == Ordering::Equal
            || (own == Ordering::Greater) == span.ascending;
        if within {
            // Every key before this one in the walk's order may be before
            // `from`, and none is where this key is `from`.
            let exact = from.is_some() && own == Ordering::Equal;
            if let (false, Some(child)) = (exact, before)
                && !self.visit_child(pin, page, child, depth + 1, from, span, visit)?
            {
                return Ok(false);
            }
            if span.is_past(key) {
                visit(Row {
                    key,
                    value: None,
                    record_len: 0,
                })?;
                return Ok(false);
            }
            let node = SpineNode::with(pin, &record, slot, key, [left, right])?;
            let record_len = node.merk_len as usize;
            let row = Row {
                key,
                value: Some(self.value_of(&node)?),
                record_len,
            };
            if !visit(row)? {
                return Ok(false);
            }
        }
        match after {
            // Every key after a node within the walk is within it.
            Some(child) => {
                let from = if within { None } else { from };
                self.visit_child(pin, page, child, depth + 1, from, span, visit)
            }
            None => Ok(true),
        }
    }

    /// [`Self::visit_from`] of the child at `child` of a record of `page`,
    /// the `depth`th record on its way: in that page where the child lies
    /// in it, and in the child's own page, held for as long as the walk
    /// is in it or below it, otherwise.
    #[allow(clippy::too_many_arguments)]
    fn visit_child(
        &mut self,
        pin: &P::Pin<'v>,
        page: &SpinePage<'_>,
        child: NodePlace,
        depth: usize,
        from: Option<&[u8]>,
        span: &Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        if child.page() == page.number() {
            return self.visit_from(pin, page, child.slot(), depth, from, span, visit);
        }
        let pin = self.pin_of(child.page())?;
        let page = SpinePage::from_opened(&pin).map_err(unread)?;
        self.visit_from(&pin, &page, child.slot(), depth, from, span, visit)
    }
}

impl<'v, P: Pages> Lower for Spine<'v, P>
where
    P::Pin<'v>: Clone,
{
    type Keys = SpineKeys;
    type Link = NodePlace;
    type Merk = SpineMerk;
    type Record = SpineNode<P::Pin<'v>>;

    fn reads_one_state(&self) -> bool {
        true
    }

    fn base(&mut self) -> Result<SpineMerk, Stop> {
        let (_, entry) = self.base_entry()?;
        if TreeType::try_from(entry.tree_type).is_ok_and(|kind| kind.uses_non_merk_data_storage()) {
            return Err(Stop::Passed(FLAT_RECORDS));
        }
        Ok(SpineMerk {
            root: entry.unhosted.and_then(|merk| merk.root),
            unlinked: entry.unlinked,
            own_value_pages: entry.unhosted.is_some_and(|merk| merk.own_value_pages),
        })
    }

    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        let (generation, _) = self.base_entry()?;
        if let Some(kept) = self.kept.and_then(|kept| kept.root_key.get()) {
            return Ok(kept.clone());
        }
        let mut key = flat::name_head(Column::Roots.code(), &BASE, generation).to_vec();
        key.extend_from_slice(ROOT_KEY_KEY);
        let read = (self.row_from(&key)?)
            .filter(|(found, _)| *found == key)
            .map(|(_, value)| value);
        if let Some(kept) = self.kept {
            let _ = kept.root_key.set(read.clone());
        }
        Ok(read)
    }

    fn none_at<S: AsRef<[u8]>>(&mut self, path: &[S]) -> Result<(), Stop> {
        match self.namespace(&build_prefix(path.into()).value)? {
            Some(_) => Err(Stop::Passed(NOT_HOSTED)),
            None => Ok(()),
        }
    }

    fn hosted<S: AsRef<[u8]>>(
        &mut self,
        host: &Self::Record,
        position: usize,
        _path: &[S],
    ) -> Result<SpineMerk, Stop> {
        let hosted = match host.record()?.hosting().map_err(unread)? {
            Hosting::Merks(merks) => merks.get(position),
            Hosting::Nothing | Hosting::Under => None,
        };
        Ok(SpineMerk {
            root: hosted.and_then(|merk| merk.root),
            unlinked: hosted.is_some_and(|merk| merk.unlinked),
            own_value_pages: hosted.is_some_and(|merk| merk.own_value_pages),
        })
    }

    fn root(&mut self, merk: &SpineMerk) -> Result<Option<NodePlace>, Stop> {
        Ok(merk.root)
    }

    fn record(
        &mut self,
        _merk: &SpineMerk,
        link: &NodePlace,
    ) -> Result<Answer<Self::Record>, Stop> {
        self.node(*link).map(Answer::Record)
    }

    fn find<S: AsRef<[u8]>>(
        &mut self,
        merk: &SpineMerk,
        _path: &[S],
        key: &[u8],
    ) -> Result<Option<Self::Record>, Stop> {
        if let Some(record) = self.under(merk.root, key)? {
            return Ok(Some(record));
        }
        // A read by key shows a record that no node links where the tree
        // has no node under the key.
        match merk.unlinked {
            true => Err(Stop::Passed(UNLINKED)),
            false => Ok(None),
        }
    }

    fn hash(
        &mut self,
        _merk: &SpineMerk,
        record: &Self::Record,
        of: HashOf,
    ) -> Result<CryptoHash, Stop> {
        let read = record.record()?;
        let value_hash_of = |read: &SpineRecord<'_>| -> Result<CryptoHash, Stop> {
            match read.value_hash().map_err(unread)? {
                Some(hash) => Ok(*hash),
                // A hash that is not kept is the one Merk makes of the
                // value, which lies in the record.
                None => match read.value().map_err(unread)? {
                    Value::Inline(value) => Ok(value_hash(value).unwrap()),
                    Value::Outside { .. } => Err(unread(
                        "a record keeps neither its value nor the hash of it",
                    )),
                },
            }
        };
        match of {
            HashOf::Value => value_hash_of(&read),
            HashOf::KeyValue => Ok(kv_hash(record.key(), &value_hash_of(&read)?)),
            HashOf::Child { left } => {
                let link = match left {
                    true => read.left(),
                    false => read.right(),
                };
                (link.map_err(unread)?)
                    .map(|link| *link.hash)
                    .ok_or_else(|| unread("the hash of a child that a node does not have"))
            }
        }
    }

    fn value<'r>(
        &'r mut self,
        _merk: &SpineMerk,
        record: &'r Self::Record,
    ) -> Result<&'r [u8], Stop> {
        self.value_of(record)
    }

    fn keys<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&SpineMerk>,
        path: &[S],
    ) -> Result<SpineKeys, Stop> {
        match merk {
            // A cursor shows the records of the Merk that no node links
            // among the nodes.
            Some(merk) if merk.unlinked => return Err(Stop::Passed(UNLINKED)),
            Some(_) => {}
            // And the records of a namespace that no element hosts.
            None => self.none_at(path)?,
        }
        Ok(SpineKeys {
            root: merk.and_then(|merk| merk.root),
            own_value_pages: merk.is_some_and(|merk| merk.own_value_pages),
            left_at: None,
        })
    }

    fn values(
        &mut self,
        keys: &mut SpineKeys,
        span: Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        let Some(root) = keys.root else {
            return Ok(true);
        };
        if keys.own_value_pages {
            return self.rows_of_value_pages(root, &span, &mut keys.left_at, visit);
        }
        let pin = self.pin_of(root.page())?;
        let page = SpinePage::from_opened(&pin).map_err(unread)?;
        self.visit_from(&pin, &page, root.slot(), 1, span.from, &span, visit)
    }

    fn beside(
        &mut self,
        _keys: &mut SpineKeys,
        back: bool,
        limit: usize,
        own: &mut dyn FnMut() -> Result<[u8; 32], Stop>,
        names: &mut dyn Names,
    ) -> Result<usize, Stop> {
        // The keys of a Merk lie on the data line.
        let own = own()?;
        self.beyond(Column::Data, &own, back, limit, names)
    }
}

impl<'v, P: Pages> Spine<'v, P>
where
    P::Pin<'v>: Clone,
{
    /// How many records the line of the column `line` holds in the
    /// subtrees behind the one under `prefix`, in the order of their
    /// prefixes, or with `back` in those before it, counted up to `limit`
    /// (`v2-reader.md`, Q16).
    ///
    /// The marks of flat drops beyond the prefix are counted, each one
    /// record, and the prefixes of the fringe beyond it: from the rows
    /// of the state where it keeps a fringe, and otherwise from one that
    /// a walk makes in memory, which [`SpineBase`] keeps. Where
    /// those do not answer ([`fringe::Beyond::answer`]) the records
    /// themselves are counted.
    pub fn beyond(
        &mut self,
        line: Column,
        prefix: &[u8; 32],
        back: bool,
        limit: usize,
        names: &mut dyn Names,
    ) -> Result<usize, Stop> {
        let mut rows = FlatRows::new(self.pages, self.flat_root);
        let marks = fringe::marks_beyond(&mut rows, line, prefix, back, limit).map_err(unread)?;
        if marks >= limit {
            return Ok(limit);
        }
        let kept = fringe::beyond_in_rows(&mut rows, line, prefix, back, limit).map_err(unread)?;
        let beyond = match kept {
            Some(beyond) => Some(beyond),
            None => self
                .in_memory(names, |fringe| fringe.beyond(line, prefix, back, limit))?
                .map(|beyond| beyond.ok_or_else(|| unread(fringe::NO_LINE)))
                .transpose()?,
        };
        match beyond.map(|beyond| beyond.answer(marks, limit)) {
            Some(fringe::Answer::Count(count)) => Ok(count),
            // The rows do not say, or there is no fringe to ask: a state
            // that keeps none, read by a lower half that shares nothing.
            Some(fringe::Answer::Records) | None => {
                self.records_beyond(line, prefix, back, limit, marks, names)
            }
        }
    }

    /// The Merk of the subtree under `prefix` in the state of this lower
    /// half, for whoever has the prefix and no path
    /// (`docs/lignindb/v2-reader.md`, Q38).
    ///
    /// A Merk that no element hosts is named by the entry of its
    /// namespace: one read by key. Any other is found among the Merks of
    /// the state by their prefixes ([`walked::by_prefix`]), which a walk
    /// over every host of the state makes at the first such question.
    /// They are kept with what the lower halves of the state share and
    /// are let go with it. A lower half that shares nothing makes them
    /// for the one question.
    pub fn by_prefix(
        &mut self,
        prefix: &[u8; 32],
        names: &mut dyn Names,
    ) -> Result<Option<Hung<SpineMerk>>, Stop> {
        if let Some(hung) = self.entry(prefix)?.and_then(|named| named.unhosted) {
            return Ok(Some(hung));
        }
        let Some(kept) = self.kept else {
            return Ok(walked::by_prefix(self, names)?.get(prefix).cloned());
        };
        if kept.merks.get().is_none() {
            // Another lower half on the state may have made them
            // meanwhile: the same Merks.
            let _ = kept.merks.set(walked::by_prefix(self, names)?);
        }
        let merks = kept.merks.get();
        Ok(merks.and_then(|merks| merks.get(prefix)).cloned())
    }

    /// Asks the fringe of the state in memory, which a walk makes where
    /// there is none yet. It is kept with what the lower halves of the
    /// state share, and `None` is answered where nothing is shared: such
    /// a lower half keeps no fringe.
    fn in_memory<T>(
        &mut self,
        names: &mut dyn Names,
        ask: impl FnOnce(&Fringe) -> T,
    ) -> Result<Option<T>, Stop> {
        let Some(kept) = self.kept else {
            return Ok(None);
        };
        if kept.fringe.get().is_none() {
            // Another lower half on the state may have made it meanwhile:
            // the same fringe.
            let _ = (kept.fringe).set(walked::fringe(self, names, kept.fringe_length)?);
        }
        Ok(kept.fringe.get().map(ask))
    }

    /// How many nodes `merk` has, counted up to `most`.
    fn nodes_of(&mut self, merk: &SpineMerk, most: usize) -> Result<usize, Stop> {
        let (mut count, mut behind) = (0, None::<Vec<u8>>);
        while count < most {
            let (scan, read) = self.next_host(merk, behind.as_deref(), most - count)?;
            count += read;
            behind = Some(match scan {
                Scan::End => break,
                Scan::Paused(key) => key,
                Scan::Host(host) => host.key().to_vec(),
            });
        }
        Ok(count)
    }

    /// The count of [`Self::beyond`] by the records themselves, of which
    /// `marks` marks are counted already: the flat records of every
    /// namespace beyond the prefix under the generation that its entry
    /// names, the nodes of each Merk there that no element hosts, and on
    /// the data line the nodes of each Merk there that a walk over the
    /// hosts comes to. It ends where the limit is reached.
    fn records_beyond(
        &mut self,
        line: Column,
        prefix: &[u8; 32],
        back: bool,
        limit: usize,
        marks: usize,
        names: &mut dyn Names,
    ) -> Result<usize, Stop> {
        let Some(at) = Column::RECORDS.iter().position(|column| *column == line) else {
            return Err(unread(fringe::NO_LINE));
        };
        let beyond = |other: &[u8; 32]| match back {
            true => other < prefix,
            false => other > prefix,
        };
        let mut count = marks;
        // The entries, from behind the prefix on, or with `back` up to
        // it.
        let mut behind = (!back).then_some(*prefix);
        loop {
            let (mut flat, mut merks, mut past) = (Vec::new(), Vec::new(), false);
            let last = self.entries(behind.as_ref(), walked::PIECE, &mut |named| {
                if !beyond(&named.prefix) {
                    past = true;
                    return Ok(false);
                }
                if named.lines[at] {
                    flat.push((named.prefix, named.generation));
                }
                if let (Column::Data, Some(hung)) = (line, named.unhosted)
                    && hung.has_node
                {
                    merks.push(hung.merk);
                }
                Ok(true)
            })?;
            for (prefix, generation) in flat {
                let generation = Generation::new(generation)
                    .ok_or_else(|| unread("an entry states a generation that is none"))?;
                let head = flat::name_head(line.code(), &prefix, generation);
                let mut rows = FlatRows::new(self.pages, self.flat_root);
                count += (rows.count_under(&head, limit - count)).map_err(unread)?;
                if count >= limit {
                    return Ok(limit);
                }
            }
            for merk in merks {
                count += self.nodes_of(&merk, limit - count)?;
                if count >= limit {
                    return Ok(limit);
                }
            }
            match last {
                Some(last) if !past => behind = Some(last),
                _ => break,
            }
        }
        if line != Column::Data {
            return Ok(count);
        }
        let Some(root) = Root::base(self)? else {
            return Ok(count);
        };
        let mut walk = Walk::new(root);
        loop {
            let mut found = Vec::new();
            let ended = walk.piece(self, names, walked::PIECE, &mut |shown| {
                // A Merk under an element that is no tree has an entry,
                // and was counted by it.
                if !shown.under && shown.hung.has_node && beyond(&shown.prefix) {
                    found.push(shown.hung.merk);
                }
                Ok(())
            })?;
            for merk in found {
                count += self.nodes_of(&merk, limit - count)?;
                if count >= limit {
                    return Ok(limit);
                }
            }
            if ended {
                return Ok(count);
            }
        }
    }
}

/// What the entry `entry` of the namespace under `prefix` says, in the
/// terms of the seam.
fn named(prefix: &[u8; 32], generation: Generation, entry: &NamespaceEntry) -> Named<SpineMerk> {
    let unhosted = entry.unhosted.map(|unhosted| Hung {
        merk: SpineMerk {
            root: unhosted.root,
            unlinked: entry.unlinked,
            own_value_pages: unhosted.own_value_pages,
        },
        generation: generation.get(),
        tree_type: entry.tree_type,
        has_node: unhosted.root.is_some(),
        unlinked: entry.unlinked,
    });
    Named {
        prefix: *prefix,
        generation: generation.get(),
        lines: Column::RECORDS.map(|column| entry.columns.has(column)),
        unlinked: entry.unlinked,
        unhosted,
    }
}

/// A record on the way of a search for hosts ([`Hosts::next_host`]) that
/// waits while the records on its left are passed.
struct Waits {
    /// Which of the pages of the way holds it.
    page: usize,
    slot: Slot,
    /// It is the `depth`th record on its way from the root of its Merk.
    depth: usize,
    /// Where its key begins in the image, and how long the key is.
    key_at: u16,
    key_len: u8,
    right: Option<NodePlace>,
    /// Whether something hangs from it.
    hosts: bool,
}

impl<'v, P: Pages> Hosts for Spine<'v, P>
where
    P::Pin<'v>: Clone,
{
    fn hangs(&mut self, host: &Self::Record) -> Result<Hangs<SpineMerk>, Stop> {
        Ok(match host.record()?.hosting().map_err(unread)? {
            Hosting::Nothing => Hangs::Nothing,
            Hosting::Under => Hangs::Under,
            Hosting::Merks(merks) => {
                let hung = merks.iter().map(|merk| Hung {
                    merk: SpineMerk {
                        root: merk.root,
                        unlinked: merk.unlinked,
                        own_value_pages: merk.own_value_pages,
                    },
                    generation: merk.generation.get(),
                    tree_type: merk.tree_type,
                    has_node: merk.root.is_some(),
                    unlinked: merk.unlinked,
                });
                Hangs::Merks(hung.collect())
            }
        })
    }

    fn next_host(
        &mut self,
        merk: &SpineMerk,
        behind: Option<&[u8]>,
        most: usize,
    ) -> Result<(Scan<Self::Record>, usize), Stop> {
        let most = most.max(1);
        let (mut read, mut behind) = (0, behind);
        // The pages of the records that wait, in the order the way came
        // to them, each pinned once, and the records. The search calls
        // itself for no record: its way is here and not on the stack.
        let mut pages: Vec<(PageNumber, P::Pin<'v>)> = Vec::new();
        let mut way: Vec<Waits> = Vec::new();
        // The record to go down from, and how deep it is.
        let mut down = merk.root.map(|root| (root, 1));
        loop {
            while let Some((place, depth)) = down.take() {
                if depth > DEEPEST {
                    return Err(too_deep());
                }
                if pages
                    .last()
                    .is_none_or(|(number, _)| *number != place.page())
                {
                    pages.push((place.page(), self.pin_of(place.page())?));
                }
                let at = pages.len() - 1;
                let pin = &pages[at].1;
                let page = SpinePage::from_opened(pin).map_err(unread)?;
                let record = (page.record(place.slot()).map_err(unread)?)
                    .ok_or_else(|| unread("a link names a slot that holds no record"))?;
                let key = record.key().map_err(unread)?;
                let right = record.right_child().map_err(unread)?;
                if behind.is_some_and(|behind| key <= behind) {
                    // Every key on the left of a key that is not behind
                    // `behind` is not behind it either.
                    down = right.map(|right| (right, depth + 1));
                    continue;
                }
                let left = record.left_child().map_err(unread)?;
                way.push(Waits {
                    page: at,
                    slot: place.slot(),
                    depth,
                    key_at: offset_in(pin, key)?,
                    key_len: key.len() as u8,
                    right,
                    hosts: !matches!(record.hosting().map_err(unread)?, Hosting::Nothing),
                });
                down = left.map(|left| (left, depth + 1));
            }
            let Some(waits) = way.pop() else {
                return Ok((Scan::End, read));
            };
            // The pages below the record are passed, and every key from
            // here on is behind `behind`.
            pages.truncate(waits.page + 1);
            behind = None;
            read += 1;
            let pin = &pages[waits.page].1;
            if waits.hosts {
                let page = SpinePage::from_opened(pin).map_err(unread)?;
                let record = (page.record(waits.slot).map_err(unread)?)
                    .ok_or_else(|| unread("a record left its pinned page"))?;
                let host = SpineNode::read(pin, &record, waits.slot)?;
                return Ok((Scan::Host(host), read));
            }
            if read == most {
                let key = &pin[usize::from(waits.key_at)..][..usize::from(waits.key_len)];
                return Ok((Scan::Paused(key.to_vec()), read));
            }
            down = waits.right.map(|right| (right, waits.depth + 1));
        }
    }

    fn entry(&mut self, prefix: &[u8; 32]) -> Result<Option<Named<SpineMerk>>, Stop> {
        let entry = self.namespace(prefix)?;
        Ok(entry.map(|(generation, entry)| named(prefix, generation, &entry)))
    }

    fn entries(
        &mut self,
        behind: Option<&[u8; 32]>,
        most: usize,
        visit: &mut dyn FnMut(Named<SpineMerk>) -> Result<bool, Stop>,
    ) -> Result<Option<[u8; 32]>, Stop> {
        let mut rows = FlatRows::new(self.pages, self.flat_root);
        let mut from = vec![Column::Namespaces.code()];
        from.extend_from_slice(behind.map_or(&[][..], |behind| &behind[..]));
        let mut on = rows.seek(&from).map_err(unread)?;
        // The rows of `behind` itself, one for each generation under it,
        // are passed.
        while on && behind.is_some() && rows.key().is_some_and(|key| key.starts_with(&from)) {
            on = rows.step().map_err(unread)?;
        }
        let (mut shown, mut last) = (0, None);
        while on {
            let named = {
                let Some((column, prefix, generation, _)) = rows.key().and_then(flat::split_name)
                else {
                    break;
                };
                if column != Column::Namespaces.code() {
                    break;
                }
                // The entries of one prefix are shown together: a pass
                // that goes on behind a prefix has seen all of them.
                if shown >= most.max(1) && last != Some(*prefix) {
                    return Ok(last);
                }
                let value = match rows.value().map_err(unread)? {
                    Some(EntryValue::Whole(value)) => value,
                    _ => return Err(unread("an entry of a namespace is no whole value")),
                };
                let entry = NamespaceEntry::read(value).map_err(unread)?;
                last = Some(*prefix);
                named(prefix, generation, &entry)
            };
            if !visit(named)? {
                return Ok(last);
            }
            shown += 1;
            on = rows.step().map_err(unread)?;
        }
        Ok(None)
    }
}
