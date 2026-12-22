//! STORE-08-F2: a thread of the background work that ends by a panic is
//! told at once, and the session goes on without it
//! ([`Background::ended`]).
//!
//! In each test the file layer panics once: at the first call that one
//! thread of the session's background work makes on it after the test
//! arms it. The test waits until that thread has ended, which is how it
//! knows the panic happened, and the next look at the session's counts
//! names the thread and the words of the panic. A commit after it is
//! published and read, nothing is refused, the close answers
//! [`DbError::Panicked`] with the thread, and the next session reads
//! everything that was published.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use lignin_store::{cleaner::CleanerConfig, flush::FlushConfig};

use super::*;
use crate::{
    db::{Background, DbError, ThreadEnd},
    txn::tests::store::NoSync,
};

/// Where the file layer panics: at the first call that the thread of
/// this name makes once the test has armed it, and only that once.
#[derive(Debug)]
struct Trap {
    thread: String,
    armed: AtomicBool,
    sprung: AtomicBool,
}

impl Trap {
    fn on(thread: &str) -> Arc<Self> {
        Arc::new(Self {
            thread: format!("lignindb-{thread}"),
            armed: AtomicBool::new(false),
            sprung: AtomicBool::new(false),
        })
    }

    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn check(&self) {
        if self.armed.load(Ordering::SeqCst)
            && thread::current().name() == Some(self.thread.as_str())
            && !self.sprung.swap(true, Ordering::SeqCst)
        {
            panic!("planted in {}", self.thread);
        }
    }
}

/// [`NoSync`], with a [`Trap`] at every call of it and of its files.
#[derive(Debug)]
struct Trapped(Arc<Trap>);

impl Vfs for Trapped {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        self.0.check();
        let file = NoSync.open(path, mode)?;
        Ok(Box::new(TrappedFile(file, self.0.clone())))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.hard_link(original, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.0.check();
        NoSync.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.0.check();
        NoSync.sync_dir(path)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.0.check();
        NoSync.lock(path)
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.0.check();
        NoSync.lock_existing(path)
    }
}

#[derive(Debug)]
struct TrappedFile(Box<dyn VfsFile>, Arc<Trap>);

impl VfsFile for TrappedFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.1.check();
        self.0.read_at(buf, offset)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.1.check();
        self.0.read_exact_at(buf, offset)
    }

    fn will_read(&self, offset: u64, len: u64) {
        self.0.will_read(offset, len);
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.1.check();
        self.0.write_at(buf, offset)
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.1.check();
        self.0.append(buf)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.1.check();
        self.0.sync_data()
    }

    fn sync_all(&self) -> io::Result<()> {
        self.1.check();
        self.0.sync_all()
    }

    fn len(&self) -> io::Result<u64> {
        self.1.check();
        self.0.len()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.1.check();
        self.0.set_len(len)
    }
}

/// Options for a database on a file layer with `trap` in it.
fn trapped(trap: &Arc<Trap>, options: Options) -> Options {
    Options {
        vfs: Arc::new(Trapped(trap.clone())),
        ..options
    }
}

/// Whether the background thread `thread` of `db` has ended.
fn finished(db: &Db, thread: &str) -> bool {
    let threads = db.threads.lock().expect("the threads");
    let threads = threads.as_ref().expect("the session's threads");
    match thread {
        "write-back" => threads.write_back.is_finished(),
        "reclaim" => threads.reclaim.is_finished(),
        "cleaner" => threads.cleaner.is_finished(),
        other => panic!("no thread {other}"),
    }
}

/// What holds once the trap of `thread` has ended it: the session's
/// counts name it and the words of its panic, as its last error too, and
/// the session takes writes.
fn told(db: &Db, thread: &'static str) {
    assert!(finished(db, thread));
    let stats = db.stats();
    let ended = ThreadEnd {
        thread,
        panic: format!("planted in lignindb-{thread}"),
    };
    assert_eq!(
        stats.background,
        Background {
            last_error: Some(ended.to_string()),
            ended: vec![ended.clone()],
            ..stats.background.clone()
        }
    );
    assert_eq!(
        ended.to_string(),
        format!("the {thread} thread panicked: planted in lignindb-{thread}")
    );
    let text = stats.to_string();
    assert!(text.contains(&format!("\nended: {ended}\n")), "{text}");
    assert!(!text.contains("\nbackground: "), "{text}");
    assert_eq!(db.reopen(), None);
    assert_eq!(stats.reopen, None);
}

/// A commit after the end of a thread is published and read.
fn goes_on(db: &Db, after: Subtree) {
    plant(db, after, Merk::sized(b'a', 40, 60));
    let snapshot = db.snapshot();
    assert_eq!(seen(&snapshot.operation(), after, b"a"), Some((40, vec![])));
}

/// The close answers that `thread` panicked, and the next session reads
/// what `whole` looks at.
fn closed_and_opened(db: Db, dir: &Path, thread: &str, whole: impl Fn(&Db)) {
    match db.close() {
        Err(DbError::Panicked(said)) => assert_eq!(said, thread),
        other => panic!("the close answers {other:?}"),
    }
    let db = Db::open(dir, &options()).expect("the database is opened again");
    assert_eq!(db.stats().background, Background::default());
    whole(&db);
    db.close().expect("the session ends");
}

/// The cleaner's thread panics as a load of large values overwritten in
/// place makes dead files for it. No file of the value log is given back
/// by the thread after that; a turn on the caller's thread still runs.
#[test]
fn a_cleaner_that_panics_is_told_at_once() {
    let dir = temp();
    let trap = Trap::on("cleaner");
    let cleaning = Options {
        cleaner: Some(CleanerConfig {
            min_segment_len: 4 << 10,
            idle: Duration::from_millis(5),
            ..CleanerConfig::new()
        }),
        ..options()
    };
    let db = Db::open(dir.path(), &trapped(&trap, cleaning)).expect("a new database");
    plant(&db, subtree(1), Merk::sized(b'k', 12, 30));
    trap.arm();
    let mut round = 0_u32;
    wait_for("the cleaner's thread ends", || {
        round += 1;
        let value = vec![u8::try_from(round % 251).expect("a byte"); 32 << 10];
        let key = format!("k{}", round % 8).into_bytes();
        Writes {
            records: vec![(Column::Aux, subtree(1), key, value)],
            ..Writes::default()
        }
        .commit(&db);
        finished(&db, "cleaner")
    });
    told(&db, "cleaner");
    let dropped = db.stats().cleaner.value_files_dropped;
    goes_on(&db, subtree(2));
    db.clean().expect("a turn of the cleaner on this thread");
    assert!(db.stats().cleaner.value_files_dropped >= dropped);
    closed_and_opened(db, dir.path(), "cleaner", |db| {
        let snapshot = db.snapshot();
        assert_eq!(
            seen(&snapshot.operation(), subtree(2), b"a"),
            Some((40, vec![]))
        );
        let key = format!("k{}", round % 8).into_bytes();
        let value = vec![u8::try_from(round % 251).expect("a byte"); 32 << 10];
        assert_eq!(
            seen(&snapshot.operation(), subtree(1), &key),
            Some((12, vec![(Column::Aux, value)]))
        );
    });
}

/// The reclaimer's thread panics at its first call of the file layer
/// after a reader that held a drop back has let it go: in the drop's
/// first page step. The drop is not reclaimed in the session, and the
/// next session reclaims it.
#[test]
fn a_reclaimer_that_panics_is_told_at_once() {
    let dir = temp();
    let trap = Trap::on("reclaim");
    let db = Db::open(dir.path(), &trapped(&trap, options())).expect("a new database");
    plant(&db, subtree(1), Merk::sized(b'k', 300, 30));
    plant(&db, subtree(3), Merk::sized(b'k', 30, 30));
    let before = db.snapshot();
    Writes {
        drop: vec![subtree(1)],
        ..Writes::default()
    }
    .commit(&db);
    trap.arm();
    drop(before);
    wait_for("the reclaimer's thread ends", || finished(&db, "reclaim"));
    told(&db, "reclaim");
    assert_eq!(db.stats().reclaimed.merks, 0);
    goes_on(&db, subtree(2));
    closed_and_opened(db, dir.path(), "reclaim", |db| {
        while db.reclaim().more {}
        assert_eq!(db.stats().reclaimed.merks, 1, "the dropped Merk");
        let snapshot = db.snapshot();
        assert_eq!(seen(&snapshot.operation(), subtree(1), b"k"), None);
        assert_eq!(
            seen(&snapshot.operation(), subtree(2), b"a"),
            Some((40, vec![]))
        );
        assert_eq!(
            seen(&snapshot.operation(), subtree(3), b"k"),
            Some((30, vec![]))
        );
    });
}

/// Write-back's thread panics at its first call of the file layer after
/// a commit. Each commit after that makes the turns of write-back itself,
/// so none leaves a page version unwritten (`max_unwritten` is 0).
#[test]
fn a_write_back_that_panics_is_told_at_once() {
    let dir = temp();
    let trap = Trap::on("write-back");
    let writing = Options {
        flush: Some(FlushConfig {
            max_unwritten: 0,
            ..FlushConfig::new(PageSize::MIN)
        }),
        ..options()
    };
    let db = Db::open(dir.path(), &trapped(&trap, writing)).expect("a new database");
    plant(&db, subtree(1), Merk::sized(b'k', 30, 30));
    trap.arm();
    let mut round = 0_u8;
    wait_for("write-back's thread ends", || {
        round += 1;
        let key = vec![b'r', round];
        Writes {
            records: vec![(Column::Aux, subtree(1), key, vec![round; 64])],
            ..Writes::default()
        }
        .commit(&db);
        finished(&db, "write-back")
    });
    told(&db, "write-back");
    goes_on(&db, subtree(2));
    assert_eq!(db.stats().store.watch.unwritten, 0);
    closed_and_opened(db, dir.path(), "write-back", |db| {
        let snapshot = db.snapshot();
        assert_eq!(
            seen(&snapshot.operation(), subtree(1), b"k"),
            Some((30, vec![]))
        );
        assert_eq!(
            seen(&snapshot.operation(), subtree(2), b"a"),
            Some((40, vec![]))
        );
    });
}

/// The words of a panic that was raised with no text, and the lines of
/// the counts where a later error took the place of the last one.
#[test]
fn a_thread_end_in_words() {
    assert_eq!(super::super::panic_words(&"words"), "words");
    assert_eq!(super::super::panic_words(&String::from("text")), "text");
    assert_eq!(super::super::panic_words(&7_u32), "a panic with no words");
    let dir = temp();
    let db = Db::open(dir.path(), &options()).expect("a new database");
    let ended = ThreadEnd {
        thread: "cleaner",
        panic: "words".to_owned(),
    };
    db.shared.store.troubles.thread_ended(ended.clone());
    let stats = db.stats();
    assert_eq!(stats.background.ended, vec![ended.clone()]);
    assert_eq!(stats.background.last_error, Some(ended.to_string()));
    let later = "reclaiming: a later error";
    db.shared.store.troubles.reclaim_held_back(&"a later error");
    let text = db.stats().to_string();
    assert!(
        text.contains("\nended: the cleaner thread panicked: words\n"),
        "{text}"
    );
    assert!(text.contains(&format!("\nbackground: {later}\n")), "{text}");
    db.close().expect("the session ends");
}
