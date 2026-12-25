//! A session of the writer: what its transactions share.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

use lignin_tree::layer::{Generation, Key, Layers, Ordered, Source};

use super::{error::WriterError, txn::Txn};
use crate::txn::{Column, Subtree, Unit};

/// The flat records that a commit wrote, each put or removed.
pub(super) type FlatPart = BTreeMap<(Unit, Box<[u8]>), Option<Arc<[u8]>>>;

/// The record keys that a commit wrote, by unit.
pub(super) type Keys = HashMap<Unit, HashSet<Key>>;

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
    generations: Mutex<HashMap<Subtree, Generation>>,
    published: Mutex<Published>,
    /// The version of the newest view.
    pub(super) latest: AtomicU64,
    pub(super) commit: Mutex<()>,
    counts: Counts,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("version", &self.view().version)
            .finish_non_exhaustive()
    }
}

/// How many commits a session keeps the record keys of.
const KEPT_COMMITS: usize = 1024;

impl Session {
    /// A session over pages whose numbers are below `pages`.
    pub fn over(pages: u32) -> Result<Self, WriterError> {
        Ok(Self {
            source: Source::above(pages).ok_or(WriterError::BaseTooLarge)?,
            generations: Mutex::default(),
            published: Mutex::new(Published {
                view: Arc::default(),
                commits: VecDeque::new(),
            }),
            latest: AtomicU64::new(0),
            commit: Mutex::default(),
            counts: Counts::default(),
        })
    }

    /// A transaction of the session.
    pub fn begin(&self) -> Txn<'_> {
        Txn::new(self)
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

    /// Publishes the version after the newest, whose commit wrote `keys`:
    /// `write` lays the commit's writes over the newest view. It is given
    /// that view itself where nothing else holds it, and changes it where
    /// it is; where a transaction or a reader holds it, `write` is given
    /// a view that shares with it everything that is not written. The
    /// caller holds the commit lock, and no hold of the newest view.
    pub(super) fn publish(&self, keys: Keys, write: impl FnOnce(&mut View)) -> Arc<View> {
        let mut published = self.published();
        let held = std::mem::take(&mut published.view);
        let mut view = Arc::try_unwrap(held).unwrap_or_else(|held| View::clone(&held));
        view.version += 1;
        write(&mut view);
        let view = Arc::new(view);
        published.commits.push_back((view.version, Arc::new(keys)));
        if published.commits.len() > KEPT_COMMITS {
            published.commits.pop_front();
        }
        self.latest.store(view.version, Ordering::Release);
        published.view = Arc::clone(&view);
        view
    }
}
