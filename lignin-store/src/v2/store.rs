//! The store: its files, its table, its pool, and the views that read it.
//!
//! - [`Store::make`] begins the making of a store from pages alone
//!   ([`make`](super::make)).
//! - [`Store::open`] opens a store that was made.
//! - [`Store::view`] gives the newest state of the store to read: a
//!   [`View`] is one state of the table with the pages of the top of the
//!   spine, and reads its own images for as long as it is held.
//!
//! # Rules
//!
//! - **O1. An open that refuses a directory leaves it as it was.** The
//!   manifest is read and accepted before the lock is asked for: a store
//!   of another version of the format, and a directory that holds no
//!   store, is refused before that. The lock is taken in the lock file
//!   that the directory lists, and an open makes none: a store that
//!   lists none is refused by name. Under the lock the directory is
//!   looked at again: it has to list the lock file as a file, the lock
//!   has to be on that file, and the manifest has to be there. Only then
//!   is anything written.
//! - **O2. The base is what its table and its own pages say.** The account
//!   of the places is made from the table and the pages the base lies in,
//!   and the free map of the manifest is held against it: a store whose
//!   free map says otherwise is damaged, and is not opened.
//! - **O3. A view reads its own images.** A view holds one state of the
//!   table, and the lock of the store is held for as long as a view is.

use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, OnceLock,
    },
};

use lignin_format::{
    v2::{
        file::{FileHeader, FileKind},
        log::{LogStart, FIRST_ITEM_OFFSET},
        manifest::{Base, FileState, Manifest, Position},
        Epoch, Identity, Image, NodePlace, PageKind, PageNumber, Place, PAGE_SIZE,
    },
    FileId,
};
use lignin_io::{OpenMode, SyncItem, Vfs, VfsLock};

use super::{
    base::{check_free_map, read_table, space_of, Lies, ReadPlace},
    error::Error,
    files::{
        self, install_manifest, io, numbered_id, numbered_name, read_manifest, remove_if_present,
        survey, survey_locked, Found, Install, LockName, Own, Readable, CHANGED, JOURNAL_DIR,
        LOG_DIR, MANIFEST_TMP, MARKER, NO_MANIFEST_FILE,
    },
    image::held,
    journal::{Journal, JournalFile},
    ledger::Ledger,
    log::{Log, LogFile},
    make::Making,
    mark,
    pool::{Frame, Pin, Pool, PoolStats, Top},
    recover::{recover, PageFiles},
    rules::Rules,
    seam::Pages,
    table::{filler, filler_number, range_of, reserved, Table},
};

/// How a store is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// The room of the pool, in bytes of images.
    pub pool_bytes: usize,
    /// The room of the pool of a store that stands on a pin, the store
    /// of a checkpoint, in bytes of images: such a store has this room
    /// in place of [`Self::pool_bytes`], whoever opens it. Each store
    /// has a pool of its own, and no two share one.
    pub checkpoint_pool_bytes: usize,
    /// The highest index a place of a page file may have: a file that has
    /// it is followed by the next.
    pub file_places: u32,
    /// The bytes at which a file of the log is full: the commit whose
    /// group fills it turns the log to the next, where one is ready, and
    /// [`Store::cut_log`] does otherwise.
    pub log_file_bytes: u64,
    /// How many writes of the images of a write-back are in flight at
    /// once, at most. With 1, the default, they are made one behind the
    /// other, in the order of their places, by the thread that makes the
    /// write-back.
    ///
    /// The default is 1 because more bought nothing where it was
    /// measured: on a disk, over six rounds, a write-back with 4 in
    /// flight was not shorter by more than the rounds differ, and the
    /// process took 1.08 to 1.35 times the processor time, all of the
    /// difference kernel time of the threads that write. The writes of
    /// that sitting were buffered, so only the sync waited, which is one
    /// call whatever is in flight. Not measured is a disk on which the
    /// writes themselves wait; there a higher count can pay, and the
    /// setting is for that.
    pub writes_in_flight: usize,
    /// The rules the store keeps: all of them, but in a test that takes
    /// one out.
    pub rules: Rules,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            pool_bytes: 256 << 20,
            checkpoint_pool_bytes: 32 << 20,
            file_places: Place::MAX_INDEX,
            log_file_bytes: 1 << 20,
            writes_in_flight: 1,
            rules: Rules::ALL,
        }
    }
}

/// A page file of a store.
#[derive(Debug)]
enum FileSlot {
    /// One the store writes.
    Own(Own),
    /// One the store inherited: it is read, and its type has no other
    /// call.
    Inherited(Readable),
}

impl FileSlot {
    fn readable(&self) -> &Readable {
        match self {
            Self::Own(own) => own.readable(),
            Self::Inherited(read) => read,
        }
    }
}

/// What the store counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// Images that were read from a file and held against their place and
    /// their number.
    pub brought_in: u64,
    /// Of those, the images of each kind of page, in the order of the
    /// kinds' codes ([`Self::brought_in_of`]).
    brought_in_kinds: [u64; PageKind::ALL.len()],
    /// Commits that were not taken because the log had to turn to another
    /// file and none was ready.
    pub no_file_ready: u64,
    /// Turns of the log to another file in this session: those that a
    /// commit made and those that a cut made.
    pub log_turns: u64,
    /// Places that were given back to the file system as holes in this
    /// session.
    pub holes: u64,
    /// What the pool counted.
    pub pool: PoolStats,
}

/// What a rule for the next base weighs: how much the journal holds
/// behind the base in force, and how large that base is
/// ([`Store::base_figures`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BaseFigures {
    /// The bytes of the records of the journal behind the base in force:
    /// what an open reads and applies to the base. The records of
    /// write-backs, of pins and of their releases are among them.
    pub journal_bytes: u64,
    /// The pages that the base in force lies in: those of its table, of
    /// its directory and of its free map.
    pub base_pages: u64,
}

/// Where the count of a kind of page stands among the counts by kind, for
/// the first byte of an image, which is the kind's code: the place of the
/// kind among the format's kinds ([`PageKind::ALL`]). The codes are not
/// in a row, so the place is not made from the code. A byte that is no
/// kind's code has no count.
fn kind_index(code: u8) -> Option<usize> {
    PageKind::ALL.iter().position(|kind| kind.code() == code)
}

impl StoreStats {
    /// How many of the images that were read from a file are pages of
    /// `kind`.
    pub fn brought_in_of(&self, kind: PageKind) -> u64 {
        let count = kind_index(kind.code()).and_then(|index| self.brought_in_kinds.get(index));
        count.copied().unwrap_or_default()
    }
}

/// What a view reads through: the files and the pool. It lives for as
/// long as the store or a view of it does, and so does the lock.
pub(super) struct Core {
    pub(super) vfs: Arc<dyn Vfs>,
    pub(super) dir: PathBuf,
    options: Options,
    /// The page files, by their numbers. A file is put here once and is
    /// read with no lock.
    files: [OnceLock<FileSlot>; Place::MAX_FILE as usize + 1],
    pub(super) pool: Pool,
    brought_in: AtomicU64,
    /// Commits that found the log in need of a turn and no file ready.
    pub(super) no_file_ready: AtomicU64,
    brought_in_kinds: [AtomicU64; PageKind::ALL.len()],
    /// Places that were made holes.
    pub(super) holes: AtomicU64,
    /// The file layer has answered that it makes no holes.
    pub(super) no_holes: AtomicBool,
    /// One maker of a page file at a time.
    making: Mutex<()>,
    /// The lock of the store's directory.
    pub(super) lock: Box<dyn VfsLock>,
    /// The pins that the store stands on, the nearest first: none for a
    /// store that is no checkpoint's.
    pub(super) stands_on: Vec<u64>,
    /// The guards of the markers of those pins, which are held for as
    /// long as the store is open ([`mark`], MR3).
    _stands: Vec<Box<dyn VfsLock>>,
    /// Whether the directory of the store's own markers has a name that
    /// this session made durable.
    pub(super) pins_named: AtomicBool,
    /// How many parts the passes over the tables of pins were made in,
    /// and what a test has run between two of them.
    #[cfg(test)]
    pub(super) parts: AtomicU64,
    #[cfg(test)]
    pub(super) between: Mutex<Option<Between>>,
}

/// What a test runs between two parts of a pass, with no lock of the
/// store held but the turn of whoever makes the pass.
#[cfg(test)]
pub(super) type Between = Box<dyn FnMut(&Store) + Send>;

impl Core {
    /// The highest index a place of a page file may have.
    pub(super) fn file_places(&self) -> u32 {
        self.options.file_places
    }

    /// The page file `file` of the store's own, which is made if the store
    /// does not have it yet. Neither a new file nor its name is durable.
    pub(super) fn own(&self, file: u8) -> Result<&Own, Error> {
        let slot = &self.files[usize::from(file)];
        if slot.get().is_none() {
            let _one = (self.making.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.get().is_none() {
                let made = match Own::create(&*self.vfs, &self.dir, file) {
                    // The store has no such file, so no manifest names
                    // one: what lies under its name was left by a
                    // creation that failed, and could not be removed
                    // then.
                    Err(Error::Io { error, .. }) if error.kind() == ErrorKind::AlreadyExists => {
                        let path = files::page_file_path(&self.dir, file);
                        (remove_if_present(&*self.vfs, &path))
                            .map_err(io("removing what a creation of a page file left"))?;
                        Own::create(&*self.vfs, &self.dir, file)?
                    }
                    made => made?,
                };
                let _ = slot.set(FileSlot::Own(made));
            }
        }
        match slot.get() {
            Some(FileSlot::Own(own)) => Ok(own),
            _ => Err(Error::Damaged {
                what: "a place names a page file that the store does not write",
            }),
        }
    }

    /// The page file `file` of the store's own, where the store has it.
    pub(super) fn own_there(&self, file: u8) -> Option<&Own> {
        match self.files[usize::from(file)].get() {
            Some(FileSlot::Own(own)) => Some(own),
            _ => None,
        }
    }

    fn file(&self, place: Place) -> Result<&Readable, Error> {
        (self.files[usize::from(place.file())].get())
            .map(FileSlot::readable)
            .ok_or(Error::Damaged {
                what: "a place names a page file that the store does not have",
            })
    }

    /// Reads the image of `page` at `place` from its file and holds it
    /// against both. In the pool it is from then on.
    #[cold]
    fn bring_in(&self, page: PageNumber, place: Place) -> Result<Arc<Frame>, Error> {
        self.pool.insert(self.read_in(page, place)?)
    }

    /// Reads the image of `page` at `place` from its file and holds it
    /// against both, for the one who asks: it does not come into the pool.
    #[cold]
    fn read_in(&self, page: PageNumber, place: Place) -> Result<Arc<Frame>, Error> {
        // A number of the store's own is no page for a reader. Its image
        // never comes into the pool, so every read of it comes here.
        if reserved(page) {
            return Err(Error::NoPage { page });
        }
        let file = self.file(place)?;
        let mut frame = Frame::blank(page, place);
        let Some(image) = Frame::fill(&mut frame) else {
            return Err(Error::Damaged {
                what: "a frame that was just made is held by another",
            });
        };
        file.read(place, image).map_err(io("reading a page"))?;
        if let Err(fault) = held(image, page, place) {
            return Err(Error::Image { page, place, fault });
        }
        self.brought_in.fetch_add(1, Ordering::Relaxed);
        let of_its_kind = kind_index(image[0]).and_then(|index| self.brought_in_kinds.get(index));
        if let Some(of_its_kind) = of_its_kind {
            of_its_kind.fetch_add(1, Ordering::Relaxed);
        }
        Ok(frame)
    }
}

impl ReadPlace for Core {
    fn read(&self, place: Place, image: &mut Image) -> Result<(), Error> {
        (self.file(place)?.read(place, image)).map_err(io("reading a page of the base"))
    }
}

struct ViewInner {
    core: Arc<Core>,
    table: Arc<Table>,
    top: Top,
}

/// One state of the store to read: a state of the table, and the pages of
/// the top of the spine, which it keeps in memory.
///
/// Whoever holds a view reads the images that its table names, whatever
/// is written afterwards (O3). A view is cheap to clone, and every clone
/// is the same state.
#[derive(Clone)]
pub struct View {
    inner: Arc<ViewInner>,
}

impl View {
    fn new(core: Arc<Core>, table: Arc<Table>, top: Top) -> Self {
        Self {
            inner: Arc::new(ViewInner { core, table, top }),
        }
    }

    /// The view of `table`, a later state of this view's table in which
    /// every page that this view keeps lies where it lay: it keeps the
    /// same pages.
    pub(super) fn over(&self, table: Arc<Table>) -> Self {
        Self::new(Arc::clone(&self.inner.core), table, self.inner.top.clone())
    }

    /// The state of the table this view reads through.
    pub fn table(&self) -> &Arc<Table> {
        &self.inner.table
    }

    /// How many pages of the top of the spine the view keeps.
    pub fn kept(&self) -> usize {
        self.inner.top.len()
    }

    /// The same state for a reader of the background.
    #[must_use]
    pub fn for_background(&self) -> Background {
        Background { view: self.clone() }
    }

    /// The frame of `page`: from the top, from the pool or from its file.
    fn frame(&self, page: PageNumber) -> Result<Arc<Frame>, Error> {
        let inner = &*self.inner;
        if let Some(frame) = inner.top.get(page) {
            return Ok(Arc::clone(frame));
        }
        // Made where the number is missing: an error that is made before
        // the look is dropped at every read, and its drop is a call.
        let Some(place) = inner.table.place(page) else {
            return Err(Error::NoPage { page });
        };
        match inner.core.pool.find(page, place)? {
            Some(frame) => Ok(frame),
            None => inner.core.bring_in(page, place),
        }
    }
}

impl Pages for View {
    type Pin<'a> = Pin<'a>;

    fn epoch(&self) -> Epoch {
        self.inner.table.epoch()
    }

    #[inline]
    fn page(&self, page: PageNumber) -> Result<Pin<'_>, Error> {
        let inner = &*self.inner;
        if let Some(frame) = inner.top.get(page) {
            return Ok(Pin::kept(frame.image()));
        }
        // Made where the number is missing: an error that is made before
        // the look is dropped at every read, and its drop is a call.
        let Some(place) = inner.table.place(page) else {
            return Err(Error::NoPage { page });
        };
        match inner.core.pool.find(page, place)? {
            Some(frame) => Ok(Pin::frame(frame)),
            None => inner.core.bring_in(page, place).map(Pin::frame),
        }
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.inner.table.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        // The numbers of the store's own are shown to no reader.
        (self.inner.table.numbers()).filter(|page| !reserved(*page))
    }
}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("View")
            .field("table", &self.inner.table)
            .field("top", &self.inner.top)
            .finish()
    }
}

/// One state of the store for a reader of the background: the state of
/// the view it was made of ([`View::for_background`]), with the pages
/// that view keeps. What it reads from a file is held for it alone and
/// does not come into the pool, and what it finds in the pool is not
/// counted as asked for. So it takes no frame from the readers of the
/// foreground, and the pool evicts what it would evict without it.
#[derive(Clone, Debug)]
pub struct Background {
    view: View,
}

impl Background {
    /// The state of the table this view reads through.
    pub fn table(&self) -> &Arc<Table> {
        self.view.table()
    }

    /// How many pages of the top of the spine the view keeps.
    pub fn kept(&self) -> usize {
        self.view.kept()
    }
}

impl Pages for Background {
    type Pin<'a> = Pin<'a>;

    fn epoch(&self) -> Epoch {
        self.view.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<Pin<'_>, Error> {
        let inner = &*self.view.inner;
        if let Some(frame) = inner.top.get(page) {
            return Ok(Pin::kept(frame.image()));
        }
        // Made where the number is missing: an error that is made before
        // the look is dropped at every read, and its drop is a call.
        let Some(place) = inner.table.place(page) else {
            return Err(Error::NoPage { page });
        };
        match inner.core.pool.peek(page, place)? {
            Some(frame) => Ok(Pin::frame(frame)),
            None => inner.core.read_in(page, place).map(Pin::frame),
        }
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.view.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.view.numbers()
    }
}

/// What a store knows of itself in memory. Its lock is held over no call
/// of the file layer.
pub(super) struct State {
    /// The manifest that is in force, and the base it names: the places
    /// its pages lie at, and its table.
    pub(super) manifest: Manifest,
    pub(super) lies: Lies,
    pub(super) base_table: Arc<Table>,
    /// The newest view.
    pub(super) view: View,
    /// Why each place is in the state it is in.
    pub(super) ledger: Ledger,
    /// Why the session takes no write any more, if it does not.
    pub(super) ended: Option<&'static str>,
    /// A replacement of the manifest that did not end (W13).
    pub(super) doubt: Option<Doubt>,
    /// The pins that have a marker, each with the directory its
    /// checkpoint was made in ([`mark`], MR7).
    pub(super) marked: BTreeMap<u64, PathBuf>,
}

/// What a replacement of the manifest is for: what is done once the new
/// manifest is in force, and undone where the one before stays.
pub(super) enum Follows {
    /// `ready` is the file that the log turns to next, where one was
    /// made for the manifest, and the first `covered` files of the log
    /// are named no more.
    Log {
        ready: Option<LogFile>,
        covered: usize,
    },
    /// Page files are named.
    Pages,
    /// A base.
    Base(Box<NewBase>),
}

/// What a base that replaces another is: the journal goes on in `next`,
/// the first `covered` files of the log are named no more, and the pages
/// of `before` that `lies` does not share are free.
pub(super) struct NewBase {
    pub(super) next: JournalFile,
    pub(super) covered: usize,
    pub(super) table: Table,
    pub(super) lies: Lies,
    pub(super) before: Lies,
}

/// A replacement of the manifest whose rename or whose sync of the name
/// was refused: `manifest` or the one before it is in force, and a crash
/// may leave either (W13).
pub(super) struct Doubt {
    pub(super) manifest: Manifest,
    /// What the replacement was for, until whoever settles the doubt has
    /// taken it to do or undo it.
    pub(super) follows: Option<Follows>,
}

/// A store of pages.
pub struct Store {
    pub(super) core: Arc<Core>,
    pub(super) state: Mutex<State>,
    /// The log. Its lock is held over an append, and over no sync.
    pub(super) log: Mutex<Log>,
    /// The journal. Only whoever has the turn takes its lock.
    pub(super) journal: Mutex<Journal>,
    /// The turn of whoever replaces the manifest or records a write-back.
    /// It is held over the syncs of its holder and taken only by trying,
    /// so nobody waits for it.
    pub(super) turn: Mutex<()>,
    /// One sync of the log at a time: this turn is held over the sync,
    /// and a second waits for the one that covers what it asked for.
    pub(super) sync_turn: Mutex<()>,
    /// The groups that the open read, until they are taken.
    replayed: Mutex<Option<Vec<u8>>>,
    /// The bytes of the records behind the base in force, as the journal
    /// counts them.
    journal_behind: Arc<AtomicU64>,
}

impl Store {
    /// Begins the making of a store in `dir`, which holds nothing or what
    /// a making that did not end left.
    pub fn make(vfs: Arc<dyn Vfs>, dir: &Path, options: Options) -> Result<Making, Error> {
        Making::begin(vfs, dir, options)
    }

    /// Opens the store at `dir`.
    ///
    /// A directory with no manifest is no store, and one that a making
    /// left unfinished is refused as that. A manifest that does not read
    /// is a damaged store, and one of another version of the format is
    /// refused by the name of that. A store that lists no lock file is
    /// refused too, and none is made. Nothing is changed in a directory
    /// that is refused (O1).
    ///
    /// The store of a checkpoint opens only where its markers hold the
    /// pins it stands on ([`mark`], MR6), and is refused by name where
    /// one does not ([`Error::NotHeld`]). A store looks at the markers of
    /// its own pins when it is opened (MR4): a marker that no pin has is
    /// removed, and a pin whose checkpoint is gone is released. What goes
    /// wrong with such a release is left to the next look, unless the
    /// session has ended over it.
    pub fn open(vfs: Arc<dyn Vfs>, dir: &Path, options: Options) -> Result<Self, Error> {
        let (found, listed) = survey(&*vfs, dir)?;
        match found {
            Found::Store { file: true, .. } => {}
            Found::Store { file: false, .. } => {
                return Err(Error::Damaged {
                    what: NO_MANIFEST_FILE,
                });
            }
            Found::Unfinished { .. } => return Err(Error::Unfinished),
            Found::Nothing | Found::Empty | Found::Foreign(_) => return Err(Error::NoStore),
        }
        read_manifest(&*vfs, dir)?.ok_or(Error::NoStore)?;
        if listed == LockName::Missing {
            return Err(Error::NoLockFile);
        }
        let lock = files::lock(&*vfs, dir, listed)?;
        match survey_locked(&*vfs, dir, &*lock)? {
            Some(Found::Store { file: true, .. }) => {}
            _ => return Err(Error::Damaged { what: CHANGED }),
        }
        Self::open_locked(vfs, dir, options, lock)
    }

    /// Opens the store at `dir`, whose lock is held.
    pub(crate) fn open_locked(
        vfs: Arc<dyn Vfs>,
        dir: &Path,
        options: Options,
        lock: Box<dyn VfsLock>,
    ) -> Result<Self, Error> {
        let manifest = read_manifest(&*vfs, dir)?.ok_or(Error::NoStore)?;
        // The store of a checkpoint, before anything of it is read or
        // changed: its markers have to hold its pins.
        let stands = mark::stand(&*vfs, dir, manifest.stands_on, options.rules)?;
        // The manifest's name is made durable before anything rests on it:
        // a crash could still take back a name that was only given.
        (vfs.sync_dir(dir)).map_err(io("syncing the name of the manifest"))?;
        // The manifest counts, so the marker of its making and what a
        // replacement left mean nothing.
        let mut removed = false;
        for name in [MARKER, MANIFEST_TMP] {
            let path = dir.join(name);
            if vfs.open(&path, OpenMode::Read).is_ok() {
                (remove_if_present(&*vfs, &path)).map_err(io("removing what a making left"))?;
                removed = true;
            }
        }
        if removed {
            (vfs.sync_dir(dir)).map_err(io("syncing the directory of a store"))?;
        }

        let slots = [const { OnceLock::new() }; Place::MAX_FILE as usize + 1];
        let mut extents = Vec::new();
        let mut owners = Vec::new();
        for file in &manifest.files {
            if file.kind() != FileKind::Pages {
                continue;
            }
            let number = file.number() as u8;
            let own = file.state() != FileState::Inherited;
            let slot = if own {
                extents.push((number, (file.valid_len() / PAGE_SIZE as u64) as u32 - 1));
                FileSlot::Own(Own::open(&*vfs, dir, number)?)
            } else {
                FileSlot::Inherited(Readable::open(&*vfs, dir, number)?)
            };
            if slot.readable().len()? < file.valid_len() {
                return Err(Error::Damaged {
                    what: "a page file is shorter than the manifest says",
                });
            }
            owners.push((number, own));
            let _ = slots[usize::from(number)].set(slot);
        }
        let core = Arc::new(Core {
            vfs,
            dir: dir.to_path_buf(),
            options,
            files: slots,
            pool: Pool::new(match stands.pins.is_empty() {
                true => options.pool_bytes / PAGE_SIZE,
                false => options.checkpoint_pool_bytes / PAGE_SIZE,
            }),
            brought_in: AtomicU64::new(0),
            no_file_ready: AtomicU64::new(0),
            brought_in_kinds: std::array::from_fn(|_| AtomicU64::new(0)),
            holes: AtomicU64::new(0),
            no_holes: AtomicBool::new(false),
            making: Mutex::new(()),
            lock,
            stands_on: stands.pins,
            _stands: stands.guards,
            pins_named: AtomicBool::new(false),
            #[cfg(test)]
            parts: AtomicU64::new(0),
            #[cfg(test)]
            between: Mutex::new(None),
        });
        let vfs = &*core.vfs;
        let pages = PageFiles {
            files: &owners,
            extents: &extents,
            limit: options.file_places,
        };
        let recovered = recover(vfs, dir, &manifest, &*core, pages, options.rules)?;
        // Everything has read (RC5). What an open that did not end left
        // is removed, and this session makes the files it appends to
        // (L2, JL2): the groups of the commits above the covered one and
        // the records that no base holds yet are their beginning.
        sweep(vfs, dir, &manifest)?;
        let head = recovered.table.head();
        let last = (recovered.log.facts.last()).map_or(head.covers, |facts| facts.version);
        let counter = (recovered.log.facts.last())
            .map_or(head.counter, |facts| facts.counter.max(head.counter));
        let log_id = next_id(manifest.last_log)?;
        let journal_id = next_id(manifest.last_journal)?;
        let start = LogStart {
            base: recovered.log.address,
            after: head.covers,
        };
        let mut records = Vec::new();
        for record in &recovered.records {
            records.extend(record.encode()?);
        }
        let mut log_file = LogFile::create(vfs, dir, log_id, start, &recovered.log.groups, last)?;
        let made = JournalFile::create(vfs, dir, journal_id, &records).and_then(|journal_file| {
            let (log_dir, journal_dir) = (dir.join(LOG_DIR), dir.join(JOURNAL_DIR));
            (vfs.sync_together(&[
                SyncItem::Data(log_file.handle()),
                SyncItem::Data(journal_file.handle()),
                SyncItem::Dir(&log_dir),
                SyncItem::Dir(&journal_dir),
            ]))
            .map_err(io("syncing the files of a session"))?;
            Ok(journal_file)
        });
        let unmake = |log: bool, journal: bool| {
            if log {
                let _ = vfs.remove_file(&dir.join(LOG_DIR).join(numbered_name(log_id, "log")));
            }
            if journal {
                let name = numbered_name(journal_id, "jnl");
                let _ = vfs.remove_file(&dir.join(JOURNAL_DIR).join(name));
            }
        };
        let journal_file = match made {
            Ok(journal_file) => journal_file,
            Err(error) => {
                drop(log_file);
                unmake(true, true);
                return Err(error);
            }
        };
        log_file.synced();
        let log = Log::new(Arc::clone(&core.vfs), dir, log_file, counter, start.base)
            .keeping(options.rules)
            .full_at(options.log_file_bytes);
        let mut live = log.live(None)?;
        live.extend(
            (manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .cloned(),
        );
        live.push(journal_file.live()?);
        let next = Manifest {
            last_log: Some(log_id),
            last_journal: Some(journal_id),
            base: Base {
                log: Position {
                    file: log_id,
                    offset: FIRST_ITEM_OFFSET,
                },
                journal: Position {
                    file: journal_id,
                    offset: FileHeader::ENCODED_LEN as u64,
                },
                ..manifest.base.clone()
            },
            files: live,
            ..manifest.clone()
        };
        match install_manifest(vfs, dir, &next) {
            Ok(()) => {}
            // The manifest before is in force, and the files of this
            // session are nobody's.
            Err(Install::NotMade(error)) => {
                drop((log, journal_file));
                unmake(true, true);
                return Err(error);
            }
            // Either manifest may be in force: every file that either
            // names stays.
            Err(Install::InDoubt(error)) => return Err(error),
        }
        // The files of the session before are named by no manifest now.
        for file in &manifest.files {
            let (sub, extension) = match file.kind() {
                FileKind::Log => (LOG_DIR, "log"),
                FileKind::Journal => (JOURNAL_DIR, "jnl"),
                _ => continue,
            };
            if let Some(id) = FileId::new(file.number()) {
                let _ = vfs.remove_file(&dir.join(sub).join(numbered_name(id, extension)));
            }
        }
        let journal = Journal::new(Arc::clone(&core.vfs), dir, journal_file);
        let journal_behind = journal.behind();
        let ledger = (Ledger::new(
            options.rules,
            recovered.space,
            recovered.table,
            recovered.adoptions,
            recovered.pins,
        ))
        .map_err(|_| Error::Damaged {
            what: "a commit of the log adopts a page at a place that is not free",
        })?;
        let view = View::new(Arc::clone(&core), ledger.latest(), Top::default());
        let store = Self {
            core,
            state: Mutex::new(State {
                manifest: next,
                lies: recovered.lies,
                base_table: recovered.base_table,
                view,
                ledger,
                ended: None,
                doubt: None,
                marked: BTreeMap::new(),
            }),
            log: Mutex::new(log),
            journal: Mutex::new(journal),
            turn: Mutex::new(()),
            sync_turn: Mutex::new(()),
            replayed: Mutex::new(Some(recovered.log.groups)),
            journal_behind,
        };
        // The markers of its own pins, and the first look at them.
        let said_released = store.survey_marks()?;
        let looked = match store.turn.try_lock() {
            Ok(_turn) => store.look(&said_released).map(|_| ()),
            Err(_) => Ok(()),
        };
        match (looked, store.ended()) {
            (Err(error), Some(_)) => Err(error),
            _ => Ok(store),
        }
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        (self.state.lock()).unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn log(&self) -> MutexGuard<'_, Log> {
        (self.log.lock()).unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn journal(&self) -> MutexGuard<'_, Journal> {
        (self.journal.lock()).unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A view of `table` that keeps no page yet.
    pub(super) fn view_of(&self, table: Arc<Table>) -> View {
        View::new(Arc::clone(&self.core), table, Top::default())
    }

    /// The newest state of the store, to read.
    pub fn view(&self) -> View {
        self.state().view.clone()
    }

    /// Keeps `pages`, the pages of the top of the spine with their levels,
    /// in memory for the newest view, and answers the view that keeps
    /// them. Whoever walks the first levels of the spine of a store that
    /// was opened says so which pages they are.
    pub fn keep_top(&self, pages: &[(PageNumber, u8)]) -> Result<View, Error> {
        let view = self.view();
        let frames = (pages.iter())
            .map(|(page, _)| view.frame(*page))
            .collect::<Result<Vec<_>, _>>()?;
        let kept = View::new(
            Arc::clone(&self.core),
            Arc::clone(view.table()),
            Top::of(frames),
        );
        let mut state = self.state();
        if Arc::ptr_eq(state.view.table(), view.table()) {
            state.view = kept.clone();
        } else if state.view.table().epoch() == view.table().epoch() {
            // Commits adopted pages since: every page that is kept lies
            // where it lay.
            let newest = Arc::clone(state.view.table());
            state.view = kept.over(newest);
        }
        // Where a write-back was handed over since, its view stays the
        // newest.
        Ok(kept)
    }

    /// The directory of the store.
    pub fn dir(&self) -> &Path {
        &self.core.dir
    }

    /// How the store was opened.
    pub fn options(&self) -> Options {
        self.core.options
    }

    /// What the store counted.
    pub fn stats(&self) -> StoreStats {
        let kinds = &self.core.brought_in_kinds;
        StoreStats {
            brought_in: self.core.brought_in.load(Ordering::Relaxed),
            brought_in_kinds: std::array::from_fn(|kind| kinds[kind].load(Ordering::Relaxed)),
            no_file_ready: self.core.no_file_ready.load(Ordering::Relaxed),
            log_turns: self.log().turns(),
            holes: self.core.holes.load(Ordering::Relaxed),
            pool: self.core.pool.stats(),
        }
    }

    /// The groups that the open of this session read: the bytes of the
    /// groups of the commits above the one that the pages cover, one
    /// behind the other in the order of the commits, as the open took
    /// them from the log (L6) and wrote them as the beginning of the log
    /// of this session (L2). They are all of them, and a group that the
    /// open did not take, the first that was not whole and whatever lay
    /// behind it, is not among them. No commit of this session is.
    ///
    /// The first call answers them, with no byte where the open read no
    /// group, and every later call answers `None`: the store keeps the
    /// bytes until they are taken or it is closed.
    pub fn take_replayed(&self) -> Option<Vec<u8>> {
        let mut replayed = (self.replayed.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        replayed.take()
    }

    /// The two figures that a rule for the next base weighs: the bytes
    /// of the records of the journal behind the base in force, and the
    /// pages that the base lies in.
    ///
    /// It makes no call of the file layer and waits for no sync: the
    /// journal counts its bytes as it appends a record and as a base
    /// begins its next file, and the pages are read under the lock over
    /// what the store knows of itself. The two figures are read one
    /// after the other and are no pair of one moment: beside a thread
    /// that appends a record or makes a base, each is what it was when
    /// it was read. While a base is put in force, the bytes are those
    /// behind the new base a moment before the pages are its pages.
    pub fn base_figures(&self) -> BaseFigures {
        let journal_bytes = self.journal_behind.load(Ordering::Relaxed);
        let base_pages = self.state().lies.places().count() as u64;
        BaseFigures {
            journal_bytes,
            base_pages,
        }
    }

    /// Holds the store to what can be read of it: the free map of the
    /// base is what its table and its own pages leave free (O2), and every
    /// page of the newest state is the image of its number at its place.
    ///
    /// It is not the check of a whole store. The store knows no tree: it
    /// reads no record of a page, and so sees no link that names no
    /// record, no value that lies elsewhere than its record says and no
    /// links that lead in a round. The walk over the records of a store
    /// holds it to those (`lignin_tree::maker::check::Walk`).
    pub fn verify(&self) -> Result<(), Error> {
        let (manifest, opened_at, view) = {
            let state = self.state();
            (
                state.manifest.clone(),
                state.lies.clone(),
                state.view.for_background(),
            )
        };
        {
            let extents: Vec<(u8, u32)> = (manifest.files.iter())
                .filter(|file| {
                    file.kind() == FileKind::Pages && file.state() != FileState::Inherited
                })
                .map(|file| {
                    (
                        file.number() as u8,
                        (file.valid_len() / PAGE_SIZE as u64) as u32 - 1,
                    )
                })
                .collect();
            let owners: Vec<(u8, bool)> = (manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .map(|file| (file.number() as u8, file.state() != FileState::Inherited))
                .collect();
            let (table, lies) = read_table(&manifest.base, &*self.core, Arc::default())?;
            if lies != opened_at {
                return Err(Error::Damaged {
                    what: "the base lies at other places than it was opened at",
                });
            }
            // What the pins of the base hold is not free in its map. A
            // pin of the base that was released since cannot be read any
            // more: the map is then held only to leave nothing free that
            // is named.
            let standing = self.state().ledger.standing();
            let of_base: Vec<_> = (standing.iter())
                .filter(|(id, ..)| manifest.pins.iter().any(|pin| pin.id == *id))
                .map(|(_, pinned, lay)| (&**pinned, lay))
                .collect();
            let exact = of_base.len() == manifest.pins.len();
            let limit = self.core.options.file_places;
            let space = space_of(&table, &lies, &of_base, &owners, limit)?;
            check_free_map(
                &space,
                &manifest.base.free_map,
                &extents,
                &*self.core,
                exact,
            )?;
        }
        for page in view.numbers() {
            view.page(page)?;
        }
        // A number of the store's own that is in use holds a filler.
        let table = view.table();
        let highest = table.highest().map_or(0, range_of);
        for number in (0..=highest).filter_map(filler_number) {
            let Some(place) = table.place(number) else {
                continue;
            };
            let mut image = [0; PAGE_SIZE];
            self.core.read(place, &mut image)?;
            if image != filler(number, place)? {
                return Err(Error::Damaged {
                    what: "a page number of the store's own holds another image than its filler",
                });
            }
        }
        Ok(())
    }
}

/// The id of the file after `last`.
fn next_id(last: Option<FileId>) -> Result<FileId, Error> {
    let raw = last.map_or(0, FileId::get).checked_add(1);
    raw.and_then(FileId::new).ok_or(Error::Damaged {
        what: "the ids of the files of the log or of the journal are used up",
    })
}

/// Removes the files of the log and of the journal that `manifest` does
/// not name, which an open that did not end left, and the page files that
/// it does not name. Such a page file was made by a session that ended
/// before a manifest named it, and holds no image that anything durable
/// names (W4, W7): the store makes it again when it needs its places.
fn sweep(vfs: &dyn Vfs, dir: &Path, manifest: &Manifest) -> Result<(), Error> {
    let at = dir.join(files::PAGES_DIR);
    let entries = vfs
        .read_dir(&at)
        .map_err(io("listing a directory of a store"))?;
    for entry in entries {
        let Some(number) = files::page_file_number(&entry.name) else {
            continue;
        };
        let named = (manifest.files.iter())
            .any(|file| file.kind() == FileKind::Pages && file.number() == u32::from(number));
        if !named {
            (remove_if_present(vfs, &at.join(&entry.name)))
                .map_err(io("removing a page file that no manifest names"))?;
        }
    }
    for (sub, extension, kind) in [
        (LOG_DIR, "log", FileKind::Log),
        (JOURNAL_DIR, "jnl", FileKind::Journal),
    ] {
        let at = dir.join(sub);
        let entries = vfs
            .read_dir(&at)
            .map_err(io("listing a directory of a store"))?;
        for entry in entries {
            let named = numbered_id(&entry.name, extension).is_some_and(|id| {
                (manifest.files.iter()).any(|file| file.kind() == kind && file.number() == id.get())
            });
            if !named && numbered_id(&entry.name, extension).is_some() {
                (remove_if_present(vfs, &at.join(&entry.name)))
                    .map_err(io("removing what an open left"))?;
            }
        }
    }
    Ok(())
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.core.dir)
            .field("vfs", &self.core.vfs)
            .field("pool", &self.core.pool)
            .finish()
    }
}

#[cfg(test)]
mod tests;
