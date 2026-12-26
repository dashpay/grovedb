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
//! - **W7. A write-back is made in one order** ([`WriteSession::carry_out`]):
//!   the log is durable up to the commit it covers; its images are
//!   written; the page files they lie in are durable, and named by a
//!   durable manifest; its record is appended to the journal; the journal
//!   is durable. Before the record is durable nothing names the images: a
//!   crash leaves them in places that are free.
//! - **W8. A write-back whose images or whose record could not be written
//!   is not made:** its places are free again, nothing names its images,
//!   and it is made again at a later turn. Where a sync was refused, or
//!   whether the record is in force is not known, the session has ended
//!   (W5).
//! - **W9. The hand-over publishes the write-back's epoch**
//!   ([`Made::hand_over`]): the newest state of the table has its pages
//!   with those that commits adopted since, and a place it replaced is
//!   free once no view that is held names it.
//! - **W10. A base is the table as its last record left it,** without
//!   the pages that commits adopted since, whose groups bring them
//!   ([`Store::base`]). Its free map is made from what that table and the
//!   base's own pages name, and from nothing else that the running store
//!   holds. Its pages are durable before the manifest names them, and the
//!   manifest is replaced whole. Until that manifest is durable the base
//!   before is in force and loses nothing: its pages stay where they
//!   are, and the journal's file behind it stays. Once it is, the journal
//!   goes on in a file of its own, and the files of the log whose every
//!   commit a record covers are named no more.
//! - **W13. A replacement of the manifest that did not end is settled,
//!   and ends no session.** Where the rename of a new manifest or the
//!   sync of its name was refused, it is not known which of the two a
//!   crash would leave. Both stay whole, with everything either names:
//!   the files of the log and of the journal of both, and the pages of
//!   both bases. And nothing is written that only one of the two would
//!   bring back. No other replacement is made: every call that replaces
//!   the manifest has the turn and settles the doubt first. No record is
//!   appended to the journal: a write-back is carried out with the turn.
//!   No group is appended to a file of the log that one of the two
//!   closes: a turn in doubt leaves the log closed to groups. No page is
//!   adopted from a page file that only one of the two names: a load
//!   ends only once the manifest in force names its files. A commit, the
//!   beginning and the end of a load, the beginning of a write-back and
//!   its carrying out, a base and a cut of the log that find the doubt
//!   settle it first, and where it cannot be settled each is answered as
//!   not ready, with nothing taken. A load that was begun goes on
//!   writing into its own places, which neither manifest names. To
//!   settle it, a call that has the turn syncs the directory again and
//!   reads the manifest that is there; the doubt is there for every
//!   other call until what the replacement was for is done or undone. A
//!   sync or a read that is refused leaves the doubt for the next call;
//!   a manifest that does not read, or is neither of the two, is damage
//!   and ends the session.
//! - **W12. Several writes of a write-back are in flight at once,** at
//!   most [`Options::writes_in_flight`](super::Options) of them. Each is
//!   of images that lie one behind the other in a page file, no two are
//!   of one place, and the page files they go to are there before the
//!   first begins. The first write that is refused is the answer of the
//!   write-back. No write is taken up after it; those that were under way
//!   end, in places of the write-back that nothing names and that are
//!   free again with it.
//! - **W11. The log is cut up to what a durable record covers**
//!   ([`Store::cut_log`]): the log turns to another file once the one
//!   that takes groups holds [`Options::log_file_bytes`](super::Options),
//!   and a file of it is named no more, and then removed, only when a
//!   record of a write-back that is durable covers every commit in it.
//!   The file before a turn is durable at its whole length before a
//!   manifest names it closed.
//! - **F1. The last page number of every directory range is the store's
//!   own.** A directory page of the table stands for 1,042,441 page
//!   numbers, and the format writes none that has no page while a higher
//!   one has. So the store never gives the last number of such a range to
//!   a session, takes no image under it, and shows it to no reader.
//! - **F2. Every directory range below the one that holds the highest
//!   page of an epoch has a filler** under that number, a page of the
//!   store's own that nothing names, and no other range has one. The
//!   write-back that moves the highest page into a higher range writes
//!   the fillers below it, and the one that brings it back gives them up,
//!   each in its own record; a making writes them with its first base.
//! - **W5. A sync that failed ends the session for every write.** After a
//!   sync of the log or of a page file that failed, the store takes no
//!   commit, no load and no write-back, and says why; reads go on.
//! - **W6. No lock is held over a sync.** The lock of what the store
//!   knows of itself is held over no call of the file layer, the lock of
//!   the log over an append and no more, and what replaces the manifest
//!   has a turn that is taken only by trying.

use std::{
    cell::Cell,
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use lignin_format::{
    v2::{
        file::FileKind,
        log::FIRST_ITEM_OFFSET,
        manifest::{Base, FileState, LiveFile, Manifest, Position},
        Counter, Image, PageKind, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion, FileId,
};
use lignin_io::SyncItem;

use super::{
    base::extents_of,
    error::{Error, Refusal},
    files::{install_manifest, io, read_manifest, Install, JOURNAL_DIR, LOG_DIR, PAGES_DIR},
    image::held,
    journal::{NotRecorded, Recorded},
    ledger::SessionId,
    log::{group_facts, LogFile, NotAppended, Turning},
    pool::Frame,
    rules::Rule,
    seam::{Load, Places, WriteBack},
    store::{Doubt, Follows, NewBase, State, Store, View},
    table::filler,
};

/// How many images a load writes with one call at most.
const RUN: usize = 256;

/// Why a turn or a cut of the log was not made.
const NOT_TURNED: &str = "the log could not turn to another file yet";

/// Why a call was not taken while a replacement of the manifest is in
/// doubt.
const IN_DOUBT: &str = "a replacement of the manifest is in doubt, and could not be settled yet";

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

    /// The identity counter of the last commit: none that it or a commit
    /// before it gave out is given out again.
    pub fn counter(&self) -> Counter {
        self.log().counter()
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
        self.settle(false)?;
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
            // What was written and taken back a crash can still bring
            // back, until the file is durable as it is. That comes before
            // the failure is answered, and like every sync of the log it
            // is made with no lock of the log held (W6).
            // A sync that fails, this one or that of another call before
            // it, has ended the session: whether a crash brings the group
            // back is not known then.
            Err(NotAppended::TakenBack(error)) => {
                drop(log);
                return match self.sync_log() {
                    Ok(_) => Err(Error::CommitFailed { error }),
                    Err(_) => Err(Error::Unsettled { error }),
                };
            }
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

    /// Turns the log to another file where it asks for one (W2): a
    /// manifest that names the file before closed, at the length of its
    /// groups, and the next one open.
    pub(super) fn turn_log(&self) -> Result<(), Error> {
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady { why: NOT_TURNED });
        };
        // With the turn nothing but this call replaces the manifest. A
        // replacement that another call left in doubt meanwhile is
        // settled first (W13), and that, or the turn of another commit,
        // may have left nothing to turn.
        self.settle(true)?;
        if !self.log().needs_turn() {
            return Ok(());
        }
        self.name_log_files(true, None)
    }

    /// Cuts the log (W11): turns it to another file once the one that
    /// takes groups holds [`Options::log_file_bytes`](super::Options), and
    /// has a durable manifest name no file of it whose every commit a
    /// durable record of a write-back covers. Those files are removed.
    /// Where there is nothing to turn and nothing to cut it makes no call
    /// of the file layer.
    pub fn cut_log(&self) -> Result<(), Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady { why: NOT_TURNED });
        };
        self.settle(true)?;
        let covers = self.state().ledger.recorded_covers();
        let turn = {
            let log = self.log();
            log.needs_turn() || log.active_len() >= self.options().log_file_bytes
        };
        self.name_log_files(turn, Some(covers))
    }

    /// Writes `runs`, each the images that lie one behind the other from
    /// its place on, with as many writes in flight as the options allow
    /// (W12).
    fn write_runs(&self, runs: &[(Place, Vec<u8>)]) -> Result<(), Error> {
        let write = |(first, images): &(Place, Vec<u8>)| {
            (self.core.own(first.file())?.write(*first, images))
                .map_err(io("writing the pages of a write-back"))
        };
        let threads = (self.options().writes_in_flight).clamp(1, runs.len().max(1));
        if threads == 1 {
            return runs.iter().try_for_each(write);
        }
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let refused: Mutex<Option<Error>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(run) = runs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        // No run is taken up once a write was refused.
                        // The writes that are under way then end: they are
                        // of places of this write-back, which nothing
                        // names.
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = write(run) {
                            stop.store(true, Ordering::Release);
                            (refused.lock())
                                .unwrap_or_else(PoisonError::into_inner)
                                .get_or_insert(error);
                        }
                    }
                });
            }
        });
        match refused.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Replaces the manifest by one that names the files of the log as
    /// they are after a turn, where `turn` asks for one, and without
    /// those whose every commit is at or below `cut`. The caller has the
    /// turn.
    fn name_log_files(&self, turn: bool, cut: Option<CommitVersion>) -> Result<(), Error> {
        let not_ready = Error::NotReady { why: NOT_TURNED };
        let vfs = &*self.core.vfs;
        // A turn: from here on the log takes no group, so that the file
        // it closes ends where the manifest of the turn says. Every group
        // is made durable, by the one path of the log's syncs, and the
        // file the log turns to is made: with no lock held (W6).
        let turning = match turn {
            true => Some(self.log().begin_turn()?),
            false => None,
        };
        let mut next = None;
        if let Some(turning) = &turning {
            let made = self.sync_log().and_then(|_| {
                let (made, left) = turning.make(vfs, &self.core.dir);
                if left {
                    self.log().used(turning);
                }
                made
            });
            match made {
                Ok(file) => next = Some(file),
                Err(error) => {
                    self.log().not_turned(turning);
                    return Err(error);
                }
            }
        }
        let (live, covered) = {
            let log = self.log();
            let live = log.live(next.as_ref());
            let covered = cut.map_or(0, |cut| log.covered(cut, next.is_some()));
            (live, covered)
        };
        let unmade = |store: &Self, next: Option<LogFile>, turning: Option<Turning>| {
            let mut log = store.log();
            if let Some(next) = next {
                log.unmade(next);
            }
            if let Some(turning) = &turning {
                log.not_turned(turning);
            }
        };
        let log_dir = self.core.dir.join(LOG_DIR);
        let named = live.and_then(|live| {
            if let Some(next) = &next {
                (vfs.sync_together(&[SyncItem::Data(next.handle()), SyncItem::Dir(&log_dir)]))
                    .map_err(io("syncing a file of the log"))?;
            }
            Ok(live)
        });
        let live = match named {
            Ok(live) => live,
            Err(_) => {
                unmade(self, next, turning);
                return Err(not_ready);
            }
        };
        // The defect: every file but the one that takes groups is named
        // no more.
        let covered = match self.options().rules.holds(Rule::LogCut) {
            true => covered,
            false if cut.is_some() => live.len() - 1,
            false => 0,
        };
        if next.is_none() && covered == 0 {
            return Ok(());
        }
        let Some(first) = FileId::new(live[covered].number()) else {
            unmade(self, next, turning);
            return Err(Error::Damaged {
                what: "a file of the log has no id",
            });
        };
        if let Some(next) = &mut next {
            next.synced();
        }
        let manifest = {
            let state = self.state();
            let mut files = live[covered..].to_vec();
            files.extend(
                (state.manifest.files.iter())
                    .filter(|file| file.kind() != FileKind::Log)
                    .cloned(),
            );
            let mut manifest = Manifest {
                last_log: (next.as_ref().map(LogFile::id)).or(state.manifest.last_log),
                files,
                ..state.manifest.clone()
            };
            if covered > 0 {
                manifest.base.log = Position {
                    file: first,
                    offset: FIRST_ITEM_OFFSET,
                };
            }
            manifest
        };
        let follows = Follows::Log {
            next,
            covered,
            turning,
        };
        match self.replace_manifest(manifest, follows)? {
            None => Ok(()),
            Some(_) => Err(not_ready),
        }
    }

    /// Replaces the manifest by `manifest`, for what `follows` says. The
    /// caller has the turn. `Ok(None)` says that it is in force and what
    /// follows is done; `Ok(Some(_))` that it was not made, with why, and
    /// that the one before is in force with what follows undone. Where
    /// neither is known the replacement is left to be settled (W13), and
    /// the answer is that the store is not ready.
    fn replace_manifest(
        &self,
        manifest: Manifest,
        follows: Follows,
    ) -> Result<Option<Error>, Error> {
        match install_manifest(&*self.core.vfs, &self.core.dir, &manifest) {
            Ok(()) => self.replaced(manifest, follows, true).map(|()| None),
            Err(Install::NotMade(error)) => {
                (self.replaced(manifest, follows, false)).map(|()| Some(error))
            }
            Err(Install::InDoubt(_)) => {
                self.state().doubt = Some(Doubt {
                    manifest,
                    follows: Some(follows),
                });
                Err(Error::NotReady { why: IN_DOUBT })
            }
        }
    }

    /// Does what a replacement of the manifest was for, where `manifest`
    /// is `in_force`, and undoes it where the one before stays.
    fn replaced(&self, manifest: Manifest, follows: Follows, in_force: bool) -> Result<(), Error> {
        match follows {
            Follows::Log {
                next,
                covered,
                turning,
            } => {
                let mut log = self.log();
                if in_force {
                    if let Some(next) = next {
                        log.turned(next);
                    }
                    log.dropped(covered);
                } else {
                    if let Some(next) = next {
                        log.unmade(next);
                    }
                    if let Some(turning) = &turning {
                        log.not_turned(turning);
                    }
                }
            }
            Follows::Pages => {}
            Follows::Base(base) => {
                let NewBase {
                    next,
                    covered,
                    table,
                    lies,
                    before,
                } = *base;
                if in_force {
                    // What only the base before named is free, the journal
                    // goes on behind the new one, and the log is cut.
                    self.journal().began(next);
                    self.log().dropped(covered);
                    let mut state = self.state();
                    state.ledger.base_replaced(&lies, &before)?;
                    state.lies = lies;
                    state.base_table = Arc::new(table);
                } else {
                    // The base before is in force: the places of the new
                    // one are free again.
                    self.journal().not_begun(next);
                    let _ = self.state().ledger.base_replaced(&before, &lies);
                }
            }
        }
        if in_force {
            self.state().manifest = manifest;
        }
        Ok(())
    }

    /// Settles a replacement of the manifest that was left in doubt
    /// (W13): the directory is synced again, and the manifest that is
    /// there is the one in force. `have_turn` says that the caller has
    /// the turn. With nothing in doubt it makes no call of the file
    /// layer.
    pub(super) fn settle(&self, have_turn: bool) -> Result<(), Error> {
        if self.state().doubt.is_none() {
            return Ok(());
        }
        // Whoever settles has the turn. The doubt stays where every call
        // sees it until what the replacement was for is done or undone:
        // a call that comes meanwhile finds the turn taken, and takes
        // nothing.
        let turn = (!have_turn).then(|| self.turn.try_lock());
        if matches!(turn, Some(Err(_))) {
            return Err(Error::NotReady { why: IN_DOUBT });
        }
        let Some(new) = (self.state().doubt.as_ref()).map(|doubt| doubt.manifest.clone()) else {
            return Ok(());
        };
        let (vfs, dir) = (&*self.core.vfs, &self.core.dir);
        // The sync of a directory that was refused may be made again, and
        // a read that was refused may be: the doubt stays, and the next
        // call asks once more.
        if vfs.sync_dir(dir).is_err() {
            return Err(Error::NotReady { why: IN_DOUBT });
        }
        let found = match read_manifest(vfs, dir) {
            Ok(found) => found,
            Err(Error::Io { .. }) => return Err(Error::NotReady { why: IN_DOUBT }),
            // The name is durable, and what has it does not read: that
            // is no doubt any more.
            Err(damage) => {
                self.end("the manifest behind a replacement in doubt does not read");
                return Err(damage);
            }
        };
        let in_force = match found {
            Some(found) if found == new => true,
            Some(found) if found == self.state().manifest => false,
            _ => {
                let what = "the manifest is neither the one that was replaced nor its replacement";
                self.end(what);
                return Err(Error::Damaged { what });
            }
        };
        let Some(follows) = (self.state().doubt.as_mut()).and_then(|doubt| doubt.follows.take())
        else {
            return Err(Error::NotReady { why: IN_DOUBT });
        };
        let done = self.replaced(new, follows, in_force);
        match done {
            Ok(()) => self.state().doubt = None,
            Err(_) => self.end("what a replacement of the manifest was for could not be done"),
        }
        done
    }

    /// Has a durable manifest name every page file of `files` (W4).
    /// `have_turn` says that the caller has the turn.
    pub(super) fn name_page_files(
        &self,
        files: &BTreeSet<u8>,
        have_turn: bool,
    ) -> Result<(), Error> {
        if !have_turn {
            self.settle(false)?;
        }
        let names = |manifest: &Manifest, file: u8| {
            (manifest.files.iter())
                .any(|live| live.kind() == FileKind::Pages && live.number() == u32::from(file))
        };
        let unnamed = || -> Vec<u8> {
            let state = self.state();
            (files.iter().copied())
                .filter(|file| !names(&state.manifest, *file))
                .collect()
        };
        if unnamed().is_empty() {
            return Ok(());
        }
        let not_ready = Error::NotReady {
            why: "a page file could not be named by the manifest yet",
        };
        let turn = (!have_turn).then(|| self.turn.try_lock());
        if matches!(turn, Some(Err(_))) {
            return Err(not_ready);
        }
        // With the turn nothing but this call replaces the manifest. A
        // replacement that another call left in doubt meanwhile is
        // settled first (W13), and the manifest in force is asked once
        // more: the end of another load may have had the files named.
        self.settle(true)?;
        let missing = unnamed();
        if missing.is_empty() {
            return Ok(());
        }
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
        match self.replace_manifest(manifest, Follows::Pages)? {
            None => Ok(()),
            Some(_) => Err(not_ready),
        }
    }

    /// Begins a load: pages that a commit adopts once they are written and
    /// durable (W3, W4).
    pub fn load(&self) -> Result<LoadSession<'_>, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        self.settle(false)?;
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
        // What the pool has of the places is of images that lay there
        // before.
        for (_, place) in &self.waiting {
            self.store.core.pool.forget(*place);
        }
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
        self.store.name_page_files(&self.files, false)?;
        let durable = self.store.options().rules.holds(Rule::LoadFirst);
        for file in self.files.iter().filter(|_| durable) {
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

impl Store {
    /// Begins a write-back: a session that is given page numbers and
    /// places, and carries out one write-back with them.
    pub fn write_back(&self) -> Result<WriteSession<'_>, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        self.settle(false)?;
        let mut state = self.state();
        // The places that only views named which are held no more are
        // free for it.
        state.ledger.released()?;
        let session = state.ledger.begin()?;
        Ok(WriteSession {
            store: self,
            session: Some(session),
        })
    }
}

impl Store {
    /// Writes a base (W10): the table as the last record left it, as
    /// pages, with its free map, and a manifest that names it. The
    /// journal goes on in a file of its own behind it, and the files of
    /// the log whose every commit a record covers are named no more.
    pub fn base(&self) -> Result<(), Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady {
                why: "the manifest is being replaced, or a write-back is under way",
            });
        };
        self.settle(true)?;
        let (table, lies, pages, before) = {
            let mut state = self.state();
            if state.ledger.owes_hand_over() {
                return Err(Error::NotReady {
                    why: "a write-back waits for its hand-over",
                });
            }
            let State {
                ledger,
                base_table,
                lies,
                ..
            } = &mut *state;
            let table = ledger.recorded_table();
            let (laid, pages) = ledger.lay_out_base(&table, (base_table, lies))?;
            (table, laid, pages, lies.clone())
        };
        // What goes wrong before the manifest is replaced leaves the base
        // before in force: the places of the new one are free again.
        let not_made = |store: &Self, error: Error| {
            let _ = store.state().ledger.base_replaced(&before, &lies);
            error
        };
        let vfs = &*self.core.vfs;
        let rules = self.options().rules;
        let mut files = BTreeSet::new();
        for page in &pages {
            self.core.pool.forget(page.place);
            let written = (self.core.own(page.place.file())).and_then(|file| {
                (file.write(page.place, &page.image)).map_err(io("writing a base"))
            });
            if let Err(error) = written {
                return Err(not_made(self, error));
            }
            files.insert(page.place.file());
        }
        if let Err(error) = self.name_page_files(&files, true) {
            return Err(not_made(self, error));
        }
        for file in (files.iter()).filter(|_| rules.holds(Rule::BasePagesFirst)) {
            let synced = self.core.own(*file).and_then(|file| {
                file.sync().map_err(|error| {
                    self.end("a sync of a page file failed");
                    io("syncing a page file")(error)
                })
            });
            if let Err(error) = synced {
                return Err(not_made(self, error));
            }
        }
        // The file the journal goes on in, durable with its name before
        // the manifest names it.
        let next = match self.journal().next_file() {
            Ok(next) => next,
            Err(error) => return Err(not_made(self, error)),
        };
        let journal_dir = self.core.dir.join(JOURNAL_DIR);
        let named = (vfs
            .sync_together(&[SyncItem::Data(next.handle()), SyncItem::Dir(&journal_dir)]))
        .map_err(io("syncing a file of the journal"));
        let manifest = named.and_then(|()| {
            let head = table.head();
            let (covered, logs) = {
                let log = self.log();
                (log.covered(head.covers, false), log.live(None)?)
            };
            // The defect: every file of the log but the one that takes
            // groups is named no more.
            let covered = match rules.holds(Rule::LogCut) {
                true => covered,
                false => logs.len() - 1,
            };
            let logs = &logs[covered..];
            let state = self.state();
            let owners: Vec<(u8, bool)> = (state.manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .map(|file| (file.number() as u8, file.state() != FileState::Inherited))
                .collect();
            let extents = extents_of(&table, &lies, &owners, self.core.file_places())?;
            let mut live = logs.to_vec();
            for file in (state.manifest.files.iter()).filter(|file| file.kind() == FileKind::Pages)
            {
                let extent = (extents.iter())
                    .find(|(number, _)| u32::from(*number) == file.number())
                    .map_or(0, |(_, extent)| *extent);
                let len = (u64::from(extent) + 1) * PAGE_SIZE as u64;
                live.push(
                    LiveFile::new(FileKind::Pages, file.state(), file.number(), len)
                        .map_err(Error::File)?,
                );
            }
            live.push(next.live()?);
            let first = logs.first().ok_or(Error::Damaged {
                what: "the log has no file",
            })?;
            let manifest = Manifest {
                last_journal: Some(next.id()),
                base: Base {
                    epoch: head.epoch,
                    covers: head.covers,
                    counter: head.counter,
                    flat_root: head.flat_root,
                    pages: table.highest(),
                    log: Position {
                        file: FileId::new(first.number()).ok_or(Error::Damaged {
                            what: "a file of the log has no id",
                        })?,
                        offset: FIRST_ITEM_OFFSET,
                    },
                    journal: next.position(),
                    directory: lies.directory.clone(),
                    free_map: lies.free_map.clone(),
                    moved: table.moved_nodes().to_vec(),
                },
                files: live,
                ..state.manifest.clone()
            };
            Ok((manifest, covered))
        });
        let (manifest, covered) = match manifest {
            Ok(made) => made,
            Err(error) => {
                self.journal().not_begun(next);
                return Err(not_made(self, error));
            }
        };
        if !rules.holds(Rule::JournalCut) {
            // The defect: the file of the journal that the base in force
            // names is removed before the next base is in force.
            self.journal().cut_early();
        }
        // Where it is not known whether the base is in force, either may
        // be: the pages of both stay, and so do the journal's files of
        // both, until it is settled (W13).
        let follows = Follows::Base(Box::new(NewBase {
            next,
            covered,
            table,
            lies,
            before,
        }));
        match self.replace_manifest(manifest, follows)? {
            None => Ok(()),
            Some(error) => Err(error),
        }
    }
}

/// A write-back that is being made: it is given page numbers and places
/// for the images of its pages, and is carried out as one call. Dropped
/// before that, it leaves nothing.
#[derive(Debug)]
pub struct WriteSession<'s> {
    store: &'s Store,
    session: Option<SessionId>,
}

impl Places for WriteSession<'_> {
    fn number(&mut self) -> Result<PageNumber, Error> {
        let session = self.session.ok_or(Error::NoSession)?;
        self.store.state().ledger.number(session)
    }

    fn place(&mut self) -> Result<Place, Error> {
        let session = self.session.ok_or(Error::NoSession)?;
        self.store.state().ledger.place(session)
    }
}

impl<'s> WriteSession<'s> {
    /// Carries the write-back `value` out (W7, W8). `Ok` says that it is
    /// in force: its record is durable. It is not published before
    /// [`Made::hand_over`].
    pub fn carry_out(mut self, value: &WriteBack) -> Result<Made<'s>, Error> {
        let store = self.store;
        let session = self.session.ok_or(Error::NoSession)?;
        if let Some(why) = store.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = store.turn.try_lock() else {
            return Err(Error::NotReady {
                why: "the manifest is being replaced, or another write-back is under way",
            });
        };
        store.settle(true)?;
        if store.state().ledger.owes_hand_over() {
            return Err(Error::NotReady {
                why: "the write-back before waits for its hand-over",
            });
        }
        // The log is durable up to the commit that is covered.
        let (last, durable) = store.versions();
        if value.covers() > last {
            return Err(Refusal::Ahead {
                covers: value.covers(),
                last,
            }
            .into());
        }
        let rules = store.options().rules;
        if durable < value.covers() && rules.holds(Rule::LogFirst) {
            store.sync_log()?;
        }
        // The fillers that the epoch needs and those it needs no more are
        // written and given up with it, in its record (F2).
        let (prepared, fillers) = {
            let mut state = store.state();
            let (write, gone) = state.ledger.fillers(value);
            let mut fillers = Vec::with_capacity(write.len());
            for number in write {
                let place = state.ledger.place(session)?;
                fillers.push((number, place, filler(number, place)?));
            }
            let placed: Vec<(PageNumber, Place)> = (fillers.iter())
                .map(|(number, place, _)| (*number, *place))
                .collect();
            let prepared = state.ledger.prepare_with(session, value, &placed, &gone)?;
            (prepared, fillers)
        };

        // The images, in the order of their places: those that lie one
        // behind the other are one write.
        let mut images: Vec<(Place, PageNumber, &Image)> = (value.images())
            .map(|((page, place), image)| (place, page, image))
            .chain((fillers.iter()).map(|(number, place, image)| (*place, *number, image)))
            .collect();
        images.sort_unstable_by_key(|(place, ..)| *place);
        let mut files = BTreeSet::new();
        let mut runs: Vec<(Place, Vec<u8>)> = Vec::new();
        let mut at = 0;
        while at < images.len() {
            let first = images[at].0;
            let mut run = Vec::new();
            let mut next = at;
            while next < images.len()
                && next - at < RUN
                && images[next].0.file() == first.file()
                && u64::from(images[next].0.index())
                    == u64::from(first.index()) + (next - at) as u64
            {
                // What the pool has of the place is of an image that lay
                // there before.
                store.core.pool.forget(images[next].0);
                run.extend_from_slice(images[next].2);
                next += 1;
            }
            files.insert(first.file());
            runs.push((first, run));
            at = next;
        }
        // The page files are there before a write of them is under way.
        for file in &files {
            store.core.own(*file)?;
        }
        // A write that is refused involved no sync: the write-back is not
        // made, and its places are free again when it is dropped.
        store.write_runs(&runs)?;
        if rules.holds(Rule::FileNamedFirst) {
            store.name_page_files(&files, true)?;
        }
        for file in (files.iter()).filter(|_| rules.holds(Rule::PagesFirst)) {
            if let Err(error) = store.core.own(*file)?.sync() {
                store.end("a sync of a page file failed");
                return Err(io("syncing a page file")(error));
            }
        }

        // The record. Once it is durable the write-back is in force.
        let record = Recorded {
            epoch: prepared.head.epoch,
            covers: prepared.head.covers,
            counter: prepared.head.counter,
            flat_root: prepared.head.flat_root,
            pages: prepared.pages.clone(),
            freed: prepared.freed.clone(),
            adopted: prepared.adopted.clone(),
            moved: prepared.moved.clone(),
        };
        let bytes = record.encode()?;
        match store.journal().record(&bytes) {
            Ok(()) => {}
            Err(NotRecorded::Failed(error)) => {
                return Err(io("appending a record to the journal")(error));
            }
            Err(NotRecorded::NeedsFile) => {
                return Err(Error::NotReady {
                    why: "the journal needs another file, which the next base begins",
                });
            }
            Err(NotRecorded::Unsettled(error)) => {
                store.end("whether a record of the journal is in force is not known");
                return Err(Error::Unsettled { error });
            }
            Err(NotRecorded::Ended(why)) => {
                store.end(why);
                return Err(Error::Ended { why });
            }
        }
        store.state().ledger.recorded(session, prepared)?;
        self.session = None;
        if !rules.holds(Rule::FileNamedFirst) {
            // The defect: the record is durable before the manifest names
            // the files of its places.
            store.name_page_files(&files, true)?;
        }

        // The pages of the top that it wrote are kept from what it was
        // given, with no read.
        let top = value.top_pages().to_vec();
        let frames = (images.iter())
            .filter(|(_, page, _)| top.iter().any(|(kept, _)| kept == page))
            .map(|(place, page, image)| Frame::of(image, *page, *place))
            .collect();
        Ok(Made { store, top, frames })
    }
}

impl Drop for WriteSession<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = self.store.state().ledger.drop_session(session);
        }
    }
}

/// A write-back that is in force and waits for its hand-over.
#[derive(Debug)]
pub struct Made<'s> {
    store: &'s Store,
    top: Vec<(PageNumber, u8)>,
    frames: Vec<Arc<Frame>>,
}

impl Made<'_> {
    /// Publishes the write-back (W9), and answers the view of its epoch,
    /// which keeps the pages of the top that the write-back named.
    pub fn hand_over(self) -> Result<View, Error> {
        let store = self.store;
        for frame in self.frames {
            store.core.pool.replace(frame);
        }
        {
            let mut state = store.state();
            let table = state.ledger.hand_over()?;
            state.view = store.view_of(table);
        }
        store.keep_top(&self.top)
    }
}

#[cfg(test)]
mod tests;
