//! The log of the store: the groups of its commits, in files of its own.
//!
//! A commit has happened when its group is in the log
//! (`docs/lignindb/transactions.md`, CM9). The bytes of a group are the
//! caller's, in the format of `docs/lignindb/v2-log.md`; the log appends
//! them, makes them durable, and gives them back to an open.
//!
//! # Rules
//!
//! - **L1. One group is one append,** to the one file that takes groups,
//!   and nothing else: no sync, no turn to another file.
//! - **L2. A session appends to files it made.** An open copies the groups
//!   it keeps of the session before into a file of its own and makes that
//!   durable through the handle that wrote it. A file of an earlier
//!   session is read and never written or synced.
//! - **L3. A file takes groups only once a durable manifest names it.**
//!   A turn to another file begins by closing the log to groups: from
//!   then until the turn is made or given up it takes none, so that the
//!   file it leaves ends where the manifest of the turn says. Its groups
//!   are made durable, and the file it turns to is made, with no lock of
//!   the log held.
//! - **L4. A group whose append failed is not in the log and never will
//!   be.** Where the append left nothing, the file is made durable as it
//!   is before the failure is answered, so that no crash brings the group
//!   back; where it left a part, or bytes of the group's length that are
//!   not the group's, nothing completes them. The file takes no group any
//!   more: the log turns to another file first, which closes this one at
//!   the length of its groups. Where the append left the whole group as
//!   it was given, the group is in the log and the commit has happened,
//!   whatever the file layer answered; the file takes no group behind it
//!   either, and the log turns before the next. Where the log cannot
//!   tell, it says that it does not know, and takes nothing more in this
//!   session.
//! - **L5. A sync that failed cannot be made good:** from then on the log
//!   makes nothing durable in this session, and says so.
//! - **L6. A log ends at the first group that is not whole.** What a scan
//!   meets in a frame that is cut or whose checksum does not hold is the
//!   end of the log. What it meets in frames whose checksums hold and
//!   cannot read is no end: the store is refused, by the name of a later
//!   version where it is a kind of record or of entry that this one does
//!   not give, and nothing is cut.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    v2::{
        file::{FileHeader, FileKind},
        log::{scan, write_file_start, Entry, LogStart, FIRST_ITEM_OFFSET},
        manifest::{FileState, LiveFile, Position},
        Adopted, Counter, Fault,
    },
    CommitVersion, FileId,
};
use lignin_io::{Create, OpenMode, Vfs, VfsFile};

use super::{
    error::Error,
    files::{io as io_error, numbered_name, LOG_DIR},
    rules::{Rule, Rules},
};

/// What a group says that the store itself has to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupFacts {
    /// The version of the commit.
    pub(crate) version: CommitVersion,
    /// The identity counter after the commit.
    pub(crate) counter: Counter,
    /// The pages the commit adopted from a load, in the group's order.
    pub(crate) adopted: Vec<Adopted>,
}

/// Reads `group` as the one whole group of the commit after `after`, and
/// nothing behind it.
pub(crate) fn group_facts(group: &[u8], after: CommitVersion) -> Result<GroupFacts, Error> {
    // A group is read as a log file reads it: behind a header and a start
    // record that says which commit the file comes after.
    let mut file = Vec::with_capacity(FIRST_ITEM_OFFSET as usize + group.len());
    let header = FileHeader::new(FileKind::Log, FileId::MIN.get()).map_err(Error::File)?;
    write_file_start(&header, &LogStart { base: 0, after }, &mut file).map_err(Error::File)?;
    file.extend_from_slice(group);
    let (_, _, mut groups) = scan(&file).map_err(Error::File)?;
    let Some((_, read)) = groups.next() else {
        return Err(Error::Group(groups.failure()));
    };
    if read.encoded_len() != group.len() {
        return Err(Error::Group(None));
    }
    let adopted = (read.entries())
        .filter_map(|entry| match entry {
            Entry::Adopted(adopted) => Some(adopted),
            _ => None,
        })
        .collect();
    Ok(GroupFacts {
        version: read.version(),
        counter: read.counter(),
        adopted,
    })
}

/// Why an append did not put its group into the log.
#[derive(Debug)]
pub(crate) enum NotAppended {
    /// The group is not in the log and never will be (L4). The log takes
    /// no group until it has turned to another file.
    Failed(io::Error),
    /// The append was taken back: the file has the length it had, and a
    /// crash can still bring its bytes back until the file is made
    /// durable as it is. Whoever appended has the log synced, with no
    /// lock of the log held, before it answers that the commit has failed
    /// (L4). The log takes no group until it has turned to another file.
    TakenBack(io::Error),
    /// Whether the group is in the log, now or after a crash, is not
    /// known. The log takes nothing more in this session.
    Unsettled(io::Error),
    /// The log has to turn to another file first: an append failed before.
    NeedsTurn,
    /// The log takes nothing more in this session, since this.
    Ended(&'static str),
}

/// A file of the log that this session made.
#[derive(Debug)]
pub(crate) struct LogFile {
    id: FileId,
    file: Arc<dyn VfsFile>,
    /// The length of the file: its header, its start record and the groups
    /// that are in it.
    len: u64,
    /// The length that is known to be durable.
    synced: u64,
    /// The version of the last group before the file, and of the last in
    /// it.
    #[cfg(test)]
    after: CommitVersion,
    last: CommitVersion,
}

impl LogFile {
    /// Makes the log file `id` of the store at `dir`, which comes after
    /// the commit `after` and begins at the address `base` of the log,
    /// with `groups` as its first groups, the last of them that of the
    /// commit `last`. Neither the file nor its name is durable.
    pub(crate) fn create(
        vfs: &dyn Vfs,
        dir: &Path,
        id: FileId,
        start: LogStart,
        groups: &[u8],
        last: CommitVersion,
    ) -> Result<Self, Error> {
        let mut bytes = Vec::with_capacity(FIRST_ITEM_OFFSET as usize + groups.len());
        let header = FileHeader::new(FileKind::Log, id.get()).map_err(Error::File)?;
        write_file_start(&header, &start, &mut bytes).map_err(Error::File)?;
        bytes.extend_from_slice(groups);
        let path = dir.join(LOG_DIR).join(numbered_name(id, "log"));
        let file = (vfs.open(&path, OpenMode::Append(Create::New)))
            .map_err(io_error("making a file of the log"))?;
        if let Err(error) = file.append(&bytes) {
            drop(file);
            let _ = vfs.remove_file(&path);
            return Err(io_error("writing the start of a file of the log")(error));
        }
        Ok(Self {
            id,
            file: Arc::from(file),
            len: bytes.len() as u64,
            synced: 0,
            #[cfg(test)]
            after: start.after,
            last,
        })
    }

    /// The file's id.
    pub(crate) fn id(&self) -> FileId {
        self.id
    }

    /// The handle that wrote the file, for a sync of several files
    /// together.
    pub(crate) fn handle(&self) -> &dyn VfsFile {
        &*self.file
    }

    /// Says that a sync through the file's handle covered all of it.
    pub(crate) fn synced(&mut self) {
        self.synced = self.len;
    }

    /// How a manifest names the file: `open` while it takes groups, with
    /// the length that is durable, and closed at its whole length
    /// otherwise.
    fn live(&self, open: bool) -> Result<LiveFile, Error> {
        let (state, len) = if open {
            (FileState::Open, self.synced.max(FIRST_ITEM_OFFSET))
        } else {
            (FileState::Closed, self.len)
        };
        LiveFile::new(FileKind::Log, state, self.id.get(), len).map_err(Error::File)
    }
}

/// A turn of the log that is under way: the file it makes, and whether
/// the log had asked for a turn before it began.
#[derive(Debug)]
pub(crate) struct Turning {
    id: FileId,
    start: LogStart,
    asked: bool,
}

impl Turning {
    /// Makes the file that the log turns to, which comes after the last
    /// group. Says with it whether a file lies under its name: the one
    /// that was made, or one that a creation left and could not remove.
    pub(crate) fn make(&self, vfs: &dyn Vfs, dir: &Path) -> (Result<LogFile, Error>, bool) {
        let made = LogFile::create(vfs, dir, self.id, self.start, &[], self.start.after);
        let path = dir.join(LOG_DIR).join(numbered_name(self.id, "log"));
        let left = made.is_ok() || vfs.open(&path, OpenMode::Read).is_ok();
        (made, left)
    }
}

/// A sync of the log that is under way: the file it is of, and what it
/// makes durable once it has answered.
#[derive(Debug)]
pub(crate) struct SyncTicket {
    file: Arc<dyn VfsFile>,
    id: FileId,
    len: u64,
    version: CommitVersion,
    /// The appends that had been taken back when the sync was asked for.
    taken_back: u64,
}

impl SyncTicket {
    /// Makes the sync, through the handle that wrote the file.
    pub(crate) fn run(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

/// The log of an open store.
#[derive(Debug)]
pub(crate) struct Log {
    vfs: Arc<dyn Vfs>,
    dir: PathBuf,
    /// The files that take no group any more and that the manifest still
    /// names, oldest first.
    closed: Vec<LogFile>,
    /// The file that takes groups.
    active: LogFile,
    /// Whether the active file takes no group any more (L4), or a turn
    /// to another file is under way (L3).
    needs_turn: bool,
    /// How many appends were taken back, and how many of them a sync has
    /// covered: while they differ a sync has something to make durable
    /// though no group was added.
    taken_back: u64,
    settled: u64,
    /// Why the log takes nothing more in this session, if it does not.
    ended: Option<&'static str>,
    /// The version of the last group in the log, and of the last that is
    /// known to be durable.
    last: CommitVersion,
    durable: CommitVersion,
    /// The identity counter of the last group.
    counter: Counter,
    /// The address in the log of the byte behind its last group.
    address: u64,
    /// The highest id a file of the log was given.
    last_id: FileId,
}

impl Log {
    /// The log that goes on in `active`, a file that a durable manifest
    /// names, whose groups are durable. `address` is the address in the
    /// log of the file's first byte.
    pub(crate) fn new(
        vfs: Arc<dyn Vfs>,
        dir: &Path,
        active: LogFile,
        counter: Counter,
        address: u64,
    ) -> Self {
        Self {
            vfs,
            dir: dir.to_path_buf(),
            closed: Vec::new(),
            needs_turn: false,
            taken_back: 0,
            settled: 0,
            ended: None,
            last: active.last,
            durable: active.last,
            counter,
            address: address + active.len,
            last_id: active.id,
            active,
        }
    }

    /// The version of the last group in the log.
    pub(crate) fn last(&self) -> CommitVersion {
        self.last
    }

    /// The version of the last group that is known to be durable.
    pub(crate) fn durable(&self) -> CommitVersion {
        self.durable
    }

    /// The identity counter of the last group.
    pub(crate) fn counter(&self) -> Counter {
        self.counter
    }

    /// The highest id a file of the log was given.
    #[cfg(test)]
    pub(crate) fn last_id(&self) -> FileId {
        self.last_id
    }

    /// Why the log takes nothing more in this session, if it does not.
    pub(crate) fn ended(&self) -> Option<&'static str> {
        self.ended
    }

    /// Whether the log has to turn to another file before it takes a
    /// group.
    pub(crate) fn needs_turn(&self) -> bool {
        self.needs_turn
    }

    /// Appends the group of the commit `facts.version`, which is the one
    /// after the last (L1). `Ok` says that the commit has happened.
    pub(crate) fn append(&mut self, group: &[u8], facts: &GroupFacts) -> Result<(), NotAppended> {
        if let Some(why) = self.ended {
            return Err(NotAppended::Ended(why));
        }
        if self.needs_turn {
            return Err(NotAppended::NeedsTurn);
        }
        let before = self.active.len;
        match self.active.file.append(group) {
            Ok(at) if at == before => {}
            Ok(_) => {
                // The file is not where the log has it: nothing is known
                // of what a recovery reads there.
                self.ended = Some("a group of the log was appended at another place than its own");
                return Err(NotAppended::Unsettled(io::Error::other(
                    "the log file had another length than the log knew",
                )));
            }
            Err(error) => self.failed(group, before, error)?,
        }
        self.active.len = before + group.len() as u64;
        self.active.last = facts.version;
        self.last = facts.version;
        self.counter = facts.counter;
        self.address += group.len() as u64;
        Ok(())
    }

    /// What an append that failed leaves (L4). `Ok` says that the group is
    /// in the log all the same.
    fn failed(&mut self, group: &[u8], before: u64, error: io::Error) -> Result<(), NotAppended> {
        let unsettled = |log: &mut Self, error| {
            log.ended = Some("an append to the log failed, and what it left is not known");
            Err(NotAppended::Unsettled(error))
        };
        let whole = before + group.len() as u64;
        match self.active.file.len() {
            // The file has the length it had. What was written and taken
            // back a crash can still bring back, until the file is
            // durable as it is.
            // That sync is made by whoever appended, with no lock of the
            // log held, like every sync of the log.
            Ok(len) if len == before => {
                self.needs_turn = true;
                self.taken_back += 1;
                Err(NotAppended::TakenBack(error))
            }
            // A part of the group stays. No recovery takes a group from
            // it, and no crash completes it.
            Ok(len) if len < whole => {
                self.needs_turn = true;
                Err(NotAppended::Failed(error))
            }
            // All of the group's length is there. The group is in the log
            // if its bytes are there as they were given, whatever the file
            // layer answered: a recovery would take it.
            Ok(len) if len == whole => {
                let mut back = vec![0; group.len()];
                match self.active.file.read_exact_at(&mut back, before) {
                    // The handle that answered an error for an append may
                    // append no more: the file takes no group behind this
                    // one.
                    Ok(()) if back == group => {
                        self.needs_turn = true;
                        Ok(())
                    }
                    // Bytes of its length that are not its bytes: no
                    // recovery takes a group from them.
                    Ok(()) => {
                        self.needs_turn = true;
                        Err(NotAppended::Failed(error))
                    }
                    Err(read) => {
                        self.needs_turn = true;
                        unsettled(self, read)
                    }
                }
            }
            Ok(_) | Err(_) => {
                self.needs_turn = true;
                unsettled(self, error)
            }
        }
    }

    /// What a sync of the log is to cover, or `None` where every group is
    /// durable. Whoever was given it makes the sync with no lock of the
    /// log held, and says how it went with [`Self::end_sync`].
    pub(crate) fn begin_sync(&mut self) -> Result<Option<SyncTicket>, Error> {
        if let Some(why) = self.ended {
            return Err(Error::Ended { why });
        }
        if self.active.synced >= self.active.len && self.settled == self.taken_back {
            self.durable = self.last;
            return Ok(None);
        }
        Ok(Some(SyncTicket {
            file: Arc::clone(&self.active.file),
            id: self.active.id,
            len: self.active.len,
            version: self.last,
            taken_back: self.taken_back,
        }))
    }

    /// Takes the answer of the sync of `ticket` (L5), and answers the
    /// version of the last group that is durable.
    pub(crate) fn end_sync(
        &mut self,
        ticket: SyncTicket,
        result: io::Result<()>,
    ) -> Result<CommitVersion, Error> {
        if let Err(error) = result {
            self.ended = Some("a sync of the log failed");
            return Err(io_error("syncing the log")(error));
        }
        let closed = self.closed.iter_mut().find(|file| file.id == ticket.id);
        let file = if self.active.id == ticket.id {
            Some(&mut self.active)
        } else {
            closed
        };
        if let Some(file) = file {
            file.synced = file.synced.max(ticket.len);
        }
        self.settled = self.settled.max(ticket.taken_back);
        self.durable = self.durable.max(ticket.version);
        Ok(self.durable)
    }

    /// Makes every group of the log durable (L5), and answers the version
    /// of the last, as the tests of the log do it. The store makes the two
    /// halves itself, with no lock of the log held over the sync between
    /// them.
    #[cfg(test)]
    pub(crate) fn sync(&mut self) -> Result<CommitVersion, Error> {
        match self.begin_sync()? {
            None => Ok(self.durable),
            Some(ticket) => {
                let result = ticket.run();
                self.end_sync(ticket, result)
            }
        }
    }

    /// Begins a turn of the log to another file (L3). From here on the
    /// log takes no group, until the turn is made ([`Self::turned`]) or
    /// given up ([`Self::not_turned`]): so the file that the turn closes
    /// ends where the manifest of the turn says it does. No call of the
    /// file layer is made here: whoever turns the log has it synced and
    /// makes the file ([`Turning::make`]) with no lock of the log held.
    pub(crate) fn begin_turn(&mut self) -> Result<Turning, Error> {
        if let Some(why) = self.ended {
            return Err(Error::Ended { why });
        }
        let id = FileId::new(self.last_id.get().wrapping_add(1)).ok_or(Error::Damaged {
            what: "the ids of the files of the log are used up",
        })?;
        let asked = std::mem::replace(&mut self.needs_turn, true);
        Ok(Turning {
            id,
            start: LogStart {
                base: self.address,
                after: self.last,
            },
            asked,
        })
    }

    /// The turn `turning` was given up: the log takes groups again, if it
    /// did before the turn began.
    pub(crate) fn not_turned(&mut self, turning: &Turning) {
        self.needs_turn = turning.asked;
    }

    /// The id of the file of `turning` is used up: the file was made, or
    /// a creation left one under its name and could not remove it, which
    /// keeps the name until the next open.
    pub(crate) fn used(&mut self, turning: &Turning) {
        if turning.id.get() > self.last_id.get() {
            self.last_id = turning.id;
        }
    }

    /// A whole turn up to the file, as the tests of the log make it: every
    /// group durable, and the file the log turns to. The log takes groups
    /// meanwhile, as it did before.
    #[cfg(test)]
    pub(crate) fn next_file(&mut self) -> Result<LogFile, Error> {
        self.sync()?;
        let turning = self.begin_turn()?;
        let (made, left) = turning.make(&*self.vfs, &self.dir);
        if left {
            self.used(&turning);
        }
        self.not_turned(&turning);
        made
    }

    /// An append as the tests of the log make it: one that was taken back
    /// is settled by a sync before the failure is answered, as the store
    /// does it.
    #[cfg(test)]
    pub(crate) fn append_settled(
        &mut self,
        group: &[u8],
        facts: &GroupFacts,
    ) -> Result<(), NotAppended> {
        match self.append(group, facts) {
            Err(NotAppended::TakenBack(error)) => match self.sync() {
                Ok(_) => Err(NotAppended::Failed(error)),
                Err(Error::Io { error, .. }) => {
                    self.ended = Some("an append to the log failed, and what it left is not known");
                    Err(NotAppended::Unsettled(error))
                }
                Err(_) => Err(NotAppended::Unsettled(error)),
            },
            other => other,
        }
    }

    /// The files of the log as a manifest names them once the log has
    /// turned to `next`, or as it names them now.
    pub(crate) fn live(&self, next: Option<&LogFile>) -> Result<Vec<LiveFile>, Error> {
        let mut files = Vec::with_capacity(self.closed.len() + 2);
        for file in &self.closed {
            files.push(file.live(false)?);
        }
        files.push(self.active.live(next.is_none())?);
        if let Some(next) = next {
            files.push(next.live(true)?);
        }
        Ok(files)
    }

    /// The manifest that was to name `next` was not made: the file is
    /// removed, and the log stays where it is.
    pub(crate) fn unmade(&mut self, next: LogFile) {
        let path = (self.dir.join(LOG_DIR)).join(numbered_name(next.id, "log"));
        drop(next);
        let _ = self.vfs.remove_file(&path);
    }

    /// A durable manifest names `next`: the log has turned to it.
    pub(crate) fn turned(&mut self, next: LogFile) {
        // The address of the log counts every byte of its files: the
        // file's own beginning lies behind the last group before it.
        self.address += next.len;
        let before = std::mem::replace(&mut self.active, next);
        self.closed.push(before);
        self.needs_turn = false;
    }

    /// The oldest file of the log, with the version of the last group
    /// before it: where an open begins to read.
    #[cfg(test)]
    pub(crate) fn first(&self) -> (FileId, CommitVersion) {
        let first = self.closed.first().unwrap_or(&self.active);
        (first.id, first.after)
    }

    /// The bytes of the file that takes groups.
    pub(crate) fn active_len(&self) -> u64 {
        self.active.len
    }

    /// The closed files whose every group is of a commit up to `covered`:
    /// a manifest need not name them any more. With `turning` the file
    /// that takes groups counts as closed, as it is once the log has
    /// turned.
    pub(crate) fn covered(&self, covered: CommitVersion, turning: bool) -> usize {
        let closed = (self.closed.iter())
            .take_while(|file| file.last <= covered)
            .count();
        let all = turning && closed == self.closed.len() && self.active.last <= covered;
        closed + usize::from(all)
    }

    /// A durable manifest names the first `count` closed files no more:
    /// they are removed. A file that cannot be removed stays, and is no
    /// file of the store.
    pub(crate) fn dropped(&mut self, count: usize) {
        for file in self.closed.drain(..count) {
            let path = (self.dir.join(LOG_DIR)).join(numbered_name(file.id, "log"));
            drop(file);
            let _ = self.vfs.remove_file(&path);
        }
    }
}

/// What an open read of the log.
#[derive(Debug, Default)]
pub(crate) struct LogRead {
    /// The bytes of the groups above the covered commit, one behind the
    /// other, with what each says.
    pub(crate) groups: Vec<u8>,
    pub(crate) facts: Vec<GroupFacts>,
    /// The version of the last group of the log, and the identity counter
    /// it has.
    pub(crate) last: Option<(CommitVersion, Counter)>,
    /// The address in the log of the byte behind the last group.
    pub(crate) address: u64,
}

/// Reads the log that `files` name, from the position `from` on: the
/// groups of the commits above `covered` (L6). The position is that of a
/// group in the first of the files, or its end; what lies before it in
/// that file is not taken.
pub(crate) fn read_log(
    vfs: &dyn Vfs,
    dir: &Path,
    files: &[LiveFile],
    from: Position,
    covered: CommitVersion,
    rules: Rules,
) -> Result<LogRead, Error> {
    let mut read = LogRead::default();
    let mut after = None;
    let listed: Vec<&LiveFile> = (files.iter())
        .filter(|file| file.kind() == FileKind::Log && file.number() >= from.file.get())
        .collect();
    if listed.first().map(|file| file.number()) != Some(from.file.get()) {
        return Err(Error::Damaged {
            what: "the manifest names no file of the log where the log goes on",
        });
    }
    for (at, live) in listed.iter().enumerate() {
        let id = FileId::new(live.number()).ok_or(Error::Damaged {
            what: "the manifest names a file of the log with no id",
        })?;
        let path = dir.join(LOG_DIR).join(numbered_name(id, "log"));
        let file =
            (vfs.open(&path, OpenMode::Read)).map_err(io_error("opening a file of the log"))?;
        let len = file
            .len()
            .map_err(io_error("asking for the length of a file of the log"))?;
        let closed = live.state() == FileState::Closed;
        let open = !closed && at + 1 == listed.len();
        if len < live.valid_len() {
            return Err(Error::Damaged {
                what: "a file of the log is shorter than the manifest says",
            });
        }
        let len = if closed { live.valid_len() } else { len };
        let mut bytes = vec![
            0;
            usize::try_from(len).map_err(|_| Error::Damaged {
                what: "a file of the log is longer than memory",
            })?
        ];
        (file.read_exact_at(&mut bytes, 0)).map_err(io_error("reading a file of the log"))?;
        let (header, start, mut groups) = scan(&bytes).map_err(Error::File)?;
        if header.file_id() != Some(id) {
            return Err(Error::Damaged {
                what: "a file of the log has the header of another file",
            });
        }
        match after {
            // The log begins at or below the commit that the pages cover.
            None if start.after > covered => {
                return Err(Error::Damaged {
                    what: "the log begins above the commit that the pages cover",
                });
            }
            Some(last) if start.after != last || start.base != read.address => {
                return Err(Error::Damaged {
                    what: "a file of the log does not go on where the file before it ends",
                });
            }
            _ => {}
        }
        read.address = start.base;
        let mut last = start.after;
        // In the file the position lies in, the groups before it are not
        // the log's any more: the base has them. Every file behind it is
        // read from its first group.
        let begin = if at == 0 {
            from.offset
        } else {
            FIRST_ITEM_OFFSET
        };
        let mut met = false;
        for (offset, group) in &mut groups {
            last = group.version();
            read.last = Some((group.version(), group.counter()));
            met |= offset == begin;
            if offset < begin {
                continue;
            }
            if group.version() > covered || !rules.holds(Rule::AboveCovered) {
                let end = offset as usize + group.encoded_len();
                read.groups.extend_from_slice(&bytes[offset as usize..end]);
                read.facts.push(GroupFacts {
                    version: group.version(),
                    counter: group.counter(),
                    adopted: (group.entries())
                        .filter_map(|entry| match entry {
                            Entry::Adopted(adopted) => Some(adopted),
                            _ => None,
                        })
                        .collect(),
                });
            }
        }
        if !(met || groups.valid_len() == begin) {
            return Err(Error::Damaged {
                what: "the log does not go on where the manifest says: no group begins there",
            });
        }
        read.address += groups.valid_len();
        after = Some(last);
        match groups.failure() {
            None => {}
            // A frame that is cut or damaged is the end of the log, in the
            // file that took groups when the session ended.
            Some(lignin_format::v2::Error::Frame(_)) if open => {}
            // A kind that this version does not give, in a frame whose
            // checksum holds, was written by a later one.
            Some(lignin_format::v2::Error::Body(Fault::RecordKind))
                if !open || rules.holds(Rule::KnownKinds) =>
            {
                return Err(Error::LaterVersion {
                    what: "a record or an entry of the log",
                });
            }
            Some(lignin_format::v2::Error::Body(Fault::RecordKind)) => {}
            Some(error) => return Err(Error::File(error)),
        }
    }
    let proven = after.ok_or(Error::Damaged {
        what: "the manifest names no file of the log where the log goes on",
    })?;
    if proven < covered {
        return Err(Error::Damaged {
            what: "the pages cover a commit that the log does not have",
        });
    }
    Ok(read)
}

#[cfg(test)]
mod tests;
