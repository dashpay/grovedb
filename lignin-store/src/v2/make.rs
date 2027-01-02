//! The making of a store from pages alone.
//!
//! A store is made in a directory that holds nothing: [`Making`] takes the
//! images of its pages as a load does, and its end writes the table, the
//! free map and the first manifest, which is the store's first base. No
//! commit is part of it.
//!
//! # Rules
//!
//! - **MK1. A making starts in a directory that holds nothing,** or makes
//!   one. Its first durable act is the marker, a file that says a making
//!   is under way.
//! - **MK2. Until the manifest is durable the directory is no store.** An
//!   open refuses it by name.
//! - **MK3. The manifest is the last thing a making makes durable:** the
//!   page files with every image, the pages of the table and of the free
//!   map, the first file of the log and of the journal, and the names of
//!   all of them and of the directories they lie in, are durable before
//!   the manifest is given its name.
//! - **MK4. A making clears a directory only where the marker is there,
//!   no manifest is, and everything in it is what a making writes.** It
//!   removes those files and nothing else. Whatever else a directory
//!   holds, a making refuses it by name, and removes and writes nothing
//!   in it: a store, a store whose manifest does not read or was taken
//!   away, and what is no store's at all. The one thing such a directory
//!   can have been given is the lock file of MK6.
//! - **MK5. Once the manifest is durable it counts,** and the marker
//!   means nothing: the open that finds both removes the marker.
//! - **MK6. A making locks the directory before it makes or clears
//!   anything else in it, and looks at it again under the lock.** Only a
//!   directory that the look found to hold nothing, or what a making
//!   left, is locked at all. The lock is taken in the lock file that the
//!   directory listed, and none is made where it listed one. Where it
//!   listed none, one is made: the lock file is the first thing a making
//!   makes. Under the lock the directory has to list the lock file as a
//!   file, the lock has to be on that file, and what the directory holds
//!   is decided anew. A directory that someone else changed between the
//!   look and the lock is refused then, and where it listed no lock file
//!   it keeps the empty one that was made: a lock file that is removed
//!   while something may lock it by its name excludes nobody.
//! - **MK7. The store of a checkpoint is made by the same steps, with
//!   links in place of pages.** It stands on a pin of the store it is
//!   made of ([`Store::checkpoint`]). Every page file of that store is
//!   linked under its number and listed as inherited, with the length
//!   that the state of the pin needs of it, which is durable; the table
//!   of the pin is the table of its base; it has no page of its own and
//!   so no free map; and its manifest names the pin. Its first file of
//!   the log holds the groups of the commits above the one that the
//!   state covers, up to the commit it is made at, and the manifest names
//!   that file closed at its whole length: a group that is not whole
//!   there refuses the store. The links, the
//!   first file of the log and of the journal and their names are
//!   durable before the manifest is given its name (MK3), so what a crash
//!   leaves of the making is no store (MK2) and a making clears it (MK4).
//!   Behind the manifest one step is left, and it is the last: the
//!   markers of the pins it stands on are given their names in it
//!   ([`mark`], MR2). A directory with the manifest and
//!   without them is a store that never opens, which no making clears:
//!   it is to be removed.
//! - **MK8. Where the file system makes no link from the store to the
//!   directory of the checkpoint, the store of the checkpoint is made of
//!   copies and stands on no pin.** The link of the first page file says
//!   so, where it is refused as one that crosses devices, that is not
//!   supported or that is not permitted; and a state that lies in no
//!   page file has nothing to link. Every page that the state names is
//!   written where it lies in the store, in a file of the same number
//!   that the new store writes; the base of the state is laid out anew
//!   in those files, with its free map; and the manifest names no pin.
//!   What is durable before the manifest is what MK3 says. No marker
//!   gets a second name: the pin of the call holds the places while they
//!   are copied, and the store that made it releases it at its next
//!   look. A backup is made so wherever its directory lies
//!   ([`Store::backup`]): no link is asked for.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    v2::{
        file::{FileHeader, FileKind},
        journal,
        log::{self, LogStart, FIRST_ITEM_OFFSET},
        manifest::{Base, FileState, LiveFile, Manifest, Position},
        Counter, Epoch, Image, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion, FileId,
};
use lignin_io::{Create, OpenMode, SyncItem, Vfs, VfsFile, VfsLock};

use super::{
    base::{lay_out, Lies, ReadPlace},
    error::{Error, Refusal},
    files::{
        self, install_manifest, io, numbered_name, remove_if_present, survey, survey_locked, Found,
        Install, LockName, Own, CHANGED, JOURNAL_DIR, LOG_DIR, MARKER, MARKER_TEXT,
        NO_MANIFEST_FILE, PAGES_DIR,
    },
    image::held,
    mark,
    rules::{Rule, Rules},
    seam::{Load, Places},
    space::{PlaceState, Space},
    store::{Options, Store},
    table::{filler, filler_number, range_of, reserved, Edit, Head, Table},
};

/// What a store that is made begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct First {
    /// The version of the store: the first commit has the next one.
    pub covers: CommitVersion,
    /// The identity counter.
    pub counter: Counter,
    /// The root of the flat tree, a page of the making, or `None` for a
    /// store with no flat page.
    pub flat_root: Option<PageNumber>,
}

/// What the store of a checkpoint is made of: the pin it stands on, the
/// state that the pin holds, and the page files of the store that the
/// pin is of.
#[derive(Debug)]
pub(crate) struct StandsOn<'a> {
    /// The directory of the store that the checkpoint is made of.
    pub(crate) from: &'a Path,
    /// The id of the pin.
    pub(crate) pin: u64,
    /// The state that the pin holds.
    pub(crate) table: &'a Table,
    /// The places of the directory pages of that state's table.
    pub(crate) directory: &'a [Place],
    /// The page files of that store, each with the length that the state
    /// needs of it.
    pub(crate) files: &'a [(u8, u64)],
    /// How many pins that store stands on itself: the markers behind the
    /// pin's own.
    pub(crate) behind: usize,
    /// The groups of the commits above the one that the state covers, up
    /// to the commit that the checkpoint is made at, one behind the
    /// other.
    pub(crate) groups: &'a [u8],
    /// Whether the page files are linked where the file system makes the
    /// links. Without it the pages are copied wherever the directory
    /// lies: a backup.
    pub(crate) links: bool,
}

/// How many images a making writes with one call at most.
const RUN: usize = 256;

/// Whether a link that was refused with `kind` is one that the file
/// system does not make from the one path to the other at all: the two
/// are on different file systems, or theirs has no links.
fn no_links(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::CrossesDevices | ErrorKind::Unsupported | ErrorKind::PermissionDenied
    )
}

/// A store that is being made: its pages are written, and nothing names
/// them until [`Making::finish`].
pub struct Making {
    vfs: Arc<dyn Vfs>,
    dir: PathBuf,
    options: Options,
    lock: Box<dyn VfsLock>,
    files: Vec<Own>,
    space: Space,
    edit: Edit,
    /// The next number to give out: every number below it was given.
    next: u32,
    /// The highest page that was written.
    highest: Option<PageNumber>,
    /// The last place that was given out.
    last: Option<Place>,
    /// Images that follow one another from `run_at` on and are not
    /// written yet.
    run: Vec<u8>,
    run_at: Option<Place>,
}

impl std::fmt::Debug for Making {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Making")
            .field("dir", &self.dir)
            .field("numbers", &(self.next - 1))
            .field("last", &self.last)
            .finish()
    }
}

impl Making {
    /// Begins the making of a store in `dir` (MK1, MK4, MK6).
    pub(crate) fn begin(vfs: Arc<dyn Vfs>, dir: &Path, options: Options) -> Result<Self, Error> {
        let refuse = |found: Found| match found {
            Found::Store { file: true, .. } => Error::Exists,
            Found::Store { file: false, .. } => Error::Damaged {
                what: NO_MANIFEST_FILE,
            },
            Found::Foreign(name) => Error::NotAMaking { name },
            Found::Nothing | Found::Empty | Found::Unfinished { .. } => {
                Error::Damaged { what: CHANGED }
            }
        };
        let (found, listed) = survey(&*vfs, dir)?;
        let listed = match found {
            Found::Nothing => {
                vfs.create_dir(dir)
                    .map_err(io("making the directory of a store"))?;
                if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                    (vfs.sync_dir(parent))
                        .map_err(io("syncing the name of the directory of a store"))?;
                }
                LockName::Missing
            }
            Found::Empty | Found::Unfinished { .. } => listed,
            other => return Err(refuse(other)),
        };
        let lock = files::lock(&*vfs, dir, listed)?;
        // Under the lock the directory is looked at again: what is cleared
        // is what is there now, and the lock is the lock of that.
        let Some(found) = survey_locked(&*vfs, dir, &*lock)? else {
            return Err(Error::Damaged { what: CHANGED });
        };
        match found {
            Found::Empty => {
                let marker = (vfs.open(&dir.join(MARKER), OpenMode::Write(Create::New)))
                    .map_err(io("making the marker of a making"))?;
                (marker.write_at(MARKER_TEXT, 0))
                    .and_then(|()| marker.sync_all())
                    .map_err(io("writing the marker of a making"))?;
            }
            Found::Unfinished { files, dirs } => {
                for path in &files {
                    (remove_if_present(&*vfs, path))
                        .map_err(io("clearing what an unfinished making left"))?;
                }
                for path in &dirs {
                    match vfs.remove_dir(path) {
                        Err(error) if error.kind() != ErrorKind::NotFound => {
                            return Err(io("clearing what an unfinished making left")(error));
                        }
                        _ => {}
                    }
                }
            }
            other => return Err(refuse(other)),
        }
        vfs.sync_dir(dir)
            .map_err(io("syncing the marker of a making"))?;
        // The directories of the store are made once the marker is
        // durable, and their names are durable before a page is written:
        // the name of the manifest is then the only name of the store's
        // directory that the end of the making has to make durable.
        for name in [PAGES_DIR, LOG_DIR, JOURNAL_DIR] {
            (vfs.create_dir(&dir.join(name))).map_err(io("making a directory of a store"))?;
        }
        vfs.sync_dir(dir)
            .map_err(io("syncing the directories of a making"))?;
        let table = Table::empty(Arc::default());
        Ok(Self {
            edit: Edit::of(&table),
            space: Space::new(options.file_places),
            vfs,
            dir: dir.to_path_buf(),
            options,
            lock,
            files: Vec::new(),
            next: 1,
            highest: None,
            last: None,
            run: Vec::new(),
            run_at: None,
        })
    }

    fn rules(&self) -> Rules {
        self.options.rules
    }

    /// The page file `file`, made if the making has not written to it yet.
    fn file(&mut self, file: u8) -> Result<&Own, Error> {
        while self.files.len() < usize::from(file) {
            let number = self.files.len() as u8 + 1;
            self.files.push(Own::create(&*self.vfs, &self.dir, number)?);
        }
        Ok(&self.files[usize::from(file) - 1])
    }

    /// Writes the images that wait.
    fn flush(&mut self) -> Result<(), Error> {
        let Some(at) = self.run_at.take() else {
            return Ok(());
        };
        let run = std::mem::take(&mut self.run);
        let written = self.file(at.file())?.write(at, &run);
        self.run = run;
        self.run.clear();
        written.map_err(io("writing the pages of a making"))
    }

    /// Writes one page of the store's own at its place.
    fn write_own(&mut self, place: Place, image: &Image) -> Result<(), Error> {
        (self.file(place.file())?.write(place, image))
            .map_err(io("writing a page of the first base"))
    }

    /// Ends the making: the store is made when this returns `Ok`, and not
    /// before (MK2, MK3).
    pub fn finish(mut self, first: First) -> Result<Store, Error> {
        if let Some(root) = first.flat_root
            && self.edit.place(root).is_none()
        {
            return Err(Refusal::NoSuchPage { page: root }.into());
        }
        self.flush()?;
        // What the making was given and did not write is free.
        let unwritten: Vec<Place> = self.space.places(PlaceState::Held).collect();
        for place in unwritten {
            (self.space.change(place, PlaceState::Held, PlaceState::Free))
                .map_err(Error::Misplaced)?;
        }
        // Every directory range below the one of the highest page has a
        // filler.
        let mut edit = std::mem::replace(&mut self.edit, Edit::of(&Table::empty(Arc::default())));
        for range in 0..self.highest.map_or(0, range_of) {
            let number = filler_number(range).ok_or(Error::NoNumber)?;
            let place = self.space.lowest_free(None).ok_or(Error::NoPlace)?;
            (self
                .space
                .change(place, PlaceState::Free, PlaceState::Taken))
            .map_err(Error::Misplaced)?;
            self.write_own(place, &filler(number, place)?)?;
            edit.set(number, Some(place));
        }
        let head = Head {
            epoch: Epoch::FIRST,
            covers: first.covers,
            counter: first.counter,
            flat_root: first.flat_root,
        };
        let table = edit.finish(head, Arc::from([]), 0);
        let (lies, pages) = lay_out(&table, &mut self.space, None)?;
        for page in &pages {
            self.write_own(page.place, &page.image)?;
        }
        let one = FileId::MIN;
        let manifest = self.manifest(&table, &lies, one)?;
        let install = |making: &Self| match install_manifest(&*making.vfs, &making.dir, &manifest) {
            Ok(()) => Ok(()),
            Err(Install::NotMade(error) | Install::InDoubt(error)) => Err(error),
        };
        if !self.rules().holds(Rule::ManifestLast) {
            // The defect: the manifest has its name before the pages it
            // names are durable.
            install(&self)?;
        }
        let log = self.start(LOG_DIR, numbered_name(one, "log"), |out| {
            let header = FileHeader::new(FileKind::Log, one.get())?;
            let start = LogStart {
                base: 0,
                after: first.covers,
            };
            log::write_file_start(&header, &start, out)
        })?;
        let journal = self.start(JOURNAL_DIR, numbered_name(one, "jnl"), |out| {
            journal::write_file_start(&FileHeader::new(FileKind::Journal, one.get())?, out)
        })?;
        let (pages_dir, log_dir, journal_dir) = (
            self.dir.join(PAGES_DIR),
            self.dir.join(LOG_DIR),
            self.dir.join(JOURNAL_DIR),
        );
        let mut syncs: Vec<SyncItem<'_>> = (self.files.iter())
            .map(|file| SyncItem::Data(file.handle()))
            .collect();
        syncs.extend([
            SyncItem::Data(&*log),
            SyncItem::Data(&*journal),
            SyncItem::Dir(&pages_dir),
            SyncItem::Dir(&log_dir),
            SyncItem::Dir(&journal_dir),
        ]);
        (self.vfs.sync_together(&syncs)).map_err(io("syncing the files of a making"))?;
        drop((log, journal));
        if self.rules().holds(Rule::ManifestLast) {
            install(&self)?;
        }
        // The store is made. The marker means nothing from here on, and an
        // open removes one that is left.
        let Self {
            vfs,
            dir,
            options,
            lock,
            files,
            ..
        } = self;
        drop(files);
        Store::open_locked(vfs, &dir, options, lock)
    }

    /// Ends the making as that of the store of a checkpoint (MK7, MK8):
    /// the store is made when this returns `Ok`, and not before. Nothing
    /// was written into the making. It stands on the pin of `on` where
    /// the page files of `on` are linked, and on none where the pages of
    /// the state are copied, which are read through `read`.
    /// `marker` is the guard that the making holds alone on the marker of
    /// the pin: it is let go of once the marker has its name here, or
    /// once the copy is durable, so that the store can be opened and the
    /// pin of a copy released.
    pub(crate) fn finish_on(
        mut self,
        on: &StandsOn<'_>,
        read: &dyn ReadPlace,
        marker: Box<dyn VfsLock>,
    ) -> Result<Store, Error> {
        let pages_dir = self.dir.join(PAGES_DIR);
        // Its own base, where the pages are copied.
        let copied = match on.links && self.link(on)? {
            true => None,
            false => Some(self.copy(on, read)?),
        };
        let names_last = self.rules().holds(Rule::NamesLast);
        if copied.is_none() && !names_last {
            // The defect: the checkpoint has the names of its markers
            // before it is a store.
            mark::name_in(&*self.vfs, on.from, on.pin, on.behind, &self.dir)?;
        }
        let one = FileId::MIN;
        let head = on.table.head();
        let log_start = FIRST_ITEM_OFFSET;
        let journal_start = FileHeader::ENCODED_LEN as u64;
        // The file of the log ends where its groups end, and is named
        // so: a reader holds it to that length.
        let log_len = log_start + on.groups.len() as u64;
        let mut live = vec![
            LiveFile::new(FileKind::Log, FileState::Closed, one.get(), log_len)
                .map_err(Error::File)?,
        ];
        match &copied {
            None => {
                for &(file, len) in on.files {
                    live.push(
                        LiveFile::new(FileKind::Pages, FileState::Inherited, u32::from(file), len)
                            .map_err(Error::File)?,
                    );
                }
            }
            Some(_) => {
                for file in self.space.own_files() {
                    let pages = u64::from(self.space.taken_extent(file)) + 1;
                    let len = pages * PAGE_SIZE as u64;
                    live.push(
                        LiveFile::new(FileKind::Pages, FileState::Open, u32::from(file), len)
                            .map_err(Error::File)?,
                    );
                }
            }
        }
        live.push(
            LiveFile::new(FileKind::Journal, FileState::Open, one.get(), journal_start)
                .map_err(Error::File)?,
        );
        let (directory, free_map) = match &copied {
            // It has no page of its own, so no file with a free map.
            None => (on.directory.to_vec(), Vec::new()),
            Some(lies) => (lies.directory.clone(), lies.free_map.clone()),
        };
        let manifest = Manifest {
            last_log: Some(one),
            last_journal: Some(one),
            base: Base {
                epoch: head.epoch,
                covers: head.covers,
                counter: head.counter,
                flat_root: head.flat_root,
                pages: on.table.highest(),
                log: Position {
                    file: one,
                    offset: log_start,
                },
                journal: Position {
                    file: one,
                    offset: journal_start,
                },
                directory,
                free_map,
                moved: on.table.moved_nodes().to_vec(),
            },
            stands_on: copied.is_none().then_some(on.pin),
            pins: Vec::new(),
            files: live,
        };
        let log = self.start(LOG_DIR, numbered_name(one, "log"), |out| {
            let header = FileHeader::new(FileKind::Log, one.get())?;
            let start = LogStart {
                base: 0,
                after: head.covers,
            };
            log::write_file_start(&header, &start, out)?;
            out.extend_from_slice(on.groups);
            Ok(())
        })?;
        let journal = self.start(JOURNAL_DIR, numbered_name(one, "jnl"), |out| {
            journal::write_file_start(&FileHeader::new(FileKind::Journal, one.get())?, out)
        })?;
        let (log_dir, journal_dir) = (self.dir.join(LOG_DIR), self.dir.join(JOURNAL_DIR));
        // What the linked files hold of the state is durable in the store
        // they are of, and their names here are not yet. The files of a
        // copy are written here, and nothing of them is durable.
        let own_synced = self.rules().holds(Rule::CopySynced);
        let mut syncs: Vec<SyncItem<'_>> = (self.files.iter())
            .filter(|_| own_synced)
            .map(|file| SyncItem::Data(file.handle()))
            .collect();
        syncs.extend([
            SyncItem::Data(&*log),
            SyncItem::Data(&*journal),
            SyncItem::Dir(&pages_dir),
            SyncItem::Dir(&log_dir),
            SyncItem::Dir(&journal_dir),
        ]);
        (self.vfs.sync_together(&syncs)).map_err(io("syncing the files of a checkpoint"))?;
        drop((log, journal));
        match install_manifest(&*self.vfs, &self.dir, &manifest) {
            Ok(()) => {}
            Err(Install::NotMade(error) | Install::InDoubt(error)) => return Err(error),
        }
        if copied.is_none() && names_last {
            // The markers get their names here, last and by one rename:
            // until then the directory holds no pin (MR2).
            mark::name_in(&*self.vfs, on.from, on.pin, on.behind, &self.dir)?;
        }
        drop(marker);
        let Self {
            vfs,
            dir,
            options,
            lock,
            files,
            ..
        } = self;
        drop(files);
        Store::open_locked(vfs, &dir, options, lock)
    }

    /// Links the page files of `on` into the making, each under its
    /// number. `false` where the file system makes no link from that
    /// store to here, or the state lies in no page file: nothing is
    /// linked then (MK8).
    fn link(&self, on: &StandsOn<'_>) -> Result<bool, Error> {
        let pages_dir = self.dir.join(PAGES_DIR);
        let from = on.from.join(PAGES_DIR);
        for (linked, &(file, _)) in on.files.iter().enumerate() {
            let name = files::page_file_name(file);
            match (self.vfs).hard_link(&from.join(&name), &pages_dir.join(&name)) {
                Ok(()) => {}
                Err(error) if linked == 0 && no_links(error.kind()) => return Ok(false),
                Err(error) => return Err(io("linking a page file into a checkpoint")(error)),
            }
        }
        Ok(!on.files.is_empty())
    }

    /// Copies the pages that the state of `on` names into the making,
    /// each to the place it lies at, and lays the base of that state out
    /// in the files that this made (MK8). Answered is where the base
    /// lies. Nothing of it is durable.
    fn copy(&mut self, on: &StandsOn<'_>, read: &dyn ReadPlace) -> Result<Lies, Error> {
        // In the order of the places: one file behind the other, and the
        // pages that follow one another with one write.
        let mut places: Vec<Place> = on.table.pages().map(|(_, place)| place).collect();
        places.sort_unstable();
        let mut image = [0; PAGE_SIZE];
        for place in places {
            read.read(place, &mut image)?;
            (self
                .space
                .change(place, PlaceState::Free, PlaceState::Taken))
            .map_err(|_| Error::Damaged {
                what: "the state names one place twice",
            })?;
            let follows = self.run_at.is_some_and(|at| {
                at.file() == place.file()
                    && u64::from(at.index()) + (self.run.len() / PAGE_SIZE) as u64
                        == u64::from(place.index())
            });
            if !follows || self.run.len() >= RUN * PAGE_SIZE {
                self.flush()?;
                self.run_at = Some(place);
            }
            self.run.extend_from_slice(&image);
        }
        self.flush()?;
        // A file below one that holds a page was made with it, and is
        // the store's own with nothing in it.
        for file in 1..=self.files.len() {
            self.space.add_file(file as u8, true);
        }
        let (lies, pages) = lay_out(on.table, &mut self.space, None)?;
        for page in &pages {
            self.write_own(page.place, &page.image)?;
        }
        Ok(lies)
    }

    /// Makes the first file of the log or of the journal, with what
    /// `start` writes as its beginning. Neither it nor its name is durable.
    fn start(
        &self,
        dir: &str,
        name: String,
        start: impl FnOnce(&mut Vec<u8>) -> Result<(), lignin_format::v2::Error>,
    ) -> Result<Box<dyn VfsFile>, Error> {
        let mut bytes = Vec::new();
        start(&mut bytes).map_err(Error::File)?;
        let path = self.dir.join(dir).join(name);
        let file = (self.vfs.open(&path, OpenMode::Append(Create::New)))
            .map_err(io("making a file of the log or of the journal"))?;
        file.append(&bytes)
            .map_err(io("writing the start of a file"))?;
        Ok(file)
    }

    /// The first manifest: the base of `table`, which lies in `lies`.
    fn manifest(&self, table: &Table, lies: &Lies, one: FileId) -> Result<Manifest, Error> {
        let head = table.head();
        let log_start = FIRST_ITEM_OFFSET;
        let journal_start = FileHeader::ENCODED_LEN as u64;
        let mut files = vec![
            LiveFile::new(FileKind::Log, FileState::Open, one.get(), log_start)
                .map_err(Error::File)?,
        ];
        for file in self.space.own_files() {
            let pages = u64::from(self.space.taken_extent(file)) + 1;
            let len = pages * PAGE_SIZE as u64;
            files.push(
                LiveFile::new(FileKind::Pages, FileState::Open, u32::from(file), len)
                    .map_err(Error::File)?,
            );
        }
        files.push(
            LiveFile::new(FileKind::Journal, FileState::Open, one.get(), journal_start)
                .map_err(Error::File)?,
        );
        Ok(Manifest {
            last_log: Some(one),
            last_journal: Some(one),
            base: Base {
                epoch: head.epoch,
                covers: head.covers,
                counter: head.counter,
                flat_root: head.flat_root,
                pages: table.highest(),
                log: Position {
                    file: one,
                    offset: log_start,
                },
                journal: Position {
                    file: one,
                    offset: journal_start,
                },
                directory: lies.directory.clone(),
                free_map: lies.free_map.clone(),
                moved: Vec::new(),
            },
            stands_on: None,
            pins: Vec::new(),
            files,
        })
    }
}

impl Places for Making {
    fn number(&mut self) -> Result<PageNumber, Error> {
        let mut number = PageNumber::new(self.next).ok_or(Error::NoNumber)?;
        // A number of the store's own is given to nobody.
        if reserved(number) {
            number = PageNumber::new(self.next.checked_add(1).ok_or(Error::NoNumber)?)
                .ok_or(Error::NoNumber)?;
        }
        self.next = number.get().checked_add(1).ok_or(Error::NoNumber)?;
        Ok(number)
    }

    fn place(&mut self) -> Result<Place, Error> {
        let place = self.space.lowest_free(self.last).ok_or(Error::NoPlace)?;
        (self.space.change(place, PlaceState::Free, PlaceState::Held)).map_err(Error::Misplaced)?;
        self.last = Some(place);
        Ok(place)
    }
}

impl Load for Making {
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), Error> {
        if page.get() >= self.next || reserved(page) {
            return Err(Refusal::ForeignPage { page }.into());
        }
        if self.edit.place(page).is_some() {
            return Err(Refusal::PageTwice { page }.into());
        }
        match self.space.state(place) {
            PlaceState::Held => {}
            PlaceState::Taken => return Err(Refusal::PlaceTwice { place }.into()),
            PlaceState::Free => return Err(Refusal::ForeignPlace { place }.into()),
        }
        // A making takes a page of every kind that has a number.
        if let Err(fault) = held(image, page, place) {
            return Err(Refusal::Image { page, place, fault }.into());
        }
        let follows = self.run_at.is_some_and(|at| {
            at.file() == place.file()
                && u64::from(at.index()) + (self.run.len() / PAGE_SIZE) as u64
                    == u64::from(place.index())
        });
        if !follows || self.run.len() >= RUN * PAGE_SIZE {
            self.flush()?;
            self.run_at = Some(place);
        }
        self.run.extend_from_slice(image);
        (self
            .space
            .change(place, PlaceState::Held, PlaceState::Taken))
        .map_err(Error::Misplaced)?;
        self.edit.set(page, Some(place));
        self.highest = self.highest.max(Some(page));
        Ok(())
    }
}
