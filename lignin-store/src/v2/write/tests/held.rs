//! A file layer that holds a sync until it is told to go on, so that a
//! test can look at a store from another thread while the sync is under
//! way. Nothing here waits for time: a test waits for the sync to be held,
//! and the sync waits to be let go.
//!
//! A test that fails while a sync is held ends: what it holds of the gate
//! opens it when it is dropped ([`Opened`]), so that the sync goes on and
//! its thread ends, and a thread whose syncs are held says that it has
//! ended however it ends ([`Done`]). Without the two, the test that
//! failed would wait for the thread that waits for its go, and the
//! thread's panic would leave the test waiting for its next sync.

use std::{
    any::Any,
    fmt, io,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};

use lignin_io::{DirEntry, OpenMode, SimVfs, SyncItem, Vfs, VfsFile, VfsLock};

#[derive(Debug, Default)]
struct GateState {
    /// The next sync is held.
    armed: bool,
    /// A sync is held.
    held: bool,
    /// The sync that is held may go on.
    go: bool,
    /// The thread whose syncs are held has ended.
    done: bool,
    /// How many syncs were held and let go.
    left: u64,
}

/// What a sync waits at.
#[derive(Debug, Default)]
pub(super) struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl Gate {
    /// The state. Where a thread panicked with the lock held, the guard is
    /// taken out of the poisoned lock, so that the others are not stopped
    /// at the lock and the test fails by that panic. That makes no state
    /// whole that such a panic left half changed.
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'s>(&self, state: MutexGuard<'s, GateState>) -> MutexGuard<'s, GateState> {
        (self.changed.wait(state)).unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the next sync wait until it is let go. The thread whose syncs
    /// are held is at work: one that ended before is forgotten.
    pub(super) fn arm(&self) {
        let mut state = self.state();
        state.armed = true;
        state.done = false;
    }

    /// Holds no sync any more, lets the one that is held go on, and
    /// forgets the thread that has ended.
    pub(super) fn open(&self) {
        let mut state = self.state();
        state.armed = false;
        state.done = false;
        if state.held {
            state.go = true;
            self.changed.notify_all();
        }
    }

    /// A sync comes by.
    fn pass(&self) {
        let mut state = self.state();
        if !state.armed {
            return;
        }
        state.armed = false;
        state.held = true;
        self.changed.notify_all();
        while !state.go {
            state = self.wait(state);
        }
        state.go = false;
        state.held = false;
        state.left += 1;
        self.changed.notify_all();
    }

    /// Waits until a sync is held, and answers `true`; or until the thread
    /// whose syncs are held has ended, and answers `false`.
    pub(super) fn held(&self) -> bool {
        let mut state = self.state();
        while !state.held && !state.done {
            state = self.wait(state);
        }
        state.held
    }

    /// Lets the sync that is held go on, and waits until it has left. The
    /// next sync of the thread may be held by then.
    pub(super) fn go(&self) {
        let mut state = self.state();
        let left = state.left;
        state.go = true;
        self.changed.notify_all();
        while state.left == left {
            state = self.wait(state);
        }
    }

    /// Says that the thread whose syncs are held has ended.
    pub(super) fn done(&self) {
        self.state().done = true;
        self.changed.notify_all();
    }
}

/// Opens the gate when it is dropped, however the test that holds it goes
/// on. Where a look at a held sync fails, the sync goes on and its thread
/// ends: the test fails by what the look found, and does not wait for a
/// thread that waits for its go.
pub(super) struct Opened<'g>(pub(super) &'g Gate);

impl Drop for Opened<'_> {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// Says that the thread whose syncs are held has ended when it is dropped,
/// also where the thread ends by a panic: whoever waits for its next sync
/// waits no more.
pub(super) struct Done<'g>(pub(super) &'g Gate);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.done();
    }
}

/// A file layer over a simulated one whose syncs come by a gate.
pub(super) struct Holding {
    inner: SimVfs,
    gate: Arc<Gate>,
}

impl Holding {
    pub(super) fn new(inner: &SimVfs, gate: &Arc<Gate>) -> Arc<Self> {
        Arc::new(Self {
            inner: inner.clone(),
            gate: Arc::clone(gate),
        })
    }
}

impl fmt::Debug for Holding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Holding").finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct HeldFile {
    inner: Box<dyn VfsFile>,
    gate: Arc<Gate>,
}

/// The file of the layer below that `file` stands for.
fn below(file: &dyn VfsFile) -> &dyn VfsFile {
    let any: &dyn Any = file;
    any.downcast_ref::<HeldFile>()
        .map_or(file, |held| &*held.inner)
}

impl VfsFile for HeldFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.inner.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.inner.write_at(buf, offset)
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.inner.append(buf)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.gate.pass();
        self.inner.sync_data()
    }

    fn sync_all(&self) -> io::Result<()> {
        self.gate.pass();
        self.inner.sync_all()
    }

    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }
}

impl Vfs for Holding {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        Ok(Box::new(HeldFile {
            inner: self.inner.open(path, mode)?,
            gate: Arc::clone(&self.gate),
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
        self.gate.pass();
        self.inner.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        self.gate.pass();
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

    fn lock_shared_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.inner.lock_shared_existing(path)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.inner.links(path)
    }
}
