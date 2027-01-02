//! A database of the campaign: GroveDB on the LigninDB engine, opened on a
//! file layer the campaign gives it.
//!
//! Everything the campaign does to a database goes through here, and
//! through what a node calls: `GroveDb` for the operations of the stream,
//! its root hash, its flush, its wipe and its checkpoints, and the facade
//! of the engine (`lignindb::Db`) for a checkpoint that says how much log
//! write-back leaves to its first open (`Db::checkpoint`), for the removal
//! of a checkpoint on the campaign's file layer, and for the checker.

use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use grovedb::{engine::lignin::LigninEngine, Element, GroveDb, Transaction};
use grovedb_merk::store::lignin::{hash::MerkHashRules, keeps_flat_records};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;
use lignin_format::PageSize;
use lignin_io::{sim::SimVfs, EntryKind, OpenMode, Vfs};
use lignin_store::{cleaner::CleanerConfig, flush::FlushConfig, wal::SyncPolicy};
use lignindb::{
    checkpoint::{self, CheckpointOptions},
    db::OpenError,
    writer::Unlogged,
    Db, Options,
};

use super::model::{Hash, Places, State};
use crate::{
    diff::{
        engines::opened_over_a_store_with,
        state::{met_by_a_commit, stored},
    },
    workload::StreamEngine,
};

/// GroveDB on the LigninDB engine.
pub type Grove = GroveDb<LigninEngine>;

/// A transaction of it.
pub type Tx<'db> = Transaction<'db, LigninEngine>;

/// The directory of the database of every lineage.
pub const DB: &str = "/db";

/// The directory the checkpoints of a database are made in.
pub const CHECKPOINTS: &str = "/checkpoints";

/// The directory of the database of every lineage.
pub fn db_dir() -> &'static Path {
    Path::new(DB)
}

/// The directory of checkpoint `number` of a lineage.
pub fn checkpoint_dir(number: u64) -> PathBuf {
    Path::new(CHECKPOINTS).join(format!("{number}"))
}

/// The root tree of a grove, as a path.
const ROOT: SubtreePath<'static, [u8; 0]> = SubtreePath::empty();

/// The key of the root tree under which the campaign writes with no
/// transaction, beside the block that is open. No workload writes there.
pub const BESIDE_KEY: &[u8] = b"\xfe\xfever-04 beside";

/// The key of the root tree under which a database that was recovered is
/// written, to show that it goes on.
pub const AGAIN_KEY: &[u8] = b"\xfe\xfever-04 again";

/// The directory of the page store of an engine that writes into one,
/// inside the directory of its database
/// (`LigninEngine::open_over_a_store`).
pub const STORE: &str = "pages";

/// What the engine of a database writes into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writes {
    /// The store of the database.
    Database,
    /// The engine's writer over a page store on a file, in the
    /// directory `pages` of the database's
    /// (`LigninEngine::open_over_a_store`): the group of each commit
    /// goes to that store's log, and the commits are handed over to
    /// its pages by the thread that commits when they hold this many
    /// bytes of groups. One byte hands every commit over, and
    /// `usize::MAX` none: a hand-over is then a step of the workload.
    OverAStore {
        /// The bytes of groups at which the commits are handed over.
        hand_over_at: usize,
        /// The bytes at which a file of the store's log is full
        /// (`lignin_store::v2::Options::log_file_bytes`).
        log_file_bytes: u64,
        /// How many writes of a write-back are in flight at once
        /// (`lignin_store::v2::Options::writes_in_flight`).
        writes_in_flight: usize,
        /// The rules that the store keeps
        /// (`lignin_store::v2::Options::rules`).
        rules: lignin_store::v2::rules::Rules,
    },
}

/// What a run sets of the page store that its engines write into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverAStore {
    /// The bytes at which a file of the store's log is full, or `None`
    /// for a size by turns: the megabyte that is the store's own, at
    /// which no log of a lineage turns, two kilobytes and eight.
    pub log_file_bytes: Option<u64>,
    /// How many writes of a write-back are in flight at once.
    pub writes_in_flight: usize,
    /// The bytes of groups at which the commits are handed over, or
    /// `None` for a size by turns: every commit, four kilobytes, and
    /// never by itself (`usize::MAX`).
    pub hand_over_at: Option<usize>,
    /// The rules that every store of the run keeps: all of them, but in
    /// a run that takes one out (`lignin_store::v2::rules`).
    pub rules: lignin_store::v2::rules::Rules,
}

impl Default for OverAStore {
    fn default() -> Self {
        Self {
            log_file_bytes: None,
            writes_in_flight: 1,
            hand_over_at: None,
            rules: lignin_store::v2::rules::Rules::ALL,
        }
    }
}

/// How a database is opened: the thresholds of its background work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tuning {
    /// The size of the pages. A database keeps the one it was made with.
    pub page_size: PageSize,
    /// The memory of the buffer pool.
    pub cache_size: usize,
    /// The length at which a log file is full.
    pub log_file_len: u64,
    /// When a commit makes the log durable.
    pub sync: SyncPolicy,
    /// The thresholds of write-back.
    pub flush: FlushConfig,
    /// The policy of the cleaner.
    pub cleaner: CleanerConfig,
    /// How long the reclaimer sleeps when nobody wakes it.
    pub idle: Duration,
    /// What the engine writes into.
    pub writes: Writes,
}

impl Tuning {
    /// A database that turns its files often and whose three threads are
    /// never far behind: log files of a few kilobytes, segments of a few
    /// pages, chains of two runs, a table checkpoint for every twelve
    /// kilobytes of log, and a cleaner for which a file can be closed
    /// once it holds two kilobytes, which copies thirty-two kilobytes of
    /// blocks in a pass, cleans a value-log file of which a fifth is
    /// dead, and works towards a tenth of dead blocks. Each of the three
    /// loops sleeps a millisecond when nobody wakes it; write-back waits
    /// longer after turns that failed (`FlushConfig::wait_after_failure`).
    pub fn small(page_size: PageSize) -> Self {
        let eager = Duration::from_millis(1);
        Self {
            page_size,
            cache_size: 512 << 10,
            log_file_len: 6_000,
            sync: SyncPolicy::Never,
            flush: FlushConfig {
                max_chain_deltas: 2,
                segment_len: 48 << 10,
                max_unwritten: 12,
                max_pending_bytes: 24 << 10,
                max_log_held: 48 << 10,
                checkpoint_log_bytes: 12 << 10,
                idle: eager,
                ..FlushConfig::new(page_size)
            },
            cleaner: CleanerConfig {
                target_dead_percent: 10,
                checkpoint_dead_percent: 30,
                seal_dead_percent: 5,
                max_segment_percent: 40,
                min_segment_len: 2 << 10,
                max_pass_bytes: 32 << 10,
                segment_len: 48 << 10,
                value_dead_percent: 20,
                value_min_file_dead_percent: 40,
                value_ceiling_dead_percent: 30,
                idle: eager,
            },
            idle: eager,
            writes: Writes::Database,
        }
    }

    /// The tuning of a session, by turns: the pool, the length of a log
    /// file, the runs a chain may have, so that one session finds chains
    /// that another's thresholds allowed, the dead space the cleaner
    /// leaves, and whether a commit syncs the log.
    pub fn of_turn(page_size: PageSize, turn: u64) -> Self {
        let small = Self::small(page_size);
        let pick = |every: u64, of: u64| ((turn / every) % of) as usize;
        Self {
            cache_size: [small.cache_size, 128 << 10, 2 << 20][pick(1, 3)],
            log_file_len: [small.log_file_len, 20_000][pick(3, 2)],
            sync: [
                SyncPolicy::Never,
                SyncPolicy::Never,
                SyncPolicy::EveryCommit,
                SyncPolicy::Never,
            ][pick(1, 4)],
            flush: FlushConfig {
                max_chain_deltas: [2, 0, 5][pick(2, 3)],
                ..small.flush
            },
            cleaner: CleanerConfig {
                target_dead_percent: [10, 0, 40][pick(5, 3)],
                value_dead_percent: [20, 0][pick(7, 2)],
                ..small.cleaner
            },
            ..small
        }
    }

    /// A database whose background work is left to its defaults, with a
    /// small pool: the tuning of the database that is never crashed, and
    /// of the databases that are opened to be looked at.
    pub fn at_rest(page_size: PageSize) -> Self {
        Self {
            page_size,
            cache_size: 2 << 20,
            log_file_len: 1 << 20,
            sync: SyncPolicy::Never,
            flush: FlushConfig::new(page_size),
            cleaner: CleanerConfig::new(),
            idle: Options::DEFAULT_IDLE,
            writes: Writes::Database,
        }
    }

    /// This tuning for an engine that writes into a page store with
    /// the options that are the store's own, which hands its commits
    /// over as `turn` says ([`Self::writing`]).
    pub fn over_a_store(self, turn: u64) -> Self {
        self.writing(Some(OverAStore::default()), turn)
    }

    /// This tuning for an engine that writes into its database, or,
    /// with `store`, for one that writes into a page store. That one
    /// hands its commits over at the size that `store` names, or by
    /// turns: every commit, at four kilobytes of groups, and never by
    /// itself; and the files of its log are full at the size that
    /// `store` names, or at one by turns.
    pub fn writing(self, store: Option<OverAStore>, turn: u64) -> Self {
        let Some(store) = store else {
            return self;
        };
        let by_turns = [1 << 20, 2 << 10, 8 << 10][((turn / 3) % 3) as usize];
        Self {
            writes: Writes::OverAStore {
                hand_over_at: (store.hand_over_at)
                    .unwrap_or([1, 4 << 10, usize::MAX][(turn % 3) as usize]),
                log_file_bytes: store.log_file_bytes.unwrap_or(by_turns),
                writes_in_flight: store.writes_in_flight.max(1),
                rules: store.rules,
            },
            ..self
        }
    }

    /// Whether the engine of this tuning writes into a page store.
    pub fn is_over_a_store(&self) -> bool {
        matches!(self.writes, Writes::OverAStore { .. })
    }

    /// The options of the engine for this tuning, on `vfs`, with no
    /// reserve for a full device.
    pub fn options(&self, vfs: Arc<dyn Vfs>, create_if_missing: bool) -> Options {
        Options {
            create_if_missing,
            page_size: Some(self.page_size),
            cache_size: self.cache_size,
            sync: self.sync,
            log_file_len: Some(self.log_file_len),
            flush: Some(self.flush),
            cleaner: Some(self.cleaner),
            idle: self.idle,
            reserve: 0,
            vfs,
        }
    }
}

/// Why a directory was not opened as a database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotOpened {
    /// It holds no database, and none was to be made.
    NoDatabase,
    /// It is marked as being removed (`lignindb::checkpoint::delete`).
    Deleting,
    /// The engine did not open it.
    Failed(String),
}

impl std::fmt::Display for NotOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDatabase => f.write_str("the directory holds no database"),
            Self::Deleting => f.write_str("the directory is marked as being removed"),
            Self::Failed(error) => write!(f, "the database did not open: {error}"),
        }
    }
}

/// Opens the database in `dir` on `vfs` as a node opens it: the engine's
/// open, and GroveDB on it. With `create_if_missing`, a directory that
/// holds no database gets one.
pub fn open(
    vfs: Arc<dyn Vfs>,
    dir: &Path,
    tuning: &Tuning,
    create_if_missing: bool,
) -> Result<Grove, NotOpened> {
    let options = tuning.options(vfs, create_if_missing);
    fn failed(error: impl std::fmt::Display) -> NotOpened {
        NotOpened::Failed(error.to_string())
    }
    let engine = match tuning.writes {
        Writes::Database => {
            let db = Db::open(dir, &options).map_err(|error| match error {
                OpenError::NoDatabase { .. } => NotOpened::NoDatabase,
                OpenError::Deleting { .. } => NotOpened::Deleting,
                other => NotOpened::Failed(other.to_string()),
            })?;
            LigninEngine::new(db).map_err(failed)?
        }
        // The open of the store is its recovery: the commits that it
        // reads from the log above its pages are made into pages
        // before the engine answers. Every commit from here on is
        // tried, as a hand-over and as an open would take it.
        Writes::OverAStore {
            hand_over_at,
            log_file_bytes,
            writes_in_flight,
            rules,
        } => {
            let own = lignin_store::v2::Options::default();
            let store = lignin_store::v2::Options {
                log_file_bytes,
                writes_in_flight,
                rules,
                ..own
            };
            // A session that sets nothing of the store opens its engine
            // as every tool of the kit opens one over a store.
            if store == own {
                let at = Some(hand_over_at);
                return opened_over_a_store_with(dir, &options, at, true).map_err(failed);
            }
            let engine =
                LigninEngine::open_over_a_store_as(dir, &options, store).map_err(failed)?;
            engine.unkept_hand_over_at(hand_over_at);
            engine.unkept_try_every_commit();
            engine
        }
    };
    Ok(GroveDb::from_engine(engine))
}

/// The version that `db` is at: the version of the engine's database,
/// or, where the engine writes through its writer over a page store,
/// the version of that writer's newest commit.
pub fn version_of(db: &Grove) -> u64 {
    match db.engine().unkept_view() {
        Some(view) => view.version(),
        None => db.engine().database().version().get(),
    }
}

/// Hands the commits of the engine's writer over to the pages of its
/// store (`LigninEngine::unkept_hand_over`), and says whether there was
/// one to hand over.
pub fn hand_over(db: &Grove) -> Result<bool, String> {
    match db.engine().unkept_hand_over() {
        Some(handed) => handed.map_err(|error| error.to_string()),
        None => Err("the engine writes into no page store".to_string()),
    }
}

/// Sets the bytes of groups at which the engine's writer hands its
/// commits over by itself ([`Writes::OverAStore`]).
pub fn hand_over_at(db: &Grove, bytes: usize) {
    db.engine().unkept_hand_over_at(bytes);
}

/// How many commits the engine's writer has refused for each reason of
/// `lignindb::writer::Unlogged::ALL`, in that order: none of them is in
/// the log. All are zero of an engine that writes into its database.
pub fn unlogged(db: &Grove) -> [u64; Unlogged::ALL.len()] {
    let mut counts = [0; Unlogged::ALL.len()];
    if let Some(writer) = db.engine().unkept_counts() {
        for (count, refused) in counts.iter_mut().zip(&writer.unlogged) {
            *count = refused.load(Ordering::Relaxed);
        }
    }
    counts
}

/// The names of the counts of what the engine's writer refused, a
/// commit or the first step of a move, in the order of
/// `lignindb::writer::Unlogged::ALL`.
pub const UNLOGGED: [&str; Unlogged::ALL.len()] = [
    "refused by the writer: a move or a clear of a subtree",
    "refused by the writer: a hosted Merk that no record of the group names",
    "refused by the writer: a record that no node links",
    "refused by the writer: a Merk under an element that is no tree",
    "refused by the writer: a Merk that no element hosts",
    "refused by the writer: a node that no record of the log leads to",
];

/// The reasons for which a commit that the engine's writer refuses ends
/// its block and not its run, each with the name that its count has:
/// what a log does not take yet. Every other refusal of a commit is a
/// violation.
pub const REFUSED_FOR_NOW: [(Unlogged, &str); 4] = [
    (
        Unlogged::Rows,
        "blocks that the writer refused: a move or a clear of a subtree",
    ),
    (
        Unlogged::Unlinked,
        "blocks that the writer refused: a record that no node links",
    ),
    (
        Unlogged::Unhosted,
        "blocks that the writer refused: a Merk that no element hosts",
    ),
    (
        Unlogged::Host,
        "blocks that the writer refused: a hosted Merk that no record of the group names",
    ),
];

/// How many times the open of the engine's page store was tried behind
/// a commit (`LigninEngine::unkept_dry_runs`): none of an engine that
/// writes into its database.
pub fn dry_runs(db: &Grove) -> u64 {
    db.engine().unkept_dry_runs().unwrap_or(0)
}

/// How many commits the open of the engine's page store read from the
/// log and made into pages: `None` of a store that the open made, and
/// of an engine that writes into its database.
pub fn recovered(db: &Grove) -> Option<u64> {
    (db.engine().unkept_recovered()).map(|recovered| recovered.commits)
}

/// Opens the engine over the page store of the database in `dir` once
/// more, which is the store's recovery, closes it, and holds the store
/// that the close left to the store's own check
/// (`lignin_store::v2::Store::verify`): the free map of its base is
/// what its table and its own pages leave free, and every page is the
/// image of its number at its place. Then the records of the store
/// are walked from the entry of the root Merk, through every Merk that
/// an element hosts and through the flat tree
/// (`lignin_tree::maker::check::Walk`, as `maker::measure` walks pages
/// that were built from a grove): no link names a record that is not
/// there, no value lies elsewhere than its record says, no links lead
/// in a round, every row of the flat tree is one that a reader takes,
/// and the record of an element names each Merk that it hosts with the
/// tree type that the element gives it. Returns the version that the engine opened at, what it
/// held then as a walk that is told `places` lists it, and what the
/// walk of the records did not reach ([`Unreached`]): the caller holds
/// the store to that.
pub fn verify_the_store(
    vfs: Arc<dyn Vfs>,
    dir: &Path,
    tuning: &Tuning,
    grove_version: &GroveVersion,
    places: &Places,
) -> Result<(u64, State, Unreached), String> {
    use lignin_store::v2::{Options, Store};
    use lignin_tree::maker::Placed;

    use crate::maker::{measure::measure_at, run::base_of};

    let db = open(Arc::clone(&vfs), dir, tuning, false)
        .map_err(|error| format!("the engine over the store that was closed: {error}"))?;
    let version = version_of(&db);
    let (held, _) = read_committed(&db, grove_version, places)?;
    drop(db);
    let store = Store::open(vfs, &dir.join(STORE), Options::default())
        .map_err(|error| format!("the store that the engine closed did not open: {error}"))?;
    (store.verify()).map_err(|error| format!("the store's own check, after a close: {error}"))?;
    // Pages that no write-back has made hold no flat tree, and nothing
    // to walk.
    let view = store.view();
    let head = view.table().head();
    let mut unreached = Unreached::default();
    if head.flat_root.is_some() {
        let walked = |error: &dyn std::fmt::Display| {
            format!("the walk of the store's records, after a close: {error}")
        };
        let base = base_of(&view, head.flat_root).map_err(|error| walked(&error))?;
        let placed = Placed {
            root: base.root,
            own_value_pages: base.own_value_pages,
        };
        let measured = measure_at(&view, placed, head.flat_root, None, None)
            .map_err(|error| walked(&error))?;
        if let Some(key) = &measured.other_tree_type {
            return Err(walked(&format!(
                "the record of the element under the key {} names a Merk that it hosts with \
                 another tree type than the element gives it",
                hex::encode(key)
            )));
        }
        let dropped = under_drop_records(&view, head.flat_root).map_err(|error| walked(&error))?;
        let (under_drops, pages) =
            (measured.lost_pages.into_iter()).partition(|(page, _)| dropped.contains(page));
        unreached = Unreached {
            pages,
            under_drops,
            values: measured.unnamed_values,
            hosted: measured.tree_types_held,
        };
    }
    Ok((version, held, unreached))
}

/// The pages that the Merks under the drop records of the flat tree
/// under `flat_root` reach: each drop record names the root of the Merk
/// of the tree that was dropped, and that Merk is walked with every
/// Merk below it. What such a walk comes to is held to nothing, and a
/// walk ends where it cannot go on: the pages of a dropped tree may
/// hold what the tree was before, until its drop record is drained.
fn under_drop_records<P: lignin_store::v2::Pages>(
    pages: &P,
    flat_root: Option<lignin_format::v2::PageNumber>,
) -> Result<std::collections::BTreeSet<u64>, lignin_tree::maker::check::CheckError> {
    use lignin_format::v2::rows::{Dropped, Row};
    use lignin_tree::maker::check::Walk;

    let mut reached = std::collections::BTreeSet::new();
    let Some(flat_root) = flat_root else {
        return Ok(reached);
    };
    let mut roots = Vec::new();
    Walk::new(pages).flat(flat_root, &mut |key, value| {
        if let (Ok(Row::Drop { .. }), Ok(dropped)) = (Row::of(key), Dropped::read(value))
            && let Some(root) = dropped.merk.root
        {
            roots.push((root, dropped.merk.own_value_pages));
        }
    })?;
    for (root, own_value_pages) in roots {
        let mut walk = Walk::new(pages);
        let _ = walk.merk(root, own_value_pages, &mut |_| {});
        reached.extend(walk.reached().keys().map(|page| u64::from(page.get())));
    }
    Ok(reached)
}

/// What the walk of the records of a store did not reach
/// ([`verify_the_store`]): the pages of the store's table that it did
/// not come to, each by its number and its kind, and how many values in
/// the value pages it came to no record it passed names. A record of a
/// spine page that no link leads to is in neither: the walk reads a
/// page from the records that lead to it, and no page whole.
///
/// The pages are of two classes. The delete of a tree leaves a drop
/// record in the flat tree, which names the root of the tree's Merk,
/// and the pages that held nothing but that tree stay in the table
/// until the drop record is drained: the walk, which follows the Merks
/// that elements host, does not come to them, and the Merk of the drop
/// record does. A page that neither reaches is named by nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unreached {
    /// The pages that neither the walk nor the Merk of a drop record
    /// reaches, in the order of their numbers.
    pub pages: Vec<(u64, Option<lignin_format::v2::PageKind>)>,
    /// The pages that the walk did not reach and the Merk of a drop
    /// record reaches, in the order of their numbers.
    pub under_drops: Vec<(u64, Option<lignin_format::v2::PageKind>)>,
    /// The values.
    pub values: u64,
    /// How many Merks the walk found named by the record of their
    /// element with the tree type that the element gives them. A Merk
    /// that is named with another is an error of the walk.
    pub hosted: u64,
}

impl Unreached {
    /// How a store is not at one with itself by this, or `None`: a
    /// page of its table that nothing names.
    pub fn named_by_nothing(&self) -> Option<String> {
        if self.pages.is_empty() {
            return None;
        }
        let named: Vec<String> = (self.pages.iter().take(16))
            .map(|(page, kind)| match kind {
                Some(kind) => format!("{page} ({kind})"),
                None => format!("{page} (of no kind that is read)"),
            })
            .collect();
        Some(format!(
            "{} of the pages that the table of the store holds are reached neither by the walk \
             of its records nor by the Merk of a drop record: {}",
            self.pages.len(),
            named.join(", ")
        ))
    }
}

/// The newest files of one part of the page store of the database in
/// [`db_dir`], by the order of the names, `most` of them at most and
/// the newest first: of its log (`log`), of its journal (`journal`) or
/// of its page files (`pages`). None where the part holds no file.
pub fn newest_of_the_store(files: &SimVfs, part: &str, most: usize) -> Vec<PathBuf> {
    let dir = db_dir().join(STORE).join(part);
    let mut names: Vec<_> = (files.read_dir(&dir).unwrap_or_default().into_iter())
        .filter(|entry| matches!(entry.kind, EntryKind::File))
        .map(|entry| entry.name)
        .collect();
    names.sort();
    (names.into_iter().rev().take(most))
        .map(|name| dir.join(name))
        .collect()
}

/// A number that is equal for two file systems whose page stores, in
/// the directory [`STORE`] of the database's, hold the same: the same
/// names from that directory down, and the same bytes under each name
/// of a file. Nothing else of the file system is in it: an engine that
/// writes into a page store reads nothing else of what it wrote.
pub fn store_fingerprint(files: &SimVfs) -> u64 {
    fn mix(hash: &mut u64, bytes: &[u8]) {
        for byte in bytes {
            *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn walk(files: &SimVfs, dir: &Path, hash: &mut u64) {
        let Ok(mut entries) = files.read_dir(dir) else {
            return mix(hash, &[0]);
        };
        entries.sort_by(|one, other| one.name.cmp(&other.name));
        for entry in entries {
            let path = dir.join(&entry.name);
            mix(hash, entry.name.as_encoded_bytes());
            match entry.kind {
                EntryKind::Dir => {
                    mix(hash, &[1]);
                    walk(files, &path, hash);
                    mix(hash, &[2]);
                }
                EntryKind::File | EntryKind::Other => {
                    let mut content = Vec::new();
                    if let Ok(file) = files.open(&path, OpenMode::Read) {
                        content.resize(file.len().unwrap_or(0) as usize, 0);
                        let read = file.read_at(&mut content, 0).unwrap_or(0);
                        content.truncate(read);
                    }
                    mix(hash, &[3]);
                    mix(hash, &(content.len() as u64).to_le_bytes());
                    mix(hash, &content);
                }
            }
        }
    }
    let mut hash = 0xcbf2_9ce4_8422_2325;
    walk(files, &db_dir().join(STORE), &mut hash);
    hash
}

/// The root hash of the grove, as `through` reads it.
pub fn root_of<'db>(
    db: &'db Grove,
    through: &Tx<'db>,
    version: &GroveVersion,
) -> Result<Hash, String> {
    let root = db.root_hash(Some(through), version).unwrap();
    root.map_err(|error| format!("the root hash is not read: {error}"))
}

/// Why what a database holds was not read through a transaction
/// ([`read_or_met`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRead {
    /// A read was refused as the conflict of a commit beside the
    /// transaction (`is_commit_conflict` of GroveDB's error, and of the
    /// storage's where a cursor of the walk stopped on it): the engine
    /// refuses so a read that such a commit has met, as it will refuse
    /// the commit of the transaction (`docs/lignindb/transactions.md`,
    /// MV7 and CF6, for a transaction that holds a move).
    Conflict(String),
    /// Any other failure.
    Failed(String),
}

impl std::fmt::Display for NotRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(said) | Self::Failed(said) => f.write_str(said),
        }
    }
}

/// What `db` holds as `through` reads it: the root hash of the grove and
/// every record a walk from the root tree reaches, with what the subtrees
/// of `places` left behind that it no longer reaches. Also returns the
/// subtrees to tell the next walk of.
pub fn read<'db>(
    db: &'db Grove,
    through: &Tx<'db>,
    version: &GroveVersion,
    places: &Places,
) -> Result<(State, Places), String> {
    read_or_met(db, through, version, places).map_err(|error| error.to_string())
}

/// [`read`], with the refusal of a read as the conflict of a commit
/// beside the transaction told apart from every other failure.
pub fn read_or_met<'db>(
    db: &'db Grove,
    through: &Tx<'db>,
    version: &GroveVersion,
    places: &Places,
) -> Result<(State, Places), NotRead> {
    let root = db.root_hash(Some(through), version).unwrap();
    let root = root.map_err(|error| {
        let said = format!("the root hash is not read: {error}");
        match error.is_commit_conflict() {
            true => NotRead::Conflict(said),
            false => NotRead::Failed(said),
        }
    })?;
    let listing = stored(db, through, version, places).map_err(|error| {
        let said = format!("the stored records are not read: {error}");
        match met_by_a_commit(&error) {
            true => NotRead::Conflict(said),
            false => NotRead::Failed(said),
        }
    })?;
    let marked = db
        .has_incomplete_restore()
        .map_err(|error| NotRead::Failed(format!("the mark of a restore is not read: {error}")))?;
    let state = State::new(root, listing.clone(), marked);
    Ok((state, listing.handed_on()))
}

/// What the latest version of `db` holds ([`read`]), through a snapshot.
pub fn read_committed(
    db: &Grove,
    version: &GroveVersion,
    places: &Places,
) -> Result<(State, Places), String> {
    let snapshot = db.start_snapshot_read_transaction();
    read(db, &snapshot, version, places)
}

/// What the latest version of `db` holds as a caller reads it that
/// gives no transaction: the root hash as `GroveDb::root_hash` answers
/// it with none, and the records ([`read`]) through the transaction
/// that the engine begins for one read that was given none
/// (`Engine::start_read_transaction`), which has to read that root
/// hash too.
pub fn read_with_none(
    db: &Grove,
    version: &GroveVersion,
    places: &Places,
) -> Result<State, String> {
    use grovedb::engine::Engine as _;

    let root = db.root_hash(None, version).unwrap();
    let root =
        root.map_err(|error| format!("the root hash is not read with no transaction: {error}"))?;
    let through = db.engine().start_read_transaction();
    let (state, _) = read(db, &through, version, places)?;
    if state.root != root {
        return Err(format!(
            "the root hash is {} with no transaction and {} through the transaction of one read",
            hex::encode(root),
            hex::encode(state.root)
        ));
    }
    Ok(state)
}

/// What `db` holds, on whichever engine it runs: the root hash of the
/// grove and every record that a walk from the root tree reaches, as a
/// transaction that is begun now sees them ([`read`]).
pub fn state_of<E: StreamEngine>(
    db: &GroveDb<E>,
    version: &GroveVersion,
    places: &Places,
) -> Result<State, String> {
    let through = db.start_transaction();
    let root = db.root_hash(Some(&through), version).unwrap();
    let root = root.map_err(|error| format!("the root hash is not read: {error}"))?;
    let listing = stored(db, &through, version, places)
        .map_err(|error| format!("the stored records are not read: {error}"))?;
    let marked = db
        .has_incomplete_restore()
        .map_err(|error| format!("the mark of a restore is not read: {error}"))?;
    Ok(State::new(root, listing, marked))
}

/// Whether the delete of a tree that holds elements can leave, on
/// `grove_version`, the tree it was in with a value hash that is not the
/// one Merk's rules make: the versions whose delete opens that tree's
/// Merk as a tree of the deleted tree's type (`GROVE_V1` to `GROVE_V3`;
/// `grovedb_merk::store::lignin::hash` says which hash it is).
pub fn leaves_hashes(grove_version: &GroveVersion) -> bool {
    let delete = &grove_version.grovedb_versions.operations.delete;
    delete.delete_internal_on_transaction == 0
}

/// Merk's rules for a check of a grove whose run is on `grove_version`
/// (`MerkHashRules::for_check`): each stored hash of the nodes of every
/// Merk is made again and compared, but for the value hashes that those
/// rules take as they are stored. On a grove version that can leave the
/// value hash of [`leaves_hashes`] the rules name that hash, so that the
/// checker counts it and makes no finding of it. On every other version
/// they name none, and such a hash is a finding.
fn rules_of(grove_version: &GroveVersion) -> MerkHashRules<'static> {
    let rules = MerkHashRules::for_check(GroveVersion::latest());
    match leaves_hashes(grove_version) {
        true => rules.naming_left_hashes(),
        false => rules,
    }
}

/// Checks `db` with the engine's physical invariant checker as a reader
/// sees it, beside the three threads of the database (`Db::verify`), with
/// the stored hashes held to Merk's rules for a check of a grove on
/// `grove_version`. Returns how many value hashes the checker named as
/// left by a delete, which is none where the version leaves none.
pub fn verify(db: &Grove, grove_version: &GroveVersion) -> Result<u64, String> {
    let mut rules = rules_of(grove_version);
    let report = db.engine().database().verify(Some(&mut rules));
    match report.is_sound() {
        true => Ok(report.other_hashes.count),
        false => Err(format!(
            "the checker of the engine, beside its threads: {report}"
        )),
    }
}

/// Opens the database in `dir` with the engine alone, closes it, and has
/// the physical invariant checker read the store that the close left
/// (`Db::close_and_verify`): every rule of the layout, what a store keeps
/// beside its pages, and the stored hashes by the same rules of Merk's as
/// [`verify`]. Returns the version the database is at, and how many value
/// hashes the checker named as left by a delete.
pub fn verify_closed(
    vfs: Arc<dyn Vfs>,
    dir: &Path,
    tuning: &Tuning,
    grove_version: &GroveVersion,
) -> Result<(u64, u64), String> {
    let db = Db::open(dir, &tuning.options(vfs, false))
        .map_err(|error| format!("the database that was closed did not open again: {error}"))?;
    let version = db.version().get();
    db.check_kinds_by(keeps_flat_records);
    let mut rules = rules_of(grove_version);
    let report = db
        .close_and_verify(Some(&mut rules))
        .map_err(|error| format!("the close: {error}"))?;
    match report.is_sound() {
        true => Ok((version, report.other_hashes.count)),
        false => Err(format!(
            "the checker of the engine, after a close: {report}"
        )),
    }
}

/// Makes a checkpoint of `db` in `target` through GroveDB's own call
/// (`GroveDb::create_checkpoint`), which on this engine is `Db::checkpoint`
/// with the engine's defaults.
pub fn create_checkpoint(db: &Grove, target: &Path) -> Result<(), String> {
    db.create_checkpoint(target)
        .map_err(|error| error.to_string())
}

/// Makes a checkpoint of `db` in `target` through the facade of the
/// engine, with write-back catching up before the sample where it holds
/// more log than `catch_up_above`. Returns the version it holds.
pub fn checkpoint(db: &Grove, target: &Path, catch_up_above: Option<u64>) -> Result<u64, String> {
    let options = CheckpointOptions { catch_up_above };
    let created = db.engine().database().checkpoint(target, options);
    created
        .map(|created| created.version.get())
        .map_err(|error| error.to_string())
}

/// Removes the checkpoint in `dir`: `lignindb::checkpoint::delete`, which
/// is what GroveDB's `delete_checkpoint` calls on this engine, on the file
/// layer of the campaign.
pub fn delete_checkpoint(vfs: &dyn Vfs, dir: &Path) -> Result<(), String> {
    checkpoint::delete(vfs, dir).map_err(|error| error.to_string())
}

/// An item of the root tree, written through `through` or with no
/// transaction.
pub fn put_item<'db>(
    db: &'db Grove,
    key: &[u8],
    value: u64,
    through: Option<&Tx<'db>>,
    version: &GroveVersion,
) -> Result<(), String> {
    let item = Element::new_item(value.to_be_bytes().to_vec());
    let inserted = db.insert(ROOT, key, item, None, through, version).unwrap();
    inserted.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use grovedb_version::version::GROVE_VERSIONS;
    use lignin_io::sim::{SimConfig, SimVfs};

    use super::*;
    use crate::{
        diff::{
            flat_scene::{self, Act, Children, Standing},
            state::{Keyspace, Place},
        },
        workload::{BatchOp, Features, Op, Transactions},
    };

    fn fs() -> Arc<dyn Vfs> {
        Arc::new(SimVfs::new(SimConfig::new(5)))
    }

    /// A database in which a tree that keeps flat records stands with
    /// keyed children is read as the same state whether or not the walk
    /// is told the place that a later block makes when it writes a tree
    /// of nodes over that tree. Told that place, the walk lists the
    /// children a second time, as left behind; the state has them once
    /// and counts them.
    #[test]
    fn a_state_is_the_same_told_the_place_that_a_later_block_made_at_a_tree_of_flat_records() {
        let tuning = Tuning::at_rest(PageSize::MIN);
        let apply = |db: &Grove, ops: &[Op], version: &GroveVersion| {
            let mut block = Transactions::new(db);
            for op in ops {
                let _ = block.apply(op, version).unwrap();
            }
        };
        for version in GROVE_VERSIONS.iter() {
            let features = Features::for_grove_version(version);
            // A round of the scene whose set-up is committed and whose
            // act is a tree of nodes written over the tree by a batch:
            // the operations to the commit of the set-up, and the act.
            let over_by_a_batch = |op: &Op| match op {
                Op::Batch(ops) => matches!(
                    ops.as_slice(),
                    [BatchOp::InsertOrReplace { element, .. }] if element.is_any_tree()
                ),
                _ => false,
            };
            let committed = (Act::TreeOver, Children::Several, Standing::Committed);
            let (set_up, act) = (1..200)
                .find_map(|seed| {
                    let ops = flat_scene::round_of(seed, &features, committed, true)?;
                    // The first commit is that of the scene's root key.
                    let mut commits = (ops.iter().enumerate()).filter(|(_, op)| **op == Op::Commit);
                    let (at, _) = commits.nth(1)?;
                    let act = ops.get(at + 1).filter(|op| over_by_a_batch(op))?;
                    Some((ops[..=at].to_vec(), vec![act.clone(), Op::Commit]))
                })
                .expect("a round whose act a batch makes right after the set-up's commit");

            let first = open(fs(), db_dir(), &tuning, true).expect("made");
            apply(&first, &set_up, version);
            let (before, places) = read_committed(&first, version, &Places::new()).expect("read");
            apply(&first, &act, version);
            let (_, later) = read_committed(&first, version, &places).expect("read");
            let new: Vec<&Place> = later.difference(&places).collect();
            assert!(
                new.iter().any(|place| place.data == Keyspace::Nodes),
                "grove version {}: {new:?}",
                version.protocol_version
            );

            let second = open(fs(), db_dir(), &tuning, true).expect("made");
            apply(&second, &set_up, version);
            let told: Places = places.union(&later).cloned().collect();
            let (again, _) = read_committed(&second, version, &told).expect("read");
            assert_eq!(again.difference(&before), None);
            assert_eq!(again, before);
            assert_eq!(before.listed_twice, 0);
            assert!(again.listed_twice >= 2, "{}", again.listed_twice);
        }
    }

    #[test]
    fn a_grove_is_made_written_read_checked_and_opened_again() {
        let (vfs, version) = (fs(), GroveVersion::latest());
        let tuning = Tuning::small(PageSize::MIN);
        assert_eq!(
            open(vfs.clone(), db_dir(), &tuning, false).map(|_| ()),
            Err(NotOpened::NoDatabase)
        );
        let db = open(vfs.clone(), db_dir(), &tuning, true).expect("made");
        // The open's own commits: the keyspaces, and the subtrees every
        // grove has.
        assert_eq!(version_of(&db), 2);
        let (empty, places) = read_committed(&db, version, &Places::new()).expect("read");
        assert!(!empty.incomplete_restore);
        put_item(&db, BESIDE_KEY, 7, None, version).expect("written");
        assert_eq!(version_of(&db), 3);
        let block = db.start_transaction();
        put_item(&db, AGAIN_KEY, 8, Some(&block), version).expect("written");
        let (ahead, _) = read(&db, &block, version, &places).expect("read");
        let (committed, _) = read_committed(&db, version, &places).expect("read");
        assert_ne!(ahead.root, committed.root);
        assert_ne!(committed.digest, empty.digest);
        db.commit_transaction(block).unwrap().expect("committed");
        let (now, _) = read_committed(&db, version, &places).expect("read");
        assert_eq!(now.difference(&ahead), None);
        assert_eq!(verify(&db, version), Ok(0));

        // A checkpoint holds the version it was made at, and is a database
        // of its own.
        vfs.create_dir(Path::new(CHECKPOINTS)).expect("made");
        let target = checkpoint_dir(1);
        assert_eq!(checkpoint(&db, &target, None), Ok(4));
        assert!(checkpoint(&db, &target, Some(0)).is_err());
        assert!(create_checkpoint(&db, &target).is_err());
        // GroveDB's own call makes one as well.
        let second = checkpoint_dir(2);
        create_checkpoint(&db, &second).expect("made");
        let copy = open(vfs.clone(), &second, &Tuning::at_rest(PageSize::MIN), false);
        assert_eq!(version_of(&copy.expect("opens")), 4);
        put_item(&db, BESIDE_KEY, 9, None, version).expect("written");
        drop(db);
        let at_rest = Tuning::at_rest(PageSize::MIN);
        let copy = open(vfs.clone(), &target, &at_rest, false).expect("opens");
        let (held, _) = read_committed(&copy, version, &places).expect("read");
        assert_eq!(held.difference(&now), None);
        drop(copy);
        let closed = |dir: &Path| verify_closed(vfs.clone(), dir, &at_rest, version);
        assert_eq!(closed(&target), Ok((4, 0)));
        assert_eq!(closed(db_dir()), Ok((5, 0)));
        delete_checkpoint(&*vfs, &target).expect("deleted");
        assert_eq!(
            open(vfs.clone(), &target, &at_rest, false).map(|_| ()),
            Err(NotOpened::NoDatabase)
        );
        assert!(delete_checkpoint(&*vfs, &target).is_err());
        assert!(verify_closed(vfs, &target, &at_rest, version).is_err());
    }

    /// The engine's writer over a page store: a grove is made and
    /// written in blocks, flushed and closed with its commits in the
    /// store's log, and opened again at the version of its last commit
    /// with what it held. A hand-over changes neither the version nor
    /// what is held.
    #[test]
    fn a_grove_over_a_store_is_written_closed_and_opened_again_where_it_was() {
        let (vfs, version) = (fs(), GroveVersion::latest());
        let tuning = Tuning::small(PageSize::MIN).over_a_store(2);
        let never = Writes::OverAStore {
            hand_over_at: usize::MAX,
            log_file_bytes: 1 << 20,
            writes_in_flight: 1,
            rules: lignin_store::v2::rules::Rules::ALL,
        };
        assert_eq!(tuning.writes, never);
        let db = open(vfs.clone(), db_dir(), &tuning, true).expect("made");
        assert_eq!(db.engine().unkept_recovered(), None, "a store that is made");
        let made_at = version_of(&db);
        let (empty, places) = read_committed(&db, version, &Places::new()).expect("read");
        put_item(&db, BESIDE_KEY, 7, None, version).expect("written");
        assert_eq!(version_of(&db), made_at + 1);
        let block = db.start_transaction();
        put_item(&db, AGAIN_KEY, 8, Some(&block), version).expect("written");
        db.commit_transaction(block).unwrap().expect("committed");
        assert_eq!(version_of(&db), made_at + 2);
        let (held, places) = read_committed(&db, version, &places).expect("read");
        assert_ne!(held.digest, empty.digest);
        db.flush().expect("flushed");
        drop(db);

        let db = open(vfs.clone(), db_dir(), &tuning, false).expect("opens");
        let recovered = db.engine().unkept_recovered();
        let recovered = recovered.expect("a store that is opened");
        assert!(recovered.commits >= 2, "{recovered:?}");
        assert_eq!(version_of(&db), made_at + 2);
        let (again, places) = read_committed(&db, version, &places).expect("read");
        assert_eq!(again.difference(&held), None);

        put_item(&db, BESIDE_KEY, 9, None, version).expect("written");
        let (before, places) = read_committed(&db, version, &places).expect("read");
        let handed = db.engine().unkept_hand_over().expect("the engine's writer");
        assert!(handed.expect("a hand-over"), "there was a commit to make");
        assert_eq!(version_of(&db), made_at + 3);
        let (after, _) = read_committed(&db, version, &places).expect("read");
        assert_eq!(after.difference(&before), None);
        assert!(db.engine().unkept_dry_runs().expect("the engine's writer") > 0);
    }

    /// The delete of a tree that holds elements from a provable count
    /// tree leaves that tree, on grove versions 1 to 3, with a value hash
    /// that is not the one of the rules. The checks of a run on such a
    /// version find the database sound and count the hash; the checks of a
    /// run on a later version find it. On the later versions the delete
    /// leaves no such hash, and the checks count none.
    #[test]
    fn the_hash_a_delete_left_is_counted_on_the_versions_that_leave_it() {
        use grovedb::operations::delete::DeleteOptions;
        use grovedb_version::version::GROVE_VERSIONS;

        let newest = GroveVersion::latest();
        let at_rest = Tuning::at_rest(PageSize::MIN);
        for (number, version) in GROVE_VERSIONS.iter().enumerate() {
            let number = number + 1;
            let vfs = fs();
            let db = open(vfs.clone(), db_dir(), &at_rest, true).expect("made");
            let ok = "a write of the grove";
            let insert = |at: &[&[u8]], key: &[u8], element: Element| {
                let inserted = db.insert(at, key, element, None, None, version);
                inserted.unwrap().expect(ok);
            };
            let root: &[&[u8]] = &[];
            insert(root, b"parent", Element::empty_provable_count_tree());
            insert(&[b"parent"], b"beside", Element::new_item(vec![1]));
            insert(&[b"parent"], b"child", Element::empty_tree());
            insert(&[b"parent", b"child"], b"leaf", Element::new_item(vec![2]));
            let with_what_it_holds = DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            };
            let deleted = db.delete(
                &[b"parent"],
                b"child",
                Some(with_what_it_holds),
                None,
                version,
            );
            deleted.unwrap().expect(ok);
            db.flush().expect("flushed");

            let leaves = number <= 3;
            assert_eq!(leaves_hashes(version), leaves, "grove version {number}");
            let left = u64::from(leaves);
            assert_eq!(verify(&db, version), Ok(left), "grove version {number}");
            // The rules of a version that leaves none take it for what it
            // is there: a hash that differs.
            let strict = verify(&db, newest);
            assert_eq!(strict.is_err(), leaves, "grove version {number}");
            if let Err(said) = &strict {
                assert!(said.contains("a value hash is the hash of its value"));
            }
            let at = version_of(&db);
            drop(db);
            let closed = verify_closed(vfs.clone(), db_dir(), &at_rest, version);
            assert_eq!(closed, Ok((at, left)), "grove version {number}");
            let strict = verify_closed(vfs, db_dir(), &at_rest, newest);
            assert_eq!(strict.is_err(), leaves, "grove version {number}");
        }
    }

    #[test]
    fn the_tunings_go_by_turns() {
        let page = PageSize::MIN;
        let small = Tuning::small(page);
        assert_eq!(Tuning::of_turn(page, 0), small);
        let all: Vec<Tuning> = (0..84).map(|turn| Tuning::of_turn(page, turn)).collect();
        let syncing = (all.iter()).filter(|tuning| tuning.sync == SyncPolicy::EveryCommit);
        assert_eq!(syncing.count(), 21);
        for chain in [0, 2, 5] {
            assert!(all
                .iter()
                .any(|tuning| tuning.flush.max_chain_deltas == chain));
        }
        for dead in [0, 10, 40] {
            let has = |tuning: &Tuning| tuning.cleaner.target_dead_percent == dead;
            assert!(all.iter().any(has));
        }
        let options = small.options(fs(), false);
        assert!(!options.create_if_missing);
        assert_eq!(options.page_size, Some(page));
        assert_eq!(options.log_file_len, Some(6_000));
        assert_eq!(Tuning::at_rest(page).idle, Options::DEFAULT_IDLE);
        for not in [
            NotOpened::NoDatabase,
            NotOpened::Deleting,
            NotOpened::Failed("why".to_string()),
        ] {
            assert!(!not.to_string().is_empty());
        }
    }
}
