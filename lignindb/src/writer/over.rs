//! The pages of the store that keeps a node by its identity, as the
//! writer's lower side: one epoch of them, asked by prefix.
//!
//! The writer asks its pages for the Merk under a prefix
//! ([`Base`](super::Base), [`Pages`](super::Pages)). These pages name a
//! Merk by its generation and find it from what names its root: the
//! record of the element that hosts it, or its entry among the
//! namespaces. So a prefix is turned into a Merk here, once for an
//! epoch:
//!
//! - **Through its host,** where the prefix was asked with one
//!   ([`Base::hosted`](super::Base::hosted)): the Merk that the host is
//!   in is found first, the host's record in it by its key, and the
//!   Merk at the host's position in that record. Which element hosts a
//!   prefix is kept for every epoch of a session ([`Hosts`]): the
//!   element stays where it is while the pages change under it.
//! - **By its entry among the namespaces,** for a prefix that came with
//!   no host: the root Merk, a Merk that no element hosts, and a
//!   subtree under an element that is no tree.
//!
//! A prefix that an element hosts and that comes with no host cannot be
//! found: the pages have no list of hosted Merks by prefix. Where its
//! namespace has an entry, because it holds flat records, the question
//! is refused by name. Where it has none, the pages answer that nothing
//! is entered there, which is true of every prefix that no caller has
//! told a host for only if callers tell hosts.
//!
//! # A place that does not hold
//!
//! A node is asked with its identity and the place it was last seen at.
//! The record at that place is the node's only if it has that identity.
//! Where it has not, the node has the place that the hand-over which
//! made this epoch gave it, and where that gave it none, the node is
//! looked for by its key from the root of its Merk and taken only where
//! the record under the key has the identity. So a place that does not
//! hold is found out in every build, and never followed.
//!
//! # What is refused by name
//!
//! Every subtree below a Merk ([`Base::below`](super::Base::below)),
//! which a move asks for.
//!
//! # The nearest subtree in the order of the prefixes
//!
//! A cursor that steps from no key asks for it
//! ([`Pages::neighbour`](super::Pages::neighbour)). These pages have no
//! such order. They answer that they know of no subtree besides those
//! the session knows, which holds while everything in them was handed
//! over by that session.

use std::{
    collections::HashMap,
    ops::Bound,
    sync::{Arc, Mutex, PoisonError},
};

use lignin_format::v2::{
    rows::{Column as RowColumn, Row},
    Columns, Generation, HostedMerk, NodePlace, PageNumber,
};
use lignin_store::v2::Pages as StorePages;
use lignin_tree::layer::{
    Below, Brought, Changed, Handle, Hash, HostedBelow, Hosts as Hosting, Identity, Link, Ordered,
    Record, Side, UnderBelow,
};
use lignin_tree::layer::{Spare, Value};
use lignin_tree::maker::group::Named;

use super::{
    lower::{Child, Hosted, Lower, LowerError, Made, Node},
    stands::{PagesEntry, PagesHosted, PagesMerk},
    Base, Pages, WriterError,
};
use crate::txn::{Column, HostName, Subtree, Unit};

/// Which element hosts a prefix, as the callers of a session told it:
/// `None` for a prefix that was asked for with no host. An epoch has
/// its own: the place of a Merk among those that its element hosts is
/// of the record of that element as the epoch has it.
#[derive(Debug, Default)]
pub struct Hosts(Mutex<Ordered<Option<HostName>>>);

impl Hosts {
    /// What was told so far, for the epoch that a hand-over makes. The
    /// two share it until one of them is told something else.
    #[must_use]
    pub fn for_the_next_epoch(&self) -> Self {
        let hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Self(Mutex::new(hosts.clone()))
    }

    fn of(&self, subtree: Subtree) -> Option<Option<HostName>> {
        let hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.get(subtree.as_bytes()).cloned()
    }

    /// Says that `host` hosts `subtree`. A host that was told before
    /// stays where the new one is none.
    pub fn tell(&self, subtree: Subtree, host: Option<HostName>) {
        let mut hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match (hosts.get(subtree.as_bytes()), &host) {
            (Some(Some(_)), None) => {}
            (Some(told), _) if *told == host => {}
            _ => {
                hosts.insert(subtree.as_bytes(), host);
            }
        }
    }
}

/// What the caller of a session knows of the tree types, which pages
/// that name a Merk by its generation keep one byte of.
pub trait TreeTypes: Send + Sync {
    /// Whether a tree type that begins with `kind` has a parameter: a
    /// second byte, which the element that hosts the tree says.
    fn has_parameter(&self, kind: u8) -> bool;

    /// The bytes of the tree type that the element with the bytes
    /// `value` gives the Merk at `position` among those it hosts, or
    /// `None` where the bytes are no element or the element hosts no
    /// Merk there.
    fn of_element(&self, value: &[u8], position: u8) -> Option<Vec<u8>>;

    /// The position that the subtree under `of` has among those that
    /// the element with the bytes `value` hosts, where `own` is the
    /// subtree of the element's own path: `None` where the bytes are no
    /// element, and where the element hosts no such subtree.
    fn place(&self, value: &[u8], own: &[u8; 32], of: &[u8; 32]) -> Option<u8>;
}

/// A Merk as one epoch of the pages has it under a prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Found {
    generation: Generation,
    tree_type: u8,
    /// The parameter of its tree type, where that type has one and the
    /// element of its host gives the Merk this type.
    parameter: Option<u8>,
    /// The columns that hold records of its namespace, where an entry
    /// among the namespaces names it.
    columns: Columns,
    root: Option<NodePlace>,
    unlinked: bool,
    own_value_pages: bool,
}

impl Found {
    const fn hosted(merk: &HostedMerk) -> Self {
        Self {
            generation: merk.generation,
            tree_type: merk.tree_type,
            parameter: None,
            columns: Columns::NONE,
            root: merk.root,
            unlinked: merk.unlinked,
            own_value_pages: merk.own_value_pages,
        }
    }
}

/// What a host's record says of the subtree at one of its positions.
enum At {
    /// No node under the host's key, or no Merk at the position: a
    /// subtree under the prefix is one that no element hosts.
    Nothing,
    /// The element is no tree, and a subtree hangs under it.
    Under,
    Merk(Found),
}

/// One epoch of pages that name a Merk by its generation, as a session
/// holds it under a view: what the writer asks of its pages, with a
/// node as the reader of those pages shows it, and what the commits
/// over it are sealed over where pages are made of them.
pub trait Epoch:
    Base + Pages<Node = Node, Error = WriterError> + Below<Error = String> + Send + Sync
{
}

impl<T> Epoch for T where
    T: Base + Pages<Node = Node, Error = WriterError> + Below<Error = String> + Send + Sync
{
}

/// One epoch of the pages under a writer.
pub struct Over<P, M> {
    pages: P,
    made: M,
    flat_root: Option<PageNumber>,
    hosts: Arc<Hosts>,
    /// The byte that stands for no tree type, where the epoch was told:
    /// a Merk that the pages name with it is answered with no bytes.
    no_tree_type: Option<u8>,
    /// What the session's caller knows of the tree types, where the
    /// epoch was told.
    types: Option<Arc<dyn TreeTypes>>,
    /// What this epoch has under each prefix that was asked.
    found: Mutex<HashMap<Subtree, Option<Found>>>,
}

impl<P, M> std::fmt::Debug for Over<P, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Over")
            .field("flat_root", &self.flat_root)
            .finish_non_exhaustive()
    }
}

fn said(error: LowerError) -> String {
    error.to_string()
}

fn refused(error: String) -> WriterError {
    WriterError::Base(error)
}

/// The key of a flat row's unit, without the record's own key.
fn head(unit: Unit, generation: Generation) -> Result<Vec<u8>, String> {
    let row = Row::Record {
        column: match unit.column {
            Column::Data => RowColumn::Data,
            Column::Aux => RowColumn::Aux,
            Column::Roots => RowColumn::Roots,
            Column::Meta => RowColumn::Meta,
        },
        prefix: unit.subtree.as_bytes(),
        generation,
        key: &[],
    };
    row.key().map_err(|fault| fault.to_string())
}

/// The key of the flat row under `key` in `unit`, of the Merk
/// `generation`.
pub(super) fn row_key(unit: Unit, generation: Generation, key: &[u8]) -> Result<Vec<u8>, String> {
    let mut row = head(unit, generation)?;
    row.extend_from_slice(key);
    Ok(row)
}

/// The least key that is above every key which begins with `head`, or
/// `None` where there is none.
pub(super) fn past(head: &[u8]) -> Option<Vec<u8>> {
    let mut past = head.to_vec();
    while let Some(last) = past.pop() {
        if last < u8::MAX {
            past.push(last + 1);
            return Some(past);
        }
    }
    None
}

impl<P: StorePages, M: Made> Over<P, M> {
    /// The epoch that `pages` are, whose flat tree has the root
    /// `flat_root`, with the hashes that `made` makes and the hosts
    /// that the session's callers told.
    pub fn new(pages: P, flat_root: Option<PageNumber>, made: M, hosts: Arc<Hosts>) -> Self {
        Self {
            pages,
            made,
            flat_root,
            hosts,
            no_tree_type: None,
            types: None,
            found: Mutex::default(),
        }
    }

    /// The epoch, told what its session's caller knows of the tree
    /// types: a Merk whose tree type has a parameter is answered with
    /// the bytes that the element of its host gives it, and with its
    /// one byte under an element that gives it another type or none.
    #[must_use]
    pub fn with_tree_types(mut self, types: Option<Arc<dyn TreeTypes>>) -> Self {
        self.types = types;
        self
    }

    /// The epoch, told the byte that stands for no tree type
    /// ([`Session::with_no_tree_type`](super::Session::with_no_tree_type)).
    #[must_use]
    pub const fn naming_no_tree_type(mut self, byte: Option<u8>) -> Self {
        self.no_tree_type = byte;
        self
    }

    /// The bytes of the tree type of `found`: the byte that the pages
    /// keep, with its parameter where it has one.
    fn tree_type(&self, found: &Found) -> Vec<u8> {
        if self.no_tree_type == Some(found.tree_type) {
            return Vec::new();
        }
        let mut bytes = vec![found.tree_type];
        bytes.extend(found.parameter);
        bytes
    }

    /// The parameter that the element of `node` gives the Merk at
    /// `position`, whose tree type the pages keep as `kind`: `None`
    /// where that type has none, and where the element gives the Merk
    /// another type or hosts none there.
    fn parameter_of(&self, node: &Node, position: u8, kind: u8) -> Result<Option<u8>, String> {
        let Some(types) = self
            .types
            .as_ref()
            .filter(|types| types.has_parameter(kind))
        else {
            return Ok(None);
        };
        let whole = self.lower().at(node.place, node.identity, true);
        let Some(value) = whole.map_err(said)?.and_then(|node| node.value) else {
            return Ok(None);
        };
        let given = types.of_element(&value, position);
        Ok(given.and_then(|bytes| match bytes[..] {
            [first, parameter] if first == kind => Some(parameter),
            _ => None,
        }))
    }

    /// The pages.
    pub const fn pages(&self) -> &P {
        &self.pages
    }

    /// The hosts that the callers of the session told.
    pub const fn hosts(&self) -> &Arc<Hosts> {
        &self.hosts
    }

    fn lower(&self) -> Lower<'_, P, &M> {
        Lower::new(&self.pages, &self.made)
    }

    /// The Merk that this epoch has under `subtree`.
    fn merk(&self, subtree: Subtree) -> Result<Option<Found>, String> {
        let known = |found: &Mutex<HashMap<Subtree, Option<Found>>>| {
            let found = found.lock().unwrap_or_else(PoisonError::into_inner);
            found.get(&subtree).copied()
        };
        if let Some(found) = known(&self.found) {
            return Ok(found);
        }
        let below = match self.hosts.of(subtree) {
            Some(Some(host)) => match self.at(&host, None)? {
                At::Nothing | At::Under => self.among_namespaces(subtree, true)?,
                At::Merk(below) => Some(below),
            },
            Some(None) | None => self.among_namespaces(subtree, false)?,
        };
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(*found.entry(subtree).or_insert(below))
    }

    /// The Merk under `subtree` by its entry among the namespaces. An
    /// entry of a namespace that an element hosts answers only where
    /// the host is known to be an element that is no tree. With
    /// `under`, the host that was told names no Merk at the position:
    /// it is no tree, or hosts nothing there, or is no node any more.
    /// The entry of a Merk that no element hosts answers then, and no
    /// other: a Merk whose host a flat record took, under whose key a
    /// node may have been put again since.
    fn among_namespaces(&self, subtree: Subtree, under: bool) -> Result<Option<Found>, String> {
        let entry = self.lower().namespace(self.flat_root, subtree.as_bytes());
        let Some((generation, entry)) = entry.map_err(said)? else {
            return Ok(None);
        };
        match entry.unhosted {
            Some(unhosted) => Ok(Some(Found {
                generation,
                tree_type: entry.tree_type,
                parameter: None,
                columns: entry.columns,
                root: unhosted.root,
                unlinked: entry.unlinked,
                own_value_pages: unhosted.own_value_pages,
            })),
            None if under => Ok(None),
            None => Err(format!(
                "the subtree under {subtree:?} is hosted by an element, and these pages find it \
                 through that element alone: it was asked for with no host"
            )),
        }
    }

    /// The node `at.identity` wherever its record lies in this epoch:
    /// at the place it was seen at, at the place that the hand-over
    /// which made the epoch gave it, or under `key` in the Merk of
    /// `subtree`.
    fn held(
        &self,
        subtree: Subtree,
        key: &[u8],
        at: Handle,
        with_value: bool,
    ) -> Result<Option<Node>, String> {
        let lower = self.lower();
        let named = |node: Node| (*node.key == *key).then_some(node);
        if let Some(place) = at.place
            && let Some(node) = lower.at(place, at.identity, with_value).map_err(said)?
        {
            return Ok(named(node));
        }
        if let Some(place) = self.pages.moved(at.identity)
            && let Some(node) = lower.at(place, at.identity, with_value).map_err(said)?
        {
            return Ok(named(node));
        }
        let Some(root) = self.merk(subtree)?.and_then(|merk| merk.root) else {
            return Ok(None);
        };
        let found = lower.find(root, key, with_value).map_err(said)?;
        Ok(found.filter(|node| node.identity == at.identity))
    }

    /// The node under the key of `host`: it is found through `hint`
    /// where that holds, and by its key otherwise.
    fn host_node(&self, host: &HostName, hint: Option<Handle>) -> Result<Option<Node>, String> {
        let by_hint = match hint {
            Some(hint) => self.held(host.subtree, &host.key, hint, false)?,
            None => None,
        };
        match by_hint {
            Some(node) => Ok(Some(node)),
            None => match self.merk(host.subtree)?.and_then(|merk| merk.root) {
                Some(root) => self.lower().find(root, &host.key, false).map_err(said),
                None => Ok(None),
            },
        }
    }

    /// What the record of `host` says of the subtree at its position
    /// ([`Self::host_node`], [`Self::at_place`]).
    fn at(&self, host: &HostName, hint: Option<Handle>) -> Result<At, String> {
        let node = self.host_node(host, hint)?;
        self.at_place(node.as_ref(), host.position)
    }

    /// What the record `node` of a host says of the subtree at
    /// `position` among those that its element hosts.
    fn at_place(&self, node: Option<&Node>, position: u8) -> Result<At, String> {
        let Some(node) = node else {
            return Ok(At::Nothing);
        };
        Ok(match &node.hosted {
            Hosted::Nothing => At::Nothing,
            Hosted::Under => At::Under,
            Hosted::Merks(merks) => match merks.get(usize::from(position)) {
                Some(merk) => {
                    let parameter = self.parameter_of(node, position, merk.tree_type)?;
                    At::Merk(Found {
                        parameter,
                        ..Found::hosted(merk)
                    })
                }
                None => At::Nothing,
            },
        })
    }

    /// Keeps what this epoch has under `subtree`, where the record of
    /// its host says `names` of it, and answers with it.
    fn answered(&self, subtree: Subtree, names: At) -> Result<PagesHosted, String> {
        let below = match names {
            At::Nothing | At::Under => self.among_namespaces(subtree, true)?,
            At::Merk(below) => Some(below),
        };
        {
            let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            found.insert(subtree, below);
        }
        let Some(below) = below else {
            return Ok(PagesHosted::Nothing);
        };
        let (merk, root_key) = self.named(below)?;
        Ok(PagesHosted::Merk {
            root_key,
            tree_type: self.tree_type(&below),
            merk: Some(merk),
        })
    }

    /// What the pages say of the Merk `below` by its generation, and
    /// the key of its root.
    fn named(&self, below: Found) -> Result<(PagesMerk, Option<Vec<u8>>), String> {
        let root = match below.root {
            Some(place) => {
                let (identity, key) = self.lower().named_at(place).map_err(said)?;
                Some((
                    Handle {
                        identity,
                        place: Some(place),
                    },
                    key.to_vec(),
                ))
            }
            None => None,
        };
        let merk = PagesMerk {
            generation: below.generation,
            root: root.as_ref().map(|(root, _)| *root),
            unlinked: below.unlinked,
            own_value_pages: below.own_value_pages,
        };
        Ok((merk, root.map(|(_, key)| key)))
    }

    /// `node` as a record of the layer: each link with the child's
    /// identity, key and place, its own place, and its value named as
    /// the cell's, with the bytes brought along where the read took
    /// them.
    fn record_of(node: &Node) -> Record {
        let link = |child: &Child| Link {
            child: Some(child.identity),
            hint: Some(child.place),
            key: child.key.clone(),
            side: Side {
                hash: child.hash,
                heights: child.heights,
                aggregate: child.aggregate.clone(),
            },
        };
        let brought = Brought::default();
        if let Some(value) = &node.value {
            brought.keep(Arc::from(value.as_slice()));
        }
        Record {
            key: node.key.clone(),
            feature: node.feature.clone(),
            value_hash: node.value_hash,
            kv_hash: node.kv_hash,
            left: node.left.as_ref().map(link),
            right: node.right.as_ref().map(link),
            value: Value::Cell,
            value_len: node.value_len,
            cell: Some(node.place),
            brought,
            hosts: Hosting::Cell,
            changed: Changed::default(),
            other_length: false,
            spare: Spare::default(),
        }
    }
}

impl<P: StorePages + Sync, M: Made + Sync> Base for Over<P, M> {
    fn epoch(&self) -> u64 {
        self.pages.epoch().get()
    }

    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        self.made.unlinked(record, value)
    }

    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<(Identity, Record)>, String> {
        let Some(root) = self.merk(subtree)?.and_then(|merk| merk.root) else {
            return Ok(None);
        };
        let found = self.lower().find(root, key, false).map_err(said)?;
        Ok(found.map(|node| (node.identity, Self::record_of(&node))))
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Option<Record>, String> {
        let held = self.held(subtree, key, at, false)?;
        Ok(held.map(|node| Self::record_of(&node)))
    }

    fn at(&self, at: Handle) -> Result<Option<Record>, String> {
        let Some(place) = at.place else {
            return Ok(None);
        };
        let node = self.lower().at(place, at.identity, false).map_err(said)?;
        Ok(node.map(|node| Self::record_of(&node)))
    }

    fn hosts_at(&self, at: Handle) -> Result<Option<Vec<Generation>>, String> {
        let Some(place) = at.place else {
            return Ok(None);
        };
        let hosted = self.lower().hosted_at(place, at.identity).map_err(said)?;
        Ok(hosted.map(|hosted| match hosted {
            Hosted::Merks(merks) => merks.iter().map(|merk| merk.generation).collect(),
            Hosted::Nothing | Hosted::Under => Vec::new(),
        }))
    }

    fn kv_hash(&self, key: &[u8], value_hash: &Hash) -> Option<Hash> {
        Some(self.made.kv_hash(key, value_hash))
    }

    fn value(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Vec<u8>, String> {
        match self
            .held(subtree, key, at, true)?
            .and_then(|node| node.value)
        {
            Some(value) => Ok(value),
            None => Err(format!(
                "the pages hold no node {} under the key that its value was asked by",
                at.identity
            )),
        }
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(merk) = self.merk(unit.subtree)? else {
            return Ok(None);
        };
        let mut row = head(unit, merk.generation)?;
        row.extend_from_slice(key);
        self.lower().row(self.flat_root, &row).map_err(said)
    }

    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let Some(merk) = self.merk(unit.subtree)? else {
            return Ok(Vec::new());
        };
        let head = head(unit, merk.generation)?;
        let mut from = head.clone();
        from.extend_from_slice(start);
        let (lower, mut keys) = (self.lower(), Vec::new());
        let mut bound = Bound::Included(from);
        loop {
            let asked = match &bound {
                Bound::Included(key) => Bound::Included(key.as_slice()),
                Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
                Bound::Unbounded => Bound::Unbounded,
            };
            let row = lower.row_beside(self.flat_root, asked, false, false);
            let Some((row, _)) = row.map_err(said)? else {
                return Ok(keys);
            };
            let Some(own) = row.strip_prefix(&head[..]) else {
                return Ok(keys);
            };
            if end.is_some_and(|end| own >= end) {
                return Ok(keys);
            }
            keys.push(own.to_vec());
            bound = Bound::Excluded(row);
        }
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        let Some(below) = self.merk(subtree)? else {
            return Ok(None);
        };
        let (merk, root_key) = self.named(below)?;
        Ok(Some(PagesEntry {
            id: 0,
            above: Vec::new(),
            tree_type: self.tree_type(&below),
            host: self.hosts.of(subtree).flatten(),
            root_key,
            merk: Some(merk),
        }))
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, String> {
        self.hosts.tell(subtree, Some(host.clone()));
        let names = self.at(host, at)?;
        self.answered(subtree, names)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, String> {
        let Some(types) = self.types.as_ref() else {
            return Ok(None);
        };
        let node = self.host_node(host, at)?;
        // The element is read where its cell names a Merk at all: the
        // place of the subtree is the element's to say, and is that of
        // this epoch's record of it.
        let place = match &node {
            Some(node) if matches!(node.hosted, Hosted::Merks(_)) => {
                let whole = self.lower().at(node.place, node.identity, true);
                let value = whole.map_err(said)?.and_then(|node| node.value);
                value.and_then(|value| types.place(&value, own.as_bytes(), subtree.as_bytes()))
            }
            _ => None,
        };
        let names = match place {
            Some(position) => {
                let placed = HostName {
                    position,
                    ..host.clone()
                };
                self.hosts.tell(subtree, Some(placed));
                self.at_place(node.as_ref(), position)?
            }
            None => At::Nothing,
        };
        Ok(Some((place, self.answered(subtree, names)?)))
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, String> {
        let by_hint = match at {
            Some(at) => self.held(host.subtree, &host.key, at, false)?,
            None => None,
        };
        let node = match by_hint {
            Some(node) => Some(node),
            None => match self.merk(host.subtree)?.and_then(|merk| merk.root) {
                Some(root) => self.lower().find(root, &host.key, false).map_err(said)?,
                None => None,
            },
        };
        Ok(match node.map(|node| node.hosted) {
            None | Some(Hosted::Nothing) => false,
            Some(Hosted::Under) => true,
            Some(Hosted::Merks(merks)) => merks.len() > usize::from(host.position),
        })
    }

    fn told(&self, subtree: Subtree, host: &HostName) {
        self.hosts.tell(subtree, Some(host.clone()));
    }

    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        Err(format!(
            "what is entered below the subtree under {subtree:?} is not listed by these pages: a \
             move is not taken over them"
        ))
    }
}

impl<P: StorePages + Sync, M: Made + Sync> Below for Over<P, M> {
    type Error = String;

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn hosted(&self, host: Identity, at: NodePlace) -> Result<Vec<HostedBelow>, String> {
        Below::hosted(&self.lower(), host, at).map_err(said)
    }

    fn follows(&self, value: &[u8], value_hash: &Hash) -> bool {
        Below::follows(&self.lower(), value, value_hash)
    }

    fn goes_without(&self, identity: Identity, at: NodePlace) -> Result<bool, String> {
        Below::goes_without(&self.lower(), identity, at).map_err(said)
    }

    fn under(&self, prefix: &[u8; 32]) -> Result<Option<UnderBelow>, String> {
        let Some(found) = self.merk(Subtree::new(*prefix))? else {
            return Ok(None);
        };
        let root = match found.root {
            Some(place) => Some(Named {
                identity: self.lower().named_at(place).map_err(said)?.0,
                at: Some(place),
            }),
            None => None,
        };
        Ok(Some(UnderBelow {
            generation: found.generation,
            tree_type: found.tree_type,
            columns: found.columns,
            unlinked: found.unlinked,
            root,
            own_value_pages: found.own_value_pages,
        }))
    }
}

impl<P: StorePages + Sync, M: Made + Sync> Pages for Over<P, M> {
    type Node = Node;
    type Error = WriterError;

    fn epoch(&self) -> u64 {
        self.pages.epoch().get()
    }

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<Node>, WriterError> {
        // The hint says where the caller last saw a node under the key.
        // Where that node is the one under the key still, it is found
        // by the hint; another node may stand under the key since, and
        // a read by key answers with the node that is there.
        if let Some(hint) = hint
            && let Some(node) = (self.held(subtree, key, hint, with_value)).map_err(refused)?
        {
            return Ok(Some(node));
        }
        let Some(root) = self
            .merk(subtree)
            .map_err(refused)?
            .and_then(|merk| merk.root)
        else {
            return Ok(None);
        };
        let found = self.lower().find(root, key, with_value);
        found.map_err(|error| refused(said(error)))
    }

    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Handle>, WriterError> {
        let Some(place) = self
            .merk(subtree)
            .map_err(refused)?
            .and_then(|merk| merk.root)
        else {
            return Ok(None);
        };
        let named = self.lower().named_at(place);
        let (identity, root_key) = named.map_err(|error| refused(said(error)))?;
        Ok((*root_key == *key).then_some(Handle {
            identity,
            place: Some(place),
        }))
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        Base::entry(self, subtree).map_err(refused)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, WriterError> {
        Base::hosted(self, subtree, host, at).map_err(refused)
    }

    fn hosts_any(&self, host: &HostName, at: Option<Handle>) -> Result<bool, WriterError> {
        Base::hosts_any(self, host, at).map_err(refused)
    }

    fn hosted_beside(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
        own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, WriterError> {
        Base::hosted_beside(self, subtree, host, at, own).map_err(refused)
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let Some(root) = self
            .merk(subtree)
            .map_err(refused)?
            .and_then(|merk| merk.root)
        else {
            return Ok(None);
        };
        let beside = self.lower().beside(root, from, back);
        beside.map_err(|error| refused(said(error)))
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        let Some(merk) = self.merk(unit.subtree).map_err(refused)? else {
            return Ok(None);
        };
        let head = head(unit, merk.generation).map_err(refused)?;
        let with = |key: &[u8]| [&head[..], key].concat();
        // The whole unit lies from its head to before the next head.
        let asked = match (from, back) {
            (Bound::Included(key), _) => Bound::Included(with(key)),
            (Bound::Excluded(key), _) => Bound::Excluded(with(key)),
            (Bound::Unbounded, false) => Bound::Included(head.clone()),
            (Bound::Unbounded, true) => match past(&head) {
                Some(past) => Bound::Excluded(past),
                None => Bound::Unbounded,
            },
        };
        let asked = match &asked {
            Bound::Included(key) => Bound::Included(key.as_slice()),
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let row = self.lower().row_beside(self.flat_root, asked, back, false);
        let row = row.map_err(|error| refused(said(error)))?;
        Ok(row.and_then(|(row, _)| row.strip_prefix(&head[..]).map(<[u8]>::to_vec)))
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        // These pages have no order of the prefixes: a Merk is found
        // through its host. They begin with no page and take what the
        // session hands over, so every subtree in them was entered
        // through the session, which keeps the subtrees it entered and
        // read in that order (`Session::seen_beside`, and what stands
        // under the prefixes of a view) and asks them first. So the
        // pages know of none besides. Pages that are opened with a
        // store in them have to answer this from the store.
        let _ = (column, from, back);
        Ok(None)
    }

    fn handle(&self, node: &Node) -> Option<Handle> {
        Some(Handle {
            identity: node.identity,
            place: Some(node.place),
        })
    }

    fn record(&self, key: &[u8], node: &Node) -> Option<Record> {
        (*node.key == *key).then(|| Self::record_of(node))
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
