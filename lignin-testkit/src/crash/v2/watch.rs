//! Every write boundary of a session, from one run of it.
//!
//! [`Watch`] is a [`Vfs`] over a [`SimVfs`]. It forwards every call, and
//! after each call that changed what a crash can leave it freezes the file
//! system as a [`CrashImage`], with what was expected of the store at that
//! moment. The image is what `SimVfs::crash_at(CrashPoint::AfterChange(n))`
//! would leave, without the session being run again for each `n`.
//!
//! It can also lie ([`Sabotage`]): a sync that is answered and not made is
//! how the campaign is shown to see what the file layer does, and not what
//! the store says of itself.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

use lignin_io::{
    sim::{CrashImage, SimVfs},
    DirEntry, OpenMode, Vfs, VfsFile, VfsLock,
};

use super::model::Expect;

/// A defect planted in the file layer under the store: a call that reports
/// a success it did not deliver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sabotage {
    /// A sync of a file whose path contains `part` returns `Ok` and makes
    /// nothing durable, once `after` syncs through the same handle have
    /// been made: with 1, the sync that makes a new file's header durable
    /// is honest, and the syncs of what is appended later are not.
    LostSync {
        /// A part of the path.
        part: &'static str,
        /// How many syncs of a handle are made before the lies begin.
        after: u64,
    },
    /// A sync of a directory whose path ends in this text returns `Ok`
    /// and makes no change of names durable.
    LostDirSync(&'static str),
}

/// A crash image, with the moment it was taken at.
#[derive(Clone, Debug)]
pub struct Taken {
    /// What a crash at that moment has to work with.
    pub image: CrashImage,
    /// What was expected of the store then.
    pub expect: Expect,
    /// The number of the write boundary: how many operations had changed
    /// what a crash can leave.
    pub boundary: u64,
}

struct Seen {
    changes: u64,
    expect: Expect,
    taken: Vec<Taken>,
    sabotage: Option<Sabotage>,
    lies: u64,
    faults: u64,
}

/// The file layer of a session: a simulated file system, watched.
#[derive(Clone)]
pub struct Watch {
    fs: SimVfs,
    seen: Arc<Mutex<Seen>>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Watch({} boundaries)", self.seen().changes)
    }
}

impl Watch {
    /// A watch over `fs`, which expects `expect` of the store until it is
    /// told otherwise, and lies as `sabotage` says.
    pub fn new(fs: SimVfs, expect: Expect, sabotage: Option<Sabotage>) -> Self {
        let changes = fs.stats().changes;
        let faults = fs.stats().faults;
        Self {
            fs,
            seen: Arc::new(Mutex::new(Seen {
                changes,
                expect,
                taken: Vec::new(),
                sabotage,
                lies: 0,
                faults,
            })),
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file system under the watch.
    pub fn fs(&self) -> &SimVfs {
        &self.fs
    }

    /// The watch as the file layer of a store.
    pub fn vfs(&self) -> Arc<dyn Vfs> {
        Arc::new(self.clone())
    }

    /// What is expected of the store now.
    pub fn expect(&self) -> Expect {
        self.seen().expect.clone()
    }

    /// Changes what is expected of the store from here on.
    pub fn expecting(&self, change: impl FnOnce(&mut Expect)) {
        change(&mut self.seen().expect);
    }

    /// The images that were taken since the last call.
    pub fn drain(&self) -> Vec<Taken> {
        std::mem::take(&mut self.seen().taken)
    }

    /// The file system as it is, with what is expected of the store now.
    pub fn now(&self) -> Taken {
        let seen = self.seen();
        Taken {
            image: self.fs.crash_image(),
            expect: seen.expect.clone(),
            boundary: seen.changes,
        }
    }

    /// How often the planted defect did what it is planted to do.
    pub fn lies(&self) -> u64 {
        self.seen().lies
    }

    /// Whether the file system injected a fault since the last call.
    pub fn take_fault(&self) -> bool {
        let mut seen = self.seen();
        let faults = self.fs.stats().faults;
        let injected = faults != seen.faults;
        seen.faults = faults;
        injected
    }

    /// Looks at the file system after a call: an image is taken if the
    /// call changed what a crash can leave.
    fn after(&self) {
        let mut seen = self.seen();
        let changes = self.fs.stats().changes;
        if changes != seen.changes {
            seen.changes = changes;
            let taken = Taken {
                image: self.fs.crash_image(),
                expect: seen.expect.clone(),
                boundary: changes,
            };
            seen.taken.push(taken);
        }
    }

    fn observed<T>(&self, result: io::Result<T>) -> io::Result<T> {
        self.after();
        result
    }

    fn loses_sync(&self, path: &Path, made: u64) -> bool {
        let mut seen = self.seen();
        let lost = match seen.sabotage {
            Some(Sabotage::LostSync { part, after }) => {
                made >= after && path.to_string_lossy().contains(part)
            }
            _ => false,
        };
        seen.lies += u64::from(lost);
        lost
    }

    fn loses_dir_sync(&self, path: &Path) -> bool {
        let mut seen = self.seen();
        let lost = match seen.sabotage {
            Some(Sabotage::LostDirSync(end)) => path.to_string_lossy().ends_with(end),
            _ => false,
        };
        seen.lies += u64::from(lost);
        lost
    }
}

impl Vfs for Watch {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        let file = self.observed(self.fs.open(path, mode))?;
        Ok(Box::new(Watched {
            file,
            path: path.to_path_buf(),
            syncs: AtomicU64::new(0),
            watch: self.clone(),
        }))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.observed(self.fs.rename(from, to))
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        self.observed(self.fs.hard_link(original, link))
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.observed(self.fs.remove_file(path))
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.observed(self.fs.create_dir(path))
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.observed(self.fs.remove_dir(path))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.observed(self.fs.read_dir(path))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        if self.loses_dir_sync(path) {
            return Ok(());
        }
        self.observed(self.fs.sync_dir(path))
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.observed(self.fs.lock(path))
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.observed(self.fs.lock_existing(path))
    }
}

struct Watched {
    file: Box<dyn VfsFile>,
    path: PathBuf,
    /// How many syncs were asked of this handle.
    syncs: AtomicU64,
    watch: Watch,
}

impl Watched {
    fn sync(&self, sync: impl FnOnce(&dyn VfsFile) -> io::Result<()>) -> io::Result<()> {
        let made = self.syncs.fetch_add(1, Ordering::SeqCst);
        if self.watch.loses_sync(&self.path, made) {
            return Ok(());
        }
        self.watch.observed(sync(&*self.file))
    }
}

impl fmt::Debug for Watched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Watched({})", self.path.display())
    }
}

impl VfsFile for Watched {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.watch.observed(self.file.read_at(buf, offset))
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.watch.observed(self.file.write_at(buf, offset))
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<()> {
        self.watch.observed(self.file.punch_hole(offset, len))
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.watch.observed(self.file.append(buf))
    }

    fn sync_data(&self) -> io::Result<()> {
        self.sync(|file| file.sync_data())
    }

    fn sync_all(&self) -> io::Result<()> {
        self.sync(|file| file.sync_all())
    }

    fn len(&self) -> io::Result<u64> {
        self.watch.observed(self.file.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.watch.observed(self.file.set_len(len))
    }
}
