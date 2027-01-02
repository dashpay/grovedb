//! The LigninDB engine: `lignindb` behind the [`Engine`] seam.
//!
//! [`LigninEngine`] is one open LigninDB database ([`lignindb::Db`]). A
//! subtree handle is the node store of Merk on it
//! (`grovedb_merk::store::lignin`), and the batch across subtrees is that
//! store's batch. `docs/lignindb/engine.md`, "The LigninDB engine", says
//! how each operation of the seam is met and which choices were made
//! here.
//!
//! # Transactions
//!
//! | Started by | It is | Reads | Writes |
//! | --- | --- | --- | --- |
//! | `start_transaction` | a write transaction of the database | its own writes, and otherwise the latest committed state at each read (`transactions.md` RD3) | applied through a scope that is opened for the one write and merged when it is made |
//! | `start_snapshot_read_transaction`, `start_read_transaction` | a snapshot | the version that was the latest when it started (RD1, RD2) | refused with `SnapshotReadOnlyTransaction` |
//! | `scope_transaction` | the view of an open write scope | as the scope reads | through the scope |
//!
//! A write with no transaction is made by `GroveDb` as a write
//! transaction of its own, which it commits at once (RD7). Any number of
//! write transactions are open and one commits at a time. A commit fails
//! with `CommitError::Conflict` exactly when a commit outside the
//! transaction wrote a key after the transaction first wrote it (CF2),
//! which is the rule of RocksDB's optimistic transactions.
//!
//! # Subtrees
//!
//! LigninDB reads and writes no record of a subtree that its subtree
//! directory has no entry for. GroveDB does not say which subtrees an
//! operation makes, so the engine says it where a batch is applied
//! ([`enter`]): a subtree that the batch writes into, and that the
//! transaction does not hold as entered, is entered with the batch, under
//! the element at the last segment of the path its handle was opened by.
//! A tree that nothing was ever written into is therefore in no directory,
//! and reads as the empty tree it is.
//!
//! An indexed tree hosts more than one Merk: its primary, at the path of
//! its element, and a secondary for each of its axes. A deferred handle
//! that is opened with a batch beside the subtree of a path that has a
//! last segment names the element under that segment
//! ([`Engine::subtree_beside`]). Where a group of batches is applied that
//! holds a write for one of these Merks through a handle that names the
//! element, and no batch of the group enters that Merk itself, the engine
//! reads what the element hosts, enters those of its Merks that are not
//! entered and that no batch of the group enters itself, states anew
//! those that are entered under the element otherwise than it names
//! them, drops a secondary that the element hosts no more, and says to
//! the store which Merks the element's node names ([`enter`]): none,
//! where a batch empties the Merks of an indexed tree after the batch
//! that wrote its element as an empty tree.
//!
//! # A subtree leaves with its element
//!
//! GroveDB names no subtree where it removes an element. Where a group of
//! batches is applied that removes a node, the engine drops what the
//! directory has entered under that node, with every subtree below it
//! ([`gone`]), but for a subtree that a batch of the group was told to
//! move, which goes to another prefix ([`moved`]). The removals that
//! GroveDB staged for the records of a dropped
//! subtree are settled and charged, as on RocksDB, and the drop takes
//! the place of applying them. What a drop leaves in the pages is
//! reclaimed by the engine's background work.
//!
//! # What it does not do yet
//!
//! A first write into a subtree under a key that holds no element is
//! refused with `Error::NotSupported` and changes nothing.

mod behind;
mod checkpoint;
mod enter;
mod error;
mod gone;
mod hosted;
mod moved;
mod named;
mod over;
pub mod reader;
mod restore;
mod stopped;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_no_add,
    storage_cost::key_value_cost::KeyValueStorageCost, CostContext, CostResult, CostsExt,
    OperationCost,
};
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{
    store::{
        lignin::{
            hash::MerkHashRules, keeps_flat_records, tree_type_bytes, LigninApplied, LigninBatch,
            LigninCursor, LigninEntryRefused, LigninFlatCursor, LigninHost, LigninHosted,
            LigninKeyspace, LigninNodeStore, LigninSettled, LigninSnapshot, LigninSubtree,
            LigninView, LigninWriter,
        },
        NodeStore,
    },
    TreeType,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    error::WriteScopeError,
    flat::{
        pending_prefix_drops_namespace, PendingPrefixDropRecord, PendingPrefixDrops, SubtreePrefix,
    },
    prefix::{build_prefix, secondary_prefix_for},
    Error, FlatStore, RawIterator,
};
use grovedb_version::version::GroveVersion;
use lignin_io::Vfs;
use lignindb::{
    commit::NoStaleHashes,
    savepoint::SavepointError,
    txn::{Batch, Column, RecordWrite, Subtree, SubtreeWrite, Unit, WriteTxn},
    Db, Options,
};

use self::error::{failed, merk_error, not_supported, txn_error, write_error};
pub use self::hosted::{hosted_by_element, HostedSubtree};
pub use self::named::{Looked, LookedFor, NamesTaken};
use super::{
    move_record, Engine, EngineBatch, SubtreeCursor, SubtreeHandle, SubtreeMove, WriteGroup,
};
use crate::replication::INCOMPLETE_RESTORE_AUX_KEY;

/// The subtree at the root of a grove: the one with the empty path.
const ROOT: SubtreePrefix = [0; 32];

/// The LigninDB engine.
#[derive(Debug)]
pub struct LigninEngine {
    db: Db,
    /// The file system the database is on, where this type opened it
    /// ([`Self::open_with`]). `None` for a database that its caller opened
    /// ([`Self::new`]): `lignindb` does not say which one that is on.
    vfs: Option<Arc<dyn Vfs>>,
    /// The switch and the counts of the reader ([`reader`]).
    reader: reader::Reader,
    /// How many groups were applied as planned, and how many took the
    /// looks ([`Self::names_taken`]).
    taken: named::Taken,
    /// The session of the writer that keeps nothing, where the engine
    /// writes through it ([`Self::open_keeping_nothing`]). With it a
    /// lease, and what snapshots of a store's own pages keep of the
    /// subtrees they open: that writer is over pages of its own, which
    /// its commits are made into, so no snapshot reads under them, and
    /// what they count stays at zero ([`Self::unkept_lookups`],
    /// [`Self::unkept_hosts_found`], [`Self::unkept_hosts_answered`]).
    unkept: Option<(
        lignindb::writer::Session,
        lignin_tree::node::Lease,
        std::sync::Arc<grovedb_merk::store::lignin::LigninOpened>,
    )>,
    /// The pages under that writer, which its commits are made into: a
    /// page store in memory, or one on a file
    /// ([`Self::open_over_a_store`]).
    pages: Option<UnkeptPages>,
    /// What the open of a page store on a file made of the commits that
    /// no write-back covered ([`Self::unkept_recovered`]).
    recovered: Option<lignindb::writer::Recovered>,
    /// How many bytes of groups the commits of that writer leave
    /// outstanding before they are handed over to its pages.
    hand_over_at: std::sync::atomic::AtomicUsize,
    /// Whether a commit of that writer which is not handed over is
    /// tried, in a build that does not try each by itself
    /// ([`Self::unkept_try_every_commit`]).
    tries_every_commit: AtomicBool,
}

/// The byte that stands, in pages that keep one byte of a tree type, for
/// a subtree which is entered with no tree type: the namespace of the
/// pending-drop records, which keeps no tree. No tree type begins with
/// it.
pub const NO_TREE_TYPE: u8 = 0xEE;

/// The page store under the writer that keeps nothing of today's
/// store: one in memory, or one on a file.
#[derive(Debug)]
enum UnkeptPages {
    Memory(Box<lignindb::writer::MemPages<grovedb_merk::store::lignin::LigninHashes>>),
    File(std::sync::Arc<lignindb::writer::DiskPages<grovedb_merk::store::lignin::LigninHashes>>),
}

impl UnkeptPages {
    fn hand_over(
        &self,
        session: &lignindb::writer::Session,
    ) -> Result<bool, lignindb::writer::WriterError> {
        match self {
            Self::Memory(pages) => pages.hand_over(session),
            Self::File(pages) => pages.hand_over(session),
        }
    }

    /// Whether a hand-over would take the commits of `session`, and,
    /// over a store on a file, whether an open would take them from
    /// its log: nothing is written.
    fn would_hand_over(
        &self,
        session: &lignindb::writer::Session,
    ) -> Result<(), lignindb::writer::WriterError> {
        match self {
            Self::Memory(pages) => pages.would_hand_over(session),
            // The dry run of the open tries the hand-over first, and
            // holds the open to it.
            Self::File(pages) => pages.would_recover(session),
        }
    }

    /// Over a store on a file, whether an open would take the commits
    /// of `session` from its log ([`Self::would_hand_over`]). Nothing
    /// is asked of a store in memory, which no open reads.
    fn would_open(
        &self,
        session: &lignindb::writer::Session,
    ) -> Result<(), lignindb::writer::WriterError> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::File(pages) => pages.would_recover(session),
        }
    }

    /// How often the dry run of an open left out what lies under a
    /// drop, over a store on a file: none over one in memory.
    fn spared_under_a_drop(&self) -> [u64; 2] {
        match self {
            Self::Memory(_) => [0; 2],
            Self::File(pages) => pages.spared_under_a_drop(),
        }
    }

    /// The nodes that a record of a group named and that the group did
    /// not state, over the write-backs of a store on a file: those
    /// whose place was known, and those whose page was read for it.
    /// None over a store in memory.
    fn places_held(&self) -> [u64; 2] {
        match self {
            Self::Memory(_) => [0; 2],
            Self::File(pages) => pages.places_held(),
        }
    }

    /// How many dry runs of an open were asked for, over a store on a
    /// file: none over one in memory.
    fn dry_runs(&self) -> u64 {
        match self {
            Self::Memory(_) => 0,
            Self::File(pages) => pages.dry_runs(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Memory(pages) => pages.len(),
            Self::File(pages) => pages.len(),
        }
    }
}

/// The directory of the page store on a file, inside the engine's
/// ([`LigninEngine::open_over_a_store`]).
const PAGES: &str = "pages";

/// How many bytes of groups the commits of the writer that keeps nothing
/// leave outstanding before a hand-over, where nothing else was set:
/// 512 KiB. A test sets the size that it is written for
/// ([`LigninEngine::unkept_hand_over_at`]).
const HAND_OVER_AT: usize = 512 << 10;

/// The tree types as the elements of a grove say them, for pages that
/// keep one byte of a tree type.
struct ByElement;

impl lignindb::writer::TreeTypes for ByElement {
    fn has_parameter(&self, kind: u8) -> bool {
        TreeType::try_from(kind).is_ok_and(|kind| tree_type_bytes(kind).len() > 1)
    }

    fn of_element(&self, value: &[u8], position: u8) -> Option<Vec<u8>> {
        let element = enter::element_of(value)?;
        let hosted = match enter::hosting(&element, [0; 32]).ok()? {
            enter::Hosting::Nothing | enter::Hosting::One(None) => None,
            enter::Hosting::One(Some(tree_type)) => (position == 0).then_some(tree_type),
            enter::Hosting::Many(merks) => {
                let at = merks.get(usize::from(position));
                at.map(|(_, tree_type)| *tree_type)
            }
        };
        hosted.map(tree_type_bytes)
    }

    fn place(&self, value: &[u8], own: &[u8; 32], of: &[u8; 32]) -> Option<u8> {
        let hosted = enter::hosted_by(value, *own).ok()?;
        let at = hosted.iter().position(|prefix| prefix == of)?;
        u8::try_from(at).ok()
    }
}

impl LigninEngine {
    /// The engine on an open LigninDB database. The root Merk of the grove
    /// is entered in the subtree directory if it is not.
    ///
    /// The check that a close of the database makes in a debug build is
    /// given Merk's rules for a check ([`MerkHashRules::for_check`]), so
    /// that it holds the stored hashes of the nodes of every Merk in use
    /// to them: each is made again and compared, but for the value
    /// hashes that those rules take as they are stored. Elements are
    /// read as the latest GroveVersion reads them, as the engine reads a
    /// host.
    ///
    /// The rules name the value hash that the delete of a tree with
    /// elements left for the tree it was in on `GROVE_V1` to `GROVE_V3`
    /// ([`MerkHashRules::naming_left_hashes`]): the engine does not know
    /// which grove versions wrote its database, and that hash is no damage
    /// of the store, so the close does not panic on it. A caller that
    /// knows its grove was written on later versions only gives the
    /// database the rules that name none
    /// ([`Self::check_closes_with_no_left_hashes`]), and the close then
    /// panics on that hash as on any that differs.
    ///
    /// In any build, the checks of the database are given the tree types
    /// that keep flat records (`grovedb_merk::store::lignin::keeps_flat_records`),
    /// so that each holds the data column of every subtree to the tree
    /// type of its entry (`lignindb::Db::check_kinds_by`).
    pub fn new(db: Db) -> Result<Self, Error> {
        db.check_kinds_by(keeps_flat_records);
        if cfg!(debug_assertions) {
            let rules = MerkHashRules::for_check(GroveVersion::latest()).naming_left_hashes();
            db.check_hashes_by(Box::new(rules));
        }
        let engine = Self {
            db,
            vfs: None,
            reader: reader::Reader::default(),
            taken: named::Taken::default(),
            unkept: None,
            pages: None,
            recovered: None,
            hand_over_at: std::sync::atomic::AtomicUsize::new(HAND_OVER_AT),
            tries_every_commit: AtomicBool::new(false),
        };
        engine.enter_hostless()?;
        Ok(engine)
    }

    /// Has the check that a close of the database makes in a debug build
    /// take the value hash that a delete on `GROVE_V1` to `GROVE_V3` left
    /// as any hash that differs: the close panics on it. For a caller
    /// whose grove no such version wrote, as a test on a later grove
    /// version or a tool that compares two engines there: nothing that
    /// such a grove holds is that hash by right. The rules read elements
    /// as `grove_version` reads them.
    ///
    /// It does nothing in a release build, which checks nothing at a
    /// close. Of an engine that keeps nothing
    /// ([`Self::open_keeping_nothing`]) the close checks the pages,
    /// which are what it leaves: what its writer took is checked by no
    /// close.
    pub fn check_closes_with_no_left_hashes(&self, grove_version: &'static GroveVersion) {
        if cfg!(debug_assertions) {
            let rules = MerkHashRules::for_check(grove_version);
            self.db.check_hashes_by(Box::new(rules));
        }
    }

    /// Opens the database at `path` with `options`.
    pub fn open_with<P: AsRef<Path>>(path: P, options: &Options) -> Result<Self, Error> {
        let mut engine = Self::new(Db::open(path, options).map_err(failed)?)?;
        engine.vfs = Some(options.vfs.clone());
        Ok(engine)
    }

    /// As [`Self::open_with`], with every write from here on made through
    /// the writer that keeps nothing (`lignindb::writer`): **what is
    /// written is in memory alone and is gone when the engine is
    /// dropped.** The writer is over pages of its own, in memory, which
    /// begin with none and which its commits are made into. Nothing
    /// brings what a directory holds into them: a directory that is
    /// not empty is refused by name. The database that is opened in
    /// the directory is neither read nor written by that writer: a
    /// wipe, which would write its pages, is refused by name, and so is
    /// a checkpoint, which would be one of those pages alone. A flush
    /// syncs nothing, and the check that a close makes in a debug
    /// build is of the database's pages, which are what the close
    /// leaves.
    ///
    /// **No API of this crate.** It is for the tests and the bench of
    /// that writer, and nothing else opens an engine this way: no
    /// option of `GroveDb` and no setting of the environment does.
    #[doc(hidden)]
    pub fn open_keeping_nothing<P: AsRef<Path>>(path: P, options: &Options) -> Result<Self, Error> {
        Self::open_keeping_nothing_as(path, options, None, |session| session)
    }

    /// As [`Self::open_keeping_nothing`], with the writer's pages in a
    /// page store on a file (`lignin_store::v2`), in the directory
    /// `pages` inside `path`, through the file layer of `options`:
    /// **what is written is kept there.** A directory that holds
    /// nothing gets a store that is made. One that holds such a store
    /// has it opened again: the open is the store's recovery, and the
    /// commits that it read from the log above its pages are made into
    /// pages by one write-back, before the engine reads or writes
    /// ([`Self::unkept_recovered`]). Any other directory that is not
    /// empty is refused by name.
    ///
    /// The group of each commit is appended to the store's log before
    /// the commit is published, and a commit whose group the log does
    /// not take has not happened. A hand-over is one write-back, made
    /// by the thread that commits, with the cut of the log behind it. A
    /// flush makes every commit durable that has happened. A close
    /// writes nothing: what no write-back covers is in the log, and the
    /// next open makes it pages.
    ///
    /// **No API of this crate**, as [`Self::open_keeping_nothing`] is
    /// none.
    #[doc(hidden)]
    pub fn open_over_a_store<P: AsRef<Path>>(path: P, options: &Options) -> Result<Self, Error> {
        Self::open_over_a_store_as(path, options, lignindb::writer::StoreOptions::default())
    }

    /// As [`Self::open_over_a_store`], with a page store that is opened
    /// as `store` says (`lignin_store::v2::Options`): for a test that
    /// sets the size at which a file of the store's log is full, or
    /// how many writes of a write-back are in flight. **No API of this
    /// crate**, as [`Self::open_keeping_nothing`] is none.
    #[doc(hidden)]
    pub fn open_over_a_store_as<P: AsRef<Path>>(
        path: P,
        options: &Options,
        store: lignindb::writer::StoreOptions,
    ) -> Result<Self, Error> {
        Self::open_keeping_nothing_as(path, options, Some(store), |session| session)
    }

    /// As [`Self::open_keeping_nothing`], with the namespaces of the
    /// pages that `left_out` names kept from the writer
    /// (`lignindb::writer::Session::leaving_out`): what a test plants,
    /// to see that the pages' directory, which a build with debug
    /// assertions asks beside every answer of the writer, does not
    /// agree. The session is given no namespaces while its pages begin
    /// with none, and asks them for no prefix: `left_out` is asked
    /// nothing then, and this open is [`Self::open_keeping_nothing`].
    /// **No API of this crate.**
    #[doc(hidden)]
    pub fn open_keeping_nothing_but<P: AsRef<Path>>(
        path: P,
        options: &Options,
        left_out: impl Fn(&lignindb::writer::PagesEntry) -> bool,
    ) -> Result<Self, Error> {
        Self::open_keeping_nothing_as(path, options, None, |session| session.leaving_out(left_out))
    }

    /// As [`Self::open_keeping_nothing`], with the writer that asks the
    /// pages' directory for every prefix
    /// (`lignindb::writer::Session::asking_the_directory`): for a test
    /// that holds the open of a subtree through its host to it. A
    /// session over pages that begin with none asks them for no
    /// prefix, whatever it is told here: this open is
    /// [`Self::open_keeping_nothing`] then. **No API of this crate.**
    #[doc(hidden)]
    pub fn open_keeping_nothing_by_the_directory<P: AsRef<Path>>(
        path: P,
        options: &Options,
    ) -> Result<Self, Error> {
        Self::open_keeping_nothing_as(path, options, None, |session| {
            session.asking_the_directory()
        })
    }

    /// Opens the engine on the writer that keeps nothing, with the
    /// session as `told` leaves it: over a page store on a file that is
    /// opened as `on_a_file` says, or over one in memory.
    fn open_keeping_nothing_as<P: AsRef<Path>>(
        path: P,
        options: &Options,
        on_a_file: Option<lignindb::writer::StoreOptions>,
        told: impl FnOnce(lignindb::writer::Session) -> lignindb::writer::Session,
    ) -> Result<Self, Error> {
        /// How many Merks the element with the bytes `value` hosts by
        /// its kind: none for what is no tree, one for a tree that is
        /// no indexed tree, and for an indexed tree its primary and the
        /// secondary of each axis. Bytes of an indexed tree that does
        /// not say its axes leave every position a place.
        fn places(value: &[u8]) -> usize {
            enter::hosted_by(value, [0; 32]).map_or(usize::MAX, |hosted| hosted.len())
        }
        // The writer is over pages of its own, which begin with none:
        // nothing brings what a directory holds into them, a store or
        // any other file.
        let holds = |dir: &Path| match options.vfs.read_dir(dir) {
            Ok(entries) => Ok(!entries.is_empty()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(failed(error.to_string())),
        };
        // A page store on a file that is there is opened again, with
        // the database beside it.
        let pages_dir = path.as_ref().join(PAGES);
        let again = on_a_file.is_some() && holds(&pages_dir)?;
        if !again && holds(path.as_ref())? {
            return Err(failed(
                "the directory is not empty, and the writer that keeps nothing is opened over \
                 no store",
            ));
        }
        let mut engine = Self::open_with(path, options)?;
        /// Whether the element with the bytes `value` is a tree whose
        /// data is a Merk: no tree that keeps flat records.
        fn merk_tree(value: &[u8]) -> bool {
            use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;

            let tree_type = enter::element_of(value).and_then(|element| element.tree_type());
            tree_type.is_some_and(|tree_type| !tree_type.uses_non_merk_data_storage())
        }
        let hashes = grovedb_merk::store::lignin::LigninHashes;
        let types: std::sync::Arc<dyn lignindb::writer::TreeTypes> = std::sync::Arc::new(ByElement);
        let none = lignin_tree::layer::Counter::NONE;
        let (pages, session, begun) = match on_a_file {
            None => {
                let pages = lignindb::writer::MemPages::new(hashes);
                let pages = pages.naming_no_tree_type(NO_TREE_TYPE);
                let pages = pages.with_tree_types(std::sync::Arc::clone(&types));
                let session = lignindb::writer::Session::after(none);
                let session = session.over_empty_pages(pages.epoch());
                (UnkeptPages::Memory(Box::new(pages)), session, None)
            }
            Some(store) => {
                let vfs = std::sync::Arc::clone(&options.vfs);
                let (pages, begun) = match again {
                    true => lignindb::writer::DiskPages::open_as(vfs, &pages_dir, hashes, store),
                    false => {
                        let made = options.vfs.create_dir(&pages_dir);
                        made.map_err(|error| failed(error.to_string()))?;
                        lignindb::writer::DiskPages::make_as(vfs, &pages_dir, hashes, store)
                    }
                }
                .map_err(|error| failed(error.to_string()))?;
                let pages = pages.naming_no_tree_type(NO_TREE_TYPE);
                let pages = pages.with_tree_types(std::sync::Arc::clone(&types));
                let pages = std::sync::Arc::new(pages);
                let session = lignindb::writer::Session::after(begun.covers);
                // The pages of a store that is opened again are not
                // this session's: a Merk of theirs is found through the
                // element that hosts it, which the engine tells, and
                // one that no element hosts by its entry.
                let session = match again {
                    true => {
                        let none = lignindb::writer::Namespaces::these(std::iter::empty());
                        let session = session.beginning_at(begun.covered);
                        session.over_pages(pages.epoch()).with_namespaces(none)
                    }
                    false => session.over_empty_pages(pages.epoch()),
                };
                let log: lignindb::writer::LogSink = {
                    let pages = std::sync::Arc::clone(&pages);
                    std::sync::Arc::new(move |group: &[u8]| {
                        pages.append(group).map_err(|error| error.to_string())
                    })
                };
                (
                    UnkeptPages::File(pages),
                    session.logging_to(log),
                    Some(begun),
                )
            }
        };
        let session = told(session).with_flat_kinds(keeps_flat_records);
        let session = session.with_places(places).with_merk_trees(merk_tree);
        let session = session.with_no_tree_type(NO_TREE_TYPE);
        let session = session.with_tree_types(types);
        // The Merk at the root of a grove is the base Merk of the store.
        let session = session.with_base(lignindb::txn::Subtree::new(ROOT));
        let lease = lignin_tree::node::Lease::take();
        // The commits that the open read from the log are made into
        // pages before anything reads the session.
        if let (UnkeptPages::File(pages), Some(begun), true) = (&pages, &begun, again) {
            let recovered = pages.recover(&session, begun);
            engine.recovered = Some(recovered.map_err(|error| failed(error.to_string()))?);
        }
        engine.unkept = Some((session, lease, std::sync::Arc::default()));
        engine.pages = Some(pages);
        if again {
            return Ok(engine);
        }
        // The root Merk and the namespace that no element hosts are
        // entered through the writer: its pages hold neither.
        let normal = tree_type_bytes(TreeType::NormalTree);
        let enters = hostless(&normal).map(|(subtree, tree_type)| SubtreeWrite::EnterIfAbsent {
            subtree,
            tree_type,
            host: None,
        });
        let batch = Batch {
            subtrees: &enters,
            ..Batch::default()
        };
        engine.write_alone(engine.alone(), &batch)?;
        Ok(engine)
    }

    /// Makes the commits of the writer that keeps nothing into pages of
    /// its store in memory now, and says whether there was one to make.
    /// `None` for an engine that does not write through that writer. No
    /// API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_hand_over(&self) -> Option<Result<bool, Error>> {
        let (session, ..) = self.unkept.as_ref()?;
        let handed = self.pages.as_ref()?.hand_over(session);
        Some(handed.map_err(|error| failed(error.to_string())))
    }

    /// What the open of a page store on a file made of the commits
    /// that no write-back covered: how many there were, and how many
    /// records of the pages were read for them. `None` for an engine
    /// that was not opened so ([`Self::open_over_a_store`]). No API of
    /// this crate.
    #[doc(hidden)]
    pub const fn unkept_recovered(&self) -> Option<lignindb::writer::Recovered> {
        self.recovered
    }

    /// Sets how many bytes of groups the commits of the writer that
    /// keeps nothing leave outstanding before they are handed over to
    /// its pages: one byte hands every commit over, and `usize::MAX`
    /// none. No API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_hand_over_at(&self, bytes: usize) {
        self.hand_over_at.store(bytes, Ordering::Relaxed);
    }

    /// Has every commit of the writer that keeps nothing tried where it
    /// is not handed over, as a debug build does by itself
    /// ([`Self::hand_over_where_due`]). No API of this crate
    /// ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_try_every_commit(&self) {
        self.tries_every_commit.store(true, Ordering::Relaxed);
    }

    /// How many pages the store under the writer that keeps nothing
    /// holds, and what that writer refused over them: how many
    /// transactions because they held nodes over more hand-overs than
    /// they had the pages of, and
    /// how many hand-overs because the node that hosts a Merk was
    /// stated by no commit, its record in the pages did not name the
    /// Merk as it is, and no way to it was found, or because the node
    /// that hosted a Merk before a move named it still; and how many
    /// transactions for a Merk that no element hosts. A hand-over
    /// that is refused for anything else is in none of the counts. No
    /// API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_pages(&self) -> Option<(usize, [u64; 3])> {
        let (session, ..) = self.unkept.as_ref()?;
        let refused = [
            session.refused_over_hand_overs(),
            session.refused_unstated_hosts(),
            session.refused_with_no_host(),
        ];
        Some((self.pages.as_ref()?.len(), refused))
    }

    /// The counts of the writer that keeps nothing over its pages, as
    /// one line for the end of a run: the pages, what was refused
    /// ([`Self::unkept_pages`]), what the hand-overs made whole of
    /// groups that were stated in part, and what the session holds that
    /// grows while it runs.
    ///
    /// Made whole: the Merks of the pages that a hand-over named in the
    /// record of their host, one for each Merk and none for a Merk that
    /// the same hand-over wrote first; the Merks whose rows a hand-over
    /// wrote anew, with the rows; the nodes that no node links, stated
    /// as flat rows; and the nodes that a hand-over stated as their
    /// pages have them, on the way to a host or to a node that a commit
    /// stated with nothing over it.
    ///
    /// Refused beside those: the transactions whose group would have
    /// stated one node twice, by an entry of the transaction and by a
    /// record that the commit brought, and the hand-overs that met a
    /// link which names no node. No caller is known to reach either.
    ///
    /// Not in the frozen form: the records that the commits stated
    /// which name a Merk under an element that is no tree. Pages that
    /// are made of such a record are of this writer alone: the frozen
    /// form has the host say that something hangs under it, and the
    /// Merk stand by its entry among the namespaces.
    ///
    /// Held: the prefixes of which the newest view says what stands
    /// there, those under which nothing stands any more among them; the
    /// names that commits left; the roots and the marks that commits
    /// stated; the prefixes that the session named a Merk for, and its
    /// answers of the pages; and the prefixes that the commits since
    /// the last hand-over touched. No API of this crate
    /// ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_line(&self) -> Option<String> {
        let (session, ..) = self.unkept.as_ref()?;
        let (pages, [over_hand_overs, unstated_hosts, with_no_host]) = self.unkept_pages()?;
        let [hosts, merks, rows, unlinked, on_the_way] = session.made_whole();
        let holds = session.holds();
        let under_no_tree = session.named_under_no_tree();
        let twice = session.refused_stated_twice();
        let by_key = session.refused_links_by_key();
        let unnamed = session.unnamed_holding();
        Some(format!(
            "{pages} pages; refused: {over_hand_overs} transactions over more hand-overs than \
             they had the pages of, \
             {unstated_hosts} hand-overs for a host that no commit states, {with_no_host} \
             transactions for a Merk that no element hosts, {twice} transactions for a node \
             that their group would state twice, {by_key} hand-overs for a link that names no \
             node; {unnamed} Merks with something in them that their host names no more; \
             {under_no_tree} records that name a \
             Merk under an element that is no tree (pages made of one are not in the frozen \
             form); made whole: {hosts} \
             Merks of the pages named in their hosts, {merks} Merks and {rows} rows written \
             anew, {unlinked} nodes made flat rows, {on_the_way} nodes stated on a way; held: {} \
             prefixes with what stands there, {} names left, {} roots, {} marks, {} prefixes \
             named, {} answers, {} prefixes touched for the next hand-over",
            holds.stands,
            holds.gone,
            holds.roots,
            holds.unreached,
            holds.prefixes,
            holds.answers,
            holds.touched
        ))
    }

    /// After a commit of the writer that keeps nothing: hands its
    /// commits over where they have the size that is set.
    ///
    /// A hand-over that is refused is what the commit answers that
    /// brought the commits to that size, and that commit is published
    /// all the same: what it wrote is read from then on. The commits
    /// stay with the session and the pages as they were, and every
    /// commit after it asks for the hand-over again and answers with
    /// its refusal. So a caller of this hidden open sees a refused
    /// hand-over at the commit that met it.
    ///
    /// A hand-over is refused for its group, and a group is what its
    /// commits made it: the commit that left it so may lie many commits
    /// before the hand-over. In a debug build, and where
    /// [`Self::unkept_try_every_commit`] asked for it, a commit that is
    /// not handed over is tried: the hand-over is carried out in a copy
    /// of the pages and let go, and what it would refuse is the answer
    /// of that commit. Over a store on a file the open is tried as
    /// well: the groups that the commits left in the log are laid over
    /// the pages as an open lays them, and what that open would refuse
    /// is the answer of the commit that left the log so.
    ///
    /// The open is tried behind a commit that is handed over too,
    /// before the hand-over takes the groups: its group is in the log
    /// until the pages are made, and a store that is cut off between
    /// the two opens from that log. The hand-over is made whatever the
    /// try answers, and the commit answers what the hand-over refused,
    /// else what the try did.
    fn hand_over_where_due(&self) -> Result<(), Error> {
        let (Some((session, ..)), Some(pages)) = (&self.unkept, &self.pages) else {
            return Ok(());
        };
        let tries = cfg!(debug_assertions) || self.tries_every_commit.load(Ordering::Relaxed);
        let refused = |error: lignindb::writer::WriterError| failed(error.to_string());
        if session.outstanding_bytes() < self.hand_over_at.load(Ordering::Relaxed) {
            return match tries {
                true => pages.would_hand_over(session).map_err(refused),
                false => Ok(()),
            };
        }
        let tried = match tries {
            true => pages.would_open(session).map_err(refused),
            false => Ok(()),
        };
        pages.hand_over(session).map_err(refused)?;
        tried
    }

    /// How often the dry run of an open left out what lies under a
    /// drop: the dry runs that passed with a difference left out, and
    /// the differences that they left out
    /// (`lignindb::writer::DiskPages::spared_under_a_drop`). `None` for
    /// an engine that does not write through the writer that keeps
    /// nothing. No API of this crate ([`Self::open_over_a_store`]).
    #[doc(hidden)]
    pub fn unkept_spared_under_a_drop(&self) -> Option<[u64; 2]> {
        (self.pages.as_ref()).map(UnkeptPages::spared_under_a_drop)
    }

    /// The nodes that a record of a group named and that the group did
    /// not state, over the write-backs of the store on a file: those
    /// whose place was known by what was read for the group, and those
    /// whose page was read for the node alone
    /// (`lignindb::writer::DiskPages::places_held`). `None` for an
    /// engine that does not write through the writer that keeps
    /// nothing. No API of this crate ([`Self::open_over_a_store`]).
    #[doc(hidden)]
    pub fn unkept_places_held(&self) -> Option<[u64; 2]> {
        (self.pages.as_ref()).map(UnkeptPages::places_held)
    }

    /// How many times the open of the store on a file was tried behind
    /// a commit ([`Self::hand_over_where_due`]). `None` for an engine
    /// that does not write through the writer that keeps nothing. No
    /// API of this crate ([`Self::open_over_a_store`]).
    #[doc(hidden)]
    pub fn unkept_dry_runs(&self) -> Option<u64> {
        (self.pages.as_ref()).map(UnkeptPages::dry_runs)
    }

    /// What the hand-overs of the writer that keeps nothing made whole
    /// ([`Self::unkept_line`]), in the order of that line: the Merks
    /// named in their hosts, the Merks and the rows written anew, the
    /// nodes that no node links made flat rows, and the nodes stated on
    /// a way. No API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_made_whole(&self) -> Option<[u64; 5]> {
        (self.unkept.as_ref()).map(|(session, ..)| session.made_whole())
    }

    /// What the writer that keeps nothing counted, where the engine
    /// writes through it. No API of this crate
    /// ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_counts(&self) -> Option<&lignindb::writer::Counts> {
        self.unkept.as_ref().map(|(session, ..)| session.counts())
    }

    /// How many times the snapshots under the writer that keeps nothing
    /// looked a subtree up in the subtree directory, where the engine
    /// writes through it, by what each opened the subtree for
    /// (`grovedb_merk::store::lignin::LigninLooked::ALL`). No API of this crate
    /// ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_lookups(&self) -> Option<[u64; 10]> {
        self.unkept.as_ref().map(|(.., opened)| opened.lookups())
    }

    /// How many nodes of hosts the snapshots under the writer that keeps
    /// nothing found through a place, and how many by a search for the
    /// key. No API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_hosts_found(&self) -> Option<(u64, u64)> {
        self.unkept
            .as_ref()
            .map(|(.., opened)| opened.hosts_found())
    }

    /// The hosts that the snapshots under the writer that keeps nothing
    /// looked for, through a place and by a search for the key: for
    /// each, how many answered with the root of a Merk, with nothing,
    /// and with a root of which the element does not say what it is. No
    /// API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_hosts_answered(&self) -> Option<[[u64; 3]; 2]> {
        self.unkept
            .as_ref()
            .map(|(.., opened)| opened.hosts_answered())
    }

    /// The newest view of the writer that keeps nothing, where the engine
    /// writes through it: whoever holds it reads the version it is of,
    /// whatever is committed after. No API of this crate
    /// ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_view(&self) -> Option<std::sync::Arc<lignindb::writer::View>> {
        self.unkept.as_ref().map(|(session, ..)| session.view())
    }

    /// What the writer that keeps nothing says of the root of the Merk
    /// at `path`: to `transaction`, or with none to a transaction that
    /// begins now and so reads what is committed. `None` where the
    /// engine does not write through that writer, and for a
    /// transaction that is a snapshot or the view of a scope. No API of
    /// this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_said_of_root(
        &self,
        path: &[&[u8]],
        transaction: Option<&LigninTransaction<'_>>,
    ) -> Option<Result<Option<lignindb::writer::RootSaid>, String>> {
        let (session, ..) = self.unkept.as_ref()?;
        let subtree = build_prefix(SubtreePath::from(path)).value;
        let host = path.split_last().map(|(key, parent)| {
            let above = build_prefix(SubtreePath::from(parent)).value;
            (above, *key)
        });
        match transaction {
            Some(transaction) => match &transaction.kind {
                Kind::Write(view) => view.said_of_root(subtree, host),
                Kind::Snapshot(..) | Kind::Scope(_) => None,
            },
            None => said_of_root(&session.begin(), subtree, host),
        }
    }

    /// What the group of the newest commit of the writer that keeps
    /// nothing names, held to the rules of a group as far as that
    /// writer states one, and whether the group is stated in part. No
    /// API of this crate ([`Self::open_keeping_nothing`]).
    #[doc(hidden)]
    pub fn unkept_group_named(
        &self,
    ) -> Option<(Result<lignindb::writer::GroupNamed, String>, bool)> {
        let (session, ..) = self.unkept.as_ref()?;
        Some((session.group_named(), session.group_leaves_rows_out()))
    }

    /// A transaction of the writer that keeps nothing, as the store
    /// reads and writes through it.
    fn unkept_alone(&self) -> Option<grovedb_merk::store::lignin::LigninUnkept<'_>> {
        let (session, ..) = self.unkept.as_ref()?;
        let unkept = grovedb_merk::store::lignin::LigninUnkept::new(session.begin());
        Some(unkept)
    }

    /// What a call that no transaction of a caller carries reads
    /// through: the latest version, as the engine's transactions see it.
    fn alone(&self) -> Alone<'_> {
        match self.unkept_alone() {
            Some(unkept) => Alone::Unkept(unkept),
            None => Alone::Latest(LigninSnapshot::new(self.db.snapshot())),
        }
    }

    /// Writes `batch` as one commit that no transaction of a caller
    /// carries. `read` is what the call read for it, which is let go
    /// before the database's own write; on the writer that keeps
    /// nothing the batch is applied to the transaction that made the
    /// reads, and that transaction is committed.
    fn write_alone(&self, read: Alone<'_>, batch: &Batch<'_>) -> Result<(), Error> {
        match read {
            Alone::Latest(snapshot) => {
                drop(snapshot);
                (self.db.write(batch, &mut NoStaleHashes)).map_err(write_error)?;
                Ok(())
            }
            Alone::Unkept(unkept) => {
                unkept.write(batch).map_err(merk_error)?;
                WriteView::commit(&unkept, &self.db)?;
                drop(unkept);
                self.hand_over_where_due()
            }
        }
    }

    /// A snapshot transaction on the writer that keeps nothing: a
    /// transaction of the writer that reads the version which is the
    /// latest now, and takes no write.
    fn unkept_snapshot(&self) -> Option<LigninTransaction<'_>> {
        let (session, ..) = self.unkept.as_ref()?;
        let reading = session.begin_reading();
        let reading = grovedb_merk::store::lignin::LigninUnkept::at_one_version(reading);
        Some(LigninTransaction {
            kind: Kind::Snapshot(Box::new(reading), AtomicUsize::new(0)),
            db: &self.db,
            scope_of: 0,
            known: Mutex::new(named::Known::never(Looked::Scope)),
            wrote_at_once: AtomicBool::new(false),
        })
    }

    /// A transaction of the writer that keeps nothing.
    fn unkept_transaction(&self) -> Option<LigninTransaction<'_>> {
        let (session, ..) = self.unkept.as_ref()?;
        // The version is read before the transaction begins, as
        // [`Self::start_transaction`] reads it.
        let began_at = session.version();
        let unkept = self.unkept_alone()?;
        Some(LigninTransaction {
            kind: Kind::Write(Box::new(unkept)),
            db: &self.db,
            scope_of: 0,
            known: Mutex::new(named::Known::beginning_at(began_at)),
            wrote_at_once: AtomicBool::new(false),
        })
    }

    /// The latest version that a transaction of this engine reads: the
    /// one of the database, or the one of the newest view of the writer
    /// that keeps nothing, where the engine writes through it.
    fn latest(&self) -> u64 {
        match &self.unkept {
            Some((session, ..)) => session.version(),
            None => self.db.version().get(),
        }
    }

    /// How many groups of batches this engine applied on what the
    /// batches said of their subtrees, and how many it looked for in the
    /// subtree directory, by the reason, since it was made
    /// ([`NamesTaken`]; `docs/lignindb/engine.md`, "A group that names
    /// its subtrees").
    pub fn names_taken(&self) -> NamesTaken {
        self.taken.counts()
    }

    /// What the one batch of a group owes the directory by what it says
    /// of its subtrees, or why the group takes the looks ([`named`]).
    /// With the plan, the version of the database that it was made at:
    /// the one that was the latest when the transaction began.
    fn plan(
        &self,
        transaction: &LigninTransaction<'_>,
        parts: &[LigninSettled],
        stops: &stopped::Stops,
    ) -> Result<(named::Planned, u64), Looked> {
        let mut known = transaction.known();
        if transaction.wrote_at_once.load(Ordering::SeqCst) {
            known.turn_off(Looked::WrittenPast);
        }
        known.may_plan(self.latest())?;
        #[cfg(test)]
        if a_look_is_waited_for() {
            return Err(Looked::Waited);
        }
        let [part] = parts else {
            return Err(Looked::SeveralBatches);
        };
        if !stops.says_nothing() {
            return Err(Looked::Stops);
        }
        #[cfg(test)]
        if let Some(due) = IN_A_PLAN.take() {
            beside_the_group(due);
        }
        let planned = named::plan(transaction.view(), part, &known)?;
        // The plan read the directory after the version was read. A
        // commit that was published in between is one that its reads can
        // have met and the handles of the batch have not: the plan is
        // given up, and the looks are made for this group and for every
        // group of the transaction after it.
        let made_at = self.latest();
        known.may_plan(made_at)?;
        Ok((planned, made_at))
    }

    /// The file system the database is on ([`Options::vfs`]), where this
    /// type opened it: by [`Self::open_with`], or by an open of
    /// [`Engine`]. `None` for an engine on a database that its caller
    /// opened ([`Self::new`]).
    ///
    /// The type that holds either engine asks for it, and that type is
    /// compiled only where both engines are.
    #[cfg_attr(not(feature = "rocksdb_storage"), allow(dead_code))]
    pub(crate) fn file_system(&self) -> Option<&dyn Vfs> {
        self.vfs.as_deref()
    }

    /// The LigninDB database underneath.
    pub fn database(&self) -> &Db {
        &self.db
    }

    /// The mark of a restore that did not finish, as the latest version
    /// holds it (`GroveDb::has_incomplete_restore`): the aux record that
    /// state sync keeps at the root from the first commit of a session
    /// that commits in parts until the commit at its end. It is read
    /// through a snapshot, or through a transaction of the writer that
    /// keeps nothing where the engine writes through that.
    fn incomplete_restore_mark(&self) -> Result<Option<Vec<u8>>, Error> {
        #[cfg(test)]
        if MARK_READ_FAILS.with(|fails| fails.replace(false)) {
            return Err(not_supported("a read that a test has fail"));
        }
        let alone = self.alone();
        let handle = LigninNodeStore::read_only(alone.view(), LigninSubtree::alone(ROOT));
        let aux = handle.aux();
        grovedb_storage::FlatStore::get(&aux, INCOMPLETE_RESTORE_AUX_KEY).value
    }

    /// Removes what is under `prefix`, as
    /// [`PendingPrefixDrops::delete_prefix_ranges`] says, in one commit
    /// where there is anything.
    fn delete_prefix_range(&self, prefix: &SubtreePrefix) -> Result<(), Error> {
        let namespace = *pending_prefix_drops_namespace();
        let subtree = Subtree::new(*prefix);
        let alone = self.alone();
        // Where the root-key record of the prefix is kept, and whether
        // there is one. The record of the root Merk is in its own
        // subtree and leaves with it: it is not looked for.
        let (home, key, keeps_a_root_key) = {
            let handle = LigninNodeStore::read_only(alone.view(), LigninSubtree::alone(*prefix));
            let handle = keeping_its_root_key(handle);
            let (home, key) = handle.root_key_place();
            let kept = *prefix != ROOT
                && (NodeStore::root_key(&handle).value)
                    .map_err(merk_error)?
                    .is_some();
            (home, key, kept)
        };
        // The marks of what a flat drop left behind under the prefix.
        let marks = behind::marks_of(alone.view(), prefix)?;
        let entered = match &alone {
            Alone::Latest(_) => self.entered(subtree)?,
            Alone::Unkept(_) => (alone.view().entry(prefix)).map_err(merk_error)?.is_some(),
        };
        if !entered && !keeps_a_root_key && marks.is_empty() {
            return Ok(());
        }
        let kept_record = RecordWrite::delete(Column::Roots, Subtree::new(home), &key);
        let kept_record = keeps_a_root_key.then_some(kept_record);
        let marks = (marks.iter())
            .map(|key| RecordWrite::delete(Column::Aux, Subtree::new(namespace), key));
        let every_record_of = |column| RecordWrite::DeleteRange {
            unit: Unit::new(column, subtree),
            start: &[],
            end: None,
        };
        let (subtrees, records): (Vec<_>, Vec<_>) = match *prefix == namespace {
            // What is under the namespace's own prefix. Of what it
            // keeps for other prefixes, that is the marks, which are
            // records of its aux keyspace, and no root-key record.
            true => {
                let own = [Column::Data, Column::Aux, Column::Meta].map(every_record_of);
                (Vec::new(), own.into_iter().chain(kept_record).collect())
            }
            false => {
                let drop = entered.then_some(SubtreeWrite::Drop { subtree });
                (
                    drop.into_iter().collect(),
                    kept_record.into_iter().chain(marks).collect(),
                )
            }
        };
        let batch = Batch {
            subtrees: &subtrees,
            records: &records,
            ..Batch::default()
        };
        self.write_alone(alone, &batch)
    }

    /// Whether the latest version has `subtree` in its subtree directory.
    fn entered(&self, subtree: Subtree) -> Result<bool, Error> {
        let snapshot = self.db.snapshot();
        let operation = snapshot.operation();
        let opened = operation.open(subtree).map_err(failed)?;
        Ok(opened.is_some())
    }

    /// Enters the subtrees that no element hosts and that every grove has
    /// ([`hostless`]), where the latest version does not have them: in a
    /// database that was just made, in one commit. A database that has
    /// both is not written.
    ///
    /// Each is entered if it is absent, so a write of another thread that
    /// entered one since the look is no error: the commit finds that
    /// subtree and enters the other.
    fn enter_hostless(&self) -> Result<(), Error> {
        let normal = tree_type_bytes(TreeType::NormalTree);
        let mut enters = Vec::with_capacity(2);
        for (subtree, tree_type) in hostless(&normal) {
            if !self.entered(subtree)? {
                enters.push(SubtreeWrite::EnterIfAbsent {
                    subtree,
                    tree_type,
                    host: None,
                });
            }
        }
        if enters.is_empty() {
            return Ok(());
        }
        let batch = Batch {
            subtrees: &enters,
            ..Batch::default()
        };
        (self.db.write(&batch, &mut NoStaleHashes)).map_err(write_error)?;
        Ok(())
    }
}

/// `handle`, as the engine hands a handle out: with its root-key record
/// kept by its prefix in the roots keyspace of the namespace that no
/// element hosts ([`hostless`]), unless it is the root Merk's, which
/// stays under its own prefix. A handle of the namespace's own prefix
/// keeps its record in the namespace as the record of its own subtree
/// ([`LigninNodeStore::root_key_kept_in`]).
///
/// RocksDB keeps a root-key record in a column of its own under the
/// prefix of its subtree. GroveDB's delete of a tree and its move of a
/// tree remove and copy records of the data keyspace alone, so the
/// record of a secondary of an indexed tree stays under its prefix when
/// the tree is deleted or moved away, does not come with a tree that is
/// moved, and is read by the next open of a secondary under that prefix
/// whose element names no root (`Merk::open_base`), which is charged the
/// bytes of the key in it and the fetch of the node it names. Kept in the
/// subtree, the record would leave with a drop and go with a move. Kept
/// here, it stays under the prefix of a subtree that is dropped or moved
/// away, and a moved subtree brings none. The store finds a node from
/// the root that the Merk's entry in the subtree directory names, and by
/// no such record. A record stays under its prefix, as on RocksDB, until
/// a write of it puts another or removes it, a drain names the prefix
/// ([`PendingPrefixDrops::delete_prefix_ranges`]) or the grove is wiped.
fn keeping_its_root_key(handle: LigninNodeStore<'_>) -> LigninNodeStore<'_> {
    match handle.subtree().prefix == ROOT {
        true => handle,
        false => handle.root_key_kept_in(*pending_prefix_drops_namespace()),
    }
}

/// `handle`, as the engine hands a handle out: with cursors that count
/// what flat drops left behind, by the marks that the engine keeps in the
/// aux keyspace of the namespace of the pending-drop records
/// ([`behind`], [`LigninNodeStore::left_behind_in`]).
fn counting_what_is_left(handle: LigninNodeStore<'_>) -> LigninNodeStore<'_> {
    handle.left_behind_in(*pending_prefix_drops_namespace())
}

/// The subtrees that no element hosts and that every grove has, each with
/// the tree type it is entered with: the root Merk, as a normal tree whose
/// type bytes are `normal`, and the namespace of the pending-drop records,
/// which keeps no tree. The namespace holds the pending-drop records in
/// its meta keyspace and the root-key records of the grove's subtrees in
/// its roots keyspace ([`keeping_its_root_key`]).
fn hostless(normal: &[u8]) -> [(Subtree, &[u8]); 2] {
    let namespace = Subtree::new(*pending_prefix_drops_namespace());
    [(Subtree::new(ROOT), normal), (namespace, &[])]
}

/// What a test has happen while a group is applied, with the transaction
/// the group is applied to.
#[cfg(test)]
type Between = Box<dyn FnOnce(&LigninTransaction<'_>)>;

#[cfg(test)]
type Waiting = std::cell::RefCell<std::collections::VecDeque<Between>>;

#[cfg(test)]
thread_local! {
    /// What a test has happen on its own thread between a look that says
    /// which subtrees a group enters and the application after it, one
    /// for each look and in their order.
    static AFTER_A_LOOK: Waiting =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    /// What a test has happen on its own thread after an application
    /// that the transaction refused, before the engine asks whether
    /// anything was published, one for each refusal and in their order.
    static AFTER_A_REFUSAL: Waiting =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    /// What each application of a group that failed answered, on this
    /// thread and in their order, for a test to read.
    static REFUSED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// A test's word that every group which stops below an element holds
    /// that element from its first application on this thread, as a group
    /// does once the tree pages found no room.
    static HOLDS_FROM_THE_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A test's word that a group of this thread fails where it has marked
    /// as many hosts as this and one more.
    static FAILS_TO_MARK_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// A test's word that the next group of this thread that takes a
    /// pending mark off is applied and then fails where it takes it off.
    static FAILS_TO_TAKE_A_MARK_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What a test has happen on its own thread inside a look, once: the
    /// number of reads of an entry that it comes after, and what it is.
    static AFTER_ENTRY_READS: std::cell::RefCell<Option<(usize, Box<dyn FnOnce()>)>> =
        const { std::cell::RefCell::new(None) };
    /// What a test has happen on its own thread where the next walk of a
    /// move begins, before the entry of its subtree is read, once.
    static BEFORE_A_WALK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// What a test has happen on its own thread while the next group is
    /// planned for, once: after the version of the database was read for
    /// the plan and before the plan reads the directory.
    static IN_A_PLAN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// What a test has happen on its own thread once the next group is
    /// planned for, before the group is applied or looked for, once.
    static AFTER_A_PLAN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// A test's word that the next read of the mark of a restore that did
    /// not finish fails, on this thread.
    static MARK_READ_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The steps that the looks of a group made on this thread, for a
    /// test that bounds them ([`look_step`]).
    static LOOK_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many times the looks of a group were made on this thread, for
    /// a test that holds a group to none ([`looks_made`]).
    static LOOKS_MADE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts a step of a look, for a test: a pair, a node or a named element
/// that the look comes to, by an index or on a walk. A look that comes to
/// each a bounded number of times makes as many steps as its group is
/// large, times that bound; one that looks through the group for each
/// makes as many as the group is large, squared.
#[inline]
fn look_step() {
    #[cfg(test)]
    LOOK_STEPS.set(LOOK_STEPS.get() + 1);
}

/// The steps that the looks made on this thread since they were last
/// asked for.
#[cfg(test)]
fn look_steps_taken() -> u64 {
    LOOK_STEPS.replace(0)
}

/// How many times the looks of a group were made on this thread since
/// this was last asked: once for each application of a group that was
/// looked for.
#[cfg(test)]
fn looks_made() -> u64 {
    LOOKS_MADE.replace(0)
}

/// Whether a group that stops below an element holds that element from
/// its first application: a test said so for its thread
/// ([`holding_from_the_start`]), or the tests were started with
/// `GROVEDB_TEST_HOLD_HOSTS` set, which has every test of the run do it.
#[cfg(test)]
fn holds_from_the_start() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    HOLDS_FROM_THE_START.get()
        || *ASKED.get_or_init(|| std::env::var_os("GROVEDB_TEST_HOLD_HOSTS").is_some())
}

/// Runs `run` with every group of this thread that stops below an element
/// holding that element from its first application, and gives what `run`
/// returns.
#[cfg(test)]
pub(crate) fn holding_from_the_start<T>(run: impl FnOnce() -> T) -> T {
    let before = HOLDS_FROM_THE_START.replace(true);
    let done = run();
    HOLDS_FROM_THE_START.set(before);
    done
}

/// How many applications of a group the tree pages have refused on this
/// thread for a page with no room.
#[cfg(test)]
pub(crate) fn found_no_room() -> usize {
    let no_room = |refused: &&String| refused.contains("is full of cells the write does not hold");
    REFUSED.with_borrow(|all| all.iter().filter(no_room).count())
}

/// Whether the group that has just marked its host of the place `set`
/// fails there, by a test's word, which is taken with a yes.
#[cfg(test)]
fn fails_to_mark(set: usize) -> bool {
    let fails = FAILS_TO_MARK_AFTER.get() == Some(set);
    if fails {
        FAILS_TO_MARK_AFTER.set(None);
    }
    fails
}

/// Runs `run` with the first group of this thread that marks more than
/// `after` hosts failing once it has marked one more than `after`.
#[cfg(all(test, feature = "full", grovedb_test_engine = "lignin"))]
pub(crate) fn failing_to_mark_after<T>(after: usize, run: impl FnOnce() -> T) -> T {
    FAILS_TO_MARK_AFTER.set(Some(after));
    let done = run();
    FAILS_TO_MARK_AFTER.set(None);
    done
}

/// Whether the group that is about to take a pending mark off fails there,
/// by a test's word, which is taken with the answer.
#[cfg(test)]
fn fails_to_take_a_mark_off() -> bool {
    FAILS_TO_TAKE_A_MARK_OFF.replace(false)
}

/// Runs `run` with the first group of this thread that takes a pending
/// mark off failing after it is applied, where it takes the mark off.
#[cfg(all(test, feature = "full", grovedb_test_engine = "lignin"))]
pub(crate) fn failing_to_take_a_mark_off<T>(run: impl FnOnce() -> T) -> T {
    FAILS_TO_TAKE_A_MARK_OFF.set(true);
    let done = run();
    FAILS_TO_TAKE_A_MARK_OFF.set(false);
    done
}

/// Has `happens` happen beside a group. A group that it applies itself
/// meets nothing that waits after a look or after a refusal.
#[cfg(test)]
fn beside_the_group(happens: impl FnOnce()) {
    let held = (AFTER_A_LOOK.take(), AFTER_A_REFUSAL.take());
    happens();
    AFTER_A_LOOK.set(held.0);
    AFTER_A_REFUSAL.set(held.1);
}

/// Has the next of `waiting` happen.
#[cfg(test)]
fn happen(waiting: &'static std::thread::LocalKey<Waiting>, transaction: &LigninTransaction<'_>) {
    let next = waiting.with_borrow_mut(|waiting| waiting.pop_front());
    if let Some(next) = next {
        beside_the_group(|| next(transaction));
    }
}

/// Whether a test of this thread has something happen inside the looks
/// of a group, or after an application that is refused: the group it
/// waits for takes the looks.
#[cfg(test)]
fn a_look_is_waited_for() -> bool {
    let waits = |waiting: &'static std::thread::LocalKey<Waiting>| {
        waiting.with_borrow(|waiting| !waiting.is_empty())
    };
    waits(&AFTER_A_LOOK)
        || waits(&AFTER_A_REFUSAL)
        || AFTER_ENTRY_READS.with_borrow(Option::is_some)
}

/// Counts a read of an entry by a look, and has what waits for that
/// read happen ([`AFTER_ENTRY_READS`]).
#[cfg(test)]
fn an_entry_was_read() {
    let due = AFTER_ENTRY_READS.with_borrow_mut(|waiting| match waiting {
        Some((reads, _)) if *reads > 1 => {
            *reads -= 1;
            None
        }
        waiting => waiting.take().map(|(_, due)| due),
    });
    if let Some(due) = due {
        beside_the_group(due);
    }
}

/// One writer's scope of a write transaction, as the engine keeps it: with
/// the lifetime of its borrow alone.
trait ScopeView: Send {
    fn view(&self) -> LigninView<'_>;

    fn merge(self: Box<Self>);

    fn rollback(self: Box<Self>);

    /// How many undo scopes of the scope's transaction are open.
    fn undo_scope_depth(&self) -> usize;
}

/// The writer of a write scope, with how many undo scopes of its
/// transaction were open when the scope was: none is opened or closed
/// while a write scope is open, so that many are open for as long as the
/// scope lives.
struct ScopeWriter<'t, 's> {
    writer: LigninWriter<'t, 's>,
    undo_scopes: usize,
}

impl ScopeView for ScopeWriter<'_, '_> {
    fn view(&self) -> LigninView<'_> {
        (&self.writer).into()
    }

    fn merge(self: Box<Self>) {
        self.writer.into_scope().merge();
    }

    fn rollback(self: Box<Self>) {
        self.writer.into_scope().rollback();
    }

    fn undo_scope_depth(&self) -> usize {
        self.undo_scopes
    }
}

/// A write transaction of the database, as the engine keeps it: with the
/// lifetime of its borrow alone, as it keeps a write scope
/// ([`ScopeView`]).
///
/// [`WriteTxn`] keeps its state behind a lock, and what is behind a lock
/// is given no shorter lifetime than the one it was made with. A
/// transaction of the engine that held a `WriteTxn<'db>` by its type
/// could therefore not be given a shorter `'db` either, and a caller
/// needs that: it holds a transaction beside a borrow of the database
/// that is shorter than the one the transaction was begun with, and
/// gives both to one call of `GroveDb`, which takes them with one
/// lifetime. A boxed trait object is given the shorter lifetime whatever
/// it holds. Each operation of the engine on the write transaction of a
/// [`LigninTransaction`] is one call through this trait.
trait WriteView: Send + Sync {
    fn view(&self) -> LigninView<'_>;

    fn commit(&self, db: &Db) -> Result<(), Error>;

    fn rollback(&self, db: &Db) -> Result<(), Error>;

    fn set_savepoint(&self) -> Result<(), Error>;

    fn rollback_to_savepoint(&self) -> Result<(), Error>;

    fn begin_undo_scope(&self) -> Result<(), Error>;

    fn finish_undo_scope(&self) -> Result<(), Error>;

    fn rollback_undo_scope(&self) -> Result<(), Error>;

    fn undo_scope_depth(&self) -> usize;

    fn is_poisoned(&self) -> bool;

    fn scope(&self) -> Result<Box<dyn ScopeView + '_>, Error>;

    /// Has `to` look at the transaction, once.
    fn lend(&self, to: &mut dyn FnMut(&WriteTxn<'_>));

    /// What the writer that keeps nothing says of the root of the Merk
    /// under a prefix, where the transaction is one of that writer
    /// (`lignindb::writer::Txn::said_of_root`).
    fn said_of_root(&self, _subtree: [u8; 32], _host: Option<([u8; 32], &[u8])>) -> RootSaid {
        None
    }
}

/// What the writer that keeps nothing answers of the root of a Merk:
/// `None` where the transaction is not one of that writer.
type RootSaid = Option<Result<Option<lignindb::writer::RootSaid>, String>>;

/// Asks `txn` of the root of the Merk under `subtree`, which the node
/// `host` hosts where one does.
fn said_of_root(
    txn: &lignindb::writer::Txn<'_>,
    subtree: [u8; 32],
    host: Option<([u8; 32], &[u8])>,
) -> RootSaid {
    let subtree = lignindb::txn::Subtree::new(subtree);
    let host = host.map(|(above, key)| (lignindb::txn::Subtree::new(above), key));
    let said = txn.said_of_root(subtree, host);
    Some(said.map_err(|error| error.to_string()))
}

impl WriteView for WriteTxn<'_> {
    fn view(&self) -> LigninView<'_> {
        self.into()
    }

    fn commit(&self, db: &Db) -> Result<(), Error> {
        (db.commit(self, &mut NoStaleHashes))
            .map(|_| ())
            .map_err(write_error)
    }

    fn rollback(&self, db: &Db) -> Result<(), Error> {
        db.rollback(self).map_err(txn_error)
    }

    fn set_savepoint(&self) -> Result<(), Error> {
        error::savepoint_asked(WriteTxn::set_savepoint(self))
    }

    fn rollback_to_savepoint(&self) -> Result<(), Error> {
        WriteTxn::rollback_to_savepoint(self).map_err(error::savepoint_error)
    }

    fn begin_undo_scope(&self) -> Result<(), Error> {
        WriteTxn::begin_undo_scope(self).map_err(error::savepoint_error)
    }

    fn finish_undo_scope(&self) -> Result<(), Error> {
        WriteTxn::finish_undo_scope(self).map_err(error::savepoint_error)
    }

    fn rollback_undo_scope(&self) -> Result<(), Error> {
        WriteTxn::rollback_undo_scope(self).map_err(error::savepoint_error)
    }

    fn undo_scope_depth(&self) -> usize {
        WriteTxn::undo_scope_depth(self)
    }

    fn is_poisoned(&self) -> bool {
        WriteTxn::is_poisoned(self)
    }

    fn scope(&self) -> Result<Box<dyn ScopeView + '_>, Error> {
        let scope = WriteTxn::scope(self).map_err(txn_error)?;
        // Read with the scope open: no undo scope is opened or closed
        // beside it.
        let undo_scopes = WriteTxn::undo_scope_depth(self);
        let writer = LigninWriter::new(scope);
        Ok(Box::new(ScopeWriter {
            writer,
            undo_scopes,
        }))
    }

    fn lend(&self, to: &mut dyn FnMut(&WriteTxn<'_>)) {
        to(self)
    }
}

impl WriteView for grovedb_merk::store::lignin::LigninUnkept<'_> {
    fn view(&self) -> LigninView<'_> {
        self.into()
    }

    fn said_of_root(&self, subtree: [u8; 32], host: Option<([u8; 32], &[u8])>) -> RootSaid {
        said_of_root(self.txn(), subtree, host)
    }

    fn commit(&self, _db: &Db) -> Result<(), Error> {
        match self.txn().commit() {
            Ok(_) => Ok(()),
            Err(error) if error.is_conflict() => {
                Err(Error::Commit(grovedb_storage::error::CommitError::Conflict))
            }
            Err(lignindb::writer::WriterError::ScopesOpen) => {
                Err(Error::WriteScope(WriteScopeError::ScopesOpen))
            }
            Err(error) => Err(failed(error.to_string())),
        }
    }

    fn rollback(&self, _db: &Db) -> Result<(), Error> {
        (self.txn().rollback()).map_err(|error| merk_error(error.into()))
    }

    fn set_savepoint(&self) -> Result<(), Error> {
        error::savepoint_asked(self.txn().set_savepoint())
    }

    fn rollback_to_savepoint(&self) -> Result<(), Error> {
        (self.txn().rollback_to_savepoint()).map_err(error::savepoint_error)
    }

    fn begin_undo_scope(&self) -> Result<(), Error> {
        (self.txn().begin_undo_scope()).map_err(error::savepoint_error)
    }

    fn finish_undo_scope(&self) -> Result<(), Error> {
        (self.txn().finish_undo_scope()).map_err(error::savepoint_error)
    }

    fn rollback_undo_scope(&self) -> Result<(), Error> {
        (self.txn().rollback_undo_scope()).map_err(error::savepoint_error)
    }

    fn undo_scope_depth(&self) -> usize {
        self.txn().undo_scope_depth()
    }

    fn is_poisoned(&self) -> bool {
        self.txn().is_poisoned()
    }

    fn scope(&self) -> Result<Box<dyn ScopeView + '_>, Error> {
        let view = Self::scope(self).map_err(merk_error)?;
        // Read with the scope open: no undo scope is opened or closed
        // beside it.
        let undo_scopes = self.txn().undo_scope_depth();
        Ok(Box::new(UnkeptScope { view, undo_scopes }))
    }

    fn lend(&self, _to: &mut dyn FnMut(&WriteTxn<'_>)) {}
}

/// The view of a write scope of the writer that keeps nothing, with how
/// many undo scopes of its transaction were open when the scope was.
struct UnkeptScope<'s> {
    view: grovedb_merk::store::lignin::LigninUnkept<'s>,
    undo_scopes: usize,
}

impl ScopeView for UnkeptScope<'_> {
    fn view(&self) -> LigninView<'_> {
        (&self.view).into()
    }

    fn merge(self: Box<Self>) {
        self.view.end_scope(true);
    }

    fn rollback(self: Box<Self>) {
        self.view.end_scope(false);
    }

    fn undo_scope_depth(&self) -> usize {
        self.undo_scopes
    }
}

/// What a snapshot transaction reads through: a snapshot of the
/// database, or, where the engine writes through the writer that keeps
/// nothing, a transaction of that writer which reads one version and
/// takes no write.
trait SnapshotView: Send {
    fn read_view(&self) -> LigninView<'_>;

    /// The snapshot of the pages, where the transaction is one: the
    /// reader's lower half over pages is made on it. `None` on the
    /// writer that keeps nothing, whose committed state is its layer
    /// over the pages and is read by key.
    fn pages(&self) -> Option<&LigninSnapshot<'_>>;
}

impl SnapshotView for LigninSnapshot<'_> {
    fn read_view(&self) -> LigninView<'_> {
        self.into()
    }

    fn pages(&self) -> Option<&LigninSnapshot<'_>> {
        Some(self)
    }
}

impl SnapshotView for grovedb_merk::store::lignin::LigninUnkept<'_> {
    fn read_view(&self) -> LigninView<'_> {
        self.into()
    }

    fn pages(&self) -> Option<&LigninSnapshot<'_>> {
        None
    }
}

enum Kind<'db> {
    Write(Box<dyn WriteView + 'db>),
    /// A snapshot, with how many savepoints were set on it: it has nothing
    /// to undo, and keeps the count that a transaction's stack has.
    Snapshot(Box<dyn SnapshotView + 'db>, AtomicUsize),
    Scope(Box<dyn ScopeView + 'db>),
}

/// A transaction of the LigninDB engine: a write transaction, a snapshot,
/// or the view of a write scope.
///
/// It can be given a shorter lifetime than the one it was begun with, as
/// a reference can: a function that takes `&GroveDb<LigninEngine>` and a
/// transaction, each with a lifetime of its own, gives both to a call
/// that takes them with one.
pub struct LigninTransaction<'db> {
    kind: Kind<'db>,
    /// The database of the engine that began it.
    db: &'db Db,
    /// For the view of a write scope, the place of the transaction the
    /// scope is of, by which a callback that runs on that transaction is
    /// found (`propagation::in_flight`). Zero for any other.
    scope_of: usize,
    /// What the engine keeps of the subtrees it found entered through
    /// the transaction, and whether a group of batches may be applied to
    /// it on what its batch says ([`named`]).
    known: Mutex<named::Known>,
    /// Whether a handle that writes at once wrote to the transaction
    /// since it began or was last rolled back as a whole: the handle
    /// says so itself (`LigninNodeStore::telling_that_it_wrote`).
    wrote_at_once: AtomicBool,
}

impl std::fmt::Debug for LigninTransaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match &self.kind {
            Kind::Write(_) => "LigninTransaction(write)",
            Kind::Snapshot(..) => "LigninTransaction(snapshot)",
            Kind::Scope(_) => "LigninTransaction(write scope)",
        })
    }
}

impl<'db> LigninTransaction<'db> {
    /// Refuses a write of the transaction from inside a callback of a
    /// call of `GroveDb` on it (`propagation::in_flight`). A call notes
    /// the transaction it was handed. For the view of a write scope that
    /// is the view, where the call was made through it, or the
    /// transaction its scope is of, which the view was told at its open:
    /// it is asked by both.
    fn not_inside_a_callback(&self) -> Result<(), Error> {
        let own = crate::propagation::in_flight::place(self);
        let of_a_scope = self.scope_of != 0 && crate::propagation::callback_runs_at(self.scope_of);
        match of_a_scope || crate::propagation::callback_runs_at(own) {
            true => Err(Error::NotSupported(
                crate::propagation::INSIDE_A_CALLBACK.to_owned(),
            )),
            false => Ok(()),
        }
    }

    fn snapshot(db: &'db Db) -> Self {
        let snapshot = Box::new(LigninSnapshot::new(db.snapshot()));
        let kind = Kind::Snapshot(snapshot, AtomicUsize::new(0));
        Self {
            kind,
            db,
            scope_of: 0,
            known: Mutex::new(named::Known::never(Looked::Scope)),
            wrote_at_once: AtomicBool::new(false),
        }
    }

    /// What the engine keeps of the transaction's subtrees.
    fn known(&self) -> MutexGuard<'_, named::Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in that the transaction is written past the batches of the
    /// seam: what the engine found of its subtrees holds no more, and
    /// its groups take the looks from here on.
    fn written_past(&self) {
        self.known().turn_off(Looked::WrittenPast);
    }

    fn view(&self) -> LigninView<'_> {
        match &self.kind {
            Kind::Write(transaction) => transaction.view(),
            Kind::Snapshot(snapshot, _) => snapshot.read_view(),
            Kind::Scope(scope) => scope.view(),
        }
    }

    /// Whether the transaction is a snapshot: it reads one version and
    /// refuses every write.
    pub fn is_snapshot_read(&self) -> bool {
        matches!(self.kind, Kind::Snapshot(..))
    }

    /// Opens an undo scope: a group of writes that
    /// [`Self::finish_undo_scope`] keeps and [`Self::rollback_undo_scope`]
    /// takes out. Scopes nest, and a close acts on the innermost one.
    ///
    /// These are the undo scopes of the transaction of the RocksDB engine
    /// (`grovedb_storage::rocksdb_storage::Tx`), with its names and its
    /// rules (`docs/lignindb/engine.md`, "Undo scopes"): a commit with a
    /// scope open is refused and ends the transaction, a rollback to a
    /// savepoint is refused while one is open, and a savepoint that is
    /// asked for inside one poisons the transaction. A scope is a mark in
    /// the transaction's write set (`lignindb::savepoint`): no value is
    /// kept for it, and what it undoes leaves the write set.
    ///
    /// A snapshot opens none, a transaction that is poisoned opens none,
    /// and the view of a write scope opens none
    /// ([`WriteScopeError::ScopesOpen`]).
    pub fn begin_undo_scope(&self) -> Result<(), Error> {
        match &self.kind {
            Kind::Write(transaction) => transaction.begin_undo_scope(),
            Kind::Snapshot(..) => Err(Error::SnapshotReadOnlyTransaction("begin undo")),
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    /// Closes the innermost undo scope and keeps its writes, which then
    /// belong to the scope around it, or to none. With no scope open it
    /// fails and does not poison the transaction.
    pub fn finish_undo_scope(&self) -> Result<(), Error> {
        match &self.kind {
            Kind::Write(transaction) => transaction.finish_undo_scope(),
            Kind::Snapshot(..) => Err(error::savepoint_error(SavepointError::NoUndoScope)),
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    /// Closes the innermost undo scope and takes out every write made
    /// since it was opened. Whatever was read through the transaction
    /// before must be read again: a batch that is not applied, a
    /// continuation and a Merk that is held open are of the state the
    /// rollback took back. With no scope open it fails and does not
    /// poison the transaction.
    ///
    /// It is refused from inside a callback of a call of `GroveDb` on the
    /// transaction, as a rollback to a savepoint is
    /// (`propagation::in_flight`).
    pub fn rollback_undo_scope(&self) -> Result<(), Error> {
        self.not_inside_a_callback()?;
        // What the engine found of the subtrees can be of a write that
        // the rollback takes out.
        self.known().forget();
        match &self.kind {
            Kind::Write(transaction) => transaction.rollback_undo_scope(),
            Kind::Snapshot(..) => Err(error::savepoint_error(SavepointError::NoUndoScope)),
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    /// How many undo scopes are open: none on a snapshot, and for the
    /// view of a write scope those of the transaction its scope is of.
    ///
    /// Closing is positional. A caller that has to know that it closed
    /// its own scope compares the depth before its open with the depth
    /// after its close, and one that commits asks for a depth of zero
    /// first: a commit with a scope open is refused, and the transaction
    /// is over.
    pub fn undo_scope_depth(&self) -> usize {
        match &self.kind {
            Kind::Write(transaction) => transaction.undo_scope_depth(),
            Kind::Snapshot(..) => 0,
            Kind::Scope(scope) => scope.undo_scope_depth(),
        }
    }

    /// Whether the transaction is poisoned: a savepoint was asked for
    /// inside an undo scope. It is read and no more, its commit is
    /// refused, and only a rollback of the whole transaction makes it
    /// usable again. A snapshot is never poisoned, and neither is a
    /// transaction with a write scope open.
    pub fn is_poisoned(&self) -> bool {
        match &self.kind {
            Kind::Write(transaction) => transaction.is_poisoned(),
            Kind::Snapshot(..) | Kind::Scope(_) => false,
        }
    }

    /// Has `with` look at the write transaction of the database
    /// underneath, and returns what it answers. For a transaction that is
    /// no write transaction, a snapshot or the view of a write scope,
    /// `with` is not called and the answer is `None`.
    ///
    /// The write transaction is lent for the call and not handed out: the
    /// engine keeps it with the lifetime of its borrow alone, so it has
    /// no `WriteTxn<'db>` to name.
    pub fn with_write_transaction<T>(&self, with: impl FnOnce(&WriteTxn<'_>) -> T) -> Option<T> {
        let Kind::Write(transaction) = &self.kind else {
            return None;
        };
        self.written_past();
        let mut with = Some(with);
        let mut answer = None;
        transaction.lend(&mut |transaction| {
            if let Some(with) = with.take() {
                answer = Some(with(transaction));
            }
        });
        answer
    }
}

impl LigninEngine {
    /// [`Engine::open_write_scope`], for a transaction that a call notes
    /// by `noted_at` while its caller's code runs: its own place, or the
    /// place of what an engine around this one hands out for it. No scope
    /// is opened from inside a callback of a call on the transaction.
    pub(super) fn open_write_scope_of<'a>(
        &'a self,
        transaction: &'a LigninTransaction<'_>,
        noted_at: usize,
    ) -> Result<LigninWriteScope<'a>, Error> {
        if crate::propagation::callback_runs_at(noted_at) {
            return Err(Error::NotSupported(
                crate::propagation::INSIDE_A_CALLBACK.to_owned(),
            ));
        }
        let db = transaction.db;
        let of = transaction;
        match &transaction.kind {
            Kind::Write(transaction) => {
                let writer: Box<dyn ScopeView + '_> = transaction.scope()?;
                // What is written through the scope is written past the
                // batches of the transaction.
                of.written_past();
                let view = Box::new(LigninTransaction {
                    kind: Kind::Scope(writer),
                    db,
                    scope_of: noted_at,
                    known: Mutex::new(named::Known::never(Looked::Scope)),
                    wrote_at_once: AtomicBool::new(false),
                });
                let view_of = crate::propagation::in_flight::view_of(&*view, noted_at);
                Ok(LigninWriteScope {
                    view_of: Some(view_of),
                    view,
                })
            }
            Kind::Snapshot(..) => Err(Error::SnapshotReadOnlyTransaction("write scope")),
            Kind::Scope(_) => Err(not_supported(
                "a write scope that is opened on the view of another",
            )),
        }
    }
}

impl EngineBatch for LigninBatch {
    fn next_operation(&self) {
        LigninBatch::next_operation(self)
    }

    fn take_pending(&self) -> Self {
        LigninBatch::take_pending(self)
    }

    fn merge_overwriting(&self, other: Self) {
        LigninBatch::merge_overwriting(self, other)
    }
}

/// Settled batches that wait to be applied to their transaction together,
/// in the order they were settled.
#[derive(Debug, Default)]
pub struct LigninWriteGroup {
    parts: Vec<LigninSettled>,
    pending_cost: OperationCost,
}

impl WriteGroup for LigninWriteGroup {
    fn pending_cost(&self) -> &OperationCost {
        &self.pending_cost
    }
}

impl<'db> SubtreeHandle<'db> for LigninNodeStore<'db> {
    type Aux<'a>
        = LigninKeyspace<'a, 'db>
    where
        Self: 'a;
    type Meta<'a>
        = LigninKeyspace<'a, 'db>
    where
        Self: 'a;

    fn aux(&self) -> Self::Aux<'_> {
        LigninNodeStore::aux(self)
    }

    fn meta(&self) -> Self::Meta<'_> {
        LigninNodeStore::meta(self)
    }
}

/// One writer's part of a write transaction of the LigninDB engine. A
/// scope that is dropped is rolled back.
///
/// The transaction that shows it is on the heap, in one place for as long
/// as the scope lives, and is said to be the view of the transaction the
/// scope is of (`propagation::in_flight`).
pub struct LigninWriteScope<'db> {
    /// `None` for a scope that an engine around this one shows by a
    /// transaction of its own, which says it there. It is before the
    /// view, and so ends before the view leaves its place.
    view_of: Option<crate::propagation::in_flight::ViewOf>,
    view: Box<LigninTransaction<'db>>,
}

impl<'db> LigninWriteScope<'db> {
    /// The transaction that shows the scope, taken from its place once it
    /// is said nowhere any more.
    fn end(self) -> LigninTransaction<'db> {
        let Self { view_of, view } = self;
        drop(view_of);
        *view
    }
}

#[cfg(feature = "rocksdb_storage")]
impl<'db> LigninWriteScope<'db> {
    /// The scope as the transaction that shows it. Dropped, it is rolled
    /// back, as the scope is.
    pub(super) fn into_view(self) -> LigninTransaction<'db> {
        self.end()
    }

    /// The scope of the transaction that [`Self::into_view`] gave.
    pub(super) fn from_view(view: LigninTransaction<'db>) -> Self {
        Self {
            view_of: None,
            view: Box::new(view),
        }
    }
}

impl std::fmt::Debug for LigninWriteScope<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LigninWriteScope").finish_non_exhaustive()
    }
}

/// The records of the data keyspace of a subtree, as a move walks them:
/// the nodes of its Merk, each as the record Merk encodes of it, or the
/// flat records of a tree that keeps its data flat.
#[derive(Debug)]
enum Records<'db> {
    Nodes(LigninCursor<'db>),
    Flat(LigninFlatCursor<'db>),
}

/// A subtree on its way to another prefix on the LigninDB engine.
///
/// The subtree is not copied: it goes to its new prefix with the batch,
/// its nodes where they are (`tree-layout.md` D5), where the batch is
/// applied ([`moved`]), and the batch says so
/// ([`LigninBatch::move_subtree`]): where the subtree is entered when the
/// walk begins, and otherwise where it is entered when the walk ends,
/// which a commit beside the transaction made so. The cursor of the walk
/// reads the committed state as it was when the cursor was made, with
/// the transaction's own writes: it shows no record of a subtree that
/// was entered after that.
/// What a move is charged on existing
/// GroveVersions is what the copy of RocksDB is charged, record by
/// record, so each step reads the next record through a cursor of the
/// transaction, at a cursor's cost, shows it to the caller, and stages
/// for it the two charges of the copy: the put where the record lands,
/// with the bill the caller gives, and the delete where it leaves, which
/// frees nothing. No record is written.
#[derive(Debug)]
pub struct LigninSubtreeMove<'db> {
    /// The walk of the records, or `None` for a move that is refused:
    /// nothing is asked of the subtree then.
    records: Option<Records<'db>>,
    /// The handle the subtree is read by where it is.
    source: LigninNodeStore<'db>,
    from: SubtreePrefix,
    to: SubtreePrefix,
    batch: &'db LigninBatch,
    /// Whether the batch was told of the move.
    told: bool,
    /// Why the move is not made: the writer's commits go to a log,
    /// which takes no commit with a move. The batch was told of none.
    refused: Option<String>,
}

impl SubtreeMove for LigninSubtreeMove<'_> {
    fn move_next<T>(
        &mut self,
        inspect: impl FnOnce(&[u8], &[u8]) -> Result<T, crate::Error>,
        bill: impl FnOnce(&[u8], &[u8]) -> KeyValueStorageCost,
    ) -> CostResult<Option<T>, crate::Error> {
        let Self {
            records,
            source,
            from,
            to,
            batch,
            told,
            refused,
        } = self;
        let records = match (refused, records) {
            (None, Some(records)) => records,
            (refused, _) => {
                let why = refused
                    .as_deref()
                    .unwrap_or("a move with no walk of its records");
                let refused = crate::Error::from(error::failed(why));
                return Err(refused).wrap_with_cost(OperationCost::default());
            }
        };
        let staged = || Ok(()).wrap_with_cost(OperationCost::default());
        let land = |key: &[u8], record: &[u8]| {
            batch.charge_landed(to, key, record.len(), bill(key, record));
            staged()
        };
        // Billed where it lands. In a swap the charge of the record that
        // the other move lands under the same key stands against this one.
        let clear = |key: &[u8]| {
            batch.charge_cleared(from, key, KeyValueStorageCost::default());
            staged()
        };
        let moved = match records {
            Records::Nodes(cursor) => move_record(cursor, inspect, land, clear),
            Records::Flat(cursor) => move_record(cursor, inspect, land, clear),
        };
        let mut cost = OperationCost::default();
        let found = cost_return_on_error!(&mut cost, moved);
        if found.is_none() && !*told {
            // The walk has ended on a subtree that was not entered when
            // it began. Where it is entered now, a commit beside the
            // transaction entered it since, whatever the walk saw of it:
            // the batch holds the move. Where it is not, the batch is told
            // that the walk found none.
            let entry = source.entry().map_err(merk_error);
            let entry = cost_return_on_error_no_add!(cost, entry.map_err(crate::Error::from));
            match entry {
                Some(_) => batch.move_subtree(from, to),
                None => batch.move_of_none(from, to),
            }
            *told = true;
        }
        Ok(found).wrap_with_cost(cost)
    }
}

impl Drop for LigninEngine {
    /// A database that holds the commits of a restore that did not finish
    /// is left out of the check that a close makes in a debug build
    /// ([`Self::new`], `Db::unchecked_at_close`): its elements can commit
    /// to Merks that were not restored, which that check reports, and its
    /// owner closes it to discard it. For a database with no such mark
    /// the engine changes nothing of the close, and so for one whose
    /// restore committed at its end, which takes the mark away.
    ///
    /// The close is taken out of the check only on a mark that was read:
    /// where the read of the mark fails, the engine changes nothing of
    /// the close. While the thread is panicking it reads nothing.
    fn drop(&mut self) {
        if !cfg!(debug_assertions) || std::thread::panicking() {
            return;
        }
        if matches!(self.incomplete_restore_mark(), Ok(Some(_))) {
            self.db.unchecked_at_close();
        }
    }
}

/// What a call of the engine that no transaction of a caller carries
/// reads through: a snapshot of the latest version, or, where the engine
/// writes through the writer that keeps nothing, a transaction of that
/// writer, whose newest view is the latest version there.
enum Alone<'a> {
    Latest(LigninSnapshot<'a>),
    Unkept(grovedb_merk::store::lignin::LigninUnkept<'a>),
}

impl Alone<'_> {
    fn view(&self) -> LigninView<'_> {
        match self {
            Self::Latest(snapshot) => snapshot.into(),
            Self::Unkept(unkept) => unkept.into(),
        }
    }
}

/// How often a write that no transaction of a caller carries is made
/// again where a commit beside it met what it read: on the writer that
/// keeps nothing such a write is a transaction with its reads, and the
/// database's own write reads nothing.
const WRITES_AGAIN: usize = 8;

/// `once` until it ends otherwise than with the conflict of a commit, a
/// few times ([`WRITES_AGAIN`]).
fn past_conflicts(once: impl Fn() -> Result<(), Error>) -> Result<(), Error> {
    let mut left = WRITES_AGAIN;
    loop {
        match once() {
            Err(Error::Commit(grovedb_storage::error::CommitError::Conflict)) if left > 0 => {
                left -= 1;
            }
            ended => return ended,
        }
    }
}

impl PendingPrefixDrops for LigninEngine {
    fn pending_prefix_drop_records(&self) -> Result<Vec<PendingPrefixDropRecord>, Error> {
        let alone = self.alone();
        let namespace = LigninSubtree::alone(*pending_prefix_drops_namespace());
        let handle = LigninNodeStore::read_only(alone.view(), namespace);
        let meta = handle.meta();
        let mut cursor = grovedb_storage::FlatStore::cursor(&meta);
        let mut records = Vec::new();
        cursor.seek_to_first().unwrap();
        while cursor.valid().unwrap() {
            if let (Some(key), Some(value)) = (cursor.key().unwrap(), cursor.value().unwrap()) {
                records.push(PendingPrefixDropRecord::decode(key, value)?);
            }
            cursor.next().unwrap();
        }
        cursor.status()?;
        Ok(records)
    }

    /// Removes what is under each of `prefixes`, outside any transaction
    /// of a caller. Where the engine writes through the writer that
    /// keeps nothing, the reads and the write of a prefix are one
    /// transaction of that writer, which is made again where a commit
    /// beside it met what it read.
    /// A subtree that the latest version has entered under the prefix is
    /// dropped, with every subtree below it, but for the namespace of the
    /// root-key records (below), and the root-key record that
    /// is kept for the prefix outside its subtree
    /// ([`keeping_its_root_key`]) is removed, as the range delete of
    /// RocksDB covers the roots column. The marks of what a flat drop
    /// left behind under the prefix ([`behind`]) are removed with them.
    /// A prefix is one commit where it has any of the three, and no
    /// write where it has none.
    ///
    /// A flat drop on this engine drops the subtree with its element, in
    /// the drop's own commit (`transactions.md` 14.5 D3), so the drain of
    /// its pending-drop record finds nothing entered under the record's
    /// prefixes, unless a write that no element leads to entered a
    /// subtree under one of them since. What it does find is the root-key
    /// record of each of those prefixes that has one, and the marks of
    /// those that held a record. GroveDB drains a pending-drop record
    /// once the path of the dropped tree leads to no element. The call
    /// itself looks at none of this: a prefix that is entered is dropped,
    /// whatever leads to it.
    ///
    /// The namespace that keeps those records is not dropped where its
    /// own prefix is given, which the record of no flat drop of GroveDB
    /// names. The records of its data, aux and meta keyspaces are
    /// removed, the marks of every prefix among them, and of its roots
    /// keyspace its own root-key record, in one commit. The root-key
    /// records that it keeps for other prefixes stay, as they do on
    /// RocksDB, where they are under those prefixes. The transaction
    /// refuses the removal by range of the data keyspace of a subtree
    /// whose Merk has a root, so the call fails while a Merk under the
    /// namespace's prefix has a node.
    fn delete_prefix_ranges(&self, prefixes: &[SubtreePrefix]) -> Result<(), Error> {
        for prefix in prefixes {
            if *prefix == [0xFF; 32] {
                // The words of the RocksDB engine, which refuses the same.
                return Err(Error::StorageError(
                    "delete_prefix_ranges: refusing to range-delete the all-0xFF prefix"
                        .to_string(),
                ));
            }
            past_conflicts(|| self.delete_prefix_range(prefix))?;
        }
        Ok(())
    }

    fn remove_pending_prefix_drop_record(
        &self,
        primary_prefix: &SubtreePrefix,
    ) -> Result<(), Error> {
        let namespace = Subtree::new(*pending_prefix_drops_namespace());
        let delete = [RecordWrite::delete(Column::Meta, namespace, primary_prefix)];
        let batch = Batch {
            records: &delete,
            ..Batch::default()
        };
        past_conflicts(|| self.write_alone(self.alone(), &batch))
    }
}

/// The subtree at `path` as a handle names it, at the cost of deriving
/// its prefix from the path (`cost-model.md` P1). With `hosted` it names
/// the element that hosts it: the one under the last segment of the path,
/// in the subtree of the segments before.
fn named<'b, B: AsRef<[u8]> + 'b>(
    path: SubtreePath<'b, B>,
    hosted: bool,
) -> CostContext<LigninSubtree> {
    let host = match path.derive_parent() {
        Some((parent, key)) if hosted => Some((build_prefix(parent).value, key.to_vec())),
        _ => None,
    };
    build_prefix(path).map(|prefix| LigninSubtree {
        prefix,
        host: host.map(|(subtree, key)| LigninHost {
            subtree,
            key,
            hosted: vec![prefix],
        }),
    })
}

/// The subtree `prefix` as a handle names it that was opened beside the
/// subtree of the element at `path`. With `hosted` it names that element,
/// and of what the element hosts the subtree of its own path: the place
/// of `prefix` among them is the element's to say, and the engine reads
/// it there when the handle's batch is applied ([`enter`]). The prefixes
/// of the path and of the Merk that holds the element are derived for it
/// and not charged.
fn beside<'b, B: AsRef<[u8]> + 'b>(
    path: SubtreePath<'b, B>,
    prefix: SubtreePrefix,
    hosted: bool,
) -> LigninSubtree {
    let host = match path.derive_parent() {
        Some((parent, key)) if hosted => Some(LigninHost {
            subtree: build_prefix(parent).value,
            key: key.to_vec(),
            hosted: vec![build_prefix(path).value],
        }),
        _ => None,
    };
    LigninSubtree { prefix, host }
}

/// Tells `view` the element that hosts the subtree `prefix`, which a
/// caller opens with its path in hand: the one under the last segment of
/// `path`, in the subtree of the segments before, where `prefix` is the
/// prefix of `path` itself. A subtree that the element hosts beside that
/// one is not told, since its place among them is the element's to say,
/// and neither is the subtree of the empty path, which nothing hosts.
///
/// The Merk that the element is in hangs under an element too, and the
/// view asks for it with the subtree: so the host of each Merk above is
/// told as well, from the innermost outwards, and no further than the
/// first that the view takes nothing of, which it has heard of before.
///
/// A subtree beside the path's own is a secondary of the tree at the
/// path, under the tag of one of its axes. Which place it has among the
/// Merks of the element is the element's to say, and another once the
/// element is written again with other axes: the view is told that the
/// subtree is not the first, with the subtree of the path's own, and
/// one that reads the element finds the place from it at each ask. A
/// batch that deletes a tree opens the three by their prefixes
/// whatever the tree is: under a tree that is not indexed, or not on
/// that axis, the element hosts no such subtree.
///
/// A view that finds a subtree by its prefix takes nothing and derives
/// nothing, and the engine calls this only where it keeps nothing: no
/// other view of it takes a host. The writer that keeps nothing asks
/// once for a prefix.
fn tell_host<'b, B: AsRef<[u8]> + 'b>(
    view: LigninView<'_>,
    path: &SubtreePath<'b, B>,
    prefix: &SubtreePrefix,
) {
    let (mut hung, mut of) = (path.clone(), *prefix);
    // The prefix of the first is the caller's, and may be of a subtree
    // beside the path's own: those above are derived here.
    let mut given = true;
    let beside = std::cell::Cell::new(false);
    loop {
        let above = std::cell::Cell::new(None);
        let taken = view.tell_host(&of, &|| {
            let (parent, key) = hung.derive_parent()?;
            if given {
                let own = build_prefix(hung.clone()).value;
                if own != of {
                    let axes = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];
                    let mut tags = axes.iter().map(|axis| axis.tag());
                    beside.set(tags.any(|tag| secondary_prefix_for(&own, tag).value == of));
                    return None;
                }
            }
            let host = build_prefix(parent).value;
            above.set(Some(host));
            Some(LigninHosted {
                subtree: host,
                key: key.to_vec(),
                position: 0,
            })
        });
        if beside.take() {
            // The view finds the Merk of the element through the hosts
            // of the path: those are told as well.
            let own = build_prefix(hung.clone()).value;
            view.tell_host_from(&of, &own, &|| {
                let (parent, key) = hung.derive_parent()?;
                Some(LigninHosted {
                    subtree: build_prefix(parent).value,
                    key: key.to_vec(),
                    position: 1,
                })
            });
            tell_host(view, &hung, &own);
            return;
        }
        // A view that took nothing is told nothing further, and
        // nothing is derived for it.
        if !taken {
            return;
        }
        let (Some(host), Some((parent, _))) = (above.take(), hung.derive_parent()) else {
            return;
        };
        (hung, of, given) = (parent, host, false);
    }
}

/// The subtree with `prefix` as a handle names it: with the element that
/// hosts it where a write through the handle has to say so, read from the
/// subtree directory as the transaction has it. A read that the
/// transaction refuses names no host, and the handle's own reads and
/// writes meet the refusal.
fn named_by_prefix(prefix: SubtreePrefix, view: Option<LigninView<'_>>) -> LigninSubtree {
    let alone = LigninSubtree::alone(prefix);
    let Some(view) = view else {
        return alone;
    };
    let entry = view.entry(&prefix);
    match entry.ok().flatten().and_then(|entry| entry.host) {
        // A subtree at a later position is one of several that its
        // element hosts, which a handle by prefix cannot name: it is
        // written through a handle that was opened beside the first
        // ([`beside`]).
        Some(host) if host.position == 0 => LigninSubtree {
            prefix,
            host: Some(LigninHost {
                subtree: host.subtree,
                key: host.key,
                hosted: vec![prefix],
            }),
        },
        _ => alone,
    }
}

impl Engine for LigninEngine {
    type Applied = LigninApplied;
    type Batch = LigninBatch;
    type ImmediateSubtree<'db> = LigninNodeStore<'db>;
    type Subtree<'db> = LigninNodeStore<'db>;
    type SubtreeMove<'db> = LigninSubtreeMove<'db>;
    type Transaction<'db> = LigninTransaction<'db>;
    type WriteGroup = LigninWriteGroup;
    type WriteScope<'db> = LigninWriteScope<'db>;

    fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Self::open_with(path, &Options::default())
    }

    fn open_checkpoint<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Self::open_checkpoint_at(path.as_ref())
    }

    fn create_checkpoint<P: AsRef<Path>>(&self, path: P) -> Result<(), Error> {
        self.checkpoint_at(path.as_ref())
    }

    fn delete_checkpoint<P: AsRef<Path>>(path: P) -> Result<(), crate::Error> {
        Self::delete_checkpoint_at(path.as_ref()).map_err(Into::into)
    }

    fn flush(&self) -> Result<(), Error> {
        // The writer that keeps nothing has nothing that a sync would
        // make durable, and the pages under it are not written: the
        // call answers and syncs nothing. Over a page store on a file
        // it makes every commit durable that has happened.
        if self.unkept.is_some() {
            if let Some(UnkeptPages::File(pages)) = &self.pages {
                pages.sync().map_err(|error| failed(error.to_string()))?;
            }
            return Ok(());
        }
        self.db.flush().map(|_| ()).map_err(failed)
    }

    fn wipe(&self) -> Result<(), Error> {
        // The writer that keeps nothing reads the pages as its base and
        // writes none of them. A wipe of the pages under it would leave
        // everything that its layer holds, and a read after it would
        // answer what was wiped: it is refused by name.
        if self.unkept.is_some() {
            let refused = grovedb_merk::store::lignin::LigninUnkept::does_not_take("a wipe");
            return Err(merk_error(refused));
        }
        // One commit: the wipe, and the two subtrees every grove has.
        let normal = tree_type_bytes(TreeType::NormalTree);
        (self.db.wipe_entering(&hostless(&normal))).map_err(write_error)?;
        Ok(())
    }

    fn start_transaction(&self) -> LigninTransaction<'_> {
        // The version is read before the transaction begins: what a
        // handle of the transaction reads is read after it.
        if let Some(unkept) = self.unkept_transaction() {
            return unkept;
        }
        let began_at = self.db.version().get();
        LigninTransaction {
            kind: Kind::Write(Box::new(self.db.begin())),
            db: &self.db,
            scope_of: 0,
            known: Mutex::new(named::Known::beginning_at(began_at)),
            wrote_at_once: AtomicBool::new(false),
        }
    }

    fn start_snapshot_read_transaction(&self) -> LigninTransaction<'_> {
        if let Some(unkept) = self.unkept_snapshot() {
            return unkept;
        }
        LigninTransaction::snapshot(&self.db)
    }

    fn start_read_transaction(&self) -> LigninTransaction<'_> {
        if let Some(unkept) = self.unkept_snapshot() {
            return unkept;
        }
        LigninTransaction::snapshot(&self.db)
    }

    fn commit_transaction(&self, transaction: LigninTransaction<'_>) -> CostResult<(), Error> {
        // A transaction that is not finalized is refused here too, for a
        // commit that is made past `GroveDb::commit_transaction`: the
        // engine's own refusal (CM1) is of a host that is marked pending,
        // which a stop at a tree that keeps its data flat does not make
        // one.
        let not_finalized = match &transaction.kind {
            Kind::Write(_) => super::finalized(self, &transaction),
            Kind::Snapshot(..) | Kind::Scope(_) => Ok(()),
        };
        let committed = match (&transaction.kind, not_finalized) {
            (Kind::Write(_), Err(refused)) => Err(refused),
            (Kind::Write(transaction), Ok(())) => transaction.commit(&self.db),
            (Kind::Snapshot(..), _) => Err(Error::SnapshotReadOnlyTransaction("commit")),
            (Kind::Scope(_), _) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        };
        // A commit ends its transaction however it ends (CM6): one that
        // the engine left open is given up here.
        drop(transaction);
        let committed = committed.and_then(|()| self.hand_over_where_due());
        committed.wrap_with_cost(OperationCost::default())
    }

    fn rollback_transaction(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        transaction.not_inside_a_callback()?;
        match &transaction.kind {
            Kind::Write(written) => {
                let rolled_back = written.rollback(&self.db);
                // The transaction holds no write: it is as one that
                // begins here.
                let began_at = self.latest();
                *transaction.known() = named::Known::beginning_at(began_at);
                transaction.wrote_at_once.store(false, Ordering::SeqCst);
                rolled_back
            }
            Kind::Snapshot(..) => Ok(()),
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    fn set_savepoint(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        match &transaction.kind {
            Kind::Write(transaction) => transaction.set_savepoint(),
            Kind::Snapshot(_, savepoints) => {
                savepoints.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    fn rollback_to_savepoint(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        transaction.not_inside_a_callback()?;
        // What the engine found of the subtrees can be of a write that
        // the rollback takes out.
        transaction.known().forget();
        match &transaction.kind {
            Kind::Write(transaction) => transaction.rollback_to_savepoint(),
            Kind::Snapshot(_, savepoints) => savepoints
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |set| {
                    set.checked_sub(1)
                })
                .map(|_| ())
                .map_err(|_| error::savepoint_error(SavepointError::NoSavepoint)),
            Kind::Scope(_) => Err(Error::WriteScope(WriteScopeError::ScopesOpen)),
        }
    }

    fn begin_undo_scope(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        transaction.begin_undo_scope()
    }

    fn finish_undo_scope(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        transaction.finish_undo_scope()
    }

    fn rollback_undo_scope(&self, transaction: &LigninTransaction<'_>) -> Result<(), Error> {
        transaction.rollback_undo_scope()
    }

    fn undo_scope_depth(&self, transaction: &LigninTransaction<'_>) -> usize {
        transaction.undo_scope_depth()
    }

    fn is_poisoned(&self, transaction: &LigninTransaction<'_>) -> bool {
        transaction.is_poisoned()
    }

    fn open_write_scope<'a>(
        &'a self,
        transaction: &'a LigninTransaction<'_>,
    ) -> Result<LigninWriteScope<'a>, Error> {
        self.open_write_scope_of(
            transaction,
            crate::propagation::in_flight::place(transaction),
        )
    }

    fn scope_transaction<'s, 'a: 's>(scope: &'s LigninWriteScope<'a>) -> &'s LigninTransaction<'a> {
        &scope.view
    }

    fn merge_write_scope(&self, scope: LigninWriteScope<'_>) -> Result<(), Error> {
        // A merge is a write of the transaction the scope is of. From
        // inside a callback of a call on that transaction the scope is
        // not merged: it ends here as one that is dropped does.
        let view = scope.end();
        if view.scope_of != 0 && crate::propagation::callback_runs_at(view.scope_of) {
            return Err(Error::NotSupported(
                crate::propagation::INSIDE_A_CALLBACK.to_owned(),
            ));
        }
        if let Kind::Scope(scope) = view.kind {
            scope.merge();
        }
        Ok(())
    }

    fn rollback_write_scope(&self, scope: LigninWriteScope<'_>) -> Result<(), Error> {
        let view = scope.end();
        if let Kind::Scope(scope) = view.kind {
            scope.rollback();
        }
        Ok(())
    }

    fn rolls_back_write_scopes(&self) -> bool {
        true
    }

    fn subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        batch: Option<&'a LigninBatch>,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        // A handle that writes is told its path: what a batch drops is
        // found by it ([`over`], [`gone`]).
        let segments = batch.map(|_| path.to_vec());
        // Only the views of an engine that keeps nothing take a host.
        let hung = self.unkept.is_some().then(|| path.clone());
        named(path, batch.is_some()).map(|subtree| {
            if let Some(hung) = &hung {
                tell_host(transaction.view(), hung, &subtree.prefix);
            }
            let handle = LigninNodeStore::deferred(transaction.view(), subtree, batch);
            let handle = keeping_its_root_key(handle);
            let handle = counting_what_is_left(handle);
            match segments {
                Some(segments) => handle.at_path(segments),
                None => handle,
            }
        })
    }

    fn subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        batch: Option<&'a LigninBatch>,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>> {
        let view = transaction.view();
        let subtree = named_by_prefix(prefix, batch.map(|_| view));
        let handle = keeping_its_root_key(LigninNodeStore::deferred(view, subtree, batch));
        counting_what_is_left(handle).wrap_with_cost(OperationCost::default())
    }

    /// As [`Self::subtree_by_prefix`], with the view told the element
    /// that hosts the subtree ([`tell_host`]).
    fn subtree_by_prefix_under<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        batch: Option<&'a LigninBatch>,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        if self.unkept.is_some() {
            tell_host(transaction.view(), &path, &prefix);
        }
        self.subtree_by_prefix(prefix, batch, transaction)
    }

    fn subtree_beside<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        batch: Option<&'a LigninBatch>,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        // Only the views of an engine that keeps nothing take a host:
        // the subtree is one that the element at the path hosts beside
        // its own.
        if self.unkept.is_some() {
            tell_host(transaction.view(), &path, &prefix);
        }
        let subtree = beside(path, prefix, batch.is_some());
        let handle = LigninNodeStore::deferred(transaction.view(), subtree, batch);
        counting_what_is_left(keeping_its_root_key(handle)).wrap_with_cost(OperationCost::default())
    }

    fn immediate_subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        let hung = self.unkept.is_some().then(|| path.clone());
        named(path, true).map(|subtree| {
            if let Some(hung) = &hung {
                tell_host(transaction.view(), hung, &subtree.prefix);
            }
            let handle = LigninNodeStore::immediate(transaction.view(), subtree)
                .telling_that_it_wrote(&transaction.wrote_at_once);
            counting_what_is_left(keeping_its_root_key(handle))
        })
    }

    fn immediate_subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>> {
        let view = transaction.view();
        let subtree = named_by_prefix(prefix, Some(view));
        let handle = LigninNodeStore::immediate(view, subtree)
            .telling_that_it_wrote(&transaction.wrote_at_once);
        let handle = keeping_its_root_key(handle);
        counting_what_is_left(handle).wrap_with_cost(OperationCost::default())
    }

    /// As [`Self::immediate_subtree_by_prefix`], with the view told the
    /// element that hosts the subtree ([`tell_host`]).
    fn immediate_subtree_by_prefix_under<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninNodeStore<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        if self.unkept.is_some() {
            tell_host(transaction.view(), &path, &prefix);
        }
        self.immediate_subtree_by_prefix(prefix, transaction)
    }

    fn adopt_restored_subtrees<'b, B>(
        &self,
        path: SubtreePath<'b, B>,
        transaction: &LigninTransaction<'_>,
    ) -> Result<(), Error>
    where
        B: AsRef<[u8]> + 'b,
    {
        transaction.not_inside_a_callback()?;
        transaction.written_past();
        restore::adopt(transaction.view(), path)
    }

    /// What the trait provides, asked first whether a callback runs: a
    /// batch that is refused is not settled, which reads and is charged.
    fn apply_batch(
        &self,
        batch: LigninBatch,
        transaction: &LigninTransaction<'_>,
    ) -> CostResult<LigninApplied, Error> {
        let mut cost = OperationCost::default();
        if let Err(refused) = transaction.not_inside_a_callback() {
            return Err(refused).wrap_with_cost(cost);
        }
        let mut group = LigninWriteGroup::default();
        match self
            .settle_batch(&mut group, batch)
            .unwrap_add_cost(&mut cost)
        {
            Ok(()) => self.apply_write_group(group, transaction).add_cost(cost),
            Err(error) => Err(error).wrap_with_cost(cost),
        }
    }

    fn settle_batch(
        &self,
        group: &mut LigninWriteGroup,
        batch: LigninBatch,
    ) -> CostResult<(), Error> {
        // A delete that came with no cost is charged from the record the
        // committed state holds, whatever a transaction wrote there
        // (`transactions.md` RD10): read where the delete is come to,
        // through a write transaction that nothing is written into. On
        // the writer that keeps nothing the committed state is the
        // newest view of that writer, over the pages.
        let settled = match self.unkept_alone() {
            Some(committed) => batch.settle(&committed),
            None => batch.settle(&self.db.begin()),
        };
        settled
            .map_ok(|settled| {
                group.pending_cost += settled.pending_cost().clone();
                group.parts.push(settled);
            })
            .map_err(merk_error)
    }

    fn apply_write_group(
        &self,
        group: LigninWriteGroup,
        transaction: &LigninTransaction<'_>,
    ) -> CostResult<LigninApplied, Error> {
        // The look below is bounded by the version of this engine's
        // database: a transaction that another engine began is refused,
        // with nothing read through it and nothing applied to it.
        if !std::ptr::eq(transaction.db, &self.db) {
            let refused = failed("the transaction was begun by another engine");
            return Err(refused).wrap_with_cost(OperationCost::default());
        }
        // A write of the transaction from inside a callback of a call on
        // it, also through the view of a scope of it.
        if let Err(refused) = transaction.not_inside_a_callback() {
            return Err(refused).wrap_with_cost(OperationCost::default());
        }
        let view = transaction.view();
        let mut parts = group.parts;
        // A snapshot refuses the writes itself, and is asked for nothing
        // before it does.
        if transaction.is_snapshot_read() {
            return LigninSettled::apply(parts, view, &[]).map_err(merk_error);
        }
        // A batch that lands an element which names data where the walk
        // of its move found no subtree is refused: the directory does not
        // hold what that element says.
        if let Err(error) = moved::found_none(&parts) {
            return Err(error).wrap_with_cost(OperationCost::default());
        }
        // What the group says of stop points: the hosts it leaves behind,
        // names again or takes away ([`stopped`]).
        let stops = match stopped::look(view, &parts) {
            Ok(stops) => stops,
            Err(error) => return Err(error).wrap_with_cost(OperationCost::default()),
        };
        // A group in which a batch enters, drops or clears a subtree
        // itself, or states one anew, can be refused for an entry by its
        // own doing, with nothing published beside it: it is not looked
        // for again.
        let own = parts.iter().any(LigninSettled::writes_directory);
        // Whether the batches hold the elements of the Merks that the
        // group stops at: they do once the tree pages have refused the
        // group for a page with no room.
        let mut holding = false;
        #[cfg(test)]
        if holds_from_the_start() && !stops.stopping.is_empty() {
            holding = true;
            for part in &mut parts {
                part.hold_hosts();
            }
        }
        // A group that says enough of its subtrees is applied on its
        // word, with no look at the directory ([`named`]). In a build
        // with debug assertions the looks are made all the same, the
        // group is applied as they say, and the plan is held to them.
        let mut held_to = None;
        let mut agreed = None;
        let planned = self.plan(transaction, &parts, &stops);
        #[cfg(test)]
        if planned.is_ok()
            && let Some(due) = AFTER_A_PLAN.take()
        {
            beside_the_group(due);
        }
        let mut why = match planned {
            Ok((planned, _)) if named::applies_plans() => {
                // What is entered under a removed node when the group is
                // laid out leaves with the one batch of the group.
                if let Some(part) = parts.first_mut() {
                    for (prefix, above, key) in &planned.drops {
                        part.drop_if_entered(prefix, above, key);
                    }
                }
                let applied = LigninSettled::apply_kept(&mut parts, view, &planned.enters);
                if applied.value.is_ok() {
                    transaction.known().learn(&planned);
                    self.taken.plan();
                    return applied.map_err(|refused| merk_error(refused.error));
                }
                // The transaction took nothing of the group: the looks
                // say what it owes, and what the caller is answered.
                transaction.known().forget();
                Some(Looked::Refused)
            }
            // The looks are held to the plan at the version the plan
            // was made at, which is read no second time here: a commit
            // that is published from the plan's last read on is one the
            // looks can have read and the plan has not.
            Ok((planned, made_at)) => {
                held_to = Some((planned, made_at));
                None
            }
            Err(why) => Some(why),
        };
        if let Some(why) = why {
            self.taken.look(why);
        }
        loop {
            #[cfg(test)]
            LOOKS_MADE.set(LOOKS_MADE.get() + 1);
            // A commit that is published from here on is one the look may
            // not have read.
            let before = self.latest();
            // What leaves by a removed node is looked for first: nothing
            // is entered on account of a write that is left out. Where
            // an element is written over a tree and its look states a
            // drop, the first look is made again with that drop.
            let looked = gone::gone(view, &parts, own, &over::Left::default()).and_then(|gone| {
                // What the enters were worked out with.
                let before = gone.unentered();
                let owed = enter::owed(view, &parts, &before, &stops.stopping)?;
                let left = over::left(view, &parts, &gone.left_out)?;
                let gone = match left.drops.is_empty() {
                    true => gone,
                    false => gone::gone(view, &parts, own, &left)?,
                };
                Ok((owed, left, gone, before, moved::moved(view, &parts)?))
            });
            let (owed, left, gone, left_before, moved) = match looked {
                Ok(looked) => looked,
                Err(error) => return Err(error).wrap_with_cost(OperationCost::default()),
            };
            let above = match holding {
                true => stopped::above(view, &parts, &stops.stopping),
                false => Ok(Vec::new()),
            };
            let above = match above {
                Ok(above) => above,
                Err(error) => return Err(error).wrap_with_cost(OperationCost::default()),
            };
            #[cfg(test)]
            happen(&AFTER_A_LOOK, transaction);
            // What an indexed tree hosts is said of its element in
            // every batch of the group, as this look read the element.
            // So is the Merk of a tree that one batch of several writes
            // while another writes its element, that an element hosts
            // nothing whose subtree is dropped, and what the elements
            // host that a moved subtree goes to or leaves. No batch hands
            // over a write that this look leaves out.
            for part in &mut parts {
                part.forget_hosts();
                part.forget_drops();
                part.forget_moves();
                part.forget_stated();
                part.forget_stops();
                for merk in &stops.stopping {
                    part.stop_at(merk);
                }
                // What the elements above the Merks that the group stops
                // at host is said first, where the batches hold their
                // hosts: every other statement of an element stands over
                // it.
                let stated = (above.iter().chain(&owed.hosts)).chain(&owed.apart);
                let stated = stated.chain(&left.hosts).chain(&moved.hosts);
                for host in stated.chain(&stops.carried) {
                    part.host(host);
                }
                for left_out in &gone.left_out {
                    part.leave_out(left_out);
                }
                for removing in &gone.removing {
                    part.remove_if_entered(removing);
                }
            }
            // What is entered under a removed node when the group is laid
            // out leaves with the batch that removes the node.
            // Where the group hands a write over for the prefix as the
            // look found it, which is not under the node, no drop is
            // stated: the first batch says that the prefix is not
            // entered under the node, before anything of the group is
            // laid out.
            for under in &gone.drops {
                let (prefix, above, key) = (&under.prefix, &under.above, &under.key);
                let part = match gone.beside.contains(prefix) {
                    false => {
                        parts[under.part].drop_if_entered(prefix, above, key);
                        continue;
                    }
                    true => parts.first_mut(),
                };
                if let Some(first) = part {
                    first.not_under(prefix, above, key);
                }
            }
            // A secondary that hangs under an indexed tree whose element
            // hosts it no more leaves with the batch that writes the
            // element, and what the group removes from it is not handed
            // over.
            for (part, stray) in &owed.strays {
                parts[*part].drop_subtree(stray);
                for part in &mut parts {
                    part.leave_out(stray);
                }
            }
            // A Merk of an indexed tree that its element names at another
            // place, or as a tree of another type, than it is entered
            // with is stated anew with the batch that puts the element's
            // node.
            for (part, subtree, tree_type) in owed.restated.iter().chain(&left.restated) {
                if let Err(error) = parts[*part].state_anew(subtree, tree_type) {
                    return Err(merk_error(error)).wrap_with_cost(OperationCost::default());
                }
            }
            // What an element was written over leaves with the first
            // batch, which is the one that enters again what the group
            // still writes; what is below a drop above goes with that.
            // The drop names the node of the element.
            if let Some(first) = parts.first_mut() {
                let stated = (left.drops.iter()).filter(|dropped| !gone.covered.contains(*dropped));
                for dropped in stated {
                    match left.under.get(dropped) {
                        Some((above, key)) => first.drop_under(dropped, above, key, false),
                        None => first.drop_subtree(dropped),
                    }
                }
            }
            // A subtree is moved with the batch that was told of it, and
            // what makes room for it is dropped with the same batch,
            // under the node it was found under and dated at the read of
            // that node.
            for (part, dropped, above, key) in &moved.drops {
                parts[*part].drop_under(dropped, above, key, true);
            }
            for (part, stated) in &moved.moves {
                parts[*part].move_as(stated);
            }
            // What a flat drop of the group leaves behind on RocksDB.
            let dropped = (gone.found.iter().copied())
                .chain(moved.drops.iter().map(|(_, dropped, ..)| *dropped))
                .chain(left.drops.iter().copied())
                .collect();
            let mut marked = false;
            match behind::left_behind(view, &parts, &dropped) {
                Ok(marks) => {
                    for (part, keyspace, prefix) in marks {
                        marked = true;
                        let namespace = pending_prefix_drops_namespace();
                        parts[part].leave_behind(namespace, keyspace, &prefix);
                    }
                }
                Err(error) => return Err(error).wrap_with_cost(OperationCost::default()),
            }
            // A subtree that is dropped and entered again is entered
            // once, as the look for what is dropped has it, where the
            // look for what is entered had found it absent before.
            let again =
                |prefix: &[u8; 32]| left.enters.iter().any(|(known, _)| known.prefix == *prefix);
            // Two enters are not handed over: one of the look for what
            // is written over, for a subtree that a drop of a removed
            // node takes, and one of the look for what is entered, where
            // the second look for what leaves found, after the enters
            // were worked out, that the group holds nothing to apply to
            // the subtree: its writes are left out, or are removals
            // that are made if the subtree is entered. For a subtree
            // whose element hosts one Merk that is asked of the subtree
            // itself. The Merks of an indexed tree are entered together
            // or not at all, also those that the group holds no write
            // for: not at all where that holds of each of them that the
            // group holds a write for, and no batch of the group states a
            // value for their element or removes it. A node of the
            // element that a batch puts with the value it had names
            // them all the same, and its cell points at no Merk where
            // they are not entered.
            let unentered = gone.unentered();
            let held: std::collections::BTreeSet<[u8; 32]> = (parts.iter())
                .flat_map(LigninSettled::written)
                .map(|subtree| subtree.prefix)
                .collect();
            let since = |subtree: &LigninSubtree| {
                let prefix = &subtree.prefix;
                match &subtree.host {
                    Some(host) if host.hosted.len() > 1 => {
                        let written = host.hosted.iter().filter(|merk| held.contains(*merk));
                        let mut written = written.peekable();
                        let stored = matches!(enter::host_of(&parts, host), enter::Host::Stored);
                        stored
                            && written.peek().is_some()
                            && written.all(|merk| unentered.contains(merk))
                    }
                    _ => unentered.contains(prefix) && !left_before.contains(prefix),
                }
            };
            let entered_again = (left.enters.iter())
                .filter(|(subtree, _)| !gone.left_out.contains(&subtree.prefix));
            let owed_enters = (owed.enters.iter())
                .filter(|(subtree, _)| !again(&subtree.prefix) && !since(subtree));
            let enters: Vec<_> = entered_again.chain(owed_enters).cloned().collect();
            let stated = named::Stated {
                owed: &owed,
                left: &left,
                gone: &gone,
                moved: &moved,
                enters: &enters,
            };
            // Whether the looks state enters and nothing else.
            let enters_alone = stated.enters_alone() && !marked && above.is_empty();
            // The plan of the group is held to what the looks state,
            // unless a commit was published since it was made: the looks
            // can have read what the plan did not.
            if let Some((planned, at)) = held_to.take() {
                if self.latest() != at {
                    why = Some(Looked::CommitBeside);
                    self.taken.look(Looked::CommitBeside);
                } else if let Some(differs) = named::differs(&planned, &stated) {
                    panic!(
                        "a batch names its subtrees otherwise than the subtree directory holds \
                         them: {differs}"
                    );
                } else if !enters_alone {
                    panic!("a batch that is planned for, and looks that state more than enters");
                } else {
                    agreed = Some(planned);
                }
            }
            if let Err(error) = stops.fall_behind(view) {
                return Err(error).wrap_with_cost(OperationCost::default());
            }
            let applied = LigninSettled::apply_kept(&mut parts, view, &enters);
            let Err(refused) = &applied.value else {
                if let Err(error) = stops.applied(view) {
                    return Err(error).wrap_with_cost(applied.cost);
                }
                match (agreed.take(), why) {
                    (Some(planned), _) => {
                        transaction.known().learn(&planned);
                        self.taken.plan();
                    }
                    (None, why) => {
                        // What the engine found of the subtrees is as
                        // the group leaves them where the looks stated
                        // enters alone, and no batch wrote the directory
                        // itself.
                        if !enters_alone || own {
                            transaction.known().forget();
                        }
                        if let (Some(why), true) = (why, enters_alone) {
                            self.taken.looked_for_nothing(why);
                        }
                    }
                }
                return applied.map_err(|refused| merk_error(refused.error));
            };
            transaction.known().forget();
            // A group that was planned and is refused as the looks state
            // it is counted as one that took them.
            if agreed.take().is_some() {
                why = Some(Looked::Refused);
                self.taken.look(Looked::Refused);
            }
            if let Err(error) = stops.refused(view) {
                return Err(error).wrap_with_cost(applied.cost);
            }
            #[cfg(test)]
            {
                REFUSED.with_borrow_mut(|all| all.push(refused.error.to_string()));
                happen(&AFTER_A_REFUSAL, transaction);
            }
            // A write that stops below an element leaves the root of its
            // Merk in its page, and the tree pages refuse it where the
            // cell of that root grows in a page with no room
            // (`tree-layout.md` T3). The group is applied once more with
            // each batch holding the elements of the Merks it stops at:
            // the node of the element and the node above it are put
            // again as they are, and the root can leave its page
            // ([`stopped`]).
            let full = refused.entry == Some(LigninEntryRefused::NoRoom);
            if full && !holding && !stops.stopping.is_empty() {
                holding = true;
                for part in &mut parts {
                    part.hold_hosts();
                }
                continue;
            }
            // The group is looked for and applied again where the
            // transaction found the entry of a subtree otherwise than
            // the look had, and not by a drop that the look stated for
            // a subtree which the group hands a write for; no batch of
            // the group enters, drops or clears a subtree itself, or
            // states one anew; and a commit was published since before
            // the look. Every other refusal is the caller's answer. What
            // is entered under a removed node is judged by the
            // transaction where the group is laid out: it leaves with
            // the node, and nothing is refused, where the group hands no
            // write over for it; where the group wrote it as its look
            // found it, the group is refused as a conflict, which is
            // the caller's answer.
            let stale = (refused.entry).is_some_and(|entry| {
                let found_otherwise = owed.found_otherwise(entry) || left.found_otherwise(entry);
                let own_doing = left.own_doing(entry) && !gone.leaves_out(entry);
                found_otherwise && !own_doing
            });
            if !stale || own || self.latest() == before {
                return applied.map_err(|refused| merk_error(refused.error));
            }
        }
    }

    fn retarget_cursor<'db>(
        cursor: SubtreeCursor<'db, Self>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self> {
        LigninCursor::retarget(cursor, &prefix)
    }

    /// As [`Self::retarget_cursor`], with the view that the cursor was
    /// opened on told the element that hosts the subtree
    /// ([`tell_host`]): a view that takes no host is asked once and
    /// told nothing.
    fn retarget_cursor_under<'db, 'b, B>(
        cursor: SubtreeCursor<'db, Self>,
        path: SubtreePath<'b, B>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self>
    where
        B: AsRef<[u8]> + 'b,
    {
        tell_host(cursor.view(), &path, &prefix);
        LigninCursor::retarget(cursor, &prefix)
    }

    fn move_subtree<'a>(
        &'a self,
        from: SubtreePrefix,
        to: SubtreePrefix,
        batch: &'a LigninBatch,
        transaction: &'a LigninTransaction<'_>,
    ) -> CostContext<LigninSubtreeMove<'a>> {
        #[cfg(test)]
        if let Some(due) = BEFORE_A_WALK.take() {
            beside_the_group(due);
        }
        let source = LigninNodeStore::read_only(transaction.view(), LigninSubtree::alone(from));
        // A writer whose commits go to the log of a store on a file takes
        // no commit with a move: the move is refused by that name at its
        // first step, with nothing of it staged, and counted as the
        // commit would count it.
        let refused = self
            .unkept
            .as_ref()
            .and_then(|(session, ..)| session.unlogged(lignindb::writer::Unlogged::Rows));
        if let Some(refused) = refused {
            // Nothing is asked of the subtree: an ask by its prefix
            // alone, before a caller names the element that hosts it,
            // would be the first that the writer hears of the prefix.
            return LigninSubtreeMove {
                records: None,
                source,
                from,
                to,
                batch,
                told: true,
                refused: Some(refused.to_string()),
            }
            .wrap_with_cost(OperationCost::default());
        }
        // A subtree that is not entered has no record and no entry to
        // move: its walk finds nothing, and the batch is told of no move.
        // Where it is not entered at the end of the walk either, the batch
        // is told that the walk found none (`moved::found_none`).
        // A read of the entry that the transaction refuses is met again by
        // the cursor, whose status ends the move. The cursor is made after
        // the entry is read. A subtree that is entered in between or
        // during the walk, and still is where the walk ends, is found by
        // the read there.
        let entry = source.entry().ok().flatten();
        #[cfg(test)]
        an_entry_was_read();
        let told = entry.is_some();
        if told {
            batch.move_subtree(&from, &to);
        }
        let mut cost = OperationCost::default();
        let records = match entry.is_some_and(|entry| entry.root_key.is_none()) {
            false => {
                let mut cursor = NodeStore::cursor(&source);
                cursor.seek_to_first().unwrap_add_cost(&mut cost);
                Records::Nodes(cursor)
            }
            true => {
                let mut cursor = FlatStore::cursor(&source);
                cursor.seek_to_first().unwrap_add_cost(&mut cost);
                Records::Flat(cursor)
            }
        };
        LigninSubtreeMove {
            records: Some(records),
            source,
            from,
            to,
            batch,
            told,
            refused: None,
        }
        .wrap_with_cost(cost)
    }

    fn read_element<B: AsRef<[u8]>>(
        &self,
        path: &SubtreePath<'_, B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<crate::Element, crate::Error>> {
        self.element_read(path, key, allow_cache, transaction, grove_version)
    }

    fn read_optional_element<B: AsRef<[u8]>>(
        &self,
        path: &SubtreePath<'_, B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<Option<crate::Element>, crate::Error>> {
        self.optional_element_read(path, key, allow_cache, transaction, grove_version)
    }

    fn read_query(
        &self,
        path: &[&[u8]],
        sized_query: &crate::SizedQuery,
        inherited_instance_limit: Option<u16>,
        query_options: crate::element::query_options::QueryOptions,
        result_type: crate::query_result_type::QueryResultType,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<
        CostResult<(crate::query_result_type::QueryResultElements, u16, u16, u16), crate::Error>,
    > {
        self.query_read(
            path,
            sized_query,
            inherited_instance_limit,
            query_options,
            result_type,
            transaction,
            grove_version,
        )
    }

    fn read_proof(
        &self,
        path_query: &crate::PathQuery,
        prove_options: &crate::operations::proof::ProveOptions,
        follow: &dyn Fn(&[Vec<u8>]) -> CostResult<crate::Element, crate::Error>,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<crate::operations::proof::GroveDBProof, crate::Error>> {
        self.proof_read(
            path_query,
            prove_options,
            follow,
            transaction,
            grove_version,
        )
    }

    fn kept_view<'a>(
        &'a self,
        transaction: &'a LigninTransaction<'_>,
    ) -> Option<Box<dyn super::KeptView + 'a>> {
        self.view_kept(transaction)
    }
}
