//! The records a builder holds in memory until their page is made.

use lignin_format::v2::{
    spine::{Heights, HostedMerk, HostedMerks, Hosting, Link, Node, Value, ValueKind},
    Fault, Generation, Hash, Identity, NodePlace, PageNumber, Slot,
};

/// No index.
pub(super) const NONE: u32 = u32::MAX;

/// Where the record of a child or of a hosted root is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    /// In memory, under this index.
    Held(u32),
    /// In a page that was made.
    Page(NodePlace),
}

/// A link of a held record. The child's hash and its aggregate are among
/// the record's bytes.
#[derive(Debug, Clone, Copy)]
pub(super) struct HeldLink {
    pub at: At,
    pub key_len: u8,
    pub heights: Heights,
    aggregate_len: u8,
}

/// A Merk that a held record hosts.
#[derive(Debug, Clone, Copy)]
pub(super) struct HeldMerk {
    pub tree_type: u8,
    pub generation: Generation,
    pub unlinked: bool,
    pub own_value_pages: bool,
    pub root: Option<At>,
}

/// What hangs under a held record.
#[derive(Debug, Clone)]
pub(super) enum HeldHosting {
    Nothing,
    Under,
    Merks(Box<[HeldMerk]>),
}

/// Where the value of a held record is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ValueAt {
    /// Among the record's bytes.
    Inline,
    /// In this value page.
    Page(PageNumber),
    /// In a value page that is not chosen yet: the node's Merk is still
    /// given, and has not shown whether it gets value pages of its own.
    Undecided,
    /// In the shared value page that the small Merk under this index
    /// gets.
    Small(u32),
}

/// What a held record is made from.
pub(super) struct Parts<'a> {
    pub identity: Identity,
    pub key: &'a [u8],
    pub feature: &'a [u8],
    /// The value hash, or `None` where the record goes without it.
    pub value_hash: Option<&'a Hash>,
    pub left: Option<LinkParts<'a>>,
    pub right: Option<LinkParts<'a>>,
    pub hosting: HeldHosting,
    /// The value where it lies in the record, or nothing.
    pub inline: &'a [u8],
    pub value: ValueAt,
    pub value_len: u32,
    pub kind: ValueKind,
}

/// A link as a held record is made from it.
pub(super) struct LinkParts<'a> {
    pub at: At,
    pub key_len: u8,
    pub heights: Heights,
    pub hash: &'a Hash,
    pub aggregate: &'a [u8],
}

/// One record in memory.
///
/// Its bytes of no fixed length lie behind one pointer, in this order: the
/// key, the feature, the left child's hash and aggregate, the right
/// child's, the value hash, the value.
#[derive(Debug)]
pub(super) struct Held {
    pub identity: Identity,
    bytes: Box<[u8]>,
    key_len: u8,
    feature_len: u8,
    has_value_hash: bool,
    pub left: Option<HeldLink>,
    pub right: Option<HeldLink>,
    pub hosting: HeldHosting,
    pub value: ValueAt,
    value_len: u32,
    kind: ValueKind,
    /// The bytes of the record with every child and hosted root in
    /// another page.
    pub alone: u16,
    /// The memory of the held records at and under this one.
    pub below: u64,
    /// The bytes that the held records at and under this one take in
    /// pages, with their slots.
    pub weight: u64,
    /// Whether every record at and under this one is held: none of them
    /// names a record that has a page.
    pub pure: bool,
    /// For the root of a small Merk whose values wait for a shared page:
    /// the index of those values.
    pub small: u32,
    /// The memory of those values, which is held for as long as this
    /// record waits for its page.
    pub attached: u32,
    /// The place the record was given, once its page is planned.
    pub placed: Option<NodePlace>,
}

/// What a record takes among the held records beside its allocations: its
/// pointer there, and its index once it is let go.
const SLOT: usize = 16;

/// The memory that an allocation of `len` bytes takes: an allocator
/// rounds it up to 16 bytes and keeps as many for itself.
pub(super) const fn allocated(len: usize) -> usize {
    match len {
        0 => 0,
        len => len.next_multiple_of(16) + 16,
    }
}

/// A page number that is no page of a record that is measured.
const ELSEWHERE: PageNumber = PageNumber::MAX;
const MEASURED: PageNumber = PageNumber::MIN;

impl Held {
    /// The record of `parts`, or why they are none.
    pub fn new(parts: &Parts<'_>) -> Result<Self, Fault> {
        let links = [&parts.left, &parts.right];
        let linked: usize = (links.iter().copied().flatten())
            .map(|link| 32 + link.aggregate.len())
            .sum();
        let len = parts.key.len()
            + parts.feature.len()
            + linked
            + parts.value_hash.map_or(0, |_| 32)
            + parts.inline.len();
        let mut bytes = Vec::with_capacity(len);
        bytes.extend_from_slice(parts.key);
        bytes.extend_from_slice(parts.feature);
        for link in links.into_iter().flatten() {
            bytes.extend_from_slice(link.hash);
            bytes.extend_from_slice(link.aggregate);
        }
        if let Some(hash) = parts.value_hash {
            bytes.extend_from_slice(hash);
        }
        bytes.extend_from_slice(parts.inline);
        let short = |len: usize, fault| u8::try_from(len).map_err(|_| fault);
        let held = |link: &LinkParts<'_>| -> Result<HeldLink, Fault> {
            Ok(HeldLink {
                at: link.at,
                key_len: link.key_len,
                heights: link.heights,
                aggregate_len: short(link.aggregate.len(), Fault::Features)?,
            })
        };
        let mut record = Self {
            identity: parts.identity,
            bytes: bytes.into_boxed_slice(),
            key_len: short(parts.key.len(), Fault::KeyLength)?,
            feature_len: short(parts.feature.len(), Fault::Features)?,
            has_value_hash: parts.value_hash.is_some(),
            left: parts.left.as_ref().map(held).transpose()?,
            right: parts.right.as_ref().map(held).transpose()?,
            hosting: parts.hosting.clone(),
            value: parts.value,
            value_len: parts.value_len,
            kind: parts.kind,
            alone: 0,
            below: 0,
            weight: 0,
            pure: true,
            small: NONE,
            attached: 0,
            placed: None,
        };
        let mut merks = Vec::new();
        let elsewhere = NodePlace::new(ELSEWHERE, Slot::MIN);
        let alone =
            (record.node(&|_| elsewhere, &|_| ELSEWHERE, &mut merks)).encoded_len(MEASURED)?;
        record.alone = alone as u16;
        record.below = record.memory() as u64;
        record.weight = alone as u64 + 2;
        record.pure = record.names_no_page();
        Ok(record)
    }

    /// The memory the record takes: itself, its bytes and the Merks it
    /// hosts, each as an allocation of its own, and its slot among the
    /// held records.
    pub fn memory(&self) -> usize {
        let hosted = match &self.hosting {
            HeldHosting::Merks(merks) => allocated(std::mem::size_of_val(&**merks)),
            _ => 0,
        };
        SLOT + allocated(std::mem::size_of::<Self>()) + allocated(self.bytes.len()) + hosted
    }

    /// The length of the record's key.
    pub const fn key_len(&self) -> u8 {
        self.key_len
    }

    /// The link on one side.
    pub const fn link_mut(&mut self, left: bool) -> Option<&mut HeldLink> {
        match left {
            true => self.left.as_mut(),
            false => self.right.as_mut(),
        }
    }

    /// Whether the record names no record that has a page.
    pub fn names_no_page(&self) -> bool {
        let hosted: &[HeldMerk] = match &self.hosting {
            HeldHosting::Merks(merks) => merks,
            _ => &[],
        };
        let links = [&self.left, &self.right].into_iter().flatten();
        (links.map(|link| link.at))
            .chain(hosted.iter().filter_map(|merk| merk.root))
            .all(|at| matches!(at, At::Held(_)))
    }

    /// The held records that this one names: its children and the roots
    /// it hosts, in the order a page takes them.
    pub fn held_below(&self) -> impl Iterator<Item = u32> + '_ {
        let hosted: &[HeldMerk] = match &self.hosting {
            HeldHosting::Merks(merks) => merks,
            _ => &[],
        };
        let links = [&self.left, &self.right].into_iter().flatten();
        (links.map(|link| link.at))
            .chain(hosted.iter().filter_map(|merk| merk.root))
            .filter_map(|at| match at {
                At::Held(index) => Some(index),
                At::Page(_) => None,
            })
    }

    /// Says of every held record this one names where it is now, by
    /// `place`: the place of a record that got one, or `None` for one
    /// that is still held.
    pub fn settle(&mut self, place: &dyn Fn(u32) -> Option<NodePlace>) {
        let settled = |at: &mut At| {
            if let At::Held(index) = *at
                && let Some(place) = place(index)
            {
                *at = At::Page(place);
            }
        };
        for link in [&mut self.left, &mut self.right].into_iter().flatten() {
            settled(&mut link.at);
        }
        if let HeldHosting::Merks(merks) = &mut self.hosting {
            for root in merks.iter_mut().filter_map(|merk| merk.root.as_mut()) {
                settled(root);
            }
        }
    }

    /// The record as a spine page takes it, with the place of each record
    /// it names by `place` and the page of a value outside by `page`.
    pub fn node<'a>(
        &'a self,
        place: &dyn Fn(At) -> NodePlace,
        page: &dyn Fn(ValueAt) -> PageNumber,
        merks: &'a mut Vec<HostedMerk>,
    ) -> Node<'a> {
        let (key, rest) = self.bytes.split_at(usize::from(self.key_len));
        let (feature, mut rest) = rest.split_at(usize::from(self.feature_len));
        let mut link = |held: &Option<HeldLink>| {
            held.as_ref().map(|held| {
                let (hash, behind) = rest.split_at(32);
                let (aggregate, behind) = behind.split_at(usize::from(held.aggregate_len));
                rest = behind;
                Link {
                    child: place(held.at),
                    heights: held.heights,
                    key_len: held.key_len,
                    hash: hash.try_into().expect("32 bytes"),
                    aggregate,
                }
            })
        };
        let (left, right) = (link(&self.left), link(&self.right));
        let value_hash = match self.has_value_hash {
            true => {
                let (hash, behind) = rest.split_at(32);
                rest = behind;
                Some(hash.try_into().expect("32 bytes"))
            }
            false => None,
        };
        merks.clear();
        let hosting = match &self.hosting {
            HeldHosting::Nothing => Hosting::Nothing,
            HeldHosting::Under => Hosting::Under,
            HeldHosting::Merks(held) => {
                merks.extend(held.iter().map(|merk| HostedMerk {
                    tree_type: merk.tree_type,
                    generation: merk.generation,
                    root: merk.root.map(place),
                    unlinked: merk.unlinked,
                    own_value_pages: merk.own_value_pages,
                }));
                let merks: &'a [HostedMerk] = merks;
                HostedMerks::new(merks).map_or(Hosting::Nothing, Hosting::Merks)
            }
        };
        let value = match self.value {
            ValueAt::Inline => Value::Inline(rest),
            at => Value::Outside {
                page: page(at),
                len: self.value_len,
                kind: self.kind,
            },
        };
        Node {
            identity: self.identity,
            key,
            left,
            right,
            feature,
            value_hash,
            hosting,
            value,
        }
    }
}

/// The held records, by index.
#[derive(Debug, Default)]
pub(super) struct Arena {
    records: Vec<Option<Box<Held>>>,
    free: Vec<u32>,
    memory: usize,
}

impl Arena {
    /// Holds `record` and says under which index.
    pub fn hold(&mut self, record: Held) -> u32 {
        self.memory += record.memory();
        match self.free.pop() {
            Some(index) => {
                self.records[index as usize] = Some(Box::new(record));
                index
            }
            None => {
                self.records.push(Some(Box::new(record)));
                (self.records.len() - 1) as u32
            }
        }
    }

    /// Lets the record under `index` go.
    pub fn release(&mut self, index: u32) {
        if let Some(record) = self.records[index as usize].take() {
            self.memory -= record.memory();
            self.free.push(index);
        }
    }

    /// The record under `index`.
    pub fn get(&self, index: u32) -> &Held {
        (self.records[index as usize].as_ref()).expect("an index of a held record")
    }

    /// The record under `index`, to change it.
    pub fn get_mut(&mut self, index: u32) -> &mut Held {
        (self.records[index as usize].as_mut()).expect("an index of a held record")
    }

    /// The memory of all held records.
    pub const fn memory(&self) -> usize {
        self.memory
    }
}
