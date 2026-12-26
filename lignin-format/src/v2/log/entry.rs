//! The entries of a commit group of the new store's log.

use super::super::{
    error::Fault,
    ids::{Counter, Generation, Identity, NodePlace, Slot},
    list::{Adopted, Item},
    page::{put_varint, Fields, Hash},
    rows::{Columns, EntryHead, Row, ROOT, UNHOSTED, UNLINKED},
    spine::{Heights, ValueKind, MAX_HOSTED, SHORT_FEATURE},
};

pub use super::super::rows::Prefix;

const COUNTER: u8 = 16;
const MERK: u8 = 17;
const RECORD: u8 = 18;
const CHANGE: u8 = 19;
const REMOVED: u8 = 20;
const VALUE_BYTES: u8 = 21;
const FLAT_PUT: u8 = 22;
const FLAT_REMOVE: u8 = 23;
const ADOPTED: u8 = 24;
const NAMESPACE: u8 = 25;
const DROPPED: u8 = 26;
const BASE_MERK: u8 = 27;
const UNHOSTED_MERK: u8 = 28;

// The flags of a record.
const LEFT: u8 = 1;
const RIGHT: u8 = 1 << 1;
const KEPT: u8 = 1 << 2;
const NO_VALUE_HASH: u8 = 1 << 3;
const FEATURES: u8 = 1 << 4;
const HOSTING: u8 = 1 << 5;
const GOES_ON: u8 = 1 << 6;

// The hosting byte and the flags of a hosted Merk.
const HANGS: u8 = 1 << 7;
const MERK_ROOT: u8 = 1;
const MERK_UNLINKED: u8 = 1 << 1;
const MERK_BITS: u8 = 0b11;

/// A place as a hint, in five bytes: zeros where there is none.
fn put_hint(hint: Option<NodePlace>, out: &mut Vec<u8>) {
    out.extend_from_slice(&hint.map_or([0; 5], NodePlace::encode));
}

/// Reads a hint. Five zero bytes are none; a slot without a page and the
/// byte that is no slot are refused.
fn read_hint(fields: &mut Fields<'_>) -> Result<Option<NodePlace>, Fault> {
    let bytes: &[u8; 5] = fields.array()?;
    if *bytes == [0; 5] {
        return Ok(None);
    }
    let fault = match Slot::decode(bytes[4]) {
        Some(_) => Fault::NoPage,
        None => Fault::NoSlot,
    };
    NodePlace::decode(*bytes).map(Some).ok_or(fault)
}

fn read_identity(fields: &mut Fields<'_>) -> Result<Identity, Fault> {
    Identity::decode(*fields.array()?).ok_or(Fault::NoIdentity)
}

fn put_varint_to(value: u32, out: &mut Vec<u8>) {
    let mut bytes = [0; 5];
    let len = put_varint(&mut bytes, value);
    out.extend_from_slice(&bytes[..len]);
}

/// Bytes behind a length of one byte: a key, an aggregate, a feature.
fn short<'a>(fields: &mut Fields<'a>) -> Result<&'a [u8], Fault> {
    let len = fields.byte()?;
    fields.take(usize::from(len))
}

fn put_short(bytes: &[u8], fault: Fault, out: &mut Vec<u8>) -> Result<(), Fault> {
    out.push(u8::try_from(bytes.len()).map_err(|_| fault)?);
    out.extend_from_slice(bytes);
    Ok(())
}

/// A link of a record in the log: the child by its identity and its key,
/// with its place as a hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLink<'a> {
    /// The child.
    pub child: Identity,
    /// Where the child's record lay when the entry was written, or `None`
    /// for a child that had no page.
    pub hint: Option<NodePlace>,
    /// The child's key.
    pub key: &'a [u8],
    /// The child's hash.
    pub hash: &'a Hash,
    /// The heights of the child's two subtrees.
    pub heights: Heights,
    /// The aggregate of the subtree under the child, in Merk's own bytes.
    pub aggregate: &'a [u8],
}

/// A Merk that a node hosts, as a record in the log names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogMerk {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The generation of the subtree.
    pub generation: Generation,
    /// The Merk's root with its place as a hint, or `None` for a Merk
    /// with no node.
    pub root: Option<(Identity, Option<NodePlace>)>,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
}

impl LogMerk {
    fn write(&self, out: &mut Vec<u8>) {
        let flags =
            (u8::from(self.root.is_some()) * MERK_ROOT) | (u8::from(self.unlinked) * MERK_UNLINKED);
        out.extend_from_slice(&[flags, self.tree_type]);
        out.extend_from_slice(&self.generation.encode());
        if let Some((root, hint)) = self.root {
            out.extend_from_slice(&root.encode());
            put_hint(hint, out);
        }
    }

    fn read(fields: &mut Fields<'_>) -> Result<Self, Fault> {
        let flags = fields.byte()?;
        if flags & !MERK_BITS != 0 {
            return Err(Fault::HostedFlags);
        }
        Ok(Self {
            tree_type: fields.byte()?,
            generation: Generation::decode(*fields.array()?).ok_or(Fault::NoGeneration)?,
            root: match flags & MERK_ROOT {
                0 => None,
                _ => Some((read_identity(fields)?, read_hint(fields)?)),
            },
            unlinked: flags & MERK_UNLINKED != 0,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Merks<'a> {
    Given(&'a [LogMerk]),
    Read { count: u8, bytes: &'a [u8] },
}

/// The Merks a node hosts, by position: one to four.
///
/// They are a list that a writer is given, or the bytes of an entry, read
/// where they lie.
#[derive(Debug, Clone, Copy)]
pub struct LogMerks<'a>(Merks<'a>);

impl<'a> LogMerks<'a> {
    /// The Merks `merks`, or `None` for none and for more than four.
    pub const fn new(merks: &'a [LogMerk]) -> Option<Self> {
        match merks.len() {
            1..=MAX_HOSTED => Some(Self(Merks::Given(merks))),
            _ => None,
        }
    }

    /// How many Merks.
    pub const fn len(&self) -> usize {
        match self.0 {
            Merks::Given(merks) => merks.len(),
            Merks::Read { count, .. } => count as usize,
        }
    }

    /// Whether there is none: never, of a node that hosts.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The Merks, in their order.
    pub fn iter(&self) -> impl Iterator<Item = LogMerk> + 'a {
        let (given, mut fields, count) = match self.0 {
            Merks::Given(merks) => (merks, Fields::new(&[]), 0),
            Merks::Read { count, bytes } => (&[][..], Fields::new(bytes), count),
        };
        let read = (0..count).map_while(move |_| LogMerk::read(&mut fields).ok());
        given.iter().copied().chain(read)
    }
}

impl PartialEq for LogMerks<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for LogMerks<'_> {}

/// What hangs under a node, as a record in the log says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogHosting<'a> {
    /// Nothing.
    Nothing,
    /// Something hangs under the node though its element is no tree.
    Under,
    /// The Merks the node hosts.
    Merks(LogMerks<'a>),
}

impl<'a> LogHosting<'a> {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Nothing => {}
            Self::Under => out.push(HANGS),
            Self::Merks(merks) => {
                out.push(merks.len() as u8);
                merks.iter().for_each(|merk| merk.write(out));
            }
        }
    }

    fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        let count = fields.byte()?;
        if count == HANGS {
            return Ok(Self::Under);
        }
        if count == 0 || usize::from(count) > MAX_HOSTED {
            return Err(Fault::Hosting);
        }
        let bytes = fields.rest();
        for _ in 0..count {
            LogMerk::read(fields)?;
        }
        let bytes = &bytes[..bytes.len() - fields.rest().len()];
        Ok(Self::Merks(LogMerks(Merks::Read { count, bytes })))
    }
}

/// The value of a record in the log, or of a flat record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogValue<'a> {
    /// The value's bytes are stated: `here` are its first bytes, all of
    /// them unless the value is longer than its entry may be. The rest
    /// follows in entries of value bytes.
    Stated {
        /// The length of the whole value.
        len: u32,
        /// The bytes of the value that this entry holds.
        here: &'a [u8],
    },
    /// The value is the one that the next older entry of the node states,
    /// or that the node's record in its page has.
    Kept {
        /// The value's length.
        len: u32,
        /// The kind of the element, in the bytes its writer gives it.
        kind: ValueKind,
    },
}

impl<'a> LogValue<'a> {
    /// A value that is stated whole.
    pub const fn whole(value: &'a [u8]) -> Self {
        Self::Stated {
            len: value.len() as u32,
            here: value,
        }
    }

    /// The length of the whole value.
    pub const fn len(&self) -> u32 {
        match self {
            Self::Stated { len, .. } | Self::Kept { len, .. } => *len,
        }
    }

    /// Whether the value has no byte.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many bytes of the value follow in entries of value bytes.
    pub const fn missing(&self) -> u32 {
        match self {
            Self::Stated { len, here } => len.saturating_sub(here.len() as u32),
            Self::Kept { .. } => 0,
        }
    }

    /// Writes a stated value: its length, how many bytes are here where
    /// that is not all of them, and the bytes.
    fn write_stated(len: u32, here: &[u8], out: &mut Vec<u8>) -> Result<(), Fault> {
        if here.len() as u64 > u64::from(len) {
            return Err(Fault::ValueLength);
        }
        put_varint_to(len, out);
        if (here.len() as u64) < u64::from(len) {
            out.extend_from_slice(&(here.len() as u32).to_le_bytes());
        }
        out.extend_from_slice(here);
        Ok(())
    }

    fn read_stated(fields: &mut Fields<'a>, goes_on: bool) -> Result<Self, Fault> {
        let len = fields.varint()?;
        let here = match goes_on {
            false => len,
            true => fields.u32()?,
        };
        // A value that goes on has bytes left for the entries behind.
        if goes_on && here >= len {
            return Err(Fault::ValueLength);
        }
        Ok(Self::Stated {
            len,
            here: fields.take(here as usize)?,
        })
    }
}

/// The whole record of a node, as a commit group states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRecord<'a> {
    /// The node.
    pub identity: Identity,
    /// Where the node's record lay when the entry was written, or `None`
    /// for a node that had no page.
    pub hint: Option<NodePlace>,
    /// The node's key.
    pub key: &'a [u8],
    /// The link to the left child.
    pub left: Option<LogLink<'a>>,
    /// The link to the right child.
    pub right: Option<LogLink<'a>>,
    /// The node's feature with its aggregate, in Merk's own bytes.
    pub feature: &'a [u8],
    /// The hash of the value, or `None` where it is made from the value,
    /// which the record then states.
    pub value_hash: Option<&'a Hash>,
    /// What hangs under the node.
    pub hosting: LogHosting<'a>,
    /// The value.
    pub value: LogValue<'a>,
}

impl<'a> LogRecord<'a> {
    fn links(&self) -> impl Iterator<Item = &LogLink<'a>> {
        self.left.iter().chain(self.right.iter())
    }

    /// Whether the feature and every aggregate are the one byte zero.
    fn short_features(&self) -> bool {
        self.feature == SHORT_FEATURE && self.links().all(|link| link.aggregate == SHORT_FEATURE)
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        let explicit = !self.short_features();
        let kept = matches!(self.value, LogValue::Kept { .. });
        // A value hash is left out only of a record that states its value.
        if kept && self.value_hash.is_none() {
            return Err(Fault::ValueHash);
        }
        let hosts = !matches!(self.hosting, LogHosting::Nothing);
        let flags = (u8::from(self.left.is_some()) * LEFT)
            | (u8::from(self.right.is_some()) * RIGHT)
            | (u8::from(kept) * KEPT)
            | (u8::from(self.value_hash.is_none()) * NO_VALUE_HASH)
            | (u8::from(explicit) * FEATURES)
            | (u8::from(hosts) * HOSTING)
            | (u8::from(self.value.missing() != 0) * GOES_ON);
        out.extend_from_slice(&self.identity.encode());
        put_hint(self.hint, out);
        out.push(flags);
        put_short(self.key, Fault::KeyLength, out)?;
        for link in self.links() {
            out.extend_from_slice(&link.child.encode());
            put_hint(link.hint, out);
            put_short(link.key, Fault::KeyLength, out)?;
            out.extend_from_slice(link.hash);
            out.extend_from_slice(&[link.heights.left, link.heights.right]);
            if explicit {
                put_short(link.aggregate, Fault::Features, out)?;
            }
        }
        if explicit {
            put_short(self.feature, Fault::Features, out)?;
        }
        if let Some(hash) = self.value_hash {
            out.extend_from_slice(hash);
        }
        self.hosting.write(out);
        match self.value {
            LogValue::Stated { len, here } => LogValue::write_stated(len, here, out),
            LogValue::Kept { len, kind } => {
                put_varint_to(len, out);
                out.extend_from_slice(&kind.0);
                Ok(())
            }
        }
    }

    fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        let identity = read_identity(fields)?;
        let hint = read_hint(fields)?;
        let flags = fields.byte()?;
        if flags & 0x80 != 0 {
            return Err(Fault::Reserved);
        }
        if flags & KEPT != 0 && flags & (NO_VALUE_HASH | GOES_ON) != 0 {
            return Err(Fault::ValueHash);
        }
        let explicit = flags & FEATURES != 0;
        let key = short(fields)?;
        let mut link = |present: bool| -> Result<Option<LogLink<'a>>, Fault> {
            if !present {
                return Ok(None);
            }
            let child = read_identity(fields)?;
            let hint = read_hint(fields)?;
            let key = short(fields)?;
            let hash = fields.array()?;
            let [left, right] = *fields.array()?;
            let aggregate = match explicit {
                true => short(fields)?,
                false => SHORT_FEATURE,
            };
            Ok(Some(LogLink {
                child,
                hint,
                key,
                hash,
                heights: Heights { left, right },
                aggregate,
            }))
        };
        let left = link(flags & LEFT != 0)?;
        let right = link(flags & RIGHT != 0)?;
        let feature = match explicit {
            true => short(fields)?,
            false => SHORT_FEATURE,
        };
        let value_hash = match flags & NO_VALUE_HASH {
            0 => Some(fields.array()?),
            _ => None,
        };
        let hosting = match flags & HOSTING {
            0 => LogHosting::Nothing,
            _ => LogHosting::read(fields)?,
        };
        let value = match flags & KEPT {
            0 => LogValue::read_stated(fields, flags & GOES_ON != 0)?,
            _ => LogValue::Kept {
                len: fields.varint()?,
                kind: ValueKind(*fields.array()?),
            },
        };
        let record = Self {
            identity,
            hint,
            key,
            left,
            right,
            feature,
            value_hash,
            hosting,
            value,
        };
        // Written out though the short form says it: not the one form.
        if explicit && record.short_features() {
            return Err(Fault::Features);
        }
        Ok(record)
    }
}

/// What a commit changed of a node whose record it did not write whole:
/// each field that is `Some` replaces the node's.
///
/// An entry that names nothing but hashes is *hash-only*
/// ([`Self::hash_only`]): the record of the node is as it was but for them.
/// One that names heights, an aggregate or the feature is an *edit of the
/// record*: an aggregate is a number of varying length in Merk's record, so
/// such an entry can change the length that a fetch of the node is charged,
/// and whoever holds the changes in memory keeps it with the records and
/// not with the hashes.
///
/// The entry states what this commit changed and no more: the newest
/// state of the node is this entry laid over the older entries of the same
/// identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change<'a> {
    /// The node.
    pub identity: Identity,
    /// Where the node's record lay when the entry was written.
    pub hint: Option<NodePlace>,
    /// The hash of the left child.
    pub left_hash: Option<&'a Hash>,
    /// The hash of the right child.
    pub right_hash: Option<&'a Hash>,
    /// The node's value hash.
    pub value_hash: Option<&'a Hash>,
    /// The heights of the left child's subtrees.
    pub left_heights: Option<Heights>,
    /// The heights of the right child's subtrees.
    pub right_heights: Option<Heights>,
    /// The aggregate of the subtree under the left child.
    pub left_aggregate: Option<&'a [u8]>,
    /// The aggregate of the subtree under the right child.
    pub right_aggregate: Option<&'a [u8]>,
    /// The node's feature.
    pub feature: Option<&'a [u8]>,
}

impl<'a> Change<'a> {
    /// An entry of the node `identity` that changes nothing yet.
    pub const fn of(identity: Identity, hint: Option<NodePlace>) -> Self {
        Self {
            identity,
            hint,
            left_hash: None,
            right_hash: None,
            value_hash: None,
            left_heights: None,
            right_heights: None,
            left_aggregate: None,
            right_aggregate: None,
            feature: None,
        }
    }

    /// Whether the entry names nothing but hashes: the left child's, the
    /// right child's, the node's value hash.
    pub const fn hash_only(&self) -> bool {
        self.left_heights.is_none()
            && self.right_heights.is_none()
            && self.left_aggregate.is_none()
            && self.right_aggregate.is_none()
            && self.feature.is_none()
    }

    fn mask(&self) -> u8 {
        u8::from(self.left_hash.is_some())
            | u8::from(self.right_hash.is_some()) << 1
            | u8::from(self.value_hash.is_some()) << 2
            | u8::from(self.left_heights.is_some()) << 3
            | u8::from(self.right_heights.is_some()) << 4
            | u8::from(self.left_aggregate.is_some()) << 5
            | u8::from(self.right_aggregate.is_some()) << 6
            | u8::from(self.feature.is_some()) << 7
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        // An entry that changes nothing is not written.
        if self.mask() == 0 {
            return Err(Fault::Empty);
        }
        out.extend_from_slice(&self.identity.encode());
        put_hint(self.hint, out);
        out.push(self.mask());
        for hash in [self.left_hash, self.right_hash, self.value_hash]
            .iter()
            .flatten()
        {
            out.extend_from_slice(*hash);
        }
        for heights in [self.left_heights, self.right_heights].iter().flatten() {
            out.extend_from_slice(&[heights.left, heights.right]);
        }
        for bytes in [self.left_aggregate, self.right_aggregate, self.feature]
            .iter()
            .flatten()
        {
            put_short(bytes, Fault::Features, out)?;
        }
        Ok(())
    }

    fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        let identity = read_identity(fields)?;
        let hint = read_hint(fields)?;
        let mask = fields.byte()?;
        if mask == 0 {
            return Err(Fault::Empty);
        }
        let mut hash = |bit: u8| -> Result<Option<&'a Hash>, Fault> {
            match mask >> bit & 1 {
                0 => Ok(None),
                _ => fields.array().map(Some),
            }
        };
        let (left_hash, right_hash, value_hash) = (hash(0)?, hash(1)?, hash(2)?);
        let mut heights = |bit: u8| -> Result<Option<Heights>, Fault> {
            match mask >> bit & 1 {
                0 => Ok(None),
                _ => fields.array().map(|[left, right]| {
                    Some(Heights {
                        left: *left,
                        right: *right,
                    })
                }),
            }
        };
        let (left_heights, right_heights) = (heights(3)?, heights(4)?);
        let mut bytes = |bit: u8| -> Result<Option<&'a [u8]>, Fault> {
            match mask >> bit & 1 {
                0 => Ok(None),
                _ => short(fields).map(Some),
            }
        };
        Ok(Self {
            identity,
            hint,
            left_hash,
            right_hash,
            value_hash,
            left_heights,
            right_heights,
            left_aggregate: bytes(5)?,
            right_aggregate: bytes(6)?,
            feature: bytes(7)?,
        })
    }
}

/// Appends the key of a row of the flat tree, with its length in two
/// bytes before it, and says what the row is.
fn put_flat_key<'a>(key: &'a [u8], out: &mut Vec<u8>) -> Result<Row<'a>, Fault> {
    let len = u16::try_from(key.len()).map_err(|_| Fault::KeyLength)?;
    let row = Row::of(key)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(key);
    Ok(row)
}

/// Reads the key of a row of the flat tree, and says what the row is.
fn read_flat_key<'a>(fields: &mut Fields<'a>) -> Result<(&'a [u8], Row<'a>), Fault> {
    let len = usize::from(u16::from_le_bytes(*fields.array()?));
    let key = fields.take(len)?;
    Ok((key, Row::of(key)?))
}

/// What only its host says of a Merk, as the log states it of a Merk that
/// no element hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LogUnhosted {
    /// The Merk's root with its place as a hint, or `None` for a Merk
    /// with no node.
    pub root: Option<(Identity, Option<NodePlace>)>,
}

/// The entry of a namespace, or what a drop record holds, as the log
/// states it: the root by its identity, where a page has its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogNamespace<'a> {
    /// The prefix of the namespace.
    pub prefix: &'a Prefix,
    /// Its generation.
    pub generation: Generation,
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The columns that hold records of the namespace.
    pub columns: Columns,
    /// The Merk holds a record that no node links.
    pub unlinked: bool,
    /// What only a host would say of the Merk, where no element hosts it.
    /// A drop record always has it.
    pub unhosted: Option<LogUnhosted>,
}

impl<'a> LogNamespace<'a> {
    fn write(&self, dropped: bool, out: &mut Vec<u8>) -> Result<(), Fault> {
        let flags = match self.unhosted {
            None if dropped => return Err(Fault::HostedFlags),
            None => 0,
            Some(merk) => UNHOSTED | (u8::from(merk.root.is_some()) * ROOT),
        } | (u8::from(self.unlinked) * UNLINKED);
        out.extend_from_slice(&EntryHead::bytes(self.tree_type, flags, self.columns)?);
        out.extend_from_slice(self.prefix);
        out.extend_from_slice(&self.generation.encode());
        if let Some((root, hint)) = self.unhosted.and_then(|merk| merk.root) {
            out.extend_from_slice(&root.encode());
            put_hint(hint, out);
        }
        Ok(())
    }

    fn read(fields: &mut Fields<'a>, dropped: bool) -> Result<Self, Fault> {
        let head = EntryHead::read(*fields.array()?, UNHOSTED | ROOT | UNLINKED, dropped)?;
        let prefix = fields.array()?;
        let generation = Generation::decode(*fields.array()?).ok_or(Fault::NoGeneration)?;
        let root = match head.flags & ROOT {
            0 => None,
            _ => Some((read_identity(fields)?, read_hint(fields)?)),
        };
        Ok(Self {
            prefix,
            generation,
            tree_type: head.tree_type,
            columns: head.columns,
            unlinked: head.flags & UNLINKED != 0,
            unhosted: (head.flags & UNHOSTED != 0).then_some(LogUnhosted { root }),
        })
    }
}

/// The Merk of the node entries that follow, as its entry names it: by its
/// generation, which is never given twice, and by which of three the Merk
/// is after the commit of the entry's group. That says where the Merk's
/// root is stated, and the entry holds the prefix only where a reader needs
/// it to get there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MerkEntry<'a> {
    /// A Merk that an element hosts, or a drop record: the host's record,
    /// or the drop record, states its root.
    Hosted(Generation),
    /// The base Merk, whose prefix is the same in every store.
    Base(Generation),
    /// Another Merk that nothing hosts, with the prefix of its namespace:
    /// the namespace's entry states its root, and is kept by the prefix.
    Unhosted(Generation, &'a Prefix),
}

impl MerkEntry<'_> {
    /// The Merk's generation.
    pub const fn generation(&self) -> Generation {
        match *self {
            Self::Hosted(generation) | Self::Base(generation) | Self::Unhosted(generation, _) => {
                generation
            }
        }
    }
}

/// One thing a commit group says the commit did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry<'a> {
    /// The identity counter after the commit. The first entry of every
    /// group, and in no other place.
    Counter(Counter),
    /// The Merk of the node entries that follow, up to the next of these.
    Merk(MerkEntry<'a>),
    /// The whole record of a node that is new or changed.
    Record(LogRecord<'a>),
    /// What changed of a node whose record was not written whole: its
    /// hashes only, or an edit of its record.
    Change(Change<'a>),
    /// A node was removed.
    Removed {
        /// The node.
        identity: Identity,
        /// Where its record lay when the entry was written.
        hint: Option<NodePlace>,
        /// The node's key, by which the changed nodes of a Merk are kept
        /// in order.
        key: &'a [u8],
    },
    /// The next bytes of the value of the entry before it, which its
    /// entry had no room for.
    ValueBytes(&'a [u8]),
    /// A row of the flat tree was written: a flat record, a mark, a bound
    /// or a prefix of the fringe.
    FlatPut {
        /// The row's key, as the flat tree has it.
        key: &'a [u8],
        /// Its value: always stated.
        value: LogValue<'a>,
    },
    /// The row of the flat tree with this key was removed: any row.
    FlatRemove(&'a [u8]),
    /// The commit adopted a page that a load wrote.
    Adopted(Adopted),
    /// The entry of a namespace was written.
    Namespace(LogNamespace<'a>),
    /// A drop record was written.
    Dropped(LogNamespace<'a>),
}

impl<'a> Entry<'a> {
    /// The bytes of an entry of value bytes before its bytes: the kind and
    /// a length.
    pub const VALUE_BYTES_HEAD: usize = 1 + 4;

    /// Appends the entry to `out`, or says why it is none. Nothing is
    /// appended then.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        let start = out.len();
        let written = self.write_all(out);
        if written.is_err() {
            out.truncate(start);
        }
        written
    }

    fn write_all(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        match self {
            Self::Counter(counter) => {
                out.push(COUNTER);
                out.extend_from_slice(&counter.encode());
            }
            Self::Merk(merk) => {
                let (kind, prefix) = match *merk {
                    MerkEntry::Hosted(_) => (MERK, None),
                    MerkEntry::Base(_) => (BASE_MERK, None),
                    MerkEntry::Unhosted(_, prefix) => (UNHOSTED_MERK, Some(prefix)),
                };
                out.push(kind);
                out.extend_from_slice(&merk.generation().encode());
                out.extend_from_slice(prefix.map_or(&[][..], |prefix| prefix));
            }
            Self::Record(record) => {
                out.push(RECORD);
                record.write(out)?;
            }
            Self::Change(change) => {
                out.push(CHANGE);
                change.write(out)?;
            }
            Self::Removed {
                identity,
                hint,
                key,
            } => {
                out.push(REMOVED);
                out.extend_from_slice(&identity.encode());
                put_hint(*hint, out);
                put_short(key, Fault::KeyLength, out)?;
            }
            Self::ValueBytes(bytes) => {
                let len = u32::try_from(bytes.len()).map_err(|_| Fault::ValueLength)?;
                if len == 0 {
                    return Err(Fault::Empty);
                }
                out.push(VALUE_BYTES);
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(bytes);
            }
            Self::FlatPut { key, value } => {
                let LogValue::Stated { len, here } = *value else {
                    return Err(Fault::ValueLength);
                };
                out.extend_from_slice(&[FLAT_PUT, u8::from(value.missing() != 0)]);
                if put_flat_key(key, out)?.has_own_entry() {
                    return Err(Fault::Column);
                }
                LogValue::write_stated(len, here, out)?;
            }
            Self::FlatRemove(key) => {
                out.push(FLAT_REMOVE);
                put_flat_key(key, out)?;
            }
            Self::Adopted(adopted) => {
                out.push(ADOPTED);
                adopted.write(out);
            }
            Self::Namespace(entry) => {
                out.push(NAMESPACE);
                entry.write(false, out)?;
            }
            Self::Dropped(entry) => {
                out.push(DROPPED);
                entry.write(true, out)?;
            }
        }
        Ok(())
    }

    /// Reads the next entry of `fields`.
    pub(crate) fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        Ok(match fields.byte()? {
            COUNTER => Self::Counter(Counter::decode(*fields.array()?)),
            kind @ (MERK | BASE_MERK | UNHOSTED_MERK) => {
                let generation = Generation::decode(*fields.array()?).ok_or(Fault::NoGeneration)?;
                Self::Merk(match kind {
                    MERK => MerkEntry::Hosted(generation),
                    BASE_MERK => MerkEntry::Base(generation),
                    _ => MerkEntry::Unhosted(generation, fields.array()?),
                })
            }
            RECORD => Self::Record(LogRecord::read(fields)?),
            CHANGE => Self::Change(Change::read(fields)?),
            REMOVED => Self::Removed {
                identity: read_identity(fields)?,
                hint: read_hint(fields)?,
                key: short(fields)?,
            },
            VALUE_BYTES => match fields.u32()? {
                0 => return Err(Fault::Empty),
                len => Self::ValueBytes(fields.take(len as usize)?),
            },
            FLAT_PUT => {
                let goes_on = match fields.byte()? {
                    0 => false,
                    1 => true,
                    _ => return Err(Fault::Reserved),
                };
                let (key, row) = read_flat_key(fields)?;
                if row.has_own_entry() {
                    return Err(Fault::Column);
                }
                Self::FlatPut {
                    key,
                    value: LogValue::read_stated(fields, goes_on)?,
                }
            }
            FLAT_REMOVE => Self::FlatRemove(read_flat_key(fields)?.0),
            ADOPTED => Self::Adopted(Adopted::read(fields.take(Adopted::LEN)?)?),
            NAMESPACE => Self::Namespace(LogNamespace::read(fields, false)?),
            DROPPED => Self::Dropped(LogNamespace::read(fields, true)?),
            _ => return Err(Fault::RecordKind),
        })
    }

    /// How many bytes of a value follow this entry in entries of value
    /// bytes, for an entry that states a value.
    pub(crate) fn missing(&self) -> u32 {
        match self {
            Self::Record(record) => record.value.missing(),
            Self::FlatPut { value, .. } => value.missing(),
            _ => 0,
        }
    }
}
