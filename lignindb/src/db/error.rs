//! The errors of the facade.

use std::{
    error::Error,
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
};

use lignin_format::{CommitVersion, PageSize};
use lignin_store::{
    cleaner::CleanerError, flush::FlushError, recovery::RecoveryError, segment::SegmentStoreError,
};

use crate::commit::{CommitError, Failure, Published, Stopped};

/// Why a database was not opened ([`Db::open`](super::Db::open)).
///
/// The first five say that the directory is not one this build opens, and
/// each of them is found before anything is written: the directory is
/// byte for byte as it was.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenError {
    /// The directory holds no database, and
    /// [`Options::create_if_missing`](crate::Options::create_if_missing) is
    /// off. Nothing was created.
    NoDatabase {
        /// The directory.
        dir: PathBuf,
    },
    /// The directory was written by another storage engine (P-02): it has
    /// an entry that only that engine makes, or its `MANIFEST` is no
    /// LigninDB file. No second database is made beside the first.
    OtherEngine {
        /// The directory.
        dir: PathBuf,
        /// The engine, where the entry says which.
        engine: &'static str,
        /// The entry that says so.
        entry: OsString,
    },
    /// The database was written in a format version this build does not
    /// read (`format.md`, the file header).
    FormatVersion {
        /// The directory.
        dir: PathBuf,
        /// The format version in the header of its manifest.
        found: u16,
    },
    /// The directory has files of a database and no manifest, so what they
    /// hold cannot be known. No database is made over them.
    NoManifest {
        /// The directory.
        dir: PathBuf,
        /// One of the entries that are a database's.
        entry: OsString,
    },
    /// A store subdirectory (`seg`, `wal`, `val` or `table`) is listed in
    /// the database directory as something other than a directory of its
    /// own, such as a symbolic link, which is not followed. No store opens
    /// it or removes within it: a link would reach the files of the
    /// directory it leads to (P-02).
    StoreDirNotADirectory {
        /// The directory.
        dir: PathBuf,
        /// The subdirectory entry that is not a directory.
        entry: OsString,
    },
    /// A file that the open would open by its name is listed as something
    /// other than a regular file: the lock file, the manifest or a file of
    /// the reserve in the database directory, or a file the manifest names
    /// in a store subdirectory. On Linux and macOS an open of a named pipe
    /// for reading alone, as the manifest is opened, waits with no error
    /// until a writer opens the pipe; one for reading and writing, as the
    /// lock file is opened, does not wait on Linux. A symbolic link is not
    /// followed. Each of these entries is refused whichever way the open
    /// would have opened it, and whether the options of this open have it
    /// use the reserve or not. The entry is not opened (P-02).
    NotARegularFile {
        /// The directory that lists the entry: the database directory or
        /// a store subdirectory of it.
        dir: PathBuf,
        /// The entry that is not a regular file.
        entry: OsString,
    },
    /// The database has pages of another size than the one that was asked
    /// for (`segment-manifest.md` M17).
    PageSize {
        /// The directory.
        dir: PathBuf,
        /// The size the database was made with.
        stored: PageSize,
        /// The size [`Options::page_size`](crate::Options::page_size) names.
        requested: PageSize,
    },
    /// Another handle has the database open, in this process or in
    /// another (P-04), or another open of the directory holds its lock
    /// file at this moment: an open holds it from before its look under
    /// the lock, also one that is then refused.
    Locked {
        /// The directory.
        dir: PathBuf,
    },
    /// The file layer failed.
    Io {
        /// What was being done.
        action: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
    /// The manifest could not be read, written or replaced.
    Manifest(SegmentStoreError),
    /// The store could not be recovered. [`RecoveryError::is_damage`] says
    /// whether the directory is damaged or a file operation failed.
    Recovery(Box<RecoveryError>),
    /// The first commit of a new database, which makes its keyspaces,
    /// failed. The next open makes it again, unless its group is whole in
    /// the log: then the recovery of that open has it.
    Create {
        /// The step that failed.
        step: &'static str,
        /// What it said.
        source: Box<dyn Error + Send + Sync>,
    },
    /// The record of where the keyspaces are could not be read, or is not
    /// what this build writes.
    Catalog {
        /// What is wrong with it.
        what: &'static str,
        /// The error of the read, if a read failed.
        source: Option<Box<dyn Error + Send + Sync>>,
    },
    /// A thread of the database's background work could not be started.
    Thread(io::Error),
    /// The directory holds an entry named `MANIFEST.deleting`: the name
    /// that a removal gives the manifest of what it removes
    /// (`lignindb::checkpoint::delete`). Nothing opens such a directory
    /// and no database is made in it, whatever else it holds. The name
    /// alone is what the open goes by: it does not read the entry.
    ///
    /// `lignindb::checkpoint::delete` goes by what the files hold and not
    /// by the name (its documentation says what it takes for a database).
    /// It finishes a removal that was cut short. **It also removes a
    /// database whose `MANIFEST` is whole beside a file of that name that
    /// something else made**: whoever wants to keep such a database
    /// removes the entry and nothing else. Where no file of either name
    /// holds a manifest, that call refuses the directory, and whoever
    /// made the entry removes it.
    Deleting {
        /// The directory.
        dir: PathBuf,
    },
    /// The last component of the supplied path has the suffix reserved
    /// for checkpoint creation: `.creating`, matched without regard to
    /// ASCII case (`Path::file_name`,
    /// `lignindb::checkpoint::CREATING_SUFFIX`). The open answers this
    /// before it makes a call to the file layer: it opens nothing and
    /// makes nothing, whatever is at the path and whatever
    /// [`Options::create_if_missing`](crate::Options::create_if_missing)
    /// says.
    ///
    /// **It is the name that is refused, as it was given, and not a
    /// directory.** A path whose last name does not end so is looked at
    /// as any other path is, also where it leads to such a directory or
    /// into one: a link to it, a path with no last name, a path that
    /// goes on below it, and a spelling that a file system takes for the
    /// same name and that differs from it in more than the case of ASCII
    /// letters.
    ///
    /// What a creation of a checkpoint left under such a name is for the
    /// next creation at its target to take over, or for
    /// `lignindb::checkpoint::delete` to remove.
    Creating {
        /// The path that was given.
        dir: PathBuf,
    },
    /// A look of this open found a database of this engine in the
    /// directory, and there was no lock file to lock, before that look
    /// and after it. A database has its `LOCK` from the open that made
    /// it: the file is missing where a copy left it out, or where someone
    /// removed it. The open makes none where it found a database. With an
    /// empty file named `LOCK` put there the database opens; whoever puts
    /// it there has to know that no handle has the database open, since a
    /// handle goes on holding a lock file whose name was removed.
    NoLockFile {
        /// The directory.
        dir: PathBuf,
    },
    /// What is at the path is not what this open saw, or not what it
    /// locked: someone changed it while it was being opened. Either a
    /// look of this open found a database and a later look, with the lock
    /// held or without, found none, in a directory that was removed, in
    /// another that was put in its place, or in the same one with the
    /// database's files taken out: no database is made where one was
    /// seen, whatever [`Options::create_if_missing`] says. Or the lock
    /// file that this open took, with none made, is not the one at the
    /// path any more: another directory was put at the path, or the
    /// directory is the same and its lock file was removed or another put
    /// there. The lock that is held is then not the lock of what is at
    /// the path, whatever that holds. No file was made and nothing was
    /// written.
    ///
    /// [`Options::create_if_missing`]: crate::Options::create_if_missing
    Replaced {
        /// The directory.
        dir: PathBuf,
    },
    /// The directory is refused under a lock whose file this open asked
    /// to be made. A database was to be made in it: it was looked at and
    /// found to hold nothing of any engine and no lock file, and under the
    /// lock it is one that is refused, for the reason in `found`. Someone
    /// changed it between the two: another process wrote into it, another
    /// open made a database in it that this open's options do not fit, or
    /// another directory was put in its place, or the lock file that was
    /// made was removed or replaced. Because the lock was asked
    /// for with its file to be made, the directory may have gained an
    /// empty `LOCK` ([`Self::left_untouched`] is false), which is left
    /// where it is, because another opener may hold it. Nothing else was
    /// written.
    ///
    /// A directory that is written into while it is opened is not refused
    /// for that alone: if another open made a database there meanwhile,
    /// or someone put a database of this engine there, and this open's
    /// options fit it, it is opened. And what a directory
    /// is refused for under a lock that was taken through a lock file
    /// which was there, with none made, is reported as itself.
    Changed {
        /// The directory.
        dir: PathBuf,
        /// What the directory is refused for now, as text: the refusal is
        /// one that would say the directory was left untouched, which is
        /// not known of this one.
        found: String,
    },
}

impl OpenError {
    pub(super) fn io<'a>(
        action: &'static str,
        path: &'a Path,
    ) -> impl FnOnce(io::Error) -> Self + use<'a> {
        move |source| Self::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }

    pub(super) fn create<E: Error + Send + Sync + 'static>(
        step: &'static str,
    ) -> impl FnOnce(E) -> Self {
        move |source| Self::Create {
            step,
            source: Box::new(source),
        }
    }

    pub(super) fn catalog<E: Error + Send + Sync + 'static>(
        what: &'static str,
    ) -> impl FnOnce(E) -> Self {
        move |source| Self::Catalog {
            what,
            source: Some(Box::new(source)),
        }
    }

    /// Whether the directory is not one this build opens, and was left
    /// byte for byte as it was: it holds no database and none was to be
    /// made, it is another engine's, its format version is unknown, it has
    /// lost its manifest or its lock file, it holds an entry with the
    /// name of a removal's mark, its final file name has the suffix
    /// reserved for checkpoint creation, its pages are of another size,
    /// or it was removed or put in the place of another while it was
    /// being opened ([`Self::Replaced`]). Each of these was found with no
    /// file made: before the lock, or under the lock of a lock file that
    /// was there. That holds for a directory that nobody else changes
    /// while it is being opened, and for one that is put in the place of
    /// a database during the open, up to the open's last question before
    /// its first write (the documentation of [`crate::db`], "Where the
    /// guarantee ends"). A directory with no lock file into which another
    /// process writes while a database is being made in it is
    /// [`Self::Changed`].
    pub const fn left_untouched(&self) -> bool {
        matches!(
            self,
            Self::NoDatabase { .. }
                | Self::OtherEngine { .. }
                | Self::FormatVersion { .. }
                | Self::NoManifest { .. }
                | Self::StoreDirNotADirectory { .. }
                | Self::NotARegularFile { .. }
                | Self::NoLockFile { .. }
                | Self::Deleting { .. }
                | Self::Creating { .. }
                | Self::Replaced { .. }
                | Self::PageSize { .. }
        )
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDatabase { dir } => write!(f, "{} holds no database", dir.display()),
            Self::OtherEngine { dir, engine, entry } => write!(
                f,
                "{} was written by another storage engine ({engine}: {})",
                dir.display(),
                Path::new(entry).display()
            ),
            Self::FormatVersion { dir, found } => write!(
                f,
                "{} is a LigninDB database of format version {found}, which this build does \
                 not read",
                dir.display()
            ),
            Self::NoManifest { dir, entry } => write!(
                f,
                "{} has files of a database ({}) and no manifest",
                dir.display(),
                Path::new(entry).display()
            ),
            Self::NotARegularFile { dir, entry } => write!(
                f,
                "{} lists {} as something other than a regular file (a named pipe is not \
                 opened and a symbolic link is not followed): no database is opened or made",
                dir.display(),
                Path::new(entry).display()
            ),
            Self::StoreDirNotADirectory { dir, entry } => write!(
                f,
                "{} lists {} as something other than a directory of its own (a symbolic link \
                 is not followed): no database is opened or made beside it",
                dir.display(),
                Path::new(entry).display()
            ),
            Self::Replaced { dir } => write!(
                f,
                "{} was changed while it was being opened: the database that was seen there \
                 is gone, or the lock file that was taken is not the one at the path any \
                 more. No database is opened or made there",
                dir.display()
            ),
            Self::Deleting { dir } => write!(
                f,
                "{} holds an entry named MANIFEST.deleting, the name a removal gives the manifest \
                 of what it removes: no database is opened or made beside it",
                dir.display()
            ),
            Self::Creating { dir } => write!(
                f,
                "{} has a final file name with the suffix reserved for checkpoint creation \
                 (.creating, ignoring ASCII case): no database was opened or made",
                dir.display()
            ),
            Self::NoLockFile { dir } => write!(
                f,
                "{} holds a database and no LOCK file (a copy left it out, or it was \
                 removed), and the file is made in no directory that holds a database",
                dir.display()
            ),
            Self::PageSize {
                dir,
                stored,
                requested,
            } => write!(
                f,
                "{} has pages of {} bytes, and {} were asked for",
                dir.display(),
                stored.get(),
                requested.get()
            ),
            Self::Locked { dir } => write!(f, "{} is open in another handle", dir.display()),
            Self::Io {
                action,
                path,
                source,
            } => write!(f, "cannot {action} {}: {source}", path.display()),
            Self::Manifest(source) => write!(f, "manifest: {source}"),
            Self::Recovery(source) => write!(f, "recovery: {source}"),
            Self::Create { step, source } => {
                write!(f, "the first commit of the database ({step}): {source}")
            }
            Self::Catalog { what, source } => match source {
                Some(source) => write!(f, "the record of the keyspaces: {what}: {source}"),
                None => write!(f, "the record of the keyspaces: {what}"),
            },
            Self::Thread(source) => write!(f, "cannot start the background work: {source}"),
            Self::Changed { dir, found } => write!(
                f,
                "{} was changed while it was being opened, and a lock file may have been made \
                 in it: {found}",
                dir.display()
            ),
        }
    }
}

impl Error for OpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } | Self::Thread(source) => Some(source),
            Self::Manifest(source) => Some(source),
            Self::Recovery(source) => Some(&**source),
            Self::Create { source, .. } => Some(&**source),
            Self::Catalog { source, .. } => source.as_deref().map(|source| source as _),
            Self::NoLockFile { .. }
            | Self::Deleting { .. }
            | Self::Creating { .. }
            | Self::Replaced { .. }
            | Self::Changed { .. } => None,
            Self::NoDatabase { .. }
            | Self::OtherEngine { .. }
            | Self::FormatVersion { .. }
            | Self::NoManifest { .. }
            | Self::StoreDirNotADirectory { .. }
            | Self::NotARegularFile { .. }
            | Self::PageSize { .. }
            | Self::Locked { .. } => None,
        }
    }
}

impl From<RecoveryError> for OpenError {
    fn from(error: RecoveryError) -> Self {
        Self::Recovery(Box::new(error))
    }
}

/// Why a session takes no write any more, and has to be ended: the
/// database is closed and opened again, which settles what the log holds
/// (DU2).
///
/// Reads go on, and so does a rollback. What was published stays
/// published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reopen {
    /// A sync of the log failed: of a commit under a sync policy that asks
    /// for one, of a [`flush`](super::Db::flush), or of the background
    /// work, which syncs the log for a table checkpoint and when it cuts a
    /// failed append off. The log makes nothing durable any more in this
    /// session (`lignin_store::wal`), so a write that was taken now could
    /// be lost with no error to say so.
    NotDurable {
        /// The latest version when the failed sync was recorded. It is
        /// published, and not known to be durable.
        version: CommitVersion,
        /// What the sync said.
        reason: String,
    },
    /// A sync of a segment failed in this session, in a turn of the
    /// background work. The blocks that were not durable then cannot be
    /// made durable any more, so the store installs no table checkpoint
    /// until it is opened again (`lignin_store::flush`, "When something
    /// fails"): the log would keep every commit from here on, and grow for
    /// as long as the session took writes.
    ///
    /// Nothing that was published is lost by it. A
    /// [`flush`](super::Db::flush) still makes the log durable, and the
    /// next open replays it.
    SegmentsNotDurable,
    /// The log has used the last id a log file can have, so it can be
    /// given no file after the one it ends in (`lignin_store::wal`).
    ///
    /// Nothing that was published is lost by it, and a
    /// [`flush`](super::Db::flush) still makes it durable. Where a
    /// manifest has recorded the last id as used, this reason is not over
    /// at the next open, unlike the others: a session begins a log file
    /// of its own, and there is no id for it. An engine that makes a log
    /// file a second uses the ids up in 136 years.
    LogFileIdsUsedUp,
    /// The commit path stopped the session
    /// ([`Stopped`]): whether a commit is in the log
    /// could not be found out, or a commit is in the log and could not be
    /// installed.
    Stopped(Stopped),
}

impl From<Stopped> for Reopen {
    fn from(stopped: Stopped) -> Self {
        match stopped {
            Stopped::NotDurable { version, reason } => Self::NotDurable { version, reason },
            stopped => Self::Stopped(stopped),
        }
    }
}

impl fmt::Display for Reopen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the session takes no write, and the database has to be opened again: ")?;
        match self {
            Self::NotDurable { version, reason } => write!(
                f,
                "a sync of the log failed with version {version} published ({reason})"
            ),
            Self::SegmentsNotDurable => f.write_str(
                "a sync of a segment failed, and no table checkpoint is installed until then",
            ),
            Self::LogFileIdsUsedUp => f.write_str(
                "every log file id has been used, and the log can be given no further file",
            ),
            Self::Stopped(stopped) => write!(f, "{stopped}"),
        }
    }
}

impl Error for Reopen {}

/// How a write through the facade ended, if not with its commit published
/// and, where the sync policy asked for it, durable: a commit of a write
/// transaction, a write with no transaction, and a wipe.
#[derive(Debug)]
pub enum WriteError {
    /// The commit ended as the commit path says ([`CommitError`], with the
    /// table of what each outcome leaves).
    Commit(CommitError),
    /// The session takes no write any more, and nothing was tried. A
    /// transaction is as it was, and nothing of it will be committed in
    /// this session.
    Reopen(Reopen),
}

impl WriteError {
    /// Whether the commit failed with a conflict: a commit outside the
    /// transaction wrote a key after the transaction first wrote it
    /// (CF2), or the transaction kept the committed value of a Merk node
    /// and a commit outside wrote the node after the transaction read it,
    /// or the engine cannot tell whether one did ([`crate::txn`], "A kept
    /// value and the read it is of").
    ///
    /// It is true as well for a refusal that a caller answers as it
    /// answers a conflict
    /// ([`BatchError::is_conflict`](crate::txn::BatchError::is_conflict)):
    /// the refusal of a write, as the one that says commits outside took
    /// away a node whose value the write keeps
    /// ([`BatchError::ValueTaken`](crate::txn::BatchError::ValueTaken)),
    /// and the refusal of a commit, which leaves the transaction open:
    /// of one whose writes are not laid out over a commit outside
    /// ([`BatchError::EnteredSince`](crate::txn::BatchError::EnteredSince)),
    /// and of one whose layout has a subtree, whose entry an enter if
    /// absent of the transaction made, under a host that a search does
    /// not find, whatever left it so
    /// ([`BatchError::HostAbsent`](crate::txn::BatchError::HostAbsent)).
    /// A scope's write answers that itself, as a
    /// [`TxnError`](crate::txn::TxnError), which says the same of it
    /// ([`TxnError::is_conflict`](crate::txn::TxnError::is_conflict)).
    ///
    /// These are the outcomes for which the caller makes its reads and its
    /// writes again.
    pub const fn is_conflict(&self) -> bool {
        match self {
            Self::Commit(CommitError::Conflict) => true,
            Self::Commit(CommitError::Refused(refused)) => refused.is_conflict(),
            _ => false,
        }
    }

    /// The commit, if it was published although an error is reported
    /// ([`CommitError::NotDurable`]).
    pub fn published(&self) -> Option<&Published> {
        match self {
            Self::Commit(error) => error.published(),
            Self::Reopen(_) => None,
        }
    }

    /// Whether the transaction is still open with its writes and its
    /// savepoints ([`CommitError::leaves_transaction_open`]).
    pub const fn leaves_transaction_open(&self) -> bool {
        match self {
            Self::Commit(error) => error.leaves_transaction_open(),
            Self::Reopen(_) => true,
        }
    }

    /// Why the database has to be opened again, if this error says so: the
    /// session took no write, or this commit is the one that ended it.
    pub fn reopen(&self) -> Option<Reopen> {
        match self {
            Self::Reopen(reopen) => Some(reopen.clone()),
            Self::Commit(CommitError::NotDurable { published, source }) => {
                Some(Reopen::NotDurable {
                    version: published.version,
                    reason: source.to_string(),
                })
            }
            Self::Commit(CommitError::Stopped(stopped)) => Some(stopped.clone().into()),
            Self::Commit(CommitError::Unsettled { version, source }) => {
                Some(Reopen::Stopped(Stopped::Unsettled {
                    version: *version,
                    reason: source.to_string(),
                }))
            }
            Self::Commit(CommitError::Halted { version, source }) => {
                Some(Reopen::Stopped(Stopped::Halted {
                    version: *version,
                    reason: source.to_string(),
                }))
            }
            // A commit that found a group in the log which the session
            // never published has stopped the session as well.
            Self::Commit(CommitError::Failed(gap @ Failure::VersionGap { latest, .. })) => {
                Some(Reopen::Stopped(Stopped::Halted {
                    version: latest.next().unwrap_or(*latest),
                    reason: gap.to_string(),
                }))
            }
            Self::Commit(_) => None,
        }
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Commit(error) => write!(f, "{error}"),
            Self::Reopen(reopen) => write!(f, "{reopen}"),
        }
    }
}

impl Error for WriteError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Commit(error) => Some(error),
            Self::Reopen(reopen) => Some(reopen),
        }
    }
}

impl From<CommitError> for WriteError {
    fn from(error: CommitError) -> Self {
        Self::Commit(error)
    }
}

/// Why a call of the facade that is no write failed: a flush, and a close.
#[derive(Debug)]
#[non_exhaustive]
pub enum DbError {
    /// Write-back failed: a sync of the log, a table checkpoint, the
    /// closing of the session's files. A close answers with this, and has
    /// finished nothing in the directory, where a replacement of the
    /// manifest had been left in doubt and the manifest could not be
    /// opened again.
    Flush(FlushError),
    /// The cleaner could not close the files it was moving blocks and
    /// values into. What it had moved stands, and the rest of the close
    /// was made. Where write-back failed as well, the close answers with
    /// write-back's error ([`Self::Flush`]), with one exception: a segment
    /// of the cleaner that could not be made durable
    /// (`CleanerError::SegmentNotDurable`), at the close or in a pass of
    /// the cleaner's thread before it, after which write-back says only
    /// that no table checkpoint is installed. The close answers that
    /// with this, which names the segment and has what the file layer
    /// said where the cleaner's own call met the refusal.
    Clean(CleanerError),
    /// A thread of the background work panicked. Its work is not done, and
    /// what it held is as a crash would leave it: the next open recovers.
    /// [`Db::stats`](super::Db::stats) has named it since it ended
    /// ([`Background::ended`](super::Background::ended)).
    Panicked(&'static str),
    /// The directory was removed while the database was open, or holds
    /// another database now, or the close could not find out that it is
    /// this database's still. The close finished nothing in it and made
    /// nothing durable (P-18).
    Removed {
        /// The directory the database was opened in.
        dir: PathBuf,
    },
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flush(source) => write!(f, "write-back: {source}"),
            Self::Clean(source) => write!(f, "the cleaner: {source}"),
            Self::Panicked(thread) => write!(f, "the {thread} thread panicked"),
            Self::Removed { dir } => write!(
                f,
                "{} was not found to hold this database any more: it was removed or replaced \
                 while the database was open, and the close finished nothing in it",
                dir.display()
            ),
        }
    }
}

impl Error for DbError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Flush(source) => Some(source),
            Self::Clean(source) => Some(source),
            Self::Panicked(_) | Self::Removed { .. } => None,
        }
    }
}

impl From<FlushError> for DbError {
    fn from(error: FlushError) -> Self {
        Self::Flush(error)
    }
}
