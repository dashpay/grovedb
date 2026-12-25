//! A session of the writer: what its transactions share.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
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
    set::{holds, Keys},
    txn::{State, Txn},
};
use crate::txn::{Column, Subtree, Unit};

/// The flat records that a commit wrote, each put or removed.
pub(super) type FlatPart = BTreeMap<(Unit, Box<[u8]>), Option<Arc<[u8]>>>;

/// The key that the flat record under `key` of `unit` has among the flat
/// records of a view: the column, the subtree, and the record's key. The
/// records of one unit lie together, in the order of their keys.
pub(super) fn flat_key(unit: Unit, key: &[u8]) -> Vec<u8> {
    let column = match unit.column {
        Column::Data => 0,
        Column::Aux => 1,
        Column::Roots => 2,
        Column::Meta => 3,
    };
    let subtree = unit.subtree.as_bytes();
    let mut whole = Vec::with_capacity(1 + subtree.len() + key.len());
    whole.push(column);
    whole.extend_from_slice(subtree);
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

    /// What the view holds of the flat record under `key` in `unit`:
    /// `Some(None)` where a commit removed it.
    pub fn flat(&self, unit: Unit, key: &[u8]) -> Option<Option<&Arc<[u8]>>> {
        self.flat.get(&flat_key(unit, key)).map(Option::as_ref)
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
    /// Batches applied by key in everything: the stamp their handles saw
    /// was not the transaction's any more, or none was told.
    pub by_key_applications: AtomicU64,
}

impl Counts {
    pub(super) fn add(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) struct Published {
    pub(super) view: Arc<View>,
    /// The record keys of the newest commits, each with its version.
    pub(super) commits: VecDeque<(u64, Arc<Keys>)>,
}

/// What the transactions of one writer share: the identities given out,
/// the newest view, and the lock that one commit holds at a time.
pub struct Session {
    pub(super) source: Source,
    /// The first page number that no cell under the layer has.
    pages: u32,
    /// Whether an application of the session was made by key, or of a
    /// batch that is not tight: a Merk may hold a record that its tree
    /// does not reach.
    pub(super) loose: AtomicBool,
    generations: Mutex<HashMap<Subtree, Generation>>,
    published: Mutex<Published>,
    /// The version of the newest view.
    pub(super) latest: AtomicU64,
    pub(super) commit: Mutex<()>,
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
            loose: AtomicBool::new(false),
            generations: Mutex::default(),
            published: Mutex::new(Published {
                view: Arc::default(),
                commits: VecDeque::new(),
            }),
            latest: AtomicU64::new(0),
            commit: Mutex::default(),
            open: Mutex::default(),
            counts: Counts::default(),
        })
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

    /// What the session counted.
    pub const fn counts(&self) -> &Counts {
        &self.counts
    }

    pub(super) fn published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The generation of the Merk of `subtree`: the same for every
    /// transaction and view of the session.
    pub fn generation(&self, subtree: Subtree) -> Result<Generation, WriterError> {
        let mut generations = (self.generations.lock()).unwrap_or_else(PoisonError::into_inner);
        if let Some(generation) = generations.get(&subtree) {
            return Ok(*generation);
        }
        let identity = self.source.take().ok_or(WriterError::NoIdentityLeft)?;
        let generation = Generation::new(identity.get()).ok_or(WriterError::NoIdentityLeft)?;
        generations.insert(subtree, generation);
        Ok(generation)
    }

    /// Takes in that a transaction is open, by what it holds.
    pub(super) fn register(&self, state: &Arc<Mutex<State>>) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|state| state.strong_count() > 0);
        open.push(Arc::downgrade(state));
    }

    /// Compares the key set `keys` of the commit `version`, which is
    /// published, with what every open transaction but `mine` wrote
    /// (`transactions.md` CF3): each remembers the keys it met. The
    /// caller holds the commit lock, and of the locks of transactions
    /// its own alone; the lock of the published view is not held, so a
    /// transaction that begins an operation meanwhile, which takes its
    /// own lock and then that one, waits for nothing this waits for.
    pub(super) fn meet_others(&self, mine: &Arc<Mutex<State>>, version: u64, keys: &Keys) {
        let others: Vec<Arc<Mutex<State>>> = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.retain(|state| state.strong_count() > 0);
            open.iter().filter_map(Weak::upgrade).collect()
        };
        for other in others.iter().filter(|other| !Arc::ptr_eq(other, mine)) {
            let mut state = other.lock().unwrap_or_else(PoisonError::into_inner);
            state.meet(version, keys);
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
        Some(since.into_iter().any(|(_, keys)| holds(keys, unit, key)))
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
    pub(super) fn publish(&self, keys: Arc<Keys>, write: impl FnOnce(&mut View)) -> Arc<View> {
        let before = self.view();
        let mut view = View::clone(&before);
        view.version += 1;
        write(&mut view);
        let view = Arc::new(view);
        let taken_out = {
            let mut published = self.published();
            published.commits.push_back((view.version, keys));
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
