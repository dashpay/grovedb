//! A session of the writer: what its transactions share.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError, Weak,
    },
};

use lignin_format::CellAddress;
use lignin_tree::{
    layer::{of_cell, Generation, Identity, Layers, Ordered, Source},
    node::NodeHandle,
};

use super::{
    error::WriterError,
    set::{holds, Wrote},
    stands::{PagesEntry, Standing, Subtrees},
    txn::{State, Txn},
};
use crate::txn::{Column, Subtree, Unit};

/// The flat records that a commit wrote, each put or removed.
pub(super) type FlatPart = BTreeMap<(Unit, Box<[u8]>), Option<Arc<[u8]>>>;

/// The key that the flat record under `key` has among the flat records
/// of a view, in `column` of the Merk whose flat records are kept under
/// `merk`: the column, that generation, and the record's key. The
/// records of one column of a Merk lie together, in the order of their
/// keys, and a Merk that is made again under a prefix has none of the
/// Merk before it.
pub(super) fn flat_key(column: Column, merk: Generation, key: &[u8]) -> Vec<u8> {
    let column = match column {
        Column::Data => 0,
        Column::Aux => 1,
        Column::Roots => 2,
        Column::Meta => 3,
    };
    let mut whole = Vec::with_capacity(9 + key.len());
    whole.push(column);
    whole.extend_from_slice(&merk.get().to_be_bytes());
    whole.extend_from_slice(key);
    whole
}

/// One committed version of a session: what every operation that reads it
/// is answered from, with the pages under the layer.
///
/// A view shares with the view before it everything that the commit
/// between them did not write, so a commit costs by what it wrote,
/// however long the session has run. Nothing takes an entry out of this
/// layer: it holds every node and flat record that the session's commits
/// wrote, each once.
#[derive(Debug, Clone, Default)]
pub struct View {
    pub(super) version: u64,
    pub(super) nodes: Layers,
    /// The flat records the commits wrote, each put or removed, by
    /// [`flat_key`].
    pub(super) flat: Ordered<Option<Arc<[u8]>>>,
    /// What the commits entered, took out and left under the prefixes.
    pub(super) subtrees: Subtrees,
}

impl View {
    /// How many commits of the session the view holds.
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// The groups of nodes the view is read through.
    pub const fn nodes(&self) -> &Layers {
        &self.nodes
    }

    /// What the view holds of the flat record under `key` in `column`
    /// of the Merk whose flat records are kept under `merk`:
    /// `Some(None)` where a commit removed it.
    pub fn flat(&self, column: Column, merk: Generation, key: &[u8]) -> Option<Option<&Arc<[u8]>>> {
        let held = self.flat.get(&flat_key(column, merk, key));
        held.map(Option::as_ref)
    }
}

/// What a session counted, for whoever measures it.
#[derive(Debug, Default)]
pub struct Counts {
    /// Reads of a node that an entry of the layer answered.
    pub hits: AtomicU64,
    /// Reads of a node that the pages under the layer answered.
    pub misses: AtomicU64,
    /// Reads of a node by its key that the layer or the pages answered
    /// by a search.
    pub by_key: AtomicU64,
    /// Of those, the reads that came with a place which did not hold.
    pub by_key_lost: AtomicU64,
    /// Of those, the reads with no place of the root of a Merk as the
    /// pages have it, of which the transaction held no entry.
    pub by_key_root: AtomicU64,
    /// Of those, the other reads that came with no place.
    pub by_key_unplaced: AtomicU64,
    /// Reads with no place of the root of a Merk that an entry of the
    /// layer answered by the root's identity.
    pub roots: AtomicU64,
    /// Reads with no place of the root of a Merk that the record of its
    /// host named, where the pages' entry of the Merk did not: no key
    /// was looked for.
    pub roots_by_host: AtomicU64,
    /// Reads of the pages that the application of a write made.
    pub base_reads_at_writes: AtomicU64,
    /// Nodes written with their hashes alone changed.
    pub hashes: AtomicU64,
    /// Nodes written as records.
    pub records: AtomicU64,
    /// Nodes made.
    pub made: AtomicU64,
    /// Nodes removed.
    pub removed: AtomicU64,
    /// Values stated that the transaction held with other bytes or not at
    /// all.
    pub stated: AtomicU64,
    /// Values stated that the transaction held byte for byte.
    pub same: AtomicU64,
    /// Batches applied.
    pub applications: AtomicU64,
    /// Batches with a change set applied by key. In everything: the
    /// stamp their handles saw was not the transaction's any more, or
    /// none was told. In one Merk or more: the subtrees of the batch
    /// took the Merk out, made it again or brought it.
    pub by_key_applications: AtomicU64,
    /// Nodes that their handles made and that took their identities
    /// with nothing looked up, while another Merk than theirs may hold
    /// a record that its tree does not reach.
    pub made_beside_unreached: AtomicU64,
    /// Subtrees that a batch entered.
    pub entered: AtomicU64,
    /// Subtrees that a batch took out: by a drop or a clear.
    pub taken_out: AtomicU64,
    /// Enters if absent that found a committed subtree as they state
    /// it, each kept by its transaction.
    pub found: AtomicU64,
    /// Commits that were stated as a group of the log.
    pub groups: AtomicU64,
    /// Of those, the commits with a move or a clear, whose group leaves
    /// out the rows of it.
    pub groups_without_rows: AtomicU64,
    /// The bytes of those groups.
    pub group_bytes: AtomicU64,
}

impl Counts {
    pub(super) fn add(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct Published {
    pub(super) view: Arc<View>,
    /// What the newest commits wrote, each with its version.
    pub(super) commits: VecDeque<(u64, Arc<Wrote>)>,
}

/// What a session knows of a prefix.
struct Known {
    /// The generation it gives to the Merk that the pages have there.
    generation: Generation,
    /// What the pages hold of the subtree, once that was asked: it does
    /// not change while the session lives.
    pages: Option<Option<Arc<Standing>>>,
}

/// The subtrees that a session has given a generation, in the order of
/// their prefixes. A subtree is listed where it is first seen, which is
/// all that a read or a write pays, and is put in its place where the
/// order is asked for: by a step of a cursor from no key.
#[derive(Default)]
struct Seen {
    fresh: Vec<Subtree>,
    order: BTreeSet<Subtree>,
}

/// What the transactions of one writer share: the identities given out,
/// the newest view, and the lock that one commit holds at a time.
pub struct Session {
    pub(super) source: Source,
    /// The first page number that no cell under the layer has.
    pages: u32,
    known: Mutex<HashMap<Subtree, Known>>,
    seen: Mutex<Seen>,
    /// Whether a commit holds the record of each host to the root of
    /// the Merk it hosts, in a debug build (`Txn::commit`).
    pub(super) hosts_held: bool,
    published: Mutex<Published>,
    /// The version of the newest view.
    pub(super) latest: AtomicU64,
    pub(super) commit: Mutex<()>,
    /// The group of the newest commit, as the log of the new store
    /// would hold it (`super::group`): kept until the next commit. With
    /// it, whether that commit held a move or a clear: its group then
    /// leaves out the rows of the flat tree that the move or the clear
    /// writes.
    pub(super) group: Mutex<(Vec<u8>, bool)>,
    /// The prefix of the base Merk of the store, where the session was
    /// told it: the log names that Merk as what it is.
    pub(super) base: Option<Subtree>,
    /// The transactions that are open, each by what it holds: a commit
    /// compares its key set with each of them when it is published
    /// (`transactions.md` CF3).
    open: Mutex<Vec<Weak<Mutex<State>>>>,
    counts: Counts,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("version", &self.view().version)
            .finish_non_exhaustive()
    }
}

/// How many commits a session keeps the key sets of: what a write that
/// keeps a value of the committed state is dated against
/// (`transactions.md` CF2a, CF3). A read from further back is one that
/// cannot be dated. The conflict rule itself needs none of them: a commit
/// is compared with every open transaction when it is published.
const KEPT_COMMITS: usize = 64;

impl Session {
    /// A session over pages whose numbers are below `pages`.
    pub fn over(pages: u32) -> Result<Self, WriterError> {
        Ok(Self {
            source: Source::above(pages).ok_or(WriterError::BaseTooLarge)?,
            pages: pages.max(1),
            known: Mutex::default(),
            seen: Mutex::default(),
            hosts_held: true,
            published: Mutex::new(Published {
                view: Arc::default(),
                commits: VecDeque::new(),
            }),
            latest: AtomicU64::new(0),
            commit: Mutex::default(),
            group: Mutex::default(),
            base: None,
            open: Mutex::default(),
            counts: Counts::default(),
        })
    }

    /// The session, for a caller of a test that writes the Merk under an
    /// element and leaves the element's node as it was: no commit holds
    /// the record of a host to the root of its Merk.
    #[cfg(test)]
    pub(crate) fn with_hosts_left_behind(mut self) -> Self {
        self.hosts_held = false;
        self
    }

    /// A transaction of the session.
    pub fn begin(&self) -> Txn<'_> {
        Txn::new(self)
    }

    /// The identity of the node whose cell the pages under the layer
    /// have at `address` ([`of_cell`]). A cell of a page that the session
    /// was not made over is refused: its identity is one that the
    /// session gives, or has given, to a node it makes.
    pub(super) fn of_base(&self, address: CellAddress) -> Result<Option<Identity>, WriterError> {
        let page = address.page().get();
        if page >= self.pages {
            return Err(WriterError::Base(format!(
                "a cell of the page {page} is read, and the layer was made over the pages below {}",
                self.pages
            )));
        }
        Ok(of_cell(address))
    }

    /// The identity of the node that the handle `at` names: of a node
    /// that has no cell its own, and of a cell that of [`Self::of_base`].
    pub(super) fn identity_at(&self, at: NodeHandle) -> Result<Option<Identity>, WriterError> {
        match at.has_no_cell() {
            true => Ok(of_cell(at.address())),
            false => self.of_base(at.address()),
        }
    }

    /// The newest view.
    pub fn view(&self) -> Arc<View> {
        Arc::clone(&self.published().view)
    }

    /// The first page number that no cell under the layer has.
    pub(super) const fn pages(&self) -> u32 {
        self.pages
    }

    /// The version of the newest view.
    pub fn version(&self) -> u64 {
        self.latest.load(Ordering::Acquire)
    }

    /// The session, told that the Merk under `base` is the base Merk of
    /// the store: the one that no element hosts and that every other
    /// hangs below.
    #[must_use]
    pub fn with_base(mut self, base: Subtree) -> Self {
        self.base = Some(base);
        self
    }

    /// The group of the newest commit, as the log of the new store
    /// would hold it: no bytes before the first commit.
    pub fn group(&self) -> Vec<u8> {
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        group.0.clone()
    }

    /// Whether the group of the newest commit leaves rows out: the
    /// commit held a move or a clear of a subtree. A move writes the
    /// entries and the flat records of what it moves under their new
    /// prefixes, and a clear the flat records that stay under the new
    /// generation; this writer states neither. Whoever reads a group as
    /// the whole of its commit asks this first.
    pub fn group_leaves_rows_out(&self) -> bool {
        let group = self.group.lock().unwrap_or_else(PoisonError::into_inner);
        group.1
    }

    /// What the session counted.
    pub const fn counts(&self) -> &Counts {
        &self.counts
    }

    pub(super) fn published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A generation that no Merk has had.
    pub(super) fn new_generation(&self) -> Result<Generation, WriterError> {
        let identity = self.source.take().ok_or(WriterError::NoIdentityLeft)?;
        Generation::new(identity.get()).ok_or(WriterError::NoIdentityLeft)
    }

    /// The generation of the Merk that the pages have under `subtree`:
    /// the same for every transaction and view of the session.
    pub fn generation(&self, subtree: Subtree) -> Result<Generation, WriterError> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = known.get(&subtree) {
            return Ok(known.generation);
        }
        let generation = self.new_generation()?;
        let pages = None;
        known.insert(subtree, Known { generation, pages });
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.fresh.push(subtree);
        Ok(generation)
    }

    /// The nearest subtree after `from` in the order of the prefixes,
    /// or with `back` before it, that the session has given a
    /// generation: every subtree that a transaction of it has read or
    /// written a node under is one.
    pub(super) fn seen_beside(&self, from: Subtree, back: bool) -> Option<Subtree> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let Seen { fresh, order } = &mut *seen;
        order.extend(fresh.drain(..));
        let near = match back {
            false => (order.range((Bound::Excluded(from), Bound::Unbounded))).next(),
            true => order.range(..from).next_back(),
        };
        near.copied()
    }

    /// What the pages hold of the subtree under `subtree`, where that
    /// was asked already: `Some(None)` where they hold none.
    pub(super) fn cached(&self, subtree: Subtree) -> Option<Option<Arc<Standing>>> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(&subtree)?.pages.clone()
    }

    /// What the pages hold of the subtree under `subtree`, as the Merk
    /// it is for every transaction of the session. The pages are asked
    /// once for a prefix, through `read`, which answers for the prefix
    /// it is given.
    ///
    /// The Merk is named by the session, and the Merks it is below are
    /// those of the Merk that its host is in, with that Merk: so the
    /// prefix of the host is asked too, where it was not.
    pub(super) fn of_pages<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        read: impl Fn(Subtree) -> Result<Option<PagesEntry>, E>,
    ) -> Result<Option<Arc<Standing>>, E> {
        self.first_ask(subtree, &read)
    }

    fn first_ask<E: From<WriterError>>(
        &self,
        subtree: Subtree,
        read: &dyn Fn(Subtree) -> Result<Option<PagesEntry>, E>,
    ) -> Result<Option<Arc<Standing>>, E> {
        if let Some(pages) = self.cached(subtree) {
            return Ok(pages);
        }
        let entry = read(subtree)?;
        let generation = self.generation(subtree)?;
        let entry = match entry {
            Some(entry) => {
                let hosting = match &entry.host {
                    Some(host) => self.first_ask(host.subtree, read)?,
                    None => None,
                };
                let above = hosting.map_or_else(Box::default, |hosting| hosting.below());
                // The directory of the pages names the same Merks above.
                debug_assert_eq!(above.len(), entry.above.len(), "{subtree:?}: {entry:?}");
                Some(Arc::new(Standing::of_pages(
                    subtree, generation, entry, above,
                )))
            }
            None => None,
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.get_mut(&subtree);
        Ok(known.and_then(|known| known.pages.get_or_insert(entry).clone()))
    }

    /// Takes in that a transaction is open, by what it holds.
    pub(super) fn register(&self, state: &Arc<Mutex<State>>) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|state| state.strong_count() > 0);
        open.push(Arc::downgrade(state));
    }

    /// Compares what the commit `version` wrote, which is published,
    /// with what every open transaction but `mine` wrote
    /// (`transactions.md` CF3): each remembers the keys it met. The
    /// caller holds the commit lock, and of the locks of transactions
    /// its own alone; the lock of the published view is not held, so a
    /// transaction that begins an operation meanwhile, which takes its
    /// own lock and then that one, waits for nothing this waits for.
    pub(super) fn meet_others(&self, mine: &Arc<Mutex<State>>, version: u64, wrote: &Wrote) {
        let others: Vec<Arc<Mutex<State>>> = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.retain(|state| state.strong_count() > 0);
            open.iter().filter_map(Weak::upgrade).collect()
        };
        for other in others.iter().filter(|other| !Arc::ptr_eq(other, mine)) {
            let mut state = other.lock().unwrap_or_else(PoisonError::into_inner);
            state.meet(self, version, wrote);
        }
    }

    /// Whether a commit after the version `after` and up to the version
    /// `through` wrote `key` of `unit`. `None` where the key set of such
    /// a commit is no longer kept, which a caller takes as written.
    pub(super) fn written_since(
        &self,
        unit: Unit,
        key: &[u8],
        after: u64,
        through: u64,
    ) -> Option<bool> {
        if after >= through {
            return Some(false);
        }
        let published = self.published();
        let kept_from = (published.commits.front()).map_or(u64::MAX, |(version, _)| *version);
        if kept_from > after + 1 {
            return None;
        }
        let since = (published.commits.iter())
            .filter(|(version, _)| *version > after && *version <= through);
        // A commit that took the subtree out whole wrote every key
        // under it.
        let data = unit.column == Column::Data;
        let wrote = |wrote: &Wrote| {
            holds(&wrote.keys, unit, key)
                || (wrote.took.iter())
                    .any(|took| took.covers(&unit.subtree, data, &[]) || took.holds(unit, key))
        };
        Some(since.into_iter().any(|(_, theirs)| wrote(theirs)))
    }

    /// Whether a commit after the version `after` and up to the version
    /// `through` took out the subtree under `subtree` as a whole, or a
    /// Merk among `names`, which the subtree is below. `false` where
    /// what such a commit wrote is no longer kept.
    pub(super) fn took_since(
        &self,
        subtree: Subtree,
        names: &[super::stands::Name],
        after: u64,
        through: u64,
    ) -> bool {
        let published = self.published();
        let since = (published.commits.iter())
            .filter(|(version, _)| *version > after && *version <= through);
        let mut took = since.flat_map(|(_, theirs)| theirs.took.iter());
        took.any(|took| took.covers(&subtree, false, names))
    }

    /// Publishes the version after the newest, whose commit wrote `keys`:
    /// `write` lays the commit's writes over a view that shares with the
    /// newest everything it does not write. The caller holds the commit
    /// lock, so the newest view is the same one from the copy to the
    /// swap.
    ///
    /// The new view is made beside the published one, always. Nobody
    /// who takes a view waits for a lay, and a `write` that does not
    /// come to its end leaves the published view and its version as
    /// they were. The lock of the published view is held for the swap
    /// alone, and what the swap takes out is let go of after the lock is
    /// released: the view before, and the key set of the commit that is
    /// kept no longer.
    pub(super) fn publish(&self, wrote: Arc<Wrote>, write: impl FnOnce(&mut View)) -> Arc<View> {
        let before = self.view();
        let mut view = View::clone(&before);
        view.version += 1;
        write(&mut view);
        let view = Arc::new(view);
        let taken_out = {
            let mut published = self.published();
            published.commits.push_back((view.version, wrote));
            let oldest = match published.commits.len() > KEPT_COMMITS {
                true => published.commits.pop_front(),
                false => None,
            };
            self.latest.store(view.version, Ordering::Release);
            (
                std::mem::replace(&mut published.view, Arc::clone(&view)),
                oldest,
            )
        };
        drop((taken_out, before));
        view
    }
}
