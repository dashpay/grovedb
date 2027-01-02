//! A file layer that counts the writes that are under way at once, and
//! holds each until as many are as a test waits for. Nothing here waits
//! for time to pass: a write waits for the others, and once they have met
//! it waits for nothing. One limit turns a hang into a failure: where a
//! write has waited [`LIMIT`] and the others have not come, it fails its
//! test, and so does every other write of that round, each with the count
//! of the writes that had met.

use std::{
    any::Any,
    fmt, io,
    path::Path,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use lignin_io::{DirEntry, OpenMode, SimVfs, SyncItem, Vfs, VfsFile, VfsLock};

/// How long a write waits for the others before it gives up and fails its
/// test. No test passes by it: where as many writes come as the test
/// waits for, each goes on as soon as the last has come. A store that is
/// right fails by it only on a machine that keeps one of its writes from
/// starting for all of this time while another waits.
const LIMIT: Duration = Duration::from_secs(300);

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
    /// How long a write waits where it is not [`LIMIT`]: the tests of the
    /// limit set a short one.
    limit: Option<Duration>,
    /// Set by the first write that gave up: how many writes were under
    /// way then, and how long it had waited. Every write of the round
    /// fails by it from there on.
    gave_up: Option<(usize, Duration)>,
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
        counts.gave_up = None;
    }

    /// A write gives up after `limit` from here on, in the place of
    /// [`LIMIT`].
    fn within(&self, limit: Duration) {
        self.counts.lock().expect("no panic at the meeting").limit = Some(limit);
    }

    /// The most writes that were under way at once, and how many were
    /// made, since the last call of [`Self::of`].
    pub(super) fn seen(&self) -> (usize, usize) {
        let counts = self.counts.lock().expect("no panic at the meeting");
        (counts.most, counts.made)
    }

    fn enter(&self) {
        let mut counts = self.counts.lock().expect("no panic at the meeting");
        if let Some((met, waited)) = counts.gave_up {
            // A write that comes behind the failure of its round meets
            // none of the writes that have gone.
            let meet = counts.meet;
            drop(counts);
            round_failed(met, meet, waited);
        }
        counts.inside += 1;
        counts.made += 1;
        counts.most = counts.most.max(counts.inside);
        if counts.inside >= counts.meet {
            counts.met = true;
            self.changed.notify_all();
        }
        let limit = counts.limit.unwrap_or(LIMIT);
        let began = Instant::now();
        while !counts.met {
            if counts.gave_up.is_none() && began.elapsed() >= limit {
                // The first to give up: the count of this moment is the
                // round's, and the others that wait are told.
                counts.gave_up = Some((counts.inside, limit));
                self.changed.notify_all();
            }
            if let Some((met, waited)) = counts.gave_up {
                // This write is under way no more. The panic is not under
                // the lock, which the others find whole.
                let meet = counts.meet;
                counts.inside -= 1;
                drop(counts);
                round_failed(met, meet, waited);
            }
            let left = limit.saturating_sub(began.elapsed());
            counts = (self.changed.wait_timeout(counts, left))
                .expect("no panic at the meeting")
                .0;
        }
    }

    fn leave(&self) {
        self.counts.lock().expect("no panic at the meeting").inside -= 1;
    }
}

/// Fails the test of a write of a round in which one gave up.
fn round_failed(met: usize, meet: usize, waited: Duration) -> ! {
    panic!(
        "{met} of the {meet} writes that were to be under way at once had met \
         when one of them had waited {waited:?} for the others"
    )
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

/// What a write that gave up panicked with.
fn said(panic: std::thread::Result<()>) -> String {
    let panic = panic.expect_err("the write gave up");
    (panic.downcast_ref::<String>()).map_or_else(String::new, Clone::clone)
}

#[test]
fn a_write_that_waits_for_writes_that_do_not_come_fails_its_test() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let meeting = Meeting::default();
    meeting.of(2);
    meeting.within(Duration::from_millis(50));
    let alone = "1 of the 2 writes that were to be under way at once had met \
                 when one of them had waited 50ms for the others";
    // One write, where two are to meet: it waits its limit and fails.
    assert_eq!(
        said(catch_unwind(AssertUnwindSafe(|| meeting.enter()))),
        alone
    );
    // The lock is whole behind the panic: the counts are read.
    assert_eq!(meeting.seen(), (1, 1));
    // A write that comes behind the failure fails with the same count. It
    // does not meet the write that has gone, and is not counted.
    assert_eq!(
        said(catch_unwind(AssertUnwindSafe(|| meeting.enter()))),
        alone
    );
    assert_eq!(meeting.seen(), (1, 1));
    // The next round begins with no write under way.
    meeting.of(1);
    meeting.enter();
    meeting.leave();
    assert_eq!(meeting.seen(), (1, 1));
}

#[test]
fn the_writes_that_wait_fail_together_when_one_of_them_gives_up() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let meeting = Meeting::default();
    meeting.of(3);
    let two = "2 of the 3 writes that were to be under way at once had met \
               when one of them had waited 50ms for the others";
    std::thread::scope(|scope| {
        // The first write waits with the limit of the tests. It fails long
        // before that: with the second, and with the second's count.
        let first = scope.spawn(|| catch_unwind(AssertUnwindSafe(|| meeting.enter())));
        while meeting.seen() != (1, 1) {
            std::thread::yield_now();
        }
        meeting.within(Duration::from_millis(50));
        assert_eq!(
            said(catch_unwind(AssertUnwindSafe(|| meeting.enter()))),
            two
        );
        assert_eq!(said(first.join().expect("the panic was caught")), two);
    });
    assert_eq!(meeting.seen(), (2, 2));
    // Neither is under way any more: the next round meets whole.
    meeting.of(1);
    meeting.enter();
    meeting.leave();
    assert_eq!(meeting.seen(), (1, 1));
}
