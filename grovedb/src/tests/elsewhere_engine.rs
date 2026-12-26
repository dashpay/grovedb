//! An engine around another, whose transaction is at another place than
//! the one of the engine inside.
//!
//! A call of `GroveDb` notes the transaction it is handed while its
//! caller's code runs, by the place of that transaction
//! (`propagation::in_flight`). An engine around another hands the engine
//! inside a transaction of that engine's own. Here it is in a box, so the
//! engine inside is asked with a place that no call noted, and refuses
//! nothing from inside a callback. This engine asks nothing itself. So
//! what `GroveDb` refuses from inside a callback on it, `GroveDb` refuses
//! by itself.

use std::path::Path;

use grovedb_costs::{CostContext, CostResult};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    flat::{PendingPrefixDropRecord, PendingPrefixDrops, SubtreePrefix},
    Error as StorageError,
};

use crate::engine::{Engine, SubtreeCursor};

/// The engine `E`, with each of its transactions in a box.
pub(crate) struct Elsewhere<E>(pub(crate) E);

/// The write scope of [`Elsewhere`], which opens none: a scope of the
/// engine inside shows a transaction of that engine, and not a box of
/// one.
pub(crate) enum NoScope {}

impl<E: Engine> PendingPrefixDrops for Elsewhere<E> {
    fn pending_prefix_drop_records(&self) -> Result<Vec<PendingPrefixDropRecord>, StorageError> {
        self.0.pending_prefix_drop_records()
    }

    fn delete_prefix_ranges(&self, prefixes: &[SubtreePrefix]) -> Result<(), StorageError> {
        self.0.delete_prefix_ranges(prefixes)
    }

    fn remove_pending_prefix_drop_record(
        &self,
        primary_prefix: &SubtreePrefix,
    ) -> Result<(), StorageError> {
        self.0.remove_pending_prefix_drop_record(primary_prefix)
    }
}

impl<E: Engine> Engine for Elsewhere<E> {
    type Applied = E::Applied;
    type Batch = E::Batch;
    type ImmediateSubtree<'db> = E::ImmediateSubtree<'db>;
    type Subtree<'db> = E::Subtree<'db>;
    type SubtreeMove<'db> = E::SubtreeMove<'db>;
    type Transaction<'db> = Box<E::Transaction<'db>>;
    type WriteGroup = E::WriteGroup;
    type WriteScope<'db> = NoScope;

    fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        E::open(path).map(Self)
    }

    fn open_checkpoint<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        E::open_checkpoint(path).map(Self)
    }

    fn create_checkpoint<P: AsRef<Path>>(&self, path: P) -> Result<(), StorageError> {
        self.0.create_checkpoint(path)
    }

    fn delete_checkpoint<P: AsRef<Path>>(path: P) -> Result<(), crate::Error> {
        E::delete_checkpoint(path)
    }

    fn flush(&self) -> Result<(), StorageError> {
        self.0.flush()
    }

    fn wipe(&self) -> Result<(), StorageError> {
        self.0.wipe()
    }

    fn start_transaction(&self) -> Self::Transaction<'_> {
        Box::new(self.0.start_transaction())
    }

    fn start_snapshot_read_transaction(&self) -> Self::Transaction<'_> {
        Box::new(self.0.start_snapshot_read_transaction())
    }

    fn start_read_transaction(&self) -> Self::Transaction<'_> {
        Box::new(self.0.start_read_transaction())
    }

    fn commit_transaction(
        &self,
        transaction: Self::Transaction<'_>,
    ) -> CostResult<(), StorageError> {
        self.0.commit_transaction(*transaction)
    }

    fn rollback_transaction(
        &self,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), StorageError> {
        self.0.rollback_transaction(transaction)
    }

    fn set_savepoint(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.0.set_savepoint(transaction)
    }

    fn rollback_to_savepoint(
        &self,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), StorageError> {
        self.0.rollback_to_savepoint(transaction)
    }

    fn begin_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.0.begin_undo_scope(transaction)
    }

    fn finish_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.0.finish_undo_scope(transaction)
    }

    fn rollback_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.0.rollback_undo_scope(transaction)
    }

    fn undo_scope_depth(&self, transaction: &Self::Transaction<'_>) -> usize {
        self.0.undo_scope_depth(transaction)
    }

    fn is_poisoned(&self, transaction: &Self::Transaction<'_>) -> bool {
        self.0.is_poisoned(transaction)
    }

    fn open_write_scope<'a>(
        &'a self,
        _transaction: &'a Self::Transaction<'_>,
    ) -> Result<Self::WriteScope<'a>, StorageError> {
        Err(StorageError::NotSupported(
            "a write scope of an engine whose transactions are in boxes".to_owned(),
        ))
    }

    fn scope_transaction<'s, 'a: 's>(scope: &'s Self::WriteScope<'a>) -> &'s Self::Transaction<'a> {
        match *scope {}
    }

    fn merge_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), StorageError> {
        match scope {}
    }

    fn rollback_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), StorageError> {
        match scope {}
    }

    fn rolls_back_write_scopes(&self) -> bool {
        false
    }

    fn subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.0.subtree(path, batch, transaction)
    }

    fn subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>> {
        self.0.subtree_by_prefix(prefix, batch, transaction)
    }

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
        self.0.subtree_beside(path, prefix, batch, transaction)
    }

    fn immediate_subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.0.immediate_subtree(path, transaction)
    }

    fn immediate_subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>> {
        self.0.immediate_subtree_by_prefix(prefix, transaction)
    }

    fn adopt_restored_subtrees<'b, B>(
        &self,
        path: SubtreePath<'b, B>,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), StorageError>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.0.adopt_restored_subtrees(path, transaction)
    }

    fn settle_batch(
        &self,
        group: &mut Self::WriteGroup,
        batch: Self::Batch,
    ) -> CostResult<(), StorageError> {
        self.0.settle_batch(group, batch)
    }

    fn apply_write_group(
        &self,
        group: Self::WriteGroup,
        transaction: &Self::Transaction<'_>,
    ) -> CostResult<Self::Applied, StorageError> {
        self.0.apply_write_group(group, transaction)
    }

    fn retarget_cursor<'db>(
        cursor: SubtreeCursor<'db, Self>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self> {
        E::retarget_cursor(cursor, prefix)
    }

    fn move_subtree<'a>(
        &'a self,
        from: SubtreePrefix,
        to: SubtreePrefix,
        batch: &'a Self::Batch,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::SubtreeMove<'a>> {
        self.0.move_subtree(from, to, batch, transaction)
    }
}
