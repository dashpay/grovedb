//! The bulk builder: the pages of Merk trees, built from their nodes in
//! the order of their keys.

use std::collections::HashSet;

use lignin_format::v2::{
    spine::{Heights, Lengths, ValueKind, INLINE_VALUE_MAX, MAX_HOSTED},
    value, Error as FormatError, Generation, Hash, Identity, MerkLen, NodePlace, PageNumber, Slot,
};

use lignin_store::v2::Load;

use super::{
    error::{MakeError, ShapeError},
    held::{Arena, At, Held, HeldHosting, HeldLink, HeldMerk, LinkParts, Parts, ValueAt, NONE},
    pack,
    values::{self, Entry, OwnPages, SharedPages, Small, ValueCounts},
};

/// How a builder lays pages out, and how much it holds in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkParams {
    /// How full a spine page is made, in percent of the room of its
    /// records: 50 to 100.
    pub fill: u8,
    /// The memory the builder is to hold of the nodes it was given, in
    /// bytes. Near it, the builder lays out a part of what it holds
    /// (`docs/lignindb/v2-maker.md`, M23 and M24).
    pub budget: usize,
}

impl BulkParams {
    /// Pages 90% full, and half a gibibyte of memory.
    pub const DEFAULT: Self = Self {
        fill: 90,
        budget: 512 << 20,
    };
}

impl Default for BulkParams {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A link of a node, as Merk's record of the node holds it but for the
/// bytes of the child's key: it states how many they are. The child is
/// found by its place in the stream, and is held to that length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkIn<'a> {
    /// The length of the child's key.
    pub key_len: u8,
    /// The heights of the child's two subtrees.
    pub heights: Heights,
    /// The child's hash.
    pub hash: &'a Hash,
    /// The aggregate of the subtree under the child, in Merk's own bytes.
    pub aggregate: &'a [u8],
}

/// The Merk that a node hosts at one position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MerkIn {
    /// A Merk with no node.
    Empty,
    /// A Merk that this builder was given, and that is ended. It is laid
    /// out with its host: as much of its top as fits lies in the host's
    /// page.
    Built(Built),
    /// A Merk whose root has a place already.
    At {
        /// The place of the root's record.
        root: NodePlace,
        /// Whether every value of the Merk lies in value pages of the
        /// Merk's own.
        own_value_pages: bool,
    },
}

/// A Merk that a node hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedIn {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The generation of the subtree.
    pub generation: Generation,
    /// Whether the Merk holds a record that no node links.
    pub unlinked: bool,
    /// The Merk.
    pub merk: MerkIn,
}

/// What hangs under a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostingIn<'a> {
    /// Nothing.
    Nothing,
    /// A subtree, though the node's element is no tree.
    Under,
    /// The Merks the node's element hosts, by position: one to four.
    Merks(&'a [HostedIn]),
}

/// One node of a Merk, as a builder is given it.
///
/// It holds every hash: the builder makes none. Of the links it holds
/// what Merk's record holds, and the children are the subtrees that stand
/// before and behind the node in the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeIn<'a> {
    /// The node's identity.
    pub identity: Identity,
    /// The node's key.
    pub key: &'a [u8],
    /// The node's feature with its aggregate, in Merk's own bytes.
    pub feature: &'a [u8],
    /// The node's value.
    pub value: &'a [u8],
    /// What kind of element the value is, in the two bytes its writer
    /// gives: they stand in the record of a value that lies outside it.
    pub kind: [u8; 2],
    /// The hash of the value.
    pub value_hash: &'a Hash,
    /// Whether the hash of the value is the one that a reader makes from
    /// the value alone. Only then does a record that holds its value go
    /// without the hash. Whoever takes nodes over from another store says
    /// so after it has compared the two.
    pub value_hash_made: bool,
    /// The link to the left child.
    pub left: Option<LinkIn<'a>>,
    /// The link to the right child.
    pub right: Option<LinkIn<'a>>,
    /// What hangs under the node.
    pub hosting: HostingIn<'a>,
}

/// A Merk that a builder is being given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MerkId {
    slot: u32,
    nonce: u32,
}

/// A Merk that a builder was given and that is ended: its root and all
/// below it. It is given to the node that hosts it, or to
/// [`Bulk::place`], once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Built {
    slot: u32,
    nonce: u32,
}

/// Where the root of a Merk went that no node of the load hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// The place of the root's record, or `None` for a Merk with no node.
    pub root: Option<NodePlace>,
    /// Whether every value of the Merk lies in value pages of the Merk's
    /// own: what its host, or its entry among the namespaces, says of it.
    pub own_value_pages: bool,
}

/// What a builder did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkReport {
    /// The nodes it was given.
    pub nodes: u64,
    /// The spine pages it made.
    pub spine_pages: u64,
    /// The bytes their records and slots take.
    pub spine_bytes: u64,
    /// The pages of values it made.
    pub values: ValueCounts,
    /// How often it laid out what it held before the node above came,
    /// because it held more than its budget.
    pub stretches: u64,
    /// The maximum of its account of what it holds, sampled after each
    /// node.
    pub held_peak: usize,
}

/// Things under a number that is given once.
#[derive(Debug)]
struct Slots<T> {
    items: Vec<(u32, Option<T>)>,
    free: Vec<u32>,
    nonce: u32,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            free: Vec::new(),
            nonce: 0,
        }
    }
}

impl<T> Slots<T> {
    fn put(&mut self, item: T) -> (u32, u32) {
        self.nonce = self.nonce.wrapping_add(1);
        let slot = match self.free.pop() {
            Some(slot) => slot,
            None => {
                self.items.push((0, None));
                (self.items.len() - 1) as u32
            }
        };
        self.items[slot as usize] = (self.nonce, Some(item));
        (slot, self.nonce)
    }

    fn get_mut(&mut self, slot: u32, nonce: u32) -> Option<&mut T> {
        (self.items.get_mut(slot as usize))
            .filter(|item| item.0 == nonce)
            .and_then(|item| item.1.as_mut())
    }

    fn take(&mut self, slot: u32, nonce: u32) -> Option<T> {
        let item = (self.items.get_mut(slot as usize)).filter(|item| item.0 == nonce)?;
        let taken = item.1.take()?;
        self.free.push(slot);
        Some(taken)
    }

    fn each(&self) -> impl Iterator<Item = &T> {
        self.items.iter().filter_map(|item| item.1.as_ref())
    }

    fn each_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.items.iter_mut().filter_map(|item| item.1.as_mut())
    }

    fn count(&self) -> usize {
        self.items.len() - self.free.len()
    }
}

/// Where the values of a Merk that is being given go.
#[derive(Debug)]
enum Values {
    /// Not known yet: the Merk has shown less than half a page of them.
    Undecided(Vec<Entry>, usize),
    /// Into value pages of the Merk's own.
    Own(OwnPages),
}

/// A Merk that is being given.
#[derive(Debug)]
struct Open {
    /// The nodes that wait for their right subtree, the last one on top.
    waiting: Vec<u32>,
    /// The subtree that ended right before the next node.
    done: Option<u32>,
    values: Values,
    nodes: u64,
    outside: u64,
    /// The key of the node that was given last.
    last_key: Vec<u8>,
}

/// A Merk that is ended and waits for its host.
#[derive(Debug, Clone, Copy)]
struct Ended {
    root: Option<u32>,
    own_value_pages: bool,
}

/// The least memory of a subtree that is laid out before its parent
/// came: under it, a layout makes a page or two and frees little.
const LEAST_STRETCH: u64 = 32 << 10;

/// How many of the top levels of such a subtree stay held at most.
const DEEPEST_ANCHOR: usize = 5;

/// The height of the subtree under a link, or zero for none.
fn height(link: Option<&HeldLink>) -> u16 {
    link.map_or(0, |link| {
        1 + u16::from(link.heights.left.max(link.heights.right))
    })
}

/// The bulk builder.
///
/// A load, a migration and a restore hold a Merk whole before its first
/// page is written. For them the builder lays pages out once: spine pages
/// from the top down, value pages in the order of the keys, the pages of
/// values that are longer than a page. The pages go to a [`Load`] under
/// numbers that nothing names, and the commit that adopts them names
/// them.
///
/// # The stream
///
/// A Merk is begun ([`Self::begin`]), given its nodes in the order of
/// their keys ([`Self::push`]) and ended ([`Self::end`]). The shape is
/// the one its nodes state: a node says on which sides it has a child and
/// the heights of that child's subtrees, as Merk's link does. The subtree
/// that ends right before a node is its left child, and its right child is
/// the first subtree behind it whose root has the heights the link
/// states. No key is compared to find it.
///
/// A node that hosts a Merk is given after that Merk is ended, and names
/// it ([`MerkIn::Built`]). So Merks are given one inside the other: the
/// Merk of a tree element between two nodes of the Merk the element is
/// in. A Merk that no node of the load hosts is placed by
/// [`Self::place`], which says where its root went.
///
/// # What it holds
///
/// It holds records awaiting their spine pages and entries awaiting
/// encoding into value pages. The rules are those of
/// `docs/lignindb/v2-maker.md`, by their numbers.
///
/// Where no layout was early, [`Self::place`] lays out the spine of its
/// Merk in one layout, as [`pack`](super) says (M9, M10).
///
/// Above seven eighths of the budget ([`BulkParams::budget`]) the builder
/// makes early layouts (M24). Of what waits for a node that was not given
/// yet, it takes the largest subtree of which no record has a page. The
/// top of that subtree stays held, one to five levels of it, and is laid
/// out later with what comes above; the records of the level under the
/// top begin pages. Only where no such subtree is left does it lay out
/// one that has pages under it already. A way can pass a page more for
/// each early layout it goes through than in a spine that was laid out in
/// one piece (M25).
///
/// The last page of a layout is as full as what was left over, so it is
/// held too: the next layout goes on in it with what fits it whole, and
/// [`Self::finish`] makes it (M11).
///
/// # Hashes
///
/// The builder makes none and compares none. A record that holds its
/// value goes without its value hash exactly where its node says that the
/// hash is the one a reader makes ([`NodeIn::value_hash_made`]).
///
/// # Errors
///
/// An error ends the builder: after [`Self::push`], [`Self::end`] or
/// [`Self::place`] has returned one, those three and [`Self::finish`] are
/// refused. The load may hold a part of what was given, which nothing
/// names.
#[derive(Debug, Default)]
pub struct Bulk {
    params: BulkParams,
    room: usize,
    arena: Arena,
    open: Slots<Open>,
    ended: Slots<Ended>,
    smalls: Vec<Option<Small>>,
    free_smalls: Vec<u32>,
    shared: SharedPages,
    /// The spine page that is still filled: its number, the records it
    /// holds, which have their places, and the bytes they take.
    filling: Option<(PageNumber, Vec<u32>, usize)>,
    report: BulkReport,
    stopped: bool,
}

impl Bulk {
    /// A builder that holds nothing.
    pub fn new(params: BulkParams) -> Self {
        Self {
            params,
            room: pack::room(params.fill),
            ..Self::default()
        }
    }

    /// The memory the builder holds, by its own account.
    pub const fn held(&self) -> usize {
        self.arena.memory() + self.report.values.waiting
    }

    /// Begins a Merk.
    pub fn begin(&mut self) -> MerkId {
        let (slot, nonce) = self.open.put(Open {
            waiting: Vec::new(),
            done: None,
            values: Values::Undecided(Vec::new(), 0),
            nodes: 0,
            outside: 0,
            last_key: Vec::new(),
        });
        MerkId { slot, nonce }
    }

    /// Takes the next node of `merk`, in the order of the keys.
    pub fn push<L: Load>(
        &mut self,
        load: &mut L,
        merk: MerkId,
        node: &NodeIn<'_>,
    ) -> Result<(), MakeError> {
        self.guarded(|bulk| {
            bulk.take_node(load, merk, node)?;
            bulk.report.held_peak = bulk.report.held_peak.max(bulk.held());
            // An eighth of the budget is left for what a layout itself
            // takes while it runs.
            if bulk.held() > bulk.params.budget / 8 * 7 {
                bulk.relieve(load)?;
            }
            Ok(())
        })
    }

    /// Ends `merk` and says what its host names it by.
    pub fn end<L: Load>(&mut self, load: &mut L, merk: MerkId) -> Result<Built, MakeError> {
        self.guarded(|bulk| bulk.end_merk(load, merk))
    }

    /// Lays out a Merk that no node of the load hosts, and says where its
    /// root went.
    pub fn place<L: Load>(&mut self, load: &mut L, built: Built) -> Result<Placed, MakeError> {
        self.guarded(|bulk| {
            let ended = bulk
                .ended
                .take(built.slot, built.nonce)
                .ok_or(MakeError::NoSuchMerk)?;
            let root = match ended.root {
                Some(root) => bulk.lay_out(load, root)?,
                None => None,
            };
            Ok(Placed {
                root,
                own_value_pages: ended.own_value_pages,
            })
        })
    }

    /// Ends the builder: every Merk it was given is ended, and hosted or
    /// placed. Makes the pages of values that were still filled.
    pub fn finish<L: Load>(mut self, load: &mut L) -> Result<BulkReport, MakeError> {
        self.guarded(|bulk| {
            let (open, loose) = (bulk.open.count(), bulk.ended.count());
            if open + loose > 0 {
                return Err(MakeError::Unfinished { open, loose });
            }
            if let Some((number, records, _)) = bulk.filling.take() {
                bulk.make_page(load, number, &records)?;
            }
            bulk.shared.end(load, &mut bulk.report.values)
        })?;
        Ok(self.report)
    }

    fn guarded<T>(
        &mut self,
        call: impl FnOnce(&mut Self) -> Result<T, MakeError>,
    ) -> Result<T, MakeError> {
        if self.stopped {
            return Err(MakeError::Stopped);
        }
        let result = call(self);
        self.stopped = result.is_err();
        result
    }

    fn take_node<L: Load>(
        &mut self,
        load: &mut L,
        merk: MerkId,
        node: &NodeIn<'_>,
    ) -> Result<(), MakeError> {
        let open = self
            .open
            .get_mut(merk.slot, merk.nonce)
            .ok_or(MakeError::NoSuchMerk)?;
        if open.nodes > 0 && node.key <= open.last_key.as_slice() {
            return Err(MakeError::KeyOrder);
        }
        open.last_key.clear();
        open.last_key.extend_from_slice(node.key);
        let no_record = |fault| MakeError::Format(FormatError::Record { at: 0, fault });
        // The left child is the subtree that ended right before the node.
        let left = match (&node.left, open.done.take()) {
            (None, None) => None,
            (None, Some(_)) => return Err(ShapeError::NoParent.into()),
            (Some(_), None) => return Err(ShapeError::NoLeft.into()),
            (Some(link), Some(child)) => {
                let below = self.arena.get(child);
                let found = (height(below.left.as_ref()), height(below.right.as_ref()));
                let stated = (link.heights.left, link.heights.right);
                if (u16::from(stated.0), u16::from(stated.1)) != found {
                    let found = (found.0.min(255) as u8, found.1.min(255) as u8);
                    return Err(ShapeError::LeftHeights { stated, found }.into());
                }
                let (stated, found) = (link.key_len, below.key_len());
                if stated != found {
                    return Err(ShapeError::LeftKey { stated, found }.into());
                }
                Some(LinkParts {
                    at: At::Held(child),
                    key_len: found,
                    heights: link.heights,
                    hash: link.hash,
                    aggregate: link.aggregate,
                })
            }
        };
        // The right child comes behind the node, and is held to the
        // length of its key then.
        let right = node.right.as_ref().map(|link| LinkParts {
            at: At::Held(NONE),
            key_len: link.key_len,
            heights: link.heights,
            hash: link.hash,
            aggregate: link.aggregate,
        });
        let hosting = match node.hosting {
            HostingIn::Nothing => HeldHosting::Nothing,
            HostingIn::Under => HeldHosting::Under,
            HostingIn::Merks(merks) => {
                if merks.is_empty() || merks.len() > MAX_HOSTED {
                    return Err(MakeError::TooManyHosted { given: merks.len() });
                }
                let mut hosted = Vec::with_capacity(merks.len());
                for merk in merks {
                    let (root, own_value_pages) = match merk.merk {
                        MerkIn::Empty => (None, false),
                        MerkIn::At {
                            root,
                            own_value_pages,
                        } => (Some(At::Page(root)), own_value_pages),
                        MerkIn::Built(built) => {
                            let ended = (self.ended.take(built.slot, built.nonce))
                                .ok_or(MakeError::NoSuchMerk)?;
                            (ended.root.map(At::Held), ended.own_value_pages)
                        }
                    };
                    hosted.push(HeldMerk {
                        tree_type: merk.tree_type,
                        generation: merk.generation,
                        unlinked: merk.unlinked,
                        own_value_pages,
                        root,
                    });
                }
                HeldHosting::Merks(hosted.into_boxed_slice())
            }
        };
        let is_inline = node.value.len() <= INLINE_VALUE_MAX;
        // A value outside its record: its entry, and its page if the Merk
        // has pages of its own by now.
        let (value, entry) = match is_inline {
            true => (ValueAt::Inline, None),
            false => {
                // The length of Merk's record: each link states the length
                // of its child's key.
                let links = || left.iter().chain(&right);
                let lengths = Lengths {
                    links: links().count(),
                    child_keys: links().map(|link| usize::from(link.key_len)).sum(),
                    aggregates: links().map(|link| link.aggregate.len()).sum(),
                    feature: node.feature.len(),
                    value: node.value.len(),
                };
                let entry = values::entry(
                    load,
                    node.identity,
                    MerkLen::of(lengths.merk_record_len()),
                    node.key,
                    node.value,
                    &mut self.report.values,
                )?;
                match &mut open.values {
                    Values::Own(pages) => (
                        ValueAt::Page(pages.add(load, entry, &mut self.report.values)?),
                        None,
                    ),
                    Values::Undecided(..) => (ValueAt::Undecided, Some(entry)),
                }
            }
        };
        let record = Held::new(&Parts {
            identity: node.identity,
            key: node.key,
            feature: node.feature,
            value_hash: (!(node.value_hash_made && is_inline)).then_some(node.value_hash),
            left,
            right,
            hosting,
            inline: if is_inline { node.value } else { &[] },
            value,
            value_len: u32::try_from(node.value.len())
                .map_err(|_| no_record(lignin_format::v2::Fault::ValueLength))?,
            kind: ValueKind(node.kind),
        })
        .map_err(no_record)?;
        let has_right = record.right.is_some();
        let index = self.arena.hold(record);
        open.nodes += 1;
        self.report.nodes += 1;
        if let Some(mut entry) = entry {
            open.outside += 1;
            entry.node = index;
            if let Values::Undecided(entries, bytes) = &mut open.values {
                *bytes += entry.len();
                entries.push(entry);
                if *bytes >= value::OWN_ROOM / 2 {
                    Self::own_pages(&mut self.arena, open, load, &mut self.report.values)?;
                }
            }
        } else if !is_inline {
            open.outside += 1;
        }
        if has_right {
            open.waiting.push(index);
            return Ok(());
        }
        // A subtree is whole: it is the right child of each node that
        // waits for one with its heights.
        let mut done = index;
        loop {
            Self::sum_below(&mut self.arena, done);
            let whole = self.arena.get(done);
            let found = (height(whole.left.as_ref()), height(whole.right.as_ref()));
            let key_len = whole.key_len();
            let Some(&parent) = open.waiting.last() else {
                break;
            };
            let Some(link) = self.arena.get_mut(parent).link_mut(false) else {
                return Err(MakeError::Broken(
                    "a node waits for a right child it does not name",
                ));
            };
            if (u16::from(link.heights.left), u16::from(link.heights.right)) != found {
                break;
            }
            if link.key_len != key_len {
                let stated = link.key_len;
                return Err(ShapeError::RightKey {
                    stated,
                    found: key_len,
                }
                .into());
            }
            link.at = At::Held(done);
            open.waiting.pop();
            done = parent;
        }
        open.done = Some(done);
        Ok(())
    }

    /// Makes what a record says of all that is held at and under it: the
    /// memory, the bytes in pages, and whether every record there is
    /// held.
    fn sum_below(arena: &mut Arena, index: u32) {
        let record = arena.get(index);
        let (mut below, mut weight, mut pure) = (0, 0, record.names_no_page());
        for under in record.held_below().filter(|&under| under != NONE) {
            let under = arena.get(under);
            below += under.below;
            weight += under.weight;
            pure &= under.pure;
        }
        let own = record.memory() as u64 + u64::from(record.attached);
        let own_weight = u64::from(record.alone) + 2;
        let record = arena.get_mut(index);
        record.below = own + below;
        record.weight = own_weight + weight;
        record.pure = pure;
    }

    /// The memory that is held at and under a record whose sums may be
    /// behind: one that names a record with a page, under which a layout
    /// took records away.
    fn held_under(arena: &Arena, index: u32) -> u64 {
        let mut held = 0;
        let mut stack = vec![index];
        while let Some(index) = stack.pop() {
            let record = arena.get(index);
            match record.pure {
                true => held += record.below,
                false => {
                    held += record.memory() as u64 + u64::from(record.attached);
                    stack.extend(record.held_below().filter(|&under| under != NONE));
                }
            }
        }
        held
    }

    /// Gives a Merk that is being given value pages of its own, and its
    /// values that waited their pages.
    fn own_pages<L: Load>(
        arena: &mut Arena,
        open: &mut Open,
        load: &mut L,
        counts: &mut ValueCounts,
    ) -> Result<(), MakeError> {
        let Values::Undecided(entries, _) = &mut open.values else {
            return Ok(());
        };
        let entries = std::mem::take(entries);
        let mut pages = OwnPages::default();
        for entry in entries {
            let node = entry.node;
            arena.get_mut(node).value = ValueAt::Page(pages.add(load, entry, counts)?);
        }
        open.values = Values::Own(pages);
        Ok(())
    }

    fn end_merk<L: Load>(&mut self, load: &mut L, merk: MerkId) -> Result<Built, MakeError> {
        let mut open = self
            .open
            .take(merk.slot, merk.nonce)
            .ok_or(MakeError::NoSuchMerk)?;
        if !open.waiting.is_empty() {
            return Err(ShapeError::NoRight {
                waiting: open.waiting.len(),
            }
            .into());
        }
        let own_value_pages = match &mut open.values {
            Values::Own(pages) => {
                pages.end(load, &mut self.report.values)?;
                // An empty Merk can be in `Values::Own` with no value
                // page.
                open.nodes > 0 && open.outside == open.nodes
            }
            Values::Undecided(entries, bytes) => {
                if let (Some(root), false) = (open.done, entries.is_empty()) {
                    // Too few for pages of its own: they wait for a
                    // shared page (`docs/lignindb/v2-maker.md`, M15).
                    let small = Small {
                        asking: entries.len() + 1,
                        entries: std::mem::take(entries),
                        bytes: *bytes,
                        page: None,
                    };
                    let index = match self.free_smalls.pop() {
                        Some(index) => index,
                        None => {
                            self.smalls.push(None);
                            (self.smalls.len() - 1) as u32
                        }
                    };
                    let mut memory = 0;
                    for entry in &small.entries {
                        self.arena.get_mut(entry.node).value = ValueAt::Small(index);
                        memory += entry.memory();
                    }
                    let root_record = self.arena.get_mut(root);
                    root_record.small = index;
                    root_record.attached = memory.min(u32::MAX as usize) as u32;
                    Self::sum_below(&mut self.arena, root);
                    self.smalls[index as usize] = Some(small);
                }
                false
            }
        };
        let (slot, nonce) = self.ended.put(Ended {
            root: open.done,
            own_value_pages,
        });
        Ok(Built { slot, nonce })
    }

    /// Lays out the largest subtrees that wait for their parents until
    /// what is held is well within the budget again, or nothing that
    /// waits is worth a layout.
    ///
    /// A subtree of which no record has a page is taken before any
    /// other, the largest first: so the subtrees that are laid out early
    /// lie beside each other and not one inside the other, and a way from
    /// a root passes one of them.
    fn relieve<L: Load>(&mut self, load: &mut L) -> Result<(), MakeError> {
        // A record that leaves memory names the page of its value, so
        // every Merk that is being given gets its value pages now.
        for open in self.open.each_mut() {
            Self::own_pages(&mut self.arena, open, load, &mut self.report.values)?;
        }
        let target = self.params.budget / 8 * 5;
        let mut tried = HashSet::new();
        while self.held() > target {
            let arena = &self.arena;
            // What waits: the left subtree of each node that waits for
            // its right one and the Merks such a node hosts, the subtree
            // that ended last, and the Merks that wait for their hosts.
            let under = |&node: &u32| {
                let record = arena.get(node);
                let right = match record.right.map(|link| link.at) {
                    Some(At::Held(right)) => right,
                    _ => NONE,
                };
                record.held_below().filter(move |&below| below != right)
            };
            let waiting: Vec<u32> = (self.open.each())
                .flat_map(|open| open.waiting.iter().flat_map(under).chain(open.done))
                .chain(self.ended.each().filter_map(|ended| ended.root))
                .filter(|&root| root != NONE)
                .collect();
            // Of each, the subtrees that are held whole.
            let mut whole = Vec::new();
            let mut stack = waiting.clone();
            while let Some(index) = stack.pop() {
                let record = arena.get(index);
                match record.pure {
                    true => whole.push(index),
                    false => stack.extend(record.held_below().filter(|&under| under != NONE)),
                }
            }
            let largest = (whole.into_iter())
                .filter(|root| !tried.contains(root))
                .map(|root| (arena.get(root).below, std::cmp::Reverse(root)))
                .max()
                .filter(|largest| largest.0 >= LEAST_STRETCH);
            // Where none is left, the most that is held under what waits.
            let largest = largest.or_else(|| {
                (waiting.into_iter())
                    .filter(|root| !tried.contains(root) && !arena.get(*root).pure)
                    .map(|root| (Self::held_under(arena, root), std::cmp::Reverse(root)))
                    .max()
                    .filter(|largest| largest.0 >= LEAST_STRETCH)
            });
            let Some((_, std::cmp::Reverse(root))) = largest else {
                break;
            };
            tried.insert(root);
            self.stretch(load, root)?;
            self.report.stretches += 1;
        }
        Ok(())
    }

    /// Gives the values of the small Merk under `index` their shared
    /// page, if they have none yet.
    fn share<L: Load>(&mut self, load: &mut L, index: u32) -> Result<(), MakeError> {
        let Some(small) = self.smalls.get_mut(index as usize).and_then(Option::as_mut) else {
            return Err(MakeError::Broken(
                "a record names the values of a small Merk that are gone",
            ));
        };
        if small.page.is_none() {
            let entries = std::mem::take(&mut small.entries);
            let at = self.report.spine_pages;
            small.page =
                Some(
                    self.shared
                        .take(load, at, entries, small.bytes, &mut self.report.values)?,
                );
        }
        Ok(())
    }

    /// Lays out what is held under `root` before the record above it
    /// came. The top of it stays held: `root`, and as many levels under
    /// it as cost the ways through it least. The records of the level
    /// under those begin pages.
    ///
    /// What stays held is laid out with what comes above, from the top
    /// of that. Its lowest pages end where the pages made here begin,
    /// wherever that is. So the pages made here should be whole to their
    /// bottom, and what does not fill a page under `root` should stay
    /// with the top. Which level that is depends on how deep the subtree
    /// is: each is tried, and the one is taken at which a way passes the
    /// fewest pages, a level that stays held counted as its share of a
    /// page.
    fn stretch<L: Load>(&mut self, load: &mut L, root: u32) -> Result<(), MakeError> {
        let mut levels = vec![vec![root]];
        while levels.len() <= DEEPEST_ANCHOR {
            let last = &levels[levels.len() - 1];
            let next: Vec<u32> = (last.iter())
                .flat_map(|&index| self.arena.get(index).held_below())
                .filter(|&under| under != NONE)
                .collect();
            if next.is_empty() {
                break;
            }
            levels.push(next);
        }
        let begun = (self.filling.as_ref()).map(|(_, records, used)| (*used, records.len()));
        let mut best: Option<(f64, usize, pack::Plan)> = None;
        for (anchor, roots) in levels.iter().enumerate().skip(1) {
            let plan = pack::plan(&self.arena, roots, self.room, begun);
            if plan.records == 0 {
                continue;
            }
            let bytes: usize = plan.pages.iter().map(|page| page.1).sum();
            let bytes = bytes - begun.map_or(0, |begun| begun.0);
            let a_page = (self.room as f64 * plan.records as f64 / bytes.max(1) as f64).max(1.0);
            let cost =
                plan.way as f64 / plan.records as f64 + anchor as f64 / (a_page + 1.0).log2();
            if best.as_ref().is_none_or(|best| cost < best.0) {
                best = Some((cost, anchor, plan));
            }
        }
        let Some((_, anchor, plan)) = best else {
            return Ok(());
        };
        self.make(load, plan, &levels[..anchor], None)?;
        Ok(())
    }

    /// Lays out everything that is held under `root`, from `root` down,
    /// and says where `root` went.
    fn lay_out<L: Load>(
        &mut self,
        load: &mut L,
        root: u32,
    ) -> Result<Option<NodePlace>, MakeError> {
        let begun = (self.filling.as_ref()).map(|(_, records, used)| (*used, records.len()));
        let plan = pack::plan(&self.arena, &[root], self.room, begun);
        self.make(load, plan, &[], Some(root))
    }

    /// Gives the records of `plan` their places and makes its pages, all
    /// but the last, which is as full as what was left over: the next
    /// layout goes on in it, and the builder's end makes it. The records
    /// of `kept`, which stay held, level by level from the top, are told
    /// where the records they name went. Says where the record `watched`
    /// went.
    fn make<L: Load>(
        &mut self,
        load: &mut L,
        plan: pack::Plan,
        kept: &[Vec<u32>],
        watched: Option<u32>,
    ) -> Result<Option<NodePlace>, MakeError> {
        let mut numbered = Vec::with_capacity(plan.pages.len());
        for (page, used) in plan.pages {
            let (number, mut records) = match self.filling.take() {
                Some((number, records, _)) => (number, records),
                None => (load.number()?, Vec::new()),
            };
            for &index in &page {
                let slot = Slot::new(records.len()).ok_or(MakeError::Broken(
                    "a page was planned with too many records",
                ))?;
                self.arena.get_mut(index).placed = Some(NodePlace::new(number, slot));
                records.push(index);
            }
            numbered.push((number, records, used));
        }
        let placed = watched.and_then(|watched| self.arena.get(watched).placed);
        // What stays held is told where the records it names went, and
        // what is held under it now, before those are let go.
        for level in kept.iter().rev() {
            for &index in level {
                let moved: Vec<(u32, NodePlace)> = (self.arena.get(index).held_below())
                    .filter(|&below| below != NONE)
                    .filter_map(|below| Some((below, self.arena.get(below).placed?)))
                    .collect();
                let place = |below: u32| {
                    moved
                        .iter()
                        .find(|(index, _)| *index == below)
                        .map(|found| found.1)
                };
                self.arena.get_mut(index).settle(&place);
                Self::sum_below(&mut self.arena, index);
            }
        }
        self.filling = numbered.pop();
        for (number, records, _) in numbered {
            self.make_page(load, number, &records)?;
        }
        Ok(placed)
    }

    /// Makes the spine page `number` of `records`, which have their
    /// places, writes it and lets its records go.
    fn make_page<L: Load>(
        &mut self,
        load: &mut L,
        number: PageNumber,
        records: &[u32],
    ) -> Result<(), MakeError> {
        let asked = |arena: &Arena, index: u32| {
            let record = arena.get(index);
            let of_value = match record.value {
                ValueAt::Small(small) => small,
                _ => NONE,
            };
            [record.small, of_value]
        };
        // The small Merks whose root or whose value comes into this page
        // get their shared page now.
        for &index in records {
            for small in asked(&self.arena, index) {
                if small != NONE {
                    self.share(load, small)?;
                }
            }
        }
        let smalls = &self.smalls;
        let page_of = |at: ValueAt| -> Option<PageNumber> {
            match at {
                ValueAt::Page(page) => Some(page),
                ValueAt::Small(small) => smalls.get(small as usize)?.as_ref()?.page,
                ValueAt::Inline | ValueAt::Undecided => None,
            }
        };
        let place = load.place()?;
        let (image, used) = pack::image(&self.arena, records, number, place, &page_of)?;
        load.write(number, place, &image)?;
        self.report.spine_pages += 1;
        self.report.spine_bytes += used as u64;
        for &index in records {
            for small in asked(&self.arena, index) {
                if small != NONE {
                    self.answered(small);
                }
            }
            self.arena.release(index);
        }
        Ok(())
    }

    /// One record less asks for the page of the small Merk under `index`.
    fn answered(&mut self, index: u32) {
        if let Some(slot) = self.smalls.get_mut(index as usize)
            && let Some(small) = slot
        {
            small.asking = small.asking.saturating_sub(1);
            if small.asking == 0 {
                *slot = None;
                self.free_smalls.push(index);
            }
        }
    }
}
