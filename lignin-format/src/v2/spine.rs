//! The spine page: records of Merk nodes, found by slot.
//!
//! See `docs/lignindb/v2-spine-page.md`.

use super::{
    error::{Error, Fault},
    ids::{Generation, Identity, NodePlace, PageNumber, Place, Slot},
    page::{
        expect_kind, expect_number, expect_zeros, put_varint, seal, u16_at, u32_at, varint_len,
        verified, Fields, Hash, Image, PageKind, BODY_END, PAGE_SIZE,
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

const HEIGHTS_MAX: u8 = 63;

/// The link bits of the flags of a record whose links' heights are written
/// out in two bytes each: the left link's bits say a form that is none,
/// and the forms stand in a byte behind the key.
const WRITTEN_OUT: u8 = 0b11;

/// The feature of a node, and the aggregate of a link, that take no byte in
/// a record: the one byte zero.
pub const SHORT_FEATURE: &[u8] = &[0];

/// The records on a way from the root of a Merk to a leaf at most, the
/// root's being one. A link states the heights of the two subtrees under
/// its child in one byte each, so a child is at most 256 levels and the
/// root over it 257: no deeper Merk can be written down, on any engine.
/// A way that passes more records follows links that lead in a round, or
/// that are of no Merk: a walk gives up there.
pub const DEEPEST: usize = u8::MAX as usize + 2;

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
    /// most 63, or `None` for any other pair, which a record writes out.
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

    /// The heights that the one byte `byte` says, or `None` where it says
    /// none.
    const fn of_short(byte: u8) -> Option<Self> {
        let max = byte >> 2;
        match byte & 0b11 {
            0 => Some(Self {
                left: max,
                right: max,
            }),
            1 if max > 0 => Some(Self {
                left: max,
                right: max - 1,
            }),
            2 if max > 0 => Some(Self {
                left: max - 1,
                right: max,
            }),
            _ => None,
        }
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
            (true, away) => {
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
                Some(NodePlace::new(page, slot))
            }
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
///
/// They are a list that a builder is given, or the bytes of a record,
/// read where they lie.
#[derive(Clone, Copy)]
pub struct HostedMerks<'a>(Hosted<'a>);

#[derive(Clone, Copy)]
enum Hosted<'a> {
    /// As a builder is given them.
    Given(&'a [HostedMerk]),
    /// As a record holds them: its hosting byte and the bytes behind it,
    /// which were read through once before.
    Read {
        first: u8,
        bytes: &'a [u8],
        own: PageNumber,
    },
}

/// Reads the Merks behind the hosting byte `first` in the page `own`,
/// shows each to `visit` with its position, and answers how many bytes
/// they took.
fn read_hosted(
    first: u8,
    bytes: &[u8],
    own: PageNumber,
    mut visit: impl FnMut(usize, HostedMerk),
) -> Result<usize, Fault> {
    let count = usize::from(first & HOSTED_COUNT);
    if first & HANGS != 0 || count == 0 || count > MAX_HOSTED {
        return Err(Fault::Hosting);
    }
    let mut fields = Fields::new(bytes);
    visit(
        0,
        HostedMerk::read(&mut fields, (first >> FIRST_SHIFT) & MERK_BITS, own)?,
    );
    for position in 1..count {
        let flags = fields.byte()?;
        if flags & !MERK_BITS != 0 {
            return Err(Fault::HostedFlags);
        }
        visit(position, HostedMerk::read(&mut fields, flags, own)?);
    }
    Ok(bytes.len() - fields.rest().len())
}

/// The bytes of the hosting of one Merk, by what its flags say of its
/// root: no root, a root in this page, no form, a root in another page.
/// The hosting byte, the tree type, the generation and the root's place.
const ONE_MERK: [u8; 4] = [
    1 + 1 + Generation::ENCODED_LEN as u8,
    1 + 1 + Generation::ENCODED_LEN as u8 + Slot::ENCODED_LEN as u8,
    0,
    1 + 1 + Generation::ENCODED_LEN as u8 + NodePlace::ENCODED_LEN as u8,
];

/// The bytes of the hosting at the front of `bytes`.
#[inline]
fn hosting_len(bytes: &[u8], own: PageNumber) -> Result<usize, Fault> {
    let (&first, rest) = bytes.split_first().ok_or(Fault::Cut)?;
    // One Merk, as nearly every tree has: its length is in the byte.
    if first & (HOSTED_COUNT | HANGS) == 1 {
        let root = (first >> FIRST_SHIFT) & (MERK_ROOT | MERK_AWAY);
        return match ONE_MERK[usize::from(root)] {
            0 => Err(Fault::HostedFlags),
            len => Ok(usize::from(len)),
        };
    }
    more_hosting_len(first, rest, own)
}

#[cold]
fn more_hosting_len(first: u8, rest: &[u8], own: PageNumber) -> Result<usize, Fault> {
    if first == HANGS {
        return Ok(1);
    }
    Ok(1 + read_hosted(first, rest, own, |_, _| ())?)
}

impl<'a> HostedMerks<'a> {
    /// The list of `merks`, or `None` for none or for more than
    /// [`MAX_HOSTED`].
    pub const fn new(merks: &'a [HostedMerk]) -> Option<Self> {
        if merks.is_empty() || merks.len() > MAX_HOSTED {
            return None;
        }
        Some(Self(Hosted::Given(merks)))
    }

    /// How many Merks there are: one to four.
    pub fn len(&self) -> usize {
        match self.0 {
            Hosted::Given(merks) => merks.len(),
            Hosted::Read { first, .. } => usize::from(first & HOSTED_COUNT),
        }
    }

    /// Whether there is none, which no list has.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The Merk at `position`, or `None` past the last.
    pub fn get(&self, position: usize) -> Option<HostedMerk> {
        match self.0 {
            Hosted::Given(merks) => merks.get(position).copied(),
            Hosted::Read { first, bytes, own } => {
                let mut found = None;
                read_hosted(first, bytes, own, |at, merk| {
                    if at == position {
                        found = Some(merk);
                    }
                })
                .ok()?;
                found
            }
        }
    }

    /// The Merks, in the order of their positions.
    pub fn iter(&self) -> impl Iterator<Item = HostedMerk> + '_ {
        (0..self.len()).filter_map(|position| self.get(position))
    }
}

impl PartialEq for HostedMerks<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for HostedMerks<'_> {}

impl std::fmt::Debug for HostedMerks<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// What hangs under a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosting<'a> {
    /// Nothing.
    Nothing,
    /// A subtree, though the node's element is no tree. It is found as a
    /// Merk that no element hosts is.
    Under,
    /// The Merks the node's element hosts.
    Merks(HostedMerks<'a>),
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
    #[inline]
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

/// One Merk node as a spine page holds it: what a builder is given, and
/// what a record says when all of it is read.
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
    pub hosting: Hosting<'a>,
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

impl Link<'_> {
    fn form(&self, own: PageNumber) -> u8 {
        if self.child.page() == own {
            LINK_HERE
        } else {
            LINK_AWAY
        }
    }

    fn encoded_len(&self, own: PageNumber, explicit: bool, heights_len: usize) -> usize {
        place_len(self.child, own)
            + heights_len
            + 1
            + self.hash.len()
            + if explicit {
                1 + self.aggregate.len()
            } else {
                0
            }
    }

    fn write(&self, own: PageNumber, explicit: bool, heights_len: usize, out: &mut [u8]) -> usize {
        let mut at = put_place(self.child, own, out);
        match self.heights.short() {
            Some(byte) if heights_len == 1 => out[at] = byte,
            _ => out[at..at + 2].copy_from_slice(&[self.heights.left, self.heights.right]),
        }
        at += heights_len;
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
}

impl Hosting<'_> {
    fn encoded_len(&self, own: PageNumber) -> usize {
        match self {
            Self::Nothing => 0,
            Self::Under => 1,
            Self::Merks(merks) => {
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
                let mut at = 0;
                for (position, merk) in merks.iter().enumerate() {
                    // The first Merk's flags share the byte that counts them.
                    out[at] = match position {
                        0 => merks.len() as u8 | (merk.flags(own) << FIRST_SHIFT),
                        _ => merk.flags(own),
                    };
                    at += 1 + merk.write(own, &mut out[at + 1..]);
                }
                at
            }
        }
    }

    /// The places in the page `own` that the Merks' roots name.
    fn roots_here(&self, own: PageNumber) -> impl Iterator<Item = Slot> + '_ {
        let merks = match self {
            Self::Merks(merks) => Some(merks),
            _ => None,
        };
        (merks.into_iter())
            .flat_map(|merks| merks.iter())
            .filter_map(|merk| merk.root)
            .filter(move |root| root.page() == own)
            .map(NodePlace::slot)
    }
}

impl<'a> Node<'a> {
    fn links(&self) -> impl Iterator<Item = &Link<'a>> {
        [&self.left, &self.right].into_iter().flatten()
    }

    /// Whether the feature and every link's aggregate are the one byte
    /// zero, which a record does not write.
    fn short_features(&self) -> bool {
        self.feature == SHORT_FEATURE && self.links().all(|link| link.aggregate == SHORT_FEATURE)
    }

    /// The bytes of each link's heights: one, or two in a record with a
    /// link whose heights have no one byte.
    fn heights_len(&self) -> usize {
        match self.links().all(|link| link.heights.short().is_some()) {
            true => 1,
            false => 2,
        }
    }

    /// The forms of the two links, as two bits each.
    fn forms(&self, own: PageNumber) -> u8 {
        self.left.map_or(LINK_NONE, |link| link.form(own))
            | (self.right.map_or(LINK_NONE, |link| link.form(own)) << RIGHT_SHIFT)
    }

    fn flags(&self, own: PageNumber) -> u8 {
        let mut flags = match self.heights_len() {
            1 => self.forms(own),
            _ => WRITTEN_OUT,
        };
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

    /// The lengths that the length of Merk's own record of this node is
    /// made from.
    pub fn lengths(&self) -> Lengths {
        Lengths {
            links: self.links().count(),
            child_keys: self.links().map(|link| usize::from(link.key_len)).sum(),
            aggregates: self.links().map(|link| link.aggregate.len()).sum(),
            feature: self.feature.len(),
            value: self.value.len(),
        }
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
        if too_long(self.feature) || self.links().any(|link| too_long(link.aggregate)) {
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
        let heights_len = self.heights_len();
        let links: usize = self
            .links()
            .map(|link| link.encoded_len(own, explicit, heights_len))
            .sum();
        Ok(HEAD
            + self.key.len()
            + (heights_len - 1)
            + links
            + if explicit { 1 + self.feature.len() } else { 0 }
            + self.value_hash.map_or(0, |hash| hash.len())
            + self.hosting.encoded_len(own)
            + value)
    }

    /// Writes the record into `out`, which is [`Self::encoded_len`] long.
    fn write(&self, own: PageNumber, out: &mut [u8]) {
        let (explicit, heights_len) = (!self.short_features(), self.heights_len());
        out[0] = self.flags(own);
        out[1] = self.key.len() as u8;
        out[2..MERK_LEN_AT].copy_from_slice(&self.identity.encode());
        // The length of Merk's record comes from the record that is being
        // written and from nowhere else.
        let merk_len = stored_merk_len(self.lengths().merk_record_len());
        out[MERK_LEN_AT..HEAD].copy_from_slice(&merk_len.to_le_bytes());
        let mut at = HEAD + self.key.len();
        out[HEAD..at].copy_from_slice(self.key);
        if heights_len == 2 {
            // The forms of the links stand behind the key where the flags
            // say that the heights are written out.
            out[at] = self.forms(own);
            at += 1;
        }
        for link in self.links() {
            at += link.write(own, explicit, heights_len, &mut out[at..]);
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

    /// The places in the page `own` that this node's links and roots name.
    fn places_here(&self, own: PageNumber) -> impl Iterator<Item = Slot> + '_ {
        self.links()
            .map(|link| link.child)
            .filter(move |place| place.page() == own)
            .map(NodePlace::slot)
            .chain(self.hosting.roots_here(own))
    }
}

/// Where the stored length of Merk's record stands in a record: behind
/// the flags, the key length and the identity.
const MERK_LEN_AT: usize = 2 + Identity::ENCODED_LEN;

/// The bytes of the stored length of Merk's record.
pub const MERK_LEN: usize = 2;

/// The bytes of a record before its key: flags, key length, identity, and
/// the length of Merk's record.
const HEAD: usize = MERK_LEN_AT + MERK_LEN;

/// The stored length that stands for every length of 65,535 bytes or
/// more: such a length is made from the record's own lengths.
const BY_ARITHMETIC: u16 = u16::MAX;

/// The two bytes a record stores for a length of Merk's record.
const fn stored_merk_len(len: u64) -> u16 {
    if len >= BY_ARITHMETIC as u64 {
        BY_ARITHMETIC
    } else {
        len as u16
    }
}

/// The bytes that Merk's record of a node has beside its value at the
/// least: its first two bytes and two hashes, of a node that links no
/// child and whose feature has no byte.
pub const LEAST_BESIDE_VALUE: usize = 2 + 64;

/// The length of Merk's record of a node as two bytes state it, in the
/// node's record and in the entry of its value in a value page: the length
/// itself, or, for every length of 65,535 bytes or more, that the record's
/// own lengths give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MerkLen(u16);

impl MerkLen {
    /// The bytes it is written in.
    pub const ENCODED_LEN: usize = MERK_LEN;

    /// What stands for every length of 65,535 bytes or more.
    pub const BY_ARITHMETIC: Self = Self(BY_ARITHMETIC);

    /// What two bytes state of a record of `len` bytes.
    pub const fn of(len: u64) -> Self {
        Self(stored_merk_len(len))
    }

    /// The length, or `None` for one of 65,535 bytes or more: the two
    /// bytes do not hold it, and the node's record gives it
    /// ([`SpineRecord::merk_record_len`]).
    pub const fn get(self) -> Option<u64> {
        if self.0 == BY_ARITHMETIC {
            None
        } else {
            Some(self.0 as u64)
        }
    }

    /// Whether a node whose value has `value_len` bytes can have a record
    /// of this length: Merk's record holds the value and
    /// [`LEAST_BESIDE_VALUE`] bytes more at the least. So a value that
    /// alone brings the record to 65,535 bytes leaves only
    /// [`Self::BY_ARITHMETIC`].
    pub const fn fits_value(self, value_len: usize) -> bool {
        match self.get() {
            None => true,
            Some(len) => len >= (value_len as u64).saturating_add(LEAST_BESIDE_VALUE as u64),
        }
    }

    /// The two bytes written to disk.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        self.0.to_le_bytes()
    }

    /// What two bytes of a page state: every two bytes state a length.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Self {
        Self(u16::from_le_bytes(bytes))
    }
}

/// The bytes of the place of a link of the form `form`.
#[inline(always)]
const fn place_bytes(form: u8) -> usize {
    if form == LINK_AWAY {
        NodePlace::ENCODED_LEN
    } else {
        Slot::ENCODED_LEN
    }
}

/// What the forms of a record's two links say of them, where each pair
/// of heights has its one byte.
#[derive(Clone, Copy)]
struct Links {
    /// The length of Merk's record but for the children's keys, the
    /// aggregates, the feature and the value: two bytes, 35 bytes a link
    /// and two hashes. Zero where the forms are no pair of forms.
    merk_bare: u8,
    /// One byte for the aggregate of each link and one for the feature:
    /// what Merk's record has of them where the record writes none out.
    merk_short: u8,
    /// The bytes of the two links together without the aggregates that
    /// are written out.
    len: u8,
    /// Where the length of each child's key lies, from where the links
    /// begin and without an aggregate that is written out before it, or
    /// zero where the node has no such child. The link ends 33 bytes on.
    key_at: [u8; 2],
}

/// [`Links`] for each value of the low four bits of a record's flags.
const LINKS: [Links; 16] = {
    let none = Links {
        merk_bare: 0,
        merk_short: 0,
        len: 0,
        key_at: [0; 2],
    };
    let mut table = [none; 16];
    let mut bits = 0;
    while bits < 16 {
        let forms = [bits as u8 & LINK_BITS, bits as u8 >> RIGHT_SHIFT];
        if forms[0] <= LINK_AWAY && forms[1] <= LINK_AWAY {
            let mut links = Links {
                merk_bare: 2 + 64,
                merk_short: 1,
                ..none
            };
            let mut side = 0;
            while side < 2 {
                if forms[side] != LINK_NONE {
                    links.merk_bare += 35;
                    links.merk_short += 1;
                    links.key_at[side] = links.len + place_bytes(forms[side]) as u8 + 1;
                    links.len = links.key_at[side] + CHILD_KEY_TO_END as u8;
                }
                side += 1;
            }
            table[bits] = links;
        }
        bits += 1;
    }
    table
};

/// From the length of a child's key to the end of its link without an
/// aggregate: the length and the child's hash.
const CHILD_KEY_TO_END: usize = 1 + 32;

/// Where the links of a record begin, their forms, and how many bytes the
/// heights of each take.
#[derive(Clone, Copy)]
struct Shape {
    links_at: usize,
    forms: [u8; 2],
    heights_len: usize,
}

impl Shape {
    /// The bytes of a link before its aggregate: place, heights, the
    /// child's key length, the child's hash.
    #[inline(always)]
    const fn link_fixed(&self, form: u8) -> usize {
        place_bytes(form) + self.heights_len + 1 + 32
    }
}

/// Reads the value outside the record whose fields are `bytes`: they are
/// all that is left of the record.
#[cold]
fn read_outside(bytes: &[u8]) -> Result<Value<'static>, Fault> {
    let mut fields = Fields::new(bytes);
    let page = PageNumber::decode(*fields.array()?).ok_or(Fault::NoPage)?;
    let len = fields.varint()?;
    if len as usize <= INLINE_VALUE_MAX {
        return Err(Fault::ValueLength);
    }
    let kind = ValueKind(*fields.array()?);
    if !fields.is_empty() {
        return Err(Fault::Trailing);
    }
    Ok(Value::Outside { page, len, kind })
}

/// The lengths that the length of Merk's own record of a node is made
/// from, as a record of a spine page has them.
///
/// Merk's record is two bytes, each link with 35 bytes, the child's key
/// and the aggregate, the feature, two hashes of 32 bytes and the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lengths {
    /// How many children the node links.
    pub links: usize,
    /// The lengths of the children's keys together.
    pub child_keys: usize,
    /// The lengths of the links' aggregates together.
    pub aggregates: usize,
    /// The length of the feature.
    pub feature: usize,
    /// The length of the value, wherever the value is.
    pub value: usize,
}

impl Lengths {
    /// The length of Merk's own record of the node: two bytes, each link
    /// with 35 bytes, the child's key and the aggregate, the feature, two
    /// hashes and the value.
    pub const fn merk_record_len(&self) -> u64 {
        (2 + 35 * self.links + self.child_keys + self.aggregates + self.feature + 64) as u64
            + self.value as u64
    }
}

/// One record of a spine page, read where it lies: its fields are the
/// page's own bytes.
///
/// A field is found and checked when it is asked for, and no other is
/// looked at: where a field begins follows from the record's first byte
/// and the lengths that stand before it. [`Self::node`] reads all of the
/// record and checks that it is in the one form a record has.
#[derive(Clone, Copy)]
pub struct SpineRecord<'a> {
    /// The record's bytes: at least its flags, key length and identity.
    body: &'a [u8],
    own: PageNumber,
    slot: Slot,
}

impl<'a> SpineRecord<'a> {
    #[cold]
    fn fail(&self, fault: Fault) -> Error {
        Error::Record {
            at: self.slot.encode(),
            fault,
        }
    }

    #[inline(always)]
    fn flags(&self) -> u8 {
        self.body[0]
    }

    #[inline(always)]
    fn explicit(&self) -> bool {
        self.flags() & FEATURES != 0
    }

    #[inline(always)]
    fn shape(&self) -> Result<Shape, Fault> {
        let flags = self.flags();
        let links_at = HEAD + usize::from(self.body[1]);
        let forms = [flags & LINK_BITS, (flags >> RIGHT_SHIFT) & LINK_BITS];
        if forms[0] > LINK_AWAY || forms[1] > LINK_AWAY {
            return self.other_shape(links_at);
        }
        Ok(Shape {
            links_at,
            forms,
            heights_len: 1,
        })
    }

    /// The shape of a record whose flags name no form for its links: one
    /// whose heights are written out, with the forms behind the key.
    #[cold]
    fn other_shape(&self, at: usize) -> Result<Shape, Fault> {
        if self.flags() & (LINK_BITS | (LINK_BITS << RIGHT_SHIFT)) != WRITTEN_OUT {
            return Err(Fault::LinkForm);
        }
        let &forms = self.body.get(at).ok_or(Fault::Cut)?;
        let forms = [forms & LINK_BITS, forms >> RIGHT_SHIFT];
        if forms[0] > LINK_AWAY || forms[1] > LINK_AWAY {
            return Err(Fault::LinkForm);
        }
        Ok(Shape {
            links_at: at + 1,
            forms,
            heights_len: 2,
        })
    }

    /// Where the link of the form `form` that begins at `at` ends. Only
    /// the length of its aggregate is read, where the record writes its
    /// aggregates out.
    #[inline(always)]
    fn link_end(&self, shape: &Shape, at: usize, form: u8) -> Result<usize, Fault> {
        if form == LINK_NONE {
            return Ok(at);
        }
        let end = at + shape.link_fixed(form);
        if !self.explicit() {
            return Ok(end);
        }
        let &len = self.body.get(end).ok_or(Fault::Cut)?;
        Ok(end + 1 + usize::from(len))
    }

    /// Where the feature begins: behind the links.
    #[inline(always)]
    fn feature_at(&self, shape: &Shape) -> Result<usize, Fault> {
        let right = self.link_end(shape, shape.links_at, shape.forms[0])?;
        self.link_end(shape, right, shape.forms[1])
    }

    /// Where the value hash begins: behind the feature.
    #[inline]
    fn value_hash_at(&self, shape: &Shape) -> Result<usize, Fault> {
        let at = self.feature_at(shape)?;
        if !self.explicit() {
            return Ok(at);
        }
        let &len = self.body.get(at).ok_or(Fault::Cut)?;
        Ok(at + 1 + usize::from(len))
    }

    /// Where the hosting begins: behind the value hash.
    #[inline]
    fn hosting_at(&self, shape: &Shape) -> Result<usize, Fault> {
        let at = self.value_hash_at(shape)?;
        Ok(at
            + if self.flags() & NO_VALUE_HASH == 0 {
                32
            } else {
                0
            })
    }

    /// Where the value begins: behind the hosting.
    #[inline]
    fn value_at(&self, shape: &Shape) -> Result<usize, Fault> {
        let at = self.hosting_at(shape)?;
        if self.flags() & HOSTING == 0 {
            return Ok(at);
        }
        Ok(at + hosting_len(self.body.get(at..).ok_or(Fault::Cut)?, self.own)?)
    }

    /// The place that the link of the form `form` at `at` names.
    #[inline(always)]
    fn place(&self, at: usize, form: u8) -> Result<Option<NodePlace>, Fault> {
        let (page, slot_at) = match form {
            LINK_NONE => return Ok(None),
            LINK_HERE => (self.own, at),
            _ => {
                let page = self.body.get(at..at + 4).ok_or(Fault::Cut)?;
                let page = u32::from_le_bytes([page[0], page[1], page[2], page[3]]);
                (PageNumber::new(page).ok_or(Fault::NoPage)?, at + 4)
            }
        };
        let &slot = self.body.get(slot_at).ok_or(Fault::Cut)?;
        let slot = Slot::decode(slot).ok_or(Fault::NoSlot)?;
        Ok(Some(NodePlace::new(page, slot)))
    }

    fn link(&self, shape: &Shape, at: usize, form: u8) -> Result<Option<Link<'a>>, Fault> {
        let Some(child) = self.place(at, form)? else {
            return Ok(None);
        };
        let end = self.link_end(shape, at, form)?;
        let link = (self.body.get(at + place_bytes(form)..end)).ok_or(Fault::Cut)?;
        let (heights, rest) = link.split_at_checked(shape.heights_len).ok_or(Fault::Cut)?;
        let heights = match *heights {
            [left, right] => Heights { left, right },
            _ => Heights::of_short(heights[0]).ok_or(Fault::Heights)?,
        };
        let (&key_len, rest) = rest.split_first().ok_or(Fault::Cut)?;
        let (hash, rest) = rest.split_first_chunk().ok_or(Fault::Cut)?;
        Ok(Some(Link {
            child,
            heights,
            key_len,
            hash,
            aggregate: match self.explicit() {
                true => rest.get(1..).ok_or(Fault::Cut)?,
                false => SHORT_FEATURE,
            },
        }))
    }

    /// The record's bytes, as they lie in its page.
    ///
    /// A record names a record of its own page by the slot alone. So the
    /// bytes are the record in another image of the same page for as long
    /// as every record of the page that this one names has there the slot
    /// it has here ([`SpineBuilder::push_records`]).
    #[inline]
    pub fn bytes(&self) -> &'a [u8] {
        self.body
    }

    /// The slots of the record's page that it names: those of its
    /// children and of the roots it hosts that lie in the page.
    fn places_here(&self) -> Result<impl Iterator<Item = Slot> + 'a, Error> {
        let own = self.own;
        let children = [self.left_child()?, self.right_child()?];
        let roots = match self.hosting()? {
            Hosting::Merks(merks) => Some(merks),
            _ => None,
        };
        let roots = (roots.into_iter())
            .flat_map(|merks| (0..merks.len()).filter_map(move |at| merks.get(at)))
            .filter_map(|merk| merk.root);
        Ok((children.into_iter().flatten())
            .chain(roots)
            .filter(move |place| place.page() == own)
            .map(NodePlace::slot))
    }

    /// The place of each record that this one names: of the left child,
    /// of the right child, and behind them of the root of each Merk that
    /// the record hosts, by the Merk's position; `None` where the record
    /// names none. They are what [`Patch::places`] gives anew.
    ///
    /// The record is passed once, and of its other fields only the
    /// lengths are read that say where these lie. A link or a root in the
    /// form for another page that names the record's own page is refused
    /// ([`Fault::OwnPage`]), and so is a record that names its own slot
    /// ([`Fault::NoRecord`]): whoever follows the places of records that
    /// were read so is not led back to the record it stands at.
    pub fn places(&self) -> Result<[Option<NodePlace>; 2 + MAX_HOSTED], Error> {
        (|| {
            let mut places = [None; 2 + MAX_HOSTED];
            let shape = self.shape()?;
            places[0] = self.place(shape.links_at, shape.forms[0])?;
            let right = self.link_end(&shape, shape.links_at, shape.forms[0])?;
            places[1] = self.place(right, shape.forms[1])?;
            for (place, form) in places.iter().zip(shape.forms) {
                if form == LINK_AWAY && place.is_some_and(|place| place.page() == self.own) {
                    return Err(Fault::OwnPage);
                }
            }
            let here = NodePlace::new(self.own, self.slot);
            if self.flags() & HOSTING == 0 {
                return match places.contains(&Some(here)) {
                    true => Err(Fault::NoRecord),
                    false => Ok(places),
                };
            }
            // Behind the links: the feature where it is written out, the
            // value hash where it is kept, and then what hangs under the
            // node.
            let mut at = self.link_end(&shape, right, shape.forms[1])?;
            if self.explicit() {
                let &len = self.body.get(at).ok_or(Fault::Cut)?;
                at += 1 + usize::from(len);
            }
            if self.flags() & NO_VALUE_HASH == 0 {
                at += 32;
            }
            let (&first, bytes) = (self.body.get(at..))
                .and_then(|hosting| hosting.split_first())
                .ok_or(Fault::Cut)?;
            if first != HANGS {
                read_hosted(first, bytes, self.own, |position, merk| {
                    places[2 + position] = merk.root;
                })?;
            }
            match places.contains(&Some(here)) {
                true => Err(Fault::NoRecord),
                false => Ok(places),
            }
        })()
        .map_err(|fault| self.fail(fault))
    }

    /// The node's identity.
    #[inline]
    pub fn identity(&self) -> Result<Identity, Error> {
        let b = &self.body[2..MERK_LEN_AT];
        match Identity::decode([b[0], b[1], b[2], b[3], b[4]]) {
            Some(identity) => Ok(identity),
            None => Err(self.fail(Fault::NoIdentity)),
        }
    }

    /// The node's key.
    #[inline]
    pub fn key(&self) -> Result<&'a [u8], Error> {
        match self.body.get(HEAD..HEAD + usize::from(self.body[1])) {
            Some(key) => Ok(key),
            None => Err(self.fail(Fault::Cut)),
        }
    }

    /// The place of the left child's record, or `None` where the node has
    /// no left child.
    #[inline]
    pub fn left_child(&self) -> Result<Option<NodePlace>, Error> {
        let place = match self.shape() {
            Ok(shape) => self.place(shape.links_at, shape.forms[0]),
            Err(fault) => Err(fault),
        };
        place.map_err(|fault| self.fail(fault))
    }

    /// The place of the right child's record, or `None` where the node has
    /// no right child.
    #[inline]
    pub fn right_child(&self) -> Result<Option<NodePlace>, Error> {
        let place = (|| {
            let shape = self.shape()?;
            let at = self.link_end(&shape, shape.links_at, shape.forms[0])?;
            self.place(at, shape.forms[1])
        })();
        place.map_err(|fault| self.fail(fault))
    }

    /// The link to the left child.
    pub fn left(&self) -> Result<Option<Link<'a>>, Error> {
        (self.shape())
            .and_then(|shape| self.link(&shape, shape.links_at, shape.forms[0]))
            .map_err(|fault| self.fail(fault))
    }

    /// The link to the right child.
    pub fn right(&self) -> Result<Option<Link<'a>>, Error> {
        (|| {
            let shape = self.shape()?;
            let at = self.link_end(&shape, shape.links_at, shape.forms[0])?;
            self.link(&shape, at, shape.forms[1])
        })()
        .map_err(|fault| self.fail(fault))
    }

    /// The node's feature with its aggregate, in Merk's own bytes.
    pub fn feature(&self) -> Result<&'a [u8], Error> {
        (|| {
            if !self.explicit() {
                return Ok(SHORT_FEATURE);
            }
            let shape = self.shape()?;
            let (at, end) = (self.feature_at(&shape)?, self.value_hash_at(&shape)?);
            self.body.get(at + 1..end).ok_or(Fault::Cut)
        })()
        .map_err(|fault| self.fail(fault))
    }

    /// The hash of the value, or `None` where it is not kept.
    pub fn value_hash(&self) -> Result<Option<&'a Hash>, Error> {
        (|| {
            if self.flags() & NO_VALUE_HASH != 0 {
                return Ok(None);
            }
            let at = self.value_hash_at(&self.shape()?)?;
            let rest = self.body.get(at..).ok_or(Fault::Cut)?;
            rest.first_chunk().map(Some).ok_or(Fault::Cut)
        })()
        .map_err(|fault| self.fail(fault))
    }

    /// The hosting byte of a record that has one, and the bytes of the
    /// Merks behind it.
    fn hosting_bytes(&self, shape: &Shape) -> Result<(u8, &'a [u8]), Fault> {
        let (at, end) = (self.hosting_at(shape)?, self.value_at(shape)?);
        let (&first, bytes) = (self.body.get(at..end))
            .and_then(|hosting| hosting.split_first())
            .ok_or(Fault::Cut)?;
        Ok((first, bytes))
    }

    /// What hangs under the node.
    pub fn hosting(&self) -> Result<Hosting<'a>, Error> {
        (|| {
            if self.flags() & HOSTING == 0 {
                return Ok(Hosting::Nothing);
            }
            let (first, bytes) = self.hosting_bytes(&self.shape()?)?;
            if first == HANGS {
                return Ok(Hosting::Under);
            }
            // Read through once, so that reading a Merk of the list cannot
            // fail.
            read_hosted(first, bytes, self.own, |_, _| ())?;
            Ok(Hosting::Merks(HostedMerks(Hosted::Read {
                first,
                bytes,
                own: self.own,
            })))
        })()
        .map_err(|fault| self.fail(fault))
    }

    /// The value.
    pub fn value(&self) -> Result<Value<'a>, Error> {
        (|| {
            let at = self.value_at(&self.shape()?)?;
            let rest = self.body.get(at..).ok_or(Fault::Cut)?;
            if self.flags() & VALUE_OUTSIDE == 0 {
                if rest.len() > INLINE_VALUE_MAX {
                    return Err(Fault::ValueLength);
                }
                return Ok(Value::Inline(rest));
            }
            read_outside(rest)
        })()
        .map_err(|fault| self.fail(fault))
    }

    fn read_lengths(&self) -> Result<Lengths, Fault> {
        let shape = self.shape()?;
        let (flags, explicit) = (self.flags(), self.explicit());
        let (mut links, mut child_keys, mut aggregates) = (0, 0, 0);
        let mut at = shape.links_at;
        for form in shape.forms {
            if form == LINK_NONE {
                continue;
            }
            // The child's key length stands before its hash.
            let end = at + shape.link_fixed(form);
            let &key_len = self.body.get(end - 33).ok_or(Fault::Cut)?;
            links += 1;
            child_keys += usize::from(key_len);
            at = end;
            if explicit {
                let &len = self.body.get(at).ok_or(Fault::Cut)?;
                aggregates += usize::from(len);
                at += 1 + usize::from(len);
            } else {
                aggregates += 1;
            }
        }
        let mut feature = 1;
        if explicit {
            let &len = self.body.get(at).ok_or(Fault::Cut)?;
            feature = usize::from(len);
            at += 1 + feature;
        }
        if flags & NO_VALUE_HASH == 0 {
            at += 32;
        }
        if flags & HOSTING != 0 {
            at += hosting_len(self.body.get(at..).ok_or(Fault::Cut)?, self.own)?;
        }
        let value = if flags & VALUE_OUTSIDE == 0 {
            self.body.len().checked_sub(at).ok_or(Fault::Cut)?
        } else {
            read_outside(self.body.get(at..).ok_or(Fault::Cut)?)?.len()
        };
        Ok(Lengths {
            links,
            child_keys,
            aggregates,
            feature,
            value,
        })
    }

    /// The lengths that the length of Merk's record of the node is made
    /// from. It reads the lengths and passes over what they are of.
    pub fn lengths(&self) -> Result<Lengths, Error> {
        match self.read_lengths() {
            Ok(lengths) => Ok(lengths),
            Err(fault) => Err(self.fail(fault)),
        }
    }

    /// The length of Merk's own record of the node, which is what a fetch
    /// of the node is charged: two bytes, each link with 35 bytes, the
    /// child's key and the aggregate, the feature, two hashes and the
    /// value.
    ///
    /// It is the two bytes the record stores for it, which the builder
    /// alone fills and [`Self::node`] checks against the record's own
    /// lengths. A length of 65,535 bytes or more is not stored and is made
    /// from those lengths here.
    #[inline(always)]
    pub fn merk_record_len(&self) -> Result<u64, Error> {
        let stored = u16::from_le_bytes([self.body[MERK_LEN_AT], self.body[MERK_LEN_AT + 1]]);
        if stored != BY_ARITHMETIC {
            return Ok(u64::from(stored));
        }
        self.other_merk_record_len()
    }

    /// The length of Merk's own record of the node as the record's own
    /// lengths give it: what the stored length is checked against.
    ///
    /// It reads the record's first byte and the lengths that the record
    /// holds, and passes over what they are of.
    #[inline(always)]
    pub fn merk_record_len_by_arithmetic(&self) -> Result<u64, Error> {
        match self.short_merk_record_len() {
            Some(len) => Ok(len),
            None => self.other_merk_record_len(),
        }
    }

    /// [`Self::merk_record_len_by_arithmetic`] of a record with heights of one byte, at
    /// most one hosted Merk and a value in the record or of under 16 KiB,
    /// or `None` for any other record and for one that is cut.
    #[inline(always)]
    fn short_merk_record_len(&self) -> Option<u64> {
        let body = self.body;
        let &[flags, key_len] = body.first_chunk()?;
        let links = LINKS[usize::from(flags & (LINK_BITS | (LINK_BITS << RIGHT_SHIFT)))];
        if links.merk_bare == 0 {
            return None;
        }
        let explicit = flags & FEATURES != 0;
        let links_at = HEAD + usize::from(key_len);
        let mut len = usize::from(links.merk_bare);
        // What the aggregates that are written out add before a field.
        let mut shift = 0;
        if links.key_at[0] != 0 {
            let key_at = links_at + usize::from(links.key_at[0]);
            len += usize::from(*body.get(key_at)?);
            if explicit {
                let aggregate = usize::from(*body.get(key_at + CHILD_KEY_TO_END)?);
                len += aggregate;
                shift = 1 + aggregate;
            }
        }
        if links.key_at[1] != 0 {
            let key_at = links_at + usize::from(links.key_at[1]) + shift;
            len += usize::from(*body.get(key_at)?);
            if explicit {
                let aggregate = usize::from(*body.get(key_at + CHILD_KEY_TO_END)?);
                len += aggregate;
                shift += 1 + aggregate;
            }
        }
        let mut at = links_at + usize::from(links.len) + shift;
        if explicit {
            let feature = usize::from(*body.get(at)?);
            len += feature;
            at += 1 + feature;
        } else {
            len += usize::from(links.merk_short);
        }
        if flags & NO_VALUE_HASH == 0 {
            at += 32;
        }
        if flags & HOSTING != 0 {
            let &first = body.get(at)?;
            if first & (HOSTED_COUNT | HANGS) != 1 {
                return None;
            }
            let root = (first >> FIRST_SHIFT) & (MERK_ROOT | MERK_AWAY);
            match ONE_MERK[usize::from(root)] {
                0 => return None,
                hosting => at += usize::from(hosting),
            }
        }
        if flags & VALUE_OUTSIDE == 0 {
            return Some((len + body.len().checked_sub(at)?) as u64);
        }
        // The value's page, its length in the two bytes that a length of
        // under 16 KiB has, and its kind.
        let &[a, b, c, d, low, high, _, _] = <&[u8; 8]>::try_from(body.get(at..)?).ok()?;
        let value = usize::from(low & 0x7F) | usize::from(high) << 7;
        if u32::from_le_bytes([a, b, c, d]) == 0
            || low & 0x80 == 0
            || high & 0x80 != 0
            || value <= INLINE_VALUE_MAX
        {
            return None;
        }
        Some((len + value) as u64)
    }

    /// [`Self::merk_record_len_by_arithmetic`] of any record: from each of
    /// its lengths.
    #[cold]
    fn other_merk_record_len(&self) -> Result<u64, Error> {
        let lengths = self.lengths()?;
        Ok(lengths.merk_record_len())
    }

    /// Checks that the record is in the one form a record has, beyond what
    /// reading each of its fields checks.
    fn check(&self, node: &Node<'a>) -> Result<(), Fault> {
        let shape = self.shape()?;
        // The heights are written out only where one pair has no one byte.
        if shape.heights_len == 2 && node.heights_len() == 1 {
            return Err(Fault::Heights);
        }
        // A link in the form for another page names another page.
        for (link, form) in [node.left, node.right].iter().zip(shape.forms) {
            if form == LINK_AWAY && link.is_some_and(|link| link.child.page() == self.own) {
                return Err(Fault::OwnPage);
            }
        }
        if self.explicit() && node.short_features() {
            return Err(Fault::Features);
        }
        // The stored length of Merk's record is the one the record's own
        // lengths give.
        let stored = [self.body[MERK_LEN_AT], self.body[MERK_LEN_AT + 1]];
        let made = self.read_lengths()?.merk_record_len();
        if stored != stored_merk_len(made).to_le_bytes() {
            return Err(Fault::MerkLength);
        }
        if let Hosting::Merks(merks) = node.hosting {
            // A root in the form for another page names another page.
            let (first, bytes) = self.hosting_bytes(&shape)?;
            let mut fields = Fields::new(bytes);
            for position in 0..merks.len() {
                let flags = match position {
                    0 => (first >> FIRST_SHIFT) & MERK_BITS,
                    _ => fields.byte()?,
                };
                let merk = HostedMerk::read(&mut fields, flags, self.own)?;
                if flags & MERK_AWAY != 0 && merk.root.is_some_and(|root| root.page() == self.own) {
                    return Err(Fault::OwnPage);
                }
            }
        }
        Ok(())
    }

    /// All of the record as the node a builder is given, checked to be in
    /// the one form a record has.
    pub fn node(&self) -> Result<Node<'a>, Error> {
        // A value hash is left out only of a record that holds its value.
        if self.flags() & NO_VALUE_HASH != 0 && self.flags() & VALUE_OUTSIDE != 0 {
            return Err(self.fail(Fault::ValueHash));
        }
        let node = Node {
            identity: self.identity()?,
            key: self.key()?,
            left: self.left()?,
            right: self.right()?,
            feature: self.feature()?,
            value_hash: self.value_hash()?,
            hosting: self.hosting()?,
            value: self.value()?,
        };
        match self.check(&node) {
            Ok(()) => Ok(node),
            Err(fault) => Err(self.fail(fault)),
        }
    }
}

impl std::fmt::Debug for SpineRecord<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.node() {
            Ok(node) => node.fmt(f),
            Err(error) => error.fmt(f),
        }
    }
}

/// A set of slots of one page.
#[derive(Clone, Copy, Default)]
struct Slots([u64; 4]);

impl Slots {
    fn insert(&mut self, slot: Slot) {
        self.0[slot.index() / 64] |= 1 << (slot.index() % 64);
    }

    fn insert_all(&mut self, other: &Self) {
        for (mine, theirs) in self.0.iter_mut().zip(other.0) {
            *mine |= theirs;
        }
    }

    fn is_within(&self, other: &Self) -> bool {
        (self.0.iter().zip(other.0)).all(|(mine, theirs)| mine & !theirs == 0)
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
    number: PageNumber,
}

impl<'a> SpinePage<'a> {
    /// Takes `bytes` as the spine page with the number `number` that was
    /// read from `place`.
    ///
    /// Checks the length, the checksum with the place, the kind and the
    /// number: nothing that depends on how many records the page holds. A
    /// record is checked when it is read.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(page.number().get(), number.get())?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again.
    ///
    /// Checks the kind and that the page has a slot and a number. Given
    /// any other bytes it answers with an error, or with a page whose
    /// records are checked as they are read, like any page's.
    #[inline]
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        expect_kind(image, PageKind::Spine)?;
        if image[1] == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        let Some(number) = PageNumber::new(u32_at(image, 2)) else {
            return Err(Error::Page(Fault::NoPage));
        };
        Ok(Self { image, number })
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        self.number
    }

    /// How many slots the page's directory has, free ones among them.
    #[inline]
    pub fn slots(&self) -> usize {
        usize::from(self.image[1])
    }

    #[inline]
    fn directory_end(&self) -> usize {
        HEADER + SLOT_ENTRY * self.slots()
    }

    #[inline]
    fn offset(&self, index: usize) -> usize {
        usize::from(u16_at(self.image, HEADER + SLOT_ENTRY * index))
    }

    /// The bytes of the record in `slot`, or `None` where the slot is free
    /// or the page has no such slot.
    #[inline]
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
        let mut end = BODY_END;
        let mut below = index;
        while below > 0 {
            below -= 1;
            let offset = self.offset(below);
            if offset != 0 {
                end = offset;
                break;
            }
        }
        // A record begins behind the directory and before its end, which is
        // at most where the checksum begins.
        match self.image[..BODY_END].get(start..end) {
            Some(body) if start >= self.directory_end() && !body.is_empty() => Ok(Some(body)),
            _ => Err(Error::Record {
                at: slot.encode(),
                fault: Fault::Offset,
            }),
        }
    }

    /// The record in `slot`, or `None` where the slot is free or the page
    /// has no such slot.
    ///
    /// Nothing of the record is read yet but where it lies: each field is
    /// found and checked when it is asked for, in the page's own bytes.
    #[inline]
    pub fn record(&self, slot: Slot) -> Result<Option<SpineRecord<'a>>, Error> {
        match self.body(slot) {
            Ok(Some(body)) if body.len() >= HEAD => Ok(Some(SpineRecord {
                body,
                own: self.number,
                slot,
            })),
            Ok(Some(_)) => Err(Error::Record {
                at: slot.encode(),
                fault: Fault::Cut,
            }),
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The node in `slot` with all its fields, checked to be in the one
    /// form a record has, or `None` where the slot is free or the page has
    /// no such slot.
    pub fn node(&self, slot: Slot) -> Result<Option<Node<'a>>, Error> {
        self.record(slot)?.map(|record| record.node()).transpose()
    }

    /// Goes from the record in `from` towards `key`, by the links that stay
    /// in this page, and says where the way ended.
    ///
    /// It reads of each record it passes the key and the place of the
    /// child on the key's side.
    pub fn find(&self, from: Slot, key: &[u8]) -> Result<Found, Error> {
        self.find_with(from, key, |_| Ok(()))
    }

    /// Goes as [`Self::find`] goes and shows `passed` each record on the
    /// way, the one the way ends at too, before anything of the record is
    /// read. An error of `passed` ends the way.
    #[inline(always)]
    pub fn find_with(
        &self,
        from: Slot,
        key: &[u8],
        mut passed: impl FnMut(&SpineRecord<'a>) -> Result<(), Error>,
    ) -> Result<Found, Error> {
        let mut slot = from;
        // A way that passes more records than the page has slots goes round.
        for _ in 0..=self.slots() {
            let Some(record) = self.record(slot)? else {
                return Err(Error::Record {
                    at: slot.encode(),
                    fault: Fault::NoRecord,
                });
            };
            passed(&record)?;
            let child = match key.cmp(record.key()?) {
                std::cmp::Ordering::Equal => return Ok(Found::Here(slot)),
                std::cmp::Ordering::Less => record.left_child()?,
                std::cmp::Ordering::Greater => record.right_child()?,
            };
            match child {
                None => return Ok(Found::Nowhere(slot)),
                Some(child) if child.page() != self.number => return Ok(Found::Elsewhere(child)),
                Some(child) if child.slot() == slot => return Err(Error::Page(Fault::Cycle)),
                Some(child) => slot = child.slot(),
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
        let (slots, own) = (self.slots(), self.number);
        if self.offset(slots - 1) == 0 {
            return Err(Error::Page(Fault::FreeLastSlot));
        }
        let (mut used, mut named) = (Slots::default(), Slots::default());
        let mut low = BODY_END;
        for slot in (0..slots).filter_map(Slot::new) {
            let Some(node) = self.node(slot)? else {
                continue;
            };
            used.insert(slot);
            low = self.offset(slot.index());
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

/// What a record that goes into an image by its bytes has anew
/// ([`SpineBuilder::push_patched`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patch<'a> {
    /// The place that each record has now which the record names: the
    /// left child, the right child, and behind them the root of each
    /// Merk that the record hosts, by the Merk's position. `None` where
    /// the record names none.
    pub places: [Option<NodePlace>; 2 + MAX_HOSTED],
    /// The left child's hash, where it is another.
    pub left_hash: Option<&'a Hash>,
    /// The right child's hash, where it is another.
    pub right_hash: Option<&'a Hash>,
    /// The hash of the value, where it is another.
    pub value_hash: Option<&'a Hash>,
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

    /// Puts the records that `page`, another image of this page, holds
    /// in the slots from `first` to `last` into the same slots, by their
    /// bytes ([`SpineRecord::bytes`]). Both slots hold a record there, and
    /// a slot between them that holds none stays free.
    ///
    /// The records are not taken apart and not held to their form: they
    /// are the records that were read. Whoever puts them says that every
    /// record of the page that one of them names by a slot has that slot
    /// in this image too. A debug build reads the slots that each names
    /// and holds them as for a node that is put ([`Self::finish`]); a
    /// release build does not look at the records. An image of a page
    /// with another number is refused ([`Error::WrongNumber`]). The slots
    /// and the room are held as in [`Self::push`], and the builder is as
    /// it was after a refusal.
    pub fn push_records(
        &mut self,
        page: &SpinePage<'_>,
        first: Slot,
        last: Slot,
    ) -> Result<(), Error> {
        let fail = |slot: Slot, fault| Error::Record {
            at: slot.encode(),
            fault,
        };
        if page.number != self.number {
            return Err(Error::WrongNumber {
                found: page.number.get(),
                expected: self.number.get(),
            });
        }
        if first > last || self.room_at(first).is_none() {
            return Err(fail(first, Fault::Order));
        }
        let room = self.room_at(last).ok_or(fail(last, Fault::Order))?;
        // The records lie one behind another, from where the first ends
        // down to where the last begins.
        let top = page.body(first)?.ok_or(fail(first, Fault::NoRecord))?;
        page.body(last)?.ok_or(fail(last, Fault::NoRecord))?;
        let high = page.offset(first.index()) + top.len();
        let low = page.offset(last.index());
        let slots = || (first.index()..=last.index()).filter_map(Slot::new);
        let mut above = high;
        for slot in slots() {
            let offset = page.offset(slot.index());
            if offset == 0 {
                continue;
            }
            if offset >= above || offset < low {
                return Err(fail(slot, Fault::Offset));
            }
            above = offset;
        }
        let len = high - low;
        if len > room {
            return Err(Error::PageFull);
        }
        let mut named = Slots::default();
        if cfg!(debug_assertions) {
            for slot in slots() {
                let Some(record) = page.record(slot)? else {
                    continue;
                };
                for target in record.places_here()? {
                    if target == slot {
                        return Err(fail(slot, Fault::NoRecord));
                    }
                    named.insert(target);
                }
            }
        }
        let start = self.low - len;
        self.image[start..self.low].copy_from_slice(&page.image[low..high]);
        for slot in slots() {
            let offset = page.offset(slot.index());
            if offset == 0 {
                continue;
            }
            let entry = HEADER + SLOT_ENTRY * slot.index();
            let now = (offset - low + start) as u16;
            self.image[entry..entry + SLOT_ENTRY].copy_from_slice(&now.to_le_bytes());
            self.used.insert(slot);
        }
        self.low = start;
        self.slots = last.index() + 1;
        self.named.insert_all(&named);
        Ok(())
    }

    /// Puts into `slot` the record `record`, of an image of this page or
    /// of another, by its bytes, with the places and the hashes of
    /// `patch` in the stead of its own.
    ///
    /// What is written is the record that [`Self::push`] writes for the
    /// node that `record` reads as with those places and hashes. A place
    /// in this page takes one byte and one in another page five, so the
    /// record may be longer or shorter than it was. The patch gives a
    /// place for each record that `record` names and for no other
    /// ([`Fault::LinkForm`] for a child, [`Fault::Hosting`] for a root),
    /// and a hash only for a link that the record has and for a value
    /// hash that it keeps ([`Fault::LinkForm`], [`Fault::ValueHash`]).
    ///
    /// Of the record it reads where its fields lie, the places that it
    /// names, and the Merks that it hosts: a record whose lengths lead
    /// past its end, that names no page or no slot, that names its own
    /// page in the form for another, or whose hosting has no form is
    /// refused by the fault's name. Its other bytes go as they are and
    /// are not held to their form: with the places it had and no hash, a
    /// record that is not refused is written byte for byte as it was. The
    /// slot and the room are held as in [`Self::push`], and the builder
    /// is as it was after a refusal.
    pub fn push_patched(
        &mut self,
        slot: Slot,
        record: &SpineRecord<'_>,
        patch: &Patch<'_>,
    ) -> Result<(), Error> {
        let fail = |fault| Error::Record {
            at: slot.encode(),
            fault,
        };
        let room = self.room_at(slot).ok_or(fail(Fault::Order))?;
        let (own, body, flags) = (self.number, record.body, record.flags());
        let here = NodePlace::new(own, slot);
        if patch.places.iter().flatten().any(|&place| place == here) {
            return Err(fail(Fault::NoRecord));
        }
        // Where the parts of the record lie: each begins where the one
        // before it ends.
        let shape = record.shape().map_err(fail)?;
        let links_at = shape.links_at;
        let right_at = (record.link_end(&shape, links_at, shape.forms[0])).map_err(fail)?;
        let feature_at = (record.link_end(&shape, right_at, shape.forms[1])).map_err(fail)?;
        let value_hash_at = record.value_hash_at(&shape).map_err(fail)?;
        let hosting_at = record.hosting_at(&shape).map_err(fail)?;
        let value_at = record.value_at(&shape).map_err(fail)?;
        if value_at > body.len() {
            return Err(fail(Fault::Cut));
        }
        // The forms of the links as they are now, and how long the record
        // is with them. A link that the record has names a place, and one
        // in the form for another page names another page: what a record
        // says in another form than its one is not written on.
        let mut forms = [LINK_NONE; 2];
        let mut len = body.len();
        for (side, now) in forms.iter_mut().enumerate() {
            let was_at = [links_at, right_at][side];
            *now = match (shape.forms[side], patch.places[side]) {
                (LINK_NONE, None) => LINK_NONE,
                (LINK_NONE, Some(_)) | (_, None) => return Err(fail(Fault::LinkForm)),
                (form, Some(place)) => {
                    let was = record.place(was_at, form).map_err(fail)?;
                    if form == LINK_AWAY && was.is_some_and(|was| was.page() == record.own) {
                        return Err(fail(Fault::OwnPage));
                    }
                    let now = if place.page() == own {
                        LINK_HERE
                    } else {
                        LINK_AWAY
                    };
                    len = len + place_bytes(now) - place_bytes(form);
                    now
                }
            };
        }
        let hashes = [patch.left_hash, patch.right_hash];
        if (0..2).any(|side| hashes[side].is_some() && forms[side] == LINK_NONE) {
            return Err(fail(Fault::LinkForm));
        }
        if patch.value_hash.is_some() && flags & NO_VALUE_HASH != 0 {
            return Err(fail(Fault::ValueHash));
        }
        // The Merks that it hosts, each with its root where the root is
        // now.
        let mut merks = [HostedMerk {
            tree_type: 0,
            generation: Generation::MIN,
            root: None,
            unlinked: false,
            own_value_pages: false,
        }; MAX_HOSTED];
        let mut hosted = 0;
        if flags & HOSTING != 0 {
            let (first, bytes) = record.hosting_bytes(&shape).map_err(fail)?;
            if first != HANGS {
                read_hosted(first, bytes, record.own, |position, merk| {
                    merks[position] = merk;
                })
                .map_err(fail)?;
                hosted = usize::from(first & HOSTED_COUNT);
            }
        }
        for (position, &place) in patch.places[2..].iter().enumerate() {
            let old = match position < hosted {
                true => merks[position].root,
                false => None,
            };
            match (old, place) {
                (None, None) => {}
                (Some(old), Some(place)) => {
                    len = len + place_len(place, own) - place_len(old, record.own);
                    merks[position].root = Some(place);
                }
                _ => return Err(fail(Fault::Hosting)),
            }
        }
        if len > room {
            return Err(Error::PageFull);
        }
        let start = self.low - len;
        let out = &mut self.image[start..self.low];
        // Its head and its key, with the forms of the links where they
        // stand: in the first byte, or behind the key where the heights
        // are written out.
        out[..links_at].copy_from_slice(&body[..links_at]);
        let both = forms[0] | (forms[1] << RIGHT_SHIFT);
        match shape.heights_len {
            1 => out[0] = (flags & !(LINK_BITS | (LINK_BITS << RIGHT_SHIFT))) | both,
            _ => out[links_at - 1] = both,
        }
        // Each link: its place as it is now, and behind it the bytes it
        // had, with its hash where that is another.
        let mut at = links_at;
        let links = [(links_at, right_at), (right_at, feature_at)];
        for (side, (from, to)) in links.into_iter().enumerate() {
            let Some(place) = patch.places[side] else {
                continue;
            };
            at += put_place(place, own, &mut out[at..]);
            let rest = &body[from + place_bytes(shape.forms[side])..to];
            out[at..at + rest.len()].copy_from_slice(rest);
            if let Some(hash) = hashes[side] {
                let hash_at = at + shape.heights_len + 1;
                out[hash_at..hash_at + 32].copy_from_slice(hash);
            }
            at += rest.len();
        }
        // The feature and the value hash.
        let between = &body[feature_at..hosting_at];
        out[at..at + between.len()].copy_from_slice(between);
        if let Some(hash) = patch.value_hash {
            let hash_at = at + (value_hash_at - feature_at);
            out[hash_at..hash_at + 32].copy_from_slice(hash);
        }
        at += between.len();
        // What hangs under it, and the value.
        if flags & HOSTING != 0 {
            at += match HostedMerks::new(&merks[..hosted]) {
                Some(merks) => Hosting::Merks(merks).write(own, &mut out[at..]),
                None => Hosting::Under.write(own, &mut out[at..]),
            };
        }
        let value = &body[value_at..];
        if out.len() - at != value.len() {
            // The lengths above do not meet: nothing of the record stays.
            out.fill(0);
            return Err(fail(Fault::Cut));
        }
        out[at..].copy_from_slice(value);
        let entry = HEADER + SLOT_ENTRY * slot.index();
        self.image[entry..entry + SLOT_ENTRY].copy_from_slice(&(start as u16).to_le_bytes());
        self.low = start;
        self.slots = slot.index() + 1;
        self.used.insert(slot);
        for place in patch.places.iter().flatten() {
            if place.page() == own {
                self.named.insert(place.slot());
            }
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
