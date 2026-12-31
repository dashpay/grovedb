//! The lower half of the reader on a view that reads by key: a write
//! transaction, read from outside every scope, and the scope of a writer.
//!
//! Such a view reads its own writes and otherwise the committed state of
//! the moment of each read (`transactions.md` RD3, RD4), and a node of it
//! is read by its key, with where its cell was last seen as a hint. A
//! transaction that a commit has met serves its records by key (WT7b), and
//! so does a scope whose writes are not laid out. So a node is named here
//! by its key and that hint, and is read through the calls that a handle
//! of Merk reads by (`Access`): the node, and the key of each child from
//! the child's cell. No node of Merk is built.
//!
//! It reads the unlinked records of a subtree as that view shows them, as
//! nodes. What it leaves to Merk's path ([`Stop::Passed`]): a read that
//! comes to a flat record, and a Merk that an element hosts beside its
//! first.

use std::rc::Rc;

use grovedb_storage::prefix::build_prefix;

use super::{
    super::{
        access::{
            read_by_key, Access, Child, Location, Prefix, Seek, StoredNode, StoredParts, Walk,
        },
        hash::refuse_stale,
        left::Left,
        place::{Line, Marked},
        record_len, refused, LigninHosted, LigninView,
    },
    pages::FLAT_RECORDS,
    seam::{Answer, HashOf, Lower, Names, Record, Row, Rule, Span, Stop, Visit},
};
use crate::{
    cost_model::Keyspace, merk::defaults::ROOT_KEY_KEY, tree::AggregateData, CryptoHash, Error,
    TreeFeatureType,
};

/// The prefix of the subtree that no element hosts.
const BASE: Prefix = [0; 32];

/// A Merk that an element hosts beside its first: a secondary of an
/// indexed tree.
pub const SECONDARY: Rule = Rule("a Merk that an element hosts beside its first");

/// The name of a Merk on a view that reads by key: the prefix of its
/// subtree.
#[derive(Debug, Clone, Copy)]
pub struct KeyedMerk {
    prefix: Prefix,
}

/// The name of a node on a view that reads by key: its key, and where its
/// cell was last seen.
#[derive(Debug, Clone)]
pub struct KeyedLink {
    key: Vec<u8>,
    hint: Option<Location>,
}

#[derive(Debug)]
struct Read {
    key: Vec<u8>,
    node: StoredParts,
}

/// The record of a node on a view that reads by key: the node as the view
/// showed it, with the key of each child.
#[derive(Debug, Clone)]
pub struct KeyedRecord(Rc<Read>);

impl KeyedRecord {
    fn new(key: &[u8], node: StoredNode) -> Self {
        Self(Rc::new(Read {
            key: key.to_vec(),
            node: *node,
        }))
    }

    fn link(&self, left: bool) -> Option<&super::super::access::StoredLink> {
        match left {
            true => self.0.node.left.as_ref(),
            false => self.0.node.right.as_ref(),
        }
    }
}

impl Record for KeyedRecord {
    type Link = KeyedLink;

    fn key(&self) -> &[u8] {
        &self.0.key
    }

    fn value_len(&self) -> u32 {
        self.0.node.value_len
    }

    fn record_len(&self) -> Result<usize, Error> {
        record_len(&self.0.node)
    }

    fn feature(&self) -> Result<TreeFeatureType, Error> {
        Ok(self.0.node.feature)
    }

    fn is_plain(&self) -> bool {
        matches!(self.0.node.feature, TreeFeatureType::BasicMerkNode)
    }

    fn child(&self, left: bool) -> Option<KeyedLink> {
        let link = self.link(left)?;
        Some(KeyedLink {
            // A record is made with the key of each child.
            key: link.key.clone().unwrap_or_default(),
            hint: link.location,
        })
    }

    fn has_child(&self, left: bool) -> bool {
        self.link(left).is_some()
    }

    fn child_aggregate(&self, left: bool) -> Result<Option<AggregateData>, Error> {
        Ok(self.link(left).map(|link| link.aggregate))
    }
}

/// A walk of the keys of a Merk on a view that reads by key: a cursor of
/// the view over the nodes of the Merk, which keeps the committed state of
/// the moment it was opened, and what it knows of the marks of flat drops.
pub struct KeyedKeys<'v> {
    walk: Box<dyn Walk + 'v>,
    left: Option<Left>,
}

impl std::fmt::Debug for KeyedKeys<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyedKeys").finish_non_exhaustive()
    }
}

/// The lower half of the reader on a view that reads by key.
pub struct Keyed<'v> {
    access: &'v (dyn Access + 'v),
    /// The value that was last read apart from its node.
    value: Vec<u8>,
    /// The subtree whose aux keyspace keeps the marks of flat drops, where
    /// the lower half was told one ([`Self::left_behind_in`]).
    left_behind: Option<Prefix>,
}

impl std::fmt::Debug for Keyed<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyed").finish_non_exhaustive()
    }
}

impl<'v> Keyed<'v> {
    /// The lower half on `view`.
    pub fn new(view: LigninView<'v>) -> Self {
        Self {
            access: view.0,
            value: Vec::new(),
            left_behind: None,
        }
    }

    /// The same lower half, which counts beside a Merk what flat drops
    /// left behind, by the marks kept in the aux keyspace of `home`, as a
    /// cursor of a handle that was told the same does
    /// (`LigninNodeStore::left_behind_in`).
    #[must_use]
    pub fn left_behind_in(mut self, home: Prefix) -> Self {
        self.left_behind = Some(home);
        self
    }

    /// Tells the view the element that hosts the Merk at `path`, whose
    /// prefix is `prefix`, and those of the Merks above it for as long
    /// as the view takes what it is told (`LigninView::tell_host`): a
    /// view that finds a Merk through the record of its host is asked
    /// for it by its prefix next, and has to have heard of the host by
    /// then. A view that takes nothing is asked nothing more, and no
    /// prefix above is worked out for it.
    fn tell<S: AsRef<[u8]>>(&self, path: &[S], prefix: Prefix) {
        let (mut path, mut of) = (path, prefix);
        while let Some((key, parent)) = path.split_last() {
            let above = std::cell::Cell::new(None);
            let taken = self.access.tell_host(&of, &|| {
                let host = build_prefix(parent.into()).value;
                above.set(Some(host));
                Some(LigninHosted {
                    subtree: host,
                    key: key.as_ref().to_vec(),
                    position: 0,
                })
            });
            let Some(host) = above.take().filter(|_| taken) else {
                return;
            };
            (path, of) = (parent, host);
        }
    }

    /// A walk of the keys of the subtree `prefix`.
    pub(in crate::store::lignin) fn keys_of(&self, prefix: Prefix) -> Result<KeyedKeys<'v>, Stop> {
        let access: &'v (dyn Access + 'v) = self.access;
        Ok(KeyedKeys {
            walk: access.cursor(&prefix)?,
            left: Left::of(self.left_behind, Keyspace::Data, &prefix),
        })
    }

    /// The node under `key` of `prefix` with the key of each child in its
    /// link, as a handle of Merk loads it (`LigninNodeStore::load`): the
    /// children are read through the location of the node's cell, in
    /// operations of their own, and the node is read again where that
    /// location has ended by then.
    fn load(
        &self,
        prefix: &Prefix,
        key: &[u8],
        mut hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<KeyedRecord>, Stop> {
        'node: loop {
            let Some(mut node) = self.access.node(prefix, key, hint, with_value)? else {
                return Ok(None);
            };
            if node.record.is_some() {
                return Err(Stop::Passed(FLAT_RECORDS));
            }
            refuse_stale(node.stale)?;
            hint = None;
            let parent = node.location;
            for (left, link) in [(true, &mut node.left), (false, &mut node.right)] {
                let Some(link) = link.as_mut().filter(|link| link.key.is_none()) else {
                    continue;
                };
                let parent =
                    parent.ok_or(Error::CorruptedState("a cell was read with no location"))?;
                match self.access.child(prefix, parent, left)? {
                    Child::Stale => continue 'node,
                    Child::ByKey => return Err(read_by_key().into()),
                    Child::Missing => return Err(refused("a link leads to no node").into()),
                    Child::Found { key, location } => {
                        link.location = location;
                        link.key = Some(key);
                    }
                }
            }
            return Ok(Some(KeyedRecord::new(key, node)));
        }
    }
}

impl<'v> Lower for Keyed<'v> {
    type Keys = KeyedKeys<'v>;
    type Link = KeyedLink;
    type Merk = KeyedMerk;
    type Record = KeyedRecord;

    fn base(&mut self) -> Result<KeyedMerk, Stop> {
        Ok(KeyedMerk { prefix: BASE })
    }

    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        Ok(self.access.record(Keyspace::Roots, &BASE, ROOT_KEY_KEY)?)
    }

    fn at<S: AsRef<[u8]>>(&mut self, path: &[S]) -> Result<Option<KeyedMerk>, Stop> {
        let prefix = build_prefix(path.into()).value;
        self.tell(path, prefix);
        Ok(Some(KeyedMerk { prefix }))
    }

    fn hosted<S: AsRef<[u8]>>(
        &mut self,
        _host: &KeyedRecord,
        position: usize,
        path: &[S],
    ) -> Result<KeyedMerk, Stop> {
        if position != 0 {
            return Err(Stop::Passed(SECONDARY));
        }
        let prefix = build_prefix(path.into()).value;
        self.tell(path, prefix);
        Ok(KeyedMerk { prefix })
    }

    fn root(&mut self, merk: &KeyedMerk) -> Result<Option<KeyedLink>, Stop> {
        let entry = self.access.subtree(&merk.prefix)?;
        Ok(entry
            .and_then(|entry| entry.root_key)
            .map(|key| KeyedLink { key, hint: None }))
    }

    fn record(&mut self, merk: &KeyedMerk, link: &KeyedLink) -> Result<Answer<KeyedRecord>, Stop> {
        let record = self.load(&merk.prefix, &link.key, link.hint, false)?;
        Ok(record.map_or(Answer::Removed, Answer::Record))
    }

    fn find<S: AsRef<[u8]>>(
        &mut self,
        merk: &KeyedMerk,
        _path: &[S],
        key: &[u8],
    ) -> Result<Option<KeyedRecord>, Stop> {
        self.load(&merk.prefix, key, None, true)
    }

    fn hash(
        &mut self,
        _merk: &KeyedMerk,
        record: &KeyedRecord,
        of: HashOf,
    ) -> Result<CryptoHash, Stop> {
        match of {
            HashOf::Value => Ok(record.0.node.value_hash),
            HashOf::KeyValue => Ok(record.0.node.kv_hash),
            HashOf::Child { left } => (record.link(left).map(|link| link.hash)).ok_or_else(|| {
                Stop::Failed(refused("the hash of a child that a node does not have"))
            }),
        }
    }

    fn value<'r>(
        &'r mut self,
        merk: &KeyedMerk,
        record: &'r KeyedRecord,
    ) -> Result<&'r [u8], Stop> {
        let read = &*record.0;
        if let Some(value) = &read.node.value {
            return Ok(value);
        }
        // The value of a node that was read without it, if the node under
        // its key still has the hashes it was read with
        // (`LigninNodeStore::load_node_value`).
        let stored = (self.access).node(&merk.prefix, &read.key, read.node.location, true)?;
        let stored = stored
            .filter(|stored| stored.record.is_none())
            .ok_or_else(|| refused("a node was removed before its value was read"))?;
        refuse_stale(stored.stale)?;
        if stored.value_hash != read.node.value_hash || stored.kv_hash != read.node.kv_hash {
            return Err(refused("a node was written before its value was read").into());
        }
        self.value =
            (stored.value).ok_or(Error::CorruptedState("a node was read with no value"))?;
        Ok(&self.value)
    }

    fn keys<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&KeyedMerk>,
        path: &[S],
    ) -> Result<KeyedKeys<'v>, Stop> {
        self.keys_of(match merk {
            Some(merk) => merk.prefix,
            None => build_prefix(path.into()).value,
        })
    }

    fn values(
        &mut self,
        keys: &mut KeyedKeys<'v>,
        span: Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        let walk = &mut keys.walk;
        let mut key = Vec::new();
        let mut to = match (span.from, span.ascending) {
            (Some(from), true) => Seek::From(from),
            (Some(from), false) => Seek::Back(from),
            (None, true) => Seek::First,
            (None, false) => Seek::Last,
        };
        loop {
            if !walk.go(to, &mut key)? {
                return Ok(true);
            }
            to = match span.ascending {
                true => Seek::Next,
                false => Seek::Prev,
            };
            // A node that the transaction removed since the cursor came to
            // its key is no record of the walk.
            let Some(node) = walk.node()? else {
                continue;
            };
            if node.record.is_some() {
                return Err(Stop::Passed(FLAT_RECORDS));
            }
            refuse_stale(node.stale)?;
            let record = KeyedRecord::new(&key, node);
            if span.is_past(&key) {
                visit(Row {
                    key: &key,
                    value: None,
                    record_len: 0,
                })?;
                return Ok(false);
            }
            let value = (record.0.node.value.as_deref())
                .ok_or(Error::CorruptedState("a node was read with no value"))?;
            let row = Row {
                key: &key,
                value: Some(value),
                record_len: record.record_len()?,
            };
            if !visit(row)? {
                return Ok(false);
            }
        }
    }

    fn beside(
        &mut self,
        keys: &mut KeyedKeys<'v>,
        back: bool,
        limit: usize,
        _own: &mut dyn FnMut() -> Result<[u8; 32], Stop>,
        _names: &mut dyn Names,
    ) -> Result<usize, Stop> {
        let mut line = Marked {
            walk: &mut *keys.walk,
            left: keys.left,
        };
        Ok(line.beside(back, limit)?)
    }
}
