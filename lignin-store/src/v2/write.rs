//! What changes a store: a commit, a load of pages, and the sync of the
//! log.
//!
//! # Rules
//!
//! - **W1. A commit has happened when its group is in the log,** and not
//!   before: [`Store::commit`] appends the group that it was given, which
//!   is the one whole group of the commit after the last, and answers
//!   `Ok` only then. It makes nothing durable; [`Store::sync_log`] does.
//! - **W2. A commit that is answered as failed has not happened and never
//!   will.** The log takes the next commit once it has turned to another
//!   file, which the next commit asks for itself; until that can be made
//!   the commit is answered as not ready, with nothing taken.
//! - **W3. A commit adopts exactly the pages of the load it is given.**
//!   The entries of its group that adopt pages name what that load wrote,
//!   each page at its place, and nothing else; a group that adopts pages
//!   with no load is refused. The pages are in the newest state of the
//!   table once the commit has happened, and what the load was given and
//!   did not write is free again.
//! - **W4. The images of a load are durable before a commit can adopt
//!   them:** [`LoadSession::finish`] syncs the page files they lie in,
//!   and a page file that the store did not have is named by a durable
//!   manifest first.
//! - **W5. A sync that failed ends the session for every write.** After a
//!   sync of the log or of a page file that failed, the store takes no
//!   commit, no load and no write-back, and says why; reads go on.
//! - **W6. No lock is held over a sync.** The lock of what the store
//!   knows of itself is held over no call of the file layer, the lock of
//!   the log over an append and no more, and what replaces the manifest
//!   has a turn that is taken only by trying.

use std::{cell::Cell, collections::BTreeSet};

use lignin_format::{
    v2::{
        file::FileKind,
        manifest::{FileState, LiveFile, Manifest},
        Image, PageKind, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion,
};
use lignin_io::SyncItem;

use super::{
    error::{Error, Refusal},
    files::{install_manifest, io, Install, LOG_DIR, PAGES_DIR},
    image::held,
    ledger::SessionId,
    log::{group_facts, NotAppended},
    seam::{Load, Places},
    store::{Store, View},
};

/// How many images a load writes with one call at most.
const RUN: usize = 256;

/// A commit that has happened.
#[derive(Debug, Clone)]
pub struct Committed {
    /// The version of the commit.
    pub version: CommitVersion,
    /// The newest state of the store, which has the pages the commit
    /// adopted.
    pub view: View,
}

impl Store {
    /// Why the session takes no write any more, if it does not (W5).
    pub fn ended(&self) -> Option<&'static str> {
        let ended = self.state().ended;
        ended.or_else(|| self.log().ended())
    }

    /// The version of the last commit, and of the last that is known to
    /// be durable.
    pub fn versions(&self) -> (CommitVersion, CommitVersion) {
        let log = self.log();
        (log.last(), log.durable())
    }

    /// Ends the session for every write (W5).
    pub(super) fn end(&self, why: &'static str) {
        self.state().ended.get_or_insert(why);
    }

    /// The commit of `group`, which adopts the pages of `loaded` if it is
    /// given one (W1, W2, W3). On an error the load is whole.
    pub fn commit(&self, group: &[u8], loaded: Option<&Loaded<'_>>) -> Result<Committed, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        if self.log().needs_turn() {
            self.turn_log()?;
        }
        let session = match loaded {
            Some(loaded) => Some(loaded.session.get().ok_or(Error::NoSession)?),
            None => None,
        };
        let mut log = self.log();
        let facts = group_facts(group, log.last())?;
        {
            let state = self.state();
            let mut staged = match session {
                Some(session) => state.ledger.staged(session)?,
                None => Vec::new(),
            };
            let mut adopted = facts.adopted.clone();
            staged.sort_unstable_by_key(|adopted| (adopted.page, adopted.place));
            adopted.sort_unstable_by_key(|adopted| (adopted.page, adopted.place));
            if staged != adopted {
                return Err(Refusal::Adopted.into());
            }
        }
        match log.append(group, &facts) {
            Ok(()) => {}
            Err(NotAppended::Failed(error)) => return Err(Error::CommitFailed { error }),
            Err(NotAppended::Unsettled(error)) => return Err(Error::Unsettled { error }),
            Err(NotAppended::NeedsTurn) => {
                return Err(Error::NotReady {
                    why: "the log has to turn to another file",
                });
            }
            Err(NotAppended::Ended(why)) => return Err(Error::Ended { why }),
        }
        // The commit has happened.
        let mut state = self.state();
        if let (Some(loaded), Some(session)) = (loaded, session) {
            loaded.session.set(None);
            let table = state.ledger.adopt(session, facts.version)?;
            state.view = state.view.over(table);
        }
        Ok(Committed {
            version: facts.version,
            view: state.view.clone(),
        })
    }

    /// Makes every commit durable that has happened, and answers the
    /// version of the last (W5, W6).
    pub fn sync_log(&self) -> Result<CommitVersion, Error> {
        let _one = (self.sync_turn.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(ticket) = self.log().begin_sync()? else {
            return Ok(self.log().durable());
        };
        let result = ticket.run();
        self.log().end_sync(ticket, result)
    }

    /// Turns the log to another file (W2): a manifest that names the file
    /// before closed, at the length of its groups, and the next one open.
    pub(super) fn turn_log(&self) -> Result<(), Error> {
        let not_ready = Error::NotReady {
            why: "the log could not turn to another file yet",
        };
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(not_ready);
        };
        let (mut next, live) = {
            let mut log = self.log();
            let next = log.next_file()?;
            let live = log.live(Some(&next));
            (next, live)
        };
        let vfs = &*self.core.vfs;
        let log_dir = self.core.dir.join(LOG_DIR);
        let named = live.and_then(|live| {
            (vfs.sync_together(&[SyncItem::Data(next.handle()), SyncItem::Dir(&log_dir)]))
                .map_err(io("syncing a file of the log"))?;
            Ok(live)
        });
        let live = match named {
            Ok(live) => live,
            Err(_) => {
                self.log().unmade(next);
                return Err(not_ready);
            }
        };
        next.synced();
        let manifest = {
            let state = self.state();
            let mut files = live;
            files.extend(
                (state.manifest.files.iter())
                    .filter(|file| file.kind() != FileKind::Log)
                    .cloned(),
            );
            Manifest {
                last_log: Some(next.id()),
                files,
                ..state.manifest.clone()
            }
        };
        match install_manifest(vfs, &self.core.dir, &manifest) {
            Ok(()) => {
                self.log().turned(next);
                self.state().manifest = manifest;
                Ok(())
            }
            Err(Install::NotMade(_)) => {
                self.log().unmade(next);
                Err(not_ready)
            }
            Err(Install::InDoubt(error)) => {
                self.end("a replacement of the manifest is in doubt");
                Err(error)
            }
        }
    }

    /// Has a durable manifest name every page file of `files` (W4).
    pub(super) fn name_page_files(&self, files: &BTreeSet<u8>) -> Result<(), Error> {
        let names = |manifest: &Manifest, file: u8| {
            (manifest.files.iter())
                .any(|live| live.kind() == FileKind::Pages && live.number() == u32::from(file))
        };
        let missing: Vec<u8> = {
            let state = self.state();
            (files.iter().copied())
                .filter(|file| !names(&state.manifest, *file))
                .collect()
        };
        if missing.is_empty() {
            return Ok(());
        }
        let not_ready = Error::NotReady {
            why: "a page file could not be named by the manifest yet",
        };
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(not_ready);
        };
        // The files and their names are durable before the manifest names
        // them.
        let vfs = &*self.core.vfs;
        let pages_dir = self.core.dir.join(PAGES_DIR);
        for file in &missing {
            if let Err(error) = self.core.own(*file)?.sync() {
                self.end("a sync of a page file failed");
                return Err(io("syncing a page file")(error));
            }
        }
        (vfs.sync_dir(&pages_dir)).map_err(|_| Error::NotReady {
            why: "a page file could not be named by the manifest yet",
        })?;
        let manifest = {
            let state = self.state();
            let mut files = Vec::with_capacity(state.manifest.files.len() + missing.len());
            let mut added = Vec::new();
            for file in &missing {
                added.push(
                    LiveFile::new(
                        FileKind::Pages,
                        FileState::Open,
                        u32::from(*file),
                        PAGE_SIZE as u64,
                    )
                    .map_err(Error::File)?,
                );
            }
            // The files of the log, the page files by their numbers, the
            // files of the journal.
            files.extend(
                (state.manifest.files.iter())
                    .filter(|file| file.kind() == FileKind::Log)
                    .cloned(),
            );
            let mut pages: Vec<LiveFile> = (state.manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .cloned()
                .chain(added)
                .collect();
            pages.sort_unstable_by_key(LiveFile::number);
            files.extend(pages);
            files.extend(
                (state.manifest.files.iter())
                    .filter(|file| file.kind() == FileKind::Journal)
                    .cloned(),
            );
            Manifest {
                files,
                ..state.manifest.clone()
            }
        };
        match install_manifest(vfs, &self.core.dir, &manifest) {
            Ok(()) => {
                self.state().manifest = manifest;
                Ok(())
            }
            Err(Install::NotMade(_)) => Err(not_ready),
            Err(Install::InDoubt(error)) => {
                self.end("a replacement of the manifest is in doubt");
                Err(error)
            }
        }
    }

    /// Begins a load: pages that a commit adopts once they are written and
    /// durable (W3, W4).
    pub fn load(&self) -> Result<LoadSession<'_>, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let session = self.state().ledger.begin()?;
        Ok(LoadSession {
            store: self,
            session: Some(session),
            run: Vec::new(),
            run_at: None,
            waiting: Vec::new(),
            files: BTreeSet::new(),
        })
    }
}

/// A load into an open store: it is given page numbers and places, writes
/// the images of its pages, and ends as a [`Loaded`] that a commit adopts.
/// A load that is dropped leaves nothing: what it was given is free again.
#[derive(Debug)]
pub struct LoadSession<'s> {
    store: &'s Store,
    session: Option<SessionId>,
    /// The images that wait to be written, which lie one behind the other
    /// from `run_at` on, and their pages.
    run: Vec<u8>,
    run_at: Option<Place>,
    waiting: Vec<(PageNumber, Place)>,
    /// The page files the load wrote into.
    files: BTreeSet<u8>,
}

impl LoadSession<'_> {
    fn session(&self) -> Result<SessionId, Error> {
        self.session.ok_or(Error::NoSession)
    }

    /// Writes the images that wait.
    fn flush(&mut self) -> Result<(), Error> {
        let Some(at) = self.run_at.take() else {
            return Ok(());
        };
        let session = self.session()?;
        let written = self.store.core.own(at.file())?.write(at, &self.run);
        self.run.clear();
        let waiting = std::mem::take(&mut self.waiting);
        written.map_err(io("writing the pages of a load"))?;
        self.files.insert(at.file());
        let mut state = self.store.state();
        for (page, place) in waiting {
            state.ledger.wrote(session, page, place)?;
        }
        Ok(())
    }
}

impl<'s> LoadSession<'s> {
    /// Ends the load: its images are written and durable (W4), and a
    /// commit can adopt them.
    pub fn finish(mut self) -> Result<Loaded<'s>, Error> {
        self.flush()?;
        self.store.name_page_files(&self.files)?;
        for file in &self.files {
            if let Err(error) = self.store.core.own(*file)?.sync() {
                self.store.end("a sync of a page file failed");
                return Err(io("syncing a page file")(error));
            }
        }
        Ok(Loaded {
            store: self.store,
            session: Cell::new(self.session.take()),
        })
    }
}

impl Places for LoadSession<'_> {
    fn number(&mut self) -> Result<PageNumber, Error> {
        let session = self.session()?;
        self.store.state().ledger.number(session)
    }

    fn place(&mut self) -> Result<Place, Error> {
        let session = self.session()?;
        self.store.state().ledger.place(session)
    }
}

impl Load for LoadSession<'_> {
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), Error> {
        let session = self.session()?;
        match held(image, page, place) {
            Err(fault) => return Err(Refusal::Image { page, place, fault }.into()),
            Ok(PageKind::FlatLeaf | PageKind::FlatBranch) => {
                return Err(Refusal::FlatInLoad { page }.into());
            }
            Ok(_) => {}
        }
        self.store
            .state()
            .ledger
            .check_write(session, page, place)?;
        if self.waiting.iter().any(|(waits, _)| *waits == page) {
            return Err(Refusal::PageTwice { page }.into());
        }
        if self.waiting.iter().any(|(_, at)| *at == place) {
            return Err(Refusal::PlaceTwice { place }.into());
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
        self.waiting.push((page, place));
        Ok(())
    }
}

impl Drop for LoadSession<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = self.store.state().ledger.drop_session(session);
        }
    }
}

/// The pages of a load that ended, for a commit to adopt. Dropped without
/// a commit, it leaves nothing: its places are free again.
#[derive(Debug)]
pub struct Loaded<'s> {
    store: &'s Store,
    session: Cell<Option<SessionId>>,
}

impl Loaded<'_> {
    /// How many pages a commit adopts with it.
    pub fn pages(&self) -> usize {
        let Some(session) = self.session.get() else {
            return 0;
        };
        (self.store.state().ledger.staged(session)).map_or(0, |staged| staged.len())
    }
}

impl Drop for Loaded<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = self.store.state().ledger.drop_session(session);
        }
    }
}

#[cfg(test)]
mod tests;
