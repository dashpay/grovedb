//! The chains of every page, in memory: a directly indexed array with the
//! newest link of each page, and an arena with the older ones.
//!
//! The arena hands out its places one at a time and takes them back. A
//! long-lived reader makes the chains long, and when its links are trimmed
//! away the places they leave are spread over the whole arena. So the
//! chains are put in order again once the arena holds more than
//! [`ARENA_OVER_OLDER`] times the older links and one chunk
//! ([`Chains::compact`]): every chain is copied to a second arena, in the
//! order of the page ids, a step at a time, and the first arena is given
//! back whole.

use std::mem::size_of;

use lignin_format::{
    table::{self, BlockPointer},
    CommitVersion, FileId, PageId,
};

use super::{
    error::LinkError,
    page_table::{Link, LinkKind, Visible},
    trim::trim_plan,
};
use crate::{alloc::Pinned, segment::BlockLocation};

const CHUNK_BITS: u32 = 12;
const CHUNK_LEN: usize = 1 << CHUNK_BITS;
const CHUNK_MASK: usize = CHUNK_LEN - 1;

const KIND_SHIFT: u32 = 28;
const LEN_MASK: u32 = (1 << KIND_SHIFT) - 1;
const BASE: u32 = 1;
const DELTA: u32 = 2;
const FREE: u32 = 3;

/// The arena is put in order once it holds more places than this many
/// times the older links, and one chunk.
pub(super) const ARENA_OVER_OLDER: u64 = 2;

/// A step of a compaction that processes a chunk of the direct array
/// ends after the chain that brings the number of links moved to at least
/// this many, at the end of the chunk, or at a chain that the second
/// arena has no room for, whichever comes first.
pub(super) const STEP_LINKS: usize = CHUNK_LEN;

/// A step that scans a chunk of the direct array ends after the chain
/// that brings the number of links appended by that step to at least this
/// many, or at the end of the chunk, whichever comes first.
pub(super) const SCAN_LINKS: usize = CHUNK_LEN;

#[cfg(test)]
thread_local! {
    /// How many nodes this thread has read from the direct array and the
    /// arena.
    pub(super) static NODES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The links that end a step of a compaction on this thread, in place
    /// of [`STEP_LINKS`].
    pub(super) static STEP_LINKS_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(STEP_LINKS) };
    /// The most places an arena has on this thread.
    pub(super) static MOST_PLACES: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    /// Whether a compaction is due on this thread whatever the arena
    /// holds.
    pub(super) static ALWAYS_DUE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn step_links() -> usize {
    #[cfg(test)]
    return STEP_LINKS_HERE.with(std::cell::Cell::get);
    #[cfg(not(test))]
    STEP_LINKS
}

fn most_places() -> u32 {
    #[cfg(test)]
    return MOST_PLACES.with(std::cell::Cell::get);
    #[cfg(not(test))]
    u32::MAX
}

const _: () = assert!(table::MAX_BLOCK_LEN <= LEN_MASK);
const _: () = assert!(size_of::<Node>() == Chains::LINK_BYTES);

/// One link, or an empty slot.
///
/// `word` holds the block length in its low 28 bits and the kind above
/// them; a word of zero is an empty slot. `older` is the place in the arena
/// of the next older link of the same chain, counted from 1, or zero.
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
struct Node {
    version: u64,
    offset: u64,
    file: u32,
    word: u32,
    older: u32,
}

impl Node {
    const EMPTY: Self = Self {
        version: 0,
        offset: 0,
        file: 0,
        word: 0,
        older: 0,
    };

    fn of(link: Link, block: Option<BlockPointer>, older: u32) -> Self {
        let code = match link.kind {
            LinkKind::Base(_) => BASE,
            LinkKind::Delta(_) => DELTA,
            LinkKind::Free => FREE,
        };
        Self {
            version: link.version.get(),
            offset: block.map_or(0, |block| block.offset()),
            file: block.map_or(0, |block| block.file().get()),
            word: code << KIND_SHIFT | block.map_or(0, |block| block.len()),
            older,
        }
    }

    fn is_empty(&self) -> bool {
        self.word == 0
    }

    fn code(&self) -> u32 {
        self.word >> KIND_SHIFT
    }

    fn version(&self) -> CommitVersion {
        CommitVersion::new(self.version).unwrap_or(CommitVersion::MAX)
    }

    fn location(&self) -> Option<BlockLocation> {
        let file = FileId::new(self.file)?;
        Some(BlockLocation {
            file,
            offset: self.offset,
            len: self.word & LEN_MASK,
        })
    }

    fn points_to(&self, location: BlockLocation) -> bool {
        self.location() == Some(location)
    }

    fn set_block(&mut self, block: BlockPointer) {
        self.offset = block.offset();
        self.file = block.file().get();
        self.word = self.code() << KIND_SHIFT | block.len();
    }

    fn link(&self) -> Option<Link> {
        let kind = match (self.code(), self.location()) {
            (BASE, Some(location)) => LinkKind::Base(location),
            (DELTA, Some(location)) => LinkKind::Delta(location),
            (FREE, _) => LinkKind::Free,
            _ => return None,
        };
        Some(Link {
            version: self.version(),
            kind,
        })
    }
}

fn pointer(location: BlockLocation) -> Result<BlockPointer, LinkError> {
    BlockPointer::new(location.file, location.offset, location.len)
        .map_err(|_| LinkError::InvalidLocation { location })
}

fn new_chunk() -> Box<[Node]> {
    vec![Node::EMPTY; CHUNK_LEN].into_boxed_slice()
}

/// The page whose newest link is in slot `slot` of chunk `chunk` of the
/// direct array, or `None` past the last page id.
fn page_at(chunk: usize, slot: usize) -> Option<PageId> {
    let id = ((chunk as u64) << CHUNK_BITS) + slot as u64 + 1;
    u32::try_from(id).ok().and_then(PageId::new)
}

/// Where a link of a chain is kept: in its page's slot of the direct array,
/// or in the arena.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Head,
    Arena(u32),
}

/// What a trim took out of one chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Trimmed {
    /// Whether the page is left without a link.
    pub(super) vacant: bool,
}

/// Older links of chains: places that are handed out and taken back one at
/// a time.
pub(super) struct Arena {
    /// Place `n` is slot `n - 1`.
    chunks: Vec<Box<[Node]>>,
    /// How many places have held a link.
    used: u32,
    /// The first unused place that held a link before, or zero. Each such
    /// place names the next one in `older`.
    spare: u32,
}

impl Arena {
    const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            used: 0,
            spare: 0,
        }
    }

    /// The places of the chunks it holds.
    fn places(&self) -> u64 {
        (self.chunks.len() as u64) << CHUNK_BITS
    }

    fn bytes(&self) -> usize {
        self.chunks.capacity() * size_of::<Box<[Node]>>()
            + self.chunks.len() * CHUNK_LEN * size_of::<Node>()
    }

    fn get(&self, place: u32) -> Option<Node> {
        let index = place.checked_sub(1)? as usize;
        #[cfg(test)]
        NODES_READ.with(|nodes| nodes.set(nodes.get() + 1));
        Some(self.chunks[index >> CHUNK_BITS][index & CHUNK_MASK])
    }

    fn get_mut(&mut self, place: u32) -> &mut Node {
        let index = (place - 1) as usize;
        &mut self.chunks[index >> CHUNK_BITS][index & CHUNK_MASK]
    }

    /// Puts `node` into a place and returns it.
    fn keep(&mut self, node: Node) -> Result<u32, LinkError> {
        let place = if self.spare != 0 {
            let place = self.spare;
            self.spare = self.get_mut(place).older;
            place
        } else {
            if self.used >= most_places() {
                return Err(LinkError::TableFull);
            }
            let place = self.used + 1;
            if (place - 1) as usize >> CHUNK_BITS == self.chunks.len() {
                self.chunks.push(new_chunk());
            }
            self.used = place;
            place
        };
        *self.get_mut(place) = node;
        Ok(place)
    }

    /// Empties `place` and makes it the first spare one.
    fn free(&mut self, place: u32) {
        *self.get_mut(place) = Node {
            older: self.spare,
            ..Node::EMPTY
        };
        self.spare = place;
    }

    /// Copies the links from place `from` of `old` on, to the oldest, in
    /// their order, and returns the place of the first copy and how many
    /// there are. With no room for them all, it is left holding none.
    fn take_chain(&mut self, old: &Self, mut from: u32) -> Result<(u32, usize), LinkError> {
        let (mut first, mut last, mut links) = (0, 0, 0);
        while let Some(node) = old.get(from) {
            let copy = Node { older: 0, ..node };
            let place = match self.keep(copy) {
                Ok(place) => place,
                Err(error) => {
                    while let Some(copy) = self.get(first) {
                        self.free(first);
                        first = copy.older;
                    }
                    return Err(error);
                }
            };
            match last {
                0 => first = place,
                _ => self.get_mut(last).older = place,
            }
            last = place;
            links += 1;
            from = node.older;
        }
        Ok((first, links))
    }
}

/// A compaction that is under way: the arena that the chains are moved
/// to, in the order of the page ids.
struct Moving {
    /// The older links of the pages that the compaction has passed.
    to: Arena,
    /// How many page ids it has passed, from the first: the older links of
    /// page `id` are in `to` if `id` is not above this.
    passed: u64,
}

/// What one call of [`Chains::compact`] did.
pub(super) enum Compacted {
    /// Nothing: the arena is within its bound.
    Nothing,
    /// One step of a compaction that is not at its end.
    Step,
    /// The last step of a compaction. This is the arena the chains were in
    /// before it, for the caller to drop: no chain uses a place of it.
    Ended(Arena),
}

/// The chains of every page.
pub(super) struct Chains {
    /// The newest link of page `id` is slot `id - 1`.
    heads: Vec<Option<Box<[Node]>>>,
    head_chunks: usize,
    /// The older links, of every page that `moving` has not passed.
    arena: Arena,
    moving: Option<Moving>,
    pages: u64,
    links: u64,
    high_water: u32,
    /// The newest version of a free link that a trim has removed.
    trimmed_free: Option<CommitVersion>,
}

impl Chains {
    /// Bytes one link takes, in the direct array and in the arena.
    pub(super) const LINK_BYTES: usize = 28;

    pub(super) fn new() -> Self {
        Self {
            heads: Vec::new(),
            head_chunks: 0,
            arena: Arena::new(),
            moving: None,
            pages: 0,
            links: 0,
            high_water: 0,
            trimmed_free: None,
        }
    }

    pub(super) fn pages(&self) -> u64 {
        self.pages
    }

    pub(super) fn links(&self) -> u64 {
        self.links
    }

    pub(super) fn high_water(&self) -> Option<PageId> {
        PageId::new(self.high_water)
    }

    pub(super) fn trimmed_free(&self) -> Option<CommitVersion> {
        self.trimmed_free
    }

    pub(super) fn memory_usage(&self) -> usize {
        let moving = self.moving.as_ref();
        size_of::<Self>()
            + self.heads.capacity() * size_of::<Option<Box<[Node]>>>()
            + self.head_chunks * CHUNK_LEN * size_of::<Node>()
            + self.arena.bytes()
            + moving.map_or(0, |moving| moving.to.bytes())
    }

    /// The links that are not the newest of their page: those in the
    /// arena, and in the second arena while a compaction is under way.
    pub(super) fn older_links(&self) -> u64 {
        self.links - self.pages
    }

    /// The places for older links that the table holds memory for.
    #[cfg(test)]
    pub(super) fn arena_places(&self) -> u64 {
        let moving = self.moving.as_ref();
        self.arena.places() + moving.map_or(0, |moving| moving.to.places())
    }

    /// The places of the older links of `page`, from the newest.
    #[cfg(test)]
    pub(super) fn older_places(&self, page: PageId) -> Vec<u32> {
        let places = self.walk(page).filter_map(|(place, _)| match place {
            Place::Head => None,
            Place::Arena(place) => Some(place),
        });
        places.collect()
    }

    /// Whether a compaction is under way, and has passed `page` if it is.
    #[cfg(test)]
    pub(super) fn compaction_passed(&self, page: PageId) -> Option<bool> {
        let moving = self.moving.as_ref()?;
        Some(std::ptr::eq(&moving.to, self.arena_of(page)))
    }

    /// The arena that holds the older links of `page`.
    fn arena_of(&self, page: PageId) -> &Arena {
        match &self.moving {
            Some(moving) if u64::from(page.get()) <= moving.passed => &moving.to,
            _ => &self.arena,
        }
    }

    fn arena_of_mut(&mut self, page: PageId) -> &mut Arena {
        match &mut self.moving {
            Some(moving) if u64::from(page.get()) <= moving.passed => &mut moving.to,
            _ => &mut self.arena,
        }
    }

    fn head(&self, page: PageId) -> Node {
        #[cfg(test)]
        NODES_READ.with(|nodes| nodes.set(nodes.get() + 1));
        let index = (page.get() - 1) as usize;
        match self.heads.get(index >> CHUNK_BITS) {
            Some(Some(chunk)) => chunk[index & CHUNK_MASK],
            _ => Node::EMPTY,
        }
    }

    fn head_mut(&mut self, page: PageId) -> &mut Node {
        let index = (page.get() - 1) as usize;
        let chunk = index >> CHUNK_BITS;
        if chunk >= self.heads.len() {
            self.heads.resize_with(chunk + 1, || None);
        }
        let head_chunks = &mut self.head_chunks;
        let chunk = self.heads[chunk].get_or_insert_with(|| {
            *head_chunks += 1;
            new_chunk()
        });
        &mut chunk[index & CHUNK_MASK]
    }

    fn node_mut(&mut self, page: PageId, place: Place) -> &mut Node {
        match place {
            Place::Head => self.head_mut(page),
            Place::Arena(place) => self.arena_of_mut(page).get_mut(place),
        }
    }

    /// Takes note of `node`, which a trim is removing, and tells `removed` of
    /// it if it points to a block.
    fn trimmed(&mut self, node: Node, removed: &mut Vec<Link>) {
        if node.code() == FREE {
            self.trimmed_free = self.trimmed_free.max(Some(node.version()));
        }
        removed.extend(node.link().filter(|link| link.location().is_some()));
        self.links -= 1;
    }

    /// Takes the links of `page` from `place` on to the oldest out of the
    /// arena, for a trim.
    fn release(&mut self, page: PageId, mut place: u32, removed: &mut Vec<Link>) {
        while let Some(node) = self.arena_of(page).get(place) {
            self.trimmed(node, removed);
            self.arena_of_mut(page).free(place);
            place = node.older;
        }
    }

    /// The links of `page` from the newest to the oldest, each with its
    /// place.
    fn walk(&self, page: PageId) -> impl Iterator<Item = (Place, Node)> + '_ {
        let arena = self.arena_of(page);
        let head = self.head(page);
        let first = (!head.is_empty()).then_some((Place::Head, head));
        std::iter::successors(first, move |(_, node)| {
            let place = node.older;
            arena.get(place).map(|older| (Place::Arena(place), older))
        })
    }

    /// The newest link of `page` that `wanted` accepts, with its place and
    /// the place of the link just newer than it, if there is one.
    fn find(
        &self,
        page: PageId,
        wanted: impl Fn(&Node) -> bool,
    ) -> Option<(Place, Node, Option<Place>)> {
        let mut newer = None;
        for (place, node) in self.walk(page) {
            if wanted(&node) {
                return Some((place, node, newer));
            }
            newer = Some(place);
        }
        None
    }

    pub(super) fn newest(&self, page: PageId) -> Option<Link> {
        self.head(page).link()
    }

    pub(super) fn chain(&self, page: PageId, out: &mut Vec<Link>) {
        let start = out.len();
        out.extend(self.walk(page).filter_map(|(_, node)| node.link()));
        out[start..].reverse();
    }

    pub(super) fn read(
        &self,
        page: PageId,
        at: CommitVersion,
        chain: &mut Vec<BlockLocation>,
    ) -> Option<CommitVersion> {
        self.read_version(page, at, chain)
            .ok()
            .map(|visible| visible.born)
    }

    pub(super) fn read_version(
        &self,
        page: PageId,
        at: CommitVersion,
        chain: &mut Vec<BlockLocation>,
    ) -> Result<Visible, Option<CommitVersion>> {
        chain.clear();
        let mut links = self.walk(page).map(|(_, node)| node);
        let mut next = None;
        let newest = loop {
            match links.next() {
                Some(node) if node.version() > at => next = Some(node.version()),
                Some(node) => break node,
                None => return Err(None),
            }
        };
        if newest.code() == FREE {
            return Err(Some(newest.version()));
        }
        let mut node = newest;
        while let Some(location) = node.location() {
            chain.push(location);
            if node.code() == BASE {
                chain.reverse();
                return Ok(Visible {
                    born: newest.version(),
                    next,
                });
            }
            match links.next() {
                Some(older) => node = older,
                None => break,
            }
        }
        chain.clear();
        Err(None)
    }

    pub(super) fn push(&mut self, page: PageId, link: Link) -> Result<(), LinkError> {
        let block = link.location().map(pointer).transpose()?;
        let head = self.head(page);
        let older = if head.is_empty() {
            if matches!(link.kind, LinkKind::Delta(_)) {
                return Err(LinkError::DeltaWithoutBase);
            }
            0
        } else {
            if link.version < head.version() {
                return Err(LinkError::OutOfOrder {
                    newest: head.version(),
                    version: link.version,
                });
            }
            match (head.code(), link.kind) {
                (FREE, LinkKind::Delta(_)) => return Err(LinkError::DeltaWithoutBase),
                (FREE, LinkKind::Free) => return Err(LinkError::AlreadyFree),
                _ => {}
            }
            self.arena_of_mut(page).keep(head)?
        };
        *self.head_mut(page) = Node::of(link, block, older);
        self.links += 1;
        if older == 0 {
            self.pages += 1;
            self.high_water = self.high_water.max(page.get());
        }
        Ok(())
    }

    pub(super) fn consolidate(
        &mut self,
        page: PageId,
        through: BlockLocation,
        base: BlockLocation,
    ) -> Result<CommitVersion, LinkError> {
        let block = pointer(base)?;
        let (place, node, newer) = self
            .find(page, |node| node.points_to(through))
            .ok_or(LinkError::NotInChain { location: through })?;
        let link = Link {
            version: node.version(),
            kind: LinkKind::Base(base),
        };
        match (place, newer) {
            (Place::Arena(place), Some(newer)) => {
                let base = Node::of(link, Some(block), place);
                let base = self.arena_of_mut(page).keep(base)?;
                self.node_mut(page, newer).older = base;
            }
            _ => {
                let older = self.arena_of_mut(page).keep(node)?;
                *self.head_mut(page) = Node::of(link, Some(block), older);
            }
        }
        self.links += 1;
        Ok(link.version)
    }

    pub(super) fn relocate(
        &mut self,
        page: PageId,
        from: BlockLocation,
        to: BlockLocation,
    ) -> Result<(), LinkError> {
        let block = pointer(to)?;
        let (place, _, _) = self
            .find(page, |node| node.points_to(from))
            .ok_or(LinkError::NotInChain { location: from })?;
        self.node_mut(page, place).set_block(block);
        Ok(())
    }

    pub(super) fn trim(
        &mut self,
        page: PageId,
        oldest: CommitVersion,
        removed: &mut Vec<Link>,
    ) -> Trimmed {
        let Some((place, node, newer)) = self.find(page, |node| {
            node.version() <= oldest && node.code() != DELTA
        }) else {
            return Trimmed {
                vacant: self.head(page).is_empty(),
            };
        };
        if node.code() == BASE {
            self.node_mut(page, place).older = 0;
            self.release(page, node.older, removed);
            return Trimmed { vacant: false };
        }
        match (place, newer) {
            (Place::Arena(place), Some(newer)) => {
                self.node_mut(page, newer).older = 0;
                self.release(page, place, removed);
                Trimmed { vacant: false }
            }
            _ => {
                *self.head_mut(page) = Node::EMPTY;
                self.pages -= 1;
                self.trimmed(node, removed);
                self.release(page, node.older, removed);
                Trimmed { vacant: true }
            }
        }
    }

    /// The trim of T11 while the pins are as `pinned` says: every link of
    /// the chain of `page` goes that [`trim_plan`] says goes.
    pub(super) fn trim_pinned(
        &mut self,
        page: PageId,
        pinned: &Pinned,
        removed: &mut Vec<Link>,
    ) -> Trimmed {
        if pinned.below().is_empty() {
            return self.trim(page, pinned.from(), removed);
        }
        // The chain from its newest link, and the same links oldest first.
        let nodes: Vec<(Place, Node)> = self.walk(page).collect();
        let links: Vec<Link> = (nodes.iter().rev())
            .filter_map(|(_, node)| node.link())
            .collect();
        let mut goes = Vec::new();
        if links.len() != nodes.len() || trim_plan(&links, pinned, &mut goes) == 0 {
            return Trimmed {
                vacant: nodes.is_empty(),
            };
        }
        let goes = |at: usize| goes[nodes.len() - 1 - at];
        if goes(0) {
            // The newest link goes only where every link goes: it is a
            // free link, and no pin reads what is older.
            *self.head_mut(page) = Node::EMPTY;
            self.pages -= 1;
            for &(place, node) in &nodes {
                self.trimmed(node, removed);
                if let Place::Arena(place) = place {
                    self.arena_of_mut(page).free(place);
                }
            }
            return Trimmed { vacant: true };
        }
        // Each link that stays names the next older one that stays.
        let mut newer = Place::Head;
        for (at, &(place, node)) in nodes.iter().enumerate().skip(1) {
            let Place::Arena(older) = place else {
                continue;
            };
            if goes(at) {
                self.trimmed(node, removed);
                self.arena_of_mut(page).free(older);
            } else {
                self.node_mut(page, newer).older = older;
                newer = place;
            }
        }
        self.node_mut(page, newer).older = 0;
        Trimmed { vacant: false }
    }

    /// Takes the links with a version above `version` off the chain of
    /// `page`, from the newest.
    fn pop_after(&mut self, page: PageId, version: CommitVersion) {
        loop {
            let head = self.head(page);
            if head.is_empty() || head.version() <= version {
                return;
            }
            let newest = match self.arena_of(page).get(head.older) {
                Some(older) => {
                    self.arena_of_mut(page).free(head.older);
                    older
                }
                None => {
                    self.pages -= 1;
                    Node::EMPTY
                }
            };
            *self.head_mut(page) = newest;
            self.links -= 1;
        }
    }

    pub(super) fn discard_after(&mut self, version: CommitVersion) -> u64 {
        let before = self.links;
        for chunk in 0..self.heads.len() {
            if self.heads[chunk].is_none() {
                continue;
            }
            for slot in 0..CHUNK_LEN {
                if let Some(page) = page_at(chunk, slot) {
                    self.pop_after(page, version);
                }
            }
        }
        before - self.links
    }

    /// From `from` on, scans the first allocated chunk and appends whole
    /// chains in ascending page id order, each oldest first. A step
    /// through a chunk ends after the chain that brings the number of
    /// links appended by that step to at least [`SCAN_LINKS`], or at the
    /// end of the chunk, whichever comes first. Returns the next page id,
    /// or `None` if there is no allocated chunk to scan or the step
    /// reaches the end of the page id range.
    pub(super) fn scan(&self, from: PageId, out: &mut Vec<(PageId, Link)>) -> Option<PageId> {
        let from = (from.get() - 1) as usize;
        let first = from >> CHUNK_BITS;
        let (chunk, heads) = self
            .heads
            .iter()
            .enumerate()
            .skip(first)
            .find_map(|(chunk, heads)| Some((chunk, heads.as_ref()?)))?;
        let skip = if chunk == first { from & CHUNK_MASK } else { 0 };
        let before = out.len();
        for (slot, head) in heads.iter().enumerate().skip(skip) {
            if head.is_empty() {
                continue;
            }
            let Some(page) = page_at(chunk, slot) else {
                continue;
            };
            let start = out.len();
            out.extend(
                self.walk(page)
                    .filter_map(|(_, node)| Some((page, node.link()?))),
            );
            out[start..].reverse();
            if out.len() - before >= SCAN_LINKS {
                return page_at(chunk, slot + 1);
            }
        }
        page_at(chunk + 1, 0)
    }

    /// Whether a compaction is under way, or the arena holds more places
    /// than [`ARENA_OVER_OLDER`] times the older links and one chunk.
    pub(super) fn compaction_waits(&self) -> bool {
        #[cfg(test)]
        if ALWAYS_DUE.with(std::cell::Cell::get) {
            return true;
        }
        self.moving.is_some()
            || self.arena.places() > ARENA_OVER_OLDER * self.older_links() + CHUNK_LEN as u64
    }

    /// One step of a compaction, if one is under way or the arena is over
    /// its bound ([`Self::compaction_waits`]).
    ///
    /// A compaction copies the older links of every page to a second
    /// arena, page by page in the order of the page ids and each chain
    /// from its newest link. A step goes on from where the step before
    /// came to, in the first chunk of the direct array from there on. It
    /// ends after the chain that brings the number of links copied to at
    /// least [`STEP_LINKS`], at the end of the chunk, or at a chain that
    /// the second arena has no room for, which it leaves where it is. The
    /// step that finds no chunk left ends the compaction: the second
    /// arena is the arena from then on.
    ///
    /// In between, the older links of a page are in one arena, whole: in
    /// the second if the compaction has passed the page, and else in the
    /// first. So every other operation reads and changes a chain as
    /// before, in the arena of its page.
    pub(super) fn compact(&mut self) -> Compacted {
        if !self.compaction_waits() {
            return Compacted::Nothing;
        }
        let Self {
            heads,
            arena,
            moving,
            ..
        } = self;
        let Moving { to, passed } = moving.get_or_insert(Moving {
            to: Arena::new(),
            passed: 0,
        });
        let first = (*passed >> CHUNK_BITS) as usize;
        let next = heads
            .iter_mut()
            .enumerate()
            .skip(first)
            .find_map(|(chunk, heads)| Some((chunk, heads.as_mut()?)));
        let Some((chunk, heads)) = next else {
            let moved = moving.take().map_or_else(Arena::new, |moving| moving.to);
            return Compacted::Ended(std::mem::replace(arena, moved));
        };
        let skip = if chunk == first {
            *passed as usize & CHUNK_MASK
        } else {
            0
        };
        let before = (chunk as u64) << CHUNK_BITS;
        let step = step_links();
        let mut links = 0;
        for (slot, head) in heads.iter_mut().enumerate().skip(skip) {
            if head.older == 0 {
                continue;
            }
            // An arena that is full takes no chain. The page keeps its
            // links where they are, and the next step begins with it.
            let Ok((older, moved)) = to.take_chain(arena, head.older) else {
                *passed = before + slot as u64;
                return Compacted::Step;
            };
            head.older = older;
            links += moved;
            if links >= step {
                *passed = before + slot as u64 + 1;
                return Compacted::Step;
            }
        }
        *passed = before + CHUNK_LEN as u64;
        Compacted::Step
    }
}
