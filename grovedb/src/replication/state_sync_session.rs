use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    marker::PhantomPinned,
    pin::Pin,
};

use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{
    element::costs::ElementCostExtensions,
    store::NodeStore,
    tree::{kv::ValueDefinedCostType, value_hash},
    tree_type::TreeType,
    CryptoHash, Merk, Restorer,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    prefix::{build_prefix, secondary_prefix_for},
    FlatStore,
};
use grovedb_version::version::GroveVersion;

use super::{
    indexed_sync::{verify_indexed_binding, IndexedHeader, IndexedHeaderRequest},
    non_merk_sync::{supports_entry_replay, NonMerkRestorer},
    utils::{decode_vec_ops, encode_global_chunk_id, path_to_string},
    RestoreCommitMode, CURRENT_STATE_SYNC_VERSION, INCOMPLETE_RESTORE_AUX_KEY,
};
use crate::{
    element::elements_iterator::ElementIteratorExtensions,
    engine::SubtreeHandle,
    operations::indexed_tree::{axis_secondary_tree_type, axis_storage_tag, indexed_element_axes},
    replication,
    replication::utils::{pack_nested_bytes, unpack_nested_bytes},
    Element, Engine, Error, GroveDb, Transaction,
};

/// Number of elements packed together
pub const CONST_GROUP_PACKING_SIZE: usize = 32;

pub(crate) type SubtreePrefix = [u8; 32];

/// The restore backend for one subtree: Merk chunk restore for ordinary
/// subtrees, entry replay for the non-Merk append-only tree family
/// (CommitmentTree / MmrTree / BulkAppendTree /
/// DenseAppendOnlyFixedSizeTree / PrivateDocumentStore) — see issues #785
/// and #783 / #784.
enum SubtreeRestorer<'db, E: Engine> {
    Merk(Restorer<E::ImmediateSubtree<'db>>),
    NonMerk(NonMerkRestorer),
    /// An indexed primary waiting for its header
    /// page: the actual `Restorer` cannot be constructed until the
    /// [`IndexedHeader`] delivers the expected primary root hash. Holds
    /// the opened Merk; `None` only transiently while the header page is
    /// being processed.
    IndexedPending(Option<Merk<E::ImmediateSubtree<'db>>>),
}

/// Struct governing the state synchronization of one subtree.
struct SubtreeStateSyncInfo<'db, E: Engine> {
    /// Current chunk restorer (Merk chunks or non-Merk entry replay)
    restorer: SubtreeRestorer<'db, E>,

    /// Set of global chunk ids requested to be fetched and pending for
    /// processing. For the description of global chunk id check
    /// fetch_chunk().
    pending_chunks: BTreeSet<Vec<u8>>,

    /// Tree root key
    root_key: Option<Vec<u8>>,

    /// The type of tree
    tree_type: TreeType,

    /// Path of current tree
    current_path: Vec<Vec<u8>>,

    /// Number of processed chunks in current prefix (Path digest)
    num_processed_chunks: usize,
}

impl<E: Engine> SubtreeStateSyncInfo<'_, E> {
    /// Applies a chunk using the given `SubtreeStateSyncInfo`.
    ///
    /// # Parameters
    /// - `chunk_id`: A byte slice representing the local chunk ID to be
    ///   applied.
    /// - `chunk_data`: A byte slice containing the chunk proof operators,
    ///   encoded as bytes.
    /// - `grove_version`: A reference to the `GroveVersion` being used for
    ///   synchronization.
    ///
    /// # Returns
    /// - `Ok((Vec<Vec<u8>>, Option<IndexedHeader>))`: the next local chunk
    ///   IDs to fetch for this subtree, plus — exactly once per indexed
    ///   primary — the decoded [`IndexedHeader`] the session must use to
    ///   activate the group's axis secondaries.
    /// - `Err(Error)`: An error if the chunk cannot be applied.
    ///
    /// # Behavior
    /// - The function consumes the provided `SubtreeStateSyncInfo` to apply the
    ///   given chunk.
    /// - Once the chunk is applied, the function calculates and returns the
    ///   next set of global chunk IDs required for further state
    ///   synchronization.
    ///
    /// # Usage
    /// This function is called as part of the state sync process to apply
    /// received chunks and advance the synchronization state.
    ///
    /// # Notes
    /// - Ensure that the `chunk_data` is correctly encoded and matches the
    ///   expected format.
    /// - The function modifies the state of the synchronization process, so it
    ///   must be used carefully to maintain correctness.
    fn apply_inner_chunk<'tx, 'db: 'tx>(
        &mut self,
        db: &'db GroveDb<E>,
        tx: &'tx Transaction<'db, E>,
        chunk_id: &[u8],
        chunk_data: &[u8],
        grove_version: &GroveVersion,
    ) -> Result<(Vec<Vec<u8>>, Option<IndexedHeader>), Error> {
        let mut res = vec![];

        if !self.pending_chunks.contains(chunk_id) {
            return Err(Error::InternalError(
                "Incoming global_chunk_id not expected".to_string(),
            ));
        }
        self.pending_chunks.remove(chunk_id);

        // An indexed primary's first response is its header page:
        // `pack([header, root_chunk_ops])`. Construct the real Merk
        // restorer against the header's primary root hash (direct
        // root-hash comparison — the three-input parent binding is
        // verified at group finalize), process the bundled root chunk,
        // and hand the header up so the session can activate the axis
        // secondaries.
        if matches!(self.restorer, SubtreeRestorer::IndexedPending(_)) {
            let SubtreeRestorer::IndexedPending(pending_merk) =
                std::mem::replace(&mut self.restorer, SubtreeRestorer::IndexedPending(None))
            else {
                unreachable!("matched IndexedPending above");
            };
            let merk = pending_merk.ok_or_else(|| {
                Error::InternalError("indexed primary header page processed twice".to_string())
            })?;
            let sections = unpack_nested_bytes(chunk_data)?;
            let [header_bytes, root_chunk_ops]: [Vec<u8>; 2] =
                sections.try_into().map_err(|_| {
                    Error::CorruptedData(
                        "indexed header page must carry exactly a header and a root chunk"
                            .to_string(),
                    )
                })?;
            let header = IndexedHeader::decode(&header_bytes)?;
            let mut restorer = Restorer::new(merk, header.primary_root_hash, None);
            if !root_chunk_ops.is_empty() {
                let ops = decode_vec_ops(&root_chunk_ops)?;
                match restorer.process_chunk(&[], ops, grove_version) {
                    Ok(next_chunk_ids) => {
                        self.num_processed_chunks += 1;
                        for next_chunk_id in next_chunk_ids {
                            self.pending_chunks.insert(next_chunk_id.clone());
                            res.push(next_chunk_id);
                        }
                    }
                    Err(e) => {
                        return Err(Error::InternalError(format!(
                            "Unable to process indexed primary root chunk: {e}"
                        )));
                    }
                }
            }
            self.restorer = SubtreeRestorer::Merk(restorer);
            return Ok((res, Some(header)));
        }

        match &mut self.restorer {
            SubtreeRestorer::Merk(restorer) => {
                if !chunk_data.is_empty() {
                    match decode_vec_ops(chunk_data) {
                        Ok(ops) => {
                            match restorer.process_chunk(chunk_id, ops, grove_version) {
                                Ok(next_chunk_ids) => {
                                    self.num_processed_chunks += 1;
                                    for next_chunk_id in next_chunk_ids {
                                        self.pending_chunks.insert(next_chunk_id.clone());
                                        res.push(next_chunk_id);
                                    }
                                }
                                Err(e) => {
                                    return Err(Error::InternalError(format!(
                                        "Unable to process incoming chunk: {e}"
                                    )));
                                }
                            };
                        }
                        Err(e) => {
                            return Err(Error::CorruptedData(format!(
                                "Unable to decode incoming chunk: {e}"
                            )));
                        }
                    }
                }
            }
            SubtreeRestorer::NonMerk(non_merk_restorer) => {
                let next_chunk_ids = non_merk_restorer.apply_page(
                    db,
                    tx,
                    &self.current_path,
                    chunk_id,
                    chunk_data,
                    grove_version,
                )?;
                self.num_processed_chunks += 1;
                for next_chunk_id in next_chunk_ids {
                    self.pending_chunks.insert(next_chunk_id.clone());
                    res.push(next_chunk_id);
                }
            }
            SubtreeRestorer::IndexedPending(_) => {
                unreachable!("handled before the match above");
            }
        }

        Ok((res, None))
    }
}

impl<'tx, E: Engine> SubtreeStateSyncInfo<'tx, E> {
    pub fn new(restorer: Restorer<E::ImmediateSubtree<'tx>>) -> Self {
        SubtreeStateSyncInfo {
            restorer: SubtreeRestorer::Merk(restorer),
            root_key: None,
            tree_type: TreeType::NormalTree,
            pending_chunks: Default::default(),
            current_path: vec![],
            num_processed_chunks: 0,
        }
    }
}

/// Struct governing the state synchronization process.
pub struct MultiStateSyncSession<
    'db,
    #[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))] E: Engine = crate::engine::DefaultEngine,
    #[cfg(not(any(feature = "rocksdb_storage", feature = "lignin_storage")))] E: Engine,
> {
    /// GroveDb instance to apply changes to
    db: &'db GroveDb<E>,

    /// Map of currently processing subtrees.
    /// Keys are `SubtreePrefix` (path digests), and values are
    /// `SubtreeStateSyncInfo` for each subtree.
    current_prefixes: BTreeMap<SubtreePrefix, SubtreeStateSyncInfo<'db, E>>,

    /// Set of processed prefixes, represented as `SubtreePrefix` (path
    /// digests).
    processed_prefixes: BTreeSet<SubtreePrefix>,

    /// Root application hash (`app_hash`).
    app_hash: [u8; 32],

    /// Version of the state synchronization protocol.
    pub(crate) version: u16,

    /// Maximum number of subtrees that can be processed in a single batch.
    subtrees_batch_size: usize,

    /// Counter tracking the number of subtrees processed in the current batch.
    num_processed_subtrees_in_batch: usize,

    /// Metadata for newly discovered subtrees that are pending processing.
    pending_discovered_subtrees: Option<SubtreesMetadata>,

    /// Whether restored data may be committed before the final root hash
    /// check, and with what payload budget between commits.
    commit_mode: RestoreCommitMode,

    /// Chunk payload bytes applied since the last intermediate commit (or
    /// since the session started). Always maintained; only consulted in
    /// [`RestoreCommitMode::Incremental`].
    bytes_since_commit: u64,

    /// Number of intermediate commits taken so far. Zero for the whole
    /// life of an [`RestoreCommitMode::Atomic`] session, which is what
    /// the atomicity regression test asserts.
    intermediate_commits: usize,

    /// Number of times a due intermediate commit was refused *solely*
    /// because an indexed group was still in flight. Non-zero is what
    /// makes the group-splitting test non-vacuous.
    commits_deferred_for_open_group: usize,

    /// Set when chunk application or an intermediate commit failed.
    /// Application may already have consumed a restorer or changed pending
    /// work, so every subsequent application and commit must refuse.
    failed: bool,

    /// In-flight indexed-tree groups, keyed by the
    /// primary's prefix. A group is removed — after passing the joint
    /// verification — once its primary and every axis secondary have been
    /// fully restored.
    indexed_groups: BTreeMap<SubtreePrefix, IndexedSyncGroup>,

    /// Maps each in-flight axis secondary's derived prefix to its owning
    /// `(primary_prefix, axis_tag)`.
    secondary_owner: BTreeMap<SubtreePrefix, (SubtreePrefix, u8)>,

    /// Every subtree prefix the session has ever discovered — the root,
    /// every child subtree read out of a restored parent, every axis
    /// secondary announced by an indexed header. Entries are never
    /// removed. [`Self::is_sync_completed`] requires all of them to be in
    /// `processed_prefixes`, so completeness is a checked invariant rather
    /// than a property of the bookkeeping between discovery and
    /// activation never dropping an entry: the final root hash check
    /// cannot see a missing branch, because the restored parent already
    /// commits to the child's hash whether or not the child was restored.
    discovered_prefixes: BTreeSet<SubtreePrefix>,

    /// Transaction used for the synchronization process.
    /// This is placed last to ensure it is dropped last.
    transaction: Transaction<'db, E>,

    /// Marker to ensure this struct is not moved in memory.
    _pin: PhantomPinned,
}

/// Outcome of the safe-point test run at a drained discovery boundary.
/// See [`MultiStateSyncSession::intermediate_commit_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntermediateCommitDecision {
    /// Budget spent and the session is at a safe point: commit.
    Take,
    /// Budget spent and no restorer holds the transaction, but an
    /// indexed group's joint verification has not run yet. Committing
    /// here would split the group; wait for it instead.
    DeferForOpenIndexedGroup,
    /// Atomic mode, or the payload budget is not spent yet.
    NotDue,
}

/// Target-side tracking of one indexed subtree's transfer: the
/// parent-bound hashes to verify against, the configured axes, and the
/// actual root hashes of members restored so far.
struct IndexedSyncGroup {
    /// Path of the primary subtree: for error reporting, and said where a
    /// secondary is opened by its prefix.
    path: Vec<Vec<u8>>,
    /// The indexed element as decoded from the restored parent.
    element: Element,
    /// `value_hash(element_bytes)` from the parent.
    actual_value_hash: CryptoHash,
    /// The three-input combined element value hash bound into the parent.
    elem_value_hash: CryptoHash,
    /// `(axis_tag, secondary_prefix, secondary_root_key)` in canonical
    /// element order.
    axes: Vec<(u8, SubtreePrefix, Option<Vec<u8>>)>,
    /// The wire header, once received. A hint for per-chunk verification
    /// only — the joint check uses the actual restored root hashes.
    header: Option<IndexedHeader>,
    /// Actual root hash of the fully restored primary.
    primary_root: Option<CryptoHash>,
    /// Actual root hashes of fully restored secondaries, by axis tag.
    secondary_roots: BTreeMap<u8, CryptoHash>,
}

impl<'db, E: Engine> MultiStateSyncSession<'db, E> {
    /// Initializes a new state sync session speaking the given state sync
    /// protocol version.
    ///
    /// Raw constructor: it does not validate `version`. Crate-private so
    /// every external session goes through
    /// [`GroveDb::start_syncing_session`] /
    /// [`GroveDb::start_snapshot_syncing`], which reject unsupported
    /// versions before a session exists. Tests use this directly to build
    /// a session pinned to a version other than the wire's and exercise
    /// the session-consistency check in [`Self::apply_chunk`].
    pub(crate) fn new(
        db: &'db GroveDb<E>,
        app_hash: [u8; 32],
        subtrees_batch_size: usize,
        version: u16,
        commit_mode: RestoreCommitMode,
    ) -> Pin<Box<Self>> {
        Box::pin(MultiStateSyncSession {
            db,
            transaction: db.start_transaction(),
            current_prefixes: Default::default(),
            processed_prefixes: Default::default(),
            app_hash,
            version,
            subtrees_batch_size,
            num_processed_subtrees_in_batch: 0,
            pending_discovered_subtrees: None,
            commit_mode,
            bytes_since_commit: 0,
            intermediate_commits: 0,
            commits_deferred_for_open_group: 0,
            failed: false,
            indexed_groups: Default::default(),
            secondary_owner: Default::default(),
            discovered_prefixes: Default::default(),
            _pin: PhantomPinned,
        })
    }

    /// How this session persists restored data. See
    /// [`RestoreCommitMode`].
    pub fn commit_mode(&self) -> RestoreCommitMode {
        self.commit_mode
    }

    /// How many intermediate commits this session has taken. Always `0`
    /// for [`RestoreCommitMode::Atomic`]; a non-zero value means the
    /// destination database already holds restore writes that have not
    /// been verified against the offered `app_hash`.
    pub fn intermediate_commits(&self) -> usize {
        self.intermediate_commits
    }

    /// How many times an intermediate commit was due and otherwise safe
    /// but was held back because an indexed group's joint verification
    /// had not run yet. See
    /// [`MultiStateSyncSession::intermediate_commit_decision`].
    pub fn commits_deferred_for_open_group(&self) -> usize {
        self.commits_deferred_for_open_group
    }

    /// Chunk payload bytes applied since the last intermediate commit
    /// (or since the session started).
    ///
    /// This is the session's own proxy for how much restored state is
    /// currently sitting uncommitted in the transaction — the quantity
    /// [`RestoreCommitMode::Incremental`]'s `budget_bytes` is meant to
    /// bound. It only ever grows in [`RestoreCommitMode::Atomic`], where
    /// holding the whole restore is the point.
    pub fn uncommitted_payload_bytes(&self) -> u64 {
        self.bytes_since_commit
    }

    /// Whether an indexed-tree group is part-restored right now, i.e. its
    /// primary and axis secondaries have not all completed and the joint
    /// verification binding them to the parent has not run. No
    /// intermediate commit may land while this is true; see
    /// [`Self::intermediate_commit_decision`].
    pub fn has_open_indexed_group(&self) -> bool {
        !self.indexed_groups.is_empty()
    }

    /// Replace the app hash the final commit checks against.
    ///
    /// A test seam, and deliberately not reachable outside the crate: it
    /// exists so the root-hash gate can be exercised on a session that
    /// has already taken intermediate commits, which no honest chunk
    /// stream can produce (every per-subtree chunk is verified on the way
    /// in, so a stream that reaches `commit` at all reaches it with the
    /// right composition).
    #[cfg(test)]
    pub(crate) fn set_app_hash_for_test(self: &mut Pin<Box<Self>>, app_hash: [u8; 32]) {
        // SAFETY: `app_hash` is a plain array field; only `transaction` is
        // protected by the pin.
        unsafe { self.as_mut().get_unchecked_mut() }.app_hash = app_hash;
    }

    /// The transaction the session writes into, for a test that reads in
    /// it what the session has written and not committed.
    #[cfg(test)]
    pub(crate) fn transaction_for_test(&self) -> &Transaction<'db, E> {
        &self.transaction
    }

    /// Returns true if there are no prefixes currently being synced.
    pub fn is_empty(&self) -> bool {
        self.current_prefixes.is_empty()
    }

    /// Returns true if all subtrees have been fully synchronized.
    /// Returns false if sync has never started (no prefixes processed).
    pub fn is_sync_completed(&self) -> bool {
        if self.failed || !self.current_prefixes.is_empty() || self.processed_prefixes.is_empty() {
            return false;
        }

        if self.pending_discovered_subtrees.is_some() {
            return false;
        }

        // An indexed group still tracked here has members whose joint
        // verification has not run yet (e.g. secondaries not activated).
        if !self.indexed_groups.is_empty() {
            return false;
        }

        // Every prefix ever discovered must have been fully restored. See
        // the field's documentation for why the root hash check cannot
        // stand in for this.
        if !self.discovered_prefixes.is_subset(&self.processed_prefixes) {
            return false;
        }

        true
    }

    /// Commits the sync session by finalizing the underlying transaction.
    ///
    /// Before committing, verifies the root against `app_hash` and binds
    /// element bytes, including references, to the authenticated value hashes.
    pub fn commit(self: Pin<Box<Self>>, grove_version: &GroveVersion) -> Result<(), Error> {
        if self.failed {
            return Err(Error::CorruptedData(
                "cannot commit a failed state sync session".to_string(),
            ));
        }
        if !self.is_sync_completed() {
            return Err(Error::CorruptedData(
                "cannot commit an incomplete state sync session".to_string(),
            ));
        }

        // SAFETY: the struct isn't used anymore and no storage contexts would access
        // transaction — is_sync_completed() guarantees all restorers are finished
        // and current_prefixes has no active storage contexts.
        let session = unsafe { Pin::into_inner_unchecked(self) };

        // Verify the final root hash matches the expected app_hash before committing.
        // Individual subtree chunks are hash-verified during restore, but we must also
        // verify the overall GroveDB root to ensure the composition is correct.
        //
        // INVARIANT (https://github.com/dashpay/grovedb/issues/775), for the
        // default `RestoreCommitMode::Atomic`: every write of the sync — all
        // restored subtrees across every discovery batch — stays inside
        // `session.transaction` until this check passes. Nothing is persisted
        // early; a mismatch here (or dropping the session at any point before
        // commit) rolls the destination back to its pre-sync state.
        // `subtrees_batch_size` only paces subtree discovery; it must never
        // reintroduce intermediate commits, and `discovery_batch_full` keeps
        // that true by returning `false` for the budget in atomic mode.
        //
        // `RestoreCommitMode::Incremental` deliberately trades that rollback
        // away for a memory ceiling that does not grow with the state (see the
        // variant's documentation). The check below still runs and still
        // gates the final commit; what it no longer does is undo the earlier
        // ones, which is why such a database carries the unfinished-restore
        // marker until this point is reached.
        let actual_root_hash = session
            .db
            .root_hash(Some(&session.transaction), grove_version)
            .unwrap()
            .map_err(|e| {
                Error::CorruptedData(format!("failed to compute root hash before commit: {e}"))
            })?;
        if actual_root_hash != session.app_hash {
            return Err(Error::CorruptedData(format!(
                "state sync root hash mismatch: expected {}, got {}",
                hex::encode(session.app_hash),
                hex::encode(actual_root_hash),
            )));
        }

        // Chunk hashes authenticate carried value hashes, not necessarily
        // element bytes. References need all target subtrees present before
        // their combined hashes can be checked. This also covers plain
        // trees, which do not run the Merk aggregate rewrite.
        session
            .db
            .verify_restored_value_hashes(&session.transaction, grove_version)?;

        // The root hash and element bytes are verified: retire the
        // unfinished-restore marker in the transaction that makes the
        // complete, checked restore visible.
        if session.intermediate_commits > 0 {
            session.set_incomplete_restore_marker(false)?;
        }

        session
            .db
            .commit_transaction(session.transaction)
            .value
            .map_err(|e| Error::InternalError(format!("failed to commit sync transaction: {e}")))?;
        Ok(())
    }

    /// Adds synchronization information for a subtree into the current
    /// synchronization session.
    ///
    /// This function interacts with a `GroveDb` database to open a Merk tree at
    /// the specified path, calculate and verify its cryptographic hashes,
    /// and update the session state with the relevant synchronization
    /// information. The function generates and returns the global chunk ID for
    /// the subtree.
    ///
    /// # Parameters
    /// - `self`: A pinned, boxed instance of the `MultiStateSyncSession`.
    /// - `db`: A reference to the `GroveDb` instance.
    /// - `path`: The path to the subtree as a `SubtreePath`.
    /// - `hash`: The expected cryptographic hash of the subtree.
    /// - `actual_hash`: An optional actual cryptographic hash to compare
    ///   against the expected hash.
    /// - `chunk_prefix`: A 32-byte prefix used for identifying chunks in the
    ///   synchronization process.
    /// - `grove_version`: The GroveDB version to use for processing.
    ///
    /// # Returns
    /// - `Ok(Vec<u8>)`: On success, returns the encoded global chunk ID for the
    ///   subtree.
    /// - `Err(Error)`: If the Merk tree cannot be opened or synchronization
    ///   information cannot be added.
    ///
    /// # Errors
    /// This function returns an error if:
    /// - The Merk tree at the specified path cannot be opened.
    /// - Any synchronization-related operations fail.
    /// - Internal errors occur during processing.
    ///
    /// # Safety
    /// - This function uses unsafe code to create a reference to the
    ///   transaction. Ensure that the transaction is properly managed and the
    ///   lifetime guarantees are respected.
    pub(crate) fn add_subtree_sync_info<'b, B: AsRef<[u8]>>(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        path: SubtreePath<'b, B>,
        hash: CryptoHash,
        actual_hash: Option<CryptoHash>,
        chunk_prefix: [u8; 32],
        grove_version: &GroveVersion,
    ) -> Result<Vec<u8>, Error> {
        if self.failed {
            return Err(Error::InternalError(
                "state sync session has failed".to_string(),
            ));
        }
        // Covers the grove root, which no discovery pass produces.
        self.as_mut().discovered_prefixes().insert(chunk_prefix);
        let transaction_ref: &'db Transaction<'db, E> = unsafe {
            let tx: &Transaction<'db, E> = &self.as_ref().transaction;
            &*(tx as *const _)
        };

        if let Ok((merk, root_key, tree_type, element)) =
            self.db
                .open_merk_for_replication(path.clone(), transaction_ref, grove_version)
        {
            if supports_entry_replay(tree_type) {
                // Non-Merk append-only subtree: restored by replaying leaf
                // entries rather than Merk chunks (see issues #785 and
                // #783 / #784). The Merk opened above is structurally
                // empty for these types and is not needed.
                drop(merk);
                let element = element.ok_or_else(|| {
                    Error::InternalError(
                        "append-only subtree must have a parent element".to_string(),
                    )
                })?;
                let actual_hash = actual_hash.ok_or_else(|| {
                    Error::InternalError(
                        "append-only subtree sync requires the parent element value hash"
                            .to_string(),
                    )
                })?;
                let non_merk_restorer = NonMerkRestorer::new(element, hash, actual_hash)?;
                let first_chunk_id = non_merk_restorer.initial_chunk_id();
                let mut sync_info = SubtreeStateSyncInfo {
                    restorer: SubtreeRestorer::NonMerk(non_merk_restorer),
                    root_key: root_key.clone(),
                    tree_type,
                    pending_chunks: Default::default(),
                    current_path: path.to_vec(),
                    num_processed_chunks: 0,
                };
                sync_info.pending_chunks.insert(first_chunk_id.clone());
                self.as_mut()
                    .current_prefixes()
                    .insert(chunk_prefix, sync_info);
                return encode_global_chunk_id(
                    chunk_prefix,
                    root_key,
                    tree_type,
                    vec![first_chunk_id],
                );
            }
            // Legacy direct inserts stored these empty trees with a plain
            // H(element) value hash, before the layered insert path was
            // enabled. Such entries can survive a GroveVersion upgrade.
            // Authenticate the exact empty element before translating that
            // binding to NULL_HASH for Merk: a populated element, different
            // tree family, or mismatched value bytes must never take this arm.
            let legacy_empty = actual_hash == Some(hash)
                && matches!(
                    element.as_ref().map(Element::underlying),
                    Some(
                        Element::CountSumTree(None, 0, 0, _)
                            | Element::ProvableCountTree(None, 0, _)
                            | Element::ProvableCountSumTree(None, 0, 0, _)
                    )
                );
            let restorer = if legacy_empty {
                Restorer::new(merk, grovedb_merk::tree::hash::NULL_HASH, None)
            } else {
                Restorer::new(merk, hash, actual_hash)
            };
            let mut sync_info = SubtreeStateSyncInfo::new(restorer);
            sync_info.pending_chunks.insert(vec![]);
            sync_info.root_key = root_key.clone();
            sync_info.tree_type = tree_type;
            sync_info.current_path = path.to_vec();
            self.as_mut()
                .current_prefixes()
                .insert(chunk_prefix, sync_info);
            encode_global_chunk_id(chunk_prefix, root_key, tree_type, vec![])
        } else {
            Err(Error::InternalError(
                "Unable to open merk for replication".to_string(),
            ))
        }
    }

    fn current_prefixes(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut BTreeMap<SubtreePrefix, SubtreeStateSyncInfo<'db, E>> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.current_prefixes
    }

    fn processed_prefixes(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut BTreeSet<SubtreePrefix> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.processed_prefixes
    }

    fn num_processed_subtrees_in_batch(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut usize {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.num_processed_subtrees_in_batch
    }

    fn pending_discovered_subtrees(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut Option<SubtreesMetadata> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.pending_discovered_subtrees
    }

    /// Whether discovery should stop activating new subtrees and let the
    /// in-flight ones drain.
    ///
    /// Two independent reasons close a discovery batch. `subtrees_batch_size`
    /// paces how many subtrees are in flight at once and is what the atomic
    /// mode uses. The payload budget is the bounded-memory mode's lever: it
    /// is what turns "the write set has grown past what we are willing to
    /// hold" into a drained `current_prefixes`, which is the only state in
    /// which an intermediate commit is safe (see
    /// [`Self::intermediate_commit_decision`]). Counting subtrees could not do
    /// that job — a grove of ten fat subtrees never reaches a subtree-count
    /// boundary at all, and Platform-shaped state is exactly that shape.
    fn discovery_batch_full(&self) -> bool {
        if self.num_processed_subtrees_in_batch >= self.subtrees_batch_size {
            return true;
        }
        match self.commit_mode {
            RestoreCommitMode::Atomic => false,
            RestoreCommitMode::Incremental { budget_bytes, .. } => {
                self.bytes_since_commit >= budget_bytes
                    || self.current_prefixes.len() >= self.in_flight_limit()
            }
        }
    }

    /// The effective cap on part-restored subtrees.
    ///
    /// Clamped to at least one because zero is a hang, not a
    /// configuration: with no slots the session defers every discovered
    /// subtree forever, `apply_chunk` returns no next chunk ids, and the
    /// caller's queue drains while `is_sync_completed()` stays false. The
    /// field is public, so refusing to honour a zero here is cheaper than
    /// trusting every caller to avoid it.
    fn in_flight_limit(&self) -> usize {
        match self.commit_mode {
            RestoreCommitMode::Atomic => usize::MAX,
            RestoreCommitMode::Incremental {
                max_subtrees_in_flight,
                ..
            } => max_subtrees_in_flight.max(1),
        }
    }

    /// How many more subtrees may be put in flight right now, or `None`
    /// for "no limit" (the atomic mode, which activates everything a
    /// parent discovers at once).
    fn free_in_flight_slots(&self) -> Option<usize> {
        match self.commit_mode {
            RestoreCommitMode::Atomic => None,
            RestoreCommitMode::Incremental { .. } => Some(
                self.in_flight_limit()
                    .saturating_sub(self.current_prefixes.len()),
            ),
        }
    }

    /// What to do about an intermediate commit at a drained discovery
    /// boundary.
    ///
    /// A commit is *wanted* when the session is in bounded-memory mode and
    /// has accumulated its payload budget. Two conditions make it *safe*,
    /// and they are the load-bearing part:
    ///
    /// - `current_prefixes` must be empty. Every live `SubtreeStateSyncInfo`
    ///   owns a `E::ImmediateSubtree<'_>` built from a
    ///   `&'db Transaction<'_, E>` conjured out of the pinned session
    ///   (`add_subtree_sync_info` and friends). Replacing the transaction
    ///   under a live context would dangle that reference. An empty map is
    ///   the proof that none exists.
    /// - `indexed_groups` must be empty. An indexed subtree is verified as
    ///   a *group*: `note_indexed_member_complete` runs
    ///   `verify_indexed_binding` over the primary's restored root hash
    ///   together with every axis secondary's, and only that joint check
    ///   ties the group to the hash the parent committed to. Committing
    ///   while a group is open would persist members whose only binding to
    ///   the parent has not been checked yet.
    ///
    /// The second condition is not theoretical: a group's secondaries are
    /// activated from `pending_discovered_subtrees`, so a group routinely
    /// stays open across a boundary at which `current_prefixes` has
    /// already drained. [`Self::commits_deferred_for_open_group`] counts
    /// how often that happened, which is how the regression test proves
    /// the guard is doing work rather than describing an impossible case.
    fn intermediate_commit_decision(&self) -> IntermediateCommitDecision {
        let budget_reached = match self.commit_mode {
            RestoreCommitMode::Atomic => false,
            RestoreCommitMode::Incremental { budget_bytes, .. } => {
                self.bytes_since_commit >= budget_bytes
            }
        };
        if !budget_reached || !self.current_prefixes.is_empty() {
            return IntermediateCommitDecision::NotDue;
        }
        if !self.indexed_groups.is_empty() {
            return IntermediateCommitDecision::DeferForOpenIndexedGroup;
        }
        IntermediateCommitDecision::Take
    }

    /// Persist everything restored so far and continue the sync in a
    /// fresh transaction.
    ///
    /// Only ever called from a state
    /// [`Self::intermediate_commit_decision`] has approved. The first such
    /// commit also stamps the database as holding an unfinished restore;
    /// [`Self::commit`] clears the stamp in the same transaction that
    /// passes the root hash check, so the marker is present for exactly
    /// the window in which the destination holds unverified data.
    fn intermediate_commit(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
    ) -> Result<(), Error> {
        // SAFETY: only `transaction` is protected by the pin, and it is
        // replaced here rather than moved out from under a borrower:
        // `intermediate_commit_decision` established that no storage
        // context holds a reference to it.
        let session = unsafe { self.as_mut().get_unchecked_mut() };
        if !session.current_prefixes.is_empty() || !session.indexed_groups.is_empty() {
            return Err(Error::InternalError(
                "refusing an intermediate state sync commit at an unsafe point".to_string(),
            ));
        }
        let db = session.db;

        if session.intermediate_commits == 0 {
            session.set_incomplete_restore_marker(true)?;
        }

        // The swap has to happen before the commit (`Tx::commit` consumes
        // the transaction), so a failed commit leaves the session holding
        // a fresh transaction with the failed batch's writes gone. That is
        // an unrecoverable hole in the middle of the restore, so mark the
        // session dead rather than letting a caller that ignored this
        // error drive it further -- the final root hash check would very
        // likely catch the gap, but "very likely" is not a guarantee worth
        // depending on.
        let finished = std::mem::replace(&mut session.transaction, db.start_transaction());
        if let Err(e) = db.commit_transaction(finished).value {
            session.failed = true;
            return Err(Error::InternalError(format!(
                "failed to commit intermediate sync batch: {e}"
            )));
        }

        session.bytes_since_commit = 0;
        session.intermediate_commits += 1;
        Ok(())
    }

    /// Write or delete the unfinished-restore marker inside the session's
    /// current transaction, so it lands with the data it describes.
    fn set_incomplete_restore_marker(&self, present: bool) -> Result<(), Error> {
        let storage = self
            .db
            .db
            .immediate_subtree(SubtreePath::empty(), &self.transaction)
            .unwrap();
        let result = if present {
            storage
                .aux()
                .put(INCOMPLETE_RESTORE_AUX_KEY, &self.app_hash, None)
        } else {
            storage.aux().delete(INCOMPLETE_RESTORE_AUX_KEY, None)
        };
        result
            .unwrap()
            .map_err(|e| Error::InternalError(format!("failed to write restore marker: {e}")))
    }

    fn commits_deferred_for_open_group_mut(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut usize {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.commits_deferred_for_open_group
    }

    fn bytes_since_commit(self: Pin<&mut MultiStateSyncSession<'db, E>>) -> &mut u64 {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.bytes_since_commit
    }

    fn indexed_groups(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut BTreeMap<SubtreePrefix, IndexedSyncGroup> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.indexed_groups
    }

    fn secondary_owner(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut BTreeMap<SubtreePrefix, (SubtreePrefix, u8)> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.secondary_owner
    }

    fn discovered_prefixes(
        self: Pin<&mut MultiStateSyncSession<'db, E>>,
    ) -> &mut BTreeSet<SubtreePrefix> {
        // SAFETY: we only access a single field and do not move the struct;
        // the pin invariant only protects `transaction` from being moved.
        &mut unsafe { self.get_unchecked_mut() }.discovered_prefixes
    }

    /// Registers an indexed subtree group and opens its primary for
    /// restore.
    ///
    /// The primary starts in the header-pending state: its single pending
    /// chunk is the [`IndexedHeaderRequest`] carrying the axis tags and
    /// secondary root keys from the hash-verified element; the responding
    /// header page delivers the root hashes needed to construct the
    /// actual restorer. Axis secondaries are activated when that header
    /// arrives (see [`Self::register_indexed_header`]).
    fn add_indexed_primary_sync_info(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        path: Vec<Vec<u8>>,
        elem_value_hash: CryptoHash,
        actual_value_hash: CryptoHash,
        element: Element,
        chunk_prefix: SubtreePrefix,
        grove_version: &GroveVersion,
    ) -> Result<Vec<u8>, Error> {
        let transaction_ref: &'db Transaction<'db, E> = unsafe {
            let tx: &Transaction<'db, E> = &self.as_ref().transaction;
            &*(tx as *const _)
        };

        let subtree_path: Vec<&[u8]> = path.iter().map(|vec| vec.as_slice()).collect();
        let path_ref: &[&[u8]] = &subtree_path;
        let (merk, root_key, tree_type, _element) = self
            .db
            .open_merk_for_replication(path_ref.into(), transaction_ref, grove_version)
            .map_err(|e| {
                Error::InternalError(format!(
                    "Unable to open indexed primary for replication: {e}"
                ))
            })?;
        if !tree_type.is_indexed_primary() {
            return Err(Error::InternalError(format!(
                "expected an indexed primary at {:?}, got {tree_type:?}",
                path_to_string(&path)
            )));
        }

        let axes_pairs = indexed_element_axes(&element)?;
        let mut axes = Vec::with_capacity(axes_pairs.len());
        let mut request_axes = Vec::with_capacity(axes_pairs.len());
        for (axis, secondary_root_key) in axes_pairs {
            let secondary_prefix =
                secondary_prefix_for(&chunk_prefix, axis_storage_tag(axis)).unwrap();
            axes.push((axis.tag(), secondary_prefix, secondary_root_key.clone()));
            request_axes.push((axis.tag(), secondary_root_key));
        }
        let header_request = IndexedHeaderRequest { axes: request_axes }.encode();

        for (tag, secondary_prefix, _) in &axes {
            self.as_mut()
                .secondary_owner()
                .insert(*secondary_prefix, (chunk_prefix, *tag));
        }
        self.as_mut().indexed_groups().insert(
            chunk_prefix,
            IndexedSyncGroup {
                path: path.clone(),
                element,
                actual_value_hash,
                elem_value_hash,
                axes,
                header: None,
                primary_root: None,
                secondary_roots: BTreeMap::new(),
            },
        );

        let mut sync_info = SubtreeStateSyncInfo {
            restorer: SubtreeRestorer::IndexedPending(Some(merk)),
            root_key: root_key.clone(),
            tree_type,
            pending_chunks: Default::default(),
            current_path: path,
            num_processed_chunks: 0,
        };
        sync_info.pending_chunks.insert(header_request.clone());
        self.as_mut()
            .current_prefixes()
            .insert(chunk_prefix, sync_info);
        encode_global_chunk_id(chunk_prefix, root_key, tree_type, vec![header_request])
    }

    /// Activates the Merk chunk restore of one axis secondary, verified
    /// per-chunk against the group header's hash for that axis. Called
    /// only after the group's header arrived.
    fn add_indexed_secondary_sync_info(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        secondary_prefix: SubtreePrefix,
        primary_prefix: SubtreePrefix,
        axis_tag: u8,
        grove_version: &GroveVersion,
    ) -> Result<Vec<u8>, Error> {
        let group = self.indexed_groups.get(&primary_prefix).ok_or_else(|| {
            Error::InternalError("indexed secondary has no registered group".to_string())
        })?;
        let header = group.header.as_ref().ok_or_else(|| {
            Error::InternalError("indexed secondary activated before the group header".to_string())
        })?;
        let expected_root_hash = header
            .axes
            .iter()
            .find(|(tag, _)| *tag == axis_tag)
            .map(|(_, hash)| *hash)
            .ok_or_else(|| {
                Error::InternalError("group header is missing the requested axis".to_string())
            })?;
        let root_key = group
            .axes
            .iter()
            .find(|(tag, ..)| *tag == axis_tag)
            .map(|(_, _, root_key)| root_key.clone())
            .ok_or_else(|| {
                Error::InternalError("group axes are missing the requested axis".to_string())
            })?;
        let primary_path = group.path.clone();
        let axis = IndexAxis::try_from_tag(axis_tag)
            .map_err(|e| Error::CorruptedData(format!("invalid axis tag in indexed group: {e}")))?;
        let tree_type = axis_secondary_tree_type(axis);

        let transaction_ref: &'db Transaction<'db, E> = unsafe {
            let tx: &Transaction<'db, E> = &self.as_ref().transaction;
            &*(tx as *const _)
        };
        let storage = self
            .db
            .db
            .immediate_subtree_by_prefix_under(
                primary_path.as_slice().into(),
                secondary_prefix,
                transaction_ref,
            )
            .unwrap();
        let merk = if root_key.is_some() {
            Merk::open_layered_with_root_key(
                storage,
                root_key.clone(),
                tree_type,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|e| {
                Error::CorruptedData(format!("cannot open indexed secondary for restore: {e}"))
            })
            .unwrap()?
        } else {
            Merk::open_base(
                storage,
                tree_type,
                Some(&Element::value_defined_cost_for_serialized_value),
                grove_version,
            )
            .map_err(|e| {
                Error::CorruptedData(format!(
                    "cannot open empty indexed secondary for restore: {e}"
                ))
            })
            .unwrap()?
        };
        let restorer = Restorer::new(merk, expected_root_hash, None);
        let mut sync_info = SubtreeStateSyncInfo::new(restorer);
        sync_info.pending_chunks.insert(vec![]);
        sync_info.root_key = root_key.clone();
        sync_info.tree_type = tree_type;
        // Secondaries live at a derived prefix, not a path; current_path
        // stays empty and completion skips subtree discovery for them.
        self.as_mut()
            .current_prefixes()
            .insert(secondary_prefix, sync_info);
        encode_global_chunk_id(secondary_prefix, root_key, tree_type, vec![])
    }

    /// Stores a received indexed header on its group after validating
    /// that its axis tags exactly match the element's configured axes,
    /// and returns the metadata entries that activate the group's
    /// secondaries.
    fn register_indexed_header(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        primary_prefix: SubtreePrefix,
        header: IndexedHeader,
    ) -> Result<SubtreesMetadata, Error> {
        let group = self
            .as_mut()
            .indexed_groups()
            .get_mut(&primary_prefix)
            .ok_or_else(|| {
                Error::InternalError("received an indexed header for an unknown group".to_string())
            })?;
        if group.header.is_some() {
            return Err(Error::InternalError(
                "received a second indexed header for the same group".to_string(),
            ));
        }
        if header.axes.len() != group.axes.len()
            || header
                .axes
                .iter()
                .zip(group.axes.iter())
                .any(|((header_tag, _), (group_tag, ..))| header_tag != group_tag)
        {
            return Err(Error::CorruptedData(
                "indexed header axes do not match the element's configured axes".to_string(),
            ));
        }
        let mut metadata = SubtreesMetadata::new();
        for (tag, secondary_prefix, _) in &group.axes {
            metadata.data.insert(
                *secondary_prefix,
                SubtreeMetadata::IndexedSecondary {
                    primary_prefix,
                    axis_tag: *tag,
                },
            );
        }
        group.header = Some(header);
        for prefix in metadata.data.keys() {
            self.as_mut().discovered_prefixes().insert(*prefix);
        }
        Ok(metadata)
    }

    /// The path of the element that hosts the subtree `chunk_prefix`, whose
    /// restore is at `path`: `path` itself, and for the secondary of an
    /// indexed tree's axis, which is restored at no path, the path of its
    /// primary. It is read while the group of the indexed tree is still
    /// registered: [`Self::note_indexed_member_complete`] un-registers the
    /// members of a group once the group resolves.
    fn hosted_at(
        &self,
        chunk_prefix: &SubtreePrefix,
        path: &[Vec<u8>],
    ) -> Result<Vec<Vec<u8>>, Error> {
        let Some((primary_prefix, _)) = self.secondary_owner.get(chunk_prefix) else {
            return Ok(path.to_vec());
        };
        let group = self.indexed_groups.get(primary_prefix);
        group.map(|group| group.path.clone()).ok_or_else(|| {
            Error::InternalError("indexed secondary has no registered group".to_string())
        })
    }

    /// Records the actual restored root hash of a completed subtree that
    /// is a member of an indexed group (no-op otherwise) and, once the
    /// whole group is restored, runs the unconditional joint verification
    /// against the parent binding. The recorded hashes come from the
    /// restored Merks themselves — the wire header plays no part here.
    fn note_indexed_member_complete(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        chunk_prefix: SubtreePrefix,
        actual_root_hash: CryptoHash,
    ) -> Result<(), Error> {
        let (primary_prefix, axis_tag) = if self.indexed_groups.contains_key(&chunk_prefix) {
            (chunk_prefix, None)
        } else if let Some((primary_prefix, axis_tag)) = self.secondary_owner.get(&chunk_prefix) {
            (*primary_prefix, Some(*axis_tag))
        } else {
            return Ok(());
        };

        let groups = self.as_mut().indexed_groups();
        let group = groups
            .get_mut(&primary_prefix)
            .expect("membership checked above");
        match axis_tag {
            None => group.primary_root = Some(actual_root_hash),
            Some(tag) => {
                group.secondary_roots.insert(tag, actual_root_hash);
            }
        }
        let group_complete = group.header.is_some()
            && group.primary_root.is_some()
            && group.secondary_roots.len() == group.axes.len();
        if !group_complete {
            return Ok(());
        }

        let group = groups.remove(&primary_prefix).expect("present above");
        for (_, secondary_prefix, _) in &group.axes {
            self.as_mut().secondary_owner().remove(secondary_prefix);
        }
        let secondary_roots: Vec<(u8, CryptoHash)> = group
            .axes
            .iter()
            .map(|(tag, ..)| (*tag, group.secondary_roots[tag]))
            .collect();
        verify_indexed_binding(
            &group.element,
            &group.actual_value_hash,
            &group.elem_value_hash,
            &group.primary_root.expect("checked complete above"),
            &secondary_roots,
        )
        .map_err(|e| {
            Error::CorruptedData(format!(
                "indexed subtree at {:?} failed joint verification: {e}",
                path_to_string(&group.path)
            ))
        })
    }

    /// Applies a chunk during the state synchronization process.
    /// This method should be called by ABCI when the `ApplySnapshotChunk`
    /// method is invoked.
    ///
    /// # Parameters
    /// - `self`: A pinned mutable reference to the `MultiStateSyncSession`.
    /// - `db`: A reference to the `GroveDb` instance used for synchronization.
    /// - `packed_global_chunk_ids`: A byte slice representing the packed global
    ///   chunk IDs being applied.
    /// - `packed_global_chunks`: A byte slice containing packed encoded proof
    ///   for the chunk.
    /// - `version`: The state synchronization protocol version being used.
    /// - `grove_version`: A reference to the `GroveVersion` specifying the
    ///   GroveDB version.
    ///
    /// # Returns
    /// - `Ok(Vec<Vec<u8>>)`: A tuple of: vector of global chunk IDs (each
    ///   represented as a vector of bytes) that can be fetched from sources for
    ///   further synchronization.
    /// - `Err(Error)`: An error if the chunk application fails or if the chunk
    ///   proof is invalid.
    ///
    /// # Behavior
    /// - This method applies the given chunk using the provided
    ///   `global_chunk_id` and its corresponding proof data (`chunk`).
    /// - Once the chunk is applied successfully, it calculates and returns the
    ///   next set of global chunk IDs required for further synchronization.
    ///
    /// # Notes
    /// - Ensure the `chunk` is correctly encoded and matches the expected proof
    ///   format.
    /// - This function modifies the state of the synchronization session, so it
    ///   must be used carefully to maintain correctness and avoid errors.
    /// - An error after chunk application begins abandons the session. Drop
    ///   it and start a new restore; further application and commit refuse.
    /// - The pinned `self` ensures that the session cannot be moved in memory,
    ///   preserving consistency during the synchronization process.
    pub fn apply_chunk(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        packed_global_chunk_ids: &[u8],
        packed_global_chunks: &[u8],
        version: u16,
        grove_version: &GroveVersion,
    ) -> Result<Vec<Vec<u8>>, Error> {
        if version != CURRENT_STATE_SYNC_VERSION {
            return Err(Error::CorruptedData(format!(
                "Unsupported state sync protocol version {version}; this build speaks version \
                 {CURRENT_STATE_SYNC_VERSION}"
            )));
        }
        if version != self.version {
            return Err(Error::CorruptedData(
                "state sync protocol version does not match the session's version".to_string(),
            ));
        }

        let mut nested_global_chunk_ids: Vec<Vec<u8>> = vec![];
        let mut nested_global_chunks: Vec<Vec<u8>> = vec![];
        if self.app_hash == packed_global_chunk_ids {
            nested_global_chunk_ids = vec![packed_global_chunk_ids.to_vec()];
            nested_global_chunks = unpack_nested_bytes(packed_global_chunks)?;
        } else {
            nested_global_chunk_ids.extend(unpack_nested_bytes(packed_global_chunk_ids)?);
            nested_global_chunks.extend(unpack_nested_bytes(packed_global_chunks)?);
        }

        if nested_global_chunk_ids.len() != nested_global_chunks.len() {
            return Err(Error::InternalError(
                "Packed num of global chunkIDs and chunks are not matching".to_string(),
            ));
        }
        if self.failed {
            return Err(Error::InternalError(
                "state sync session has failed".to_string(),
            ));
        }
        if self.is_empty() {
            return Err(Error::InternalError(
                "GroveDB is not in syncing mode".to_string(),
            ));
        }

        let result = self.apply_decoded_chunks(
            nested_global_chunk_ids,
            nested_global_chunks,
            packed_global_chunks.len() as u64,
            grove_version,
        );
        if result.is_err() {
            // SAFETY: only the plain failure flag changes; the pinned
            // transaction and every restorer remain in place until drop.
            unsafe { self.as_mut().get_unchecked_mut() }.failed = true;
        }
        result
    }

    fn apply_decoded_chunks(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        nested_global_chunk_ids: Vec<Vec<u8>>,
        nested_global_chunks: Vec<Vec<u8>>,
        payload_bytes: u64,
        grove_version: &GroveVersion,
    ) -> Result<Vec<Vec<u8>>, Error> {
        // Payload applied since the last commit. Counted on the wire
        // bytes rather than on the transaction's write batch because
        // RocksDB's only handle on that batch's size copies the whole
        // batch to report it. The two are proportional (the payload *is*
        // the Merk nodes being written), so a wire-byte budget bounds the
        // write set within a constant factor -- which is all a memory
        // budget needs to do.
        *self.as_mut().bytes_since_commit() += payload_bytes;

        let db = self.db;

        let mut next_global_chunk_ids: Vec<Vec<u8>> = vec![];
        let mut received_headers: Vec<(SubtreePrefix, IndexedHeader)> = vec![];

        for (iter_global_chunk_id, iter_packed_chunks) in nested_global_chunk_ids
            .iter()
            .zip(nested_global_chunks.iter())
        {
            // SAFETY: the transaction lives as long as the pinned session and
            // is dropped last. The reference is scoped to this iteration so
            // it is provably dead by the time the drained-boundary block
            // after the loop may replace the transaction in an intermediate
            // commit. This mirrors the pattern used by
            // `add_subtree_sync_info` and `discover_new_subtrees_metadata`.
            let transaction_ref: &'db Transaction<'db, E> = unsafe {
                let tx: &Transaction<'db, E> = &self.as_ref().transaction;
                &*(tx as *const _)
            };
            let mut next_chunk_ids = vec![];

            let (chunk_prefix, _, _, nested_local_chunk_ids) =
                replication::utils::decode_global_chunk_id(
                    iter_global_chunk_id.as_slice(),
                    &self.app_hash,
                )?;

            let it_chunk_ids = if nested_local_chunk_ids.is_empty() {
                vec![vec![]]
            } else {
                nested_local_chunk_ids
            };

            let current_nested_chunk_data = unpack_nested_bytes(iter_packed_chunks.as_slice())?;

            if it_chunk_ids.len() != current_nested_chunk_data.len() {
                return Err(Error::InternalError(
                    "Packed num of chunkIDs and chunks are not matching #2".to_string(),
                ));
            }

            let current_prefixes = self.as_mut().current_prefixes();
            let Some(subtree_state_sync) = current_prefixes.get_mut(&chunk_prefix) else {
                return Err(Error::InternalError(
                    "Unable to process incoming chunk".to_string(),
                ));
            };

            let mut next_local_chunk_ids = vec![];
            for (current_local_chunk_id, current_local_chunks) in
                it_chunk_ids.iter().zip(current_nested_chunk_data.iter())
            {
                let (local_ids, header) = subtree_state_sync.apply_inner_chunk(
                    db,
                    transaction_ref,
                    current_local_chunk_id.as_slice(),
                    current_local_chunks.as_slice(),
                    grove_version,
                )?;
                next_local_chunk_ids.extend(local_ids);
                if let Some(header) = header {
                    received_headers.push((chunk_prefix, header));
                }
            }

            if !next_local_chunk_ids.is_empty() {
                for grouped_ids in next_local_chunk_ids.chunks(CONST_GROUP_PACKING_SIZE) {
                    next_chunk_ids.push(encode_global_chunk_id(
                        chunk_prefix,
                        subtree_state_sync.root_key.clone(),
                        subtree_state_sync.tree_type,
                        grouped_ids.to_vec(),
                    )?);
                }
                next_global_chunk_ids.extend(next_chunk_ids);
            } else if subtree_state_sync.pending_chunks.is_empty() {
                let completed_path = subtree_state_sync.current_path.clone();

                // Subtree is finished. We can save it.
                let is_subtree_empty = subtree_state_sync.num_processed_chunks == 0;
                let mut is_non_merk_subtree = false;
                // Actual root hash of a completed Merk restore, recorded
                // for indexed-group members (the joint verification uses
                // these, never the wire header's claims).
                let mut completed_member_root: Option<CryptoHash> = None;
                if let Some(prefix_data) = current_prefixes.remove(&chunk_prefix) {
                    match prefix_data.restorer {
                        SubtreeRestorer::Merk(restorer) => {
                            if is_subtree_empty {
                                // An empty payload means no chunk ever
                                // reached `process_chunk`, so nothing has
                                // been checked against the commitment the
                                // parent made to this subtree. Check it
                                // here, against the empty tree: the
                                // restorer holds either
                                // `combine_hash(H(element bytes), child
                                // root)` from the parent Merk (ordinary
                                // subtrees) or a bare root hash (indexed
                                // members), and an empty subtree's root is
                                // NULL_HASH.
                                //
                                // Nothing downstream would catch a
                                // byzantine source hollowing out a
                                // populated subtree this way. The restored
                                // Merk's root hash is NULL either way, and
                                // the final GroveDB root hash check cannot
                                // see it: the parent already stores the
                                // source-committed combined child hash and
                                // the root hash is never re-derived from
                                // the child's actual contents.
                                if !restorer.expects_an_empty_tree() {
                                    return Err(Error::CorruptedData(format!(
                                        "state sync source sent an empty payload for a subtree \
                                         the parent commits to as non-empty (prefix {}, path {:?})",
                                        hex::encode(chunk_prefix),
                                        path_to_string(&completed_path),
                                    )));
                                }
                                let merk = restorer.into_merk();
                                let merk_root = merk.root_hash().unwrap();
                                if merk_root != grovedb_merk::tree::hash::NULL_HASH {
                                    return Err(Error::InternalError(
                                        "empty subtree has non-null root hash".to_string(),
                                    ));
                                }
                                completed_member_root = Some(merk_root);
                            } else {
                                // The restore hands a Merk with nodes to
                                // the store, through an immediate handle:
                                // an engine that keeps a record of its
                                // subtrees is told of the element that
                                // hosts the Merk, before the hand-over and
                                // again after it
                                // (`Engine::adopt_restored_subtrees`). A
                                // subtree the restore writes nothing into
                                // is not named to the engine.
                                let hosted_at = self.hosted_at(&chunk_prefix, &completed_path)?;
                                let hosted_at: Vec<&[u8]> =
                                    hosted_at.iter().map(Vec::as_slice).collect();
                                db.db.adopt_restored_subtrees(
                                    hosted_at.as_slice().into(),
                                    transaction_ref,
                                )?;
                                match restorer.finalize_with_grovedb_elements(grove_version) {
                                    Ok(merk) => {
                                        completed_member_root = Some(merk.root_hash().unwrap());
                                        drop(merk);
                                        db.db.adopt_restored_subtrees(
                                            hosted_at.as_slice().into(),
                                            transaction_ref,
                                        )?;
                                    }
                                    Err(err) => {
                                        return Err(Error::InternalError(format!(
                                            "Unable to finalize Merk: {:?}",
                                            err
                                        )));
                                    }
                                }
                            }
                        }
                        SubtreeRestorer::NonMerk(non_merk_restorer) => {
                            // Entry replay finished: recompute the state
                            // root from the replayed payload and verify it
                            // against the parent binding. A byzantine
                            // source that tampered with any wire byte is
                            // rejected here.
                            is_non_merk_subtree = true;
                            non_merk_restorer.finalize(
                                db,
                                transaction_ref,
                                &completed_path,
                                grove_version,
                            )?;
                        }
                        SubtreeRestorer::IndexedPending(_) => {
                            return Err(Error::InternalError(
                                "indexed primary completed before its header page".to_string(),
                            ));
                        }
                    }
                } else {
                    return Err(Error::InternalError(format!(
                        "Prefix {:?} does not exist in current_prefixes",
                        chunk_prefix
                    )));
                }

                // Whether this prefix is an axis secondary must be read
                // BEFORE the group bookkeeping below, which un-registers
                // the group's members once the group resolves.
                let is_indexed_secondary = self.secondary_owner.contains_key(&chunk_prefix);

                self.as_mut().processed_prefixes().insert(chunk_prefix);

                *self.as_mut().num_processed_subtrees_in_batch() += 1;

                if let Some(actual_root_hash) = completed_member_root {
                    self.note_indexed_member_complete(chunk_prefix, actual_root_hash)?;
                }

                // Non-Merk append-only subtrees never contain child
                // subtrees, and their data namespace holds raw payload
                // entries (not Elements) — running element discovery over
                // it would fail. Skip it. Indexed-axis secondaries hold
                // only reference rows and live at a derived prefix with no
                // path, so discovery is skipped for them too.
                let new_subtrees_metadata = if is_non_merk_subtree || is_indexed_secondary {
                    SubtreesMetadata::default()
                } else {
                    self.discover_new_subtrees_metadata(&completed_path, grove_version)?
                };
                for prefix in new_subtrees_metadata.data.keys() {
                    self.as_mut().discovered_prefixes().insert(*prefix);
                }

                if self.discovery_batch_full() {
                    match self.as_mut().pending_discovered_subtrees() {
                        None => {
                            *self.as_mut().pending_discovered_subtrees() =
                                Some(new_subtrees_metadata);
                        }
                        Some(existing_subtrees_metadata) => {
                            existing_subtrees_metadata
                                .data
                                .extend(new_subtrees_metadata.data);
                        }
                    }
                } else {
                    let res = self
                        .prepare_sync_state_sessions(new_subtrees_metadata, grove_version)
                        .map_err(|e| {
                            Error::InternalError(format!("Unable to discover Subtrees: {e}"))
                        })?;
                    next_chunk_ids.extend(res);
                    next_global_chunk_ids.extend(next_chunk_ids);
                }
            }
        }

        // Indexed headers received in this call activate their groups'
        // axis secondaries, through the same discovery pacing as newly
        // discovered subtrees.
        for (primary_prefix, header) in received_headers {
            let secondaries_metadata = self.register_indexed_header(primary_prefix, header)?;
            if self.discovery_batch_full() {
                match self.as_mut().pending_discovered_subtrees() {
                    None => {
                        *self.as_mut().pending_discovered_subtrees() = Some(secondaries_metadata);
                    }
                    Some(existing_subtrees_metadata) => {
                        existing_subtrees_metadata
                            .data
                            .extend(secondaries_metadata.data);
                    }
                }
            } else {
                let res = self
                    .prepare_sync_state_sessions(secondaries_metadata, grove_version)
                    .map_err(|e| {
                        Error::InternalError(format!("Unable to activate indexed secondaries: {e}"))
                    })?;
                next_global_chunk_ids.extend(res);
            }
        }

        if self.current_prefixes.is_empty() && self.pending_discovered_subtrees.is_some() {
            // Batch boundary: everything restored so far stays inside the
            // session transaction (see the atomicity invariant in
            // `commit()`); `subtrees_batch_size` only paces how many
            // subtrees are discovered and in flight at once.
            let new_subtrees_metadata =
                self.as_mut()
                    .pending_discovered_subtrees()
                    .take()
                    .ok_or(Error::CorruptedData(
                        "No pending subtrees available for resume_sync".to_string(),
                    ))?;
            *self.as_mut().num_processed_subtrees_in_batch() = 0;

            // Bounded-memory mode only: `current_prefixes` has just
            // drained and no indexed group is open, so this is the one
            // point in the sync at which the accumulated write set can be
            // handed to RocksDB without dangling a restorer's storage
            // context or splitting a group's joint verification. It must
            // happen before `prepare_sync_state_sessions` below opens the
            // next batch's contexts on the transaction.
            match self.intermediate_commit_decision() {
                IntermediateCommitDecision::Take => self.intermediate_commit()?,
                IntermediateCommitDecision::DeferForOpenIndexedGroup => {
                    *self.as_mut().commits_deferred_for_open_group_mut() += 1;
                }
                IntermediateCommitDecision::NotDue => {}
            }

            let mut next_chunk_ids = vec![];

            let discovered_chunk_ids = self
                .prepare_sync_state_sessions(new_subtrees_metadata, grove_version)
                .map_err(|e| Error::InternalError(format!("Unable to discover Subtrees: {e}")))?;
            next_chunk_ids.extend(discovered_chunk_ids);
            next_global_chunk_ids.extend(next_chunk_ids);
        }

        let mut res: Vec<Vec<u8>> = vec![];
        for grouped_next_global_chunk_ids in next_global_chunk_ids.chunks(CONST_GROUP_PACKING_SIZE)
        {
            res.push(pack_nested_bytes(grouped_next_global_chunk_ids.to_vec())?);
        }

        Ok(res)
    }

    /// Discovers new subtrees at the given path that need to be synchronized.
    ///
    /// # Parameters
    /// - `self`: A pinned mutable reference to the `MultiStateSyncSession`.
    /// - `db`: A reference to the `GroveDb` instance being used for
    ///   synchronization.
    /// - `path_vec`: A vector of byte vectors representing the path where
    ///   subtrees should be discovered.
    /// - `grove_version`: A reference to the `GroveVersion` specifying the
    ///   GroveDB version.
    ///
    /// # Returns
    /// - `Ok(SubtreesMetadata)`: Metadata about the discovered subtrees,
    ///   including information necessary for their synchronization.
    /// - `Err(Error)`: An error if the discovery process fails.
    ///
    /// # Behavior
    /// - This function traverses the specified `path_vec` in the database and
    ///   identifies subtrees that are not yet synchronized.
    /// - Returns metadata about these subtrees, which can be used to initiate
    ///   or manage the synchronization process.
    ///
    /// # Notes
    /// - The `path_vec` should represent a valid path in the GroveDB where
    ///   subtrees are expected to exist.
    /// - Ensure that the GroveDB instance (`db`) and Grove version
    ///   (`grove_version`) are compatible and up-to-date to avoid errors during
    ///   discovery.
    /// - The function modifies the state of the synchronization session, so it
    ///   should be used carefully to maintain session integrity.
    fn discover_new_subtrees_metadata(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        path_vec: &[Vec<u8>],
        grove_version: &GroveVersion,
    ) -> Result<SubtreesMetadata, Error> {
        let transaction_ref: &'db Transaction<'db, E> = unsafe {
            let tx: &Transaction<'db, E> = &self.as_ref().transaction;
            &*(tx as *const _)
        };
        let subtree_path: Vec<&[u8]> = path_vec.iter().map(|vec| vec.as_slice()).collect();
        let path: &[&[u8]] = &subtree_path;
        let merk = self
            .db
            .open_transactional_merk_at_path(path.into(), transaction_ref, None, grove_version)
            .value
            .map_err(|e| Error::CorruptedData(format!("failed to open merk by path-tx:{}", e)))?;
        if merk.is_empty_tree().unwrap() {
            return Ok(SubtreesMetadata::default());
        }
        let mut subtree_elements: BTreeMap<Vec<u8>, Element> = BTreeMap::new();

        let mut raw_iter = Element::iterator(NodeStore::cursor(&merk.storage)).unwrap();
        while let Some((key, value)) = raw_iter.next_element(grove_version).unwrap()? {
            if value.is_any_tree() {
                // Indexed trees are discovered like any subtree; their
                // primaries commit a three-input `combine_hash_three` and
                // carry secondary storage namespaces at
                // `Blake3(prefix ‖ axis_tag)` — see `indexed_sync`.
                // Non-Merk append-only trees (CommitmentTree / MmrTree /
                // BulkAppendTree / DenseAppendOnlyFixedSizeTree /
                // PrivateDocumentStore) are discovered like any subtree;
                // `add_subtree_sync_info` routes them to the entry-replay
                // restore path instead of Merk chunk restore (see issues
                // #785 and #783 / #784).
                subtree_elements.insert(key.to_vec(), value);
            }
        }

        let mut subtrees_metadata = SubtreesMetadata::new();
        for (subtree_key, element) in subtree_elements {
            let (elem_value, elem_value_hash) = merk
                .get_value_and_value_hash(
                    subtree_key.as_slice(),
                    true,
                    None::<&fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>,
                    grove_version,
                )
                .value
                .map_err(|e| {
                    Error::CorruptedData(format!(
                        "failed to get value and hash for subtree key during discovery: {e}"
                    ))
                })?
                .ok_or_else(|| {
                    Error::CorruptedData(
                        "subtree key found in iterator but missing from merk".to_string(),
                    )
                })?;

            let actual_value_hash = value_hash(&elem_value).unwrap();
            let mut new_path = path_vec.to_vec();
            new_path.push(subtree_key);

            let subtree_path: Vec<&[u8]> = new_path.iter().map(|vec| vec.as_slice()).collect();
            let path: &[&[u8]] = &subtree_path;
            let prefix = build_prefix(path.as_ref().into()).unwrap();

            let entry = if element.is_indexed_tree() {
                SubtreeMetadata::IndexedPrimary {
                    path: new_path,
                    actual_value_hash,
                    elem_value_hash,
                    element,
                }
            } else {
                SubtreeMetadata::Ordinary {
                    path: new_path,
                    actual_value_hash,
                    elem_value_hash,
                }
            };
            subtrees_metadata.data.insert(prefix, entry);
        }

        Ok(subtrees_metadata)
    }

    /// The order in which discovered subtrees are put in flight: axis
    /// secondaries of in-flight indexed groups first, then everything
    /// else in its natural [`SubtreePrefix`] order.
    ///
    /// The first tier is load-bearing, and it also reaches back into
    /// `pending_discovered_subtrees` for secondaries parked there,
    /// because a group's secondaries are routinely parked in the same
    /// round its primary's descendants are discovered.
    ///
    /// Without it the order is raw `SubtreePrefix` order — Blake3
    /// digests, unrelated to the tree's shape. An indexed primary's
    /// ordinary descendants then win activation rounds against the
    /// group's secondaries purely by digest, while completing and
    /// discovering yet more descendants that win the next round. The
    /// group stays open the whole time, and an open group *correctly*
    /// refuses every intermediate commit (its joint verification is the
    /// only thing binding it to its parent, and it cannot run until every
    /// member is restored). So the uncommitted write set grows to the
    /// primary's entire descendancy no matter what payload budget the
    /// caller set — the one thing [`RestoreCommitMode::Incremental`]
    /// promises not to do. Resolving open groups first is what keeps
    /// "open" a transient state rather than one the grove's shape can
    /// extend indefinitely.
    ///
    /// Note this does not weaken the group-splitting guarantee: it makes
    /// groups *close sooner*, and the commit guard in
    /// [`Self::intermediate_commit_decision`] is untouched.
    fn activation_order(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        subtrees_metadata: SubtreesMetadata,
    ) -> Vec<(SubtreePrefix, SubtreeMetadata)> {
        fn is_secondary(metadata: &SubtreeMetadata) -> bool {
            matches!(metadata, SubtreeMetadata::IndexedSecondary { .. })
        }

        // Secondaries parked in an earlier round outrank anything
        // discovered since.
        let mut ordered: Vec<(SubtreePrefix, SubtreeMetadata)> = Vec::new();
        let pending_slot = self.as_mut().pending_discovered_subtrees();
        let mut pending_drained = false;
        if let Some(pending) = pending_slot.as_mut() {
            let parked: Vec<SubtreePrefix> = pending
                .data
                .iter()
                .filter(|(_, metadata)| is_secondary(metadata))
                .map(|(prefix, _)| *prefix)
                .collect();
            for prefix in parked {
                if let Some(metadata) = pending.data.remove(&prefix) {
                    ordered.push((prefix, metadata));
                }
            }
            pending_drained = pending.data.is_empty();
        }
        if pending_drained {
            // Never leave an empty-but-present pending batch behind:
            // `is_sync_completed` reads it as "still work to do".
            *pending_slot = None;
        }

        let (secondaries, rest): (Vec<_>, Vec<_>) = subtrees_metadata
            .data
            .into_iter()
            .partition(|(_, metadata)| is_secondary(metadata));
        ordered.extend(secondaries);
        ordered.extend(rest);
        ordered
    }

    /// Prepares a synchronization session for the newly discovered subtrees and
    /// returns the global chunk IDs of those subtrees.
    ///
    /// # Parameters
    /// - `self`: A pinned mutable reference to the `MultiStateSyncSession`.
    /// - `db`: A reference to the `GroveDb` instance used for managing the
    ///   synchronization process.
    /// - `subtrees_metadata`: Metadata about the discovered subtrees that
    ///   require synchronization.
    /// - `grove_version`: A reference to the `GroveVersion` specifying the
    ///   GroveDB version.
    ///
    /// # Returns
    /// - `Ok(Vec<Vec<u8>>)`: A vector of global chunk IDs (each represented as
    ///   a vector of bytes) corresponding to the newly discovered subtrees.
    ///   These IDs can be fetched from sources to continue the synchronization
    ///   process.
    /// - `Err(Error)`: An error if the synchronization session could not be
    ///   prepared or if processing the metadata fails.
    ///
    /// # Behavior
    /// - Initializes the synchronization state for the newly discovered
    ///   subtrees based on the provided metadata.
    /// - Calculates and returns the global chunk IDs of these subtrees,
    ///   enabling further state synchronization.
    ///
    /// # Notes
    /// - Ensure that the `subtrees_metadata` accurately reflects the subtrees
    ///   requiring synchronization.
    /// - This function modifies the state of the synchronization session to
    ///   include the new subtrees.
    /// - Proper handling of the returned global chunk IDs is essential to
    ///   ensure seamless state synchronization.
    fn prepare_sync_state_sessions(
        self: &mut Pin<Box<MultiStateSyncSession<'db, E>>>,
        subtrees_metadata: SubtreesMetadata,
        grove_version: &GroveVersion,
    ) -> Result<Vec<Vec<u8>>, Error> {
        let mut res = vec![];
        // Bounded-memory mode caps how many subtrees may be part-restored
        // at once; the overflow goes back to `pending_discovered_subtrees`
        // and is activated at a later drained boundary. Without this the
        // cap would be advisory only -- a parent's whole fan-out is
        // discovered in one go, and this is the only place it is turned
        // into live restorers.
        let mut free_slots = self.free_in_flight_slots();
        let mut deferred = SubtreesMetadata::new();

        for (prefix, prefix_metadata) in self.activation_order(subtrees_metadata) {
            if self.processed_prefixes.contains(&prefix)
                || self.current_prefixes.contains_key(&prefix)
            {
                continue;
            }
            if let Some(slots) = free_slots.as_mut() {
                if *slots == 0 {
                    deferred.data.insert(prefix, prefix_metadata);
                    continue;
                }
                *slots -= 1;
            }
            let next_chunks_ids = match prefix_metadata {
                SubtreeMetadata::Ordinary {
                    path,
                    actual_value_hash,
                    elem_value_hash,
                } => {
                    let subtree_path: Vec<&[u8]> = path.iter().map(|vec| vec.as_slice()).collect();
                    let path_ref: &[&[u8]] = &subtree_path;

                    self.add_subtree_sync_info(
                        path_ref.into(),
                        elem_value_hash,
                        Some(actual_value_hash),
                        prefix,
                        grove_version,
                    )?
                }
                SubtreeMetadata::IndexedPrimary {
                    path,
                    actual_value_hash,
                    elem_value_hash,
                    element,
                } => self.add_indexed_primary_sync_info(
                    path,
                    elem_value_hash,
                    actual_value_hash,
                    element,
                    prefix,
                    grove_version,
                )?,
                SubtreeMetadata::IndexedSecondary {
                    primary_prefix,
                    axis_tag,
                } => self.add_indexed_secondary_sync_info(
                    prefix,
                    primary_prefix,
                    axis_tag,
                    grove_version,
                )?,
            };

            res.push(next_chunks_ids);
        }

        if !deferred.data.is_empty() {
            match self.as_mut().pending_discovered_subtrees() {
                None => *self.as_mut().pending_discovered_subtrees() = Some(deferred),
                Some(pending) => pending.data.extend(deferred.data),
            }
        }

        Ok(res)
    }
}

/// Metadata for one discovered subtree awaiting synchronization.
///
/// The `actual_value_hash` (`value_hash(element_bytes)`) and
/// `elem_value_hash` (the element value hash the parent Merk committed to)
/// are required to verify the integrity of the newly constructed subtree
/// after synchronization.
pub enum SubtreeMetadata {
    /// An ordinary subtree — including the non-Merk entry-replay family.
    Ordinary {
        /// The path of the subtree in GroveDB.
        path: Vec<Vec<u8>>,
        /// The subtree's actual value hash in the parent.
        actual_value_hash: CryptoHash,
        /// The subtree's element value hash in the parent.
        elem_value_hash: CryptoHash,
    },
    /// An indexed-tree primary. Carries the decoded element so the axis
    /// tags and secondary root keys survive to session setup.
    IndexedPrimary {
        /// The path of the primary subtree in GroveDB.
        path: Vec<Vec<u8>>,
        /// The subtree's actual value hash in the parent.
        actual_value_hash: CryptoHash,
        /// The subtree's (three-input) element value hash in the parent.
        elem_value_hash: CryptoHash,
        /// The decoded indexed-tree element.
        element: Element,
    },
    /// One axis secondary of an indexed group, emitted when the group's
    /// header arrives; everything else needed lives on the registered
    /// group.
    IndexedSecondary {
        /// Prefix of the owning primary.
        primary_prefix: SubtreePrefix,
        /// The axis this secondary indexes.
        axis_tag: u8,
    },
}

/// Struct containing metadata about the current subtrees found in GroveDB.
/// This metadata is used during the state synchronization process to track
/// discovered subtrees and verify their integrity after they are constructed.
pub struct SubtreesMetadata {
    /// Discovered subtrees pending sync, keyed by their `SubtreePrefix`
    /// (the path digest of the subtree, or the derived secondary prefix
    /// for indexed-axis secondaries).
    pub data: BTreeMap<SubtreePrefix, SubtreeMetadata>,
}

impl SubtreesMetadata {
    pub fn new() -> SubtreesMetadata {
        SubtreesMetadata {
            data: BTreeMap::new(),
        }
    }
}

impl Default for SubtreesMetadata {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SubtreesMetadata {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (prefix, metadata) in self.data.iter() {
            match metadata {
                SubtreeMetadata::Ordinary { path, .. } => {
                    writeln!(
                        f,
                        " prefix:{:?} -> path:{:?}",
                        hex::encode(prefix),
                        path_to_string(path),
                    )?;
                }
                SubtreeMetadata::IndexedPrimary { path, .. } => {
                    writeln!(
                        f,
                        " prefix:{:?} -> indexed primary path:{:?}",
                        hex::encode(prefix),
                        path_to_string(path),
                    )?;
                }
                SubtreeMetadata::IndexedSecondary {
                    primary_prefix,
                    axis_tag,
                } => {
                    writeln!(
                        f,
                        " prefix:{:?} -> indexed secondary (axis {axis_tag}) of primary:{:?}",
                        hex::encode(prefix),
                        hex::encode(primary_prefix),
                    )?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtrees_metadata_debug_lists_every_variant() {
        let mut metadata = SubtreesMetadata::new();
        metadata.data.insert(
            [1u8; 32],
            SubtreeMetadata::Ordinary {
                path: vec![b"a".to_vec()],
                actual_value_hash: [0u8; 32],
                elem_value_hash: [0u8; 32],
            },
        );
        metadata.data.insert(
            [2u8; 32],
            SubtreeMetadata::IndexedPrimary {
                path: vec![b"a".to_vec(), b"pcit".to_vec()],
                actual_value_hash: [0u8; 32],
                elem_value_hash: [0u8; 32],
                element: Element::empty_provable_count_indexed_tree(),
            },
        );
        metadata.data.insert(
            [3u8; 32],
            SubtreeMetadata::IndexedSecondary {
                primary_prefix: [2u8; 32],
                axis_tag: 1,
            },
        );
        let rendered = format!("{metadata:?}");
        assert!(rendered.contains(" -> path:"), "{rendered}");
        assert!(rendered.contains("indexed primary path:"), "{rendered}");
        assert!(
            rendered.contains("indexed secondary (axis 1) of primary:"),
            "{rendered}"
        );
        assert_eq!(rendered.lines().count(), 3, "{rendered}");
    }
}
