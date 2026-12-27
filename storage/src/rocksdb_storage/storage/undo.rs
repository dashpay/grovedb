//! Transaction-local compensating writes. Requires the storage single-writer
//! contract: a concurrent commit between capture and mutation could be lost.

use std::{collections::HashMap, hash::BuildHasher};

use indexmap::{
    map::{raw_entry_v1::RawEntryMut, RawEntryApiV1},
    IndexMap,
};
use integer_encoding::VarInt;
use rocksdb::{ColumnFamily, ReadOptions, WriteBatchIteratorCf, WriteBatchWithTransaction};

use super::{
    cf_aux, cf_default, cf_meta, cf_roots, Db, Record, RocksDbStorage, Tx, DEFAULT_FAMILY,
};
use crate::error::Error::{self, StorageError};

type Journal = IndexMap<(usize, Vec<u8>), Option<Vec<u8>>>;

// Direct-mapped hints bound the extra memory spent on read-only keys.
// The hash selects a candidate, never the identity of a key.
const READ_SLOTS: usize = 256;
const MAX_SAMPLE_BYTES: usize = 2048;
const MAX_WRITTEN_BYTES: usize = 16 * 1024 * 1024;
// What an entry takes besides its bytes: its slot, with room for the slots a
// growing map keeps free, and the bookkeeping of two allocations.
const WRITTEN_ENTRY_OVERHEAD: usize = 3 * size_of::<(Vec<u8>, Option<Vec<u8>>)>();

#[derive(Clone)]
struct Sample {
    key: Vec<u8>,
    value: Option<Vec<u8>>,
}

struct Scope {
    images: Journal,
    reads: Vec<Option<Sample>>,
    options: ReadOptions,
}

impl Scope {
    fn new() -> Self {
        Self {
            images: Journal::with_capacity(48),
            reads: vec![None; READ_SLOTS],
            options: ReadOptions::default(),
        }
    }

    fn hash(&self, slot: usize, key: &[u8]) -> u64 {
        // Slice and Vec hash identically, including for an empty key.
        self.images.hasher().hash_one((slot, key))
    }
}

/// The transaction's own pending default-family values. A pending write hides
/// the committed value whoever commits meanwhile, so an entry stays exact
/// until this transaction writes the key again or rewinds. A key that is not
/// here may still be pending.
#[derive(Default)]
struct Written {
    values: HashMap<Vec<u8>, Option<Vec<u8>>>,
    bytes: usize,
}

impl Written {
    fn size(key: &[u8], value: Option<&[u8]>) -> usize {
        WRITTEN_ENTRY_OVERHEAD + key.len() + value.map_or(0, <[u8]>::len)
    }

    /// [`Written::set`] that copies only what is retained.
    fn set_copied(&mut self, key: &[u8], value: Option<&[u8]>) {
        if Self::size(key, value) > WRITTEN_ENTRY_OVERHEAD + MAX_SAMPLE_BYTES {
            self.forget(key);
        } else {
            self.set(key.to_vec(), value.map(<[u8]>::to_vec));
        }
    }

    fn forget(&mut self, key: &[u8]) {
        if let Some(old) = self.values.remove(key) {
            self.bytes -= Self::size(key, old.as_deref());
        }
    }

    fn set(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) {
        let size = Self::size(&key, value.as_deref());
        if size > WRITTEN_ENTRY_OVERHEAD + MAX_SAMPLE_BYTES {
            self.forget(&key);
            return;
        }
        let replaced = self
            .values
            .get(&key)
            .map_or(0, |old| Self::size(&key, old.as_deref()));
        if self.bytes - replaced + size > MAX_WRITTEN_BYTES {
            *self = Self::default();
        }
        self.bytes += size;
        if let Some(old) = self.values.get_mut(&key) {
            self.bytes -= Self::size(&key, old.as_deref());
            *old = value;
        } else {
            self.values.insert(key, value);
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    scopes: Vec<Scope>,
    // Present once the transaction has opened a scope.
    written: Option<Written>,
    poisoned: bool,
    #[cfg(test)]
    fail_on_key: Option<Vec<u8>>,
}

impl State {
    fn check(&self) -> Result<(), Error> {
        if self.poisoned {
            return Err(StorageError(
                "transaction poisoned, roll back the entire transaction or discard it".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn allow_savepoint(&mut self) -> bool {
        // A native rewind inside a scope could resurrect compensated writes.
        self.poisoned |= !self.scopes.is_empty();
        !self.poisoned
    }

    pub(super) fn require_closed(&self) -> Result<(), Error> {
        self.check()?;
        if !self.scopes.is_empty() {
            return Err(StorageError("undo scope still open".into()));
        }
        Ok(())
    }

    pub(super) fn forget_written(&mut self) {
        if let Some(written) = &mut self.written {
            *written = Written::default();
        }
    }

    fn pop(&mut self) -> Result<Scope, Error> {
        self.check()?;
        self.scopes
            .pop()
            .ok_or_else(|| StorageError("no undo scope".into()))
    }
}

pub(super) fn families(db: &Db) -> [&ColumnFamily; 4] {
    [cf_default(db), cf_aux(db), cf_roots(db), cf_meta(db)]
}

impl RocksDbStorage {
    // rust-rocksdb exposes IDs through batch iteration but not CF handles.
    // Probe on the first scoped batch only. CF creation order may vary.
    fn undo_cf_ids(&self) -> Result<[u32; 4], Error> {
        if let Some(ids) = self.cf_ids.get() {
            return Ok(*ids);
        }
        let mut probe = WriteBatchWithTransaction::default();
        for cf in families(&self.db) {
            probe.delete_cf(cf, b"probe");
        }
        let mut ids = Vec::with_capacity(4);
        visit(&probe, |id, _, _| {
            ids.push(id);
            Ok(())
        })?;
        let ids = ids
            .try_into()
            .map_err(|_| StorageError("missing column family".into()))?;
        Ok(*self.cf_ids.get_or_init(|| ids))
    }
}

// The binding discards Iterate's status and exposes only put/delete/merge.
// The callback count catches skipped range and single deletes, but log data
// is absent from both the callbacks and RocksDB's operation count.
// Account for every serialized byte too: sequence + count, then one tag,
// optional non-default CF varint and length-prefixed key/value per record.
fn visit(
    batch: &WriteBatchWithTransaction<true>,
    callback: impl FnMut(u32, &[u8], Option<&[u8]>) -> Result<(), Error>,
) -> Result<(), Error> {
    struct Visitor<F> {
        callback: F,
        status: Result<(), Error>,
        count: usize,
        bytes: usize,
    }
    impl<F: FnMut(u32, &[u8], Option<&[u8]>) -> Result<(), Error>> Visitor<F> {
        fn record(&mut self, id: u32, key: &[u8], value: Option<&[u8]>) {
            self.count += 1;
            self.bytes += 1 + key.len().required_space() + key.len();
            if id != 0 {
                self.bytes += id.required_space();
            }
            if self.status.is_ok() {
                self.status = (self.callback)(id, key, value);
            }
        }
    }
    impl<F: FnMut(u32, &[u8], Option<&[u8]>) -> Result<(), Error>> WriteBatchIteratorCf for Visitor<F> {
        fn delete_cf(&mut self, id: u32, key: &[u8]) {
            self.record(id, key, None);
        }
        fn put_cf(&mut self, id: u32, key: &[u8], value: &[u8]) {
            self.bytes += value.len().required_space() + value.len();
            self.record(id, key, Some(value));
        }
        fn merge_cf(&mut self, _: u32, _: &[u8], _: &[u8]) {
            self.status = Err(StorageError("undo does not support merges".into()));
        }
    }
    const HEADER_BYTES: usize = size_of::<u64>() + size_of::<u32>();
    if batch.size_in_bytes() < HEADER_BYTES {
        return Err(StorageError("truncated undo batch header".into()));
    }
    let mut visitor = Visitor {
        callback,
        status: Ok(()),
        count: 0,
        bytes: HEADER_BYTES,
    };
    batch.iterate_cf(&mut visitor);
    visitor.status?;
    if visitor.count != batch.len() || visitor.bytes != batch.size_in_bytes() {
        return Err(StorageError("unsupported record in undo batch".into()));
    }
    Ok(())
}

impl Tx<'_> {
    /// Whether a failed undo replay or a native savepoint pushed inside an
    /// undo scope has made the transaction unsafe to reuse. If true, discard
    /// the transaction or perform a full [`Tx::rollback`] before reuse.
    /// Closing a missing scope returns an error without poisoning the transaction.
    pub fn is_poisoned(&self) -> bool {
        self.undo.borrow().poisoned
    }

    /// The number of undo scopes currently open, 0 when there are none.
    ///
    /// Closing is positional: [`Tx::finish_undo_scope`] and
    /// [`Tx::rollback_undo_scope`] act on whichever scope is innermost. An
    /// extra close therefore succeeds on the caller's scope, and a scope
    /// left open does not set [`Tx::is_poisoned`]. To detect either, compare
    /// the depth before opening a scope with the depth after closing it. A
    /// depth other than 0 before [`Tx::commit`] means the commit would be
    /// refused and the transaction lost with it.
    pub fn undo_scope_depth(&self) -> usize {
        self.undo.borrow().scopes.len()
    }

    /// Start a nested write scope on a plain transaction. Close the innermost
    /// scope with [`Tx::finish_undo_scope`] or [`Tx::rollback_undo_scope`]
    /// before committing, on error paths too ([`Tx::undo_scope_depth`] tells
    /// whether one is open). Snapshot read transactions refuse this operation.
    ///
    /// The caller must enforce a single writer from the first read through
    /// commit. A concurrent commit or direct database write could invalidate
    /// a cached read or be overwritten by replay. A native savepoint may
    /// enclose scopes, but pushing one inside a scope poisons the transaction.
    ///
    /// Each scope retains one before-image per distinct (column family, key)
    /// plus up to 256 default-family reads of at most 2,048 key and value
    /// bytes each. From the first scope on, the transaction also retains about
    /// 16 MiB, estimated bookkeeping included, of its own latest
    /// default-family writes to serve reads of them, until it ends. A table
    /// grown for many tiny entries keeps its capacity when they are dropped,
    /// so it can hold up to about 13 MB more until then.
    /// Only writes applied to this transaction participate.
    /// Capture and replay do not contribute to logical operation costs.
    pub fn begin_undo_scope(&self) -> Result<(), Error> {
        self.refuse_snapshot_write("begin undo")?;
        let mut state = self.undo.borrow_mut();
        state.check()?;
        state.scopes.push(Scope::new());
        state.written.get_or_insert_default();
        Ok(())
    }

    /// Close the innermost scope, keeping its writes pending in the transaction.
    /// The parent inherits only before-images it does not already hold.
    /// Returns an error if there is no scope or the transaction is poisoned.
    pub fn finish_undo_scope(&self) -> Result<(), Error> {
        let mut state = self.undo.borrow_mut();
        let Scope { images, .. } = state.pop()?;
        if let Some(parent) = state.scopes.last_mut() {
            // The child can have changed any cached key, including one
            // already captured by the parent.
            parent.reads.fill(None);
            for (key, value) in images {
                parent.images.entry(key).or_insert(value);
            }
        }
        Ok(())
    }

    /// Close the innermost scope by restoring values in reverse first-touch
    /// order. Replay visits only distinct touched keys and their original
    /// bytes, without rebuilding the earlier write batch. Unlike a native
    /// savepoint rewind, it does not shrink that batch: the undone writes and
    /// the writes compensating them all remain in it, in conflict tracking
    /// and, on commit, in the WAL. Bound how much one transaction may rewind.
    ///
    /// Drop live iterators before rewinding. Discard unapplied batches,
    /// continuations and cached tree handles from the discarded state.
    /// A replay error poisons the transaction. Reads bypass the cache and
    /// may see partial results. Discard it or call [`Tx::rollback`] before
    /// attempting any more writes, scope operations or commit.
    pub fn rollback_undo_scope(&self) -> Result<(), Error> {
        let mut state = self.undo.borrow_mut();
        let Scope { images, .. } = state.pop()?;
        state.poisoned = true;
        let handles = families(&self.storage.db);
        for ((slot, key), value) in images.into_iter().rev() {
            #[cfg(test)]
            if state.fail_on_key.as_ref() == Some(&key) {
                return Err(StorageError("injected compensating write error".into()));
            }
            match &value {
                Some(value) => self.tx.put_cf(handles[slot], &key, value)?,
                None => self.tx.delete_cf(handles[slot], &key)?,
            }
            if slot == 0
                && let Some(written) = &mut state.written
            {
                written.set(key, value);
            }
        }
        // The child's cache was dropped with its scope. The parent's cache
        // describes the restored state and is usable only after full replay.
        state.poisoned = false;
        Ok(())
    }

    // Only plain, single-writer transactions can open scopes. A default-CF
    // read remains current up to the next mutation of this key. The caller
    // still charges every logical read. Snapshot reads always bypass hints.
    pub(super) fn read_point(
        &self,
        cf: Option<&ColumnFamily>,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, rocksdb::Error> {
        let mut state = self.undo.borrow_mut();
        let State {
            scopes,
            written: Some(written),
            poisoned: false,
            ..
        } = &mut *state
        else {
            return match cf {
                Some(cf) => self.tx.get_cf_opt(cf, key, &self.read_options()),
                None => self.tx.get_opt(key, &self.read_options()),
            };
        };
        let other_family = cf.filter(|cf| !std::ptr::eq(*cf, cf_default(&self.storage.db)));
        if other_family.is_none()
            && let Some(value) = written.values.get(key)
        {
            return Ok(value.clone());
        }
        if let Some(scope) = scopes.last_mut() {
            if let Some(cf) = other_family {
                return self.tx.get_cf_opt(cf, key, &scope.options);
            }
            let index = scope.hash(0, key) as usize % READ_SLOTS;
            let hint = &mut scope.reads[index];
            if let Some(sample) = hint.as_ref().filter(|s| s.key == key) {
                return Ok(sample.value.clone());
            }
            let value = self.tx.get_opt(key, &scope.options)?;
            if key.len() + value.as_ref().map_or(0, Vec::len) <= MAX_SAMPLE_BYTES {
                *hint = Some(Sample {
                    key: key.to_vec(),
                    value: value.clone(),
                });
            }
            return Ok(value);
        }
        match cf {
            Some(cf) => self.tx.get_cf_opt(cf, key, &self.read_options()),
            None => self.tx.get_opt(key, &self.read_options()),
        }
    }

    // Capture the current view, including earlier pending writes in the transaction.
    // Bookkeeping never changes the caller's logical OperationCost.
    fn capture(
        &self,
        scope: &mut Scope,
        written: &Written,
        slot: usize,
        cf: Option<&ColumnFamily>,
        key: &[u8],
    ) -> Result<(), Error> {
        let hash = scope.hash(slot, key);
        // Invalidate even on a repeat write, before submitting the mutation.
        let hint = if slot == 0 {
            scope.reads[hash as usize % READ_SLOTS].take_if(|s| s.key == key)
        } else {
            None
        };
        let entry = scope
            .images
            .raw_entry_mut_v1()
            .from_hash(hash, |(id, bytes)| *id == slot && bytes == key);
        if let RawEntryMut::Vacant(entry) = entry {
            let pending = (slot == 0).then(|| written.values.get(key)).flatten();
            let Sample { key, value } = match (hint, pending) {
                (Some(sample), _) => sample,
                (None, Some(value)) => Sample {
                    key: key.to_vec(),
                    value: value.clone(),
                },
                (None, None) => Sample {
                    key: key.to_vec(),
                    value: match cf {
                        Some(cf) => self.tx.get_cf_opt(cf, key, &scope.options)?,
                        None => self.tx.get_opt(key, &scope.options)?,
                    },
                },
            };
            entry.insert_hashed_nocheck(hash, (slot, key), value);
        }
        Ok(())
    }

    /// Capture a write's before-image and note the value it leaves. The caller
    /// must [`State::forget_written`] if the write then fails.
    #[inline]
    pub(super) fn record_before_write(
        &self,
        cf: Option<&ColumnFamily>,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> Result<(), Error> {
        let mut state = self.undo.borrow_mut();
        state.check()?;
        let State {
            scopes,
            written: Some(written),
            ..
        } = &mut *state
        else {
            return Ok(());
        };
        let slot = match cf {
            None => 0,
            Some(cf) => families(&self.storage.db)
                .iter()
                .position(|handle| std::ptr::eq(*handle, cf))
                .ok_or_else(|| StorageError("unknown undo column family".into()))?,
        };
        if let Some(scope) = scopes.last_mut() {
            self.capture(scope, written, slot, cf, key)?;
        }
        if slot == 0 {
            written.set_copied(key, value);
        }
        Ok(())
    }

    pub(super) fn write_records(&self, records: Vec<Record>) -> Result<(), Error> {
        let mut state = self.undo.borrow_mut();
        state.check()?;
        let handles = families(&self.storage.db);
        let State {
            scopes,
            written,
            #[cfg(test)]
            fail_on_key,
            ..
        } = &mut *state;
        // Capture everything before the first write: a read that fails here
        // must leave the transaction untouched.
        if let (Some(scope), Some(written)) = (scopes.last_mut(), written.as_ref()) {
            for (family, key, _) in &records {
                #[cfg(test)]
                if fail_on_key.as_ref() == Some(key) {
                    return Err(StorageError("injected capture error".into()));
                }
                self.capture(scope, written, *family, Some(handles[*family]), key)?;
            }
        }
        for (family, key, value) in records {
            let outcome = match &value {
                Some(value) => self.tx.put_cf(handles[family], &key, value),
                None => self.tx.delete_cf(handles[family], &key),
            };
            if let Err(error) = outcome {
                state.forget_written();
                return Err(error.into());
            }
            if family == DEFAULT_FAMILY
                && let Some(written) = written
            {
                written.set(key, value);
            }
        }
        Ok(())
    }

    /// [`Tx::record_before_write`] for every record of a batch.
    #[inline]
    pub(super) fn record_before_batch(
        &self,
        batch: &WriteBatchWithTransaction<true>,
    ) -> Result<(), Error> {
        let mut state = self.undo.borrow_mut();
        state.check()?;
        let State {
            scopes,
            written: Some(written),
            #[cfg(test)]
            fail_on_key,
            ..
        } = &mut *state
        else {
            return Ok(());
        };
        let handles = families(&self.storage.db);
        let ids = self.storage.undo_cf_ids()?;
        let slot_for = |id| {
            ids.iter()
                .position(|&n| n == id)
                .ok_or_else(|| StorageError(format!("unknown undo column family {id}")))
        };
        let Some(scope) = scopes.last_mut() else {
            // Without a scope there is nothing to undo, so a batch the visitor
            // cannot account for is still accepted.
            let noted = visit(batch, |id, key, value| {
                if slot_for(id)? == 0 {
                    written.set_copied(key, value);
                }
                Ok(())
            });
            if noted.is_err() {
                *written = Written::default();
            }
            return Ok(());
        };
        // Validate the entire immutable batch before touching the cache
        // or journal. A second walk avoids copying every repeated key.
        visit(batch, |id, _, _| slot_for(id).map(|_| ()))?;
        let captured = visit(batch, |id, key, value| {
            let slot = slot_for(id)?;
            #[cfg(test)]
            if fail_on_key.as_deref() == Some(key) {
                return Err(StorageError("injected capture error".into()));
            }
            self.capture(scope, written, slot, Some(handles[slot]), key)?;
            if slot == 0 {
                written.set_copied(key, value);
            }
            Ok(())
        });
        if captured.is_err() {
            // The batch will not be applied, so neither are the values noted.
            *written = Written::default();
        }
        captured
    }

    /// Pass on the outcome of a write [`Tx::record_before_write`] or
    /// [`Tx::record_before_batch`] announced.
    pub(super) fn written(&self, outcome: Result<(), rocksdb::Error>) -> Result<(), Error> {
        if outcome.is_err() {
            self.undo.borrow_mut().forget_written();
        }
        outcome.map_err(Error::RocksDBError)
    }
}

#[cfg(test)]
mod tests;
