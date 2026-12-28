//! [`NodeStore`] on a write transaction of LigninDB.
//!
//! A Merk on a [`LigninNodeStore`] keeps each node as one cell of a tree
//! page: its key, its feature, its two hashes, a link to each child and its
//! value. A commit hands the transaction the nodes Merk wrote as cell
//! operations, so that a value is written only when it changed and a hash
//! update writes hashes.
//!
//! `docs/lignindb/node-store.md` has the contract of the seam and a section
//! on this store.
//!
//! # Handles
//!
//! A handle is of one subtree ([`LigninSubtree`]), opened on a view
//! ([`LigninView`]) in one of three modes:
//!
//! | Handle | Reads | Writes |
//! | --- | --- | --- |
//! | [`LigninNodeStore::deferred`] | its view; nothing that is staged | staged in the [`LigninBatch`] it was opened with, or refused with none |
//! | [`LigninNodeStore::immediate`] | its view, its own writes included | applied at once, each commit as a write of its own |
//! | [`LigninNodeStore::read_only`] | its view | refused |
//!
//! A view is a write transaction, read from outside every scope and
//! written through a scope of one write; a [`LigninWriter`], which is the
//! write scope of one writer (`transactions.md` SC1); or a
//! [`LigninSnapshot`], which reads one version and refuses every write.
//! `view` has the table. A handle and a Merk on it are `Send`.
//!
//! A handle is also the flat keyspace of its subtree's data, for a tree
//! that keeps no Merk there, and hands out the aux and the meta keyspace
//! ([`LigninKeyspace`], `flat`).
//!
//! # Reads
//!
//! A node is read by its key, and through a link by where its cell was last
//! seen while that is still good (`tree-layout.md` S6). A cell names its
//! children by address and holds the length of each child's key but not
//! the key (`tree-page.md` TP10), so a read fills each link's key from the
//! child's cell. It keeps where that cell is: the handle follows a link to
//! the child there, and names the node there when it writes it. On a write
//! transaction the child's cell is reached through the location of its
//! parent's, in an operation after the one that read the parent, and that
//! location can have ended by then: the node is then read again (`load`).
//! Where a
//! written node is comes back from the application of its write
//! (`tree-layout.md` P5): at once on an immediate handle, and from
//! [`LigninBatch::apply`] for a handle that stays open
//! ([`LigninNodeStore::take_locations`]).
//!
//! Every read builds a `TreeNode`. A read by key and a fetch through a link
//! build it with its value. A fetch for a walk that only reads
//! ([`NodeStore::fetch_node_without_value`]), which is how a proof walks,
//! builds it without: the cell holds the hashes, the feature and the links
//! such a walk reads, and the value's length, by which the read is charged
//! as the whole record. The value is read when the walk asks for it
//! ([`NodeStore::load_node_value`]), and only if the node under the key
//! still has the value hash and the key-value hash it was read with.
//! PERF-01 replaces the `TreeNode` with views.
//!
//! # Writes
//!
//! Every node Merk writes is one node of the change set, under its key,
//! with every part stated but the value (`transactions.md` ST6): a node
//! that is written with `HashOnly` or `StructureChanged` keeps the value
//! the transaction holds. A node written with `ValueWritten` states its
//! value, and when the write is applied the value is compared, byte for
//! byte, with what the transaction holds under that key: equal bytes are
//! kept where they are. So the tree element of every Merk on the way up,
//! which Merk reports as written on every write below it, hands the
//! transaction no value. The charge for such a put is that of the whole
//! record, as on RocksDB.
//!
//! A node that keeps its value names the read the value is kept from, so
//! that the transaction can say whether a commit wrote the node since
//! (`lignindb::txn`, "A kept value and the read it is of"). Where Merk
//! says the value is unchanged, that is the handle's first load of the
//! node: no later place of the node says which value a node that is
//! handed over was made from. A first load that showed the transaction's
//! own record has no handle, and the keep names none. Where the store
//! kept a stated value, it is
//! the read that compared the bytes. A node that is written outside a
//! commit through a handle that has not loaded it has its value stated,
//! whatever change the caller names ([`NodeStore::write_node`]).
//!
//! An unlinked record has no cell that keeps a value
//! (`lignindb::txn::MerkWrite`, "Unlinked records"). A node that is
//! handed over with its value kept, under a key the handle knows to hold
//! such a record, has its value stated: the value of the node as it is
//! handed over, which is what a store of whole records is handed. The
//! handle knows it of a key from its last load of the key, and from the
//! report of a write that it took in since.
//!
//! A handle dates a node by its own loads, so a node that is handed to it
//! with its value kept has to be one it loaded, as a Merk loads what it
//! changes through the handle it writes with. Of a node that another
//! handle loaded, this one knows no read: its own first load of the key
//! may be a later one, and a commit between the two is not seen. The
//! value hash does not tell the two apart, because a node that keeps its
//! value may state another value hash for it ([`NodeChange`]). A record
//! of the handle's cursor is no load either: the cursor shows the
//! committed nodes of the moment it was opened, which a load made since
//! may no longer show, and it gives the handle no place.
//!
//! A Merk whose subtree the same batch enters has no node before the
//! write, whatever the transaction holds under its prefix until then: a
//! drop is applied before any change set. Every value stated for it is
//! written, with no comparison. A deferred handle does not see a staged
//! drop, as it sees no staged write, so a Merk that is new under such a
//! prefix is opened with no root.
//!
//! The root of a Merk is stated by its commit
//! ([`NodeChangeSet::state_root`](super::NodeChangeSet::state_root)): the
//! engine keeps the Merk's directory entry by it.
//!
//! # Hashes
//!
//! A cell stores the value hash, the key-value hash and the hash of each
//! child as Merk holds them, and a read hands them to Merk as they are
//! stored. A write states every hash Merk holds and leaves to the engine
//! the hash of a child whose link is modified, which Merk has not made:
//! on existing GroveVersions there is none, because a commit hashes its
//! tree first. The rules by which the engine makes such a hash are Merk's,
//! and [`hash`] has them, with what each state of a link means for the
//! store. A node with a hash that is not made yet is not read.
//!
//! # The cursor
//!
//! [`LigninCursor`] walks the nodes of the Merk in key order and shows each
//! as the record Merk encodes of it. Its documentation says what it shows
//! and what it holds.
//!
//! # Costs
//!
//! Every charge comes from the functions of [`cost_model`], with the sizes
//! Merk's own record has: a read is charged the record length of the node
//! it found, once for the read however many cells served it, a staged
//! write nothing until its batch is applied, and a batch as a storage
//! batch is. The record length of a cell is measured from its sizes
//! ([`cost_model::node_record_len_from_sizes`]), and that of a node Merk
//! writes from the node ([`cost_model::node_record_len`]), or from its
//! parts where a link of it is modified and Merk has no record of it
//! ([`hash`]): no record is encoded for a charge.
//! `docs/lignindb/cost-model.md`, section 15, has the
//! call for each event and how the store is held to it.
//!
//! # What is not here
//!
//! - **Which subtrees an operation enters and drops.** A batch passes
//!   each on to the subtree directory ([`LigninBatch::enter`],
//!   [`LigninBatch::drop_subtree`]), and names a Merk in the host a batch
//!   writes with it ([`LigninHost`]). Saying them is GroveDB's, which
//!   knows the elements (GROVE-01, GROVE-05). What the directory holds of
//!   a subtree is read through its handle ([`LigninNodeStore::entry`]),
//!   and a Merk is opened by it (`Merk::open_from_directory`). A drop
//!   charges nothing: what the removal of a tree's nodes is charged is
//!   the removals that were staged for them before
//!   ([`LigninSettled::leave_out`]).
//! - **The clear of a subtree**, which the transaction offers beside the
//!   drop. A Merk that keeps its host loses its nodes one by one, by key,
//!   as on RocksDB (`transactions.md`, CV9).

mod access;
mod change_set;
mod cursor;
mod directory;
mod feature;
mod flat;
pub mod hash;
mod left;
#[cfg(all(test, feature = "rocksdb_storage"))]
mod open_tests;
mod place;
pub mod reader;
#[cfg(all(test, feature = "rocksdb_storage"))]
mod tests;
mod unkept;
#[cfg(all(test, feature = "rocksdb_storage"))]
mod unkept_tests;
mod view;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_element::ElementType;
use grovedb_storage::Error as StorageError;
use grovedb_version::version::GroveVersion;

use self::access::{Access, Child, Location, NodeKey, StoredLink, StoredNode, StoredParts};
pub use self::feature::{aggregate_bytes, feature_bytes};
pub use self::{
    access::{LigninEntryRefused, LigninWriter},
    change_set::{
        LigninApplied, LigninBatch, LigninChangeSet, LigninMove, LigninOutcome, LigninRefused,
        LigninSettled, PreparedNode,
    },
    cursor::LigninCursor,
    directory::{
        is_indexed_primary, keeps_flat_records, tree_type_bytes, tree_type_from_bytes, LigninEntry,
        LigninHosted,
    },
    flat::{LigninFlatCursor, LigninKeyspace},
    left::left_behind_key,
    unkept::{LigninHashes, LigninUnkept},
    view::{LigninOpened, LigninSnapshot, LigninView, Looked as LigninLooked},
};
use super::{NodeChange, NodeStore};
use crate::{
    cost_model::{self, Keyspace, StorageCostModel},
    merk::defaults::ROOT_KEY_KEY,
    tree::{
        kv::{ValueDefinedCostType, KV},
        spare, TreeNode, TreeNodeInner,
    },
    Error, Link, TreeType,
};

/// The version of the storage cost rules this store charges by: the one
/// every handle charges by, since a handle is opened with no grove version.
const MODEL: StorageCostModel = cost_model::HANDLE_COST_MODEL;

/// The element that hosts a Merk: where the Merk hangs in the grove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LigninHost {
    /// The subtree of the Merk that holds the element.
    pub subtree: [u8; 32],
    /// The element's key in that Merk.
    pub key: Vec<u8>,
    /// The Merks the element hosts once the batch is applied, by position.
    /// No position is left out, so an element that loses a Merk loses
    /// those after it too.
    ///
    /// Every handle that names one element in one batch gives the same
    /// list. A handle knows one subtree: for an element that hosts one
    /// Merk the list is that Merk. Of an element that hosts more, an
    /// indexed tree, the handles give the first Merk alone, and whoever
    /// applies the batch says the whole list
    /// ([`LigninSettled::host`]), where the element is known as the batch
    /// leaves it.
    pub hosted: Vec<[u8; 32]>,
}

/// The subtree a handle is of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LigninSubtree {
    /// The 32 bytes that name the subtree.
    pub prefix: [u8; 32],
    /// The element that hosts the subtree's Merk, or `None` for the root
    /// Merk of a grove and for a Merk that stands alone.
    ///
    /// A batch that writes a Merk and the node of its host names the Merk
    /// in the host's cell, so that the cell points at the Merk's root
    /// (`tree-layout.md` C3, P2). A write of a Merk whose host it does not
    /// write is anchored (T3).
    pub host: Option<LigninHost>,
}

impl LigninSubtree {
    /// The subtree `prefix` with no host.
    pub const fn alone(prefix: [u8; 32]) -> Self {
        Self { prefix, host: None }
    }
}

enum Mode<'db> {
    ReadOnly,
    Deferred(Option<&'db LigninBatch>),
    Immediate,
}

impl Mode<'_> {
    /// Whether a write through a handle of this mode can be taken.
    const fn writes(&self) -> bool {
        !matches!(self, Self::ReadOnly | Self::Deferred(None))
    }
}

/// The handle through which a Merk reads and writes the nodes of one
/// subtree in a LigninDB write transaction.
///
/// The handle is one pointer to what it holds (`Held`), a block of its
/// own: a `Merk` holds its handle in place, and is no larger for what the
/// handle holds.
pub struct LigninNodeStore<'db> {
    held: Box<Held<'db>>,
}

/// The nodes a handle is sized for at its start: about what one batch
/// reads of a Merk of a million nodes, so that its maps of keys are not
/// grown and hashed again a few times on the way. A handle that cannot
/// write keeps no first reads, and has no room for them.
const NODES_A_HANDLE_READS: usize = 32;

/// What a [`LigninNodeStore`] holds.
struct Held<'db> {
    access: &'db (dyn Access + 'db),
    subtree: LigninSubtree,
    mode: Mode<'db>,
    /// Where the cells of this subtree's nodes were last seen, by key.
    hints: RefCell<HashMap<NodeKey, Location>>,
    /// The handle each node's value was first read with, by key: that of
    /// the handle's first load of the node, and none where that load
    /// showed the transaction's own record. A node that is written with
    /// its value kept names it. A later place of the node is in `hints`
    /// and not here, whether the read of its parent said it, a second load
    /// of the node or the report of a write: the caller may still hold the
    /// node as it was first loaded.
    reads: RefCell<HashMap<NodeKey, Option<Location>>>,
    /// The keys of the nodes that the handle loaded with the element of a
    /// tree as their value, and of those it found with one under a key
    /// that a writer which began with no node puts
    /// ([`LigninNodeStore::note_trees_under`]). A write that states
    /// another value for one of them is told to the batch that takes it
    /// ([`LigninSettled::over_trees`]).
    trees: RefCell<HashSet<NodeKey>>,
    /// Whether the writer of the handle's Merk began with no node, once
    /// the first change set of nodes was staged through the handle
    /// ([`LigninNodeStore::began_empty`]).
    began: Cell<Option<bool>>,
    /// Whether the handle took in where an application put nodes of its
    /// subtree ([`LigninNodeStore::take_locations`]).
    placed: Cell<bool>,
    /// The path the handle was opened by, if it was told one
    /// ([`LigninNodeStore::at_path`]).
    path: Option<Vec<Vec<u8>>>,
    /// The keys the handle knows to hold an unlinked record.
    loose: Loose,
    /// The subtree that the handle keeps its root-key record under, where
    /// it was told one ([`LigninNodeStore::root_key_kept_in`]).
    root_keys: Option<[u8; 32]>,
    /// The subtree that keeps the marks of what flat drops left behind,
    /// where the handle was told one ([`LigninNodeStore::left_behind_in`]).
    left_behind: Option<[u8; 32]>,
    /// What a load for a walk left of where the cells of its node's
    /// children are ([`LigninNodeStore::load`], which fills this and moves what it
    /// finds here to the hints). [`LigninNodeStore::hint`] reads it, and
    /// [`LigninNodeStore::take_hint`] takes from it.
    told: RefCell<[Option<(NodeKey, Location)>; 2]>,
    /// What the last read of the root-key record through this handle
    /// found, where the handle writes at once and the record does not
    /// name the root of the handle's Merk ([`RootLeftBehind`]).
    root_left_behind: RefCell<Option<RootLeftBehind>>,
    /// Where the handle says that it wrote at once, if it was told a
    /// place ([`LigninNodeStore::telling_that_it_wrote`]).
    wrote: Option<&'db AtomicBool>,
    /// The stamp of the transaction when the handle was opened, of a
    /// transaction that holds a waiting batch to one (`Access::stamp`).
    /// Everything the handle knows it read under this stamp or later.
    stamp: Option<(u64, u64)>,
    /// The version each node was first read at, by key, of the nodes
    /// that the handle first read at another version than its stamp's
    /// (`Access::version`).
    read_at: RefCell<HashMap<NodeKey, u64>>,
}

/// A root-key record that does not name the root of its Merk: the record
/// as a handle read it, and the key of the root that the subtree
/// directory held for the Merk at that read.
///
/// The store finds a node from the root that the directory names. A Merk
/// that is opened with no root key given is opened from the record
/// (`Merk::open_base`): with the node the record names where the tree
/// holds one, and with no node otherwise. Such a Merk is not the tree
/// that the store holds, and a commit of it would state a root which
/// leaves the nodes of that tree with no link to them. So no node of the
/// Merk is written where the record was read:
///
/// - **A handle that writes at once** refuses a change set that puts or
///   removes a node, from such a read of the record through it until its
///   next read of the record that is answered, with
///   [`Error::NotSupported`].
/// - **A batch** takes no node of that Merk from the first such read by
///   a handle that stages into it, for as long as it is there
///   ([`LigninBatch::note_root_left_behind`]): it is refused where it is
///   settled ([`LigninBatch::settle`]), with [`Error::NotSupported`], if
///   it holds a put or a removal of a node of that Merk. Nothing of the
///   batch reaches the transaction.
///
/// The root is read before the record and after it, and the three are
/// read again where the two roots differ or a commit landed between
/// them ([`Access::record_with_root`]). A handle that only reads, or
/// that stages into no batch, reads the record alone and keeps nothing
/// of it. A write of a record that is no node is taken as before. A
/// record is not judged where the directory holds no root for the Merk,
/// or no entry. What a handle of one batch read says nothing of the
/// nodes of a batch that was neither taken out of that one nor merged
/// with it.
///
/// GroveDB leaves a record so on grove versions 1 to 3: the delete of a
/// tree that holds elements writes the Merk the tree was in through a
/// Merk that is opened with a root key given, whose commit writes no
/// root-key record, and at the root path that Merk is the root Merk
/// (`grovedb/src/operations/delete/delete_internal_on_transaction/v0.rs`,
/// GroveDB #686). GroveDB #1065 is the report of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RootLeftBehind {
    record: Option<Vec<u8>>,
    root: Vec<u8>,
}

impl RootLeftBehind {
    /// The refusal of a write of nodes of the Merk of `subtree`.
    pub(super) fn refusal(&self, subtree: &[u8; 32]) -> Error {
        let record = match &self.record {
            Some(key) => format!("names the key {}", hex::encode(key)),
            None => "is absent".to_owned(),
        };
        Error::NotSupported(format!(
            "lignindb: the root-key record of Merk {} {record}, and the root of that Merk is \
             the node under the key {}: no node of a Merk is written where its root-key record \
             was read and does not name its root. On grove versions 1 to 3 the delete of a \
             tree that holds elements leaves the record so where it changes the root of the \
             Merk the tree was in \
             (grovedb/src/operations/delete/delete_internal_on_transaction/v0.rs, GroveDB #686 and #1065)",
            hex::encode(subtree),
            hex::encode(&self.root),
        ))
    }
}

/// The keys a handle knows to hold an unlinked record: those its last
/// load of the key showed as one, and those the report of a write that it
/// took in since named as one. The handle shares the set with its change
/// sets, which prepare a node by what the handle knows then.
#[derive(Clone, Debug, Default)]
pub(super) struct Loose(Arc<Mutex<HashSet<Vec<u8>>>>);

impl Loose {
    pub(super) fn holds(&self, key: &[u8]) -> bool {
        let keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.contains(key)
    }

    fn set(&self, key: &[u8], unlinked: bool) {
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match unlinked {
            true => keys.insert(key.to_vec()),
            false => !keys.is_empty() && keys.remove(key),
        };
    }
}

impl fmt::Debug for LigninNodeStore<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LigninNodeStore")
            .field("subtree", &self.held.subtree)
            .finish_non_exhaustive()
    }
}

fn refused(what: &str) -> Error {
    Error::StorageError(StorageError::StorageError(format!("lignindb: {what}")))
}

/// The key under which a handle of `subtree` that keeps its root-key
/// record outside its subtree keeps it
/// ([`LigninNodeStore::root_key_kept_in`]), in the roots keyspace of the
/// subtree it was told: the prefix of `subtree`, and then the key of the
/// record.
pub fn kept_root_key(subtree: &[u8; 32]) -> Vec<u8> {
    access::kept_key(subtree, ROOT_KEY_KEY)
}

/// The record length of a stored node: the bytes Merk's own record of it
/// takes (`cost-model.md` N1). It is measured from the cell alone: a link
/// holds the length of its child's key.
fn record_len(node: &StoredParts) -> Result<usize, Error> {
    if let Some(record) = &node.record {
        return Ok(record.len());
    }
    let child =
        |link: &Option<StoredLink>| link.as_ref().map(|link| (link.key_len, link.aggregate));
    cost_model::node_record_len_from_sizes(
        MODEL,
        node.value_len as usize,
        &node.feature,
        child(&node.left),
        child(&node.right),
    )
}

/// Takes in that the cell of the node under `key` was seen at `location`,
/// with one lookup of the key. The key is copied each time, which for a
/// key longer than a `NodeKey` holds in place is a copy on the heap.
fn seen_at(hints: &mut HashMap<NodeKey, Location>, key: &[u8], location: Location) {
    hints.insert(NodeKey::new(key), location);
}

fn reference(link: Option<StoredLink>) -> Result<Option<Link>, Error> {
    link.map(|link| {
        Ok(Link::Reference {
            hash: link.hash,
            child_heights: link.heights,
            key: link
                .key
                .ok_or(Error::CorruptedState("a link was read with no child key"))?,
            aggregate_data: link.aggregate,
        })
    })
    .transpose()
}

/// A node that was read with no value, as a walk that only reads takes it.
fn node_without_value(key: Vec<u8>, node: StoredNode) -> Result<TreeNode, Error> {
    Ok(TreeNode::new_without_value(
        key,
        node.kv_hash,
        node.value_hash,
        node.feature,
        reference(node.left)?,
        reference(node.right)?,
    ))
}

fn node_inner(key: Vec<u8>, node: StoredNode) -> Result<TreeNodeInner, Error> {
    let value = node
        .value
        .ok_or(Error::CorruptedState("a node was read with no value"))?;
    Ok(TreeNodeInner {
        marks: Default::default(),
        left: reference(node.left)?,
        right: reference(node.right)?,
        kv: KV::from_fields(key, value, node.kv_hash, node.value_hash, node.feature),
    })
}

impl<'db> LigninNodeStore<'db> {
    fn new(access: &'db (dyn Access + 'db), subtree: LigninSubtree, mode: Mode<'db>) -> Self {
        let first_reads = match mode.writes() {
            true => NODES_A_HANDLE_READS,
            false => 0,
        };
        Self {
            held: Box::new(Held {
                access,
                subtree,
                mode,
                hints: RefCell::new(HashMap::with_capacity(NODES_A_HANDLE_READS)),
                reads: RefCell::new(HashMap::with_capacity(first_reads)),
                trees: RefCell::new(HashSet::new()),
                began: Cell::new(None),
                placed: Cell::new(false),
                path: None,
                loose: Loose::default(),
                root_keys: None,
                left_behind: None,
                told: RefCell::new([None, None]),
                root_left_behind: RefCell::new(None),
                wrote: None,
                stamp: access.stamp(),
                read_at: RefCell::new(HashMap::new()),
            }),
        }
    }

    /// The handle, told where to say that it wrote at once: `wrote` is
    /// set before each write that the handle hands the transaction by
    /// itself, which are those of an immediate handle: an enter, a
    /// conversion, a change set, and the Merks of a host named. It is set
    /// whether the transaction takes the write or refuses it. A handle
    /// that stages its writes in a batch sets nothing, and neither does
    /// a read.
    pub fn telling_that_it_wrote(mut self, wrote: &'db AtomicBool) -> Self {
        self.held.wrote = Some(wrote);
        self
    }

    /// The handle, with its root-key record kept outside its subtree: in
    /// the roots keyspace of the subtree `home`, under the handle's own
    /// prefix and then the record's key. [`NodeStore::root_key`] reads it
    /// there, and a write of it is handed to the transaction there. It is
    /// charged as the record of this subtree that it is for Merk: by its
    /// own key and its value. A handle that is told its own subtree keeps
    /// the record in its subtree as one that was told nothing: none of
    /// the following is of it.
    ///
    /// The record is then a record of `home`, for the transaction and for
    /// a batch, and none of this subtree: an immediate handle hands a
    /// write of it to the transaction there, and a handle that stages its
    /// writes stages it there. A batch counts it as a write into no
    /// subtree, neither into this one nor into `home`
    /// ([`LigninSettled::written`], [`LigninSettled::put_into`]), and
    /// hands it over whichever subtrees it is told to hand no write of
    /// ([`LigninSettled::leave_out`]). A change set of the handle that
    /// holds nothing else tells the batch nothing of this subtree:
    /// neither the element that the handle names for it nor the path
    /// that the handle was opened by. Where `home` is no subtree that
    /// leaves with this one: a drop of this subtree leaves the record,
    /// also a drop that the batch stages after the write
    /// ([`LigninBatch::drop_subtree`]); a move of this subtree does not
    /// carry it; and a write of it is taken whether or not this subtree
    /// is entered. What takes `home`, or the records of its roots
    /// keyspace, takes the record.
    /// The store finds no node by the record: the root of the subtree's
    /// Merk is the one its entry in the subtree directory names. `home`
    /// has to be entered when the record is written.
    ///
    /// Each handle keeps the record where it was told. Of two handles of
    /// one subtree, one that was told nothing reads and writes the record
    /// of the subtree itself, and two that were told two subtrees read
    /// and write two records.
    pub fn root_key_kept_in(mut self, home: [u8; 32]) -> Self {
        self.held.root_keys = (home != self.held.subtree.prefix).then_some(home);
        self
    }

    /// Where the handle keeps its root-key record: the subtree, and the
    /// key that the record has in the roots keyspace of that subtree
    /// ([`Self::root_key_kept_in`]).
    pub fn root_key_place(&self) -> ([u8; 32], Vec<u8>) {
        match self.held.root_keys {
            Some(home) => (
                home,
                access::kept_key(&self.held.subtree.prefix, ROOT_KEY_KEY),
            ),
            None => (self.held.subtree.prefix, ROOT_KEY_KEY.to_vec()),
        }
    }

    /// The handle, whose cursors count what flat drops left behind: the
    /// marks that are kept in the aux keyspace of the subtree `home`
    /// ([`left_behind_key`]).
    ///
    /// A cursor of the handle that steps from no key asks how many
    /// records lie beside its subtree (`flat-store.md`, rule 6). A cursor
    /// of the data, the aux or the meta keyspace then counts each mark of
    /// its keyspace under a prefix on that side as one record, read at
    /// the version and with the writes that the cursor reads the
    /// subtrees beside it with, and counts no record of the aux keyspace
    /// of `home` as a record of `home`. A cursor of the roots keyspace
    /// counts as one of a handle that was told nothing does.
    ///
    /// The marks are written by whoever applies a batch
    /// ([`LigninSettled::leave_behind`]) and removed by whoever knows
    /// that the records they stand for are gone. Every record that the
    /// aux keyspace of `home` holds under a key which begins with the
    /// tag of a mark is taken for one.
    pub fn left_behind_in(mut self, home: [u8; 32]) -> Self {
        self.held.left_behind = Some(home);
        self
    }

    /// The handle, told the path that it was opened by: the segments that
    /// its prefix was derived from. The store reads nothing by it. A batch
    /// that takes a write of the handle into its subtree keeps it for
    /// whoever applies the batch ([`LigninSettled::path`]), who derives
    /// from it the prefix of the subtree under a key of this one.
    pub fn at_path(mut self, path: Vec<Vec<u8>>) -> Self {
        self.held.path = Some(path);
        self
    }

    /// A deferred handle of `subtree`: its writes are staged in `batch`
    /// until the batch is applied, and it reads none of them before. With
    /// no batch it refuses every write.
    pub fn deferred(
        view: impl Into<LigninView<'db>>,
        subtree: LigninSubtree,
        batch: Option<&'db LigninBatch>,
    ) -> Self {
        Self::new(view.into().0, subtree, Mode::Deferred(batch))
    }

    /// An immediate handle of `subtree`: it writes to the transaction at
    /// once and reads its own writes.
    pub fn immediate(view: impl Into<LigninView<'db>>, subtree: LigninSubtree) -> Self {
        Self::new(view.into().0, subtree, Mode::Immediate)
    }

    /// A handle of `subtree` that only reads. On a write transaction it
    /// reads from outside every scope, and a read of a unit that an open
    /// scope holds for writing is refused (`transactions.md` SC3).
    pub fn read_only(view: impl Into<LigninView<'db>>, subtree: LigninSubtree) -> Self {
        Self::new(view.into().0, subtree, Mode::ReadOnly)
    }

    /// The subtree the handle is of.
    pub fn subtree(&self) -> &LigninSubtree {
        &self.held.subtree
    }

    /// Takes in where the application of a batch put the nodes of this
    /// subtree, so that the handle finds them without a lookup by key.
    pub fn take_locations(&self, applied: &LigninApplied) {
        applied.locations(&self.held.subtree.prefix, |key, location| {
            self.left_at(key, location);
            self.held.placed.set(true);
        });
    }

    /// Takes in where a write left the node under `key`: in the cell at
    /// `location`, or with none, as an unlinked record.
    fn left_at(&self, key: &[u8], location: Option<Location>) {
        let mut hints = self.held.hints.borrow_mut();
        match location {
            Some(location) => seen_at(&mut hints, key, location),
            None => {
                hints.remove(key);
            }
        };
        self.held.loose.set(key, location.is_none());
    }

    fn read_cost(&self, found: Option<usize>) -> OperationCost {
        match self.held.mode {
            Mode::Immediate => MODEL.read_immediate(),
            Mode::Deferred(_) | Mode::ReadOnly => MODEL.read(found),
        }
    }

    /// The location the handle has for the node under `key`: the one
    /// among its hints, and with none there the one that `told` has, in
    /// which a load for a walk leaves what it said of its node's
    /// children ([`Self::load`]). The handle goes on keeping it.
    fn hint(&self, key: &[u8]) -> Option<Location> {
        if let Some(location) = self.held.hints.borrow().get(key).copied() {
            return Some(location);
        }
        let told = self.held.told.borrow();
        let child = (told.iter().flatten()).find(|told| *told.0 == *key);
        child.map(|told| told.1)
    }

    /// As [`Self::hint`], for [`Self::load`]: a location that comes from
    /// `told`, and from no hint, is taken out of its place there. A load
    /// that comes to a cell keeps the cell's location among the hints
    /// itself, and one that comes to none has no use for it.
    fn take_hint(&self, key: &[u8]) -> Option<Location> {
        if let Some(location) = self.held.hints.borrow().get(key).copied() {
            return Some(location);
        }
        let mut told = self.held.told.borrow_mut();
        let child =
            (told.iter_mut()).find(|told| told.as_ref().is_some_and(|told| *told.0 == *key));
        child.and_then(Option::take).map(|(_, location)| location)
    }

    /// The node under `key` with the key of each child in its link, and
    /// with its value where `with_value` asks for it.
    ///
    /// The node and its children are read in operations of their own, the
    /// children through the location of the node's cell, and that
    /// location can end between two of them: at a commit, where a cell
    /// leaves the cell's page, and by what the reader's own transaction
    /// does. The transaction then says that the location is no longer
    /// good, and the node is read again. There is no count of tries, and
    /// locations are not compared.
    ///
    /// One reader gets that answer whatever the location: a write scope
    /// that reads the Merk's nodes by their keys. So the store asks,
    /// after that answer, whether the reader reads by key, and refuses
    /// the read if it does then ([`Child::ByKey`],
    /// [`access::read_by_key`]). It reads the node again if it does not.
    /// For that, what the reader sees changed since the read of the
    /// cell, or the reader read by key at the read of the child and no
    /// longer at the question: a further try takes a further such event.
    /// A read of the cell's page that fails at the read of a child is the
    /// error of the load, and no further try.
    ///
    /// With `walked`, the read is the fetch of a walk of the tree, which
    /// goes on from the node to its children
    /// ([`NodeStore::fetch_node_without_value`]), and where the read said
    /// where the cells of the children are, as a read of a snapshot does,
    /// the handle keeps that for its reads of them ([`Self::hint`]). A
    /// read that is no fetch of a walk keeps nothing of what the read
    /// itself said of the children's cells: the read of a Merk's root
    /// when it is opened, and a read for a value. Where the children's
    /// keys were read in operations of their own, as a write transaction
    /// reads them, the location that each of those gave is kept by every
    /// load.
    fn load(
        &self,
        key: &[u8],
        with_value: bool,
        walked: bool,
    ) -> Result<Option<StoredNode>, Error> {
        let prefix = &self.held.subtree.prefix;
        let mut hint = self.take_hint(key);
        'node: loop {
            // The host is asked only for a node that the read has no
            // place of.
            let host = match hint {
                None => self.held.subtree.host.as_ref(),
                Some(_) => None,
            };
            let read = (self.held.access).node_under(prefix, host, key, hint, with_value)?;
            let Some(mut node) = read else {
                if self.writes() {
                    self.held.loose.set(key, false);
                }
                return Ok(None);
            };
            if node.record.is_some() {
                // A flat record is no cell and no unlinked record: the
                // read changes nothing of what the handle remembers of
                // the key. What is decoded from the record is marked as
                // a node from a flat record where it is decoded
                // ([`TreeNode::from_flat_record`]).
                return Ok(Some(node));
            }
            hash::refuse_stale(node.stale)?;
            hint = None;
            // Where the cell of each child is, of a child whose key was
            // read from that cell.
            let mut found = [None, None];
            let sides = [(true, &mut node.left), (false, &mut node.right)];
            for ((left, link), found) in sides.into_iter().zip(&mut found) {
                let Some(link) = link.as_mut().filter(|link| link.key.is_none()) else {
                    continue;
                };
                let parent = node
                    .location
                    .ok_or(Error::CorruptedState("a cell was read with no location"))?;
                match self.held.access.child(prefix, parent, left)? {
                    Child::Stale => continue 'node,
                    Child::ByKey => return Err(access::read_by_key()),
                    Child::Missing => return Err(refused("a link leads to no node")),
                    Child::Found { key, location } => {
                        *found = location;
                        link.key = Some(key);
                    }
                }
            }
            let mut hints = self.held.hints.borrow_mut();
            for (link, found) in [&node.left, &node.right].into_iter().zip(found) {
                let child = link.as_ref().and_then(|link| link.key.as_deref());
                if let (Some(child), Some(location)) = (child, found) {
                    seen_at(&mut hints, child, location);
                }
            }
            if self.held.access.names_children() {
                // The place a link states names the child, so the read
                // of the child goes there and looks for no key.
                for link in [&node.left, &node.right].into_iter().flatten() {
                    if let (Some(child), Some(location)) = (link.key.as_deref(), link.location) {
                        seen_at(&mut hints, child, location);
                    }
                }
            }
            if walked {
                // Where the read said the cells of the children are, for
                // the reads of them, in the place of what the walk's last
                // node left: that is kept among the hints, under a hint of
                // a read of the child itself if there is one.
                let told = [&node.left, &node.right].map(|link| {
                    let link = link.as_ref()?;
                    Some((NodeKey::new(link.key.as_deref()?), link.location?))
                });
                for (child, location) in self.held.told.replace(told).into_iter().flatten() {
                    hints.entry(child).or_insert(location);
                }
            }
            match node.location {
                Some(location) => seen_at(&mut hints, key, location),
                None => {
                    hints.remove(key);
                }
            };
            if self.writes() {
                self.held.loose.set(key, node.unlinked);
                let mut reads = self.held.reads.borrow_mut();
                reads.entry(NodeKey::new(key)).or_insert(node.location);
                // A node that is first read at a later version than the
                // handle was opened at is dated by that read.
                if let Some((_, opened)) = self.held.stamp
                    && let Some(now) = self.held.access.version()
                    && now != opened
                {
                    let mut read_at = self.held.read_at.borrow_mut();
                    read_at.entry(NodeKey::new(key)).or_insert(now);
                }
                self.note_tree(key, node.value.as_deref());
            }
            return Ok(Some(node));
        }
    }

    /// Whether a change set of nodes that this handle stages is of a Merk
    /// whose writer began with no node. The first such change set that
    /// the handle stages decides it, for every later one of the handle
    /// too, which are of the same writer: it begins a Merk
    /// ([`LigninChangeSet::begins_a_merk`]). A handle that took in an
    /// application of the Merk writes on what that application left,
    /// whatever it began with.
    fn began_empty(&self, change_set: &LigninChangeSet) -> bool {
        if self.held.placed.get() {
            return false;
        }
        let begins = || change_set.begins_a_merk();
        self.held.began.get().unwrap_or_else(begins)
    }

    /// Whether a write through the handle can be taken. What a load keeps
    /// for a write (the first read of a node, the keys of tree elements and
    /// of unlinked records) is kept only by a handle that can write: every
    /// write through another is refused, whatever it would have kept.
    fn writes(&self) -> bool {
        self.held.mode.writes()
    }

    /// Keeps the key of a node that was loaded with the element of a tree
    /// as its value.
    fn note_tree(&self, key: &[u8], value: Option<&[u8]>) {
        let element = value.and_then(|value| ElementType::from_serialized_value(value).ok());
        if element.is_some_and(|element| element.is_tree()) {
            self.held.trees.borrow_mut().insert(NodeKey::new(key));
        }
    }

    /// Keeps the keys of the nodes that `change_set` puts with a stated
    /// value where the subtree holds, under such a key, a node with the
    /// element of a tree as its value that the handle has not loaded.
    ///
    /// It is asked for a change set of a writer that began with no node
    /// ([`Self::began_empty`]), and reads only a subtree that is entered
    /// as that of a tree which keeps flat records and has a node. The
    /// element of such a tree names no root, so the writer of its keyed
    /// children begins with no node at every write and loads none of the
    /// nodes that the subtree holds. A node that it puts under the key of
    /// one of them takes that node's cell, and what the cell hosted is
    /// the engine's to look at, as under a node that the handle loaded
    /// ([`LigninSettled::over_trees`]). The reads are of what the
    /// handle's transaction shows where the change set is staged: a node
    /// that a commit beside the transaction puts under the key after
    /// that is not looked for. They are charged nothing: they have no
    /// counterpart in the cost rules. A read that fails, or that the
    /// transaction refuses, fails the write: one that went on could
    /// leave a cell hosting what its element does not.
    fn note_trees_under(&self, change_set: &LigninChangeSet) -> Result<(), Error> {
        let holds_nodes =
            |entry: &LigninEntry| entry.root_key.is_some() && entry.keeps_flat_records();
        if !self.entry()?.as_ref().is_some_and(holds_nodes) {
            return Ok(());
        }
        let prefix = &self.held.subtree.prefix;
        for key in change_set.stated_keys() {
            if self.held.reads.borrow().contains_key(key) {
                continue;
            }
            let stored = self.held.access.node(prefix, key, None, true)?;
            let value = stored.and_then(|stored| stored.value);
            self.note_tree(key, value.as_deref());
        }
        Ok(())
    }

    /// Charges a read: the record length of what it found, and a read that
    /// failed as one that found nothing.
    fn charged<T>(&self, read: Result<(T, Option<usize>), Error>) -> CostResult<T, Error> {
        match read {
            Ok((found, len)) => Ok(found).wrap_with_cost(self.read_cost(len)),
            Err(error) => Err(error).wrap_with_cost(self.read_cost(None)),
        }
    }

    /// Loads the node under `key` and charges the read: the length of the
    /// node's whole record, whether or not its value is read with it.
    fn read(
        &self,
        key: &[u8],
        with_value: bool,
        walked: bool,
    ) -> CostResult<Option<StoredNode>, Error> {
        self.charged(self.load(key, with_value, walked).and_then(|node| {
            let len = node.as_deref().map(record_len).transpose()?;
            Ok((node, len))
        }))
    }

    /// Reads the value of `node`, which was read without it, if the node
    /// under its key still has the value hash and the key-value hash that
    /// were read: a value whose hashed bytes changed has another.
    fn read_value_of(&self, node: &mut TreeNode) -> Result<(), Error> {
        if !node.value_absent() {
            return Ok(());
        }
        let prefix = &self.held.subtree.prefix;
        let stored = self
            .held
            .access
            .node(prefix, node.key(), self.hint(node.key()), true)?
            .filter(|stored| stored.record.is_none())
            .ok_or_else(|| refused("a node was removed before its value was read"))?;
        hash::refuse_stale(stored.stale)?;
        if stored.value_hash != *node.value_hash() || stored.kv_hash != *node.kv_hash() {
            return Err(refused("a node was written before its value was read"));
        }
        let value = stored
            .value
            .ok_or(Error::CorruptedState("a node was read with no value"))?;
        if self.writes() {
            self.note_tree(node.key(), Some(&value));
        }
        node.put_read_value(value);
        Ok(())
    }

    fn read_record(&self, keyspace: Keyspace, key: &[u8]) -> CostResult<Option<Vec<u8>>, Error> {
        let record = match (keyspace, self.held.root_keys) {
            (Keyspace::Roots, Some(home)) => {
                let kept = access::kept_key(&self.held.subtree.prefix, key);
                self.held.access.record(keyspace, &home, &kept)
            }
            _ => self
                .held
                .access
                .record(keyspace, &self.held.subtree.prefix, key),
        };
        self.charged(record.map(|record| {
            let len = record.as_ref().map(Vec::len);
            (record, len)
        }))
    }

    /// Writes one record that is no node, outside a change set.
    fn write_record(
        &self,
        keyspace: Keyspace,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> CostResult<(), Error> {
        let subtree = self.held.subtree.clone();
        let change_set =
            LigninChangeSet::of_record_of(subtree, self.held.root_keys, keyspace, key, value);
        self.submit(change_set, "a write", false)
    }

    /// Hands a change set on: staged on a deferred handle, and applied at
    /// once on an immediate one, where a commit is charged what its change
    /// set was charged as it was filled (`cost-model.md` M2, owed whether
    /// or not the transaction takes the writes) and any other write as one
    /// made directly (M1).
    fn submit(
        &self,
        mut change_set: LigninChangeSet,
        what: &str,
        is_commit: bool,
    ) -> CostResult<(), Error> {
        // What a handle knows is of its own subtree: where its nodes
        // are, which of them it read as the element of a tree and where
        // it read those, the path it was opened by, and how its writer
        // began. A location does not say which Merk its cell is in, and
        // a key says nothing of another Merk's node: a change set of
        // another subtree gets none of it from this handle, and decides
        // nothing of it.
        let own = change_set.is_of(&self.held.subtree.prefix);
        if own
            && matches!(self.held.mode, Mode::Deferred(Some(_)))
            && change_set.writes_nodes()
            && self.began_empty(&change_set)
            && let Err(error) = self.note_trees_under(&change_set)
        {
            return Err(error).wrap_with_cost(MODEL.refused_write());
        }
        if own {
            change_set.hint(
                &self.held.hints.borrow(),
                &self.held.reads.borrow(),
                &self.held.read_at.borrow(),
            );
            change_set.note_trees(&self.held.trees.borrow(), &self.held.reads.borrow());
        }
        if own && self.writes() {
            // A removed node is named by its key alone where the write is
            // applied. The handle tells where it last saw the node
            // (`Access::place`). A transaction takes that as a hint for
            // the write, which follows it while it is good and then
            // looks for no key; the writer of a write scope takes
            // nothing that is told. A write that has no good place of
            // the node, told or kept, looks for the key.
            let hints = self.held.hints.borrow();
            for key in change_set.removed_keys() {
                if let Some(location) = hints.get(key) {
                    self.held
                        .access
                        .place(&self.held.subtree.prefix, key, *location);
                }
            }
        }
        match self.held.mode {
            Mode::ReadOnly | Mode::Deferred(None) => {
                Err(refused(&format!("{what} through a handle that only reads")))
                    .wrap_with_cost(MODEL.refused_write())
            }
            Mode::Deferred(Some(batch)) => {
                let staged = change_set.check_stale();
                let writes_nodes = change_set.writes_nodes();
                let began_empty = own && writes_nodes && self.began_empty(&change_set);
                let path = self.held.path.as_deref().filter(|_| own);
                let stamp = self.held.stamp;
                let staged =
                    staged.and_then(|()| batch.stage(change_set, began_empty, path, stamp));
                // The first change set of nodes of the handle's subtree
                // that is staged decides what the handle's writer began
                // with.
                if own && staged.is_ok() && writes_nodes && self.held.began.get().is_none() {
                    self.held.began.set(Some(began_empty));
                }
                staged.wrap_with_cost(MODEL.staged_write())
            }
            Mode::Immediate => {
                if let Some(found) = &*self.held.root_left_behind.borrow()
                    && change_set.writes_nodes()
                {
                    let refusal = found.refusal(&self.held.subtree.prefix);
                    return Err(refusal).wrap_with_cost(MODEL.refused_write());
                }
                let checked = change_set.check_stale();
                let (cost, write) = change_set.into_write();
                let applied = checked.and_then(|()| self.apply(&write));
                applied.wrap_with_cost(match is_commit {
                    true => cost,
                    false => MODEL.write_immediate(),
                })
            }
        }
    }

    /// Says that the handle writes at once, to whoever asked to be told
    /// ([`LigninNodeStore::telling_that_it_wrote`]).
    fn says_that_it_writes(&self) {
        if let Some(wrote) = self.held.wrote {
            wrote.store(true, Ordering::SeqCst);
        }
    }

    /// Applies a write to the transaction and takes in where the nodes of
    /// this subtree are now. Of a Merk of another subtree it takes in
    /// nothing: the handle names its locations by key, for its own
    /// subtree.
    fn apply(&self, write: &access::Write) -> Result<(), Error> {
        self.says_that_it_writes();
        let written = (self.held.access).apply_read_at(write, self.held.stamp)?;
        for (merk, locations) in write.merks.iter().zip(&written.locations) {
            if merk.subtree != self.held.subtree.prefix {
                continue;
            }
            for key in &merk.removed {
                self.held.hints.borrow_mut().remove(key.as_slice());
                self.held.loose.set(key, false);
            }
            for (node, location) in merk.nodes.iter().zip(locations) {
                self.left_at(&node.key, *location);
            }
        }
        Ok(())
    }
}

/// A Merk on the store moves between threads with it.
const _: fn() = || {
    fn moved<T: Send>() {}
    moved::<LigninNodeStore<'static>>();
    moved::<crate::Merk<LigninNodeStore<'static>>>();
    moved::<LigninChangeSet>();
    moved::<LigninCursor<'static>>();
    moved::<LigninBatch>();
    moved::<LigninSettled>();
    moved::<LigninWriter<'static, 'static>>();
    moved::<LigninSnapshot<'static>>();
};

impl<'db> NodeStore<'db> for LigninNodeStore<'db> {
    type ChangeSet = LigninChangeSet;
    type Cursor = LigninCursor<'db>;

    fn get_node(
        &self,
        key: &[u8],
        value_defined_cost_fn: Option<
            impl Fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>,
        >,
        grove_version: &GroveVersion,
    ) -> CostResult<Option<TreeNode>, Error> {
        self.read(key, true, false)
            .map_ok(|node| {
                let Some(mut node) = node else {
                    return Ok(None);
                };
                if let Some(record) = node.record.take() {
                    let key = spare::bytes(key);
                    let cost_fn = value_defined_cost_fn;
                    let mut node = TreeNode::decode_raw(&record, key, cost_fn, grove_version)?;
                    node.mark_from_flat_record();
                    return Ok(Some(node));
                }
                let mut inner = node_inner(spare::bytes(key), node)?;
                if let Some(value_defined_cost_fn) = &value_defined_cost_fn {
                    inner.kv.value_defined_cost =
                        value_defined_cost_fn(inner.kv.value_as_slice(), grove_version);
                }
                Ok(Some(TreeNode::new_with_tree_inner(inner)))
            })
            .flatten()
    }

    fn get_node_for_read(&self, key: &[u8]) -> CostResult<Option<TreeNodeInner>, Error> {
        self.read(key, true, false)
            .map_ok(|node| {
                let Some(mut node) = node else {
                    return Ok(None);
                };
                if let Some(record) = node.record.take() {
                    let mut inner = TreeNode::decode_raw_for_read(&record)?;
                    inner.marks.from_flat_record = true;
                    return Ok(Some(inner));
                }
                node_inner(Vec::new(), node).map(Some)
            })
            .flatten()
    }

    fn fetch_node_without_value(
        &self,
        link: &Link,
        grove_version: &GroveVersion,
    ) -> CostResult<TreeNode, Error> {
        let key = link.key();
        self.read(key, false, true)
            .map_ok(|node| {
                let mut node = node.ok_or(Error::KeyNotFoundError("Key not found for fetch"))?;
                // A flat record holds its value: the node is read whole.
                if let Some(record) = node.record.take() {
                    let no_cost = None::<fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>>;
                    let mut node =
                        TreeNode::decode_raw(&record, spare::bytes(key), no_cost, grove_version)?;
                    node.mark_from_flat_record();
                    return Ok(node);
                }
                node_without_value(spare::bytes(key), node)
            })
            .flatten()
    }

    fn load_node_value(&self, node: &mut TreeNode) -> CostResult<(), Error> {
        self.read_value_of(node)
            .wrap_with_cost(OperationCost::default())
    }

    fn has_node(&self, key: &[u8]) -> CostResult<bool, Error> {
        let prefix = &self.held.subtree.prefix;
        let node = self.held.access.node(prefix, key, self.hint(key), false);
        let len = node.and_then(|node| node.as_deref().map(record_len).transpose());
        self.charged(len.map(|len| (len.is_some(), len)))
    }

    /// A cell names a child by where the child's cell is, so the link of
    /// a cell is written only to a node the Merk holds or the same change
    /// set writes.
    fn takes_links_to_absent_nodes(&self) -> bool {
        false
    }

    fn write_node(&self, node: &TreeNode, change: NodeChange) -> CostResult<(), Error> {
        // A value is kept by the read it was kept from. Of a node this
        // handle has not loaded there is none to name, and an unlinked
        // record has no cell that keeps one, nor has a node that was
        // decoded from a flat record. The value of such a node is stated.
        let loaded = self.held.reads.borrow().contains_key(node.key());
        let kept_by_a_cell = loaded && !self.held.loose.holds(node.key());
        let change = match kept_by_a_cell && !node.from_flat_record() {
            true => change,
            false => NodeChange::ValueWritten,
        };
        match LigninChangeSet::of_node(self.held.subtree.clone(), node, change) {
            Ok(change_set) => self.submit(change_set, "a write", false),
            Err(error) => Err(error).wrap_with_cost(MODEL.refused_write()),
        }
    }

    /// The subtree is stated anew ([`Self::convert`]): at once on a
    /// handle that writes at once, and in the batch of a handle that
    /// stages, with the nodes that were written again.
    fn state_tree_type(&self, tree_type: TreeType) -> Result<(), Error> {
        self.convert(tree_type)
    }

    fn root_key(&self) -> CostResult<Option<Vec<u8>>, Error> {
        if matches!(self.held.mode, Mode::ReadOnly | Mode::Deferred(None)) {
            return self.read_record(Keyspace::Roots, ROOT_KEY_KEY);
        }
        let (home, key) = self.root_key_place();
        let prefix = &self.held.subtree.prefix;
        let both = (self.held.access).record_with_root(Keyspace::Roots, &home, &key, prefix);
        let read = self.charged(both.map(|both| {
            let len = both.0.as_ref().map(Vec::len);
            (both, len)
        }));
        read.map_ok(|(record, root)| {
            let found = root.filter(|root| record.as_ref() != Some(root));
            let found = found.map(|root| RootLeftBehind {
                record: record.clone(),
                root,
            });
            match (&self.held.mode, found) {
                (Mode::Deferred(Some(batch)), Some(found)) => {
                    batch.note_root_left_behind(*prefix, found);
                }
                (Mode::Immediate, found) => *self.held.root_left_behind.borrow_mut() = found,
                _ => {}
            }
            record
        })
    }

    fn set_root_key(&self, root_key: Option<&[u8]>) -> CostResult<(), Error> {
        self.write_record(Keyspace::Roots, ROOT_KEY_KEY, root_key)
    }

    fn cursor(&self) -> LigninCursor<'db> {
        LigninCursor::open(
            self.held.access,
            &self.held.subtree.prefix,
            self.held.left_behind,
        )
    }

    fn change_set(&self) -> LigninChangeSet {
        let immediate = matches!(self.held.mode, Mode::Immediate);
        LigninChangeSet::new(self.held.subtree.clone(), immediate)
            .of_handle(self.held.loose.clone())
            .keeping_root_keys_in(self.held.root_keys)
            .holding_values(self.held.stamp.is_some())
    }

    fn commit(&self, change_set: LigninChangeSet) -> CostResult<(), Error> {
        self.submit(change_set, "a commit", true)
    }

    fn get_aux_record(&self, key: &[u8]) -> CostResult<Option<Vec<u8>>, Error> {
        self.read_record(Keyspace::Aux, key)
    }

    fn get_meta_record(&self, key: &[u8]) -> CostResult<Option<Vec<u8>>, Error> {
        self.read_record(Keyspace::Meta, key)
    }

    fn put_meta_record(&self, key: &[u8], value: &[u8]) -> CostResult<(), Error> {
        self.write_record(Keyspace::Meta, key, Some(value))
    }

    fn delete_meta_record(&self, key: &[u8]) -> CostResult<(), Error> {
        self.write_record(Keyspace::Meta, key, None)
    }
}
