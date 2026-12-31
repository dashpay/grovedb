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
//! A write scope of such a transaction is read and written through a
//! view of its own ([`LigninUnkept::scope`]), over the same pages: what
//! it claims and how it ends is the writer's (`lignindb::writer::Scope`).
//!
//! **Nothing that is written through it is kept** (`lignindb::writer`).

use std::{
    collections::BTreeMap,
    ops::Bound,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use grovedb_storage::{error::WriteScopeError, Error as StorageError};
use lignin_tree::{
    hash::Stale,
    layer::{Brought, Handle, Hosts, Identity, Key, Link, Record, Side, Small, Spare, Value},
};
use lignindb::{
    txn::{Batch, Column, HostName, StandIns, Subtree, SubtreeWrite, TxnError, Unit},
    writer::{
        Base, Child as PageChild, Entered, Epoch, Flat, Kept, Node as PageNode,
        Pages as WriterPages, PagesEntry, PagesHosted, Read, Scope, Staged, Txn, View, WriterError,
    },
};

use super::{
    access::{
        check_whole, column, entry_refused, fault as engine_fault, subtree_write, with_enters,
        with_write, Access, BatchPart, Child, HeldBeside, LigninEntryRefused, Location, Prefix,
        Seek, StoredLink, StoredNode, StoredParts, SubtreeChange, ValueWrite, Walk, Write, Written,
    },
    cursor::record as merk_record,
    feature::{decode_aggregate, decode_feature, encode_aggregate, encode_feature},
    flat::{FlatAccess, FlatWalk},
    refused,
    view::read_only,
    LigninEntry, LigninHost, LigninHosted,
};
use crate::{cost_model::Keyspace, Error};

/// The keyspace of the store that is the column `column` of the engine.
const fn keyspace(column: Column) -> Keyspace {
    match column {
        Column::Data => Keyspace::Data,
        Column::Aux => Keyspace::Aux,
        Column::Roots => Keyspace::Roots,
        Column::Meta => Keyspace::Meta,
    }
}

/// The bound and the side that a move of a cursor asks of the writer,
/// from the key `stood` that the cursor stands on. `None` for a step
/// from no key, which comes to no key of the subtree.
fn asked<'k>(to: &Seek<'k>, stood: Option<&'k [u8]>) -> Option<(Bound<&'k [u8]>, bool)> {
    Some(match (to, stood) {
        (Seek::First, _) => (Bound::Unbounded, false),
        (Seek::Last, _) => (Bound::Unbounded, true),
        (Seek::From(sought), _) => (Bound::Included(*sought), false),
        (Seek::Back(sought), _) => (Bound::Included(*sought), true),
        (Seek::Next, Some(stood)) => (Bound::Excluded(stood), false),
        (Seek::Prev, Some(stood)) => (Bound::Excluded(stood), true),
        (Seek::Next | Seek::Prev, None) => return None,
    })
}

fn not_yet(what: &str) -> Error {
    Error::StorageError(StorageError::NotSupported(format!(
        "lignindb: the writer that keeps nothing does not take {what}"
    )))
}

fn fault(error: WriterError) -> Error {
    match error {
        // A batch that is refused as the engine's transaction refuses
        // it is told as that refusal is, a conflict among them.
        WriterError::Batch(error) => engine_fault(TxnError::Batch(error)),
        // A claim of another open scope is what stood in the way, and
        // is named so through every seam, as an open scope is.
        WriterError::ScopeOverlap(_) => {
            Error::StorageError(StorageError::WriteScope(WriteScopeError::Overlap))
        }
        WriterError::ScopesOpen => {
            Error::StorageError(StorageError::WriteScope(WriteScopeError::ScopesOpen))
        }
        // A commit with a mark left is told as the engine tells it.
        WriterError::NotFinalized => engine_fault(TxnError::NotFinalized),
        error => refused(&error.to_string()),
    }
}

/// The handle of the store's seams that names the node `identity`, whose
/// record was last seen at `place`.
fn location(identity: Identity, place: Option<lignin_tree::layer::Place>) -> Location {
    Location::at(Handle { identity, place }.carried())
}

/// The handle of the writer that `location` carries, where it carries
/// one.
fn handle(location: Location) -> Option<Handle> {
    Handle::of_carried(location.handle())
}

/// A node as the reader of the pages shows it, as the store reads a
/// node.
fn of_page(node: PageNode) -> Result<StoredNode, Error> {
    let link = |child: &PageChild| -> Result<StoredLink, Error> {
        Ok(StoredLink {
            hash: child.hash,
            heights: child.heights,
            key_len: child.key.len() as u8,
            key: Some(child.key.to_vec()),
            aggregate: decode_aggregate(&child.aggregate)?,
            location: Some(location(child.identity, Some(child.place))),
        })
    };
    Ok(Box::new(StoredParts {
        feature: decode_feature(&node.feature)?,
        value_hash: node.value_hash,
        kv_hash: node.kv_hash,
        value_len: node.value_len,
        left: node.left.as_ref().map(link).transpose()?,
        right: node.right.as_ref().map(link).transpose()?,
        stale: Stale::NONE,
        location: Some(location(node.identity, Some(node.place))),
        unlinked: false,
        record: None,
        value: node.value,
    }))
}

/// The flat record under `key` of the keyspace `of` under `prefix`, as
/// the pages hold it.
fn page_record(
    pages: &dyn Epoch,
    of: Keyspace,
    prefix: &Prefix,
    key: &[u8],
) -> Result<Option<Vec<u8>>, Error> {
    let column = match of {
        Keyspace::Data => Column::Data,
        Keyspace::Aux => Column::Aux,
        Keyspace::Roots => Column::Roots,
        Keyspace::Meta => Column::Meta,
    };
    let unit = Unit {
        column,
        subtree: Subtree::new(*prefix),
    };
    Base::record(pages, unit, key).map_err(|error| refused(&error))
}

/// What the pages hold of the subtree under `subtree`, as the store
/// names an entered subtree.
fn page_entry(pages: &dyn Epoch, subtree: &Prefix) -> Result<Option<LigninEntry>, Error> {
    let entry = Base::entry(pages, Subtree::new(*subtree)).map_err(|error| refused(&error))?;
    Ok(entry.map(|entry| LigninEntry {
        root_key: entry.root_key,
        tree_type: entry.tree_type,
        host: entry.host.map(|host| LigninHosted {
            subtree: *host.subtree.as_bytes(),
            key: host.key.into(),
            position: host.position,
        }),
    }))
}

/// The record that the snapshot's read `node` of the node under `key` is.
/// The record that the snapshot's read `node` of the node under `key` is.
fn record_of(key: &[u8], node: &StoredParts) -> Result<Record, String> {
    let link = |link: &Option<StoredLink>| -> Result<Option<Link>, String> {
        let Some(link) = link else {
            return Ok(None);
        };
        let child = link.location.and_then(handle);
        let child = child.ok_or("a link of a page was read with no place of its child")?;
        let key = link.key.as_deref();
        Ok(Some(Link {
            child: Some(child.identity),
            hint: child.place,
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
        cell: node.location.and_then(handle).and_then(|at| at.place),
        brought: Brought::default(),
        hosts: Hosts::Cell,
        changed: Default::default(),
        other_length: false,
        spare: Spare::default(),
    })
}

/// A transaction of the writer that keeps nothing, over the snapshot
/// whose pages lie under its layer, as the store reads and writes
/// through it.
pub struct LigninUnkept<'s> {
    txn: Through<'s>,
    /// Whether the view takes no write: it is the view of a
    /// transaction that reads one version ([`Self::at_one_version`]).
    read_only: bool,
    /// The version the last read through this view was made at.
    version: AtomicU64,
}

/// What a view of the writer reads and writes through: a transaction,
/// or a write scope of one.
enum Through<'s> {
    Txn(Txn<'s>),
    Scope(Scope<'s>),
}

impl<'s> std::ops::Deref for Through<'s> {
    type Target = Txn<'s>;

    fn deref(&self) -> &Txn<'s> {
        match self {
            Self::Txn(txn) => txn,
            Self::Scope(scope) => scope.txn(),
        }
    }
}

impl std::fmt::Debug for LigninUnkept<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LigninUnkept").finish_non_exhaustive()
    }
}

impl<'s> LigninUnkept<'s> {
    /// The store's view of `txn`, over the pages that the view of the
    /// transaction holds.
    pub fn new(txn: Txn<'s>) -> Self {
        Self {
            txn: Through::Txn(txn),
            read_only: false,
            version: AtomicU64::new(0),
        }
    }

    /// The pages under the newest view, which the transaction reads
    /// from here on. Each read of a call takes them where it begins,
    /// with the view it reads, so the pages of a hand-over are read by
    /// the read after it and never beside the view before it; a read
    /// that asks twice (a record of the data column, then the node
    /// under its key) takes them once. A call that reads more than
    /// once before it writes may take them again between its reads: a
    /// node that a read found is held by its identity, and a place that
    /// no longer holds it is not followed. A read or a write through
    /// the view of a transaction whose session holds no pages is
    /// refused.
    fn pages(&self) -> Result<Arc<dyn Epoch>, Error> {
        pages_of(&self.txn.pin())
    }

    /// The store's view of `txn`, a transaction that reads one version
    /// (`lignindb::writer::Session::begin_reading`): every write through
    /// it is refused as a snapshot refuses it, with
    /// `SnapshotReadOnlyTransaction`.
    pub fn at_one_version(txn: Txn<'s>) -> Self {
        Self {
            read_only: true,
            ..Self::new(txn)
        }
    }

    /// What a call is refused with that the writer that keeps nothing
    /// does not take, and that no view of a transaction is asked for:
    /// `what` names the call.
    pub fn does_not_take(what: &'static str) -> Error {
        not_yet(what)
    }

    /// The transaction, or for the view of a write scope the handle
    /// that reads and writes through the scope.
    pub fn txn(&self) -> &Txn<'s> {
        &self.txn
    }

    /// Whether a reader of rows has the node under `key` of the Merk
    /// under `subtree` from the layer and not from a page
    /// (`lignindb::writer::Txn::listed`), as the transaction reads now.
    #[cfg(test)]
    pub(super) fn lists(&self, subtree: &Prefix, key: &[u8]) -> Result<bool, Error> {
        let (pages, of) = (Under(self.pages()?), Subtree::new(*subtree));
        self.txn.listed(&pages, &self.txn.pin(), of, key)
    }

    /// The view of a write scope of the transaction, opened for it:
    /// over the same pages. It is refused through the view of a scope.
    pub fn scope(&self) -> Result<Self, Error> {
        let scope = self.txn.scope()?;
        Ok(Self {
            txn: Through::Scope(scope),
            read_only: self.read_only,
            version: AtomicU64::new(0),
        })
    }

    /// Ends the write scope that this is the view of with its merge,
    /// or with `merge` false with its rollback. The view of a
    /// transaction ends as one that is dropped.
    pub fn end_scope(self, merge: bool) {
        match (self.txn, merge) {
            (Through::Scope(scope), true) => scope.merge(),
            (Through::Scope(scope), false) => scope.rollback(),
            (Through::Txn(_), _) => {}
        }
    }

    /// Applies `batch` as one operation of the transaction, with
    /// nothing that a handle staged: the write of a caller that names
    /// its subtrees by their prefixes alone and holds no value of a
    /// node, as the engine above writes what no handle carries.
    pub fn write(&self, batch: &Batch<'_>) -> Result<(), Error> {
        if self.read_only {
            return Err(read_only("a write"));
        }
        let staged = Staged {
            stamp: None,
            oldest: None,
            kept: &|_, _| None,
            made: &|_, _| false,
            tight: false,
        };
        let held = self.pages()?;
        let pages: &dyn Base = &*held;
        self.txn.apply(batch, &staged, pages).map_err(fault)?;
        Ok(())
    }

    /// What a read shows of the node of `record`, whose value is read
    /// where `with_value` asks for it. A cursor reads over the view
    /// `at` of its open, which `pages` are of.
    fn stored(
        &self,
        (pages, at): (&Under, Option<&Arc<View>>),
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
            let named = link.child.map(|child| location(child, link.hint));
            Ok(Some(StoredLink {
                hash: link.side.hash,
                heights: link.side.heights,
                key_len: link.key.len() as u8,
                key: Some(link.key.to_vec()),
                aggregate: decode_aggregate(&link.side.aggregate)?,
                location: named,
            }))
        };
        let value = match with_value {
            true => {
                let of = Subtree::new(*subtree);
                let value = match at {
                    Some(at) => self.txn.value_of_at(pages, at, of, identity, record)?,
                    None => self.txn.value_of(pages, of, identity, record)?,
                };
                Some(value.to_vec())
            }
            false => None,
        };
        let named = location(identity, record.cell);
        Ok(Box::new(StoredParts {
            feature: decode_feature(&record.feature)?,
            value_hash: record.value_hash,
            kv_hash: record.kv_hash,
            value_len: record.value_len,
            value,
            left: link(&record.left)?,
            right: link(&record.right)?,
            stale: Stale::NONE,
            location: Some(named),
            unlinked: false,
            record: None,
        }))
    }

    /// The node under `key` in `subtree`, as the transaction reads it
    /// (`lignindb::writer::Txn::read`).
    fn read(
        &self,
        subtree: &Prefix,
        host: Option<&LigninHost>,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        let of = Subtree::new(*subtree);
        // A handle that knows the element which hosts its subtree says
        // so: what the pages hold under the prefix is then found
        // through that element.
        if let Some(host) = host
            && let Some(position) = host.hosted.iter().position(|hosted| hosted == subtree)
            && let Ok(position) = u8::try_from(position)
        {
            self.txn.tell_host(of, || {
                Some(HostName {
                    subtree: Subtree::new(host.subtree),
                    key: host.key.as_slice().into(),
                    position,
                })
            });
        }
        let host = host.map(|host| (Subtree::new(host.subtree), host.key.as_slice()));
        let hint = hint.and_then(handle);
        let pages = Under(self.pages()?);
        let (version, read) = (self.txn).read(&pages, of, host, key, hint, with_value)?;
        self.version.store(version, Ordering::Relaxed);
        let page = match read {
            Read::Entry(identity, record) => {
                let node = self.stored((&pages, None), subtree, identity, &record, with_value);
                return node.map(Some);
            }
            Read::Page(node) if node.record.is_none() => return Ok(Some(node)),
            Read::Page(node) => Some(node),
            Read::None => None,
        };
        // No node is under the key. Under a tree that keeps flat
        // records the key can hold a flat record, and a read by key
        // answers with its bytes, as an engine with one record for a
        // key does: the record as the layer has it, which is the pages'
        // only where the layer holds nothing of the key.
        if !self.txn.keeps_flat_under(&pages, of)? {
            return Ok(page);
        }
        let held = match self.txn.flat(&pages, Unit::data(of), key)? {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            // The pages keep a node and a flat record apart: where they
            // have no node under the key, the record is a row of theirs.
            Flat::Pages(prefix) if prefix == of && page.is_some() => return Ok(page),
            Flat::Pages(prefix) => page_record(&*pages.0, Keyspace::Data, prefix.as_bytes(), key)?,
        };
        Ok(held.map(StoredParts::flat))
    }

    /// The record that Merk makes of the node under `key` in `subtree`,
    /// as the transaction reads the node: what a read of flat records
    /// answers under a key of the data column that holds no flat
    /// record. An engine with one record for a key holds the node's
    /// record there, whoever asks. `None` where no node is under the
    /// key, and nothing is read where the subtree holds no node at all
    /// (`lignindb::writer::Txn::holds_nodes`).
    fn node_as_record(
        &self,
        pages: &Under,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let of = Subtree::new(*subtree);
        if !self.txn.holds_nodes(pages, of)? {
            return Ok(None);
        }
        let (_, read) = (self.txn).read(pages, of, None, key, None, true)?;
        let node = match read {
            Read::Entry(identity, record) => {
                self.stored((pages, None), subtree, identity, &record, true)?
            }
            Read::Page(node) if node.record.is_none() => node,
            Read::Page(_) | Read::None => return Ok(None),
        };
        merk_record(node).map(Some)
    }

    /// [`Self::node_as_record`], of the node that is committed under
    /// the key, whatever the transaction wrote there.
    fn committed_node_as_record(
        &self,
        pages: &Under,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let of = Subtree::new(*subtree);
        if !self.txn.committed_holds_nodes(pages, of)? {
            return Ok(None);
        }
        let node = match self.txn.committed_read(pages, of, key, true)? {
            Read::Entry(identity, record) => {
                self.stored((pages, None), subtree, identity, &record, true)?
            }
            Read::Page(node) if node.record.is_none() => node,
            Read::Page(_) | Read::None => return Ok(None),
        };
        merk_record(node).map(Some)
    }
}

/// The pages under a view as a read of the writer goes to them, with
/// each node as the store reads a node.
struct Under(Arc<dyn Epoch>);

/// The hashes of a node as Merk makes them, for a reader of pages that
/// keep neither the hash of a key with its value nor, for a short
/// value, the hash of the value.
#[derive(Debug, Clone, Copy, Default)]
pub struct LigninHashes;

impl lignindb::writer::Made for LigninHashes {
    fn value_hash(&self, value: &[u8]) -> [u8; 32] {
        crate::tree::hash::value_hash(value).value
    }

    fn kv_hash(&self, key: &[u8], value_hash: &[u8; 32]) -> [u8; 32] {
        crate::tree::hash::kv_digest_to_kv_hash(key, value_hash).value
    }

    /// The record that Merk encodes of the node: what RocksDB has under
    /// the key of a node, whatever links it.
    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        let link = |link: &Option<Link>| -> Result<Option<StoredLink>, Error> {
            let Some(link) = link else {
                return Ok(None);
            };
            Ok(Some(StoredLink {
                hash: link.side.hash,
                heights: link.side.heights,
                key_len: link.key.len() as u8,
                key: Some(link.key.to_vec()),
                aggregate: decode_aggregate(&link.side.aggregate)?,
                location: None,
            }))
        };
        let node = || -> Result<Vec<u8>, Error> {
            merk_record(Box::new(StoredParts {
                feature: decode_feature(&record.feature)?,
                value_hash: record.value_hash,
                kv_hash: record.kv_hash,
                value_len: record.value_len,
                value: Some(value.to_vec()),
                left: link(&record.left)?,
                right: link(&record.right)?,
                stale: Stale::NONE,
                location: None,
                unlinked: false,
                record: None,
            }))
        };
        node().map_err(|error| error.to_string())
    }
}

#[cfg(test)]
thread_local! {
    /// A fault that a test plants ([`NoneForUnsaid`]).
    static NONE_FOR_UNSAID: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A fault that a test plants on its thread, for as long as this is
/// held: a host whose record does not say what hangs at a position is
/// answered for with "nothing hangs there" ([`Under`]).
#[cfg(test)]
pub(super) struct NoneForUnsaid;

#[cfg(test)]
impl NoneForUnsaid {
    pub(super) fn planted() -> Self {
        NONE_FOR_UNSAID.with(|planted| planted.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for NoneForUnsaid {
    fn drop(&mut self) {
        NONE_FOR_UNSAID.with(|planted| planted.set(false));
    }
}

/// The pages under `view`.
fn pages_of(view: &View) -> Result<Arc<dyn Epoch>, Error> {
    match view.under().pages() {
        Some(pages) => Ok(Arc::clone(pages)),
        None => Err(refused(
            "a transaction of a writer that holds no pages under its view",
        )),
    }
}

impl WriterPages for Under {
    type Node = StoredNode;
    type Error = Error;

    fn epoch(&self) -> u64 {
        WriterPages::epoch(&*self.0)
    }

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        let node = WriterPages::node(&*self.0, subtree, key, hint, with_value)?;
        node.map(of_page).transpose()
    }

    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Handle>, Error> {
        Ok(WriterPages::root_at(&*self.0, subtree, key)?)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, Error> {
        Ok(WriterPages::entry(&*self.0, subtree)?)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, Error> {
        let hosted = WriterPages::hosted(&*self.0, subtree, host, at)?;
        #[cfg(test)]
        if matches!(hosted, PagesHosted::Unsaid) && NONE_FOR_UNSAID.with(std::cell::Cell::get) {
            return Ok(PagesHosted::Nothing);
        }
        Ok(hosted)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, Error> {
        Ok(WriterPages::hosts_any(&*self.0, host, at)?)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, Error> {
        Ok(WriterPages::hosted_beside(
            &*self.0, subtree, host, at, own,
        )?)
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, Error> {
        Ok(WriterPages::beside(&*self.0, subtree, from, back)?)
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, Error> {
        Ok(WriterPages::flat_beside(&*self.0, unit, from, back)?)
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, Error> {
        Ok(WriterPages::neighbour(&*self.0, column, from, back)?)
    }

    fn handle(&self, node: &StoredNode) -> Option<Handle> {
        node.location.and_then(handle)
    }

    fn record(&self, key: &[u8], node: &StoredNode) -> Option<Record> {
        let record = record_of(key, node).ok()?;
        if let Some(value) = node.value.as_deref() {
            record.brought.keep(Arc::from(value));
        }
        Some(record)
    }
}

impl From<WriterError> for Error {
    fn from(error: WriterError) -> Self {
        fault(error)
    }
}

impl<'a> From<&'a LigninUnkept<'_>> for super::LigninView<'a> {
    fn from(unkept: &'a LigninUnkept<'_>) -> Self {
        Self(unkept)
    }
}

/// The cursor of a transaction of the writer over the nodes of one Merk
/// (`transactions.md` RD6): the committed side as the view of its open
/// has it, with the transaction's own writes as they are at each call
/// (`lignindb::writer::Txn::step`). It keeps the key it stands on and
/// nothing else of the transaction.
///
/// A step from no key asks what lies beside the subtree
/// (`super::place`): the writer counts it
/// (`lignindb::writer::Txn::beside`).
struct UnkeptNodes<'a, 's> {
    unkept: &'a LigninUnkept<'s>,
    subtree: Subtree,
    /// The view of its open.
    view: Arc<View>,
    /// The key it stands on.
    at: Option<Vec<u8>>,
    /// Whether the Merk under the subtree is of a tree type that keeps
    /// flat records: the cursor then shows those records among the
    /// nodes, in the order of their keys, as the layer has them. It is
    /// asked where the cursor first moves, and again for another
    /// subtree.
    flat: Option<bool>,
}

impl UnkeptNodes<'_, '_> {
    fn shows_records(&mut self) -> Result<bool, Error> {
        if let Some(flat) = self.flat {
            return Ok(flat);
        }
        let pages = Under(pages_of(&self.view)?);
        let flat = (self.unkept.txn).keeps_flat_under_at(&pages, &self.view, self.subtree)?;
        self.flat = Some(flat);
        Ok(flat)
    }

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under a tree that keeps flat records: that of a node or of a
    /// flat record, whichever is nearer. The flat records are those of
    /// the flat cursor, which shows them as the layer has them. The
    /// cursor of the nodes comes to a flat record of the pages too,
    /// whatever the layer did to it since: a key of that cursor that
    /// has no node is stepped over.
    fn step_among_records(&self, from: Bound<&[u8]>, back: bool) -> Result<Option<Vec<u8>>, Error> {
        let (pages, txn) = (Under(pages_of(&self.view)?), &self.unkept.txn);
        let unit = Unit::data(self.subtree);
        let record = txn.flat_step(&pages, &self.view, unit, from, back)?;
        let past_the_record = |key: &[u8]| match (&record, back) {
            (Some(record), false) => key >= record.as_slice(),
            (Some(record), true) => key <= record.as_slice(),
            (None, _) => false,
        };
        let mut over: Option<Vec<u8>> = None;
        let node = loop {
            let on = match &over {
                Some(key) => Bound::Excluded(key.as_slice()),
                None => from,
            };
            let Some(key) = txn.step(&pages, &self.view, self.subtree, on, back)? else {
                break None;
            };
            if past_the_record(&key) {
                break None;
            }
            let read = txn.read_at(&pages, &self.view, self.subtree, &key, false)?;
            let is_node = match read {
                Read::Entry(..) => true,
                Read::Page(node) => node.record.is_none(),
                Read::None => false,
            };
            if is_node {
                break Some(key);
            }
            over = Some(key);
        };
        Ok(node.or(record))
    }
}

impl Walk for UnkeptNodes<'_, '_> {
    fn go(&mut self, to: Seek<'_>, key: &mut Vec<u8>) -> Result<bool, Error> {
        key.clear();
        let stood = self.at.take();
        let Some((from, back)) = asked(&to, stood.as_deref()) else {
            return Ok(false);
        };
        let pages = Under(pages_of(&self.view)?);
        let came = match self.shows_records()? {
            true => self.step_among_records(from, back)?,
            false => (self.unkept.txn).step(&pages, &self.view, self.subtree, from, back)?,
        };
        let Some(came) = came else {
            return Ok(false);
        };
        key.extend_from_slice(&came);
        self.at = Some(came);
        Ok(true)
    }

    fn beside(
        &mut self,
        back: bool,
        limit: usize,
        stand_ins: Option<StandIns<'_>>,
    ) -> Result<usize, Error> {
        let (pages, unit) = (Under(pages_of(&self.view)?), Unit::data(self.subtree));
        (self.unkept.txn).beside(&pages, &self.view, unit, back, limit, stand_ins)
    }

    fn node(&mut self) -> Result<Option<StoredNode>, Error> {
        let Some(at) = self.at.as_deref() else {
            return Ok(None);
        };
        let pages = Under(pages_of(&self.view)?);
        let read = (self.unkept.txn).read_at(&pages, &self.view, self.subtree, at, true)?;
        let page = match read {
            Read::Entry(identity, record) => {
                let prefix = self.subtree.as_bytes();
                let over = (&pages, Some(&self.view));
                return (self.unkept.stored(over, prefix, identity, &record, true)).map(Some);
            }
            Read::Page(node) if node.record.is_none() => return Ok(Some(node)),
            Read::Page(node) => Some(node),
            Read::None => None,
        };
        if self.flat != Some(true) {
            return Ok(page);
        }
        // The key holds a flat record: it is shown as the layer has it.
        let unit = Unit::data(self.subtree);
        let held = match (self.unkept.txn).flat_at(&pages, &self.view, unit, at)? {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            Flat::Pages(prefix) => page_record(&*pages.0, Keyspace::Data, prefix.as_bytes(), at)?,
        };
        Ok(held.map(StoredParts::flat))
    }

    fn retarget(&mut self, subtree: &Prefix) -> Result<(), Error> {
        self.subtree = Subtree::new(*subtree);
        self.at = None;
        self.flat = None;
        Ok(())
    }
}

/// The cursor of a transaction of the writer over the flat records of
/// one column of a subtree (`transactions.md` RD6), as [`UnkeptNodes`]
/// is over the nodes of a Merk (`lignindb::writer::Txn::flat_step`).
///
/// In the data column a key holds one record, a flat record or a node
/// of the subtree's Merk, and the cursor of RocksDB shows either as the
/// bytes under the key. Where the subtree may hold a node, this cursor
/// goes over both in the order of their keys
/// (`lignindb::writer::Txn::data_step`) and shows a node as the record
/// that Merk makes of it. Where it holds none, it goes over the flat
/// records alone and asks for no node.
struct UnkeptRecords<'a, 's> {
    unkept: &'a LigninUnkept<'s>,
    unit: Unit,
    /// The view of its open.
    view: Arc<View>,
    /// The key it stands on.
    at: Option<Vec<u8>>,
    /// Whether the cursor goes over nodes too: `Some(false)` for every
    /// column but the data column, and for the data column what the
    /// transaction says where the cursor first moves
    /// (`lignindb::writer::Txn::holds_nodes_at`).
    nodes: Option<bool>,
}

impl UnkeptRecords<'_, '_> {
    fn shows_nodes(&mut self) -> Result<bool, Error> {
        if let Some(nodes) = self.nodes {
            return Ok(nodes);
        }
        let pages = Under(pages_of(&self.view)?);
        let nodes = (self.unkept.txn).holds_nodes_at(&pages, &self.view, self.unit.subtree)?;
        self.nodes = Some(nodes);
        Ok(nodes)
    }
}

impl FlatWalk for UnkeptRecords<'_, '_> {
    fn go(&mut self, to: Seek<'_>, key: &mut Vec<u8>) -> Result<bool, Error> {
        key.clear();
        let stood = self.at.take();
        let Some((from, back)) = asked(&to, stood.as_deref()) else {
            return Ok(false);
        };
        let nodes = self.shows_nodes()?;
        let (pages, txn) = (Under(pages_of(&self.view)?), &self.unkept.txn);
        let came = match nodes {
            true => txn.data_step(&pages, &self.view, self.unit.subtree, from, back)?,
            false => txn.flat_step(&pages, &self.view, self.unit, from, back)?,
        };
        let Some(came) = came else {
            return Ok(false);
        };
        key.extend_from_slice(&came);
        self.at = Some(came);
        Ok(true)
    }

    fn beside(
        &mut self,
        back: bool,
        limit: usize,
        stand_ins: Option<StandIns<'_>>,
    ) -> Result<usize, Error> {
        let pages = Under(pages_of(&self.view)?);
        let txn = &self.unkept.txn;
        txn.beside(&pages, &self.view, self.unit, back, limit, stand_ins)
    }

    fn value(&mut self, out: &mut Vec<u8>) -> Result<bool, Error> {
        let Some(at) = self.at.as_deref() else {
            return Ok(false);
        };
        let pages = Under(pages_of(&self.view)?);
        // A node under the key is shown as the record Merk makes of it.
        if self.nodes == Some(true) {
            let subtree = self.unit.subtree;
            let read = (self.unkept.txn).read_at(&pages, &self.view, subtree, at, true)?;
            let node = match read {
                Read::Entry(identity, node) => {
                    let prefix = subtree.as_bytes();
                    let over = (&pages, Some(&self.view));
                    Some(self.unkept.stored(over, prefix, identity, &node, true)?)
                }
                Read::Page(node) if node.record.is_none() => Some(node),
                Read::Page(_) | Read::None => None,
            };
            if let Some(node) = node {
                out.extend_from_slice(&merk_record(node)?);
                return Ok(true);
            }
        }
        let held = match (self.unkept.txn).flat_at(&pages, &self.view, self.unit, at)? {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            Flat::Pages(prefix) => {
                let of = keyspace(self.unit.column);
                page_record(&*pages.0, of, prefix.as_bytes(), at)?
            }
        };
        let Some(held) = held else {
            return Ok(false);
        };
        out.extend_from_slice(&held);
        Ok(true)
    }
}

impl FlatAccess for LigninUnkept<'_> {
    fn records<'b>(
        &'b self,
        keyspace: Keyspace,
        subtree: &Prefix,
    ) -> Result<Box<dyn FlatWalk + 'b>, Error> {
        Ok(Box::new(UnkeptRecords {
            unkept: self,
            unit: Unit::new(column(keyspace), Subtree::new(*subtree)),
            view: self.txn.pin(),
            at: None,
            nodes: match keyspace {
                Keyspace::Data => None,
                Keyspace::Aux | Keyspace::Roots | Keyspace::Meta => Some(false),
            },
        }))
    }
}

impl Access for LigninUnkept<'_> {
    fn cursor<'b>(&'b self, subtree: &Prefix) -> Result<Box<dyn Walk + 'b>, Error> {
        Ok(Box::new(UnkeptNodes {
            unkept: self,
            subtree: Subtree::new(*subtree),
            view: self.txn.pin(),
            at: None,
            flat: None,
        }))
    }

    fn node(
        &self,
        subtree: &Prefix,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        self.read(subtree, None, key, hint, with_value)
    }

    fn node_under(
        &self,
        subtree: &Prefix,
        host: Option<&LigninHost>,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        self.read(subtree, host, key, hint, with_value)
    }

    fn committed_node(&self, subtree: &Prefix, key: &[u8]) -> Result<Option<StoredNode>, Error> {
        let (pages, of) = (Under(self.pages()?), Subtree::new(*subtree));
        let page = match self.txn.committed_read(&pages, of, key, false)? {
            Read::Entry(identity, record) => {
                return (self.stored((&pages, None), subtree, identity, &record, false)).map(Some);
            }
            Read::Page(node) if node.record.is_none() => return Ok(Some(node)),
            Read::Page(node) => Some(node),
            Read::None => None,
        };
        // No node is committed under the key. Under a tree that keeps
        // flat records the key can hold a flat record, and the
        // committed read answers with its bytes as the read by key
        // does ([`Self::read`]): the record as the commits left it.
        if !self.txn.committed_keeps_flat_under(&pages, of)? {
            return Ok(page);
        }
        let held = match (self.txn).committed_flat_read(&pages, Unit::data(of), key)? {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            // The pages keep a node and a flat record apart: where they
            // have no node under the key, the record is a row of theirs.
            Flat::Pages(prefix) if prefix == of && page.is_some() => return Ok(page),
            Flat::Pages(prefix) => page_record(&*pages.0, Keyspace::Data, prefix.as_bytes(), key)?,
        };
        Ok(held.map(StoredParts::flat))
    }

    fn place(&self, subtree: &Prefix, key: &[u8], location: Location) {
        if let Some(at) = handle(location) {
            self.txn.place(Subtree::new(*subtree), key, at);
        }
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

    fn tell_host(&self, subtree: &Prefix, host: &dyn Fn() -> Option<LigninHosted>) -> bool {
        self.txn.tell_host(Subtree::new(*subtree), || {
            host().map(|host| HostName {
                subtree: Subtree::new(host.subtree),
                key: host.key.into(),
                position: host.position,
            })
        })
    }

    fn tell_host_from(
        &self,
        subtree: &Prefix,
        own: &Prefix,
        host: &dyn Fn() -> Option<LigninHosted>,
    ) -> bool {
        let own = Some(Subtree::new(*own));
        self.txn.tell_host_from(Subtree::new(*subtree), own, || {
            host().map(|host| HostName {
                subtree: Subtree::new(host.subtree),
                key: host.key.into(),
                position: host.position,
            })
        })
    }

    fn subtree(&self, subtree: &Prefix) -> Result<Option<LigninEntry>, Error> {
        let pages = Under(self.pages()?);
        let entered = (self.txn).entry(&pages, Subtree::new(*subtree))?;
        Ok(match entered {
            Entered::Pages => return page_entry(&*pages.0, subtree),
            Entered::Nothing => None,
            Entered::This {
                tree_type,
                host,
                root_key,
            } => Some(LigninEntry {
                root_key,
                tree_type,
                host: host.map(|host| LigninHosted {
                    subtree: *host.subtree.as_bytes(),
                    key: host.key.into_vec(),
                    position: host.position,
                }),
            }),
        })
    }

    fn record(
        &self,
        keyspace: Keyspace,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let unit = Unit::new(column(keyspace), Subtree::new(*subtree));
        loop {
            let pages = Under(self.pages()?);
            let view = self.txn.version();
            let held = match self.txn.flat(&pages, unit, key)? {
                Flat::Held(held) => held.map(|value| value.to_vec()),
                Flat::Pages(prefix) => page_record(&*pages.0, keyspace, prefix.as_bytes(), key)?,
            };
            // A key of the data column holds one record: where no flat
            // record is under it, a node can be. Both are asked of one
            // view and its pages: a commit between the two can make the
            // node a flat record, and each half would then miss it.
            //
            // A commit between the two moves the transaction onto its
            // view where that view is read over the same pages, and the
            // read asks again from the start. A hand-over between the
            // two does not move the transaction, which goes onto other
            // pages only where it takes them anew: both halves are then
            // of the view and the pages that the read began with, and
            // it answers what that view holds.
            match held {
                None if matches!(keyspace, Keyspace::Data) => {
                    let node = self.node_as_record(&pages, subtree, key)?;
                    if self.txn.version() == view {
                        return Ok(node);
                    }
                }
                held => return Ok(held),
            }
        }
    }

    fn committed_record(
        &self,
        keyspace: Keyspace,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        let unit = Unit::new(column(keyspace), Subtree::new(*subtree));
        loop {
            let pages = Under(self.pages()?);
            let view = self.txn.version();
            let held = match (self.txn).committed_flat_read(&pages, unit, key)? {
                Flat::Held(held) => held.map(|value| value.to_vec()),
                Flat::Pages(prefix) => page_record(&*pages.0, keyspace, prefix.as_bytes(), key)?,
            };
            // As in [`Self::record`]: both halves of one view and its
            // pages, asked again where a commit moved the view between
            // them.
            match held {
                None if matches!(keyspace, Keyspace::Data) => {
                    let node = self.committed_node_as_record(&pages, subtree, key)?;
                    if self.txn.version() == view {
                        return Ok(node);
                    }
                }
                held => return Ok(held),
            }
        }
    }

    /// A write that is made at once, of which no handle is told: a
    /// value that it states is dated at nothing.
    fn apply(&self, write: &Write) -> Result<Written, Error> {
        self.apply_read_at(write, None)
    }

    /// A write that is made at once is applied by key. A node that
    /// keeps its value takes the value that the transaction has under
    /// its key now, which this operation reads, and which the put is
    /// dated by. A value that it states over a node that hosts is dated
    /// at `opened`, the stamp that the handle which makes the write was
    /// opened under, as the oldest stamp of the handles of a batch
    /// dates one of a batch (`transactions.md` CF9).
    fn apply_read_at(&self, write: &Write, opened: Option<(u64, u64)>) -> Result<Written, Error> {
        if self.read_only {
            return Err(read_only("a write"));
        }
        check_whole(write, |subtree| Access::subtree(self, subtree))?;
        let stamp = self.txn.stamp();
        let mut held: BTreeMap<(Subtree, Vec<u8>), Vec<u8>> = BTreeMap::new();
        for merk in &write.merks {
            let keeps = |node: &&super::access::NodeWrite| matches!(node.value, ValueWrite::Kept);
            for node in merk.nodes.iter().filter(keeps) {
                let read = Access::node(self, &merk.subtree, &node.key, None, true)?;
                if let Some(value) = read.and_then(|node| node.value) {
                    held.insert((Subtree::new(merk.subtree), node.key.to_vec()), value);
                }
            }
        }
        let kept = |subtree: Subtree, key: &[u8]| {
            let bytes = held.get(&(subtree, key.to_vec()))?;
            Some(Kept {
                bytes,
                read: None,
                stamp: Some(stamp),
            })
        };
        let staged = Staged {
            stamp: None,
            oldest: opened,
            kept: &kept,
            made: &|_, _| false,
            tight: false,
        };
        let held = self.pages()?;
        let pages: &dyn Base = &*held;
        with_write(write, |batch, _| {
            let applied = self.txn.apply(batch, &staged, pages).map_err(fault)?;
            let mut handles = applied
                .nodes
                .into_iter()
                .map(|at| Some(Location::at(at.carried())));
            let locations = (batch.merks.iter())
                .map(|merk| handles.by_ref().take(merk.nodes.len()).collect())
                .collect();
            Ok(Written {
                locations,
                ..Written::default()
            })
        })
    }

    fn apply_parts(
        &self,
        parts: &[&dyn BatchPart],
        enters: &[(usize, SubtreeChange)],
        entry: &mut Option<LigninEntryRefused>,
    ) -> Result<Vec<Written>, Error> {
        if self.read_only {
            return Err(read_only("the application of a batch"));
        }
        if enters.iter().any(|(part, _)| *part >= parts.len()) {
            return Err(refused("subtrees were to be entered with no batch"));
        }
        let held = self.pages()?;
        let pages: &dyn Base = &*held;
        let mut written = Vec::with_capacity(parts.len());
        for (at, part) in parts.iter().enumerate() {
            // The subtrees that are entered or stated anew with this
            // batch, besides those it enters itself.
            let beside: Vec<SubtreeWrite<'_>> = (enters.iter())
                .filter(|(part, _)| *part == at)
                .map(|(_, change)| subtree_write(change))
                .collect();
            let held = part.held();
            let kept = |subtree: Subtree, key: &[u8]| {
                let (bytes, read, stamp) = part.kept(subtree.as_bytes(), key)?;
                Some(Kept { bytes, read, stamp })
            };
            let made = |subtree: Subtree, key: &[u8]| part.made(subtree.as_bytes(), key);
            let staged = Staged {
                stamp: held.and_then(HeldBeside::stamp),
                oldest: held.and_then(HeldBeside::oldest),
                kept: &kept,
                made: &made,
                tight: part.tight(),
            };
            written.push(part.with_batch(&mut |batch| {
                let subtrees;
                let with_them;
                let batch = match beside.is_empty() {
                    true => batch,
                    false => {
                        subtrees = with_enters(batch.subtrees, &beside);
                        with_them = Batch {
                            subtrees: &subtrees,
                            ..*batch
                        };
                        &with_them
                    }
                };
                let applied = self.txn.apply(batch, &staged, pages).map_err(|error| {
                    if let WriterError::Batch(error) = &error {
                        *entry = entry_refused(&TxnError::Batch(error.clone()));
                    }
                    fault(error)
                })?;
                let mut handles = applied
                    .nodes
                    .into_iter()
                    .map(|at| Some(Location::at(at.carried())));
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
        if self.read_only {
            return Err(read_only("the naming of a Merk in its host"));
        }
        // The writer states a Merk with the put of its host's node. A
        // naming with no such put would answer for a record that was
        // not written.
        Err(Self::does_not_take("the naming of a Merk in its host"))
    }

    fn set_pending(&self, subtree: &Prefix, key: &[u8], pending: bool) -> Result<(), Error> {
        if self.read_only {
            return Err(read_only("a pending mark"));
        }
        (self.txn).set_pending(Subtree::new(*subtree), key, pending);
        Ok(())
    }
}
