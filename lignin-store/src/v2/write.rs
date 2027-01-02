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
//! - **W16. What a write-back wrote is in the pool from its hand-over
//!   on, with no read,** as far as it was there before or is new. The
//!   pool is asked by place, and a write-back writes every image at a
//!   new place, so the new image comes in beside the old one and does
//!   not take its frame. Which images come in is said when the record is
//!   durable ([`WriteSession::carry_out`]): the image of a page whose
//!   image before the pool holds then, and the image of a page whose
//!   number is new, which comes in as a page does that is read for the
//!   first time. Together they are no more than the pool has room for
//!   beside the top, those that were there first. A page that had an
//!   image which the pool does not hold stays out, and so does a filler.
//!   The pages of the top come in as they always did, each of them, and
//!   are kept by the view before the others come in. Nothing comes in
//!   before the hand-over: a write-back that fails, that is left
//!   unsettled or that is not handed over leaves no frame. The image
//!   before leaves the pool once its place is free (S9), which the
//!   hand-over finds out for what no view holds, and the beginning of
//!   the next write-back for the rest; until then a view of the epoch
//!   before reads it as before. A frame that comes in so evicts what a
//!   read of its page would evict. The frames come in while the newest
//!   state is of the epoch of their write-back, and not behind another
//!   hand-over, which may have written one of their places again. The
//!   images of a load come in by reads alone.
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
//! - **W12. Several writes of a write-back can be in flight at once,** at
//!   most [`Options::writes_in_flight`](super::Options) of them, which is
//!   one where the options do not say. Each is
//!   of images that lie one behind the other in a page file, no two are
//!   of one place, and the page files they go to are there before the
//!   first begins. The first write that is refused is the answer of the
//!   write-back. No write is taken up after it; those that were under way
//!   end, in places of the write-back that nothing names and that are
//!   free again with it.
//! - **W11. The log is cut up to what a durable record covers, and
//!   has a file to turn to** ([`Store::cut_log`]). The call turns the
//!   log, by one append, once the file that takes groups holds
//!   [`Options::log_file_bytes`](super::Options) or takes no group any
//!   more; makes the file that the log turns to next, where none is
//!   ready, and has a durable manifest name it; and has that manifest
//!   name no file of the log any more, which is then removed, where a
//!   record of a write-back that is durable covers every commit in it.
//!   It goes on until the log takes groups and has a file to turn to:
//!   an open leaves none, so the first call of a session that finds a
//!   turn due makes the file, turns to it and makes the next, with a
//!   manifest for each; and a commit that turns the log while the call
//!   is under way takes the file that was ready, so the call makes
//!   another, with a manifest more. It makes four rounds at most. A
//!   call that answers `Ok` leaves a log that takes groups and has a
//!   file to turn to; where commits took each file as fast as it was
//!   made, the call answers that it is not ready
//!   ([`Error::NotReady`]), with the log taking groups, and is made
//!   again. A commit goes on through all of it.
//!   The file before a turn is durable at its whole length before a
//!   manifest names it closed, and the log goes on, in a manifest, in a
//!   file whose start record is durable.
//! - **W14. No commit waits for a turn.** A commit turns the log itself,
//!   by the one append and with a file that is ready: behind its group,
//!   where that fills the file, and before it, where the file takes no
//!   group any more. With no file ready, a file that is full goes on
//!   taking groups; where the file takes none any more the commit is
//!   not taken, says so by an error of its own
//!   ([`Error::NoFileReady`]), and is counted
//!   ([`StoreStats::no_file_ready`](super::StoreStats)). It has changed
//!   nothing; a call of [`Store::cut_log`] makes the file and turns to
//!   it, and the commit is taken when it is made again, in the same
//!   session.
//! - **W15. A pass over the table of a pin is made a part at a time.**
//!   The making of a pin looks at every place that its state names, and
//!   so do the plan of a release and the release itself. Each is made in
//!   parts of at most 4,096 places, with the lock over what the store
//!   knows of itself held for one part and let go of between two, and
//!   the images of a pin's table are made with no lock held. So a
//!   commit, which publishes under that lock, waits for one part and
//!   never for a table. Whoever makes the pass has the turn, so nothing
//!   is recorded beside it, and no place that the table names changes
//!   its state between two parts.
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
//! - **W6. Neither the lock over what the store knows of itself nor the
//!   log's lock is held over a sync.** The first is held over no call of
//!   the file layer, the log's over an append and over no sync. What is
//!   held over a sync is a turn: that of the log's syncs, which go one
//!   at a time, so that a second waits for the first; and that of
//!   whoever replaces the manifest or records a write-back, which is
//!   taken only by trying, and whose holder alone takes the journal's
//!   lock.
//! - **P1. A pin holds one state of the table whole until it is
//!   released, also across a crash** ([`Store::pin_epoch`]). No place
//!   that the state names is written, punched or free while the pin
//!   stands. Its table is written as pages of the pin's own, which share
//!   nothing with a base or another pin, so that a release frees all of
//!   them.
//! - **P2. The pages of a pin's table are durable before its record is
//!   appended, and the pin stands once the record is durable.** What
//!   goes wrong before the record is appended leaves no pin and the
//!   places as they were. A sync of the record that is refused leaves it
//!   to the next open whether the pin stands ([`Error::Unsettled`]).
//! - **P8. The log is durable up to the last commit before anything of a
//!   pin is written,** and so up to the commit that the pin's state was
//!   published at: a pin that a crash keeps is of a commit that the crash
//!   keeps. The record of a pin is synced in the journal, and without
//!   this a crash could keep it and lose the group of that commit in the
//!   log.
//! - **P3. A pin takes back, by name, the places that its state names and
//!   that a record has freed:** its record lists them, and they are taken
//!   from then on.
//! - **P4. A write-back frees no place that the table of a pin names:**
//!   its record leaves the place out, and the release of the pin settles
//!   it.
//! - **P5. A release frees only what the pin alone held:** the pages of
//!   its table, and each place of its state that neither the records nor
//!   the table of another pin name ([`Store::release_pin`]).
//! - **P6. What a release frees is free only once the record of the
//!   release is durable.** What goes wrong before the record is appended
//!   leaves the pin standing. A sync of the record that is refused
//!   leaves it to the next open whether the pin stands
//!   ([`Error::Unsettled`]).
//! - **P7. Whoever reads the pages of a pin holds a state like any
//!   other** ([`Store::pinned_pages`]): the places stay as they are for
//!   that reader also behind the release, until it lets go.
//! - **H1. A hole is made of a place only while the place is free, and
//!   the place is given to nobody while the punch works on it**
//!   ([`Store::give_back`]). So to punch is to use: a place is punched
//!   exactly where it may be written (S9).
//! - **H2. A hole is a free place like any other.** Nothing is made
//!   durable for it and nothing durable knows of it: what a crash leaves
//!   of a punch is a free place that holds what it held, zeros, or a part
//!   of each. An open knows of no hole.
//! - **H3. A file layer that makes no holes is asked once,** and nothing
//!   is changed.
//! - **H4. The highest free places are punched first.** The free places
//!   that a call is to punch are punched from the highest range of them
//!   down, a call of the file layer a range, and where one is refused
//!   none is made for the ranges of them below it. The places of the
//!   range that was refused count as no holes, whatever part of them the
//!   file layer made zeros of. A session is given the lowest free places
//!   first (S3): one that begins behind the call is given the places
//!   that the call left before those that it punched.
//! - **H5. What the store has to spare is what its next write-backs do
//!   not take** ([`Store::give_back_spare`]). Counted are the places
//!   that the write-backs and the tables of the pins of this session
//!   took. While no checkpoint stands on a pin of the store, as many
//!   free places stay unpunched as the last write-back took. While one
//!   stands, as many stay as were taken between the makings of the two
//!   newest checkpoints of this session, or since the newest where that
//!   is more, and at least a write-back's; a session that has not made
//!   two knows no such count and punches nothing. A making that is
//!   answered with an error is none for this count, whatever it left in
//!   its directory, and one that made copies is none (`make`, MK8):
//!   what was taken since the newest making runs on, and the rule keeps
//!   no less for it. So where one cycle of
//!   checkpoints is like the next, nothing is punched that the next
//!   cycle takes: what the release of a pin frees is what the
//!   write-backs behind it are given. What a cycle took more than those
//!   that follow it, and what pins that are gone held, goes back. The
//!   rule is about cost alone: whatever is punched, H1 and H2 hold.
//! - **H6. Room that needs none does not wait for a record that needs
//!   some.** Before it punches, [`Store::give_back`] looks at the
//!   markers and releases the pins whose checkpoint is gone, and the
//!   record of a release needs room in the journal. Where that look is
//!   refused and the session goes on, what is free without it is
//!   punched all the same, and the error of the look is answered behind
//!   the punch. So an error of the call does not say that nothing was
//!   punched. Where the session has ended, before the call or in it
//!   (where it settles a doubt, or in its look), nothing is punched.
//! - **CK1. The store of a checkpoint stands on a pin of the store it is
//!   made of, and its manifest names the pin** ([`Store::checkpoint`];
//!   `make`, MK7). The call makes the pin, of the newest state, and the
//!   checkpoint is at the last commit that was published when the call
//!   took that state: the groups of the commits that no record covers
//!   are copied into its log, and no write-back is made for it. The pin
//!   has a marker, by which the store finds out that the checkpoint is
//!   gone and releases the pin by itself (`mark`, MR1 to MR7). An error of
//!   the call does not say that there is no checkpoint: from the rename
//!   of its manifest on the directory may be a store, and the call made
//!   again answers [`Error::Exists`] where it is one. Any other error of
//!   that call says no more than the first. Whether such a store opens
//!   is its markers' to say, and so is whether its pin stands.
//! - **CK2. A page file that a store inherited is read and nothing
//!   else.** Its type has no call that writes, truncates or punches; no
//!   place of it is given out, and none is made a hole.
//! - **CK3. A file keeps its number in every store that inherits it, and
//!   a store's own page files have the numbers that are left.** Where
//!   all 63 are taken, the place that is asked for is refused by name
//!   ([`Error::NoPlace`]) and nothing is written.

use std::{
    cell::Cell,
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use lignin_format::{
    v2::{
        file::FileKind,
        log::FIRST_ITEM_OFFSET,
        manifest::{Base, FileState, LiveFile, Manifest, ManifestPin, Position},
        Counter, Epoch, Image, PageKind, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion, FileId,
};
use lignin_io::SyncItem;

use super::{
    base::{extents_of, Lies},
    error::{Error, Refusal},
    files::{install_manifest, io, read_manifest, Install, JOURNAL_DIR, LOCK, LOG_DIR, PAGES_DIR},
    image::held,
    journal::{Entry, NotRecorded, PinRecorded, Recorded},
    ledger::{self, Ledger, SessionId},
    log::{group_facts, LogFile, NotAppended},
    make::{Making, StandsOn},
    mark::{self, Mark},
    pool::{Frame, Pin},
    rules::Rule,
    seam::{Load, Pages, Places, WriteBack},
    store::{Doubt, Follows, NewBase, State, Store, View},
    table::{filler, reserved},
};

/// How many images a load writes with one call at most.
const RUN: usize = 256;

/// Why a turn or a cut of the log was not made.
const NOT_TURNED: &str = "the log could not turn to another file yet";

/// Why a cut of the log ended with no file for the log to turn to.
const NO_FILE_YET: &str =
    "commits turned the log to each file as it was made, and it has no file to turn to yet";

/// The rounds a cut of the log makes at most, which is four, to end with
/// a log that takes groups and has a file to turn to: two where a turn is
/// due and no file is ready, and one more for each commit that turned the
/// log under it. A cut that commits outrun through all four says that it
/// is not ready.
const ROLL_ROUNDS: usize = 4;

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
            // The log turns by itself where a file is ready (W14).
            Err(NotAppended::NeedsTurn) => {
                (self.core.no_file_ready).fetch_add(1, Ordering::Relaxed);
                return Err(Error::NoFileReady);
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

    /// Cuts the log, and makes the file for it to turn to where none is
    /// ready (W11). `Ok` says that the log takes groups and has a file to
    /// turn to. A call that finds a file ready, no turn due, no file of
    /// the log covered and no replacement of the manifest in doubt makes
    /// no call of the file layer. Any other makes the log durable; turns
    /// it, by one append, once the file that takes groups holds
    /// [`Options::log_file_bytes`](super::Options) or takes no group any
    /// more; makes the file that the log turns to next, where none is
    /// ready; and, where it made a file or a file is covered, has a
    /// durable manifest name the file it made, and no file of the log
    /// whose every commit a durable record of a write-back covers. Those
    /// files are removed. It goes on until the log takes groups and has
    /// a file to turn to: where a turn is due and no file is ready, it
    /// makes the file, turns to it, and makes the next; and where a
    /// commit turned the log under it, it makes another file. Where
    /// commits took each file as fast as it was made, through four
    /// rounds, the call answers [`Error::NotReady`] with the log taking
    /// groups, and is made again. A call that fails can be made again.
    pub fn cut_log(&self) -> Result<(), Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady { why: NOT_TURNED });
        };
        self.settle(true)?;
        let covers = self.state().ledger.recorded_covers();
        self.roll(covers)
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

    /// What [`Self::cut_log`] does, with the turn: the log is made
    /// durable, turned where it is due, given a file to turn to next, and
    /// named by a manifest without the files whose every commit is at or
    /// below `cut`. Where a turn is due and no file is ready, that is one
    /// round with no turn, for the manifest that names the file, and a
    /// second with it. The roll runs under the turn that
    /// [`Self::cut_log`] took by trying, and each sync of the log in it
    /// under the turn of those. Neither the lock over what the store
    /// knows of itself nor the log's is held over a sync (W6), and no
    /// commit waits for the roll (W14); one whose append was taken back
    /// makes a sync of the log of its own, and waits its turn for that.
    fn roll(&self, cut: CommitVersion) -> Result<(), Error> {
        {
            let log = self.log();
            if log.has_ready() && !log.is_due() && log.covered(cut) == 0 {
                return Ok(());
            }
        }
        // A round turns the log where a file is ready, and makes the file
        // to turn to next where none is. A turn that is due and has no
        // file to turn to waits for the manifest that names one, which
        // is a round. A commit that turns the log under a round takes
        // the file that was ready and leaves a file that is not durable,
        // behind which none is made. So the roll goes round until the
        // log takes groups and has a file to turn to, four rounds at
        // most. Where commits turned the log to each file as fast as it
        // was made, it has none then, and the roll says so: it is made
        // again.
        for _ in 0..ROLL_ROUNDS {
            self.roll_once(cut)?;
            let log = self.log();
            if log.has_ready() && !log.is_due() {
                return Ok(());
            }
        }
        let log = self.log();
        match (log.needs_turn(), log.has_ready()) {
            (true, _) => Err(Error::NotReady { why: NOT_TURNED }),
            (false, false) => Err(Error::NotReady { why: NO_FILE_YET }),
            // The file is full once more, and a file is ready: the next
            // commit turns the log itself.
            (false, true) => Ok(()),
        }
    }

    /// One round of [`Self::roll`]: a sync, the turn where it is due and
    /// a file is ready, the file to turn to next where none is, and the
    /// manifest.
    fn roll_once(&self, cut: CommitVersion) -> Result<(), Error> {
        let not_ready = Error::NotReady { why: NOT_TURNED };
        let vfs = &*self.core.vfs;
        let rules = self.options().rules;
        // Every group is durable before the file that holds it can be
        // named closed, by the one path of the log's syncs; and again
        // behind a turn, for the end of the file before and the start
        // record of the one that takes groups now.
        self.sync_log()?;
        if self.log().turn_where_due() {
            self.sync_log()?;
        }
        // The file that the log turns to next, where none is ready: made
        // under the cut's turn alone, and durable with its name before a
        // manifest names it. A turn that happened meanwhile took a file that an
        // earlier manifest named, and left the file before it open: then
        // no file is made, since only the last two files are open (L7).
        let mut made = None;
        let wanted = {
            let log = self.log();
            match !log.has_ready() && log.turned_from_are_durable() {
                true => Some(log.next_id()?),
                false => None,
            }
        };
        if let Some(id) = wanted {
            let (file, left) = LogFile::make_ready(vfs, &self.core.dir, id);
            if left {
                self.log().used(id);
            }
            let mut file = file?;
            // The defect: the log can turn to the file as soon as it is
            // made, with no durable manifest that names it.
            if !rules.holds(Rule::ReadyNamed) {
                self.log().ready(file);
            } else {
                let log_dir = self.core.dir.join(LOG_DIR);
                let synced =
                    vfs.sync_together(&[SyncItem::Data(file.handle()), SyncItem::Dir(&log_dir)]);
                if synced.is_err() {
                    self.log().unmade(file);
                    return Err(not_ready);
                }
                file.synced();
                made = Some(file);
            }
        }
        let (live, covered, turned_from) = {
            let log = self.log();
            let named = match log.turned_from_are_durable() || !rules.holds(Rule::ClosedOnceDurable)
            {
                true => made.as_ref(),
                false => None,
            };
            (log.live(named), log.covered(cut), log.turned_from())
        };
        let live = match live {
            Ok(live) => live,
            Err(error) => {
                if let Some(made) = made {
                    self.log().unmade(made);
                }
                return Err(error);
            }
        };
        // The defect: every file that the log turned from is named no
        // more.
        let covered = match rules.holds(Rule::LogCut) {
            true => covered,
            false => turned_from,
        };
        if made.is_none() && covered == 0 {
            return Ok(());
        }
        let Some(first) = FileId::new(live[covered].number()) else {
            if let Some(made) = made {
                self.log().unmade(made);
            }
            return Err(Error::Damaged {
                what: "a file of the log has no id",
            });
        };
        let manifest = {
            let state = self.state();
            let mut files = live[covered..].to_vec();
            files.extend(
                (state.manifest.files.iter())
                    .filter(|file| file.kind() != FileKind::Log)
                    .cloned(),
            );
            let mut manifest = Manifest {
                last_log: (made.as_ref().map(LogFile::id)).or(state.manifest.last_log),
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
            ready: made,
            covered,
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
            Follows::Log { ready, covered } => {
                let mut log = self.log();
                match (in_force, ready) {
                    // The log can turn to the file from here on (L3), and
                    // what the manifest names no more is removed.
                    (true, ready) => {
                        if let Some(ready) = ready {
                            log.ready(ready);
                        }
                        log.dropped(covered);
                        log.cleared();
                    }
                    (false, Some(ready)) => log.unmade(ready),
                    (false, None) => {}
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
        let freed = state.ledger.take_freed();
        self.forget_frames(freed);
        Ok(WriteSession {
            store: self,
            session: Some(session),
        })
    }

    /// Takes the frames of `freed` out of the pool: places that left the
    /// table and are free, whose images no reader asks for again (W16).
    /// Whoever calls holds the lock over what the store knows of itself,
    /// under which the ledger named them: none of them is given to a
    /// session before its frame is gone.
    fn forget_frames(&self, freed: Vec<Place>) {
        for place in freed {
            self.core.pool.forget(place);
        }
    }

    /// Brings `written` into the pool, the frames of what the write-back
    /// of `epoch` wrote beside its top (W16), while the newest state is
    /// of that epoch: each frame then lies where that state has its
    /// page, and stays there while the lock is held. Behind another
    /// hand-over a place of them may be free, or hold another image: the
    /// frames stay out, and a read brings in what is asked for.
    fn bring_in(&self, epoch: Epoch, written: Vec<Arc<Frame>>) {
        let state = self.state();
        if state.view.table().epoch() != epoch {
            return;
        }
        for frame in written {
            self.core.pool.replace(frame);
        }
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
                let covered = match rules.holds(Rule::LogCut) {
                    true => log.covered(head.covers),
                    // The defect: every file that the log turned from
                    // is named no more.
                    false => log.turned_from(),
                };
                (covered, log.live(None)?)
            };
            let logs = &logs[covered..];
            let state = self.state();
            let owners: Vec<(u8, bool)> = (state.manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .map(|file| (file.number() as u8, file.state() != FileState::Inherited))
                .collect();
            let standing = state.ledger.standing();
            let pins: Vec<_> = (standing.iter())
                .map(|(_, table, lies)| (&**table, lies))
                .collect();
            let extents = extents_of(&table, &lies, &pins, &owners, self.core.file_places())?;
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
                // The pins that stand where the journal goes on.
                pins: (standing.iter())
                    .map(|(id, pinned, lay)| ManifestPin {
                        id: *id,
                        epoch: pinned.epoch(),
                        directory: lay.directory.clone(),
                    })
                    .collect(),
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

/// A pin: a state of the table that the store keeps whole across a crash
/// until the pin is released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpochPin {
    /// The pin's id, which no other pin of the store ever has.
    pub id: u64,
    /// The epoch of the state it holds.
    pub epoch: Epoch,
    /// The places of the directory pages of that state's table.
    pub directory: Vec<Place>,
    /// For a pin that has a marker, the directory that its checkpoint
    /// was made in: the store releases such a pin by itself once the
    /// checkpoint is gone. `None` for a pin with no marker, which nothing
    /// but [`Store::release_pin`] releases: it is its caller's, or it is
    /// a checkpoint's whose marker lost its name in this store
    /// (`mark`, MR7).
    pub marker: Option<PathBuf>,
}

/// What a call of [`Store::give_back`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GivenBack {
    /// The places that it made holes: those that a call of the file
    /// layer was made for.
    pub places: u64,
    /// The calls of the file layer that made them: one for the places
    /// that follow one another in a file.
    pub calls: u64,
    /// The free places that a hole can still be made of.
    pub left: u64,
    /// Whether the file layer makes holes. Once it has answered that it
    /// makes none, it is not asked again in this session.
    pub holes: bool,
}

impl Store {
    /// Gives free places back to the file system: up to `most` places of
    /// the store's own files that are free, were given out once and are
    /// no holes yet are punched out of their files. The highest are taken
    /// first (H4). Before anything is punched, the store looks at the markers
    /// of its pins and releases those whose checkpoint is gone (`mark`,
    /// MR4), so that what they held can be given back too. What goes
    /// wrong there is answered, behind the punch of what was free
    /// without it where the session goes on (H6): so an error of this
    /// call does not say that nothing was punched, and on a device with
    /// no room the places that are free give room for the record that
    /// the look could not append. Where the session has ended, before
    /// the call or in it (where it settles a doubt, or in its look),
    /// nothing is punched. A place that
    /// was given out may have been written, and the
    /// store does not know whether it was: such a place is punched
    /// whether or not its file reaches it. What is counted as punched is
    /// what a call of the file layer was made for. A place of a file that
    /// was never made needs no hole: the account has it as one from here
    /// on, so that it is not asked for again, and no call is made for it
    /// and no number here counts it.
    ///
    /// The places that the call counts are places that the store gave
    /// up, and no count of bytes that a device has back: a place that
    /// held no block gives none, and what becomes of the blocks of the
    /// others is the file system's (`docs/lignindb/v2-store.md`, section
    /// 14.1, has what ext4, XFS and btrfs made of them).
    ///
    /// A place is punched exactly where it may be written (S9): it is
    /// free, so nothing that a crash keeps names it, no held state of
    /// the table does, and it is given to nobody; and for as long as the
    /// call works on it, it is given to nobody else. So a crash at any
    /// moment of the call leaves what it would leave without the call.
    /// Nothing is synced. A place that was punched is free like any
    /// other, and is punched again only once it was given out and freed
    /// again; an open knows of no hole, so the first calls behind it
    /// punch what was punched before.
    ///
    /// Where the file layer answers that it makes no holes, or the file
    /// system keeps none, nothing is changed, `holes` says so, and the
    /// file layer is not asked again. Any other failure of a punch is
    /// answered as it is. The free places that the call was to punch are
    /// punched from the highest down (H4): no call of the file layer was
    /// made for those below the range that was refused, which are as
    /// they were, and the places of that range are free and count as no
    /// holes, whatever part of them reads as zeros now.
    pub fn give_back(&self, most: usize) -> Result<GivenBack, Error> {
        self.give_back_of(Some(most))
    }

    /// Gives back the free places that the store has to spare: as
    /// [`Self::give_back`], with the count that the rule gives (H5) in
    /// place of a count of the caller's. `left` then holds the places
    /// that the rule left unpunched with those that a punch failed for.
    ///
    /// It is the call for whoever has no count of its own, behind each
    /// hand-over: it is cheap where nothing is to spare, since the look
    /// at the markers reads their names' counts and no file.
    pub fn give_back_spare(&self) -> Result<GivenBack, Error> {
        self.give_back_of(None)
    }

    /// [`Self::give_back`] of `most` places, or of what the rule spares.
    fn give_back_of(&self, most: Option<usize>) -> Result<GivenBack, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady {
                why: "the manifest is being replaced, or a write-back is under way",
            });
        };
        self.settle(true)?;
        // A look that was refused leaves the pin standing that it could
        // not release. What is free without it is punched all the same,
        // where the session goes on (H6).
        let looked = self.look(&[]).map(drop);
        if looked.is_err() && self.ended().is_some() {
            return looked.map(|()| GivenBack::default());
        }
        if self.core.no_holes.load(Ordering::Relaxed) {
            looked?;
            return Ok(GivenBack {
                left: self.state().ledger.unpunched()?,
                ..GivenBack::default()
            });
        }
        let (reserved, others) = {
            let mut state = self.state();
            let most = match most {
                Some(most) => most,
                None => {
                    let stands = !state.marked.is_empty();
                    match state.ledger.kept_unpunched(stands) {
                        Some(kept) => state.ledger.unpunched()?.saturating_sub(kept) as usize,
                        None => 0,
                    }
                }
            };
            state.ledger.reserve_holes(most)?
        };
        let mut given = GivenBack {
            holes: true,
            ..GivenBack::default()
        };
        // The reserved places that follow one another in a file are one
        // call, and the calls for them go from the highest down (H4):
        // where one is refused, none is made for those below it.
        let mut failed = None;
        let mut made = 0;
        let mut end = reserved.len();
        while end > 0 && failed.is_none() {
            let last = reserved[end - 1];
            let mut count = 1;
            while (end.checked_sub(1 + count as usize))
                .map(|at| reserved[at])
                .is_some_and(|before| {
                    before.file() == last.file() && before.index() + count == last.index()
                })
            {
                count += 1;
            }
            let first = reserved[end - count as usize];
            // A file that the store does not have was never written: its
            // places need no hole, and no call is made for them.
            let punched = match self.core.own_there(first.file()) {
                Some(file) => file.punch(first, count).map(|()| true),
                None => Ok(false),
            };
            match punched {
                Ok(called) => {
                    made += count as usize;
                    given.calls += u64::from(called);
                    given.places += u64::from(called) * u64::from(count);
                }
                Err(error) => failed = Some(error),
            }
            end -= count as usize;
        }
        // The planted defect: places that are held for another, whatever
        // the calls above answered.
        for place in &others {
            if let Some(file) = self.core.own_there(place.file()) {
                let _ = file.punch(*place, 1);
                self.core.pool.forget(*place);
            }
        }
        let left = {
            let mut state = self.state();
            state.ledger.holes_made(&reserved, made)?;
            state.ledger.unpunched()?
        };
        given.left = left;
        self.core.holes.fetch_add(given.places, Ordering::Relaxed);
        let punched = match failed {
            None => Ok(given),
            Some(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                self.core.no_holes.store(true, Ordering::Relaxed);
                given.holes = false;
                Ok(given)
            }
            Some(error) => Err(io("making holes of free places")(error)),
        };
        // The error of the look comes first: it is what is to be done
        // again.
        looked.and(punched)
    }
}

/// The pages of the state that a pin holds, to read.
///
/// Whoever holds this reads the images that the state names, whatever is
/// written afterwards, also once the pin is released (O3). Of what the
/// state stood for, a pin keeps the epoch alone across an open, so
/// nothing else of it is shown here.
#[derive(Clone, Debug)]
pub struct PinnedPages {
    view: View,
}

impl PinnedPages {
    /// The epoch of the state.
    pub fn epoch(&self) -> Epoch {
        self.view.epoch()
    }

    /// The page numbers that the state has, ascending.
    pub fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.view.numbers()
    }

    /// The place that the state names for `page`.
    pub fn place(&self, page: PageNumber) -> Option<Place> {
        self.view.table().place(page)
    }

    /// The image of `page` as the state has it.
    pub fn page(&self, page: PageNumber) -> Result<Pin<'_>, Error> {
        self.view.page(page)
    }
}

impl Store {
    /// Appends `entry` to the journal and makes it durable, which is left
    /// out with `durable` false, a planted defect. With an error, `true`
    /// says that the record is not in the journal and never will be, and
    /// `false` that the session has ended over it.
    fn record_entry(&self, entry: &Entry, durable: bool) -> Result<(), (Error, bool)> {
        let bytes = entry.encode().map_err(|error| (error, true))?;
        match self.journal().record_with(&bytes, durable) {
            Ok(()) => Ok(()),
            Err(NotRecorded::Failed(error)) => {
                Err((io("appending a record to the journal")(error), true))
            }
            Err(NotRecorded::NeedsFile) => Err((
                Error::NotReady {
                    why: "the journal needs another file, which the next base begins",
                },
                true,
            )),
            Err(NotRecorded::Unsettled(error)) => {
                self.end("whether a record of the journal is in force is not known");
                Err((Error::Unsettled { error }, false))
            }
            Err(NotRecorded::Ended(why)) => {
                self.end(why);
                Err((Error::Ended { why }, false))
            }
        }
    }

    /// Makes a pin of the state that `view` reads: until the pin is
    /// released, no place that the state names is written, punched or
    /// free, also after a crash.
    ///
    /// First the log is made durable up to the last commit, which the
    /// state is at or below (P8). Then the table of the state is written
    /// as pages of the pin's own, in places that are taken from their
    /// layout on, and the page files are made durable; then the record
    /// of the pin is appended to the journal and made durable. The pin
    /// stands once this has answered.
    ///
    /// What goes wrong before the record is appended leaves no pin, now
    /// or after a crash, and the places of its table are free again;
    /// where a sync of the log or of a page file failed, the session has
    /// ended as well. Where the sync of the record is refused, the answer is
    /// [`Error::Unsettled`]: the record is in the journal, and a crash
    /// keeps it or loses it. The session has ended with the places as
    /// they are, and the next open says whether the pin stands
    /// ([`Self::epoch_pins`]).
    ///
    /// The pin has no marker: it is its caller's, and nothing but
    /// [`Self::release_pin`] releases it.
    pub fn pin_epoch(&self, view: &View) -> Result<EpochPin, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady {
                why: "the manifest is being replaced, or a write-back is under way",
            });
        };
        self.settle(true)?;
        self.pin_with_turn(view, None)
    }

    /// Makes a pin as [`Self::pin_epoch`] does, for a caller that has the
    /// turn and has settled what was in doubt. `marked` is the id that
    /// the marker of the pin was made under, for the pin of a checkpoint.
    fn pin_with_turn(&self, view: &View, marked: Option<u64>) -> Result<EpochPin, Error> {
        // The log, before anything of the pin is written (P8). Without
        // the rule the defect: the pin's record can be durable and the
        // group of the commit that its state was published at lost.
        let rules = self.options().rules;
        let (last, durable) = self.versions();
        if durable < last && rules.holds(Rule::PinLogFirst) {
            self.sync_log()?;
        }
        let table = Arc::clone(view.table());
        let plan = ledger::lay_out_pin(&table, &mut |part| self.part(part))?;
        let not_made = |store: &Self, error: Error| {
            let _ = store.state().ledger.pin_not_made(&plan);
            error
        };
        let mut files = BTreeSet::new();
        for page in &plan.pages {
            self.core.pool.forget(page.place);
            let written = (self.core.own(page.place.file())).and_then(|file| {
                (file.write(page.place, &page.image)).map_err(io("writing the table of a pin"))
            });
            if let Err(error) = written {
                return Err(not_made(self, error));
            }
            files.insert(page.place.file());
        }
        if let Err(error) = self.name_page_files(&files, true) {
            return Err(not_made(self, error));
        }
        for file in (files.iter()).filter(|_| rules.holds(Rule::PinPagesFirst)) {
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
        // The record. Once it is durable the pin stands.
        let pin = EpochPin {
            id: marked.unwrap_or_else(|| self.journal().next_pin()),
            epoch: table.epoch(),
            directory: plan.lies.directory.clone(),
            marker: None,
        };
        let entry = Entry::PinMade(PinRecorded {
            id: pin.id,
            epoch: pin.epoch,
            directory: pin.directory.clone(),
            taken_back: plan.taken_back.clone(),
        });
        match self.record_entry(&entry, true) {
            Ok(()) => {}
            Err((error, true)) => return Err(not_made(self, error)),
            // Whether the pin stands is not known: its places stay as
            // they are, and the session takes no write any more.
            Err((error, false)) => return Err(error),
        }
        self.state().ledger.pin_made(pin.id, table, &plan)?;
        Ok(pin)
    }

    /// Releases the pin `id`: the record of the release is appended to
    /// the journal and made durable, and only then is what the pin alone
    /// held free. What goes wrong before the record is appended leaves
    /// the pin standing. Where the sync of the record is refused, the
    /// answer is [`Error::Unsettled`]: the record is in the journal, and
    /// a crash keeps it or loses it. The session has ended with what the
    /// pin held as it was, and the next open says whether the pin stands.
    ///
    /// A pin that has a marker is a checkpoint's and is refused
    /// ([`Error::CheckpointsPin`]): the store releases it by itself once
    /// the checkpoint is gone (`mark`, MR7).
    pub fn release_pin(&self, id: u64) -> Result<(), Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let Ok(_turn) = self.turn.try_lock() else {
            return Err(Error::NotReady {
                why: "the manifest is being replaced, or a write-back is under way",
            });
        };
        self.settle(true)?;
        if self.state().marked.contains_key(&id) {
            return Err(Error::CheckpointsPin { id });
        }
        self.release_with_turn(id)
    }

    /// Releases the pin `id` as [`Self::release_pin`] does, for a caller
    /// that has the turn and has settled what was in doubt.
    pub(super) fn release_with_turn(&self, id: u64) -> Result<(), Error> {
        let freed = ledger::release_plan(id, &mut |part| self.part(part))?;
        let entry = Entry::PinReleased {
            id,
            freed: freed.clone(),
        };
        // Without the rule the defect: the record is appended and not
        // made durable, and the places are free all the same.
        let durable = self.options().rules.holds(Rule::ReleaseDurable);
        (self.record_entry(&entry, durable)).map_err(|(error, _)| error)?;
        ledger::pin_released(id, &freed, &mut |part| self.part(part))
    }

    /// One part of a pass over the table of a pin (W15): the lock over
    /// what the store knows of itself is held for this part, and let go
    /// of before the next.
    fn part(&self, part: &mut dyn FnMut(&mut Ledger) -> Result<(), Error>) -> Result<(), Error> {
        let done = part(&mut self.state().ledger);
        #[cfg(test)]
        self.between_parts();
        done
    }

    /// Counts a part of a pass, and runs what a test has put between two
    /// parts, with no lock of the store held.
    #[cfg(test)]
    fn between_parts(&self) {
        self.core.parts.fetch_add(1, Ordering::Relaxed);
        let taken = (self.core.between.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(mut between) = taken {
            between(self);
            (self.core.between.lock())
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(between);
        }
    }

    /// Makes the store of a checkpoint in `dir`, which holds nothing or
    /// is not there: a store of the newest state, which stands on a pin
    /// of that state that the call makes. It is answered open.
    ///
    /// The pin has a marker (`mark`): a file in this store's directory,
    /// which has a second name in `dir` from the last step of the making
    /// on. From then on this store counts the names. Whoever removes
    /// the checkpoint removes its directory and tells nobody: at its
    /// next look this store finds one name left, and releases the pin.
    /// Before it makes anything, the call looks at the markers of the
    /// pins that stand, so that checkpoints which are made and removed
    /// leave no pin behind them, whatever else the store does meanwhile.
    ///
    /// Every page file of this store is linked into it under its number
    /// (`Vfs::hard_link`) and is inherited there: the checkpoint reads
    /// it and never writes, truncates or punches it, and what it writes
    /// goes to page files of its own, which have the numbers that are
    /// left. The table of the pin is the table of its base, and its
    /// manifest names the pin, so that it is told from a store of copied
    /// files. It is made as a store is (MK7): until its manifest is
    /// durable the directory is no store.
    ///
    /// The checkpoint is at the last commit that was published when the
    /// call took the state: the state and the end of the log are taken
    /// at one moment, which a commit waits for and no longer. No
    /// write-back is made for it. The pin holds the table of the state
    /// with the pages that the commits above the covered one adopted,
    /// and the groups of those commits are copied out of the log into
    /// the first file of the checkpoint's own log, up to the end that
    /// was taken. They are read through the handles that wrote them,
    /// with no lock held, so commits and a cut of the log go on beside
    /// the copy. An open of the checkpoint puts them into its layer as
    /// any open does, and finds the pages they adopt in its table.
    ///
    /// The pin is this store's to keep: while the checkpoint is there,
    /// this store neither writes nor punches a place that the state
    /// names. [`Self::release_pin`] refuses it.
    ///
    /// The store has to be at its path still, since its files are linked
    /// by their names: one whose directory was removed, renamed or
    /// replaced while it was open is refused ([`Error::Moved`]), and so
    /// the store of a checkpoint whose directory is gone makes no
    /// checkpoint of itself.
    ///
    /// An error does not say that there is no checkpoint. What goes
    /// wrong before the manifest of the checkpoint is given its name
    /// leaves a directory that is no store, which a making clears. From
    /// there on `dir` may be a store whatever is answered: the rename of
    /// the manifest or the sync of its name was refused, the markers
    /// were not given their names, or the open of the store that was
    /// made failed. The call made again asks: where the store is there
    /// it answers [`Error::Exists`], and an open then reads it, or
    /// refuses it by name where its markers do not hold its pin
    /// ([`Error::NotHeld`]): such a directory is to be removed. Where no
    /// store is there, the call makes the checkpoint, with a pin of its
    /// own, and can fail as any making can: with the file layer's error,
    /// or with a refusal of the directory, which is [`Error::Locked`]
    /// while another holds its lock and [`Error::NotAMaking`] where it
    /// holds what no making wrote.
    ///
    /// Whatever is answered, the pin of a call is released by the next
    /// look once its marker has one name: so behind an error that left
    /// `dir` without the names of its markers, and behind the removal of
    /// what the call left in `dir`.
    ///
    /// Between the record of a write-back and its hand-over
    /// ([`Made::hand_over`]) the call answers [`Error::NotReady`] and
    /// has made nothing: no pin, no marker, nothing in `dir`. The newest
    /// view is the state before that write-back then, and the log is cut
    /// up to the commit that its record covers, so the groups that the
    /// older state needs may be named no more. What the caller waits for
    /// is that hand-over, which whoever carried the write-back out makes
    /// next and which waits for nothing; the same call then makes the
    /// checkpoint. A base and the next write-back answer the same there.
    pub fn checkpoint(&self, dir: &Path) -> Result<Store, Error> {
        self.checkpoint_of(dir, true)
    }

    /// Makes a backup of the store in the directory `dir`: a checkpoint
    /// that is made of copies wherever `dir` lies (`make`, MK8), and so
    /// a store that shares no file with this one and stands on no pin.
    /// It is at the last commit that was published when the call took
    /// its state, as a checkpoint is, and it is an ordinary store: it
    /// opens with no marker, and it is copied, moved and restored as
    /// the directory of a closed store is.
    ///
    /// The call is [`Self::checkpoint`] in everything else: what it
    /// answers and when, what an error leaves in `dir`, and the pin,
    /// which holds the state while its pages are copied and is released
    /// by the look that the call makes before it answers, or by the
    /// store's next look. Commits and write-backs go on beside the copy;
    /// what the pin holds meanwhile is not free until that release.
    pub fn backup(&self, dir: &Path) -> Result<Store, Error> {
        self.checkpoint_of(dir, false)
    }

    /// [`Self::checkpoint`], or with no `links` [`Self::backup`].
    fn checkpoint_of(&self, dir: &Path, links: bool) -> Result<Store, Error> {
        if let Some(why) = self.ended() {
            return Err(Error::Ended { why });
        }
        let at_its_path = (self.core.lock.is_at(&self.core.dir.join(LOCK)))
            .map_err(io("looking at the lock file of a store"))?;
        if !at_its_path {
            return Err(Error::Moved);
        }
        let (pin, marker, table, lies, owners, sample) = {
            let Ok(_turn) = self.turn.try_lock() else {
                return Err(Error::NotReady {
                    why: "the manifest is being replaced, or a write-back is under way",
                });
            };
            self.settle(true)?;
            // The newest view is the state before a write-back that is
            // in force and not handed over, and the log may name no file
            // any more that holds the groups of the commits which the
            // record of that write-back covers.
            if self.state().ledger.owes_hand_over() {
                return Err(Error::NotReady {
                    why: "a write-back waits for its hand-over",
                });
            }
            self.look(&[])?;
            // The state and the end of the log, at one moment: a commit
            // holds the log's lock from its append to its publication.
            let (view, sample) = {
                let log = self.log();
                (self.view(), log.sample())
            };
            let table = Arc::clone(view.table());
            // The marker, durable with its name, before anything of the
            // pin (MR2). The making holds it alone from here until the
            // checkpoint has its names (MR3).
            let mark = Mark {
                held: true,
                pin: self.journal().next_pin(),
                through: self.core.stands_on.clone(),
                target: dir.to_path_buf(),
            };
            let named = self.core.pins_named.load(Ordering::Relaxed);
            let rules = self.options().rules;
            let marker = mark::make(&*self.core.vfs, &self.core.dir, &mark, named, rules)?;
            self.core.pins_named.store(true, Ordering::Relaxed);
            let pin = match self.pin_with_turn(&view, Some(mark.pin)) {
                Ok(pin) => pin,
                Err(error) => {
                    // No record of the pin was appended: no pin has the
                    // marker, now or after a crash. Where the record's
                    // sync was refused the marker stays: the next open
                    // says whether the pin stands, and releases one
                    // whose marker has one name.
                    if !matches!(error, Error::Unsettled { .. }) {
                        let path = mark::pin_mark(&self.core.dir, mark.pin);
                        let _ = self.core.vfs.remove_file(&path);
                    }
                    return Err(error);
                }
            };
            let mut state = self.state();
            state.marked.insert(pin.id, mark.target.clone());
            let standing = state.ledger.standing();
            let Some((_, _, lies)) = standing.into_iter().find(|(id, ..)| *id == pin.id) else {
                return Err(Error::NoPin { id: pin.id });
            };
            // The page files, behind the pin: the pages of its table may
            // lie in a file that the pin was the first to name.
            let owners: Vec<(u8, bool)> = (state.manifest.files.iter())
                .filter(|file| file.kind() == FileKind::Pages)
                .map(|file| (file.number() as u8, file.state() != FileState::Inherited))
                .collect();
            drop(state);
            (pin, marker, table, lies, owners, sample)
        };
        let made = (|| {
            // The groups that no record covers, behind the pin: the log
            // is durable up to the last of them (P8).
            let groups = match self.options().rules.holds(Rule::GroupsCopied) {
                true => sample.groups_above(table.head().covers)?,
                // The defect: the checkpoint is at the commit that the
                // pages cover.
                false => Vec::new(),
            };
            // Of each file, what the state and the pages of its table
            // need: that much is durable.
            let own = Lies {
                free_map: Vec::new(),
                ..lies
            };
            let extents = extents_of(&table, &own, &[], &owners, self.core.file_places())?;
            let files: Vec<(u8, u64)> = (extents.iter())
                .map(|(file, extent)| (*file, (u64::from(*extent) + 1) * PAGE_SIZE as u64))
                .collect();
            let on = StandsOn {
                from: &self.core.dir,
                pin: pin.id,
                table: &table,
                directory: &own.directory,
                files: &files,
                behind: self.core.stands_on.len(),
                groups: &groups,
                links,
            };
            let making = Making::begin(Arc::clone(&self.core.vfs), dir, self.options())?;
            making.finish_on(&on, &*self.core, marker)
        })();
        // The guard of the marker is let go of. Where the checkpoint has
        // no name of it, the pin holds nothing that anyone reads: behind
        // an error, and behind a copy, which stands on no pin (MK8).
        match &made {
            Ok(store) => {
                debug_assert!(
                    store.versions().0 == sample.last()
                        || !self.options().rules.holds(Rule::GroupsCopied)
                );
                match store.core.stands_on.is_empty() {
                    true => self.look_in_passing(),
                    false => self.state().ledger.checkpoint_made(),
                }
            }
            Err(_) => self.look_in_passing(),
        }
        made
    }

    /// The pages of the state that the pin `id` holds.
    pub fn pinned_pages(&self, id: u64) -> Result<PinnedPages, Error> {
        let table = self.state().ledger.pin_table(id);
        let table = table.ok_or(Error::NoPin { id })?;
        Ok(PinnedPages {
            view: self.view_of(table),
        })
    }

    /// The pins that stand, by their ids, each with its marker or with
    /// none.
    pub fn epoch_pins(&self) -> Vec<EpochPin> {
        let state = self.state();
        (state.ledger.standing().into_iter())
            .map(|(id, table, lies)| EpochPin {
                id,
                epoch: table.epoch(),
                directory: lies.directory,
                marker: state.marked.get(&id).cloned(),
            })
            .collect()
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
        // The second copy of the images is let go of before the frames
        // of the hand-over are made.
        drop(runs);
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
        // The numbers of the top's pages in order: an image is looked up
        // among them, and the top is not searched for each image.
        let mut kept: Vec<PageNumber> = top.iter().map(|(page, _)| *page).collect();
        kept.sort_unstable();
        let frames = (images.iter())
            .filter(|(_, page, _)| kept.binary_search(page).is_ok())
            .map(|(place, page, image)| Frame::of(image, *page, *place))
            .collect();

        // Of the other pages that it wrote, those come into the pool at
        // the hand-over whose image before the pool holds now, and then
        // those whose number is new: no more than the pool has room for
        // beside the top, which no frame takes the place of (W16). A
        // filler is the store's own and no page of the pool.
        let pool = &store.core.pool;
        let before = store.state().ledger.latest();
        let others = (images.iter())
            .filter(|(_, page, _)| kept.binary_search(page).is_err() && !reserved(*page));
        let (mut resident, mut new) = (Vec::new(), Vec::new());
        for (place, page, image) in others {
            match before.place(*page) {
                Some(old) if pool.holds(old) => resident.push((place, page, image)),
                Some(_) => {}
                None => new.push((place, page, image)),
            }
        }
        let written = (resident.into_iter().chain(new))
            .take(pool.room().saturating_sub(top.len()))
            .map(|(place, page, image)| Frame::of(image, *page, *place))
            .collect();
        Ok(Made {
            store,
            top,
            frames,
            written,
        })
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
    /// The images of the pages of the top that it wrote.
    frames: Vec<Arc<Frame>>,
    /// The images of other pages that it wrote, which come into the pool
    /// at the hand-over (W16).
    written: Vec<Arc<Frame>>,
}

impl Made<'_> {
    /// Publishes the write-back (W9), and answers the view of its epoch,
    /// which keeps the pages of the top that the write-back named. What
    /// it wrote beside the top is in the pool from here on as far as it
    /// was there before or is new, and what the pool had of the places
    /// that are free now is gone from it (W16).
    ///
    /// Behind it the store looks at the markers of its pins, where it
    /// has any and the turn is free (`mark`, MR4): a pin whose checkpoint
    /// is gone is released. What goes wrong there is not this call's to
    /// answer, and is left to the next look.
    pub fn hand_over(mut self) -> Result<View, Error> {
        let store = self.store;
        // The frames of the images before leave first, so that those of
        // the new images find their room, and the top is kept before
        // they come in: a frame that the view keeps is not evicted for
        // one of them.
        let epoch = self.publish()?;
        let view = store.keep_top(&self.top)?;
        store.bring_in(epoch, self.written);
        store.look_in_passing();
        Ok(view)
    }

    /// The first part of the hand-over: the newest state of the store is
    /// that of this write-back, whose epoch is answered, the pool has the
    /// images of the top that it wrote, and has no frame of a place that
    /// is free now.
    fn publish(&mut self) -> Result<Epoch, Error> {
        let store = self.store;
        for frame in std::mem::take(&mut self.frames) {
            store.core.pool.replace(frame);
        }
        let mut state = store.state();
        let table = state.ledger.hand_over()?;
        let epoch = table.epoch();
        state.view = store.view_of(table);
        // The view of the epoch before was the store's own hold on that
        // state: what nobody else holds of it is free here, and not only
        // at the beginning of the next session.
        state.ledger.released()?;
        let freed = state.ledger.take_freed();
        store.forget_frames(freed);
        Ok(epoch)
    }
}

#[cfg(test)]
mod tests;
