//! The page table: one lock around the chains of every page.

use std::{
    fmt,
    sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use lignin_format::{CommitVersion, PageId};

use super::{
    chains::{Chains, Compacted},
    error::LinkError,
};
use crate::{alloc::Pinned, segment::BlockLocation};

/// What one link of a chain is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// The block holds the base image of the page as the link's version left
    /// it.
    Base(BlockLocation),
    /// The block holds a run of deltas that brings the page from the link
    /// before it to the link's version.
    Delta(BlockLocation),
    /// The page was freed at the link's version.
    Free,
}

/// One link of a page's chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Link {
    /// The commit version the link brings the page to: the version at which
    /// the page version it completes was born.
    pub version: CommitVersion,
    /// What the link is.
    pub kind: LinkKind,
}

impl Link {
    /// A base image of the page as `version` left it, in the block at
    /// `location`.
    pub const fn base(version: CommitVersion, location: BlockLocation) -> Self {
        Self {
            version,
            kind: LinkKind::Base(location),
        }
    }

    /// A run of deltas that brings the page to `version`, in the block at
    /// `location`.
    pub const fn delta(version: CommitVersion, location: BlockLocation) -> Self {
        Self {
            version,
            kind: LinkKind::Delta(location),
        }
    }

    /// The mark of a page that the commit of `version` freed.
    pub const fn free(version: CommitVersion) -> Self {
        Self {
            version,
            kind: LinkKind::Free,
        }
    }

    /// The block the link points to, if it has one.
    pub const fn location(&self) -> Option<BlockLocation> {
        match self.kind {
            LinkKind::Base(location) | LinkKind::Delta(location) => Some(location),
            LinkKind::Free => None,
        }
    }
}

/// The versions one page version stands for, as its chain has them
/// ([`PageTable::read_version`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Visible {
    /// The version at which the page version was born: the version of the
    /// newest link a reader is given.
    pub born: CommitVersion,
    /// The version of the link that follows that newest link in the chain,
    /// of whatever kind, or `None` if it is the chain's newest link.
    pub next: Option<CommitVersion>,
}

/// The page table: for every page id, the chain of blocks that hold the
/// page.
///
/// See [the module documentation](super) for what a chain is and for the
/// rules on changing one.
///
/// Every method takes `&self` and may be called from any thread. Each is one
/// step under the table's own lock: a read never sees half of a change, and
/// nothing else is locked or called while the lock is held.
pub struct PageTable {
    chains: RwLock<Chains>,
}

impl Default for PageTable {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PageTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let chains = self.read_lock();
        f.debug_struct("PageTable")
            .field("pages", &chains.pages())
            .field("links", &chains.links())
            .field("high_water", &chains.high_water())
            .finish()
    }
}

impl PageTable {
    /// Bytes of memory one link takes.
    pub const LINK_BYTES: usize = Chains::LINK_BYTES;

    /// A table with no page.
    pub fn new() -> Self {
        Self::from_chains(Chains::new())
    }

    pub(super) fn from_chains(chains: Chains) -> Self {
        Self {
            chains: RwLock::new(chains),
        }
    }

    fn read_lock(&self) -> RwLockReadGuard<'_, Chains> {
        self.chains.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_lock(&self) -> RwLockWriteGuard<'_, Chains> {
        self.chains.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The chains, for a test that looks at where their links are.
    #[cfg(test)]
    pub(super) fn chains(&self) -> RwLockReadGuard<'_, Chains> {
        self.read_lock()
    }

    /// The newest link of `page`, or `None` if the page has no link.
    ///
    /// This is one indexed read: the page id is the index, and no chain is
    /// followed.
    pub fn newest(&self, page: PageId) -> Option<Link> {
        self.read_lock().newest(page)
    }

    /// Finds the blocks that hold `page` as a reader at the version `at`
    /// sees it, and returns the version at which that page version was born.
    ///
    /// `chain` is cleared and then holds the base image first and the delta
    /// runs to apply to it after it, in order. Returns `None`, with `chain`
    /// empty, if no link of the page is that old or the page was freed by
    /// then.
    ///
    /// The table knows what was written to segments. A change that only the
    /// log and the buffer pool hold has no link yet, so the answer is the
    /// newest page version at or before `at` that was written back.
    pub fn read(
        &self,
        page: PageId,
        at: CommitVersion,
        chain: &mut Vec<BlockLocation>,
    ) -> Option<CommitVersion> {
        self.read_lock().read(page, at, chain)
    }

    /// Finds the blocks that hold `page` as a reader at the version `at`
    /// sees it, as [`Self::read`] does, and returns the version at which
    /// that page version was born with the version of the link that follows
    /// it. Both are of one moment, which is what the buffer pool asks of a
    /// page that is loaded.
    ///
    /// When the page has no version at `at`, `chain` is empty and the error
    /// is the version of the commit that freed the page, if one did.
    pub fn read_version(
        &self,
        page: PageId,
        at: CommitVersion,
        chain: &mut Vec<BlockLocation>,
    ) -> Result<Visible, Option<CommitVersion>> {
        self.read_lock().read_version(page, at, chain)
    }

    /// Adds every link of `page` to `out`, from the oldest to the newest.
    pub fn chain(&self, page: PageId, out: &mut Vec<Link>) {
        self.read_lock().chain(page, out);
    }

    /// Adds `link` to the chain of `page` as its newest link.
    ///
    /// Its version must not be lower than the version of the chain's newest
    /// link. A delta needs a base image or a delta beneath it, a freed page
    /// takes only a base image, and a location must be one a block can have.
    pub fn push(&self, page: PageId, link: Link) -> Result<(), LinkError> {
        self.write_lock().push(page, link)
    }

    /// Adds the base image at `base` to the chain of `page`, right after the
    /// link that points to `through`, and returns the version it has, which
    /// is that link's.
    ///
    /// The image must hold the page exactly as the chain up to and including
    /// that link gives it. Links that were added after `through` stay in
    /// front of the new image. The links the image replaces stay as well,
    /// for the readers that still need them, until [`Self::trim`] removes
    /// them.
    ///
    /// Fails with [`LinkError::NotInChain`] if no link points to `through`
    /// any more. The image is then of no use.
    pub fn consolidate(
        &self,
        page: PageId,
        through: BlockLocation,
        base: BlockLocation,
    ) -> Result<CommitVersion, LinkError> {
        self.write_lock().consolidate(page, through, base)
    }

    /// Points the link of `page` that points to `from` at `to` instead,
    /// where the same block has been copied.
    ///
    /// Fails with [`LinkError::NotInChain`] if no link points to `from` any
    /// more: the block was superseded and trimmed while it was copied, and
    /// the copy is dead.
    pub fn relocate(
        &self,
        page: PageId,
        from: BlockLocation,
        to: BlockLocation,
    ) -> Result<(), LinkError> {
        self.write_lock().relocate(page, from, to)
    }

    /// Removes from the chain of `page` every link that no reader at the
    /// version `oldest` or later needs, and adds the ones that point to a
    /// block to `removed`. Returns whether the page is left without a link.
    ///
    /// What stays is the newest base image at or before `oldest` and
    /// everything newer than it. If the page was freed at or before
    /// `oldest`, the mark and everything older go, and the table remembers
    /// the version of the mark ([`Self::trimmed_free`]).
    pub fn trim(&self, page: PageId, oldest: CommitVersion, removed: &mut Vec<Link>) -> bool {
        self.write_lock().trim(page, oldest, removed).vacant
    }

    /// Removes from the chain of `page` every link that no reader needs
    /// while the pins are as `pinned` says, and adds the ones that point
    /// to a block to `removed`. Returns whether the page is left without a
    /// link.
    ///
    /// **What stays is what a reader can be given** (`page-table.md` T11):
    /// by a reader on a pinned version, the page version of that version,
    /// which is one link and the links before it back to its base image;
    /// and by a reader on [`Pinned::from`] or any later version, the
    /// newest base image at or before [`Pinned::from`] and everything
    /// newer. The links between, of page versions that were written back
    /// after a pin was taken and superseded since, go: no pin can see
    /// them (`transactions.md` PV3, the exact test). A free link goes only
    /// with every link older than it, as in [`Self::trim`], or from under
    /// a newer base image that stays, and the table remembers the newest
    /// free link it removed ([`Self::trimmed_free`]).
    ///
    /// With no pinned version below [`Pinned::from`] this is
    /// [`Self::trim`] at that version. The caller vouches for `pinned` as
    /// it does for the version there: it is an answer of
    /// [`Pins::pinned`](crate::alloc::Pins::pinned), and every operation
    /// that was running when it was given has ended.
    pub fn trim_by(&self, page: PageId, pinned: &Pinned, removed: &mut Vec<Link>) -> bool {
        self.write_lock().trim_pinned(page, pinned, removed).vacant
    }

    /// Removes every link with a version above `version`, from every chain,
    /// and returns how many there were.
    ///
    /// A recovery that lands on `version` calls this on the table it
    /// loaded. A checkpoint is named only once the log is durable through
    /// every link it holds ([`TableCheckpoints::install`]), so the answer
    /// is zero. If it is not, that rule was broken, and what is left is the
    /// table of `version` only if the links that the removed ones had
    /// replaced were still in their chains.
    ///
    /// [`TableCheckpoints::install`]: super::TableCheckpoints::install
    pub fn discard_after(&self, version: CommitVersion) -> u64 {
        self.write_lock().discard_after(version)
    }

    /// The number of pages that have at least one link. A page whose only
    /// link says it was freed counts.
    pub fn pages(&self) -> u64 {
        self.read_lock().pages()
    }

    /// The number of links in all chains.
    pub fn links(&self) -> u64 {
        self.read_lock().links()
    }

    /// The highest page id that has had a link since the table was made or
    /// loaded.
    pub fn high_water(&self) -> Option<PageId> {
        self.read_lock().high_water()
    }

    /// The newest version of a free link that [`Self::trim`] has removed
    /// since the table was made or loaded, or `None` if it has removed none.
    ///
    /// A page that was freed at or before this version can have no link
    /// left, so the table no longer says that the page was in use before.
    /// A checkpoint of the table is therefore named only once the log is
    /// durable through this version ([`CheckpointInfo::log_needed`]): a
    /// recovery then never lands where such a page is still in use.
    ///
    /// [`CheckpointInfo::log_needed`]: super::CheckpointInfo::log_needed
    pub fn trimmed_free(&self) -> Option<CommitVersion> {
        self.read_lock().trimmed_free()
    }

    /// The bytes of memory the table holds.
    pub fn memory_usage(&self) -> usize {
        std::mem::size_of::<Self>() - std::mem::size_of::<Chains>()
            + self.read_lock().memory_usage()
    }

    /// Makes one step of putting the older links in order, if that is
    /// under way or due, and returns whether it made one.
    ///
    /// The places that removed links leave are used again one by one, so
    /// after many links were added and removed, as under a reader that
    /// stayed long, the older links of a chain can lie far from each other
    /// in an arena that is mostly unused. It is due once the arena holds
    /// more places than twice the older links and one chunk of 4096. The
    /// older links are then copied to a second arena, page by page in the
    /// order of the page ids and each chain from its newest link, and the
    /// arena they were in is given back by the step that finds no chunk
    /// of the table's array left.
    ///
    /// A step that processes a chunk copies whole chains within a run of
    /// at most 4096 page ids. It ends after the chain that brings the
    /// number of links copied to at least 4096, at the end of the run, or
    /// at a chain that the second arena has no room for, whichever comes
    /// first. The other operations can go on between calls. No chain is
    /// changed by it: every read gives what it gave before
    /// (`page-table.md` T19).
    pub fn compact(&self) -> bool {
        if !self.read_lock().compaction_waits() {
            return false;
        }
        let compacted = self.write_lock().compact();
        match compacted {
            Compacted::Nothing => false,
            Compacted::Step => true,
            // The arena is given back with the lock released.
            Compacted::Ended(emptied) => {
                drop(emptied);
                true
            }
        }
    }

    /// From `from` on, scans the first allocated chunk and appends whole
    /// chains in ascending page id order, each oldest first. A step
    /// through a chunk ends after the chain that brings the number of
    /// links appended by that step to at least 4096, or at the end of the
    /// chunk, whichever comes first. Returns the next page id, or `None`
    /// if there is no allocated chunk to scan or the step reaches the end
    /// of the page id range. A step can append no links.
    ///
    /// The read lock covers the step, which appends at most 4095 links
    /// and one whole chain. The table can change between steps. A walk
    /// from [`PageId::MIN`] that follows the returned cursors gives every
    /// page that has a link throughout the walk exactly once, with each
    /// chain as it was at one moment. It may give or omit a page that
    /// gains its first link or loses its last during the walk.
    pub fn scan(&self, from: PageId, out: &mut Vec<(PageId, Link)>) -> Option<PageId> {
        self.read_lock().scan(from, out)
    }
}
