//! What a checkpoint of a store of pages costs, phase by phase, beside a
//! checkpoint of a GroveDB on RocksDB.
//!
//! ```text
//! v2_checkpoint new DIR
//! v2_checkpoint open DIR
//! v2_checkpoint layer STORE BYTES [--commit BYTES]
//! v2_checkpoint make STORE DIR
//! v2_checkpoint rocks-open DIR
//! v2_checkpoint rocks-make DIR TO [--aux BYTES]
//! v2_checkpoint rocks-reopen TO
//! v2_checkpoint beside STORE DIR [--commit BYTES] [--before COMMITS]
//! v2_checkpoint rocks-beside DIR TO [--commit BYTES] [--before COMMITS]
//! v2_checkpoint nothing
//! v2_checkpoint cycles STORE CHECKPOINTS CYCLE
//! v2_checkpoint rocks-cycles DIR CHECKPOINTS CYCLE
//! CYCLE: --documents N [--owners N] [--index owner|owner-created] [--from STEPS] --cycle STEPS
//!        --cycles N [--keep N] [--seed N] [--group STEPS] [--relay PAGES_A_STEP]
//!        [--bases rule|none]
//! ```
//!
//! and behind each of them, where one phase is to be counted alone:
//!
//! ```text
//! ... --count PHASE CONTROL ACK
//! ```
//!
//! A command is a few phases in one process (`open`, then what the
//! command is for, then `close`), and whoever runs it counts from
//! outside: the whole process, or one phase of it. For one phase the
//! process is started by `perf stat --delay=-1
//! --control=fifo:CONTROL,ACK`, which counts nothing until it is told
//! to, and `--count PHASE CONTROL ACK` names the phase and the two
//! FIFOs: the process tells `perf` to count as the phase begins and to
//! stop as it ends, and waits for the answer each time. So the count is
//! of every thread of the process over that phase and of nothing else.
//! `nothing` is a phase with nothing in it: what the switching itself
//! adds to a count.
//!
//! `cycles` and `rocks-cycles` are no phases: each is the run that ages
//! the reference workload (`workload::aging`; `--documents`,
//! `--owners`, `--index`, `--seed` and `--from` are those of the load
//! and the aging that made the state), cut into cycles of `--cycle` state transitions. At the
//! end of each cycle a checkpoint is made in
//! `CHECKPOINTS/<the cycle's number>` and stays open, and then the
//! oldest of more than `--keep` (3) is removed: its directory first,
//! under the open handle, then the handle. Printed at each of the two
//! moments is what the directories hold on the device, each file once
//! whatever names it has: the database's own, what the checkpoints hold
//! beside it, and the most that both held at any of the moments of the
//! cycle at which it is counted: behind the first commit that brings
//! the state transitions since the last count to `--group` (200), and
//! at the cycle's end, which is each write-back of the store and the
//! same blocks of RocksDB. `cycles` runs the maker over the store as
//! `v2_age age` does, twenty steps a commit and a write-back once
//! `--group` steps (200) are committed since the last,
//! with `--relay` pages of the relayout a step (1), and prints the
//! places beside it: those that the newest state names, those that each
//! pin alone holds, from the oldest pin to the newest, and those that
//! pins share with one another and not with the newest state; at a
//! making also the free places and the pages that the base lies in.
//! What the page files hold beside all of these is the pages of the
//! pins' tables and the places that are held for a state someone still
//! reads. Before each making a line `moment=written` says what the
//! cycle's write-backs did to the free places: how many places they
//! took, the least and the most that were free behind a write-back, and
//! the deepest fall of the free places inside the cycle, from the most
//! that were free to the least behind it. What the page files, the journal and the log hold on the
//! device is said apart. `cycles` makes a base behind a write-back once
//! the journal behind the base in force holds more bytes than the pages
//! of that base, and at least 1 MiB (`Store::base_figures`): the rule
//! of a caller that keeps the journal short. With `--bases none` it
//! makes none, and the journal is never cut: it grows by the records of
//! the write-backs, the pins and their releases. `rocks-cycles` takes
//! the option and does nothing with it.
//! `rocks-cycles` commits each block of twenty steps as one transaction
//! and opens each checkpoint by the open of a database.
//!
//! A phase ends where the call that it is of answers: the count is
//! stopped there, and what the phase's line says beside it (the files of
//! a checkpoint, the pages of a store) is found out behind that.
//!
//! Every phase prints one line with what it took: the time,
//! what the process read and wrote as `/proc/self/io` says it, and, for
//! a store of pages, what went through its file layer: the bytes written
//! and read, the syncs of files and of directories, the links, the
//! renames, the files made and the files removed. What a store writes
//! through the guard of a marker (the marker's bytes at a making, one
//! byte at a release, each with one sync) goes past that layer and is in
//! the process's counts alone.
//!
//! `DIR` and `STORE` are directories of stores of pages
//! (`lignin_store::v2::Store`), as `v2_bulk --store` makes them, or of a
//! checkpoint that `make` made. Each is opened as a store is opened,
//! which writes: give a copy.
//!
//! - `new` makes a store with no page in `DIR`, which holds nothing
//!   or is not there: a store to try the other commands on. A
//!   checkpoint of it is made of copies, since its state is in no page
//!   file.
//! - `open` opens the store and closes it.
//! - `layer` opens it and commits groups of `--commit` bytes (64,000)
//!   with no write-back, until the log holds `BYTES` of them above the
//!   commit that the pages cover: what a store holds of a layer that
//!   nothing has written back. The groups hold rows of padding, so the
//!   store is good for these commands and for nothing else afterwards.
//! - `make` opens it and makes a checkpoint of it in `DIR`
//!   (`Store::checkpoint`), which answers the checkpoint's store open;
//!   both are closed. The open of the store, the call and the two closes
//!   are printed apart.
//! - `rocks-open` opens a GroveDB on RocksDB in `DIR` and closes it,
//!   `rocks-make` opens it and makes a checkpoint of it in `TO`
//!   (`GroveDb::create_checkpoint`), and `rocks-reopen` opens that
//!   checkpoint as a GroveDB by the open of a database
//!   (`GroveDb::open`), which is how a caller opens a checkpoint that
//!   it goes on to serve reads from. With `--aux BYTES`, `rocks-make` first
//!   commits auxiliary rows of padding in transactions of 64,000 bytes
//!   until they are `BYTES` (the phase `fill`), so that the checkpoint
//!   is made of a database that holds that much in memory and in its
//!   log and in no table file: RocksDB's side of a layer that nothing
//!   has written back.
//! - `beside` and `rocks-beside` say how long a commit waits for a
//!   checkpoint. A second thread commits back to back, groups of
//!   `--commit` bytes (16,000) in rows of 2,000, with no write-back and
//!   no sync of its own. Once it has made `--before` commits (150) the
//!   first thread makes a checkpoint, `beside` by the store's call and
//!   `rocks-beside` by `GroveDb::create_checkpoint` and the open of the
//!   checkpoint behind it, and then lets as many commits pass again.
//!   Timed is the call that commits and nothing around it:
//!   `Store::commit` of a group that is built, and
//!   `GroveDb::commit_transaction` of a transaction that holds its
//!   rows. One line says how long the making took, and of the commit
//!   calls that ran beside it, and of those that ran beside nothing,
//!   how many they were, the middle of their times and the longest. A
//!   call is in one class: one that ran beside the making and beside the
//!   open behind it is counted with the making.

use std::{
    any::Any,
    collections::{HashMap, HashSet, VecDeque},
    fmt, fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use grovedb::{GroveDb, RocksDbEngine};
use grovedb_version::version::GroveVersion;
use lignin_format::{
    v2::{log::GroupWriter, Column, Counter, Generation, Row, PAGE_SIZE},
    CommitVersion,
};
use lignin_io::{Create, DirEntry, OpenMode, StdVfs, SyncItem, Vfs, VfsFile, VfsLock};
use lignin_store::v2::{
    files::{JOURNAL_DIR, LOG_DIR, PAGES_DIR},
    First, Options as StoreOptions, Store,
};
use lignin_testkit::{
    bench::{Block as _, Engine as _, RocksDbEngine as RocksDbBench},
    golden::run::STACK_BYTES,
    maker::{
        drive::Driver,
        run::{forest_of, held_of, Disk, Run, Target as _, ValueAt},
    },
    workload::{
        aging::{Aging, BLOCK},
        drive::{Documents, Index},
    },
};

/// What went through the file layer of a store.
#[derive(Debug, Default)]
struct Counts {
    read: AtomicU64,
    written: AtomicU64,
    file_syncs: AtomicU64,
    dir_syncs: AtomicU64,
    links: AtomicU64,
    renames: AtomicU64,
    made: AtomicU64,
    removed: AtomicU64,
}

/// The counts at a moment.
#[derive(Clone, Copy, Debug, Default)]
struct Counted {
    read: u64,
    written: u64,
    file_syncs: u64,
    dir_syncs: u64,
    links: u64,
    renames: u64,
    made: u64,
    removed: u64,
}

impl Counts {
    fn now(&self) -> Counted {
        let of = |count: &AtomicU64| count.load(Ordering::Relaxed);
        Counted {
            read: of(&self.read),
            written: of(&self.written),
            file_syncs: of(&self.file_syncs),
            dir_syncs: of(&self.dir_syncs),
            links: of(&self.links),
            renames: of(&self.renames),
            made: of(&self.made),
            removed: of(&self.removed),
        }
    }
}

impl Counted {
    fn since(&self, earlier: &Counted) -> Counted {
        Counted {
            read: self.read - earlier.read,
            written: self.written - earlier.written,
            file_syncs: self.file_syncs - earlier.file_syncs,
            dir_syncs: self.dir_syncs - earlier.dir_syncs,
            links: self.links - earlier.links,
            renames: self.renames - earlier.renames,
            made: self.made - earlier.made,
            removed: self.removed - earlier.removed,
        }
    }
}

impl fmt::Display for Counted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "layer_written={} layer_read={} file_syncs={} dir_syncs={} links={} renames={} \
             files_made={} files_removed={}",
            self.written,
            self.read,
            self.file_syncs,
            self.dir_syncs,
            self.links,
            self.renames,
            self.made,
            self.removed
        )
    }
}

/// The system's file layer, counted.
#[derive(Debug)]
struct Counting {
    under: StdVfs,
    counts: Arc<Counts>,
}

/// A file of [`Counting`].
#[derive(Debug)]
struct CountedFile {
    under: Box<dyn VfsFile>,
    counts: Arc<Counts>,
}

fn add(count: &AtomicU64, by: u64) {
    count.fetch_add(by, Ordering::Relaxed);
}

impl Vfs for Counting {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        let under = self.under.open(path, mode)?;
        if matches!(
            mode,
            OpenMode::Write(Create::New) | OpenMode::Append(Create::New)
        ) {
            add(&self.counts.made, 1);
        }
        Ok(Box::new(CountedFile {
            under,
            counts: Arc::clone(&self.counts),
        }))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        add(&self.counts.renames, 1);
        self.under.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        add(&self.counts.links, 1);
        self.under.hard_link(original, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        add(&self.counts.removed, 1);
        self.under.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.under.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.under.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.under.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        add(&self.counts.dir_syncs, 1);
        self.under.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        // The system's own files are handed on, so that it makes their
        // syncs together as it does without this layer.
        fn under(file: &dyn VfsFile) -> io::Result<&dyn VfsFile> {
            let any: &dyn Any = file;
            (any.downcast_ref::<CountedFile>())
                .map(|file| &*file.under)
                .ok_or_else(|| io::Error::other("a file of another file layer"))
        }
        let mut handed = Vec::with_capacity(items.len());
        for item in items {
            handed.push(match *item {
                SyncItem::Data(file) => SyncItem::Data(under(file)?),
                SyncItem::All(file) => SyncItem::All(under(file)?),
                SyncItem::Dir(path) => SyncItem::Dir(path),
            });
            match item {
                SyncItem::Dir(_) => add(&self.counts.dir_syncs, 1),
                _ => add(&self.counts.file_syncs, 1),
            }
        }
        self.under.sync_together(&handed)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.under.lock(path)
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.under.lock_existing(path)
    }

    fn lock_shared_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.under.lock_shared_existing(path)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.under.links(path)
    }
}

impl VfsFile for CountedFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let read = self.under.read_at(buf, offset)?;
        add(&self.counts.read, read as u64);
        Ok(read)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.under.read_exact_at(buf, offset)?;
        add(&self.counts.read, buf.len() as u64);
        Ok(())
    }

    fn will_read(&self, offset: u64, len: u64) {
        self.under.will_read(offset, len)
    }

    fn reads_at_random(&self) {
        self.under.reads_at_random()
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        add(&self.counts.written, buf.len() as u64);
        self.under.write_at(buf, offset)
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<()> {
        self.under.punch_hole(offset, len)
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        add(&self.counts.written, buf.len() as u64);
        self.under.append(buf)
    }

    fn sync_data(&self) -> io::Result<()> {
        add(&self.counts.file_syncs, 1);
        self.under.sync_data()
    }

    fn sync_all(&self) -> io::Result<()> {
        add(&self.counts.file_syncs, 1);
        self.under.sync_all()
    }

    fn len(&self) -> io::Result<u64> {
        self.under.len()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.under.set_len(len)
    }
}

/// What the process read and wrote, as the system counts it.
#[derive(Clone, Copy, Debug, Default)]
struct ProcessIo {
    rchar: u64,
    wchar: u64,
    syscr: u64,
    syscw: u64,
}

impl ProcessIo {
    fn now() -> ProcessIo {
        let text = fs::read_to_string("/proc/self/io").unwrap_or_default();
        let field = |name: &str| {
            (text.lines())
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(": ")?.parse().ok())
                .unwrap_or(0)
        };
        ProcessIo {
            rchar: field("rchar"),
            wchar: field("wchar"),
            syscr: field("syscr"),
            syscw: field("syscw"),
        }
    }
}

/// The resident memory of the process in kB: what it is, and the most it
/// was.
fn resident() -> (u64, u64) {
    let text = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        (text.lines())
            .find_map(|line| {
                let rest = line.strip_prefix(name)?.strip_prefix(':')?;
                rest.split_whitespace().next()?.parse().ok()
            })
            .unwrap_or(0)
    };
    (field("VmRSS"), field("VmHWM"))
}

/// The switch of the `perf stat` that started this process and counts
/// one phase of it.
struct Switch {
    phase: String,
    control: fs::File,
    ack: fs::File,
}

/// The switch, where the command names one (`--count`).
static SWITCH: Mutex<Option<Switch>> = Mutex::new(None);

impl Switch {
    /// Opens the two FIFOs. Each is opened for reading and writing, so
    /// that no open waits for the other end.
    fn open(phase: &str, control: &str, ack: &str) -> Switch {
        let both = |path: &str| {
            (fs::OpenOptions::new().read(true).write(true).open(path))
                .unwrap_or_else(|error| panic!("the FIFO {path}: {error}"))
        };
        Switch {
            phase: phase.to_owned(),
            control: both(control),
            ack: both(ack),
        }
    }

    /// Tells `perf` to count (`enable`) or to stop (`disable`) where
    /// `phase` is the one it counts, and waits until `perf` has done so.
    fn tell(phase: &str, command: &str) {
        let mut switch = SWITCH.lock().expect("the switch");
        let Some(switch) = (switch.as_mut()).filter(|switch| switch.phase == phase) else {
            return;
        };
        (switch.control.write_all(format!("{command}\n").as_bytes())).expect("the control");
        // `perf` answers "ack\n" with the terminator of its string.
        let mut answer = [0; 16];
        let read = switch.ack.read(&mut answer).expect("the answer of perf");
        assert!(
            answer[..read].starts_with(b"ack"),
            "perf answered {answer:?}"
        );
    }
}

/// One phase of a command: from when it began to where it is stopped.
struct Phase {
    name: &'static str,
    began: Instant,
    io: ProcessIo,
    layer: Option<(Arc<Counts>, Counted)>,
}

impl Phase {
    fn begin(name: &'static str, counts: Option<&Arc<Counts>>) -> Phase {
        let layer = counts.map(|counts| (Arc::clone(counts), counts.now()));
        let io = ProcessIo::now();
        Switch::tell(name, "enable");
        Phase {
            name,
            layer,
            io,
            began: Instant::now(),
        }
    }

    /// Stops the phase: its time and its counts are taken here, and
    /// nothing that happens behind this is in them.
    fn stop(self) -> Stopped {
        let micros = self.began.elapsed().as_micros();
        Switch::tell(self.name, "disable");
        let io = ProcessIo::now();
        let (now, most) = resident();
        let layer = match &self.layer {
            Some((counts, earlier)) => format!(" {}", counts.now().since(earlier)),
            None => String::new(),
        };
        Stopped {
            line: format!(
                "phase={} micros={micros} process_written={} process_read={} write_calls={} \
                 read_calls={} resident_kb={now} most_resident_kb={most}{layer}",
                self.name,
                io.wchar - self.io.wchar,
                io.rchar - self.io.rchar,
                io.syscw - self.io.syscw,
                io.syscr - self.io.syscr,
            ),
        }
    }

    /// Stops the phase and prints its line.
    fn end(self) {
        self.stop().said("");
    }
}

/// A phase that was stopped: what it took, for its line.
struct Stopped {
    line: String,
}

impl Stopped {
    /// Prints the line of the phase, with `more` behind what it took.
    fn said(self, more: &str) {
        let between = if more.is_empty() { "" } else { " " };
        println!("{}{between}{more}", self.line);
    }
}

/// The bytes of the files that the directory `dir` holds, and how many
/// they are.
fn files_of(dir: &Path) -> (u64, u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let lens = entries.filter_map(|entry| Some(entry.ok()?.metadata().ok()?.len()));
    lens.fold((0, 0), |(bytes, files), len| (bytes + len, files + 1))
}

/// A group of the commit `version` of about `bytes` bytes: rows of
/// padding in the flat tree.
fn group(version: CommitVersion, counter: Counter, bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes + 256);
    let mut writer = GroupWriter::new(version, counter, &mut out);
    let rows = bytes.div_ceil(2_000).max(1);
    for at in 0..rows {
        let name = format!("padding {at}");
        let row = Row::Record {
            column: Column::Aux,
            prefix: &[8; 32],
            generation: Generation::new(4).expect("a generation"),
            key: name.as_bytes(),
        };
        let key = row.key().expect("a key");
        (writer.flat_put(&key, &vec![0xA5; bytes / rows])).expect("a row");
    }
    writer.finish().expect("a group");
    out
}

fn open_store(dir: &Path) -> (Store, Arc<Counts>) {
    let counts = Arc::new(Counts::default());
    let disk = Arc::new(Counting {
        under: StdVfs,
        counts: Arc::clone(&counts),
    });
    let phase = Phase::begin("open", Some(&counts));
    let store = Store::open(disk, dir, StoreOptions::default()).expect("the store opens");
    let opened = phase.stop();
    let view = store.view();
    let (last, _) = store.versions();
    let more = format!(
        "pages={} covers={} last={} pins={}",
        view.table().numbers().count(),
        view.table().head().covers.get(),
        last.get(),
        store.epoch_pins().len()
    );
    drop(view);
    opened.said(&more);
    (store, counts)
}

/// What the files under `dirs` hold on the device, in bytes: each file
/// once, whatever names it has, and no file that `but` has counted.
fn on_device(dirs: &[&Path], but: &mut HashSet<(u64, u64)>) -> u64 {
    let mut bytes = 0;
    let mut left: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    while let Some(dir) = left.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file) = entry.metadata() else {
                continue;
            };
            if file.is_dir() {
                left.push(entry.path());
            } else if but.insert((file.dev(), file.ino())) {
                bytes += file.blocks() * 512;
            }
        }
    }
    bytes
}

/// What a database and its checkpoints hold on the device: the
/// database's own files, what the checkpoints hold beside them, and
/// both.
fn held_on_device(database: &Path, checkpoints: &Path) -> (u64, u64, u64) {
    let mut seen = HashSet::new();
    let own = on_device(&[database], &mut seen);
    let beside = on_device(&[checkpoints], &mut seen);
    (own, beside, own + beside)
}

/// The run of `cycles` and of `rocks-cycles`, as the command names it.
struct Cycles {
    workload: Documents,
    seed: u64,
    from: u64,
    cycle: u64,
    cycles: u64,
    keep: usize,
    group: u64,
    relay: f64,
    /// Whether bases are made by the rule.
    bases: bool,
}

impl Cycles {
    fn of(words: &[&str]) -> Cycles {
        let mut named: HashMap<&str, &str> = HashMap::new();
        for pair in words.chunks(2) {
            let [name, value] = pair else { usage() };
            named.insert(name, value);
        }
        let mut number = |name: &str, or: Option<u64>| -> u64 {
            match (named.remove(name), or) {
                (Some(value), _) => value.parse().unwrap_or_else(|_| usage()),
                (None, Some(or)) => or,
                (None, None) => usage(),
            }
        };
        let cycles = Cycles {
            seed: number("--seed", Some(1)),
            from: number("--from", Some(0)),
            cycle: number("--cycle", None),
            cycles: number("--cycles", None),
            keep: number("--keep", Some(3)) as usize,
            group: number("--group", Some(200)),
            workload: Documents {
                documents: number("--documents", None),
                owners: number("--owners", Some(Documents::reference().owners)),
                index: match named.remove("--index") {
                    None | Some("owner") => Index::Owner,
                    Some("owner-created") => Index::OwnerCreated,
                    Some(_) => usage(),
                },
                ..Documents::reference()
            },
            relay: (named.remove("--relay"))
                .map_or(1.0, |relay| relay.parse().unwrap_or_else(|_| usage())),
            bases: match named.remove("--bases") {
                None | Some("rule") => true,
                Some("none") => false,
                Some(_) => usage(),
            },
        };
        if !named.is_empty() || cycles.cycle == 0 || cycles.group == 0 {
            usage()
        }
        cycles
    }

    fn said(&self, name: &str) {
        println!(
            "{name}: documents={} owners={} index={:?} seed={} from={} cycle={} cycles={} keep={} \
             group={} relay={} bases={}",
            self.workload.documents,
            self.workload.owners,
            self.workload.index,
            self.seed,
            self.from,
            self.cycle,
            self.cycles,
            self.keep,
            self.group,
            self.relay,
            if self.bases { "rule" } else { "none" }
        );
    }
}

/// The places that the pins of `store` hold and the newest state does
/// not name: those that each pin alone holds, from the oldest pin to the
/// newest, and those that more than one pin holds; with the pages of the
/// newest state.
fn held_by_pins(store: &Store) -> (usize, Vec<usize>, usize) {
    let view = store.view();
    let newest: HashSet<_> = view.table().pages().map(|(_, place)| place).collect();
    drop(view);
    let mut pins = store.epoch_pins();
    pins.sort_by_key(|pin| pin.id);
    let mut holders: HashMap<_, (usize, usize)> = HashMap::new();
    for (at, pin) in pins.iter().enumerate() {
        let pages = store.pinned_pages(pin.id).expect("the pages of a pin");
        let numbers: Vec<_> = pages.numbers().collect();
        for place in numbers.into_iter().filter_map(|page| pages.place(page)) {
            if !newest.contains(&place) {
                let holder = holders.entry(place).or_insert((0, at));
                *holder = (holder.0 + 1, at);
            }
        }
    }
    let mut alone = vec![0; pins.len()];
    let mut shared = 0;
    for (count, last) in holders.into_values() {
        match count {
            1 => alone[last] += 1,
            _ => shared += 1,
        }
    }
    (newest.len(), alone, shared)
}

fn cycles_of_the_store(dir: &Path, checkpoints: &Path, cycles: &Cycles) {
    cycles.said("cycles");
    let version = GroveVersion::latest();
    let store =
        Store::open(Arc::new(StdVfs), dir, StoreOptions::default()).expect("the store opens");
    let view = store.view();
    let head = view.table().head();
    let forest = forest_of(&view, head.flat_root, head.counter).expect("the forest");
    let held = held_of(&view).expect("the pages are counted");
    drop(view);
    let mut run = Run::new(Disk::new(store), forest, head.flat_root, head.covers, held);
    let mut aging = Aging::new(cycles.workload, cycles.seed, cycles.from);
    assert!(aging.bare_owner().is_none(), "an owner without a document");
    let mut driver = Driver::new(version);
    let mut kept: VecDeque<(PathBuf, Store)> = VecDeque::new();
    fs::create_dir_all(checkpoints).expect("the directory of the checkpoints");
    let (mut most, mut bases) = (0, 0u64);
    let said = |cycle: u64, moment: &str, run: &Run<Disk>, most: &mut u64| {
        let (own, beside, both) = held_on_device(dir, checkpoints);
        *most = both.max(*most);
        let store = run.target.store();
        let (newest, alone, shared) = held_by_pins(store);
        let pins = store.epoch_pins();
        // The count of the free places is a look at the markers too, as
        // the next making is: asked for at a making only, so that the
        // pin of a checkpoint that was just removed stands until the
        // store finds it by itself.
        let free = match moment {
            "made" => (store.give_back(0)).map_or("-".to_string(), |given| given.left.to_string()),
            _ => "-".to_string(),
        };
        let of = |name: &str| on_device(&[&dir.join(name)], &mut HashSet::new());
        println!(
            "cycle={cycle} moment={moment} steps={} own_bytes={own} checkpoints_bytes={beside} \
             both_bytes={both} most_bytes={most} page_files_bytes={} journal_bytes={} \
             log_bytes={} newest_pages={newest} pins={} pin_table_pages={} alone={alone:?} \
             shared_by_pins={shared} free={free} base_pages={} holes={} not_ready={}",
            run.totals.steps,
            of(PAGES_DIR),
            of(JOURNAL_DIR),
            of(LOG_DIR),
            pins.len(),
            pins.iter().map(|pin| pin.directory.len()).sum::<usize>(),
            store.base_figures().base_pages,
            store.stats().holes,
            run.target.not_ready
        );
    };
    said(0, "before", &run, &mut most);
    for cycle in 1..=cycles.cycles {
        most = 0;
        let blocks: Vec<_> = aging.blocks(cycles.cycle).collect();
        let (mut done, mut since) = (0, 0);
        let images_before = run.totals.images;
        // The free places behind each write-back of the cycle: the most,
        // the least, and the deepest fall from a most to a later least.
        let (mut most_free, mut least_free, mut fall) = (0, u64::MAX, 0);
        for block in &blocks {
            for op in block {
                let mut read = |place| run.target.pages(ValueAt(place));
                (driver.apply(&mut run.forest, op, &mut read)).expect("the driver takes the write");
            }
            let steps = BLOCK.min(cycles.cycle - done);
            run.step(steps);
            (done, since) = (done + steps, since + steps);
            run.commit().expect("a commit");
            if since >= cycles.group || done == cycles.cycle {
                let relay = (cycles.relay * since as f64).round() as u32;
                run.group(relay).expect("a write-back");
                since = 0;
                let store = run.target.store();
                let figures = store.base_figures();
                let of_the_base = (figures.base_pages * PAGE_SIZE as u64).max(1 << 20);
                if cycles.bases && figures.journal_bytes > of_the_base {
                    store.base().expect("a base");
                    bases += 1;
                }
                // The count is a look at the markers too, as the one
                // that a caller makes behind each hand-over.
                if let Ok(given) = store.give_back(0) {
                    most_free = most_free.max(given.left);
                    least_free = least_free.min(given.left);
                    fall = fall.max(most_free - given.left);
                }
                most = held_on_device(dir, checkpoints).2.max(most);
            }
        }
        println!(
            "cycle={cycle} moment=written steps={} taken_by_write_backs={} most_free={most_free} \
             least_free={least_free} deepest_fall={fall}",
            run.totals.steps,
            run.totals.images - images_before
        );
        // The new one is made before the oldest goes: the most that stand.
        let to = checkpoints.join(cycle.to_string());
        let checkpoint = run.target.store().checkpoint(&to).expect("a checkpoint");
        kept.push_back((to, checkpoint));
        said(cycle, "made", &run, &mut most);
        while kept.len() > cycles.keep {
            let (gone, handle) = kept.pop_front().expect("a checkpoint");
            fs::remove_dir_all(&gone).expect("the directory of a checkpoint is removed");
            drop(handle);
        }
        said(cycle, "removed", &run, &mut most);
    }
    drop(kept);
    println!(
        "the store was not ready {} times and made {bases} bases",
        run.target.not_ready
    );
    run.target.store().verify().expect("the store verifies");
}

fn cycles_of_rocksdb(dir: &Path, checkpoints: &Path, cycles: &Cycles) {
    cycles.said("rocks-cycles");
    let version = GroveVersion::latest();
    let mut engine = RocksDbBench::open(dir).expect("a GroveDB on RocksDB");
    engine.settle().expect("the database settles");
    let mut aging = Aging::new(cycles.workload, cycles.seed, cycles.from);
    assert!(aging.bare_owner().is_none(), "an owner without a document");
    let mut kept: VecDeque<(PathBuf, GroveDb<RocksDbEngine>)> = VecDeque::new();
    fs::create_dir_all(checkpoints).expect("the directory of the checkpoints");
    let said = |cycle: u64, moment: &str, steps: u64, most: &mut u64| {
        let (own, beside, both) = held_on_device(dir, checkpoints);
        *most = both.max(*most);
        let tables = |dir: &Path| {
            let names = fs::read_dir(dir).into_iter().flatten().flatten();
            names
                .filter(|entry| entry.path().extension().is_some_and(|end| end == "sst"))
                .count()
        };
        println!(
            "cycle={cycle} moment={moment} steps={steps} own_bytes={own} checkpoints_bytes={beside} \
             both_bytes={both} most_bytes={most} own_tables={}",
            tables(dir)
        );
    };
    let mut most = 0;
    said(0, "before", 0, &mut most);
    for cycle in 1..=cycles.cycles {
        most = 0;
        let blocks: Vec<_> = aging.blocks(cycles.cycle).collect();
        // Counted where the store's write-backs come: behind the first
        // block that brings the steps since the last count to `--group`,
        // and at the cycle's end.
        let (mut done, mut since) = (0, 0);
        for block in &blocks {
            let mut transaction = engine.begin_block();
            for op in block {
                transaction
                    .apply(op, version)
                    .expect("the engine takes the write");
            }
            transaction.commit().expect("a commit");
            engine.settle().expect("the database settles");
            let steps = BLOCK.min(cycles.cycle - done);
            (done, since) = (done + steps, since + steps);
            if since >= cycles.group || done == cycles.cycle {
                since = 0;
                most = held_on_device(dir, checkpoints).2.max(most);
            }
        }
        let to = checkpoints.join(cycle.to_string());
        engine.checkpoint(&to).expect("a checkpoint");
        let opened = GroveDb::<RocksDbEngine>::open_with_engine(&to).expect("the checkpoint opens");
        kept.push_back((to, opened));
        said(cycle, "made", aging.steps(), &mut most);
        while kept.len() > cycles.keep {
            let (gone, handle) = kept.pop_front().expect("a checkpoint");
            fs::remove_dir_all(&gone).expect("the directory of a checkpoint is removed");
            drop(handle);
        }
        said(cycle, "removed", aging.steps(), &mut most);
    }
    drop(kept);
    engine.flush().expect("a flush");
    engine.wait_for_background().expect("the background ends");
    said(cycles.cycles, "flushed", aging.steps(), &mut most);
}

/// The bytes of a commit and the commits before the making, of the
/// options of `beside` and `rocks-beside`.
fn beside_options(words: &[&str]) -> (usize, u64) {
    let (mut commit, mut before) = (16_000, 150);
    for pair in words.chunks(2) {
        let number = |text: &str| text.parse().unwrap_or_else(|_| usage());
        match pair {
            ["--commit", bytes] => commit = number(bytes),
            ["--before", commits] => before = number(commits) as u64,
            _ => usage(),
        }
    }
    (commit, before)
}

/// Waits until `made` is at least `commits`.
fn wait_for(made: &AtomicU64, commits: u64) {
    while made.load(Ordering::Relaxed) < commits {
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// One line on the commit calls of a thread beside what another did:
/// `calls` are the beginning and the end of each, and `windows` the
/// names, beginnings and ends of what the other thread did. For each
/// window, the calls that ran for a part of it; and the calls that ran
/// beside none.
fn said_beside(windows: &[(&str, Duration, Duration)], calls: &[(Duration, Duration)]) {
    let said = |name: &str, took: &mut Vec<u128>| {
        took.sort_unstable();
        format!(
            " {name}_commits={} {name}_middle_micros={} {name}_longest_micros={}",
            took.len(),
            took.get(took.len() / 2).copied().unwrap_or(0),
            took.last().copied().unwrap_or(0)
        )
    };
    // The first window that a call ran for a part of, or none.
    let class = |(began, ended): &(Duration, Duration)| {
        (windows.iter()).position(|(_, from, to)| began < to && ended > from)
    };
    let of_class = |wanted: Option<usize>| -> Vec<u128> {
        (calls.iter())
            .filter(|call| class(call) == wanted)
            .map(|(began, ended)| (*ended - *began).as_micros())
            .collect()
    };
    let mut line = format!("beside commits={}", calls.len());
    let mut counted = 0;
    for (at, (name, from, to)) in windows.iter().enumerate() {
        let mut took = of_class(Some(at));
        counted += took.len();
        line += &format!(" {name}_micros={}", (*to - *from).as_micros());
        line += &said(name, &mut took);
    }
    let mut alone = of_class(None);
    assert_eq!(
        counted + alone.len(),
        calls.len(),
        "each call is in one class"
    );
    line += &said("alone", &mut alone);
    println!("{line}");
}

fn usage() -> ! {
    eprintln!(
        "usage: v2_checkpoint new DIR | open DIR | layer STORE BYTES [--commit BYTES] | make STORE DIR | \
         rocks-open DIR | rocks-make DIR TO [--aux BYTES] | rocks-reopen TO | beside STORE DIR \
         [--commit BYTES] [--before COMMITS] | rocks-beside DIR TO [--commit BYTES] [--before \
         COMMITS] | nothing, and \
         behind each: --count PHASE CONTROL ACK; or cycles STORE CHECKPOINTS CYCLE | \
         rocks-cycles DIR CHECKPOINTS CYCLE, with CYCLE: --documents N [--owners N] [--index \
         owner|owner-created] [--from STEPS] --cycle STEPS --cycles N [--keep N] [--seed N] \
         [--group STEPS] [--relay PAGES_A_STEP] [--bases rule|none]"
    );
    std::process::exit(2)
}

fn main() {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(at) = arguments.iter().position(|word| word == "--count") {
        let named: Vec<String> = arguments.drain(at..).collect();
        let [_, phase, control, ack] = &named[..] else {
            usage()
        };
        *SWITCH.lock().expect("the switch") = Some(Switch::open(phase, control, ack));
    }
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let number = |text: &str| -> usize { text.parse().unwrap_or_else(|_| usage()) };
    match words[..] {
        ["new", dir] => {
            let making = Store::make(Arc::new(StdVfs), Path::new(dir), StoreOptions::default())
                .expect("a making in a directory that holds nothing");
            let first = First {
                covers: CommitVersion::EMPTY,
                counter: Counter::NONE,
                flat_root: None,
            };
            drop(making.finish(first).expect("a store with no page"));
        }
        ["open", dir] => {
            let (store, counts) = open_store(Path::new(dir));
            let phase = Phase::begin("close", Some(&counts));
            drop(store);
            phase.end();
        }
        ["nothing"] => Phase::begin("nothing", None).end(),
        ["cycles", dir, checkpoints, ref rest @ ..]
        | ["rocks-cycles", dir, checkpoints, ref rest @ ..] => {
            let cycles = Cycles::of(rest);
            let (dir, checkpoints) = (PathBuf::from(dir), PathBuf::from(checkpoints));
            let pages = words[0] == "cycles";
            // The walk of a grove goes one call deeper for each tree on a
            // path.
            let run = move || match pages {
                true => cycles_of_the_store(&dir, &checkpoints, &cycles),
                false => cycles_of_rocksdb(&dir, &checkpoints, &cycles),
            };
            (std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn(run))
            .expect("a thread")
            .join()
            .expect("the run ends");
        }
        ["layer", dir, bytes] | ["layer", dir, bytes, "--commit", _] => {
            let commit = match words[..] {
                [.., "--commit", commit] => number(commit),
                _ => 64_000,
            };
            let (store, counts) = open_store(Path::new(dir));
            let phase = Phase::begin("layer", Some(&counts));
            let (mut last, _) = store.versions();
            let counter = store.counter();
            let (mut held, mut commits) = (0, 0);
            while held < number(bytes) {
                let version = last.next().expect("a version");
                let group = group(version, counter, commit);
                store.commit(&group, None).expect("a commit");
                (held, commits, last) = (held + group.len(), commits + 1, version);
            }
            store.sync_log().expect("the log is durable");
            (phase.stop()).said(&format!("commits={commits} group_bytes={held}"));
            drop(store);
        }
        ["make", dir, to] => {
            let to = PathBuf::from(to);
            let (store, counts) = open_store(Path::new(dir));
            let phase = Phase::begin("checkpoint", Some(&counts));
            let checkpoint = store.checkpoint(&to).expect("a checkpoint");
            let made = phase.stop();
            let (log_bytes, _) = files_of(&to.join(LOG_DIR));
            let (_, page_files) = files_of(&to.join(PAGES_DIR));
            let pin = store.epoch_pins().pop();
            let more = format!(
                "at={} log_bytes={log_bytes} page_files={page_files} pins={} \
                 pin_table_pages={}",
                checkpoint.versions().0.get(),
                store.epoch_pins().len(),
                pin.map_or(0, |pin| pin.directory.len())
            );
            made.said(&more);
            let phase = Phase::begin("close", Some(&counts));
            drop(checkpoint);
            drop(store);
            phase.end();
        }
        ["rocks-open", dir] => {
            let phase = Phase::begin("open", None);
            let db = GroveDb::<RocksDbEngine>::open_with_engine(dir).expect("a GroveDB on RocksDB");
            phase.end();
            let phase = Phase::begin("close", None);
            drop(db);
            phase.end();
        }
        ["rocks-make", dir, to] | ["rocks-make", dir, to, "--aux", _] => {
            let aux = match words[..] {
                [.., "--aux", bytes] => number(bytes),
                _ => 0,
            };
            let phase = Phase::begin("open", None);
            let db = GroveDb::<RocksDbEngine>::open_with_engine(dir).expect("a GroveDB on RocksDB");
            phase.end();
            if aux > 0 {
                let phase = Phase::begin("fill", None);
                let (mut held, mut commits, mut rows) = (0, 0, 0);
                while held < aux {
                    let transaction = db.start_transaction();
                    for _ in 0..32 {
                        let key = format!("padding {rows}");
                        (db.put_aux(key.as_bytes(), &[0xA5; 2_000], None, Some(&transaction)))
                            .unwrap()
                            .expect("an auxiliary row");
                        (held, rows) = (held + key.len() + 2_000, rows + 1);
                    }
                    (db.commit_transaction(transaction).unwrap()).expect("a commit");
                    commits += 1;
                }
                (phase.stop()).said(&format!("commits={commits} row_bytes={held}"));
            }
            let phase = Phase::begin("checkpoint", None);
            db.create_checkpoint(to).expect("a checkpoint");
            let made = phase.stop();
            let (bytes, files) = files_of(Path::new(to));
            made.said(&format!("files={files} file_bytes={bytes}"));
            let phase = Phase::begin("close", None);
            drop(db);
            phase.end();
        }
        ["beside", dir, to, ref rest @ ..] => {
            let (commit, before) = beside_options(rest);
            let to = PathBuf::from(to);
            let (store, counts) = open_store(Path::new(dir));
            let (mut last, _) = store.versions();
            let counter = store.counter();
            let zero = Instant::now();
            let (made, stop) = (AtomicU64::new(0), AtomicBool::new(false));
            let (window, calls) = std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    let mut calls = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let version = last.next().expect("a version");
                        let group = group(version, counter, commit);
                        let began = zero.elapsed();
                        store.commit(&group, None).expect("a commit");
                        calls.push((began, zero.elapsed()));
                        last = version;
                        made.fetch_add(1, Ordering::Relaxed);
                    }
                    calls
                });
                wait_for(&made, before);
                let phase = Phase::begin("checkpoint", Some(&counts));
                let began = zero.elapsed();
                let checkpoint = store.checkpoint(&to).expect("a checkpoint");
                let ended = zero.elapsed();
                (phase.stop()).said(&format!("at={}", checkpoint.versions().0.get()));
                wait_for(&made, made.load(Ordering::Relaxed) + before);
                stop.store(true, Ordering::Relaxed);
                drop(checkpoint);
                let calls = writer.join().expect("the commits end");
                (("checkpoint", began, ended), calls)
            });
            said_beside(&[window], &calls);
            drop(store);
        }
        ["rocks-beside", dir, to, ref rest @ ..] => {
            let (commit, before) = beside_options(rest);
            let db = GroveDb::<RocksDbEngine>::open_with_engine(dir).expect("a GroveDB on RocksDB");
            let zero = Instant::now();
            let (made, stop) = (AtomicU64::new(0), AtomicBool::new(false));
            let (windows, calls) = std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    let (mut calls, mut rows) = (Vec::new(), 0u64);
                    while !stop.load(Ordering::Relaxed) {
                        // The rows of a group of the store (`group`).
                        let transaction = db.start_transaction();
                        let of_a_commit = commit.div_ceil(2_000).max(1);
                        let value = vec![0xA5; commit / of_a_commit];
                        for _ in 0..of_a_commit {
                            let key = format!("padding beside {rows}");
                            (db.put_aux(key.as_bytes(), &value, None, Some(&transaction)))
                                .unwrap()
                                .expect("an auxiliary row");
                            rows += 1;
                        }
                        let began = zero.elapsed();
                        (db.commit_transaction(transaction).unwrap()).expect("a commit");
                        calls.push((began, zero.elapsed()));
                        made.fetch_add(1, Ordering::Relaxed);
                    }
                    calls
                });
                wait_for(&made, before);
                let began = zero.elapsed();
                db.create_checkpoint(to).expect("a checkpoint");
                let made_at = zero.elapsed();
                let checkpoint =
                    GroveDb::<RocksDbEngine>::open_with_engine(to).expect("the checkpoint opens");
                let opened = zero.elapsed();
                wait_for(&made, made.load(Ordering::Relaxed) + before);
                stop.store(true, Ordering::Relaxed);
                drop(checkpoint);
                let calls = writer.join().expect("the commits end");
                (
                    [("checkpoint", began, made_at), ("open", made_at, opened)],
                    calls,
                )
            });
            said_beside(&windows, &calls);
            drop(db);
        }
        ["rocks-reopen", to] => {
            let phase = Phase::begin("open", None);
            let db = GroveDb::<RocksDbEngine>::open_with_engine(to).expect("the checkpoint opens");
            phase.end();
            let phase = Phase::begin("close", None);
            drop(db);
            phase.end();
        }
        _ => usage(),
    }
}
