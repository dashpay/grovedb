use std::borrow::Cow;

use grovedb_costs::{CostContext, CostResult, CostsExt, OperationCost};
use grovedb_storage::StorageContext;
use grovedb_version::version::GroveVersion;

use crate::{
    proofs::query::QueryItem,
    tree::{kv::ValueDefinedCostType, Link, RefWalker, TreeNode, TreeNodeInner},
    CryptoHash, Error,
    Error::StorageError,
    Merk, TreeFeatureType,
};

impl<'db, S> Merk<S>
where
    S: StorageContext<'db>,
{
    /// Observe an existing value while preparing a mutation. The traversal
    /// retains every fetched node in this Merk, so applying the mutation on
    /// the same instance reuses those reads. An absent key does not invoke
    /// the observer and returns `false`.
    ///
    /// Unlike the apply-time old-value observer, this callback runs before
    /// any mutation. Callers may therefore use the captured bytes to plan
    /// dependent operations before applying and committing a batch.
    pub fn observe_old_value<V, O>(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<&V>,
        observer: &mut O,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error>
    where
        V: Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        O: FnMut(&[u8], &[u8]),
    {
        self.observe_node(
            key,
            value_defined_cost_fn,
            |tree| observer(key, tree.value_as_slice()),
            grove_version,
        )
        .map_ok(|observed| observed.is_some())
    }

    /// The value at `key` and its node value hash, read like
    /// [`Self::observe_old_value`]: the traversal retains every node it
    /// fetches, so a mutation applied on the same instance reuses those
    /// reads. `None` for an absent key.
    pub fn observe_value_and_value_hash<V>(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<&V>,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<(Vec<u8>, CryptoHash)>, Error>
    where
        V: Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
    {
        self.observe_node(
            key,
            value_defined_cost_fn,
            |tree| (tree.value_as_slice().to_vec(), *tree.value_hash()),
            grove_version,
        )
    }

    /// The walk behind the observing reads: find the node at `key`, keeping
    /// every node fetched on the way in this Merk, and `read` it. `None` for
    /// an absent key, without calling `read`.
    fn observe_node<V, T>(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<&V>,
        read: impl FnOnce(&TreeNode) -> T,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<T>, Error>
    where
        V: Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
    {
        self.walk(|walker| {
            fn find<F, V, T>(
                mut walker: RefWalker<'_, F>,
                key: &[u8],
                value_defined_cost_fn: Option<&V>,
                read: impl FnOnce(&TreeNode) -> T,
                grove_version: &GroveVersion,
            ) -> CostResult<Option<T>, Error>
            where
                F: crate::tree::Fetch + Clone,
                V: Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
            {
                if walker.tree().key() == key {
                    return Ok(Some(read(walker.tree()))).wrap_with_cost(OperationCost::default());
                }
                let left = key < walker.tree().key();
                walker
                    .walk(left, value_defined_cost_fn, grove_version)
                    .flat_map_ok(|child| match child {
                        Some(child) => find(child, key, value_defined_cost_fn, read, grove_version),
                        None => Ok(None).wrap_with_cost(OperationCost::default()),
                    })
            }
            match walker {
                Some(walker) => find(walker, key, value_defined_cost_fn, read, grove_version),
                None => Ok(None).wrap_with_cost(OperationCost::default()),
            }
        })
    }

    /// Whether a write replacing the value at `key` in this Merk runs the
    /// just-in-time value update, as the put functions do on a node holding
    /// the value it was loaded or last updated with. A node this Merk
    /// inserted and still holds in memory has none, so a write over it
    /// stores its bytes as given; a node held only in storage is loaded with
    /// one. Reads no storage: only the nodes already in memory are walked.
    pub fn replacement_runs_value_update(&self, key: &[u8]) -> bool {
        self.use_tree(|maybe_tree| {
            let Some(mut node) = maybe_tree else {
                return true;
            };
            loop {
                if node.key() == key {
                    return node.old_value.is_some();
                }
                match node.link(key < node.key()).and_then(Link::tree) {
                    Some(child) => node = child,
                    None => return true,
                }
            }
        })
    }

    /// Gets an auxiliary value.
    pub fn get_aux(&self, key: &[u8]) -> CostResult<Option<Vec<u8>>, Error> {
        self.storage.get_aux(key).map_err(StorageError)
    }

    /// Returns if the value at the given key exists
    ///
    /// Note that this is essentially the same as a normal RocksDB `get`, so
    /// should be a fast operation and has almost no tree overhead.
    pub fn exists(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        self.has_node_direct(key, value_defined_cost_fn, grove_version)
    }

    /// Returns if the value at the given key exists
    ///
    /// Note that this is essentially the same as a normal RocksDB `get`, so
    /// should be a fast operation and has almost no tree overhead.
    /// Contrary to a simple exists, this traverses the tree and can be faster
    /// if the tree is cached, but slower if it is not
    pub fn exists_by_traversing_tree(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        self.has_node(key, value_defined_cost_fn, grove_version)
    }

    /// Gets a value for the given key. If the key is not found, `None` is
    /// returned.
    ///
    /// Note that this is essentially the same as a normal RocksDB `get`, so
    /// should be a fast operation and has almost no tree overhead.
    pub fn get(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<Vec<u8>>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| {
                    node.value_as_slice()
                        .to_vec()
                        .wrap_with_cost(Default::default())
                },
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| {
                    node.value_as_slice()
                        .to_vec()
                        .wrap_with_cost(Default::default())
                },
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Returns the feature type for the node at the given key.
    pub fn get_feature_type(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<TreeFeatureType>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| node.feature_type().wrap_with_cost(Default::default()),
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| node.feature_type().wrap_with_cost(Default::default()),
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Gets a hash of a node by a given key, `None` is returned in case
    /// when node not found by the key.
    pub fn get_hash(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<CryptoHash>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| node.hash(),
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| node.hash(),
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Gets the value hash of a node by a given key, `None` is returned in case
    /// when node not found by the key.
    pub fn get_value_hash(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<CryptoHash>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| (*node.value_hash()).wrap_with_cost(OperationCost::default()),
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| (*node.value_hash()).wrap_with_cost(OperationCost::default()),
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Gets a hash of a node by a given key, `None` is returned in case
    /// when node not found by the key.
    pub fn get_kv_hash(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<CryptoHash>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| (*node.inner.kv.hash()).wrap_with_cost(OperationCost::default()),
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| (*node.inner.kv.hash()).wrap_with_cost(OperationCost::default()),
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Gets the value and value hash of a node by a given key, `None` is
    /// returned in case when node not found by the key.
    pub fn get_value_and_value_hash(
        &self,
        key: &[u8],
        allow_cache: bool,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<(Vec<u8>, CryptoHash)>, Error> {
        if allow_cache {
            self.get_node_fn(
                key,
                |node| {
                    (node.value_as_slice().to_vec(), *node.value_hash())
                        .wrap_with_cost(OperationCost::default())
                },
                value_defined_cost_fn,
                grove_version,
            )
        } else {
            self.get_node_direct_fn(
                key,
                |node| {
                    (node.value_as_slice().to_vec(), *node.value_hash())
                        .wrap_with_cost(OperationCost::default())
                },
                value_defined_cost_fn,
                grove_version,
            )
        }
    }

    /// Gets `(value, value_hash)` for a row already decoded from `self.storage`.
    /// `node` must be the row stored under `key`: this is not checked, and with
    /// another row's node the answer is that row's.
    ///
    /// When `allow_cache` is true, checks the loaded portion of `self.tree`
    /// like `get_value_and_value_hash` and falls back to `node` at unloaded
    /// links instead of issuing a second storage read.
    pub fn value_and_value_hash_from_raw_node<'a>(
        &self,
        key: &[u8],
        node: &'a TreeNodeInner,
        allow_cache: bool,
    ) -> Option<(Cow<'a, [u8]>, CryptoHash)> {
        if !allow_cache {
            return Some((Cow::Borrowed(node.value_as_slice()), *node.value_hash()));
        }
        self.use_tree(|maybe_tree| {
            let mut cursor = maybe_tree?;
            loop {
                if key == cursor.key() {
                    return Some((
                        Cow::Owned(cursor.value_as_slice().to_vec()),
                        *cursor.value_hash(),
                    ));
                }
                let left = key < cursor.key();
                let link = cursor.link(left)?;
                match link.tree() {
                    None => {
                        return Some((Cow::Borrowed(node.value_as_slice()), *node.value_hash()));
                    }
                    Some(child) => cursor = child,
                }
            }
        })
    }

    /// See if a node's field exists
    fn has_node_direct(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        TreeNode::get(&self.storage, key, value_defined_cost_fn, grove_version)
            .map_ok(|x| x.is_some())
    }

    /// See if a node's field exists
    fn has_node(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        self.use_tree(move |maybe_tree| {
            let mut cursor = match maybe_tree {
                None => return Ok(false).wrap_with_cost(Default::default()), // empty tree
                Some(tree) => tree,
            };

            loop {
                if key == cursor.key() {
                    return Ok(true).wrap_with_cost(OperationCost::default());
                }

                let left = key < cursor.key();
                let link = match cursor.link(left) {
                    None => return Ok(false).wrap_with_cost(Default::default()), // not found
                    Some(link) => link,
                };

                let maybe_child = link.tree();
                match maybe_child {
                    None => {
                        // fetch from RocksDB
                        break self.has_node_direct(key, value_defined_cost_fn, grove_version);
                    }
                    Some(child) => cursor = child, // traverse to child
                }
            }
        })
    }

    /// Generic way to get a node's field
    pub(crate) fn get_node_direct_fn<T, F>(
        &self,
        key: &[u8],
        f: F,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<T>, Error>
    where
        F: FnOnce(&TreeNode) -> CostContext<T>,
    {
        TreeNode::get(&self.storage, key, value_defined_cost_fn, grove_version).flat_map_ok(
            |maybe_node| {
                let mut cost = OperationCost::default();
                Ok(maybe_node.map(|node| f(&node).unwrap_add_cost(&mut cost))).wrap_with_cost(cost)
            },
        )
    }

    /// Generic way to get a node's field
    fn get_node_fn<T, F>(
        &self,
        key: &[u8],
        f: F,
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<T>, Error>
    where
        F: FnOnce(&TreeNode) -> CostContext<T>,
    {
        self.use_tree(move |maybe_tree| {
            let mut cursor = match maybe_tree {
                None => return Ok(None).wrap_with_cost(Default::default()), // empty tree
                Some(tree) => tree,
            };

            loop {
                if key == cursor.key() {
                    return f(cursor).map(|x| Ok(Some(x)));
                }

                let left = key < cursor.key();
                let link = match cursor.link(left) {
                    None => return Ok(None).wrap_with_cost(Default::default()), // not found
                    Some(link) => link,
                };

                let maybe_child = link.tree();
                match maybe_child {
                    None => {
                        // fetch from RocksDB
                        break self.get_node_direct_fn(
                            key,
                            f,
                            value_defined_cost_fn,
                            grove_version,
                        );
                    }
                    Some(child) => cursor = child, // traverse to child
                }
            }
        })
    }

    /// Execute an `AggregateCountOnRange` query without producing a proof,
    /// returning just the in-range count.
    ///
    /// This is the no-proof counterpart of
    /// [`Self::prove_aggregate_count_on_range`]. It walks the same
    /// classification path the proof emitter does — using each internal
    /// node's stored aggregate count to short-circuit Contained / Disjoint
    /// subtrees — but skips the proof-op emission and serialization. The
    /// merk-level cost is O(log n) in the number of distinct keys, the same
    /// as the proof variant.
    ///
    /// The merk's `tree_type` must be one of `ProvableCountTree`,
    /// `ProvableCountSumTree`, or `ProvableCountProvableSumTree`; any
    /// other tree type is rejected with `Error::InvalidProofError`
    /// before any walking happens. On an empty merk this returns
    /// `count = 0`.
    ///
    /// The returned count is **not** independently verifiable — callers
    /// trust the merk's reads. Use `prove_aggregate_count_on_range` +
    /// `verify_aggregate_count_on_range_proof` for a verifiable count.
    pub fn count_aggregate_on_range(
        &self,
        inner_range: &QueryItem,
        grove_version: &GroveVersion,
    ) -> CostResult<u64, Error> {
        let tree_type = self.tree_type;
        if !matches!(
            tree_type,
            crate::TreeType::ProvableCountTree
                | crate::TreeType::ProvableCountSumTree
                | crate::TreeType::ProvableCountProvableSumTree
                | crate::TreeType::ProvableCountProvableBigSumTree
        ) {
            return Err(Error::InvalidProofError(format!(
                "AggregateCountOnRange is only valid against ProvableCountTree, \
                 ProvableCountSumTree, ProvableCountProvableSumTree, or \
                 ProvableCountProvableBigSumTree, got {:?}",
                tree_type
            )))
            .wrap_with_cost(Default::default());
        }
        self.use_tree_mut(|maybe_tree| match maybe_tree {
            None => Ok(0u64).wrap_with_cost(Default::default()),
            Some(tree) => {
                let mut ref_walker = RefWalker::new(tree, self.source());
                ref_walker.count_aggregate_on_range(inner_range, grove_version)
            }
        })
    }

    /// Execute an `AggregateSumOnRange` query without producing a proof,
    /// returning just the in-range signed sum.
    ///
    /// This is the no-proof counterpart of
    /// [`Self::prove_aggregate_sum_on_range`]. It walks the same
    /// classification path the proof emitter does — using each internal
    /// node's stored aggregate sum to short-circuit Contained / Disjoint
    /// subtrees — but skips the proof-op emission and serialization. The
    /// merk-level cost is O(log n) in the number of distinct keys, the
    /// same as the proof variant.
    ///
    /// The merk's `tree_type` must be `ProvableSumTree` or
    /// `ProvableCountProvableSumTree`; any other tree type is rejected
    /// with `Error::InvalidProofError` before any walking happens. On
    /// an empty merk this returns `sum = 0`.
    ///
    /// The accumulator carries `i128` end-to-end and narrows to `i64` at
    /// the very last step (parallel to the prover and verifier). An
    /// out-of-i64 result is treated as corruption — a real
    /// `ProvableSumTree` maintains every aggregate as `i64` at every
    /// level, so an out-of-range i128 result implies inconsistent tree
    /// state.
    ///
    /// The returned sum is **not** independently verifiable — callers
    /// trust the merk's reads. Use `prove_aggregate_sum_on_range` +
    /// `verify_aggregate_sum_on_range_proof` for a verifiable sum.
    pub fn sum_aggregate_on_range(
        &self,
        inner_range: &QueryItem,
        grove_version: &GroveVersion,
    ) -> CostResult<i64, Error> {
        let tree_type = self.tree_type;
        if !matches!(
            tree_type,
            crate::TreeType::ProvableSumTree | crate::TreeType::ProvableCountProvableSumTree
        ) {
            return Err(Error::InvalidProofError(format!(
                "AggregateSumOnRange is only valid against ProvableSumTree or \
                 ProvableCountProvableSumTree, got {:?}",
                tree_type
            )))
            .wrap_with_cost(Default::default());
        }
        self.use_tree_mut(|maybe_tree| match maybe_tree {
            None => Ok(0i64).wrap_with_cost(Default::default()),
            Some(tree) => {
                let mut ref_walker = RefWalker::new(tree, self.source());
                ref_walker.sum_aggregate_on_range(inner_range, grove_version)
            }
        })
    }

    /// Execute an `AggregateCountAndSumOnRange` query without producing
    /// a proof, returning the in-range `(count, sum)` pair from a
    /// single merk-internal walk.
    ///
    /// This is the no-proof counterpart of
    /// [`Self::prove_aggregate_count_and_sum_on_range`]. It walks the
    /// same classification path the proof emitter does — using each
    /// internal node's stored aggregate count and sum to short-circuit
    /// Contained / Disjoint subtrees — but skips proof-op emission and
    /// serialization. The merk-level cost is O(log n) in the number of
    /// distinct keys, the same as the proof variant; consumers that
    /// previously issued separate `count_aggregate_on_range` and
    /// `sum_aggregate_on_range` calls collapse to one walk here.
    ///
    /// The merk's `tree_type` must be `ProvableCountProvableSumTree`;
    /// any other tree type is rejected with `Error::InvalidProofError`
    /// before any walking happens (PCPS is the only tree type whose
    /// node hash binds BOTH aggregates, so it is the only valid
    /// terminator for this query — single-axis hosts are rejected the
    /// same way the proof-side primitive rejects them). On an empty
    /// PCPS merk this returns `(0, 0)`.
    ///
    /// The accumulators carry `(u128, i128)` end-to-end and narrow to
    /// `(u64, i64)` at the very last step (parallel to the prover and
    /// verifier). An out-of-range result is treated as corruption — a
    /// real PCPS tree maintains every aggregate as `(u64, i64)` at
    /// every level, so an out-of-range wider-int result implies
    /// inconsistent tree state.
    ///
    /// The returned pair is **not** independently verifiable —
    /// callers trust the merk's reads. Use
    /// `prove_aggregate_count_and_sum_on_range` +
    /// `verify_aggregate_count_and_sum_on_range_proof` for a
    /// verifiable result.
    pub fn count_and_sum_aggregate_on_range(
        &self,
        inner_range: &QueryItem,
        grove_version: &GroveVersion,
    ) -> CostResult<(u64, i64), Error> {
        let tree_type = self.tree_type;
        if !matches!(tree_type, crate::TreeType::ProvableCountProvableSumTree) {
            return Err(Error::InvalidProofError(format!(
                "AggregateCountAndSumOnRange is only valid against \
                 ProvableCountProvableSumTree, got {:?}",
                tree_type
            )))
            .wrap_with_cost(Default::default());
        }
        self.use_tree_mut(|maybe_tree| match maybe_tree {
            None => Ok((0u64, 0i64)).wrap_with_cost(Default::default()),
            Some(tree) => {
                let mut ref_walker = RefWalker::new(tree, self.source());
                ref_walker.count_and_sum_aggregate_on_range(inner_range, grove_version)
            }
        })
    }

    /// The wide form of [`Self::sum_aggregate_on_range`]: the in-range sum
    /// of a `ProvableCountProvableBigSumTree` as an `i128`, without a proof.
    /// Any other tree type is rejected with `Error::InvalidProofError`
    /// before walking. On an empty merk this returns `sum = 0`.
    pub fn big_sum_aggregate_on_range(
        &self,
        inner_range: &QueryItem,
        grove_version: &GroveVersion,
    ) -> CostResult<i128, Error> {
        let tree_type = self.tree_type;
        if !matches!(
            tree_type,
            crate::TreeType::ProvableCountProvableBigSumTree | crate::TreeType::ProvableBigSumTree
        ) {
            return Err(Error::InvalidProofError(format!(
                "a big sum AggregateSumOnRange is only valid against \
                 ProvableCountProvableBigSumTree or ProvableBigSumTree, got {:?}",
                tree_type
            )))
            .wrap_with_cost(Default::default());
        }
        self.use_tree_mut(|maybe_tree| match maybe_tree {
            None => Ok(0i128).wrap_with_cost(Default::default()),
            Some(tree) => {
                let mut ref_walker = RefWalker::new(tree, self.source());
                ref_walker.big_sum_aggregate_on_range(inner_range, grove_version)
            }
        })
    }

    /// The wide form of [`Self::count_and_sum_aggregate_on_range`]: the
    /// in-range `(count, sum)` of a `ProvableCountProvableBigSumTree`, the
    /// sum as an `i128`, without a proof. Any other tree type is rejected
    /// with `Error::InvalidProofError` before walking. On an empty merk this
    /// returns `(0, 0)`.
    pub fn count_and_big_sum_aggregate_on_range(
        &self,
        inner_range: &QueryItem,
        grove_version: &GroveVersion,
    ) -> CostResult<(u64, i128), Error> {
        let tree_type = self.tree_type;
        if !matches!(tree_type, crate::TreeType::ProvableCountProvableBigSumTree) {
            return Err(Error::InvalidProofError(format!(
                "a big sum AggregateCountAndSumOnRange is only valid against \
                 ProvableCountProvableBigSumTree, got {:?}",
                tree_type
            )))
            .wrap_with_cost(Default::default());
        }
        self.use_tree_mut(|maybe_tree| match maybe_tree {
            None => Ok((0u64, 0i128)).wrap_with_cost(Default::default()),
            Some(tree) => {
                let mut ref_walker = RefWalker::new(tree, self.source());
                ref_walker.count_and_big_sum_aggregate_on_range(inner_range, grove_version)
            }
        })
    }
}

#[cfg(test)]
mod test {
    use grovedb_version::version::GroveVersion;

    use crate::{
        test_utils::TempMerk, tree::kv::ValueDefinedCostType, Op, TreeFeatureType::BasicMerkNode,
    };

    #[test]
    fn test_has_node_with_empty_tree() {
        let grove_version = GroveVersion::latest();
        let mut merk = TempMerk::new(grove_version);

        let key = b"something";

        let result = merk
            .has_node(
                key,
                None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>,
                grove_version,
            )
            .unwrap()
            .unwrap();

        assert!(!result);

        let batch_entry = (key, Op::Put(vec![123; 60], BasicMerkNode));

        let batch = vec![batch_entry];

        merk.apply::<_, Vec<_>>(&batch, &[], None, grove_version)
            .unwrap()
            .expect("should ...");

        let result = merk
            .has_node(
                key,
                None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>,
                grove_version,
            )
            .unwrap()
            .unwrap();

        assert!(result);
    }
}

#[cfg(all(test, feature = "full"))]
mod preparation_tests {
    use super::*;
    use crate::{test_utils::TempMerk, Op, TreeFeatureType::BasicMerkNode};

    #[test]
    fn observing_cold_nodes_reuses_the_mutations_storage_reads() {
        let version = GroveVersion::latest();
        for operation in [Op::Delete, Op::Put(vec![99; 32], BasicMerkNode)] {
            let initial: Vec<_> = (0u8..63)
                .map(|key| (vec![key], Op::Put(vec![key; 32], BasicMerkNode)))
                .collect();
            let mut prepared = TempMerk::new(version);
            let mut direct = TempMerk::new(version);
            for merk in [&mut prepared, &mut direct] {
                merk.apply::<_, Vec<u8>>(&initial, &[], None, version)
                    .unwrap()
                    .unwrap();
                merk.commit(version);
            }
            let before = prepared.root_hash().unwrap();
            let mut old = None;
            let preparation_cost = prepared
                .observe_old_value(
                    &[1],
                    None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>,
                    &mut |key, value| old = Some((key.to_vec(), value.to_vec())),
                    version,
                )
                .cost_as_result()
                .unwrap();
            assert_eq!(old, Some((vec![1], vec![1; 32])));
            assert_eq!(
                prepared.root_hash().unwrap(),
                before,
                "observation cannot mutate the root"
            );
            assert!(
                preparation_cost.seek_count > 0,
                "exercise a cold non-root node"
            );
            let batch = vec![(vec![1], operation)];
            let prepared_cost = prepared
                .apply::<_, Vec<u8>>(&batch, &[], None, version)
                .cost_as_result()
                .unwrap();
            let direct_cost = direct
                .apply::<_, Vec<u8>>(&batch, &[], None, version)
                .cost_as_result()
                .unwrap();
            assert_eq!(preparation_cost + prepared_cost, direct_cost);
            assert_eq!(prepared.root_hash().unwrap(), direct.root_hash().unwrap());
        }
    }

    #[test]
    fn missing_value_does_not_call_observer_and_keeps_insertion_reads_cached() {
        let version = GroveVersion::latest();
        let initial = vec![
            (vec![1], Op::Put(vec![1], BasicMerkNode)),
            (vec![3], Op::Put(vec![3], BasicMerkNode)),
        ];
        let mut prepared = TempMerk::new(version);
        let mut direct = TempMerk::new(version);
        for merk in [&mut prepared, &mut direct] {
            merk.apply::<_, Vec<u8>>(&initial, &[], None, version)
                .unwrap()
                .unwrap();
            merk.commit(version);
        }
        let mut cost = OperationCost::default();
        assert!(!prepared
            .observe_old_value(
                &[2],
                None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>,
                &mut |_, _| panic!("missing key has no old value"),
                version,
            )
            .unwrap_add_cost(&mut cost)
            .unwrap());
        let batch = vec![(vec![2], Op::Put(vec![2], BasicMerkNode))];
        prepared
            .apply::<_, Vec<u8>>(&batch, &[], None, version)
            .unwrap_add_cost(&mut cost)
            .unwrap();
        let direct_cost = direct
            .apply::<_, Vec<u8>>(&batch, &[], None, version)
            .cost_as_result()
            .unwrap();
        assert_eq!(cost, direct_cost);
        assert_eq!(prepared.root_hash().unwrap(), direct.root_hash().unwrap());
    }

    #[test]
    fn value_and_value_hash_from_raw_node_matches_the_point_read() {
        let version = GroveVersion::latest();
        let no_cost = None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>;
        let mut merk = TempMerk::new(version);
        let raw_node = |merk: &TempMerk, key: &[u8]| {
            let raw = merk.storage.get(key).unwrap().unwrap().unwrap();
            TreeNode::decode_raw_for_read(&raw).unwrap()
        };
        let ops: Vec<_> = (10u8..74)
            .map(|k| (vec![k], Op::Put(vec![k; 32], BasicMerkNode)))
            .collect();
        merk.apply::<_, Vec<u8>>(&ops, &[], None, version)
            .unwrap()
            .unwrap();
        merk.commit(version);
        let check = |merk: &TempMerk| {
            for (allow_cache, k) in [true, false]
                .into_iter()
                .flat_map(|allow_cache| (10u8..74).map(move |k| (allow_cache, k)))
            {
                let node = raw_node(merk, &[k]);
                let actual = merk
                    .value_and_value_hash_from_raw_node(&[k], &node, allow_cache)
                    .map(|(value, hash)| (value.into_owned(), hash));
                let expected = merk
                    .get_value_and_value_hash(&[k], allow_cache, no_cost, version)
                    .unwrap()
                    .unwrap();
                assert!(expected.is_some());
                assert_eq!(actual, expected, "key {k}, allow_cache: {allow_cache}");
            }
        };
        check(&merk);
        // Uncommitted changes load the nodes on the way to them.
        let update = [
            (vec![12], Op::Put(vec![1; 5], BasicMerkNode)),
            (vec![70], Op::Put(vec![2; 5], BasicMerkNode)),
        ];
        merk.apply::<_, Vec<u8>>(&update, &[], None, version)
            .unwrap()
            .unwrap();
        check(&merk);

        // A stored row that the loaded part of the tree does not link to.
        let node = raw_node(&merk, &[10]);
        let empty = TempMerk::new(version);
        let mut single = TempMerk::new(version);
        single
            .apply::<_, Vec<u8>>(&ops[5..6], &[], None, version)
            .unwrap()
            .unwrap();
        single.commit(version);
        for (merk, key) in [(&empty, [15]), (&single, [1]), (&single, [99])] {
            let get = |allow_cache| {
                merk.value_and_value_hash_from_raw_node(&key, &node, allow_cache)
                    .is_some()
            };
            assert!(!get(true));
            assert!(get(false));
        }
    }
}
