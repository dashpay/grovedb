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
    spine::{Found, Hosting, SpinePage, SpineRecord, Value, SHORT_FEATURE},
    value::{EntryValue, ValuePage},
    Generation, Identity, Image, NodePlace, PageNumber, Slot,
};
use lignin_store::v2::Pages;

use super::{
    super::refused,
    pages::{FLAT_RECORDS, NOT_HOSTED, NO_BASE, UNLINKED},
    seam::{Answer, HashOf, Lower, Record, Row, Rule, Span, Stop, Visit},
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

/// A cursor that left the keys of its Merk: what lies beside them.
pub const BESIDE: Rule = Rule("a cursor that left the keys of its Merk");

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
}

/// A walk of the keys of a Merk on the pages of the new store.
#[derive(Debug, Clone, Copy)]
pub struct SpineKeys {
    root: Option<NodePlace>,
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
#[derive(Debug, Default)]
pub struct SpineBase {
    entry: OnceLock<Option<(Generation, NamespaceEntry)>>,
    root_key: OnceLock<Option<Vec<u8>>>,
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
        // has one.
        let mut behind = None;
        loop {
            let pin = self.pages.page(number).map_err(unread)?;
            match PageKind::from_code(pin[0]).map_err(unread)? {
                PageKind::FlatBranch => {
                    let branch = FlatBranch::from_opened(&pin).map_err(unread)?;
                    let index = branch.child_index(key).map_err(unread)?;
                    if let Some(next) = branch.child(index + 1).map_err(unread)? {
                        behind = Some(next);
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
                        (None, Some(next)) => {
                            number = next;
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
    /// `span`, and answers whether the walk goes on.
    fn visit_from(
        &mut self,
        pin: &P::Pin<'v>,
        page: &SpinePage<'_>,
        slot: Slot,
        from: Option<&[u8]>,
        span: &Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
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
                && !self.visit_child(pin, page, child, from, span, visit)?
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
                self.visit_child(pin, page, child, from, span, visit)
            }
            None => Ok(true),
        }
    }

    /// [`Self::visit_from`] of the child at `child` of a record of `page`:
    /// in that page where the child lies in it, and in the child's own
    /// page, held for as long as the walk is in it or below it, otherwise.
    fn visit_child(
        &mut self,
        pin: &P::Pin<'v>,
        page: &SpinePage<'_>,
        child: NodePlace,
        from: Option<&[u8]>,
        span: &Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        if child.page() == page.number() {
            return self.visit_from(pin, page, child.slot(), from, span, visit);
        }
        let pin = self.pin_of(child.page())?;
        let page = SpinePage::from_opened(&pin).map_err(unread)?;
        self.visit_from(&pin, &page, child.slot(), from, span, visit)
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
        let mut at = merk.root;
        while let Some(place) = at {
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
        let pin = self.pin_of(root.page())?;
        let page = SpinePage::from_opened(&pin).map_err(unread)?;
        self.visit_from(&pin, &page, root.slot(), span.from, &span, visit)
    }

    fn beside(&mut self, _keys: &mut SpineKeys, _back: bool, _limit: usize) -> Result<usize, Stop> {
        Err(Stop::Passed(BESIDE))
    }
}
