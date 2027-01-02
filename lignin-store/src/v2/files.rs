//! The files of a store: their names, the page files, the marker of a
//! making, the manifest, and what a directory holds.
//!
//! ```text
//! <store>/
//!   LOCK              one process at a time
//!   MANIFEST          what an open starts from, replaced whole
//!   MAKING            the marker of a making that has not ended
//!   pages/01.pg       a page file, by its number from 1 to 63
//!   log/00000001.log  a file of the log, by its id
//!   journal/00000001.jnl
//! ```
//!
//! A page file is read through one of two types. One reads and has no
//! other call, and it is all the store has of a file that it inherited.
//! The other is a file the store writes: it reads through the same handle
//! that writes and syncs, so that a sync is made through the handle that
//! made the changes.

use std::{
    ffi::OsStr,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use lignin_format::{
    v2::{
        file::{FileHeader, FileKind},
        manifest::Manifest,
        Image, Place, PAGE_SIZE,
    },
    FileId,
};
use lignin_io::{Create, EntryKind, OpenMode, Vfs, VfsFile, VfsLock};

use super::error::Error;

/// The name of the lock file.
pub const LOCK: &str = "LOCK";
/// The name of the manifest.
pub const MANIFEST: &str = "MANIFEST";
/// The name a manifest has while it is written.
pub const MANIFEST_TMP: &str = "MANIFEST.tmp";
/// The name of the marker of a making.
pub const MARKER: &str = "MAKING";
/// The directory of the page files.
pub const PAGES_DIR: &str = "pages";
/// The directory of the log.
pub const LOG_DIR: &str = "log";
/// The directory of the journal.
pub const JOURNAL_DIR: &str = "journal";

/// What the marker of a making holds.
pub const MARKER_TEXT: &[u8] = b"LigninDB: a store is being made in this directory.\n";

const PAGE: u64 = PAGE_SIZE as u64;

pub(crate) fn io(doing: &'static str) -> impl Fn(io::Error) -> Error {
    move |error| Error::Io { doing, error }
}

/// The name of the page file `file`.
pub fn page_file_name(file: u8) -> String {
    format!("{file:02}.pg")
}

/// The number of the page file with this name, or `None` for a name that
/// no page file has.
pub fn page_file_number(name: &OsStr) -> Option<u8> {
    let digits = name.to_str()?.strip_suffix(".pg")?;
    if digits.len() != 2 || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let number: u8 = digits.parse().ok()?;
    (1..=Place::MAX_FILE).contains(&number).then_some(number)
}

/// The name of the file `id` of the log (`"log"`) or of the journal
/// (`"jnl"`).
pub fn numbered_name(id: FileId, extension: &str) -> String {
    format!("{:08}.{extension}", id.get())
}

/// The id of the numbered file with this name and extension, or `None`.
pub fn numbered_id(name: &OsStr, extension: &str) -> Option<FileId> {
    let digits = name.to_str()?.strip_suffix(extension)?.strip_suffix('.')?;
    let padded = digits.len() == 8;
    let in_full = digits.len() > 8 && !digits.starts_with('0');
    if !(padded || in_full) || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    FileId::new(digits.parse().ok()?)
}

/// The path of the page file `file` of the store at `dir`.
pub(crate) fn page_file_path(dir: &Path, file: u8) -> PathBuf {
    dir.join(PAGES_DIR).join(page_file_name(file))
}

/// The offset of `place` in its file.
const fn offset(place: Place) -> u64 {
    place.index() as u64 * PAGE
}

/// A page file that is read, and nothing else: the type has no call that
/// writes, truncates or punches.
#[derive(Debug)]
pub(crate) struct Readable {
    number: u8,
    file: Box<dyn VfsFile>,
}

impl Readable {
    /// Opens the page file `number` of the store at `dir` for reading.
    pub(crate) fn open(vfs: &dyn Vfs, dir: &Path, number: u8) -> Result<Self, Error> {
        Self::open_as(vfs, dir, number, OpenMode::Read)
    }

    fn open_as(vfs: &dyn Vfs, dir: &Path, number: u8, mode: OpenMode) -> Result<Self, Error> {
        let path = page_file_path(dir, number);
        let file = vfs.open(&path, mode).map_err(io("opening a page file"))?;
        // A page is read where the table says it lies: nothing is gained
        // by what the system would read ahead of it.
        file.reads_at_random();
        let mut header = [0; FileHeader::ENCODED_LEN];
        (file.read_exact_at(&mut header, 0)).map_err(io("reading the header of a page file"))?;
        let header = FileHeader::decode_as(&header, FileKind::Pages).map_err(Error::File)?;
        if header.page_file() != Some(number) {
            return Err(Error::Damaged {
                what: "a page file has the header of another page file",
            });
        }
        Ok(Self { number, file })
    }

    /// The file's length in bytes.
    pub(crate) fn len(&self) -> Result<u64, Error> {
        self.file
            .len()
            .map_err(io("asking for the length of a page file"))
    }

    /// Reads what lies at `place`, which is a place of this file. A place
    /// behind the end of the file reads as zeros, as a place that was
    /// never written does.
    pub(crate) fn read(&self, place: Place, image: &mut Image) -> io::Result<()> {
        debug_assert_eq!(place.file(), self.number);
        let read = self.file.read_at(image, offset(place))?;
        image[read..].fill(0);
        Ok(())
    }
}

/// A page file that the store writes.
#[derive(Debug)]
pub(crate) struct Own {
    read: Readable,
}

impl Own {
    /// Makes the page file `number` of the store at `dir`, with its
    /// header, which takes the place of the index zero. Neither the file
    /// nor its name is durable.
    pub(crate) fn create(vfs: &dyn Vfs, dir: &Path, number: u8) -> Result<Self, Error> {
        let path = page_file_path(dir, number);
        let header = FileHeader::new(FileKind::Pages, u32::from(number)).map_err(Error::File)?;
        let mut first = [0; PAGE_SIZE];
        first[..FileHeader::ENCODED_LEN].copy_from_slice(&header.encode());
        let file =
            (vfs.open(&path, OpenMode::Write(Create::New))).map_err(io("making a page file"))?;
        file.reads_at_random();
        if let Err(error) = file.write_at(&first, 0) {
            drop(file);
            let _ = vfs.remove_file(&path);
            return Err(io("writing the header of a page file")(error));
        }
        Ok(Self {
            read: Readable { number, file },
        })
    }

    /// Opens the page file `number` of the store at `dir` to write it.
    pub(crate) fn open(vfs: &dyn Vfs, dir: &Path, number: u8) -> Result<Self, Error> {
        let read = Readable::open_as(vfs, dir, number, OpenMode::Write(Create::Never))?;
        Ok(Self { read })
    }

    /// The file as one that is read.
    pub(crate) fn readable(&self) -> &Readable {
        &self.read
    }

    /// Writes `images`, one or more whole images that follow one another,
    /// from `place` on.
    pub(crate) fn write(&self, place: Place, images: &[u8]) -> io::Result<()> {
        debug_assert_eq!(place.file(), self.read.number);
        debug_assert!(images.len().is_multiple_of(PAGE_SIZE));
        self.read.file.write_at(images, offset(place))
    }

    /// Makes holes of the `count` places from `place` on: they read as
    /// zeros from then on, and the file keeps its length.
    pub(crate) fn punch(&self, place: Place, count: u32) -> io::Result<()> {
        debug_assert_eq!(place.file(), self.read.number);
        (self.read.file).punch_hole(offset(place), u64::from(count) * PAGE)
    }

    /// Makes what was written durable, through the handle that wrote it.
    pub(crate) fn sync(&self) -> io::Result<()> {
        self.read.file.sync_data()
    }

    /// The handle that writes the file, for a sync of several files
    /// together.
    pub(crate) fn handle(&self) -> &dyn VfsFile {
        &*self.read.file
    }
}

/// What a directory holds, as far as a store is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    /// There is no such directory.
    Nothing,
    /// The directory holds nothing, or nothing but a lock file.
    Empty,
    /// Something has the manifest's name, whatever else is there and
    /// whether or not it reads.
    Store {
        /// Whether the marker of a making is there as well.
        marker: bool,
        /// Whether what has the manifest's name is a file.
        file: bool,
    },
    /// The marker of a making is there, no manifest, and nothing that a
    /// making does not write: these files and these directories beside
    /// the marker and the lock file.
    Unfinished {
        /// The files.
        files: Vec<PathBuf>,
        /// The directories, which hold nothing but files of `files`.
        dirs: Vec<PathBuf>,
    },
    /// Something is there that is neither: this name.
    Foreign(String),
}

/// What a directory lists under the name of the lock file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockName {
    /// Nothing.
    Missing,
    /// A file.
    File,
    /// Something that is no file, such as a directory or a link.
    Other,
}

/// What an open and a making say of a directory in which something that
/// is no file has the manifest's name.
pub(crate) const NO_MANIFEST_FILE: &str = "what has the name of the manifest is no file";

/// What they say of a directory that was changed between the look at it
/// and its lock.
pub(crate) const CHANGED: &str = "the directory changed while it was looked at";

/// Looks at what the directory `dir` holds, and at what it lists under
/// the name of the lock file. Nothing is changed.
pub(crate) fn survey(vfs: &dyn Vfs, dir: &Path) -> Result<(Found, LockName), Error> {
    let entries = match vfs.read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok((Found::Nothing, LockName::Missing));
        }
        Err(error) => return Err(io("listing the directory of a store")(error)),
    };
    let (mut marker, mut manifest) = (false, None);
    let mut lock = LockName::Missing;
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut foreign = None;
    for entry in &entries {
        let name = entry.name.to_string_lossy().into_owned();
        let path = dir.join(&entry.name);
        match (name.as_str(), entry.kind) {
            (MANIFEST, kind) => manifest = Some(kind == EntryKind::File),
            (LOCK, EntryKind::File) => lock = LockName::File,
            (LOCK, _) => {
                lock = LockName::Other;
                foreign.get_or_insert(name);
            }
            (MARKER, EntryKind::File) => marker = true,
            (MANIFEST_TMP, EntryKind::File) => files.push(path),
            (PAGES_DIR | LOG_DIR | JOURNAL_DIR, EntryKind::Dir) => {
                let inside = vfs
                    .read_dir(&path)
                    .map_err(io("listing a directory of a store"))?;
                for file in inside {
                    let known = file.kind == EntryKind::File
                        && match name.as_str() {
                            PAGES_DIR => page_file_number(&file.name).is_some(),
                            LOG_DIR => numbered_id(&file.name, "log").is_some(),
                            _ => numbered_id(&file.name, "jnl").is_some(),
                        };
                    if known {
                        files.push(path.join(&file.name));
                    } else {
                        foreign.get_or_insert(format!("{name}/{}", file.name.to_string_lossy()));
                    }
                }
                dirs.push(path);
            }
            _ => {
                foreign.get_or_insert(name);
            }
        }
    }
    let found = if let Some(file) = manifest {
        Found::Store { marker, file }
    } else if let Some(name) = foreign {
        Found::Foreign(name)
    } else if marker {
        Found::Unfinished { files, dirs }
    } else if let Some(first) = files.first().or(dirs.first()) {
        // What a making writes, without its marker: no making is known to
        // have written it.
        let name = first.strip_prefix(dir).unwrap_or(first);
        Found::Foreign(name.to_string_lossy().into_owned())
    } else {
        Found::Empty
    };
    Ok((found, lock))
}

/// Takes the lock of the store at `dir`, in the lock file that the
/// directory `listed` when it was looked at.
///
/// A lock file that was listed is locked as it is and none is made: where
/// the name is gone, the directory is refused as changed and is given no
/// file it did not have. Where none was listed, one is made: only a
/// making asks so. What was listed under the lock file's name and is no
/// file is not locked: a link there would lead the lock elsewhere.
///
/// The lock is on the file that the name leads to when it is taken,
/// whatever was listed before. So whoever takes it looks at the directory
/// again under it, with [`survey_locked`], before it writes anything.
pub(crate) fn lock(vfs: &dyn Vfs, dir: &Path, listed: LockName) -> Result<Box<dyn VfsLock>, Error> {
    let path = dir.join(LOCK);
    let taken = match listed {
        LockName::File => vfs.lock_existing(&path),
        LockName::Missing => vfs.lock(&path),
        LockName::Other => {
            return Err(Error::Damaged {
                what: "what has the name of the lock file is no file",
            });
        }
    };
    taken.map_err(|error| match error.kind() {
        ErrorKind::WouldBlock => Error::Locked,
        ErrorKind::NotFound if listed == LockName::File => Error::Damaged { what: CHANGED },
        _ => io("taking the lock of a store")(error),
    })
}

/// Looks at the directory `dir` again under its `lock`: what it holds,
/// where it lists the lock file as a file and the lock is on that file.
/// `None` where it does not: the directory or its lock file was replaced
/// or removed after the look that the lock was asked with, and the lock
/// that is held is not the lock of what is at the path. Nothing is
/// changed.
pub(crate) fn survey_locked(
    vfs: &dyn Vfs,
    dir: &Path,
    lock: &dyn VfsLock,
) -> Result<Option<Found>, Error> {
    let (found, listed) = survey(vfs, dir)?;
    let held = listed == LockName::File
        && (lock.is_at(&dir.join(LOCK))).map_err(io("looking at the lock file of a store"))?;
    Ok(held.then_some(found))
}

/// Removes the file at `path` if it is there.
pub(crate) fn remove_if_present(vfs: &dyn Vfs, path: &Path) -> io::Result<()> {
    match vfs.remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Reads the manifest of the store at `dir`, or `None` where there is no
/// file of its name.
pub(crate) fn read_manifest(vfs: &dyn Vfs, dir: &Path) -> Result<Option<Manifest>, Error> {
    let file = match vfs.open(&dir.join(MANIFEST), OpenMode::Read) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io("opening the manifest")(error)),
    };
    let len = file
        .len()
        .map_err(io("asking for the length of the manifest"))?;
    let len = usize::try_from(len).map_err(|_| Error::Damaged {
        what: "the manifest is longer than memory",
    })?;
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, 0)
        .map_err(io("reading the manifest"))?;
    Manifest::decode(&bytes).map(Some).map_err(Error::Manifest)
}

/// How far the replacement of a manifest got when it failed.
#[derive(Debug)]
pub(crate) enum Install {
    /// The manifest that was there before is in force, and nothing of the
    /// new one has its name.
    NotMade(Error),
    /// The new manifest was to be given the name. Whether it has it, and
    /// whether a crash keeps it, is not known: either of the two may be in
    /// force after one. A rename that the file layer refused is among
    /// these: its contract does not say that nothing was renamed.
    InDoubt(Error),
}

/// Puts `manifest` in the place of the manifest of the store at `dir`: it
/// is written under another name and made durable, given the manifest's
/// name, and that name is made durable.
pub(crate) fn install_manifest(
    vfs: &dyn Vfs,
    dir: &Path,
    manifest: &Manifest,
) -> Result<(), Install> {
    let made = (|| {
        let bytes = manifest.encode().map_err(Error::Manifest)?;
        let path = dir.join(MANIFEST_TMP);
        remove_if_present(vfs, &path)
            .map_err(io("removing what a replacement of the manifest left"))?;
        let file = (vfs.open(&path, OpenMode::Write(Create::New)))
            .map_err(io("making the new manifest"))?;
        let written = (file.write_at(&bytes, 0))
            .map_err(io("writing the new manifest"))
            .and_then(|()| file.sync_all().map_err(io("syncing the new manifest")));
        drop(file);
        if written.is_err() {
            let _ = vfs.remove_file(&path);
        }
        written?;
        Ok(path)
    })();
    let path = made.map_err(Install::NotMade)?;
    (vfs.rename(&path, &dir.join(MANIFEST)))
        .map_err(|error| Install::InDoubt(io("giving the new manifest its name")(error)))?;
    (vfs.sync_dir(dir))
        .map_err(|error| Install::InDoubt(io("syncing the name of the new manifest")(error)))
}

#[cfg(test)]
mod tests;
