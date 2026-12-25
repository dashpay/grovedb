//! The store's view of the writer that keeps nothing (`lignindb::writer`):
//! a transaction of it, over the snapshot whose pages lie under its
//! layer.
//!
//! A node is read by its identity where the handle has a location of it:
//! from the transaction's entry of that identity, and from the snapshot's
//! page where it has none. A location names a cell of the snapshot, or a
//! node that has no cell by the address its identity reads as
//! (`lignin_tree::layer::cell_of`). With no location a node is found by
//! its key: where the transaction notes the key, by what it notes, and
//! otherwise in the snapshot, whose answer the transaction's entry of
//! that node then stands before.
//!
//! **Nothing that is written through it is kept** (`lignindb::writer`).

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use grovedb_storage::Error as StorageError;
use lignin_tree::{
    hash::Stale,
    layer::{cell_of, of_cell, Brought, Entry, Identity, Key, Link, Record, Side, Small, Value},
    node::NodeHandle,
};
use lignindb::{
    txn::{Subtree, TxnError, Unit},
    writer::{Base, Kept, Staged, Txn, WriterError},
};

use super::{
    access::{
        column, fault as engine_fault, Access, BatchPart, Child, HeldBeside, LigninEntryRefused,
        Location, Prefix, StoredLink, StoredNode, StoredParts, SubtreeChange, Walk, Write, Written,
    },
    feature::{decode_aggregate, decode_feature, encode_aggregate, encode_feature},
    flat::{FlatAccess, FlatWalk},
    refused, LigninEntry, LigninHost, LigninSnapshot,
};
use crate::{cost_model::Keyspace, Error};

fn not_yet(what: &str) -> Error {
    Error::StorageError(StorageError::NotSupported(format!(
        "lignindb: the writer that keeps nothing does not take {what}"
    )))
}

fn fault(error: WriterError) -> Error {
    match error {
        WriterError::NotYet(what) => not_yet(what),
        // A batch that is refused as the engine's transaction refuses
        // it is told as that refusal is, a conflict among them.
        WriterError::Batch(error) => engine_fault(TxnError::Batch(error)),
        error => refused(&error.to_string()),
    }
}

/// The handle that names the node `identity`, which has no cell.
fn no_cell(identity: Identity) -> Result<NodeHandle, Error> {
    let address = cell_of(identity).ok_or_else(|| refused("an identity reads as no address"))?;
    Ok(NodeHandle::of_no_cell(address))
}

/// The record that the snapshot's read `node` of the node under `key` is.
fn record_of(key: &[u8], node: &StoredParts) -> Result<Record, String> {
    let link = |link: &Option<StoredLink>| -> Result<Option<Link>, String> {
        let Some(link) = link else {
            return Ok(None);
        };
        let hint = link.location.map(Location::handle);
        let child = hint.and_then(|hint| of_cell(hint.address()));
        let key = link.key.as_deref();
        Ok(Some(Link {
            child: Some(child.ok_or("a link of a page was read with no place of its child")?),
            hint,
            key: Key::new(key.ok_or("a link of a page was read with no key of its child")?),
            side: Side {
                hash: link.hash,
                heights: link.heights,
                aggregate: Small::new(encode_aggregate(&link.aggregate).as_slice()),
            },
        }))
    };
    if node.record.is_some() || node.unlinked {
        return Err("a record that is no cell lies under the layer".to_owned());
    }
    Ok(Record {
        key: Key::new(key),
        feature: Small::new(encode_feature(&node.feature).as_slice()),
        value_hash: node.value_hash,
        kv_hash: node.kv_hash,
        left: link(&node.left)?,
        right: link(&node.right)?,
        value: Value::Cell,
        value_len: node.value_len,
        cell: node.location.map(Location::handle),
        brought: Brought::default(),
    })
}

/// The pages of a snapshot as the writer reads them.
struct Pages<'a, 's>(&'a LigninSnapshot<'s>);

impl Base for Pages<'_, '_> {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String> {
        let node = self.0.node(subtree.as_bytes(), key, None, false);
        let node = node.map_err(|error| error.to_string())?;
        node.map(|node| record_of(key, &node)).transpose()
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String> {
        let hint = Some(Location::at(at));
        let node = self.0.node(subtree.as_bytes(), key, hint, false);
        let node = node.map_err(|error| error.to_string())?;
        node.map(|node| record_of(key, &node)).transpose()
    }

    fn value(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Vec<u8>, String> {
        let hint = Some(Location::at(at));
        let node = self.0.node(subtree.as_bytes(), key, hint, true);
        let node = node.map_err(|error| error.to_string())?;
        let value = node.and_then(|node| node.value);
        value.ok_or_else(|| "a cell under the layer has no value to read".to_owned())
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let keyspace = match unit.column {
            lignindb::txn::Column::Data => Keyspace::Data,
            lignindb::txn::Column::Aux => Keyspace::Aux,
            lignindb::txn::Column::Roots => Keyspace::Roots,
            lignindb::txn::Column::Meta => Keyspace::Meta,
        };
        let record = Access::record(self.0, keyspace, unit.subtree.as_bytes(), key);
        record.map_err(|error| error.to_string())
    }
}

/// A transaction of the writer that keeps nothing, over the snapshot
/// whose pages lie under its layer, as the store reads and writes
/// through it.
pub struct LigninUnkept<'s> {
    base: LigninSnapshot<'s>,
    txn: Txn<'s>,
    /// The version the last read through this view was made at.
    version: AtomicU64,
}

impl std::fmt::Debug for LigninUnkept<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LigninUnkept").finish_non_exhaustive()
    }
}

impl<'s> LigninUnkept<'s> {
    /// The store's view of `txn`, over the snapshot `base`.
    pub const fn new(base: LigninSnapshot<'s>, txn: Txn<'s>) -> Self {
        Self {
            base,
            txn,
            version: AtomicU64::new(0),
        }
    }

    /// The transaction.
    pub const fn txn(&self) -> &Txn<'s> {
        &self.txn
    }

    /// What a read shows of the node of `record`, whose value is read
    /// where `with_value` asks for it.
    fn stored(
        &self,
        subtree: &Prefix,
        identity: Identity,
        record: &Record,
        with_value: bool,
    ) -> Result<StoredNode, Error> {
        let link = |link: &Option<Link>| -> Result<Option<StoredLink>, Error> {
            let Some(link) = link else {
                return Ok(None);
            };
            // A link that names its child by the key alone has no place
            // of it: the child is looked for by its key.
            let location = match (link.hint, link.child) {
                (Some(hint), _) => Some(hint),
                (None, Some(child)) => Some(no_cell(child)?),
                (None, None) => None,
            };
            Ok(Some(StoredLink {
                hash: link.side.hash,
                heights: link.side.heights,
                key_len: link.key.len() as u8,
                key: Some(link.key.to_vec()),
                aggregate: decode_aggregate(&link.side.aggregate)?,
                location: location.map(Location::at),
            }))
        };
        let value = match (with_value, &record.value) {
            (false, _) => None,
            (true, Value::Bytes(bytes)) => Some(bytes.to_vec()),
            (true, Value::Cell) => match record.brought.get() {
                Some(brought) => Some(brought.to_vec()),
                // The cell's value is read once for the record, and for
                // every record that is made from it to keep the value.
                None => {
                    let cell = record
                        .cell
                        .ok_or_else(|| refused("a kept value has no cell"))?;
                    let hint = Some(Location::at(cell));
                    let node = self.base.node(subtree, &record.key, hint, true)?;
                    let value = node.and_then(|node| node.value);
                    let value =
                        value.ok_or_else(|| refused("a cell under the layer has no value"))?;
                    record.brought.keep(Arc::from(value.as_slice()));
                    Some(value)
                }
            },
        };
        let location = match record.cell {
            Some(cell) => cell,
            None => no_cell(identity)?,
        };
        Ok(Box::new(StoredParts {
            feature: decode_feature(&record.feature)?,
            value_hash: record.value_hash,
            kv_hash: record.kv_hash,
            value_len: record.value_len,
            value,
            left: link(&record.left)?,
            right: link(&record.right)?,
            stale: Stale::NONE,
            location: Some(Location::at(location)),
            unlinked: false,
            record: None,
        }))
    }

    /// Keeps for the transaction what the page has of the node `identity`,
    /// as the read `node` of it under `key` found it, with its value
    /// where the read brought that. The application of a write asks it
    /// in the place of the page; no read is answered from it.
    fn saw(&self, identity: Identity, key: &[u8], node: &StoredParts) {
        let value = || node.value.as_deref().map(Arc::<[u8]>::from);
        match self.txn.seen(identity) {
            Some(seen) => {
                if seen.brought.get().is_none()
                    && let Some(value) = value()
                {
                    seen.brought.keep(value);
                }
            }
            None => {
                if let Ok(record) = record_of(key, node) {
                    if let Some(value) = value() {
                        record.brought.keep(value);
                    }
                    self.txn.saw(identity, Arc::new(record));
                }
            }
        }
    }

    /// The node under `key` by the handle `at`, if the handle still names
    /// the node of that key: `None` where the node has to be found by its
    /// key.
    fn by_handle(
        &self,
        subtree: &Prefix,
        key: &[u8],
        at: NodeHandle,
        with_value: bool,
    ) -> Result<Option<Option<StoredNode>>, Error> {
        let Some(identity) = of_cell(at.address()) else {
            return Ok(None);
        };
        let counts = self.txn.session().counts();
        match self.txn.node(identity) {
            Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                counts.hits.fetch_add(1, Ordering::Relaxed);
                self.stored(subtree, identity, &record, with_value)
                    .map(|node| Some(Some(node)))
            }
            Some(_) => Ok(None),
            None if at.has_no_cell() => Ok(None),
            None => {
                counts.misses.fetch_add(1, Ordering::Relaxed);
                let node = self
                    .base
                    .node(subtree, key, Some(Location::at(at)), with_value)?;
                if let Some(node) = &node {
                    self.saw(identity, key, node);
                }
                Ok(Some(node))
            }
        }
    }

    fn read(
        &self,
        subtree: &Prefix,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        let of = Subtree::new(*subtree);
        // A transaction that a commit has met reads by record key, its
        // own newest write of the key first.
        let (version, wrote) = self.txn.wrote(of, key);
        self.version.store(version, Ordering::Relaxed);
        match wrote {
            Some(None) => return Ok(None),
            Some(Some(identity)) => {
                let Some(Entry::Record(record) | Entry::Hashes(record)) = self.txn.node(identity)
                else {
                    return Err(refused("a written node has no record"));
                };
                return self
                    .stored(subtree, identity, &record, with_value)
                    .map(Some);
            }
            None => {}
        }
        if let Some(hint) = hint
            && let Some(found) = self.by_handle(subtree, key, hint.handle(), with_value)?
        {
            return Ok(found);
        }
        if let Some(placed) = self.txn.placed(of, key)
            && let Some(found) = self.by_handle(subtree, key, placed, with_value)?
        {
            return Ok(found);
        }
        let counts = self.txn.session().counts();
        // The root of the Merk as the pages have it is named by the
        // Merk's entry there: what the transaction holds of that node
        // answers with no search.
        let root = match hint {
            None => self.base.root_at(subtree, key)?,
            Some(_) => None,
        };
        if let Some(identity) = root.and_then(of_cell)
            && let Some(Entry::Record(record) | Entry::Hashes(record)) = self.txn.node(identity)
            && *record.key == *key
        {
            counts.hits.fetch_add(1, Ordering::Relaxed);
            counts.roots.fetch_add(1, Ordering::Relaxed);
            return self
                .stored(subtree, identity, &record, with_value)
                .map(Some);
        }
        counts.by_key.fetch_add(1, Ordering::Relaxed);
        let cause = match (hint, root) {
            (Some(_), _) => &counts.by_key_lost,
            (None, Some(_)) => &counts.by_key_root,
            (None, None) => &counts.by_key_unplaced,
        };
        cause.fetch_add(1, Ordering::Relaxed);
        match self.txn.noted(of, key).map_err(fault)? {
            Some(None) => return Ok(None),
            Some(Some(identity)) => {
                let Some(Entry::Record(record) | Entry::Hashes(record)) = self.txn.node(identity)
                else {
                    return Err(refused("a noted node has no record"));
                };
                let node = self.stored(subtree, identity, &record, with_value)?;
                if let Some(location) = node.location {
                    self.txn.place(of, key, location.handle());
                }
                return Ok(Some(node));
            }
            None => {}
        }
        // The pages have the node under the key, or nobody has: what the
        // transaction holds of that node stands before the page.
        let Some(node) = self.base.node(subtree, key, None, with_value)? else {
            return Ok(None);
        };
        let Some(at) = node.location.map(Location::handle) else {
            return Ok(Some(node));
        };
        self.txn.place(of, key, at);
        let Some(identity) = of_cell(at.address()) else {
            return Ok(None);
        };
        match self.txn.node(identity) {
            // The page was read for the search: it is not read again.
            None => {
                self.saw(identity, key, &node);
                Ok(Some(node))
            }
            Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                counts.hits.fetch_add(1, Ordering::Relaxed);
                self.stored(subtree, identity, &record, with_value)
                    .map(Some)
            }
            Some(_) => Ok(None),
        }
    }
}

impl<'a> From<&'a LigninUnkept<'_>> for super::LigninView<'a> {
    fn from(unkept: &'a LigninUnkept<'_>) -> Self {
        Self(unkept)
    }
}

impl FlatAccess for LigninUnkept<'_> {
    fn records<'b>(
        &'b self,
        _keyspace: Keyspace,
        _subtree: &Prefix,
    ) -> Result<Box<dyn FlatWalk + 'b>, Error> {
        Err(not_yet("a cursor over flat records"))
    }
}

impl Access for LigninUnkept<'_> {
    fn cursor<'b>(&'b self, _subtree: &Prefix) -> Result<Box<dyn Walk + 'b>, Error> {
        Err(not_yet("a cursor over the nodes of a Merk"))
    }

    fn node(
        &self,
        subtree: &Prefix,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        self.read(subtree, key, hint, with_value)
    }

    fn committed_node(&self, _subtree: &Prefix, _key: &[u8]) -> Result<Option<StoredNode>, Error> {
        Err(not_yet(
            "a read of the committed state under its own writes",
        ))
    }

    fn place(&self, subtree: &Prefix, key: &[u8], location: Location) {
        self.txn
            .place(Subtree::new(*subtree), key, location.handle());
    }

    fn stamp(&self) -> Option<(u64, u64)> {
        Some(self.txn.stamp())
    }

    fn names_children(&self) -> bool {
        true
    }

    fn version(&self) -> Option<u64> {
        Some(self.version.load(Ordering::Relaxed))
    }

    fn child(&self, _subtree: &Prefix, _parent: Location, _left: bool) -> Result<Child, Error> {
        Err(refused(
            "a child is not read apart from its parent over the layer",
        ))
    }

    fn subtree(&self, subtree: &Prefix) -> Result<Option<LigninEntry>, Error> {
        self.base.subtree(subtree)
    }

    fn record(
        &self,
        keyspace: Keyspace,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let unit = Unit::new(column(keyspace), Subtree::new(*subtree));
        match self.txn.flat(unit, key) {
            Some(held) => Ok(held.map(|value| value.to_vec())),
            None => Access::record(&self.base, keyspace, subtree, key),
        }
    }

    fn committed_record(
        &self,
        _keyspace: Keyspace,
        _subtree: &Prefix,
        _key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        Err(not_yet(
            "a read of the committed state under its own writes",
        ))
    }

    fn apply(&self, _write: &Write) -> Result<Written, Error> {
        Err(not_yet("a write that is made at once"))
    }

    fn apply_parts(
        &self,
        parts: &[&dyn BatchPart],
        enters: &[(usize, SubtreeChange)],
        _entry: &mut Option<LigninEntryRefused>,
    ) -> Result<Vec<Written>, Error> {
        if !enters.is_empty() {
            return Err(not_yet("subtrees entered beside a batch"));
        }
        let pages = Pages(&self.base);
        let mut written = Vec::with_capacity(parts.len());
        for part in parts {
            let held = part.held();
            let kept = |subtree: Subtree, key: &[u8]| {
                let (bytes, read) = held?.value(subtree.as_bytes(), key)?;
                Some(Kept { bytes, read })
            };
            let staged = Staged {
                stamp: held.and_then(HeldBeside::stamp),
                kept: &kept,
            };
            written.push(part.with_batch(&mut |batch| {
                let applied = self.txn.apply(batch, &staged, &pages).map_err(fault)?;
                let mut handles = applied.nodes.into_iter().map(|at| Some(Location::at(at)));
                let locations = (batch.merks.iter())
                    .map(|merk| handles.by_ref().take(merk.nodes.len()).collect())
                    .collect();
                Ok(Written {
                    locations,
                    ..Written::default()
                })
            })?);
        }
        Ok(written)
    }

    fn name_hosted(&self, _hosts: &[LigninHost]) -> Result<(), Error> {
        Ok(())
    }

    fn set_pending(&self, _subtree: &Prefix, _key: &[u8], _pending: bool) -> Result<(), Error> {
        Err(not_yet("a pending mark"))
    }
}
