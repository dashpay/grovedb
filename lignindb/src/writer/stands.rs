//! What stands under a prefix: the Merk that is entered there, for one
//! reader.
//!
//! The rule is the one the subtree directory of the pages has
//! (`lignin_tree::directory`, "Ids, and how a lookup tells a left-over
//! entry"), kept in the layer. **Every Merk has a name**, which no other
//! Merk has had or will have: a Merk of the pages the id of its entry
//! there, and a Merk that the session made a number of the session's
//! own. **What is entered under a prefix names the Merks it is below**,
//! the outermost first. **A Merk that is dropped leaves its name**, and
//! so does one whose nodes are cleared. What is entered under a prefix
//! stands for a reader while neither its name nor a name it is below is
//! among those that were left, as that reader has them: its own, and
//! those of the view it reads.
//!
//! So a drop is one name, whatever is below the dropped Merk, and no
//! record under it is written. A reader that has no left name asks
//! nothing: without a drop, a clear or a move a prefix has had one Merk
//! only.
//!
//! The changed nodes of a Merk are kept by a generation, and its flat
//! records by one. A Merk that is made again under a prefix has others
//! than the Merk before it, so nothing that was written into that one
//! is read through it, and the pages are asked for a Merk only where
//! the one that stands is theirs.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use lignin_tree::layer::{Generation, Handle, Identity, Key, Ordered, Place, Small};

use crate::txn::{HostName, Subtree, Unit};

/// The name of a Merk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Name {
    /// A Merk of the pages: the generation that the session gives its
    /// prefix. It is one name whichever way the Merk is first seen.
    Pages(u64),
    /// A Merk that the session made.
    Made(u64),
}

impl Name {
    /// The name as the key it has among the names of a view.
    pub(super) fn bytes(self) -> [u8; 9] {
        let (kind, number) = match self {
            Self::Pages(id) => (0, id),
            Self::Made(number) => (1, number),
        };
        let mut bytes = [kind; 9];
        bytes[1..].copy_from_slice(&number.to_be_bytes());
        bytes
    }
}

/// What pages that name a Merk by its generation say of it: the pages
/// of the store that keeps a node by its identity. The generation is
/// the Merk's name there, and the session takes it for its own name of
/// the Merk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagesMerk {
    /// The generation of the Merk.
    pub generation: Generation,
    /// The root of the Merk, by its identity and the place of its
    /// record in the state that was asked, or `None` for a Merk with no
    /// node. The place is of that state alone.
    pub root: Option<Handle>,
    /// Whether the Merk holds a record that no node links.
    pub unlinked: bool,
    /// Whether every value of the Merk lies in value pages of its own.
    pub own_value_pages: bool,
}

/// What the pages hold of a subtree that is entered there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagesEntry {
    /// The id of the Merk in the pages' directory.
    pub id: u64,
    /// The ids there of the Merks it is below, the outermost first. The
    /// writer takes neither for a name: it names a Merk itself, and
    /// knows the Merks above one by the Merk that its host is in.
    pub above: Vec<u64>,
    /// The tree type, as the bytes the subtree was entered with.
    pub tree_type: Vec<u8>,
    /// The element that hosts the subtree, or `None` for a Merk that
    /// stands alone.
    pub host: Option<HostName>,
    /// The key of the root node of its Merk, or `None` for a Merk with
    /// no node and for a tree that keeps its data flat.
    pub root_key: Option<Vec<u8>>,
    /// What the pages say of the Merk by its generation, where they
    /// name a Merk so ([`PagesMerk`]): `None` for pages that keep a
    /// subtree by its prefix, whose Merk the session numbers itself.
    pub merk: Option<PagesMerk>,
}

impl PagesEntry {
    /// What the entry `entry` of the directory of the pages says.
    pub fn listed(entry: &lignin_tree::directory::Entry) -> Self {
        Self {
            id: entry.id().get(),
            above: entry.lineage().map(|id| id.get()).collect(),
            tree_type: entry.tree_type().to_vec(),
            host: entry.host().map(|host| HostName {
                subtree: Subtree::new(*host.parent),
                key: host.key.into(),
                position: host.position,
            }),
            root_key: entry.root().map(|root| root.key.to_vec()),
            merk: None,
        }
    }
}

/// What the record of a host in the pages says of the subtree at one
/// of its positions: the node's cell names the root of each Merk that
/// its element hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagesHosted {
    /// The pages have no node under the host's key, or its cell names
    /// no root at the position.
    Nothing,
    /// The Merk that the record names at the position.
    Merk {
        /// The key of its root node, or `None` for a Merk with no node,
        /// which only pages that name a Merk by its generation say.
        root_key: Option<Vec<u8>>,
        /// The tree type of the subtree, as the bytes that name it.
        tree_type: Vec<u8>,
        /// What the pages say of the Merk by its generation
        /// ([`PagesEntry::merk`]).
        merk: Option<PagesMerk>,
    },
    /// The cell names a root, and the record does not say what kind of
    /// tree hangs there: its element is no tree.
    Unsaid,
}

/// What a transaction has entered under a prefix
/// ([`Txn::entry`](super::Txn::entry)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entered {
    /// What the pages have there, or nothing where they have nothing:
    /// the layer holds nothing of the subtree.
    Pages,
    /// Nothing, whatever the pages hold.
    Nothing,
    /// This subtree.
    This {
        /// The tree type, as the bytes it was entered with.
        tree_type: Vec<u8>,
        /// The element that hosts it.
        host: Option<HostName>,
        /// The key of the root node of its Merk.
        root_key: Option<Vec<u8>>,
    },
}

/// A Merk as it is entered under a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Standing {
    pub(super) name: Name,
    /// The names of the Merks it is below, the outermost first.
    pub(super) above: Box<[Name]>,
    /// The generation its changed nodes are kept under.
    pub(super) generation: Generation,
    /// The prefix under which the pages have its nodes, where they have
    /// them.
    pub(super) pages: Option<Subtree>,
    /// The generation its flat records are kept under.
    pub(super) flat: Generation,
    /// The prefix under which the pages have its flat records, where
    /// they have them.
    pub(super) flat_pages: Option<Subtree>,
    pub(super) tree_type: Small,
    pub(super) host: Option<HostName>,
    /// The key of its root where it was entered: what the pages have
    /// for a Merk of theirs, none for one that was made, and for one
    /// that a move brought the root it had when the move was made. A
    /// root that a change set stated since is kept by the Merk's
    /// generation.
    pub(super) root: Option<Key>,
    /// Whether an enter if absent made it: it is held to its host where
    /// its transaction commits (`transactions.md` CV9a), and it stands
    /// beside a Merk that a commit outside entered under the prefix
    /// since.
    pub(super) if_absent: bool,
    /// Whether it is what a clear of its transaction left of a subtree
    /// that the transaction did not enter itself. It stands for the
    /// transaction only while a subtree is committed under its prefix:
    /// a commit that drops the subtree takes it, as it takes every
    /// record that the transaction wrote under the prefix. Once it is
    /// committed it is the subtree's Merk as any other.
    pub(super) cleared: bool,
    /// For a Merk that an enter if absent made under a host: whether
    /// the pages have a node under the host's key, in the Merk that the
    /// host is in. `None` where that was not asked: the transaction's
    /// newest write under the host's key was a node then.
    pub(super) host_in_pages: Option<bool>,
    /// Whether it is the first Merk that its prefix has had: the one
    /// that the pages have there, or one that was entered under a
    /// prefix which had none before, in the pages or in the session.
    /// A place that a caller keeps for a key under the prefix then
    /// names a node of this Merk, whatever was left under other
    /// prefixes: no other Merk was ever read under this one. A Merk
    /// that was made again, one that a clear left and one that a move
    /// brought are read by key.
    pub(super) first: bool,
    /// Whether the pages that it was read from mark it as a Merk that
    /// may hold a record which no node links. The views hold the
    /// marks that the commits of the session set
    /// ([`Subtrees::unreached`]), whether or not a hand-over has made
    /// pages of them; this is what the pages say, which is all that a
    /// session has of a mark behind an open. The session keeps it by
    /// the generation of the Merk where it reads the Merk from the
    /// pages, and whatever states the mark of a Merk asks the session
    /// for it (`Session::marked_by_pages`).
    pub(super) marked_in_pages: bool,
}

impl Standing {
    /// The Merk of the pages that `entry` is, entered under `subtree`,
    /// below the Merks `above`: those of the Merk that its host is in.
    /// Its generation, which names it, is the one that the pages say
    /// where they name a Merk by a generation, and `given`, which the
    /// session gave the prefix, otherwise.
    pub(super) fn of_pages(
        subtree: Subtree,
        given: Generation,
        entry: PagesEntry,
        above: Box<[Name]>,
    ) -> Self {
        let generation = entry.merk.map_or(given, |merk| merk.generation);
        Self {
            name: Name::Pages(generation.get()),
            above,
            generation,
            pages: Some(subtree),
            flat: generation,
            flat_pages: Some(subtree),
            tree_type: Small::new(&entry.tree_type),
            host: entry.host,
            root: entry.root_key.as_deref().map(Key::new),
            if_absent: false,
            cleared: false,
            host_in_pages: None,
            first: true,
            marked_in_pages: entry.merk.is_some_and(|merk| merk.unlinked),
        }
    }

    /// The names of the Merks that what is entered below this one is
    /// below: those it is below, and its own.
    pub(super) fn below(&self) -> Box<[Name]> {
        (self.above.iter().copied()).chain([self.name]).collect()
    }
}

/// What a view holds of the subtrees: what the commits entered, took out
/// and left.
///
/// Nothing takes an entry out of `stands`, `gone`, `roots` and
/// `unreached` while the session runs, and a hand-over leaves them as
/// they are: they grow with the prefixes and the Merks that the commits
/// of the session have met, and the session counts them
/// (`Session::holds`).
#[derive(Debug, Clone, Default)]
pub(super) struct Subtrees {
    /// What a commit left under a prefix: a Merk, or with `None` that
    /// nothing is entered there whatever the pages hold.
    pub(super) stands: Ordered<Option<Arc<Standing>>>,
    /// The names that the commits left.
    pub(super) gone: Ordered<()>,
    /// The key of the root of a Merk, by its generation, where a commit
    /// stated another than the Merk was entered with: `None` for a Merk
    /// that was left with no node.
    pub(super) roots: Ordered<Option<Key>>,
    /// The Merks, by their generations, that may hold a record which
    /// their tree does not reach: a commit applied a batch to one by
    /// key, or a batch that was not tight. A node that a handle made
    /// in such a Merk is looked for by its key. The record of a host
    /// says nothing of it: the mark of a Merk is its generation here,
    /// and the group of a commit states it with the Merk. The mark
    /// says "may": it stays set where the last such record went, and
    /// whoever makes the record of the host anew from what the Merk
    /// holds can take it away on finding none.
    pub(super) unreached: Ordered<()>,
    /// The node of the pages that is the root of a Merk, by the Merk's
    /// generation, as a commit kept it: its key, the node and where its
    /// cell lies, where that was read ([`Own::page_roots`]). It answers
    /// while the key of the Merk's root is that key.
    pub(super) page_roots: Ordered<(Key, Identity, Option<Place>)>,
}

impl Subtrees {
    /// Whether no commit entered, took out or left anything.
    pub(super) const fn is_empty(&self) -> bool {
        self.stands.is_empty() && self.gone.is_empty()
    }
}

/// What a transaction holds of a prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OwnUnder {
    /// The Merk that it entered there itself.
    pub(super) merk: Option<Arc<Standing>>,
    /// Whether it dropped the subtree under the prefix, or cleared its
    /// Merk. Nothing that is committed there is read by it from then on,
    /// whatever a commit enters there since: its own enter over its own
    /// drop is its own Merk, and its commit leaves under the prefix what
    /// it has there itself.
    pub(super) taken: bool,
    /// The first thing it stated of the prefix, where that was an
    /// enter of a subtree under a prefix that had none committed. Its
    /// commit holds that enter against a subtree that a commit beside
    /// it entered there since, whatever it did under the prefix
    /// afterwards: its writes begin with that enter, and the enter is
    /// judged as it would be where it is applied to the committed
    /// state as it is now.
    pub(super) first: Option<Arc<First>>,
}

/// An enter of a subtree under a prefix that had none committed, as the
/// first thing a transaction states of the prefix ([`OwnUnder::first`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum First {
    /// An enter of a subtree that is new: refused while a subtree is
    /// committed under the prefix.
    New,
    /// An enter if the subtree is absent: refused while a subtree is
    /// committed under the prefix with another tree type or another
    /// host than these.
    IfAbsent {
        tree_type: Small,
        host: Option<HostName>,
    },
}

/// What a transaction holds of the subtrees: what it entered, took out
/// and left itself.
#[derive(Debug, Default)]
pub(super) struct Own {
    pub(super) stands: BTreeMap<Subtree, OwnUnder>,
    pub(super) gone: BTreeSet<Name>,
    /// The key of the root of a Merk, by its generation, where the
    /// transaction stated another than it read.
    pub(super) roots: BTreeMap<Generation, Option<Key>>,
    /// The subtrees that the transaction stated anew, each with the
    /// tree type it has from then on and its position among the
    /// subtrees of its host, where the statement gives one: said of
    /// what stands under the prefix, whoever entered it.
    pub(super) anew: BTreeMap<Subtree, (Small, Option<u8>)>,
    /// The node of the pages that is the root of a Merk, by the Merk's
    /// generation: its key, the node and where its cell lies, where
    /// that was read. A node of the pages that keeps its value has no
    /// note of its key, so it is kept here where a change set names a
    /// root whose node no write wrote, and where a commit is the first
    /// to name the root of a Merk by such a node. Whoever asks for the
    /// root of the Merk has the node from here while the key of the
    /// root is that key, and the commit reads no page. The pages do not
    /// change while the session lives, so none of these is taken back.
    pub(super) page_roots: BTreeMap<Generation, (Key, Identity, Option<Place>)>,
}

impl Own {
    pub(super) fn is_empty(&self) -> bool {
        self.stands.is_empty() && self.gone.is_empty() && self.anew.is_empty()
    }
}

/// What stands under a prefix for a transaction.
///
/// Both can stand: a transaction enters a subtree if it is absent, and
/// a commit outside it enters the same prefix afterwards. The
/// transaction reads its own records over the committed ones then, and
/// its commit writes them into the committed Merk.
#[derive(Debug, Clone, Default)]
pub(super) struct Stood {
    /// The Merk that the transaction entered itself.
    pub(super) own: Option<Arc<Standing>>,
    /// The Merk that is committed there, where the transaction did not
    /// take it out.
    pub(super) committed: Option<Arc<Standing>>,
}

impl Stood {
    /// The Merk that the transaction writes into: its own, else the
    /// committed one.
    pub(super) fn merk(&self) -> Option<&Arc<Standing>> {
        self.own.as_ref().or(self.committed.as_ref())
    }

    /// Whether nothing is entered under the prefix.
    pub(super) const fn is_nothing(&self) -> bool {
        self.own.is_none() && self.committed.is_none()
    }
}

/// A range of the flat records of a unit: from the first key to before
/// the second, or to the end of the unit.
pub(super) type Range = (Unit, Box<[u8]>, Option<Box<[u8]>>);

/// What a batch took out as a whole: a drop, a clear or a move
/// (`transactions.md` CF5). One entry of the write set, with its own
/// first-write version.
///
/// It is kept for the conflict rule. What a commit states of where a
/// Merk stands and of what hosts it is not made from it: the commit
/// holds what stands after it against the view before
/// ([`super::after`]), and a batch need not have listed what that
/// finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Took {
    /// Which of its transaction's it is: how many that transaction took
    /// out before it.
    pub(super) serial: u64,
    /// The version that the operation read.
    pub(super) first: u64,
    /// Whether a commit outside the transaction wrote under it after
    /// that.
    pub(super) met: bool,
    /// The prefixes that it took whole: every key of every column.
    pub(super) prefixes: Vec<Subtree>,
    /// The prefixes whose data column alone it took: a clear.
    pub(super) cleared: Vec<Subtree>,
    /// The names of the committed Merks whose nodes it took: what was
    /// entered below one of them went with it, whole.
    pub(super) names: Vec<Name>,
    /// The names of the Merks that those Merks were below.
    pub(super) above: Vec<Name>,
    /// Whether it is the moves of a batch: its prefixes are those the
    /// moves name, on either side (`transactions.md` MV6).
    pub(super) moved: bool,
    /// The range of the flat records of a unit that it removed: from
    /// the first key to before the second, or to the end of the unit.
    pub(super) range: Option<Range>,
    /// The committed Merks whose nodes it took, each as its drop
    /// record states it: what the batch alone knows of the Merk, the
    /// root that it found. Which Merks stand no more after a commit,
    /// and what the records of their hosts say, is not decided from
    /// this list ([`super::after`]): the commit reads it for the drop
    /// record of a Merk that a batch dropped or cleared, and to refuse
    /// a drop that leaves the node of its host as it is.
    pub(super) dropped: Vec<Dropped>,
}

/// A committed Merk that a drop or a clear took the nodes of, as the
/// drop record of the log states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Dropped {
    /// The prefix it was entered under.
    pub(super) subtree: Subtree,
    pub(super) generation: Generation,
    /// The first byte of its tree type.
    pub(super) tree_type: u8,
    /// Its root as it was committed, or `None` for a Merk with no node
    /// and for one whose root no entry of the layer and no page names;
    /// with the place of its record in the pages, where the root was
    /// read there.
    pub(super) root: Option<(Identity, Option<Place>)>,
    /// Whether it may hold a record that its tree does not reach.
    pub(super) unreached: bool,
    /// Whether an element hosted it.
    pub(super) hosted: bool,
    /// The node that hosted it, with its place among the Merks of
    /// that node.
    pub(super) at: Option<HostName>,
    /// Whether a clear took it: its nodes alone, and not the flat
    /// records of its other columns.
    pub(super) cleared: bool,
}
