//! The spine page: records of Merk nodes, found by slot.
//!
//! See `docs/lignindb/v2-spine-page.md`.

use super::{
    error::{Error, Fault},
    ids::{Generation, Identity, NodePlace, PageNumber, Place, Slot},
    page::{
        expect_number, expect_zeros, put_varint, seal, u16_at, u32_at, varint_len, verified_as,
        Fields, Hash, Image, PageKind, BODY_END, PAGE_SIZE,
    },
};

/// The longest value that lies in its node's record. A longer one lies in a
/// value page.
pub const INLINE_VALUE_MAX: usize = 128;

/// The bytes of a record that say what kind of element a value outside the
/// record is.
pub const KIND_LEN: usize = 2;

/// The most Merks one node hosts: the one of its own path and three
/// secondaries.
pub const MAX_HOSTED: usize = 4;

/// The bytes of a spine page before its directory: kind, slots, number.
const HEADER: usize = 6;
/// The bytes of one directory entry.
const SLOT_ENTRY: usize = 2;

/// The bytes records and their directory entries can take in one page.
pub const ROOM: usize = BODY_END - HEADER;

const LINK_BITS: u8 = 0b11;
const LINK_NONE: u8 = 0;
const LINK_HERE: u8 = 1;
const LINK_AWAY: u8 = 2;
const RIGHT_SHIFT: u8 = 2;
const VALUE_OUTSIDE: u8 = 1 << 4;
const NO_VALUE_HASH: u8 = 1 << 5;
const FEATURES: u8 = 1 << 6;
const HOSTING: u8 = 1 << 7;

const HOSTED_COUNT: u8 = 0b111;
const FIRST_SHIFT: u8 = 3;
const HANGS: u8 = 1 << 7;

const MERK_ROOT: u8 = 1;
const MERK_AWAY: u8 = 1 << 1;
const MERK_UNLINKED: u8 = 1 << 2;
const MERK_OWN_VALUES: u8 = 1 << 3;
const MERK_BITS: u8 = 0b1111;

const HEIGHTS_ESCAPE: u8 = 0b11;
const HEIGHTS_MAX: u8 = 63;

/// The feature of a node, and the aggregate of a link, that take no byte in
/// a record: the one byte zero.
pub const SHORT_FEATURE: &[u8] = &[0];

/// The heights of the two subtrees under a child, as its parent's link
/// holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Heights {
    /// The height of the child's left subtree.
    pub left: u8,
    /// The height of the child's right subtree.
    pub right: u8,
}

impl Heights {
    /// The one byte of two heights that differ by at most one and are at
    /// most 63, or `None` for any other pair, which takes three bytes.
    const fn short(self) -> Option<u8> {
        let (max, code) = if self.left == self.right {
            (self.left, 0)
        } else if self.right < self.left && self.left - self.right == 1 {
            (self.left, 1)
        } else if self.left < self.right && self.right - self.left == 1 {
            (self.right, 2)
        } else {
            return None;
        };
        if max > HEIGHTS_MAX {
            return None;
        }
        Some((max << 2) | code)
    }

    const fn encoded_len(self) -> usize {
        match self.short() {
            Some(_) => 1,
            None => 3,
        }
    }

    fn write(self, out: &mut [u8]) -> usize {
        match self.short() {
            Some(byte) => {
                out[0] = byte;
                1
            }
            None => {
                out[..3].copy_from_slice(&[HEIGHTS_ESCAPE, self.left, self.right]);
                3
            }
        }
    }

    fn read(fields: &mut Fields<'_>) -> Result<Self, Fault> {
        let byte = fields.byte()?;
        let max = byte >> 2;
        let heights = match byte & 0b11 {
            0 => Self {
                left: max,
                right: max,
            },
            1 if max > 0 => Self {
                left: max,
                right: max - 1,
            },
            2 if max > 0 => Self {
                left: max - 1,
                right: max,
            },
            HEIGHTS_ESCAPE if max == 0 => {
                let [left, right] = *fields.array()?;
                let heights = Self { left, right };
                if heights.short().is_some() {
                    return Err(Fault::Heights);
                }
                heights
            }
            _ => return Err(Fault::Heights),
        };
        Ok(heights)
    }
}

/// A link to a child: where its record is and what Merk's link says of it,
/// without its key, which is in the child's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link<'a> {
    /// The place of the child's record.
    pub child: NodePlace,
    /// The heights under the child.
    pub heights: Heights,
    /// The length of the child's key, which the length of Merk's record of
    /// this node is made from.
    pub key_len: u8,
    /// The child's hash.
    pub hash: &'a Hash,
    /// The aggregate of the subtree under the child, in Merk's own bytes.
    pub aggregate: &'a [u8],
}

/// A Merk that a node hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedMerk {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The generation of the subtree.
    pub generation: Generation,
    /// The place of the Merk's root, or `None` for a Merk with no node.
    pub root: Option<NodePlace>,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
    /// Every value of the Merk lies in value pages of the Merk's own.
    pub own_value_pages: bool,
}

impl HostedMerk {
    const NONE: Self = Self {
        tree_type: 0,
        generation: Generation::MIN,
        root: None,
        unlinked: false,
        own_value_pages: false,
    };

    fn flags(&self, own: PageNumber) -> u8 {
        let mut flags = 0;
        if let Some(root) = self.root {
            flags |= MERK_ROOT;
            if root.page() != own {
                flags |= MERK_AWAY;
            }
        }
        if self.unlinked {
            flags |= MERK_UNLINKED;
        }
        if self.own_value_pages {
            flags |= MERK_OWN_VALUES;
        }
        flags
    }

    fn encoded_len(&self, own: PageNumber) -> usize {
        1 + Generation::ENCODED_LEN + self.root.map_or(0, |root| place_len(root, own))
    }

    fn write(&self, own: PageNumber, out: &mut [u8]) -> usize {
        out[0] = self.tree_type;
        out[1..6].copy_from_slice(&self.generation.encode());
        6 + self
            .root
            .map_or(0, |root| put_place(root, own, &mut out[6..]))
    }

    fn read(fields: &mut Fields<'_>, flags: u8, own: PageNumber) -> Result<Self, Fault> {
        let tree_type = fields.byte()?;
        let generation = Generation::decode(*fields.array()?).ok_or(Fault::NoGeneration)?;
        let root = match (flags & MERK_ROOT != 0, flags & MERK_AWAY != 0) {
            (false, false) => None,
            (false, true) => return Err(Fault::HostedFlags),
            (true, away) => Some(read_place(fields, away, own)?),
        };
        Ok(Self {
            tree_type,
            generation,
            root,
            unlinked: flags & MERK_UNLINKED != 0,
            own_value_pages: flags & MERK_OWN_VALUES != 0,
        })
    }
}

/// The Merks a node hosts, by position: one to four.
#[derive(Clone, Copy)]
pub struct HostedMerks {
    len: u8,
    merks: [HostedMerk; MAX_HOSTED],
}

impl HostedMerks {
    /// The list of `merks`, or `None` for none or for more than
    /// [`MAX_HOSTED`].
    pub fn new(merks: &[HostedMerk]) -> Option<Self> {
        if merks.is_empty() || merks.len() > MAX_HOSTED {
            return None;
        }
        let mut list = [HostedMerk::NONE; MAX_HOSTED];
        list[..merks.len()].copy_from_slice(merks);
        Some(Self {
            len: merks.len() as u8,
            merks: list,
        })
    }

    /// The Merks, in the order of their positions.
    pub fn as_slice(&self) -> &[HostedMerk] {
        &self.merks[..usize::from(self.len)]
    }
}

impl PartialEq for HostedMerks {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for HostedMerks {}

impl std::fmt::Debug for HostedMerks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

/// What hangs under a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosting {
    /// Nothing.
    Nothing,
    /// A subtree, though the node's element is no tree. It is found as a
    /// Merk that no element hosts is.
    Under,
    /// The Merks the node's element hosts.
    Merks(HostedMerks),
}

/// What kind of element a value outside its record is, in the bytes its
/// writer gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueKind(pub [u8; KIND_LEN]);

/// A node's value, or where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    /// The value, of at most [`INLINE_VALUE_MAX`] bytes.
    Inline(&'a [u8]),
    /// A value of more than [`INLINE_VALUE_MAX`] bytes, which lies in a
    /// value page and is found there by the node's identity.
    Outside {
        /// The number of the value page.
        page: PageNumber,
        /// The value's length.
        len: u32,
        /// The kind of the element.
        kind: ValueKind,
    },
}

impl Value<'_> {
    /// The value's length, wherever the value is.
    pub const fn len(&self) -> usize {
        match self {
            Self::Inline(value) => value.len(),
            Self::Outside { len, .. } => *len as usize,
        }
    }

    /// Whether the value has no byte.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One Merk node as a spine page holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node<'a> {
    /// The node's identity.
    pub identity: Identity,
    /// The node's key.
    pub key: &'a [u8],
    /// The link to the left child.
    pub left: Option<Link<'a>>,
    /// The link to the right child.
    pub right: Option<Link<'a>>,
    /// The node's feature with its aggregate, in Merk's own bytes.
    pub feature: &'a [u8],
    /// The hash of the value, or `None` where it is not kept: it is then
    /// made from the value, which lies in the record.
    pub value_hash: Option<&'a Hash>,
    /// What hangs under the node.
    pub hosting: Hosting,
    /// The value.
    pub value: Value<'a>,
}

fn place_len(place: NodePlace, own: PageNumber) -> usize {
    if place.page() == own {
        Slot::ENCODED_LEN
    } else {
        NodePlace::ENCODED_LEN
    }
}

fn put_place(place: NodePlace, own: PageNumber, out: &mut [u8]) -> usize {
    if place.page() == own {
        out[0] = place.slot().encode();
        Slot::ENCODED_LEN
    } else {
        out[..NodePlace::ENCODED_LEN].copy_from_slice(&place.encode());
        NodePlace::ENCODED_LEN
    }
}

fn read_place(fields: &mut Fields<'_>, away: bool, own: PageNumber) -> Result<NodePlace, Fault> {
    let page = if away {
        let page = PageNumber::decode(*fields.array()?).ok_or(Fault::NoPage)?;
        if page == own {
            return Err(Fault::OwnPage);
        }
        page
    } else {
        own
    };
    let slot = Slot::decode(fields.byte()?).ok_or(Fault::NoSlot)?;
    Ok(NodePlace::new(page, slot))
}

impl<'a> Link<'a> {
    fn form(&self, own: PageNumber) -> u8 {
        if self.child.page() == own {
            LINK_HERE
        } else {
            LINK_AWAY
        }
    }

    fn encoded_len(&self, own: PageNumber, explicit: bool) -> usize {
        place_len(self.child, own)
            + self.heights.encoded_len()
            + 1
            + self.hash.len()
            + if explicit {
                1 + self.aggregate.len()
            } else {
                0
            }
    }

    fn write(&self, own: PageNumber, explicit: bool, out: &mut [u8]) -> usize {
        let mut at = put_place(self.child, own, out);
        at += self.heights.write(&mut out[at..]);
        out[at] = self.key_len;
        at += 1;
        out[at..at + 32].copy_from_slice(self.hash);
        at += 32;
        if explicit {
            out[at] = self.aggregate.len() as u8;
            out[at + 1..at + 1 + self.aggregate.len()].copy_from_slice(self.aggregate);
            at += 1 + self.aggregate.len();
        }
        at
    }

    fn read(
        fields: &mut Fields<'a>,
        form: u8,
        explicit: bool,
        own: PageNumber,
    ) -> Result<Option<Self>, Fault> {
        let child = match form {
            LINK_NONE => return Ok(None),
            LINK_HERE => read_place(fields, false, own)?,
            LINK_AWAY => read_place(fields, true, own)?,
            _ => return Err(Fault::LinkForm),
        };
        let heights = Heights::read(fields)?;
        let key_len = fields.byte()?;
        let hash = fields.array()?;
        let aggregate = if explicit {
            let len = fields.byte()?;
            fields.take(usize::from(len))?
        } else {
            SHORT_FEATURE
        };
        Ok(Some(Self {
            child,
            heights,
            key_len,
            hash,
            aggregate,
        }))
    }
}

impl Hosting {
    fn encoded_len(&self, own: PageNumber) -> usize {
        match self {
            Self::Nothing => 0,
            Self::Under => 1,
            Self::Merks(merks) => {
                let merks = merks.as_slice();
                merks.len()
                    + merks
                        .iter()
                        .map(|merk| merk.encoded_len(own))
                        .sum::<usize>()
            }
        }
    }

    fn write(&self, own: PageNumber, out: &mut [u8]) -> usize {
        match self {
            Self::Nothing => 0,
            Self::Under => {
                out[0] = HANGS;
                1
            }
            Self::Merks(merks) => {
                let merks = merks.as_slice();
                out[0] = merks.len() as u8 | (merks[0].flags(own) << FIRST_SHIFT);
                let mut at = 1 + merks[0].write(own, &mut out[1..]);
                for merk in &merks[1..] {
                    out[at] = merk.flags(own);
                    at += 1 + merk.write(own, &mut out[at + 1..]);
                }
                at
            }
        }
    }

    fn read(fields: &mut Fields<'_>, own: PageNumber) -> Result<Self, Fault> {
        let byte = fields.byte()?;
        if byte == HANGS {
            return Ok(Self::Under);
        }
        let count = usize::from(byte & HOSTED_COUNT);
        if byte & HANGS != 0 || count == 0 || count > MAX_HOSTED {
            return Err(Fault::Hosting);
        }
        let mut merks = [HostedMerk::NONE; MAX_HOSTED];
        merks[0] = HostedMerk::read(fields, (byte >> FIRST_SHIFT) & MERK_BITS, own)?;
        for merk in &mut merks[1..count] {
            let flags = fields.byte()?;
            if flags & !MERK_BITS != 0 {
                return Err(Fault::HostedFlags);
            }
            *merk = HostedMerk::read(fields, flags, own)?;
        }
        Ok(Self::Merks(HostedMerks {
            len: count as u8,
            merks,
        }))
    }
}

impl<'a> Node<'a> {
    /// Whether the feature and every link's aggregate are the one byte
    /// zero, which a record does not write.
    fn short_features(&self) -> bool {
        self.feature == SHORT_FEATURE
            && [&self.left, &self.right]
                .into_iter()
                .flatten()
                .all(|link| link.aggregate == SHORT_FEATURE)
    }

    fn flags(&self, own: PageNumber) -> u8 {
        let mut flags = self.left.map_or(LINK_NONE, |link| link.form(own))
            | (self.right.map_or(LINK_NONE, |link| link.form(own)) << RIGHT_SHIFT);
        if matches!(self.value, Value::Outside { .. }) {
            flags |= VALUE_OUTSIDE;
        }
        if self.value_hash.is_none() {
            flags |= NO_VALUE_HASH;
        }
        if !self.short_features() {
            flags |= FEATURES;
        }
        if self.hosting != Hosting::Nothing {
            flags |= HOSTING;
        }
        flags
    }

    /// The bytes this node's record takes in the page `own`, without its
    /// directory entry, or what keeps it from being a record.
    ///
    /// A link to a record of the same page takes four bytes less than one
    /// to another page.
    pub fn encoded_len(&self, own: PageNumber) -> Result<usize, Fault> {
        if self.key.len() > usize::from(u8::MAX) {
            return Err(Fault::KeyLength);
        }
        let explicit = !self.short_features();
        let too_long = |bytes: &[u8]| bytes.len() > usize::from(u8::MAX);
        if too_long(self.feature)
            || [&self.left, &self.right]
                .into_iter()
                .flatten()
                .any(|link| too_long(link.aggregate))
        {
            return Err(Fault::Features);
        }
        let value = match self.value {
            Value::Inline(value) if value.len() > INLINE_VALUE_MAX => {
                return Err(Fault::ValueLength)
            }
            Value::Inline(value) => value.len(),
            Value::Outside { len, .. } if len as usize <= INLINE_VALUE_MAX => {
                return Err(Fault::ValueLength)
            }
            Value::Outside { .. } if self.value_hash.is_none() => return Err(Fault::ValueHash),
            Value::Outside { len, .. } => PageNumber::ENCODED_LEN + varint_len(len) + KIND_LEN,
        };
        let links: usize = [&self.left, &self.right]
            .into_iter()
            .flatten()
            .map(|link| link.encoded_len(own, explicit))
            .sum();
        Ok(2 + Identity::ENCODED_LEN
            + self.key.len()
            + links
            + if explicit { 1 + self.feature.len() } else { 0 }
            + self.value_hash.map_or(0, |hash| hash.len())
            + self.hosting.encoded_len(own)
            + value)
    }

    /// Writes the record into `out`, which is [`Self::encoded_len`] long.
    fn write(&self, own: PageNumber, out: &mut [u8]) {
        let explicit = !self.short_features();
        out[0] = self.flags(own);
        out[1] = self.key.len() as u8;
        out[2..7].copy_from_slice(&self.identity.encode());
        let mut at = 7 + self.key.len();
        out[7..at].copy_from_slice(self.key);
        for link in [&self.left, &self.right].into_iter().flatten() {
            at += link.write(own, explicit, &mut out[at..]);
        }
        if explicit {
            out[at] = self.feature.len() as u8;
            out[at + 1..at + 1 + self.feature.len()].copy_from_slice(self.feature);
            at += 1 + self.feature.len();
        }
        if let Some(hash) = self.value_hash {
            out[at..at + 32].copy_from_slice(hash);
            at += 32;
        }
        at += self.hosting.write(own, &mut out[at..]);
        match self.value {
            Value::Inline(value) => out[at..].copy_from_slice(value),
            Value::Outside { page, len, kind } => {
                out[at..at + 4].copy_from_slice(&page.encode());
                at += 4;
                at += put_varint(&mut out[at..], len);
                out[at..].copy_from_slice(&kind.0);
            }
        }
    }

    /// Reads the record whose bytes are `body`, in the page `own`.
    fn read(body: &'a [u8], own: PageNumber) -> Result<Self, Fault> {
        let mut fields = Fields::new(body);
        let flags = fields.byte()?;
        let key_len = fields.byte()?;
        let identity = Identity::decode(*fields.array()?).ok_or(Fault::NoIdentity)?;
        let key = fields.take(usize::from(key_len))?;
        let explicit = flags & FEATURES != 0;
        let left = Link::read(&mut fields, flags & LINK_BITS, explicit, own)?;
        let right = Link::read(
            &mut fields,
            (flags >> RIGHT_SHIFT) & LINK_BITS,
            explicit,
            own,
        )?;
        let feature = if explicit {
            let len = fields.byte()?;
            fields.take(usize::from(len))?
        } else {
            SHORT_FEATURE
        };
        let outside = flags & VALUE_OUTSIDE != 0;
        let value_hash = match (flags & NO_VALUE_HASH != 0, outside) {
            (true, true) => return Err(Fault::ValueHash),
            (true, false) => None,
            (false, _) => Some(fields.array()?),
        };
        let hosting = if flags & HOSTING != 0 {
            Hosting::read(&mut fields, own)?
        } else {
            Hosting::Nothing
        };
        let value = if outside {
            let page = PageNumber::decode(*fields.array()?).ok_or(Fault::NoPage)?;
            let len = fields.varint()?;
            if len as usize <= INLINE_VALUE_MAX {
                return Err(Fault::ValueLength);
            }
            let kind = ValueKind(*fields.array()?);
            if !fields.is_empty() {
                return Err(Fault::Trailing);
            }
            Value::Outside { page, len, kind }
        } else {
            let value = fields.rest();
            if value.len() > INLINE_VALUE_MAX {
                return Err(Fault::ValueLength);
            }
            Value::Inline(value)
        };
        let node = Self {
            identity,
            key,
            left,
            right,
            feature,
            value_hash,
            hosting,
            value,
        };
        if explicit && node.short_features() {
            return Err(Fault::Features);
        }
        Ok(node)
    }

    /// The places in the page `own` that this node's links and roots name.
    fn places_here(&self, own: PageNumber) -> impl Iterator<Item = Slot> + '_ {
        let links = [&self.left, &self.right]
            .into_iter()
            .flatten()
            .map(|link| link.child);
        let roots = match &self.hosting {
            Hosting::Merks(merks) => merks.as_slice(),
            _ => &[],
        }
        .iter()
        .filter_map(|merk| merk.root);
        links
            .chain(roots)
            .filter(move |place| place.page() == own)
            .map(NodePlace::slot)
    }
}

/// A set of slots of one page.
#[derive(Clone, Copy, Default)]
struct Slots([u64; 4]);

impl Slots {
    fn insert(&mut self, slot: Slot) {
        self.0[slot.index() / 64] |= 1 << (slot.index() % 64);
    }

    fn is_within(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(other.0)
            .all(|(mine, theirs)| mine & !theirs == 0)
    }
}

/// Where a search for a key in one page ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// The record with the key is in this slot of the page.
    Here(Slot),
    /// The way to the key leaves the page: it goes on at this place.
    Elsewhere(NodePlace),
    /// The Merk has no node with the key: the way ends at the record in
    /// this slot, which has no child on the key's side.
    Nowhere(Slot),
}

/// A spine page that was checked against its place and its number, read in
/// the bytes it was given.
#[derive(Debug, Clone, Copy)]
pub struct SpinePage<'a> {
    image: &'a Image,
}

impl<'a> SpinePage<'a> {
    /// Takes `bytes` as the spine page with the number `number` that was
    /// read from `place`.
    ///
    /// Checks the length, the checksum with the place, the kind and the
    /// number: nothing that depends on how many records the page holds. A
    /// record is checked when it is read.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let image = verified_as(bytes, place, PageKind::Spine)?;
        if image[1] == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        expect_number(u32_at(image, 2), number.get())?;
        Ok(Self { image })
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        PageNumber::new(u32_at(self.image, 2)).expect("checked at the open")
    }

    /// How many slots the page's directory has, free ones among them.
    pub fn slots(&self) -> usize {
        usize::from(self.image[1])
    }

    fn directory_end(&self) -> usize {
        HEADER + SLOT_ENTRY * self.slots()
    }

    fn offset(&self, index: usize) -> usize {
        usize::from(u16_at(self.image, HEADER + SLOT_ENTRY * index))
    }

    /// The bytes of the record in `slot`, or `None` where the slot is free
    /// or the page has no such slot.
    fn body(&self, slot: Slot) -> Result<Option<&'a [u8]>, Error> {
        let index = slot.index();
        if index >= self.slots() {
            return Ok(None);
        }
        let start = self.offset(index);
        if start == 0 {
            return Ok(None);
        }
        // The record before it in the page is that of the nearest used slot
        // below; the first record ends where the checksum begins.
        let end = (0..index)
            .rev()
            .map(|below| self.offset(below))
            .find(|&offset| offset != 0)
            .unwrap_or(BODY_END);
        if start < self.directory_end() || start >= end || end > BODY_END {
            return Err(Error::Record {
                at: slot.encode(),
                fault: Fault::Offset,
            });
        }
        Ok(Some(&self.image[start..end]))
    }

    /// The node in `slot`, or `None` where the slot is free or the page has
    /// no such slot.
    ///
    /// The node's key, hashes, feature and value are the page's own bytes.
    pub fn node(&self, slot: Slot) -> Result<Option<Node<'a>>, Error> {
        let Some(body) = self.body(slot)? else {
            return Ok(None);
        };
        Node::read(body, self.number())
            .map(Some)
            .map_err(|fault| Error::Record {
                at: slot.encode(),
                fault,
            })
    }

    /// Goes from the record in `from` towards `key`, by the links that stay
    /// in this page, and says where the way ended.
    ///
    /// It reads of each record it passes the key and the link it follows.
    pub fn find(&self, from: Slot, key: &[u8]) -> Result<Found, Error> {
        let own = self.number();
        let mut slot = from;
        // A way that passes more records than the page has slots goes round.
        for _ in 0..=self.slots() {
            let fail = |fault| Error::Record {
                at: slot.encode(),
                fault,
            };
            let body = self.body(slot)?.ok_or(fail(Fault::NoRecord))?;
            let mut fields = Fields::new(body);
            let step = (|| {
                let flags = fields.byte()?;
                let key_len = fields.byte()?;
                fields.skip(Identity::ENCODED_LEN)?;
                let here = fields.take(usize::from(key_len))?;
                let explicit = flags & FEATURES != 0;
                let (left, right) = (flags & LINK_BITS, (flags >> RIGHT_SHIFT) & LINK_BITS);
                let form = match key.cmp(here) {
                    std::cmp::Ordering::Equal => return Ok(Found::Here(slot)),
                    std::cmp::Ordering::Less => left,
                    std::cmp::Ordering::Greater => {
                        // The right link lies behind the left one.
                        Link::read(&mut fields, left, explicit, own)?;
                        right
                    }
                };
                Ok(match form {
                    LINK_NONE => Found::Nowhere(slot),
                    LINK_HERE => Found::Here(read_place(&mut fields, false, own)?.slot()),
                    LINK_AWAY => Found::Elsewhere(read_place(&mut fields, true, own)?),
                    _ => return Err(Fault::LinkForm),
                })
            })()
            .map_err(fail)?;
            match step {
                Found::Here(next) if next != slot => slot = next,
                end => return Ok(end),
            }
        }
        Err(Error::Page(Fault::Cycle))
    }

    /// The nodes of the page with their slots, in the order of the slots.
    pub fn nodes(&self) -> impl Iterator<Item = Result<(Slot, Node<'a>), Error>> + '_ {
        (0..self.slots())
            .filter_map(Slot::new)
            .filter_map(|slot| match self.node(slot) {
                Ok(node) => node.map(|node| Ok((slot, node))),
                Err(error) => Some(Err(error)),
            })
    }

    /// Checks all of the page: that it is in the one form its records have.
    ///
    /// Every record is whole, the records lie in the order of their slots
    /// with nothing between them, the last slot holds a record, every
    /// unused byte is zero, and every link and root that stays in the page
    /// names a slot that holds another record.
    pub fn check(&self) -> Result<(), Error> {
        let (slots, own) = (self.slots(), self.number());
        if self.offset(slots - 1) == 0 {
            return Err(Error::Page(Fault::FreeLastSlot));
        }
        let (mut used, mut named) = (Slots::default(), Slots::default());
        let mut low = BODY_END;
        for (index, slot) in (0..slots).filter_map(Slot::new).enumerate() {
            debug_assert_eq!(index, slot.index());
            let Some(node) = self.node(slot)? else {
                continue;
            };
            used.insert(slot);
            low = self.offset(index);
            for target in node.places_here(own) {
                if target == slot {
                    return Err(Error::Record {
                        at: slot.encode(),
                        fault: Fault::NoRecord,
                    });
                }
                named.insert(target);
            }
        }
        expect_zeros(&self.image[self.directory_end()..low])?;
        if !named.is_within(&used) {
            return Err(Error::Page(Fault::NoRecord));
        }
        Ok(())
    }
}

/// Lays records out in one spine page and says when the page is full.
///
/// Records are given in the order of their slots. Where a record goes is
/// its caller's to say.
#[derive(Clone)]
pub struct SpineBuilder {
    image: Image,
    number: PageNumber,
    /// The length of the directory so far.
    slots: usize,
    /// Where the lowest record begins.
    low: usize,
    used: Slots,
    named: Slots,
}

impl SpineBuilder {
    /// A builder of the page with the number `number`, with no record.
    pub fn new(number: PageNumber) -> Self {
        let mut image = [0; PAGE_SIZE];
        image[0] = PageKind::Spine.code();
        image[2..6].copy_from_slice(&number.encode());
        Self {
            image,
            number,
            slots: 0,
            low: BODY_END,
            used: Slots::default(),
            named: Slots::default(),
        }
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        self.number
    }

    /// How many slots the directory has so far.
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// The bytes that records and their directory entries have taken.
    pub fn used(&self) -> usize {
        SLOT_ENTRY * self.slots + (BODY_END - self.low)
    }

    /// The bytes a record may have that is given the slot `slot` next, or
    /// `None` where the slot cannot be given next.
    pub fn room_at(&self, slot: Slot) -> Option<usize> {
        if slot.index() < self.slots {
            return None;
        }
        let directory_end = HEADER + SLOT_ENTRY * (slot.index() + 1);
        Some(self.low.saturating_sub(directory_end))
    }

    /// Puts `node` into `slot`.
    ///
    /// The slot is above every slot given before. [`Error::PageFull`] says
    /// that the record does not fit behind the ones the page holds; the
    /// builder is then as it was.
    pub fn push(&mut self, slot: Slot, node: &Node<'_>) -> Result<(), Error> {
        let fail = |fault| Error::Record {
            at: slot.encode(),
            fault,
        };
        let room = self.room_at(slot).ok_or(fail(Fault::Order))?;
        let len = node.encoded_len(self.number).map_err(fail)?;
        if node.places_here(self.number).any(|target| target == slot) {
            return Err(fail(Fault::NoRecord));
        }
        if len > room {
            return Err(Error::PageFull);
        }
        let start = self.low - len;
        node.write(self.number, &mut self.image[start..self.low]);
        let entry = HEADER + SLOT_ENTRY * slot.index();
        self.image[entry..entry + SLOT_ENTRY].copy_from_slice(&(start as u16).to_le_bytes());
        self.low = start;
        self.slots = slot.index() + 1;
        self.used.insert(slot);
        for target in node.places_here(self.number) {
            self.named.insert(target);
        }
        Ok(())
    }

    /// The image of the page as it will lie at `place`.
    ///
    /// A page with no record is refused, and so is one in which a link or a
    /// root names a slot of the page that was given no record.
    pub fn finish(mut self, place: Place) -> Result<Image, Error> {
        if self.slots == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        if !self.named.is_within(&self.used) {
            return Err(Error::Page(Fault::NoRecord));
        }
        self.image[1] = self.slots as u8;
        seal(&mut self.image, place);
        Ok(self.image)
    }
}

#[cfg(test)]
pub(crate) mod tests;
