//! The grove of the tests of the cost rules of stop points and finalize:
//! GroveDB's own writes and its own finalize, on a grove version whose
//! writes stop, with what a test build records of them.
//!
//! A write is `GroveDb::insert`, `GroveDb::delete` or
//! `GroveDb::delete_with_sectional_storage_function` of one key, and a
//! finalize is `GroveDb::finalize`. What a write was charged for its open,
//! for the root of its stop point and for its marks is read from what
//! `propagation::observed` recorded while it ran.
//!
//! One thing here is no write of GroveDB: [`Grove::stopped`] leaves a
//! subtree as a write that stopped at it would, with roots that the test
//! makes up, through the function a write leaves its boundary by
//! (`propagation::stop_at`). The tests of what a finalize carries, and of
//! its estimate, name the roots and the keys they want carried so.

use std::collections::{BTreeMap, BTreeSet};

use grovedb_costs::{
    storage_cost::removal::{Identifier, StorageRemovedBytes::SectionedStorageRemoval},
    OperationCost,
};
use grovedb_merk::{
    cost_model::{propagation_cost_model, Carrier},
    element::get::ElementFetchFromStorageExtensions,
    tree::AggregateData,
    CryptoHash,
};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;
use intmap::IntMap;

use crate::{
    batch::NonMerkTreeMeta,
    operations::{delete::DeleteOptions, insert::InsertOptions},
    propagation::{self, observed::Observed, Left},
    tests::{SuiteBatch, SuiteEngine},
    Element, Engine, GroveDb, Transaction,
};

pub(super) type Path = Vec<Vec<u8>>;

/// One change of a key.
#[derive(Clone, Debug)]
pub(super) enum Change {
    Put(Element),
    Delete,
    /// A removal whose bytes the client's callback gives to an owner
    /// (`cost-model.md`, section 6.6). GroveDB asks the client for the
    /// owner of an element by its flags, and not at all for an element
    /// that has none: the bytes of that one are a plain number.
    DeleteOwnedBy(Identifier),
}

/// What a write was charged, and the parts of it that the rules name.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct WriteCost {
    /// What the write returned.
    total: OperationCost,
    /// SP2: the opens of the Merk the write changed.
    pub open: OperationCost,
    /// SP3: the root of each Merk at its stop point.
    pub roots: OperationCost,
    /// SP3 and SP6: the marks it left, and those it took.
    pub marks: OperationCost,
}

impl WriteCost {
    pub fn total(&self) -> OperationCost {
        self.total.clone()
    }
}

pub(super) struct Grove<'db> {
    db: &'db GroveDb<SuiteEngine>,
    tx: &'db Transaction<'db, SuiteEngine>,
    version: &'static GroveVersion,
    /// What [`Self::stopped`] left each subtree with.
    left: BTreeMap<Path, Left>,
    /// The path of every Merk the last finalize opened, in the order it
    /// opened them.
    pub finalized: Vec<Path>,
}

fn subtree_path(path: &[Vec<u8>]) -> Vec<&[u8]> {
    path.iter().map(Vec::as_slice).collect()
}

impl<'db> Grove<'db> {
    pub fn new(
        db: &'db GroveDb<SuiteEngine>,
        tx: &'db Transaction<'db, SuiteEngine>,
        version: &'static GroveVersion,
    ) -> Self {
        let model = propagation_cost_model(version).expect("a known propagation version");
        assert_eq!(
            model.carrier(),
            Carrier::Finalize,
            "these tests are of a grove version whose writes stop"
        );
        Grove {
            db,
            tx,
            version,
            left: BTreeMap::new(),
            finalized: Vec::new(),
        }
    }

    /// The root that `stopped` leaves a subtree with.
    pub const LEFT_ROOT: CryptoHash = [5; 32];

    /// The root that `stopped` leaves the secondary of the axis `tag` of an
    /// indexed tree with: another for each axis.
    pub fn left_secondary_root(tag: u8) -> CryptoHash {
        [9 + tag; 32]
    }

    /// The marks of the transaction, each as the path of a host's Merk and
    /// the host's key.
    pub fn marks(&self) -> BTreeSet<(Path, Vec<u8>)> {
        propagation::marked_under(self.db.engine(), &[], self.tx)
            .expect("the marks are read")
            .into_iter()
            .map(|marked| {
                let (key, host_path) = marked.split_last().expect("the root Merk has no mark");
                (host_path.to_vec(), key.clone())
            })
            .collect()
    }

    /// Leaves the subtree at `path` as a write that stopped there would:
    /// what its host is to name, and a mark. The roots are made up, for
    /// what a carry costs does not follow a hash. A tree that keeps its
    /// data flat is left with one entry more than its host says.
    pub fn stopped(&mut self, path: &[Vec<u8>], root_key: Option<Vec<u8>>) {
        assert_eq!(self.stop_point(path), path.len(), "SP5");
        let (key, parent) = path.split_last().expect("the root Merk has no host");
        let host = self.element(parent, key);
        let mut left = propagation::left_of_host(&host).expect("the host of a subtree is a tree");
        left.root_key = root_key;
        left.root_hash = Self::LEFT_ROOT;
        left.aggregate = AggregateData::from(left.tree_type.empty_tree_feature_type());
        for axis in &mut left.axes {
            axis.1 = Self::left_secondary_root(axis.0);
        }
        left.counts = left.counts.map(|counts| match counts {
            // The size of an MMR counts its nodes: that of one leaf more.
            NonMerkTreeMeta::MmrTree { mmr_size } => NonMerkTreeMeta::MmrTree {
                mmr_size: grovedb_merkle_mountain_range::leaf_index_to_mmr_size(
                    grovedb_merkle_mountain_range::mmr_size_to_leaf_count(mmr_size),
                ),
            },
            NonMerkTreeMeta::BulkAppendTree {
                total_count,
                chunk_power,
            } => NonMerkTreeMeta::BulkAppendTree {
                total_count: total_count + 1,
                chunk_power,
            },
            NonMerkTreeMeta::DenseTree { count, height } => NonMerkTreeMeta::DenseTree {
                count: count + 1,
                height,
            },
            NonMerkTreeMeta::CommitmentTree {
                total_count,
                chunk_power,
            } => NonMerkTreeMeta::CommitmentTree {
                total_count: total_count + 1,
                chunk_power,
            },
            NonMerkTreeMeta::PrivateDocumentStore {
                total_count,
                entry_size,
                chunk_power,
            } => NonMerkTreeMeta::PrivateDocumentStore {
                total_count: total_count + 1,
                entry_size,
                chunk_power,
            },
        });
        self.leave(path, left);
    }

    /// As `stopped`, for an indexed tree whose secondaries are left with
    /// roots under the keys of `secondaries`, one for each axis it names.
    pub fn stopped_naming(
        &mut self,
        path: &[Vec<u8>],
        root_key: Option<Vec<u8>>,
        secondaries: &[Vec<u8>],
    ) {
        self.stopped(path, root_key);
        let mut left = self.left.get(path).cloned().expect("the tree was left");
        assert!(secondaries.is_empty() || secondaries.len() == left.axes.len());
        for (axis, secondary) in left.axes.iter_mut().zip(secondaries) {
            axis.2 = Some(secondary.clone());
        }
        self.leave(path, left);
    }

    /// The aggregate that the write `stopped` stands for left the subtree
    /// at `path` with, where it is not that of a tree with no element.
    pub fn stopped_with(&mut self, path: &[Vec<u8>], aggregate: AggregateData) {
        let mut left = self.left.get(path).cloned().expect("the tree was left");
        left.aggregate = aggregate;
        self.leave(path, left);
    }

    /// Puts the boundary of the subtree at `path` as a write that stops at
    /// it puts it, with `left`.
    fn leave(&mut self, path: &[Vec<u8>], left: Left) {
        let batch = SuiteBatch::default();
        let refs = subtree_path(path);
        {
            let storage = (self.db.engine())
                .subtree(SubtreePath::from(refs.as_slice()), Some(&batch), self.tx)
                .unwrap();
            propagation::stop_at(
                self.db.engine(),
                &storage,
                path,
                left.clone(),
                &batch,
                self.tx,
                self.version,
            )
            .unwrap()
            .expect("the subtree is left");
        }
        (self.db.engine())
            .apply_batch(batch, self.tx)
            .unwrap()
            .expect("the boundary of the subtree is put");
        self.left.insert(path.to_vec(), left);
    }

    /// SP5: how many segments of `path` lead to the stop point of a write
    /// that changes the subtree at `path`.
    pub fn stop_point(&mut self, path: &[Vec<u8>]) -> usize {
        propagation::stop_depth(self.db.engine(), path, self.tx, self.version)
            .expect("the stop point of a subtree")
    }

    /// The element under `key` of the Merk at `path`, as the transaction
    /// holds it.
    fn element(&self, path: &[Vec<u8>], key: &[u8]) -> Element {
        let refs = subtree_path(path);
        self.db
            .get_raw(
                SubtreePath::from(refs.as_slice()),
                key,
                Some(self.tx),
                self.version,
            )
            .unwrap()
            .expect("an element of the grove")
    }

    /// What the open of the Merk at `path` is charged on a grove version
    /// that opens through the host, for the read of the host: the prefix of
    /// the host's path and the read of the element.
    pub fn host_read(&self, path: &[Vec<u8>]) -> OperationCost {
        let Some((key, parent)) = path.split_last() else {
            return OperationCost::default();
        };
        let mut cost = OperationCost::default();
        let parent_refs = subtree_path(parent);
        let storage = self
            .db
            .engine()
            .subtree(SubtreePath::from(parent_refs.as_slice()), None, self.tx)
            .unwrap_add_cost(&mut cost);
        Element::get_from_storage(&storage, key, self.version)
            .unwrap_add_cost(&mut cost)
            .expect("the host of a Merk");
        cost
    }

    /// What the write that `observed` is of was charged, in its parts.
    fn charged(path: &[Vec<u8>], total: OperationCost, observed: &Observed) -> WriteCost {
        let sum = |costs: &mut dyn Iterator<Item = &OperationCost>| {
            costs.fold(OperationCost::default(), |sum, cost| sum + cost.clone())
        };
        let opens = observed.opened.iter().filter(|(at, _)| at == path);
        let stops = &observed.stopped;
        let taken = observed.took.iter().map(|(.., cost)| cost);
        WriteCost {
            total,
            open: sum(&mut opens.map(|(_, cost)| cost)),
            roots: sum(&mut stops.iter().map(|(_, root, _)| root)),
            marks: sum(&mut stops.iter().map(|(.., mark)| mark).chain(taken)),
        }
    }

    /// A write of one key of the Merk at `path`: GroveDB's insert of an
    /// element, or its delete of one.
    pub fn write(&mut self, path: &[Vec<u8>], changes: &[(Vec<u8>, Change)]) -> WriteCost {
        assert_eq!(changes.len(), 1, "a write of these tests changes one key");
        let (key, change) = &changes[0];
        let refs = subtree_path(path);
        let at = SubtreePath::from(refs.as_slice());
        let (total, observed) = propagation::observed::observing(|| {
            let written = match change {
                Change::Put(element) => {
                    self.db
                        .insert(at, key, element.clone(), None, Some(self.tx), self.version)
                }
                Change::Delete => self.db.delete(at, key, None, Some(self.tx), self.version),
                Change::DeleteOwnedBy(owner) => {
                    let owned = |bytes: u32| {
                        let mut by_epoch = IntMap::new();
                        by_epoch.insert(0u16, bytes);
                        SectionedStorageRemoval(BTreeMap::from([(*owner, by_epoch)]))
                    };
                    self.db.delete_with_sectional_storage_function(
                        at,
                        key,
                        None,
                        Some(self.tx),
                        &mut |_, key_bytes, value_bytes| Ok((owned(key_bytes), owned(value_bytes))),
                        self.version,
                    )
                }
            };
            written.value.expect("the write is made");
            written.cost
        });
        Self::charged(path, total, &observed)
    }

    /// A write that removes the tree under `key` of the Merk at `path` with
    /// what it holds, or puts `over` in its place. It answers what the
    /// write was charged for the marks it took (SP6).
    pub fn host_removed_by_a_write(
        &mut self,
        path: &[Vec<u8>],
        key: &[u8],
        over: Option<Element>,
    ) -> OperationCost {
        assert!(
            self.element(path, key).is_any_tree(),
            "the write removes a tree"
        );
        let refs = subtree_path(path);
        let at = SubtreePath::from(refs.as_slice());
        let ((), observed) = propagation::observed::observing(|| {
            let written = match over {
                None => self.db.delete(
                    at,
                    key,
                    Some(DeleteOptions {
                        allow_deleting_non_empty_trees: true,
                        deleting_non_empty_trees_returns_error: false,
                        ..Default::default()
                    }),
                    Some(self.tx),
                    self.version,
                ),
                Some(element) => self.db.insert(
                    at,
                    key,
                    element,
                    Some(InsertOptions {
                        validate_insertion_does_not_override_tree: false,
                        ..Default::default()
                    }),
                    Some(self.tx),
                    self.version,
                ),
            };
            written.value.expect("the host is removed");
        });
        let mut removed = path.to_vec();
        removed.push(key.to_vec());
        self.left.retain(|at, _| !at.starts_with(&removed));
        (observed.took.iter()).fold(OperationCost::default(), |sum, (.., cost)| {
            sum + cost.clone()
        })
    }

    /// A finalize: every marked subtree is carried into its host, deepest
    /// first, up to the root of the grove.
    pub fn finalize(&mut self) -> OperationCost {
        let (cost, observed) = propagation::observed::observing(|| {
            let finalized = self.db.finalize(self.tx, self.version);
            finalized.value.expect("the finalize");
            finalized.cost
        });
        self.finalized = (observed.opened.into_iter())
            .map(|(path, _)| path)
            .collect();
        self.left.clear();
        cost
    }
}
