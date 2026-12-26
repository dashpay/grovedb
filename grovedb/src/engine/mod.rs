//! The seam between GroveDB and the engine that stores it.
//!
//! [`Engine`] is everything [`GroveDb`](crate::GroveDb) asks of a storage
//! engine: opening a database, transactions, snapshot read transactions,
//! savepoints, write scopes, handles to subtrees, the batch of writes that
//! spans subtrees, checkpoints, flush and wipe. `GroveDb<E>` is generic over
//! it, and `RocksDbEngine` is the engine it uses unless another is named.
//! `RocksDbEngine` is compiled with the `rocksdb_storage` feature, and
//! `LigninEngine` with `lignin_storage`. With the second and without the
//! first, `GroveDb` with no engine named is on LigninDB. With neither it is
//! on `NoEngine`, which is none. With both, `EitherEngine` is compiled: the
//! engine that is one of the two, chosen when the database is opened.
//! `GroveDb` with no engine named is on RocksDB there too, and on
//! `EitherEngine` in a build that sets the cfg
//! `grovedb_default_engine = "either"`. In the unit tests of this crate
//! it is on the engine of the suite in either case.
//!
//! A subtree handle is a [`SubtreeHandle`]: the `NodeStore` a Merk runs on,
//! the `FlatStore` of the subtree's data keyspace, and the handles of its aux
//! and meta keyspaces.
//!
//! The contract is written out in `docs/lignindb/engine.md`.

#[cfg(all(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub mod either;
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
mod entries;
#[cfg(feature = "lignin_storage")]
pub mod lignin;
#[cfg(feature = "rocksdb_storage")]
pub mod rocksdb;
#[cfg(all(test, feature = "rocksdb_storage"))]
mod tests;

use std::path::Path;

#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
use grovedb_costs::{cost_return_on_error, cost_return_on_error_no_add};
use grovedb_costs::{
    storage_cost::key_value_cost::KeyValueStorageCost, CostContext, CostResult, CostsExt,
    OperationCost,
};
use grovedb_merk::store::NodeStore;
use grovedb_path::SubtreePath;
pub use grovedb_storage::error::{CommitError, WriteScopeError};

/// Refuses a call of an engine that writes `transaction`, takes it back
/// or opens a write scope on it, from inside a callback of a call of
/// `GroveDb` on it (`propagation::in_flight`). Each engine asks it in
/// every such call: the application of a group of batches, the adoption
/// of restored subtrees, the two rollbacks and the open of a write scope.
/// A handle writes with no call of the engine, and is not asked.
///
/// LigninDB asks by what its transaction says of itself
/// (`LigninTransaction::not_inside_a_callback`): the view of a write scope
/// is asked by the transaction its scope is of.
#[cfg(feature = "rocksdb_storage")]
pub(crate) fn not_inside_a_callback<T>(transaction: &T) -> Result<(), grovedb_storage::Error> {
    match crate::propagation::callback_runs_on(transaction) {
        true => Err(grovedb_storage::Error::NotSupported(
            crate::propagation::INSIDE_A_CALLBACK.to_owned(),
        )),
        false => Ok(()),
    }
}
/// What the commit of an engine says of a transaction that is not
/// finalized.
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub(crate) const NOT_FINALIZED: &str = "not finalized: a commit was asked of a transaction with a \
                                        write that stopped at a stop point and no finalize since";

/// Refuses the commit of `transaction` while a mark of a stop point stands
/// in it: a write stopped, or a boundary was given, and no finalize has
/// carried it since. The hosts above are behind, and the state the commit
/// would leave is no grove.
///
/// `GroveDb::commit_transaction` asks this itself and says
/// `Error::NotFinalized`. Each engine of this crate asks it at its own
/// commit too, which a caller reaches through `GroveDb::engine`: a commit
/// made past GroveDB's is refused as GroveDB's is. It asks the flag of the
/// process first, as that commit does: in a process in which no mark was
/// put nothing is read. Elsewhere the marks are read, one seek that is
/// charged to nobody.
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub(crate) fn finalized<E: Engine>(
    engine: &E,
    transaction: &E::Transaction<'_>,
) -> Result<(), grovedb_storage::Error> {
    if !crate::propagation::a_mark_was_put() {
        return Ok(());
    }
    let marked =
        crate::propagation::marked_under(engine, &[], transaction).map_err(
            |error| match error {
                crate::Error::StorageError(error) => error,
                other => grovedb_storage::Error::StorageError(other.to_string()),
            },
        )?;
    match marked.is_empty() {
        true => Ok(()),
        false => Err(grovedb_storage::Error::NotSupported(
            NOT_FINALIZED.to_owned(),
        )),
    }
}
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
use grovedb_storage::RawIterator;
use grovedb_storage::{
    flat::{PendingPrefixDrops, SubtreePrefix},
    Error, FlatStore,
};

#[cfg(all(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub use self::either::{EitherEngine, EngineChoice};
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub use self::entries::{look as look_at_entries, EngineKind};
#[cfg(feature = "lignin_storage")]
pub use self::lignin::LigninEngine;
#[cfg(feature = "rocksdb_storage")]
pub use self::rocksdb::RocksDbEngine;

/// What `GroveDb` with no engine named is on where no engine is compiled in.
///
/// It is not an [`Engine`] and has no value, so there is no database of
/// it. `GroveDb<NoEngine>` is the type that has the functions of `GroveDb`
/// that take no database: the proof verifiers and the estimated costs.
///
/// Write `GroveDb`, not `GroveDb<NoEngine>`: this type is gone as soon as
/// any crate of a build turns an engine on, and `GroveDb` is then on that
/// engine.
#[cfg(not(any(feature = "rocksdb_storage", feature = "lignin_storage")))]
pub enum NoEngine {}

/// The engine [`GroveDb`](crate::GroveDb) runs on where none is named.
///
/// It is [`RocksDbEngine`]. In GroveDB's own unit tests it is the engine the
/// suite was built for, so that the tests, which name no engine, run on each
/// engine in turn (`grovedb/test-engines.txt`).
#[cfg(all(
    feature = "rocksdb_storage",
    not(test),
    not(all(grovedb_default_engine = "either", feature = "lignin_storage"))
))]
pub type DefaultEngine = RocksDbEngine;
/// The engine [`GroveDb`](crate::GroveDb) runs on where none is named, in
/// a build that has both engines and sets the cfg
/// `grovedb_default_engine = "either"`: the engine that is chosen when the
/// database is opened.
#[cfg(all(
    grovedb_default_engine = "either",
    feature = "rocksdb_storage",
    feature = "lignin_storage",
    not(test)
))]
pub type DefaultEngine = EitherEngine;
/// The engine the test suite of this build runs on.
#[cfg(all(feature = "rocksdb_storage", test))]
pub type DefaultEngine = crate::tests::SuiteEngine;
/// The engine [`GroveDb`](crate::GroveDb) runs on where none is named, in
/// a build that has the LigninDB engine and not the RocksDB engine.
#[cfg(all(feature = "lignin_storage", not(feature = "rocksdb_storage")))]
pub type DefaultEngine = LigninEngine;

/// The error of a node store call that GroveDB makes itself, where it used to
/// call the storage context: an error of the storage stays
/// [`Error::StorageError`](crate::Error::StorageError), as it was before the
/// call went through the node store.
pub(crate) fn node_store_error(error: grovedb_merk::Error) -> crate::Error {
    match error {
        grovedb_merk::Error::StorageError(error) => crate::Error::StorageError(error),
        error => error.into(),
    }
}

/// The cursor over the nodes of a subtree handle of engine `E`.
pub type SubtreeCursor<'db, E> = <<E as Engine>::Subtree<'db> as NodeStore<'db>>::Cursor;

/// The handle of one subtree inside one transaction.
///
/// It is the [`NodeStore`] a Merk of that subtree runs on, and the
/// [`FlatStore`] of the subtree's data keyspace, which holds either Merk nodes
/// or the records of an append-only tree, never both. Both traits have a
/// `cursor`, so code that holds a handle names the trait it means.
///
/// The aux and meta keyspaces of the subtree are handles of their own.
pub trait SubtreeHandle<'db>: NodeStore<'db> + FlatStore {
    /// The aux keyspace of the subtree.
    type Aux<'a>: FlatStore
    where
        Self: 'a;

    /// The meta keyspace of the subtree.
    type Meta<'a>: FlatStore
    where
        Self: 'a;

    /// The handle of the subtree's aux keyspace, in the same transaction and
    /// write mode as this handle.
    fn aux(&self) -> Self::Aux<'_>;

    /// The handle of the subtree's meta keyspace, in the same transaction and
    /// write mode as this handle.
    fn meta(&self) -> Self::Meta<'_>;
}

/// The writes of one GroveDB operation, staged across subtrees by the
/// deferred handles opened with it, until [`Engine::apply_batch`] applies them
/// to the transaction together.
///
/// A batch keeps one outcome per key. Inside one operation a put wins over a
/// delete of the same key. Across the boundary [`Self::next_operation`] marks,
/// the later operation wins.
pub trait EngineBatch: Default {
    /// Marks the boundary between two operations that share this batch.
    fn next_operation(&self);

    /// Moves everything staged so far into a new batch and leaves this one
    /// empty, still open for the handles that write into it.
    fn take_pending(&self) -> Self;

    /// Merges `other` into this batch as a later operation: each of its
    /// outcomes replaces what this batch holds for the same key.
    fn merge_overwriting(&self, other: Self);
}

/// Batches whose cost is settled and which wait to be applied to their
/// transaction together, in the order they were settled.
///
/// It is what a partial batch needs: GroveDB settles what is staged so far,
/// reports its cost to the caller, goes on staging, and applies everything at
/// the end.
pub trait WriteGroup: Default {
    /// What the settled batches cost once they are applied. It is not
    /// charged when the group is dropped unapplied.
    fn pending_cost(&self) -> &OperationCost;
}

/// The records of one subtree on their way to another prefix, one record at
/// a time ([`Engine::move_subtree`]).
pub trait SubtreeMove {
    /// Moves the next record of the subtree, or returns `None` when none is
    /// left.
    ///
    /// The record is shown to `inspect` first, as its key and its bytes. If
    /// `inspect` fails, the record stays and the error is returned. `bill`
    /// gives what the record is charged where it lands. What `inspect`
    /// returned is handed back.
    fn move_next<T>(
        &mut self,
        inspect: impl FnOnce(&[u8], &[u8]) -> Result<T, crate::Error>,
        bill: impl FnOnce(&[u8], &[u8]) -> KeyValueStorageCost,
    ) -> CostResult<Option<T>, crate::Error>;
}

/// Moves the record `cursor` is at, if any, and steps past it: shows it to
/// `inspect`, hands it to `land` and then to `clear`, and returns what
/// `inspect` found. `None` once the records run out. Fails rather than end
/// early when the cursor stopped on an error, which `valid` reports like the
/// end of its records: a move must not leave a partial copy behind.
///
/// It is the step of [`SubtreeMove::move_next`] on every engine whose
/// subtrees are walked by a cursor: what differs is what landing and
/// clearing a record are.
#[cfg(any(feature = "rocksdb_storage", feature = "lignin_storage"))]
pub(crate) fn move_record<I: RawIterator, T>(
    cursor: &mut I,
    inspect: impl FnOnce(&[u8], &[u8]) -> Result<T, crate::Error>,
    land: impl FnOnce(&[u8], &[u8]) -> CostResult<(), crate::Error>,
    clear: impl FnOnce(&[u8]) -> CostResult<(), crate::Error>,
) -> CostResult<Option<T>, crate::Error> {
    let mut cost = OperationCost::default();
    if !cursor.valid().unwrap_add_cost(&mut cost) {
        cost_return_on_error_no_add!(cost, cursor.status().map_err(crate::Error::StorageError));
        return Ok(None).wrap_with_cost(cost);
    }
    let (Some(key), Some(value)) = (
        cursor.key().unwrap_add_cost(&mut cost),
        cursor.value().unwrap_add_cost(&mut cost),
    ) else {
        return Err(crate::Error::CorruptedData(
            "a raw iterator at a record returned no key or value".to_owned(),
        ))
        .wrap_with_cost(cost);
    };
    let found = cost_return_on_error_no_add!(cost, inspect(key, value));
    cost_return_on_error!(&mut cost, land(key, value));
    cost_return_on_error!(&mut cost, clear(key));
    cursor.next().unwrap_add_cost(&mut cost);
    Ok(Some(found)).wrap_with_cost(cost)
}

/// A storage engine underneath GroveDB.
///
/// # Transactions
///
/// A write transaction reads its own writes, and for everything else the
/// latest committed state at the moment of the read. A snapshot read
/// transaction reads the state that was committed when it started, and
/// refuses every write and its commit with
/// [`Error::SnapshotReadOnlyTransaction`]. One write transaction commits at a
/// time. A commit that loses to another commit fails with an error for which
/// [`Error::is_commit_conflict`] holds, and [`Error::commit_error`] names the
/// other outcomes an engine can report.
///
/// # Handles
///
/// A subtree handle lives inside one transaction, in one of two write modes.
/// A deferred handle stages its writes in the batch it was opened with, and
/// neither it nor any other handle reads them until that batch is applied. A
/// deferred handle opened with no batch is read-only. An immediate handle
/// writes to the transaction at once and reads its own writes.
///
/// # Threads
///
/// An engine is shared between threads. A transaction, a batch and a handle
/// are not required to be `Send`: one thread at a time writes through a
/// transaction. Parallel writers each write through their own
/// [write scope](Self::WriteScope), and code that sends a scope to another
/// thread asks for `Send` there.
pub trait Engine: PendingPrefixDrops + Sized + Send + Sync + 'static {
    /// A transaction: a write transaction, or a snapshot read transaction.
    type Transaction<'db>
    where
        Self: 'db;

    /// The batch that stages the writes of one operation across subtrees.
    type Batch: EngineBatch;

    /// Settled batches that wait to be applied together.
    type WriteGroup: WriteGroup;

    /// What the application of a batch reports back. An engine that places
    /// nodes when a batch is applied reports their locations here, for the
    /// Merks that stay open.
    type Applied;

    /// A deferred handle of a subtree.
    type Subtree<'db>: SubtreeHandle<'db>
    where
        Self: 'db;

    /// An immediate handle of a subtree.
    type ImmediateSubtree<'db>: SubtreeHandle<'db>
    where
        Self: 'db;

    /// A subtree on its way to another prefix.
    type SubtreeMove<'db>: SubtreeMove
    where
        Self: 'db;

    /// One writer's part of a write transaction.
    type WriteScope<'db>
    where
        Self: 'db;

    /// Opens the database at `path`, and creates it if there is none.
    fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error>;

    /// Opens a checkpoint that [`Self::create_checkpoint`] made at `path`.
    fn open_checkpoint<P: AsRef<Path>>(path: P) -> Result<Self, Error>;

    /// Captures the committed state in a new directory at `path`. An
    /// existing `path` is refused and left as it is.
    fn create_checkpoint<P: AsRef<Path>>(&self, path: P) -> Result<(), Error>;

    /// Removes the checkpoint at `path`, which no handle has open.
    ///
    /// Provided as what `GroveDb::delete_checkpoint` did before the call
    /// was in the seam: the checkpoint is opened, which says that it is
    /// one of this engine, closed, and its directory is removed with
    /// everything in it. Where the open fails, this call removes nothing;
    /// what a failed open leaves is [`Self::open_checkpoint`]'s. An engine
    /// whose checkpoints are removed in a way of their own overrides it.
    ///
    /// It returns the error of `GroveDb`, as [`SubtreeMove::move_next`]
    /// does, so that the provided removal fails with the errors it had.
    fn delete_checkpoint<P: AsRef<Path>>(path: P) -> Result<(), crate::Error> {
        let path = path.as_ref();
        drop(Self::open_checkpoint(path)?);
        std::fs::remove_dir_all(path)
            .map_err(|e| crate::Error::CorruptedData(format!("failed to delete checkpoint: {}", e)))
    }

    /// Makes every commit made so far durable.
    fn flush(&self) -> Result<(), Error>;

    /// Removes every record of every keyspace of every subtree. It takes no
    /// transaction and is not charged.
    fn wipe(&self) -> Result<(), Error>;

    /// Starts a write transaction.
    fn start_transaction(&self) -> Self::Transaction<'_>;

    /// Starts a snapshot read transaction, pinned to the state committed at
    /// this moment.
    fn start_snapshot_read_transaction(&self) -> Self::Transaction<'_>;

    /// Starts the transaction of one read that was given none. Nothing is
    /// written through it and it is not committed. An engine may pin it to
    /// the state committed at this moment, so that the read sees one state.
    fn start_read_transaction(&self) -> Self::Transaction<'_>;

    /// Commits `transaction` and ends it, whether the commit succeeds or
    /// not.
    fn commit_transaction(&self, transaction: Self::Transaction<'_>) -> CostResult<(), Error>;

    /// Discards the writes of `transaction`, which stays usable.
    fn rollback_transaction(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// Sets a savepoint on `transaction`. Savepoints form a stack. It fails
    /// with [`WriteScopeError::ScopesOpen`] while a write scope of the
    /// transaction is open, and so does [`Self::rollback_to_savepoint`].
    ///
    /// Inside an undo scope ([`Self::begin_undo_scope`]) it sets no
    /// savepoint, poisons the transaction and answers `Ok`: the storage of
    /// the RocksDB engine has no answer for that call, and every engine
    /// answers as it does. [`Self::is_poisoned`] tells.
    fn set_savepoint(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// Undoes every write `transaction` made since its newest savepoint and
    /// removes that savepoint. It is refused while an undo scope of the
    /// transaction is open, and no savepoint is removed then.
    fn rollback_to_savepoint(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// Opens an undo scope on `transaction`: a group of writes that
    /// [`Self::finish_undo_scope`] keeps and [`Self::rollback_undo_scope`]
    /// takes out. Scopes nest, and a close acts on the innermost one.
    ///
    /// These five calls are the methods of the same names that the
    /// transaction of each engine has itself, which is where a caller that
    /// names its engine reaches them. They are in the seam for code that
    /// is generic over the engine. The rules are in
    /// `docs/lignindb/engine.md`, "Undo scopes".
    ///
    /// A snapshot read transaction opens none
    /// ([`Error::SnapshotReadOnlyTransaction`]), and neither does a
    /// transaction that is poisoned. A savepoint may be set before a scope
    /// is opened and rolled back to after the scope is closed. Setting one
    /// inside a scope poisons the transaction
    /// ([`Self::set_savepoint`] answers `Ok` and sets none).
    fn begin_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// Closes the innermost undo scope of `transaction` and keeps its
    /// writes, which then belong to the scope around it, or to none. With
    /// no scope open it fails and does not poison the transaction.
    fn finish_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// Closes the innermost undo scope of `transaction` and undoes every
    /// write made since it was opened. Whatever was read through the
    /// transaction before must be read again. With no scope open it fails
    /// and does not poison the transaction.
    ///
    /// Through the seam it is refused from inside a callback of a call of
    /// `GroveDb` on the transaction, as [`Self::rollback_to_savepoint`] is.
    fn rollback_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), Error>;

    /// How many undo scopes of `transaction` are open. A commit with one
    /// open is refused, and the transaction is over.
    fn undo_scope_depth(&self, transaction: &Self::Transaction<'_>) -> usize;

    /// Whether `transaction` is poisoned: it is read and no more, its
    /// commit is refused, and only [`Self::rollback_transaction`] makes it
    /// usable again.
    fn is_poisoned(&self, transaction: &Self::Transaction<'_>) -> bool;

    /// Opens a write scope on `transaction`: the part of it one thread
    /// writes. Scopes that are open together write different subtrees. A
    /// scope that needs what another open scope holds fails with
    /// [`WriteScopeError::Overlap`]; it never waits.
    ///
    /// A scope ends with [`Self::merge_write_scope`] or
    /// [`Self::rollback_write_scope`]. One that is dropped is rolled back,
    /// unless the engine cannot roll a scope back: then its writes stay in
    /// the transaction, as after a refused [`Self::rollback_write_scope`].
    fn open_write_scope<'a>(
        &'a self,
        transaction: &'a Self::Transaction<'_>,
    ) -> Result<Self::WriteScope<'a>, Error>;

    /// The transaction as `scope` sees it: its own writes, then the writes
    /// already merged into the transaction, then the committed state.
    /// Whatever takes a transaction takes this view, and then reads and
    /// writes through the scope.
    fn scope_transaction<'s, 'a: 's>(scope: &'s Self::WriteScope<'a>) -> &'s Self::Transaction<'a>;

    /// Ends `scope` and makes its writes the transaction's.
    fn merge_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), Error>;

    /// Ends `scope` and removes its writes from the transaction, which is
    /// then as if the scope had never been opened. An engine that cannot do
    /// this fails with [`WriteScopeError::RollbackUnsupported`], ends the
    /// scope and leaves its writes in the transaction. On such an engine the
    /// savepoint a caller set before it opened the scope is what undoes
    /// them.
    fn rollback_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), Error>;

    /// Whether [`Self::rollback_write_scope`] removes the writes of a scope
    /// from its transaction. Where it does not, that call fails with
    /// [`WriteScopeError::RollbackUnsupported`] and the writes stay.
    ///
    /// A call of `GroveDb` that undoes a part of what it wrote by a scope
    /// of its own opens that scope only on an engine that answers `true`,
    /// and no scope on one that answers `false`. The trait provides no
    /// answer: an engine that wraps another gives the answer of the engine
    /// it wraps.
    fn rolls_back_write_scopes(&self) -> bool;

    /// A deferred handle of the subtree at `path`.
    fn subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>
    where
        B: AsRef<[u8]> + 'b;

    /// A deferred handle of the subtree with the given prefix.
    fn subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>;

    /// A deferred handle of the subtree `prefix`, which the element at
    /// `path` hosts beside the subtree of its own path: a secondary Merk
    /// of an indexed tree. It is the handle of `prefix`
    /// ([`Self::subtree_by_prefix`]), at the same cost, opened by a caller
    /// that says whose subtree it is: an engine that keeps the subtrees of
    /// one element together is told the element here.
    fn subtree_beside<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        let _ = path;
        self.subtree_by_prefix(prefix, batch, transaction)
    }

    /// [`Self::subtree_by_prefix`], from a caller that knows where the
    /// subtree hangs: `prefix` is the prefix of `path`, or the prefix of
    /// a subtree that the element at `path` hosts beside the one of its
    /// own path, which is derived from that one. It is the same handle
    /// at the same cost, and nothing is said of what is written through
    /// it. An engine that finds a subtree from the element which hosts
    /// it is told that element here: the one under the last segment of
    /// `path`, in the subtree of the segments before, and none for the
    /// empty path. An engine that finds a subtree by its prefix ignores
    /// the path, which is what the trait provides.
    ///
    /// GroveDB derives a prefix from a path, and calls this wherever it
    /// still has the path. [`Self::subtree_by_prefix`] is left to the
    /// callers that have none: the source of a state sync, which is asked
    /// for a subtree by the prefix in a request, and the keyspace of the
    /// pending-drop records, which no element hosts.
    fn subtree_by_prefix_under<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        let _ = path;
        self.subtree_by_prefix(prefix, batch, transaction)
    }

    /// An immediate handle of the subtree at `path`.
    fn immediate_subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>>
    where
        B: AsRef<[u8]> + 'b;

    /// An immediate handle of the subtree with the given prefix.
    fn immediate_subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>>;

    /// [`Self::immediate_subtree_by_prefix`], from a caller that knows
    /// where the subtree hangs, as [`Self::subtree_by_prefix_under`] is
    /// of [`Self::subtree_by_prefix`]: the same handle, and a path that
    /// an engine which finds a subtree by its prefix ignores.
    fn immediate_subtree_by_prefix_under<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        let _ = path;
        self.immediate_subtree_by_prefix(prefix, transaction)
    }

    /// Brings what the engine keeps of the subtrees that the element at
    /// `path` hosts in step with that element as `transaction` holds it,
    /// for a restore that writes those subtrees through immediate handles
    /// (state sync). A session calls it before it replays a page of flat
    /// records that holds a record into such a subtree, and before and
    /// after it finishes the restore of a Merk that has nodes, which is
    /// where a store that is handed a Merk whole is first written.
    ///
    /// The element is the one under the last segment of `path`, in the
    /// subtree of the segments before; the empty path has none, and the
    /// call does nothing for it. An engine for which a subtree is its
    /// prefix keeps nothing of a subtree beside its records and does
    /// nothing, which is what the trait provides. On every engine the call
    /// is charged nothing and changes no record that a read shows: no
    /// value, no hash and no root.
    fn adopt_restored_subtrees<'b, B>(
        &self,
        path: SubtreePath<'b, B>,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), Error>
    where
        B: AsRef<[u8]> + 'b,
    {
        let _ = (path, transaction);
        Ok(())
    }

    /// Settles `batch`: works out what its writes cost and adds them to
    /// `group`, after everything the group already holds. Nothing is applied
    /// yet. The cost returned is charged whether or not the group is ever
    /// applied.
    fn settle_batch(
        &self,
        group: &mut Self::WriteGroup,
        batch: Self::Batch,
    ) -> CostResult<(), Error>;

    /// Applies `group` to `transaction`: every write of its batches becomes
    /// visible to every handle of the transaction at once, or none does. The
    /// group's pending cost is charged if the application succeeds.
    fn apply_write_group(
        &self,
        group: Self::WriteGroup,
        transaction: &Self::Transaction<'_>,
    ) -> CostResult<Self::Applied, Error>;

    /// Settles `batch` and applies it to `transaction` in one step.
    fn apply_batch(
        &self,
        batch: Self::Batch,
        transaction: &Self::Transaction<'_>,
    ) -> CostResult<Self::Applied, Error> {
        let mut cost = OperationCost::default();
        let mut group = Self::WriteGroup::default();
        match self
            .settle_batch(&mut group, batch)
            .unwrap_add_cost(&mut cost)
        {
            Ok(()) => self.apply_write_group(group, transaction).add_cost(cost),
            Err(e) => Err(e).wrap_with_cost(cost),
        }
    }

    /// Points `cursor` at the subtree with the given prefix. It keeps the
    /// state it has read from since it was opened, so one cursor can read
    /// several subtrees in one state.
    fn retarget_cursor<'db>(
        cursor: SubtreeCursor<'db, Self>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self>;

    /// [`Self::retarget_cursor`], from a caller that knows where the
    /// subtree hangs, as [`Self::subtree_by_prefix_under`] is of
    /// [`Self::subtree_by_prefix`]: the cursor is pointed at the subtree
    /// `prefix`, which is the one of `path` or one that the element at
    /// `path` hosts beside it. An engine that finds a subtree by its
    /// prefix ignores the path, which is what the trait provides.
    fn retarget_cursor_under<'db, 'b, B>(
        cursor: SubtreeCursor<'db, Self>,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self>
    where
        B: AsRef<[u8]> + 'b,
    {
        let _ = path;
        Self::retarget_cursor(cursor, prefix)
    }

    /// Starts to move every record of the data keyspace of the subtree at
    /// `from` to the subtree at `to`, staged in `batch`. The move is made by
    /// calling [`SubtreeMove::move_next`] until it returns `None`.
    fn move_subtree<'a>(
        &'a self,
        from: SubtreePrefix,
        to: SubtreePrefix,
        batch: &'a Self::Batch,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::SubtreeMove<'a>>;

    /// The element under `key` of the subtree at `path`, as it is stored
    /// and with no reference followed, where the engine reads it itself:
    /// the answer and the cost of
    /// `GroveDb::get_raw_on_transaction_caching_optional`, or `None` for
    /// a read that the engine leaves to that function's own way through
    /// Merk. An engine that answers no read itself says `None` for every
    /// one, which is what this says.
    fn read_element<B: AsRef<[u8]>>(
        &self,
        _path: &SubtreePath<'_, B>,
        _key: &[u8],
        _allow_cache: bool,
        _transaction: &Self::Transaction<'_>,
        _grove_version: &grovedb_version::version::GroveVersion,
    ) -> Option<CostResult<crate::Element, crate::Error>> {
        None
    }

    /// As [`Self::read_element`], for a read that answers `None` where
    /// the key holds no element or the path leads to no subtree:
    /// `GroveDb::get_raw_optional_on_transaction_caching_optional`.
    fn read_optional_element<B: AsRef<[u8]>>(
        &self,
        _path: &SubtreePath<'_, B>,
        _key: &[u8],
        _allow_cache: bool,
        _transaction: &Self::Transaction<'_>,
        _grove_version: &grovedb_version::version::GroveVersion,
    ) -> Option<CostResult<Option<crate::Element>, crate::Error>> {
        None
    }

    /// The rows of the query `sized_query` at `path`, where the engine
    /// reads them itself: the answer and the cost of
    /// `get_path_query_internal` for that path and query, which are the
    /// rows, how many were skipped for the offset, and how much of the
    /// limits was used, in all and as rows. `None` for a query that the
    /// engine leaves to that function's own way through Merk, which is
    /// what this says for every query.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn read_query(
        &self,
        _path: &[&[u8]],
        _sized_query: &crate::SizedQuery,
        _inherited_instance_limit: Option<u16>,
        _query_options: crate::element::query_options::QueryOptions,
        _result_type: crate::query_result_type::QueryResultType,
        _transaction: &Self::Transaction<'_>,
        _grove_version: &grovedb_version::version::GroveVersion,
    ) -> Option<
        CostResult<(crate::query_result_type::QueryResultElements, u16, u16, u16), crate::Error>,
    > {
        None
    }

    /// The proof of `path_query` in `transaction`, the snapshot that the
    /// proof is made in, where the engine makes it itself: the proof and
    /// the cost of `GroveDb::prove_subqueries` for the root layer of the
    /// query, or of `GroveDb::prove_subqueries_v1` where the grove version
    /// makes a proof of version 1. `follow` leads a reference to its
    /// element by the reference's absolute path, as that function follows
    /// one. `None` for a proof that the engine leaves to the function's
    /// own way through Merk, which is what this says for every proof.
    fn read_proof(
        &self,
        _path_query: &crate::PathQuery,
        _prove_options: &crate::operations::proof::ProveOptions,
        _follow: &dyn Fn(&[Vec<u8>]) -> CostResult<crate::Element, crate::Error>,
        _transaction: &Self::Transaction<'_>,
        _grove_version: &grovedb_version::version::GroveVersion,
    ) -> Option<CostResult<crate::operations::proof::GroveDBProof, crate::Error>> {
        None
    }

    /// What the engine keeps for the reads of one loop of `GroveDb` over
    /// the rows of a query. The loop follows the reference of each row in
    /// `transaction`, the one view of its operation. It asks this when it
    /// comes to the first reference it follows, and then asks the reads
    /// of what is kept ([`KeptView::reads`]) for each element where it
    /// would ask [`Self::read_element`]. It drops what is kept when it
    /// ends. `None` for a loop whose reads the engine answers one by one
    /// or not at all, which is what this says for every loop.
    fn kept_view<'a>(
        &'a self,
        _transaction: &'a Self::Transaction<'_>,
    ) -> Option<Box<dyn KeptView + 'a>> {
        None
    }
}

/// What an engine keeps for the reads of one loop of `GroveDb`
/// ([`Engine::kept_view`]).
pub trait KeptView {
    /// The reads of the loop, on `grove_version`.
    fn reads<'v>(
        &'v self,
        grove_version: &'v grovedb_version::version::GroveVersion,
    ) -> Box<dyn KeptReads + 'v>;
}

/// The reads of elements of one loop of `GroveDb`, one after another in
/// one view ([`KeptView::reads`]).
pub trait KeptReads {
    /// What [`Engine::read_element`] answers for the element under `key`
    /// of the subtree at `path`, a path by its segments from the root:
    /// the same element or error with the same cost, or `None` for a
    /// read that is left to Merk.
    fn read_element(
        &mut self,
        path: &[Vec<u8>],
        key: &[u8],
        allow_cache: bool,
    ) -> Option<CostResult<crate::Element, crate::Error>>;
}
