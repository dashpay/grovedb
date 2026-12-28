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
//!   and no sync. The only other call of the file layer that the append
//!   of a group can bring is the one append of a turn (L3).
//! - **L2. A session appends to files it made.** An open copies the groups
//!   it keeps of the session before into a file of its own and makes that
//!   durable through the handle that wrote it. A file of an earlier
//!   session is read and never written or synced.
//! - **L3. A file takes groups only once a durable manifest names it,
//!   and a turn to it is one append.** The file that the log turns to is
//!   made beforehand and named by a durable manifest, open, with its
//!   header alone. The turn appends its start record, which says where
//!   the file before it ends and which commit it comes after, and does
//!   nothing else: no sync, and no manifest. From then on that file takes
//!   the groups and the file before it takes none. The log turns behind
//!   the group that fills its file, and before a group where its file
//!   takes none any more (L4), each time where a file is ready. With no
//!   file ready the log does not turn: it goes on in the file it has,
//!   and where that file takes no group any more it says that it has to
//!   turn first.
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
//! - **L7. A sync of the log covers the files that the log turned from
//!   before the file that takes groups,** so a group is durable only once
//!   every group before it is. A manifest names a file that the log
//!   turned from closed only once that file is durable to its end, and
//!   names a file to turn to only where every file before the one that
//!   takes groups is closed. So at most two files of the log are open,
//!   and they are the last two.
//! - **L8. An open follows a start record only where it goes on.** A
//!   file that the manifest names open with its header alone, and whose
//!   first record is cut or does not hold its checksum, holds nothing,
//!   whether the file before it is open or closed: the log did not turn
//!   to it, or the turn was lost, and the log ends in the file before
//!   it. Such a file is the last that a manifest names, and one with a
//!   file behind it is damage. A first record that is whole and is no
//!   start record is no such leftover, and is refused (L6); so is a
//!   start record that is not whole where the manifest says that more
//!   of the file than its header is durable. A start record that is
//!   whole and does not say the end of the file before it and the
//!   commit of that file's last group ends the log in the file before
//!   it where that file is open: the end of that file was lost, and
//!   what came behind it with it, or the turn was given up, its append
//!   answered as failed, and the log went on in the file before. Behind
//!   a file that is closed, which a manifest names so only once it is
//!   durable to its end, such a start record is damage.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    header::{read_record, RecordHeader},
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
    /// An append to the file was taken back, and no sync that began
    /// after it has covered the file (L4).
    unsettled: bool,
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
            unsettled: false,
            #[cfg(test)]
            after: start.after,
            last,
        })
    }

    /// Makes the log file `id` of the store at `dir` with its header
    /// alone: a file for the log to turn to (L3). Neither the file nor
    /// its name is durable. Says with it whether a file lies under its
    /// name: the one that was made, or one that a creation left and
    /// could not remove.
    pub(crate) fn make_ready(vfs: &dyn Vfs, dir: &Path, id: FileId) -> (Result<Self, Error>, bool) {
        let path = dir.join(LOG_DIR).join(numbered_name(id, "log"));
        let made = (|| {
            let header = FileHeader::new(FileKind::Log, id.get()).map_err(Error::File)?;
            let file = (vfs.open(&path, OpenMode::Append(Create::New)))
                .map_err(io_error("making a file of the log"))?;
            if let Err(error) = file.append(&header.encode()) {
                drop(file);
                let _ = vfs.remove_file(&path);
                return Err(io_error("writing the header of a file of the log")(error));
            }
            Ok(Self {
                id,
                file: Arc::from(file),
                len: FileHeader::ENCODED_LEN as u64,
                synced: 0,
                unsettled: false,
                #[cfg(test)]
                after: CommitVersion::EMPTY,
                last: CommitVersion::EMPTY,
            })
        })();
        let left = made.is_ok() || vfs.open(&path, OpenMode::Read).is_ok();
        (made, left)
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

    /// Whether the file is durable up to its end, with what was taken
    /// back of it.
    fn durable(&self) -> bool {
        self.synced >= self.len && !self.unsettled
    }

    /// How a manifest names the file: closed, at its whole length, or
    /// open, with the length that is durable, which is that of its header
    /// where no more of it is.
    fn live(&self, closed: bool) -> Result<LiveFile, Error> {
        let (state, len) = if closed {
            (FileState::Closed, self.len)
        } else {
            let header = FileHeader::ENCODED_LEN as u64;
            (FileState::Open, self.synced.max(header))
        };
        LiveFile::new(FileKind::Log, state, self.id.get(), len).map_err(Error::File)
    }
}

/// One file of a sync of the log: the handle that wrote it, its id, the
/// length the sync covers, and whether an append to it had been taken
/// back when the sync was asked for.
#[derive(Debug)]
struct Synced {
    file: Arc<dyn VfsFile>,
    id: FileId,
    len: u64,
    unsettled: bool,
}

/// A sync of the log that is under way: the files it is of, in the order
/// of the log, and what it makes durable once it has answered.
#[derive(Debug)]
pub(crate) struct SyncTicket {
    files: Vec<Synced>,
    version: CommitVersion,
}

impl SyncTicket {
    /// Makes the sync, through the handles that wrote the files: of each
    /// file the log turned from, and then of the one that takes groups
    /// (L7).
    pub(crate) fn run(&self) -> io::Result<()> {
        (self.files.iter()).try_for_each(|synced| synced.file.sync_data())
    }
}

/// The files of the log as they stand at one moment, to read: of each
/// the handle that wrote it and the bytes of it that are whole groups,
/// the oldest first, and the version of the last group. Whoever takes it
/// holds the log's lock, so no group is half in it; whoever reads it
/// holds no lock, and reads no byte behind the lengths it was taken at.
#[derive(Debug)]
pub(crate) struct LogSample {
    files: Vec<(Arc<dyn VfsFile>, u64)>,
    last: CommitVersion,
}

impl LogSample {
    /// The version of the last group when the sample was taken.
    pub(crate) fn last(&self) -> CommitVersion {
        self.last
    }

    /// The groups of the commits above `covered`, up to the last of the
    /// sample, one behind the other: every one of them, or an error. The
    /// files are read through the handles that wrote them, so a file
    /// that the log was cut of meanwhile is read all the same.
    pub(crate) fn groups_above(&self, covered: CommitVersion) -> Result<Vec<u8>, Error> {
        let mut groups = Vec::new();
        let mut after = covered;
        for (file, len) in &self.files {
            let len = usize::try_from(*len).map_err(|_| Error::Damaged {
                what: "a file of the log is longer than memory",
            })?;
            let mut bytes = vec![0; len];
            (file.read_exact_at(&mut bytes, 0))
                .map_err(io_error("reading a file of the log for a checkpoint"))?;
            let (_, _, mut scanned) = scan(&bytes).map_err(Error::File)?;
            for (offset, group) in &mut scanned {
                if group.version() <= covered || group.version() > self.last {
                    continue;
                }
                // The groups of a log follow one another.
                if after.next() != Some(group.version()) {
                    return Err(Error::Damaged {
                        what: "the log does not hold the group of a commit above the covered one",
                    });
                }
                after = group.version();
                let end = offset as usize + group.encoded_len();
                groups.extend_from_slice(&bytes[offset as usize..end]);
            }
            if let Some(error) = scanned.failure() {
                return Err(Error::File(error));
            }
        }
        if after != self.last.max(covered) {
            return Err(Error::Damaged {
                what: "the log does not hold the group of a commit above the covered one",
            });
        }
        Ok(groups)
    }
}

/// The log of an open store.
#[derive(Debug)]
pub(crate) struct Log {
    vfs: Arc<dyn Vfs>,
    dir: PathBuf,
    /// The files that the log turned from and that the manifest still
    /// names, oldest first. They take no group any more.
    closed: Vec<LogFile>,
    /// The file that takes groups.
    active: LogFile,
    /// The file that the log turns to next: a durable manifest names it,
    /// open, and it holds its header alone (L3).
    ready: Option<LogFile>,
    /// Files that were ready and whose start record was not appended as
    /// it was given. A manifest may still name them; nothing is taken
    /// from them, and the next manifest of the log names them no more.
    spoiled: Vec<LogFile>,
    /// Whether the active file takes no group any more (L4).
    needs_turn: bool,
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
    /// The bytes at which the file that takes groups is full: the log
    /// turns behind the group that fills it, where a file is ready (L3).
    full: u64,
    /// How often the log turned to another file in this session.
    turns: u64,
    /// The rules that the log keeps: all of them, but in a test that
    /// takes one out.
    rules: Rules,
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
            ready: None,
            spoiled: Vec::new(),
            needs_turn: false,
            ended: None,
            last: active.last,
            durable: active.last,
            counter,
            address: address + active.len,
            last_id: active.id,
            active,
            full: u64::MAX,
            turns: 0,
            rules: Rules::ALL,
        }
    }

    /// This log, keeping `rules` and no others.
    pub(crate) fn keeping(mut self, rules: Rules) -> Self {
        self.rules = rules;
        self
    }

    /// This log, whose file that takes groups is full at `full` bytes.
    pub(crate) fn full_at(mut self, full: u64) -> Self {
        self.full = full;
        self
    }

    /// The files of the log as they stand now, for whoever copies the
    /// groups of the commits that no record covers into a checkpoint.
    pub(crate) fn sample(&self) -> LogSample {
        let files = (self.closed.iter().chain([&self.active]))
            .map(|file| (Arc::clone(&file.file), file.len))
            .collect();
        LogSample {
            files,
            last: self.last,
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

    /// Whether a turn is due: the file that takes groups takes none any
    /// more, or it holds a group and as many bytes as a file is full at.
    pub(crate) fn is_due(&self) -> bool {
        let full = self.active.len > FIRST_ITEM_OFFSET && self.active.len >= self.full;
        self.needs_turn || full
    }

    /// How often the log turned to another file in this session.
    pub(crate) fn turns(&self) -> u64 {
        self.turns
    }

    /// Whether a file is ready for the log to turn to.
    pub(crate) fn has_ready(&self) -> bool {
        self.ready.is_some()
    }

    /// A durable manifest names `file`, open, with its header alone: the
    /// log can turn to it (L3).
    pub(crate) fn ready(&mut self, file: LogFile) {
        self.ready = Some(file);
    }

    /// Turns the log to the file that is ready (L3): one append, that of
    /// its start record. With no file ready it answers that the log has
    /// to turn first. An append that did not put the record there as it
    /// was given leaves a file that is ready no more: whatever it holds,
    /// a start record with no group behind it or less, an open takes
    /// nothing from it (L8).
    fn turn(&mut self) -> Result<(), NotAppended> {
        let Some(mut next) = self.ready.take() else {
            return Err(NotAppended::NeedsTurn);
        };
        let start = LogStart {
            base: self.address,
            after: self.last,
        };
        let mut bytes = Vec::with_capacity(FIRST_ITEM_OFFSET as usize);
        let written = FileHeader::new(FileKind::Log, next.id.get())
            .and_then(|header| write_file_start(&header, &start, &mut bytes));
        let header = FileHeader::ENCODED_LEN;
        let appended = match written {
            Ok(()) => next.file.append(&bytes[header..]),
            Err(error) => Err(io::Error::other(error.to_string())),
        };
        match appended {
            Ok(at) if at == next.len => {}
            Ok(_) | Err(_) => {
                self.spoiled.push(next);
                return Err(NotAppended::NeedsTurn);
            }
        }
        next.len = bytes.len() as u64;
        next.last = self.last;
        #[cfg(test)]
        {
            next.after = self.last;
        }
        // The address of the log counts every byte of its files: the
        // file's own beginning lies behind the last group before it.
        self.address += next.len;
        let before = std::mem::replace(&mut self.active, next);
        self.closed.push(before);
        self.needs_turn = false;
        self.turns += 1;
        Ok(())
    }

    /// Turns the log to the file that is ready, where a turn is due
    /// ([`Self::is_due`]). Says whether it turned: it does not where
    /// nothing asks for a turn, where no file is ready, and where the
    /// turn's append failed.
    pub(crate) fn turn_where_due(&mut self) -> bool {
        self.ended.is_none() && self.is_due() && self.turn().is_ok()
    }

    /// A turn as the tests of the log make it.
    #[cfg(test)]
    pub(crate) fn turn_now(&mut self) -> Result<(), NotAppended> {
        self.turn()
    }

    /// Appends the group of the commit `facts.version`, which is the one
    /// after the last (L1). `Ok` says that the commit has happened.
    pub(crate) fn append(&mut self, group: &[u8], facts: &GroupFacts) -> Result<(), NotAppended> {
        if let Some(why) = self.ended {
            return Err(NotAppended::Ended(why));
        }
        if self.needs_turn {
            self.turn()?;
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
        // The group that fills the file is its last, and so is one that
        // is in a file which takes no more: the log turns behind it, by
        // the one append, where a file is ready (L3). A turn that fails
        // leaves the log in the file it has; the commit has happened.
        if self.is_due() && self.ready.is_some() {
            let _ = self.turn();
        }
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
                self.active.unsettled = true;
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
        // The files that the log turned from come first (L7). The
        // defect: they are left out.
        let before = (self.closed.iter()).filter(|_| self.rules.holds(Rule::BeforeFirst));
        let files: Vec<Synced> = (before.chain([&self.active]))
            .filter(|file| !file.durable())
            .map(|file| Synced {
                file: Arc::clone(&file.file),
                id: file.id,
                len: file.len,
                unsettled: file.unsettled,
            })
            .collect();
        if files.is_empty() {
            self.durable = self.last;
            return Ok(None);
        }
        Ok(Some(SyncTicket {
            files,
            version: self.last,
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
        for synced in &ticket.files {
            let closed = self.closed.iter_mut().find(|file| file.id == synced.id);
            let file = if self.active.id == synced.id {
                Some(&mut self.active)
            } else {
                closed
            };
            if let Some(file) = file {
                file.synced = file.synced.max(synced.len);
                // What was taken back after the sync was asked for waits
                // for the next.
                if synced.unsettled {
                    file.unsettled = false;
                }
            }
        }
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

    /// The id of the file that the log is given next. Whoever makes that
    /// file does so with no lock of the log held
    /// ([`LogFile::make_ready`]), and says with [`Self::used`] that the
    /// id is used up.
    pub(crate) fn next_id(&self) -> Result<FileId, Error> {
        if let Some(why) = self.ended {
            return Err(Error::Ended { why });
        }
        FileId::new(self.last_id.get().wrapping_add(1)).ok_or(Error::Damaged {
            what: "the ids of the files of the log are used up",
        })
    }

    /// The id `id` is used up: its file was made, or a creation left one
    /// under its name and could not remove it, which keeps the name until
    /// the next open.
    pub(crate) fn used(&mut self, id: FileId) {
        if id.get() > self.last_id.get() {
            self.last_id = id;
        }
    }

    /// The file for the log to turn to, as the tests of the log make it:
    /// every group durable, and the file made. No manifest names it yet.
    #[cfg(test)]
    pub(crate) fn next_file(&mut self) -> Result<LogFile, Error> {
        self.sync()?;
        let id = self.next_id()?;
        let (made, left) = LogFile::make_ready(&*self.vfs, &self.dir, id);
        if left {
            self.used(id);
        }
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

    /// Whether every file that the log turned from is durable to its
    /// end: only then does a manifest name a file to turn to (L7).
    pub(crate) fn turned_from_are_durable(&self) -> bool {
        self.closed.iter().all(LogFile::durable)
    }

    /// The files of the log as a manifest names them now (L7): those the
    /// log turned from, closed where they are durable to their end; the
    /// one that takes groups, open; and the file to turn to, open, which
    /// is `made` where one was made for this manifest and the one that is
    /// ready otherwise. A file that is ready no more is not named.
    pub(crate) fn live(&self, made: Option<&LogFile>) -> Result<Vec<LiveFile>, Error> {
        let mut files = Vec::with_capacity(self.closed.len() + 2);
        for file in &self.closed {
            // The defect: closed at its length, whatever is durable.
            let closed = file.durable() || !self.rules.holds(Rule::ClosedOnceDurable);
            files.push(file.live(closed)?);
        }
        files.push(self.active.live(false)?);
        if let Some(ready) = made.or(self.ready.as_ref()) {
            files.push(ready.live(false)?);
        }
        Ok(files)
    }

    /// The manifest that was to name `made` was not made: the file is
    /// removed, and the log stays where it is.
    pub(crate) fn unmade(&mut self, made: LogFile) {
        let path = (self.dir.join(LOG_DIR)).join(numbered_name(made.id, "log"));
        drop(made);
        let _ = self.vfs.remove_file(&path);
    }

    /// A durable manifest names no file that is ready no more: they are
    /// removed. A file that cannot be removed stays, and is no file of
    /// the store.
    pub(crate) fn cleared(&mut self) {
        for file in self.spoiled.drain(..) {
            let path = (self.dir.join(LOG_DIR)).join(numbered_name(file.id, "log"));
            drop(file);
            let _ = self.vfs.remove_file(&path);
        }
    }

    /// The oldest file of the log, with the version of the last group
    /// before it: where an open begins to read.
    #[cfg(test)]
    pub(crate) fn first(&self) -> (FileId, CommitVersion) {
        let first = self.closed.first().unwrap_or(&self.active);
        (first.id, first.after)
    }

    /// The bytes of the file that takes groups.
    #[cfg(test)]
    pub(crate) fn active_len(&self) -> u64 {
        self.active.len
    }

    /// The files at the head of the log that a manifest need not name any
    /// more: those the log turned from whose every group is of a commit
    /// up to `covered`, as far as the file behind each is durable up to
    /// its start record. The log then goes on at that file's first group,
    /// and an open finds its start there.
    pub(crate) fn covered(&self, covered: CommitVersion) -> usize {
        let behind = (self.closed.iter().skip(1)).chain([&self.active]);
        (self.closed.iter().zip(behind))
            .take_while(|(file, behind)| {
                file.last <= covered && file.durable() && behind.synced >= FIRST_ITEM_OFFSET
            })
            .count()
    }

    /// How many files the log turned from.
    pub(crate) fn turned_from(&self) -> usize {
        self.closed.len()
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

/// Whether a whole record lies behind the header of the file `bytes`: a
/// frame that is all there and holds its checksum, of whatever length. A
/// crash leaves no such frame of a turn that was lost.
fn holds_a_whole_record(bytes: &[u8]) -> bool {
    (bytes.get(FileHeader::ENCODED_LEN..))
        .is_some_and(|behind| read_record(behind, RecordHeader::MAX_PAYLOAD_LEN).is_ok())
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
    // Whether the file before the one that is read is open.
    let mut before_open = false;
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
        // At most two files of the log are open, the last two (L7).
        if !closed && at + 2 < listed.len() {
            return Err(Error::Damaged {
                what: "more than the last two files of the log are open",
            });
        }
        // A file that the manifest names with its header alone is the one
        // the log turns to next, or one it turned to with nothing of the
        // turn durable: a file is made to turn to only behind a sync, so
        // no manifest names a file behind it (L8).
        let header_alone = !closed && live.valid_len() <= FileHeader::ENCODED_LEN as u64;
        if header_alone && at + 1 < listed.len() {
            return Err(Error::Damaged {
                what: "a file of the log that is named with its header alone has a file behind it",
            });
        }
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
        let header = FileHeader::decode_as(&bytes, FileKind::Log).map_err(Error::File)?;
        if header.file_id() != Some(id) {
            return Err(Error::Damaged {
                what: "a file of the log has the header of another file",
            });
        }
        let (_, start, mut groups) = match scan(&bytes) {
            // A file that the manifest names with its header alone, and
            // whose first record is cut or does not hold its checksum,
            // holds nothing, whatever the file before it is: the log did
            // not turn to it, or the turn was lost (L8). A first record
            // that is whole is no such leftover: it is refused, like one
            // that is not whole where the manifest says that more of the
            // file is durable, and like that of the first file (L6).
            Err(lignin_format::v2::Error::Frame(_))
                if at > 0 && header_alone && !holds_a_whole_record(&bytes) =>
            {
                break;
            }
            scanned => scanned.map_err(Error::File)?,
        };
        match after {
            // The log begins at or below the commit that the pages cover.
            None if start.after > covered => {
                return Err(Error::Damaged {
                    what: "the log begins above the commit that the pages cover",
                });
            }
            Some(last) if start.after != last || start.base != read.address => {
                // Behind a file that is open, the end of that file was
                // lost, and what came behind it with it, or the turn to
                // this file was given up and the log went on in the file
                // before: either way the log ends there (L8). The
                // defect: the file is taken all the same.
                match before_open {
                    true if rules.holds(Rule::StartGoesOn) => break,
                    true => {}
                    false => {
                        return Err(Error::Damaged {
                            what: "a file of the log does not go on where the file before it ends",
                        });
                    }
                }
            }
            _ => {}
        }
        before_open = !closed;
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
            // A frame that is cut or damaged is the end of the groups of a
            // file that is open: one that took groups when the session
            // ended, or the one it had turned from and not closed yet.
            Some(lignin_format::v2::Error::Frame(_)) if !closed => {}
            // A kind that this version does not give, in a frame whose
            // checksum holds, was written by a later one.
            Some(lignin_format::v2::Error::Body(Fault::RecordKind))
                if closed || rules.holds(Rule::KnownKinds) =>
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
