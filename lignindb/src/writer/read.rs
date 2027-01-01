//! How a transaction of the writer reads a node.
//!
//! A write transaction reads its own newest write of a record key, and
//! where it wrote none the committed record under the key
//! (`transactions.md` RD3, RD5). The writer holds nodes by identity. A
//! read that comes with a place of the node asks the layer for the
//! identity that the place names, and where the layer holds no entry of
//! it, the pages. That is the same answer for as long as no commit
//! outside the transaction wrote a key after the transaction first did:
//! the node it holds under a key is then the committed node of that
//! key, or one it made. A transaction that such a commit has met is
//! asked for its own write of the key before anything else.

use std::{ops::Bound, sync::Arc};

use lignin_tree::layer::{Entry, Handle, HostedRoot, Identity, Record, Value};

use super::{
    error::WriterError,
    session::{Asker, Counts, OfPages, View},
    stands::{PagesEntry, PagesHosted},
    txn::{Reading, Txn},
};
use crate::txn::{Column, HostName, Subtree, Unit};

/// The pages under a layer, as a read goes to them: one epoch of them.
pub trait Pages {
    /// Which epoch of the pages this is ([`Base::epoch`](super::Base::epoch)).
    fn epoch(&self) -> u64 {
        0
    }

    /// A node as the pages show it.
    type Node;
    /// What a read of the pages fails with.
    type Error: From<WriterError>;

    /// The node under `key` in the Merk of `subtree`: through `hint`
    /// where that is the handle of the node's cell, and by a search for
    /// the key otherwise. With its value where `with_value` asks for it.
    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<Self::Node>, Self::Error>;

    /// The cell of the root of the Merk of `subtree`, where that root is
    /// the node under `key`.
    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Handle>, Self::Error>;

    /// What the pages hold of the subtree that is entered under
    /// `subtree`, or `None` where none is entered there
    /// ([`Base::entry`](super::Base::entry)).
    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, Self::Error>;

    /// What the record of `host` says of the subtree under `subtree`
    /// ([`Base::hosted`](super::Base::hosted)).
    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, Self::Error>;

    /// Whether the cell of the node under the key of `host` names the
    /// root of a Merk at the position of `host` or at a later one
    /// ([`Base::hosts_any`](super::Base::hosts_any)).
    fn hosts_any(&self, _host: &HostName, _at: Option<Handle>) -> Result<bool, Self::Error> {
        Ok(true)
    }

    /// What the record of `host` says of the subtree under `subtree`,
    /// which its element has beside the subtree `own` of its own path
    /// ([`Base::hosted_beside`](super::Base::hosted_beside)).
    fn hosted_beside(
        &self,
        _subtree: Subtree,
        _host: &HostName,
        _at: Option<Handle>,
        _own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, Self::Error> {
        Ok(None)
    }

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under which the Merk of `subtree` has a node: what a cursor over
    /// the nodes of that Merk comes to. `None` where it has no node on
    /// that side, and where no subtree is entered under the prefix.
    fn beside(
        &self,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, Self::Error>;

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under which the pages hold a flat record of `unit`: what a cursor
    /// over the flat records of that unit comes to. `None` where they
    /// hold none on that side.
    fn flat_beside(
        &self,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, Self::Error>;

    /// The nearest subtree after `from` in the order of the prefixes,
    /// or with `back` before it, under which the pages may hold a
    /// record of `column`: a flat record of the column, and for the
    /// data column a node of a Merk. `None` where no subtree that way
    /// has either.
    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, Self::Error>;

    /// The handle of the cell of `node`.
    fn handle(&self, node: &Self::Node) -> Option<Handle>;

    /// What `node`, which was read under `key`, is as a record: each
    /// link with the child's identity, key and place, its own cell, its
    /// value named as the cell's, and the value's bytes brought along
    /// where the read took them. `None` for a node that is no cell.
    fn record(&self, key: &[u8], node: &Self::Node) -> Option<Record>;
}

/// What a transaction reads of a flat record outside the pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flat {
    /// The record as the layer holds it: `None` where it is removed,
    /// and where nothing that could hold it is entered under its
    /// prefix.
    Held(Option<Arc<[u8]>>),
    /// The layer holds nothing of it: it is what the pages have under
    /// its key in the same column of this prefix.
    Pages(Subtree),
}

/// What a read of a node found.
#[derive(Debug)]
pub enum Read<N> {
    /// No node is under the key.
    None,
    /// The node as the pages show it: the layer holds no entry of it.
    Page(N),
    /// An entry of the layer: the node's identity and its record.
    Entry(Identity, Arc<Record>),
}

impl Txn<'_> {
    /// Reads the node under `key` in the Merk of `subtree`, through
    /// `hint` where the caller has a place of the node, and gives the
    /// version the read is made at with it (`transactions.md` RD4).
    ///
    /// `host` is the element that hosts the Merk, where the caller knows
    /// it: the subtree of its Merk and its key. A read with no place asks
    /// the pages' own entry of the Merk for the root first, which answers
    /// for a Merk whose root is the one the pages have. Where it does not,
    /// the record of the host is asked, and where that states the node
    /// under `key` as the root, the node is read by its identity and no
    /// key is looked for.
    ///
    /// That order is of the pages as they are today, whose entry of a
    /// Merk costs nothing to ask. Where the place of the host is the way
    /// into a Merk and the pages keep no entry by prefix, the host's
    /// record comes first.
    ///
    /// The pages answer, their entry and their nodes, only where the Merk
    /// that stands under the prefix for this transaction is theirs
    /// (`super::stands`): a Merk that was dropped, cleared or moved away
    /// is read no more, whatever the pages hold under its prefix, and a
    /// Merk that was made again there starts with no node.
    pub fn read<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
        host: Option<(Subtree, &[u8])>,
        key: &[u8],
        hint: Option<Handle>,
        with_value: bool,
    ) -> Result<(u64, Read<P::Node>), P::Error> {
        // A transaction that a commit has met reads by record key, its
        // own newest write of the key first.
        let Reading {
            version,
            wrote,
            entered,
            pages: prefix,
            places,
            asks_host,
            moved,
        } = self.reading(pages, subtree, key)?;
        // A transaction that a commit has met does not answer for what
        // a move of it decides (`transactions.md` MV7).
        if moved {
            let refused = crate::txn::BatchError::MovedByKey { subtree };
            return Err(WriterError::Batch(refused).into());
        }
        let found = |read| Ok((version, read));
        // Nothing is entered under the prefix for this transaction: no
        // record is read there, whatever the pages hold and whatever it
        // wrote there itself (`transactions.md` CV9).
        if !entered {
            return found(Read::None);
        }
        match wrote {
            Some(None) => return found(Read::None),
            Some(Some(identity)) => {
                let Some(Entry::Record(record) | Entry::Hashes(record)) = self.node(identity)
                else {
                    return Err(WriterError::Base("a written node has no record".to_owned()).into());
                };
                return found(Read::Entry(identity, record));
            }
            None => {}
        }
        // A place names a node of the Merk that stood where the place
        // was given. Under a prefix whose Merk was dropped, cleared or
        // moved away, a place from before can name a node of that Merk
        // under the asked key (PN8): no place is followed for a Merk
        // that is not the first its prefix has had, once a name was
        // left, and the node is found by its key.
        let hint = hint.filter(|_| places);
        if let Some(hint) = hint
            && let Some(read) = self.by_handle(pages, prefix, key, hint, with_value)?
        {
            return found(read);
        }
        if places
            && let Some(placed) = self.placed(subtree, key)
            && let Some(read) = self.by_handle(pages, prefix, key, placed, with_value)?
        {
            return found(read);
        }
        let counts = self.session().counts();
        // The root of the Merk as the pages have it is named by the
        // Merk's entry there: what the transaction holds of that node
        // answers with no search. It is asked only of a Merk that the
        // pages have and that stands.
        let root = match (hint, prefix) {
            (None, Some(prefix)) => pages.root_at(prefix, key)?,
            (Some(_), _) | (None, None) => None,
        };
        let root = root.map(|root| root.identity);
        if let Some(identity) = root
            && let Some(Entry::Record(record) | Entry::Hashes(record)) =
                self.committed_node(identity)
            && *record.key == *key
        {
            Counts::add(&counts.hits);
            Counts::add(&counts.roots);
            return found(Read::Entry(identity, record));
        }
        // The pages' entry did not answer: the root of the Merk that
        // the record of its host names, as the statement of the Merk's
        // generation has it. That names the node under the root's key
        // as it is now, which answers where the key is the asked one.
        if hint.is_none()
            && let Some((host, _)) = host
            && asks_host
        {
            self.session()
                .of_pages(host, &OfPages(pages, Asker::Read))?;
        }
        if hint.is_none()
            && let Some((host, host_key)) = host
            && let Some(HostedRoot::Node(root)) = self.hosted_root(host, host_key, subtree)?
            && *root.key == *key
        {
            match self.committed_node(root.identity) {
                Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                    Counts::add(&counts.hits);
                    Counts::add(&counts.roots_by_host);
                    return found(Read::Entry(root.identity, record));
                }
                // The asked key is looked for as any other.
                Some(_) => {}
                None => {
                    let at = root.hint.map(|at| Handle::at(root.identity, at));
                    if let Some(at) = at
                        && let Some(read) = self.by_handle(pages, prefix, key, at, with_value)?
                    {
                        Counts::add(&counts.roots_by_host);
                        return found(read);
                    }
                }
            }
        }
        Counts::add(&counts.by_key);
        Counts::add(match (hint, root) {
            (Some(_), _) => &counts.by_key_lost,
            (None, Some(_)) => &counts.by_key_root,
            (None, None) => &counts.by_key_unplaced,
        });
        match self.noted_under(subtree, key)? {
            Some(None) => return found(Read::None),
            Some(Some(identity)) => {
                let Some(Entry::Record(record) | Entry::Hashes(record)) =
                    self.committed_node(identity)
                else {
                    return Err(WriterError::Base("a noted node has no record".to_owned()).into());
                };
                let place = record.cell;
                self.place(subtree, key, Handle { identity, place });
                return found(Read::Entry(identity, record));
            }
            None => {}
        }
        // The pages have the node under the key, or nobody has: what the
        // transaction holds of that node stands before the page.
        let Some(prefix) = prefix else {
            return found(Read::None);
        };
        let Some(node) = pages.node(prefix, key, None, with_value)? else {
            return found(Read::None);
        };
        let Some(at) = pages.handle(&node) else {
            return found(Read::Page(node));
        };
        self.place(subtree, key, at);
        let Some(identity) = self.session().identity_at(at)? else {
            return found(Read::None);
        };
        match self.committed_node(identity) {
            // The page was read for the search: it is not read again.
            None => {
                self.saw_in(pages, identity, key, &node);
                found(Read::Page(node))
            }
            Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                Counts::add(&counts.hits);
                found(Read::Entry(identity, record))
            }
            Some(_) => found(Read::None),
        }
    }

    /// The node under `key` by the handle `at`, if the handle still names
    /// the node of that key: `None` where the node has to be found by its
    /// key.
    fn by_handle<P: Pages>(
        &self,
        pages: &P,
        prefix: Option<Subtree>,
        key: &[u8],
        at: Handle,
        with_value: bool,
    ) -> Result<Option<Read<P::Node>>, P::Error> {
        let Some(identity) = self.session().identity_at(at)? else {
            return Ok(None);
        };
        let counts = self.session().counts();
        match self.committed_node(identity) {
            Some(Entry::Record(record) | Entry::Hashes(record)) if *record.key == *key => {
                Counts::add(&counts.hits);
                Ok(Some(Read::Entry(identity, record)))
            }
            Some(_) => Ok(None),
            None if at.has_no_cell() => Ok(None),
            None => {
                // A cell is read only of a Merk that the pages have.
                let Some(prefix) = prefix else {
                    return Ok(None);
                };
                Counts::add(&counts.misses);
                let node = pages.node(prefix, key, Some(at), with_value)?;
                // The pages answer with the node under the key. Where
                // that is another than the handle names, the handle
                // names no node of the key any more, and the node is
                // found by its key, as itself.
                let named = |node: &P::Node| {
                    let found = pages.handle(node);
                    found.is_none_or(|found| found.identity == identity)
                };
                Ok(match node {
                    Some(node) if named(&node) => {
                        self.saw_in(pages, identity, key, &node);
                        Some(Read::Page(node))
                    }
                    Some(_) => None,
                    None => Some(Read::None),
                })
            }
        }
    }

    /// Keeps what the pages have of the node `identity`, as the read
    /// `node` of it under `key` found it, with its value where the read
    /// brought that. The application of a write asks it in the place of
    /// the page; no read is answered from it.
    fn saw_in<P: Pages>(&self, pages: &P, identity: Identity, key: &[u8], node: &P::Node) {
        match self.seen(identity) {
            Some(seen) if seen.brought.get().is_some() => {}
            Some(seen) => {
                let record = pages.record(key, node);
                if let Some(value) = record.as_ref().and_then(|record| record.brought.get()) {
                    seen.brought.keep(Arc::clone(value));
                }
            }
            None => {
                if let Some(record) = pages.record(key, node) {
                    self.saw(identity, Arc::new(record));
                }
            }
        }
    }

    /// The bytes of the value of `record`, the record of the node
    /// `identity` in the layer, in the Merk of `subtree`: the bytes it
    /// states, or the value of its cell, which is read from its page
    /// once and stays with the record, and with every record that is
    /// made from it to keep the value.
    pub fn value_of<P: Pages>(
        &self,
        pages: &P,
        subtree: Subtree,
        identity: Identity,
        record: &Record,
    ) -> Result<Arc<[u8]>, P::Error> {
        self.value_over(pages, None, subtree, identity, record)
    }

    /// [`Self::value_of`], as a cursor reads the entry over the view
    /// `at` of its open, which `pages` are of: the Merk under the
    /// prefix is the one that stands there over that view, whatever
    /// the newest view has there.
    pub fn value_of_at<P: Pages>(
        &self,
        pages: &P,
        at: &Arc<View>,
        subtree: Subtree,
        identity: Identity,
        record: &Record,
    ) -> Result<Arc<[u8]>, P::Error> {
        self.value_over(pages, Some(at), subtree, identity, record)
    }

    fn value_over<P: Pages>(
        &self,
        pages: &P,
        at: Option<&Arc<View>>,
        subtree: Subtree,
        identity: Identity,
        record: &Record,
    ) -> Result<Arc<[u8]>, P::Error> {
        if let Value::Bytes(bytes) = &record.value {
            return Ok(Arc::clone(bytes));
        }
        if let Some(brought) = record.brought.get() {
            return Ok(Arc::clone(brought));
        }
        let no_value = |what: &str| P::Error::from(WriterError::Base(what.to_owned()));
        let cell = record
            .cell
            .ok_or_else(|| no_value("a kept value has no cell"))?;
        // The cell is of the Merk as the pages have it: under another
        // prefix than the Merk's own, once it was moved.
        let prefix = self.pages_prefix(pages, at, subtree)?;
        let prefix = prefix.ok_or_else(|| no_value("a kept value is of no Merk of the pages"))?;
        let at = Handle::at(identity, cell);
        let node = pages.node(prefix, &record.key, Some(at), true)?;
        // The value is the one of this node's own record.
        let node = node.filter(|node| {
            let found = pages.handle(node);
            found.is_none_or(|found| found.identity == identity)
        });
        let read = node.and_then(|node| pages.record(&record.key, &node));
        let value = read.and_then(|read| read.brought.get().cloned());
        let value = value.ok_or_else(|| no_value("a cell under the layer has no value"))?;
        record.brought.keep(Arc::clone(&value));
        Ok(value)
    }
}
