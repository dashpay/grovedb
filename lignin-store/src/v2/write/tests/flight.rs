//! A file layer that counts the writes that are under way at once, and
//! holds each until as many are as a test waits for. Nothing here waits
//! for time: a write waits for the others, and once they have met it
//! waits for nothing.

use std::{
    any::Any,
    fmt, io,
    path::Path,
    sync::{Arc, Condvar, Mutex},
};

use lignin_io::{DirEntry, OpenMode, SimVfs, SyncItem, Vfs, VfsFile, VfsLock};

#[derive(Debug, Default)]
struct Counts {
    /// The writes that are under way.
    inside: usize,
    /// The most that were under way at once.
    most: usize,
    /// How many are to meet, and whether they have.
    meet: usize,
    met: bool,
    /// How many writes were made.
    made: usize,
}

/// What the writes of a [`Flight`] meet at.
#[derive(Debug, Default)]
pub(super) struct Meeting {
    counts: Mutex<Counts>,
    changed: Condvar,
}

impl Meeting {
    /// From here on a write waits until `meet` writes are under way at
    /// once. With 0 none waits.
    pub(super) fn of(&self, meet: usize) {
        let mut counts = self.counts.lock().expect("no panic at the meeting");
        counts.meet = meet;
        counts.met = meet == 0;
        counts.most = 0;
        counts.made = 0;
    }

    /// The most writes that were under way at once, and how many were
    /// made, since the last call of [`Self::of`].
    pub(super) fn seen(&self) -> (usize, usize) {
        let counts = self.counts.lock().expect("no panic at the meeting");
        (counts.most, counts.made)
    }

    fn enter(&self) {
        let mut counts = self.counts.lock().expect("no panic at the meeting");
        counts.inside += 1;
        counts.made += 1;
        counts.most = counts.most.max(counts.inside);
        if counts.inside >= counts.meet {
            counts.met = true;
            self.changed.notify_all();
        }
        while !counts.met {
            counts = self.changed.wait(counts).expect("no panic at the meeting");
        }
    }

    fn leave(&self) {
        self.counts.lock().expect("no panic at the meeting").inside -= 1;
    }
}

/// A file layer over a simulated one whose writes to the page files meet.
pub(super) struct Flight {
    inner: SimVfs,
    meeting: Arc<Meeting>,
}

impl Flight {
    pub(super) fn new(inner: &SimVfs, meeting: &Arc<Meeting>) -> Arc<Self> {
        Arc::new(Self {
            inner: inner.clone(),
            meeting: Arc::clone(meeting),
        })
    }
}

impl fmt::Debug for Flight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flight").finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct FlownFile {
    inner: Box<dyn VfsFile>,
    /// The meeting, for a page file.
    meeting: Option<Arc<Meeting>>,
}

/// The file of the layer below that `file` stands for.
fn below(file: &dyn VfsFile) -> &dyn VfsFile {
    let any: &dyn Any = file;
    any.downcast_ref::<FlownFile>()
        .map_or(file, |flown| &*flown.inner)
}

impl VfsFile for FlownFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.inner.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        let Some(meeting) = &self.meeting else {
            return self.inner.write_at(buf, offset);
        };
        meeting.enter();
        let written = self.inner.write_at(buf, offset);
        meeting.leave();
        written
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.inner.append(buf)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.inner.sync_data()
    }

    fn sync_all(&self) -> io::Result<()> {
        self.inner.sync_all()
    }

    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }
}

impl Vfs for Flight {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        let pages = path.extension().is_some_and(|extension| extension == "pg");
        Ok(Box::new(FlownFile {
            inner: self.inner.open(path, mode)?,
            meeting: pages.then(|| Arc::clone(&self.meeting)),
        }))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        self.inner.hard_link(original, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.inner.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        let items: Vec<SyncItem<'_>> = (items.iter())
            .map(|item| match *item {
                SyncItem::Data(file) => SyncItem::Data(below(file)),
                SyncItem::All(file) => SyncItem::All(below(file)),
                SyncItem::Dir(path) => SyncItem::Dir(path),
            })
            .collect();
        self.inner.sync_together(&items)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.inner.lock(path)
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.inner.lock_existing(path)
    }
}
