//! The journal of the store: the records of its write-backs, in a file of
//! its own.
//!
//! A write-back is in force when its record is durable in the journal: the
//! record names the place of every image it wrote, and before it is
//! durable nothing names them. The bytes of a record are those of
//! `docs/lignindb/v2-files.md`.
//!
//! # Rules
//!
//! - **JL1. One record is one append and one sync,** through the handle
//!   that appended it, and nothing else. The record counts once the sync
//!   has answered.
//! - **JL2. A session appends to a file it made.** A file of an earlier
//!   session is read and never written or synced.
//! - **JL3. A file takes records only once a durable manifest names it.**
//!   A base begins a file of the journal, and the file before it is
//!   removed only once the manifest of that base is durable.
//! - **JL4. A record whose append failed is not in the journal and never
//!   will be.** Where the append left nothing, the file is made durable
//!   as it is before the failure is answered, so that no crash brings the
//!   record back; where it left a part, or bytes of the record's length
//!   that are not the record's, nothing completes them. The file takes no
//!   record any more: a base begins another file first. Where the append
//!   left the whole record as it was given, the record is in the file and
//!   goes on to its sync, whatever the file layer answered; the file
//!   takes no record behind it either. Where the journal cannot tell, it
//!   says that it does not know, and takes nothing more in this session.
//! - **JL5. A sync that failed cannot be made good:** whether the record
//!   is in force is not known, and the journal takes nothing more in this
//!   session.
//! - **JL6. A journal ends at the first record that is not whole.** What a
//!   scan meets in a frame that is cut or whose checksum does not hold is
//!   the end of the journal. What it meets in frames whose checksums hold
//!   and cannot read is no end: the store is refused, by the name of a
//!   later version where it is a kind of record that this one does not
//!   give, and nothing is cut.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use lignin_format::{
    v2::{
        file::{FileHeader, FileKind},
        journal::{
            scan, write_file_start, write_pin_released, PinMadeParts, PinParts, Record,
            WriteBackParts,
        },
        manifest::{FileState, LiveFile, Position},
        Adopted, Counter, Epoch, Fault, Moved, PageNumber, PagePlace, Place,
    },
    CommitVersion, FileId,
};
use lignin_io::{Create, OpenMode, Vfs, VfsFile};

use super::{
    error::Error,
    files::{io as io_error, numbered_name, JOURNAL_DIR},
    rules::{Rule, Rules},
};

/// A write-back record as the store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recorded {
    /// The epoch the write-back makes.
    pub(crate) epoch: Epoch,
    /// The commit it covers.
    pub(crate) covers: CommitVersion,
    /// The identity counter.
    pub(crate) counter: Counter,
    /// The root of the flat tree, if the store has one.
    pub(crate) flat_root: Option<PageNumber>,
    /// Each page it wrote with its place, and each number it gave up.
    pub(crate) pages: Vec<PagePlace>,
    /// The places it frees.
    pub(crate) freed: Vec<Place>,
    /// The pages that the commits it covers adopted from a load.
    pub(crate) adopted: Vec<Adopted>,
    /// Every node it gave a place.
    pub(crate) moved: Vec<Moved>,
}

impl Recorded {
    /// The bytes of the record, in the frames of its parts.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        let parts = WriteBackParts {
            epoch: self.epoch,
            covers: self.covers,
            counter: self.counter,
            flat_root: self.flat_root,
            pages: &self.pages,
            freed: &self.freed,
            adopted: &self.adopted,
            moved: &self.moved,
        };
        parts.write(&mut bytes).map_err(Error::File)?;
        Ok(bytes)
    }
}

/// The record of a pin that was made, as the store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinRecorded {
    /// The pin's id.
    pub(crate) id: u64,
    /// The epoch of the state it holds.
    pub(crate) epoch: Epoch,
    /// The places of the directory pages of that state's table.
    pub(crate) directory: Vec<Place>,
    /// The places it takes back.
    pub(crate) taken_back: Vec<Place>,
}

/// A record of the journal as the store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    /// A write-back.
    WriteBack(Recorded),
    /// A pin was made.
    PinMade(PinRecorded),
    /// The pin `id` was released, which frees `freed`.
    PinReleased {
        /// The pin's id.
        id: u64,
        /// The places its release frees.
        freed: Vec<Place>,
    },
}

impl Entry {
    /// The bytes of the record, in the frames of its parts.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        match self {
            Self::WriteBack(record) => return record.encode(),
            Self::PinMade(pin) => {
                let parts = PinMadeParts {
                    pin: PinParts {
                        id: pin.id,
                        epoch: pin.epoch,
                        directory: &pin.directory,
                    },
                    taken_back: &pin.taken_back,
                };
                parts.write(&mut bytes).map_err(Error::File)?;
            }
            Self::PinReleased { id, freed } => {
                write_pin_released(*id, freed, &mut bytes).map_err(Error::File)?;
            }
        }
        Ok(bytes)
    }
}

/// Why a record is not in force.
#[derive(Debug)]
pub(crate) enum NotRecorded {
    /// The record is not in the journal and never will be (JL4). The
    /// journal takes no record until a base has begun another file.
    Failed(io::Error),
    /// Whether the record is in force, now or after a crash, is not known
    /// (JL4, JL5). The journal takes nothing more in this session.
    Unsettled(io::Error),
    /// A base has to begin another file first: an append failed before.
    NeedsFile,
    /// The journal takes nothing more in this session, since this.
    Ended(&'static str),
}

/// A file of the journal that this session made.
#[derive(Debug)]
pub(crate) struct JournalFile {
    id: FileId,
    file: Box<dyn VfsFile>,
    /// The length of the file: its header and the records that are in it.
    len: u64,
}

impl JournalFile {
    /// Makes the journal file `id` of the store at `dir`, with `records`,
    /// the bytes of whole records, as its first. Neither the file nor its
    /// name is durable.
    pub(crate) fn create(
        vfs: &dyn Vfs,
        dir: &Path,
        id: FileId,
        records: &[u8],
    ) -> Result<Self, Error> {
        let mut bytes = Vec::with_capacity(FileHeader::ENCODED_LEN + records.len());
        let header = FileHeader::new(FileKind::Journal, id.get()).map_err(Error::File)?;
        write_file_start(&header, &mut bytes).map_err(Error::File)?;
        bytes.extend_from_slice(records);
        let path = dir.join(JOURNAL_DIR).join(numbered_name(id, "jnl"));
        let file = (vfs.open(&path, OpenMode::Append(Create::New)))
            .map_err(io_error("making a file of the journal"))?;
        if let Err(error) = file.append(&bytes) {
            drop(file);
            let _ = vfs.remove_file(&path);
            return Err(io_error("writing the start of a file of the journal")(
                error,
            ));
        }
        Ok(Self {
            id,
            file,
            len: bytes.len() as u64,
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

    /// The bytes of the records that are in the file.
    fn records_len(&self) -> u64 {
        (self.len).saturating_sub(FileHeader::ENCODED_LEN as u64)
    }

    /// Where the journal goes on in the file: behind its last record.
    pub(crate) fn position(&self) -> Position {
        Position {
            file: self.id,
            offset: self.len,
        }
    }

    /// How a manifest names the file: open, at the length it had when the
    /// manifest was made.
    pub(crate) fn live(&self) -> Result<LiveFile, Error> {
        LiveFile::new(FileKind::Journal, FileState::Open, self.id.get(), self.len)
            .map_err(Error::File)
    }
}

/// The journal of an open store.
#[derive(Debug)]
pub(crate) struct Journal {
    vfs: Arc<dyn Vfs>,
    dir: PathBuf,
    /// The file that takes records.
    active: JournalFile,
    /// Whether the active file takes no record any more (JL4).
    needs_file: bool,
    /// Why the journal takes nothing more in this session, if it does not.
    ended: Option<&'static str>,
    /// The highest id a file of the journal was given.
    last_id: FileId,
    /// How many pins this session was given an id for.
    pins_made: u32,
    /// The bytes of the records in the file that takes records, for
    /// whoever asks without the journal's lock: a base begins a file with
    /// none, and an open begins its file with the records that no base
    /// holds, so they are the records behind the base in force.
    behind: Arc<AtomicU64>,
}

impl Journal {
    /// The journal that goes on in `active`, a file that a durable
    /// manifest names and whose every record is durable.
    pub(crate) fn new(vfs: Arc<dyn Vfs>, dir: &Path, active: JournalFile) -> Self {
        Self {
            vfs,
            dir: dir.to_path_buf(),
            needs_file: false,
            ended: None,
            last_id: active.id,
            pins_made: 0,
            behind: Arc::new(AtomicU64::new(active.records_len())),
            active,
        }
    }

    /// The count of the bytes of the records behind the base in force,
    /// which the journal keeps as it appends and begins files.
    pub(crate) fn behind(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.behind)
    }

    /// An id for a pin that this session makes: the id of the file that
    /// takes records, and the count of the pins of the session. No file
    /// of the journal is given an id twice, so no pin is.
    pub(crate) fn next_pin(&mut self) -> u64 {
        self.pins_made += 1;
        (u64::from(self.active.id.get()) << 32) | u64::from(self.pins_made)
    }

    /// The file that takes records.
    #[cfg(test)]
    pub(crate) fn active(&self) -> &JournalFile {
        &self.active
    }

    /// The highest id a file of the journal was given.
    #[cfg(test)]
    pub(crate) fn last_id(&self) -> FileId {
        self.last_id
    }

    /// Why the journal takes nothing more in this session, if it does not.
    #[cfg(test)]
    pub(crate) fn ended(&self) -> Option<&'static str> {
        self.ended
    }

    /// Whether a base has to begin another file before the journal takes
    /// a record.
    #[cfg(test)]
    pub(crate) fn needs_file(&self) -> bool {
        self.needs_file
    }

    /// Appends `record` and makes it durable (JL1). `Ok` says that the
    /// write-back is in force.
    pub(crate) fn record(&mut self, record: &[u8]) -> Result<(), NotRecorded> {
        self.record_with(record, true)
    }

    /// As [`Self::record`]. With `durable` false it is a planted defect:
    /// the record is appended and not made durable.
    pub(crate) fn record_with(&mut self, record: &[u8], durable: bool) -> Result<(), NotRecorded> {
        if let Some(why) = self.ended {
            return Err(NotRecorded::Ended(why));
        }
        if self.needs_file {
            return Err(NotRecorded::NeedsFile);
        }
        let before = self.active.len;
        match self.active.file.append(record) {
            Ok(at) if at == before => {}
            Ok(_) => {
                self.ended =
                    Some("a record of the journal was appended at another place than its own");
                return Err(NotRecorded::Unsettled(io::Error::other(
                    "the journal file had another length than the journal knew",
                )));
            }
            Err(error) => self.failed(record, before, error)?,
        }
        if durable && let Err(error) = self.active.file.sync_data() {
            self.ended = Some("a sync of the journal failed");
            return Err(NotRecorded::Unsettled(error));
        }
        self.active.len = before + record.len() as u64;
        (self.behind).store(self.active.records_len(), Ordering::Relaxed);
        Ok(())
    }

    /// What an append that failed leaves (JL4). `Ok` says that the record
    /// is in the file all the same, and is still to be made durable.
    fn failed(&mut self, record: &[u8], before: u64, error: io::Error) -> Result<(), NotRecorded> {
        self.needs_file = true;
        let unsettled = |journal: &mut Self, error| {
            journal.ended = Some("an append to the journal failed, and what it left is not known");
            Err(NotRecorded::Unsettled(error))
        };
        let whole = before + record.len() as u64;
        match self.active.file.len() {
            // The file has the length it had. What was written and taken
            // back a crash can still bring back, until the file is durable
            // as it is.
            Ok(len) if len == before => match self.active.file.sync_data() {
                Ok(()) => Err(NotRecorded::Failed(error)),
                Err(sync) => unsettled(self, sync),
            },
            // A part of the record stays. No recovery takes a record from
            // it, and no crash completes it.
            Ok(len) if len < whole => Err(NotRecorded::Failed(error)),
            // All of the record's length is there: the record is in the
            // file if its bytes are there as they were given.
            Ok(len) if len == whole => {
                let mut back = vec![0; record.len()];
                match self.active.file.read_exact_at(&mut back, before) {
                    // The handle that answered an error for an append may
                    // append no more: the file takes no record behind this
                    // one.
                    Ok(()) if back == record => Ok(()),
                    Ok(()) => Err(NotRecorded::Failed(error)),
                    Err(read) => unsettled(self, read),
                }
            }
            Ok(_) | Err(_) => unsettled(self, error),
        }
    }

    /// Makes the file that the next base begins the journal in. It takes
    /// records once [`Self::began`] was told that a durable manifest names
    /// it (JL3).
    pub(crate) fn next_file(&mut self) -> Result<JournalFile, Error> {
        let id = FileId::new(self.last_id.get().wrapping_add(1)).ok_or(Error::Damaged {
            what: "the ids of the files of the journal are used up",
        })?;
        let made = JournalFile::create(&*self.vfs, &self.dir, id, &[]);
        // A file that the creation left and could not remove keeps its
        // name until the next open: its id is used up.
        let path = (self.dir.join(JOURNAL_DIR)).join(numbered_name(id, "jnl"));
        if made.is_ok() || self.vfs.open(&path, OpenMode::Read).is_ok() {
            self.last_id = id;
        }
        made
    }

    /// A durable manifest names `next` and no longer the file before it:
    /// the journal goes on in `next`, and the file before is removed. A
    /// file that cannot be removed stays, and is no file of the store.
    pub(crate) fn began(&mut self, next: JournalFile) {
        let before = std::mem::replace(&mut self.active, next);
        (self.behind).store(self.active.records_len(), Ordering::Relaxed);
        self.needs_file = false;
        let path = (self.dir.join(JOURNAL_DIR)).join(numbered_name(before.id, "jnl"));
        drop(before);
        let _ = self.vfs.remove_file(&path);
    }

    /// The planted defect of `Rule::JournalCut`: the name of the file
    /// that takes records is removed while the manifest in force still
    /// names it.
    pub(crate) fn cut_early(&mut self) {
        let path = (self.dir.join(JOURNAL_DIR)).join(numbered_name(self.active.id, "jnl"));
        let _ = self.vfs.remove_file(&path);
    }

    /// The manifest that named `next` was not made: the file is removed,
    /// and the journal stays where it is.
    pub(crate) fn not_begun(&mut self, next: JournalFile) {
        let path = (self.dir.join(JOURNAL_DIR)).join(numbered_name(next.id, "jnl"));
        drop(next);
        let _ = self.vfs.remove_file(&path);
    }
}

/// The write-back records of [`read_entries`], for the tests of a journal
/// that holds no record of a pin.
#[cfg(test)]
pub(crate) fn read_journal(
    vfs: &dyn Vfs,
    dir: &Path,
    files: &[LiveFile],
    from: Position,
    rules: Rules,
) -> Result<Vec<Recorded>, Error> {
    let entries = read_entries(vfs, dir, files, from, rules)?;
    Ok((entries.into_iter())
        .map(|entry| match entry {
            Entry::WriteBack(record) => record,
            other => panic!("the journal holds {other:?}"),
        })
        .collect())
}

/// Reads the journal that `files` name from `from` on: the records
/// behind that position, in their order (JL6).
pub(crate) fn read_entries(
    vfs: &dyn Vfs,
    dir: &Path,
    files: &[LiveFile],
    from: Position,
    rules: Rules,
) -> Result<Vec<Entry>, Error> {
    let mut records = Vec::new();
    let listed: Vec<&LiveFile> = (files.iter())
        .filter(|file| file.kind() == FileKind::Journal && file.number() >= from.file.get())
        .collect();
    if listed.first().map(|file| file.number()) != Some(from.file.get()) {
        return Err(Error::Damaged {
            what: "the manifest names no file of the journal where the journal goes on",
        });
    }
    for (at, live) in listed.iter().enumerate() {
        let id = FileId::new(live.number()).ok_or(Error::Damaged {
            what: "the manifest names a file of the journal with no id",
        })?;
        let path = dir.join(JOURNAL_DIR).join(numbered_name(id, "jnl"));
        let file =
            (vfs.open(&path, OpenMode::Read)).map_err(io_error("opening a file of the journal"))?;
        let len =
            (file.len()).map_err(io_error("asking for the length of a file of the journal"))?;
        if len < live.valid_len() {
            return Err(Error::Damaged {
                what: "a file of the journal is shorter than the manifest says",
            });
        }
        let last = at + 1 == listed.len();
        let open = live.state() == FileState::Open && last;
        let len = if open { len } else { live.valid_len() };
        let mut bytes = vec![
            0;
            usize::try_from(len).map_err(|_| Error::Damaged {
                what: "a file of the journal is longer than memory",
            })?
        ];
        (file.read_exact_at(&mut bytes, 0)).map_err(io_error("reading a file of the journal"))?;
        let (header, mut scan) = scan(&bytes).map_err(Error::File)?;
        if header.file_id() != Some(id) {
            return Err(Error::Damaged {
                what: "a file of the journal has the header of another file",
            });
        }
        // In the file the base's position lies in, the records before it
        // are of the base: one applied again could free a place that the
        // base itself uses.
        let begin = match at == 0 && rules.holds(Rule::FromPosition) {
            true => from.offset,
            false => 0,
        };
        let mut met = begin <= FileHeader::ENCODED_LEN as u64;
        for (offset, framed) in &mut scan {
            met |= offset == begin;
            if offset < begin {
                continue;
            }
            if !met {
                break;
            }
            match framed.record().map_err(Error::File)? {
                Record::WriteBack(record) => records.push(Entry::WriteBack(Recorded {
                    epoch: record.epoch,
                    covers: record.covers,
                    counter: record.counter,
                    flat_root: record.flat_root,
                    pages: record.pages.iter().collect(),
                    freed: record.freed.iter().collect(),
                    adopted: record.adopted.iter().collect(),
                    moved: record.moved.iter().collect(),
                })),
                Record::PinMade(record) => records.push(Entry::PinMade(PinRecorded {
                    id: record.pin.id,
                    epoch: record.pin.epoch,
                    directory: record.pin.places().collect(),
                    taken_back: record.taken_back.iter().collect(),
                })),
                Record::PinReleased(record) => records.push(Entry::PinReleased {
                    id: record.id,
                    freed: record.freed.iter().collect(),
                }),
            }
        }
        if !(met || scan.valid_len() == begin) {
            return Err(Error::Damaged {
                what: "the journal does not go on where the manifest says: no record begins there",
            });
        }
        match scan.failure() {
            None => {}
            // A frame that is cut or damaged is the end of the journal, in
            // the file that took records when the session ended.
            Some(lignin_format::v2::Error::Frame(_)) if open => {}
            // A kind that this version does not give, in a frame whose
            // checksum holds, was written by a later one.
            Some(lignin_format::v2::Error::Body(Fault::RecordKind))
                if !open || rules.holds(Rule::KnownKinds) =>
            {
                return Err(Error::LaterVersion {
                    what: "a record of the journal",
                });
            }
            Some(lignin_format::v2::Error::Body(Fault::RecordKind)) => {}
            Some(error) => return Err(Error::File(error)),
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
