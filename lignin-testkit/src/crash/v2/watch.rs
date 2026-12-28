//! Every write boundary of a session, from one run of it.
//!
//! [`Watch`] is a [`Vfs`] over a [`SimVfs`]. It forwards every call, and
//! after each call that changed what a crash can leave it freezes the file
//! system as a [`CrashImage`], with what was expected of the stores at
//! that moment. The image is what
//! `SimVfs::crash_at(CrashPoint::AfterChange(n))` would leave, without the
//! session being run again for each `n`.
//!
//! It can also lie ([`Sabotage`]): a sync that is answered and not made is
//! how the campaign is shown to see what the file layer does, and not what
//! the store says of itself.
//!
//! # What a checkpoint shares
//!
//! A checkpoint has the page files of the store it was made of under
//! names of its own, and the watch holds both stores to what that asks of
//! them, by the file and not by the name ([`SimVfs::file_number`]):
//!
//! - no handle that was opened in the directory of a checkpoint writes,
//!   appends to, punches or sets the length of a file that the checkpoint
//!   inherited;
//! - nobody writes or punches a place that a checkpoint which stands
//!   names in such a file;
//! - nobody sets the length of a file that has two names.
//!
//! A call that does is passed on like any other, and is kept as a refusal
//! ([`Watch::refusals`]), which the campaign takes for a violation: the
//! watch is never to have one.
//!
//! No file is linked into a directory on another file system
//! ([`OTHER_FS`]): the link is refused there as the system refuses it,
//! and the checkpoint is made of copies.

use std::{
    collections::HashMap,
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
use lignin_store::v2::{
    files::{page_file_name, PAGES_DIR},
    PAGE_SIZE,
};

use super::model::{Expect, Stands, World, OTHER_FS};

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
    /// What was expected of the stores then.
    pub world: World,
    /// The number of the write boundary: how many operations had changed
    /// what a crash can leave.
    pub boundary: u64,
}

/// What is held of one file that a checkpoint shares.
#[derive(Default)]
struct Guarded {
    /// The members that inherited it.
    heirs: Vec<usize>,
    /// The places in it that a member which stands names, each with that
    /// member.
    places: HashMap<u32, usize>,
}

struct Seen {
    changes: u64,
    world: World,
    taken: Vec<Taken>,
    sabotage: Option<Sabotage>,
    lies: u64,
    faults: u64,
    /// The files that checkpoints share, by their numbers.
    guarded: HashMap<u64, Guarded>,
    refused: Vec<String>,
}

/// What a call does to a file.
#[derive(Clone, Copy)]
enum Touch {
    /// It changes the bytes from the first offset up to the second.
    Range(u64, u64),
    /// It appends.
    End,
    /// It sets the length.
    Len(u64),
}

/// Whether `path` lies on the other file system.
fn other_fs(path: &Path) -> bool {
    (path.as_os_str().as_encoded_bytes()).starts_with(OTHER_FS.as_bytes())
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
    /// A watch over `fs`, which expects of the stores what `world` says
    /// until it is told otherwise, and lies as `sabotage` says. What the
    /// checkpoints of `world` that stand share is held from here on.
    pub fn new(fs: SimVfs, world: World, sabotage: Option<Sabotage>) -> Self {
        let changes = fs.stats().changes;
        let faults = fs.stats().faults;
        let members = world.members.len();
        let watch = Self {
            fs,
            seen: Arc::new(Mutex::new(Seen {
                changes,
                world,
                taken: Vec::new(),
                sabotage,
                lies: 0,
                faults,
                guarded: HashMap::new(),
                refused: Vec::new(),
            })),
        };
        for member in 0..members {
            watch.guard(member);
        }
        watch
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

    /// What is expected now of the store whose session is at work.
    pub fn expect(&self) -> Expect {
        let seen = self.seen();
        seen.world.members[seen.world.current].expect.clone()
    }

    /// Changes what is expected of the store whose session is at work
    /// from here on.
    pub fn expecting(&self, change: impl FnOnce(&mut Expect)) {
        let mut seen = self.seen();
        let current = seen.world.current;
        change(&mut seen.world.members[current].expect);
    }

    /// The stores, with what is expected of each now.
    pub fn world(&self) -> World {
        self.seen().world.clone()
    }

    /// Changes the stores, and what is expected of them, from here on.
    pub fn changing<T>(&self, change: impl FnOnce(&mut World) -> T) -> T {
        change(&mut self.seen().world)
    }

    /// The session of the member `member` is at work from here on.
    /// Answered is the member whose session was.
    pub fn enter(&self, member: usize) -> usize {
        std::mem::replace(&mut self.seen().world.current, member)
    }

    /// Holds from here on what the member `member` shares, where it
    /// stands and shares anything: the files it inherited are found by
    /// the names they have in its directory now. A checkpoint that
    /// stands has every one of them: a name that is not there is kept as
    /// a refusal, since nothing could be held for that file.
    pub fn guard(&self, member: usize) {
        let mut seen = self.seen();
        let dir = seen.world.dir(member).join(PAGES_DIR);
        let of = &seen.world.members[member];
        let Some(shares) = of.shares.clone().filter(|_| of.stands == Stands::Made) else {
            return;
        };
        let mut numbers: HashMap<u8, u64> = HashMap::new();
        for file in &shares.files {
            let path = dir.join(page_file_name(*file));
            match self.fs.file_number(&path) {
                Ok(number) => {
                    numbers.insert(*file, number);
                }
                Err(error) => {
                    let what = format!(
                        "the checkpoint {member} stands, and {} that it inherited is not found: \
                         {error}",
                        path.display()
                    );
                    seen.refused.push(what);
                }
            }
        }
        for number in numbers.values() {
            seen.guarded.entry(*number).or_default().heirs.push(member);
        }
        for (file, index) in &shares.places {
            if let Some(number) = numbers.get(file) {
                let guarded = seen.guarded.entry(*number).or_default();
                guarded.places.insert(*index, member);
            }
        }
    }

    /// Holds nothing for the member `member` any more: its directory is
    /// being removed.
    pub fn unguard(&self, member: usize) {
        let mut seen = self.seen();
        for guarded in seen.guarded.values_mut() {
            guarded.heirs.retain(|heir| *heir != member);
            guarded.places.retain(|_, of| *of != member);
        }
        (seen.guarded).retain(|_, guarded| !guarded.heirs.is_empty() || !guarded.places.is_empty());
    }

    /// The calls since the last call of this that changed what a
    /// checkpoint shares where it may not be changed.
    pub fn refusals(&self) -> Vec<String> {
        std::mem::take(&mut self.seen().refused)
    }

    /// The images that were taken since the last call.
    pub fn drain(&self) -> Vec<Taken> {
        std::mem::take(&mut self.seen().taken)
    }

    /// The file system as it is, with what is expected of the stores now.
    pub fn now(&self) -> Taken {
        let seen = self.seen();
        Taken {
            image: self.fs.crash_image(),
            world: seen.world.clone(),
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
                world: seen.world.clone(),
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

    /// Which file `path` names, and whose directory it lies in.
    fn identity(&self, path: &Path) -> (Option<u64>, Option<usize>) {
        let number = self.fs.file_number(path).ok();
        (number, self.seen().world.owner(path))
    }

    /// Holds a call that is about to change the file `number`, through a
    /// handle of the member `owner` that was opened at `path`, to what
    /// the checkpoints share.
    fn touching(&self, path: &Path, number: Option<u64>, owner: Option<usize>, touch: Touch) {
        let Some(number) = number else {
            return;
        };
        let shown = path.display();
        let mut refusal = None;
        if matches!(touch, Touch::Len(_))
            && self.fs.file_number(path).ok() == Some(number)
            && self.fs.links(path).is_ok_and(|names| names > 1)
        {
            refusal = Some(format!(
                "the length of {shown} was set, and it has two names"
            ));
        }
        let mut seen = self.seen();
        if let Some(guarded) = seen.guarded.get(&number) {
            let page = PAGE_SIZE as u64;
            let named = |from: u64, to: u64| {
                let places = from / page..to.div_ceil(page);
                (guarded.places.iter())
                    .find(|(index, _)| places.contains(&u64::from(**index)))
                    .map(|(index, member)| (*index, *member))
            };
            let place = match touch {
                Touch::Range(from, to) => named(from, to),
                Touch::Len(len) => named(len, u64::MAX),
                Touch::End => None,
            };
            if let Some(heir) = owner.filter(|owner| guarded.heirs.contains(owner)) {
                let what = format!(
                    "the store of the checkpoint {heir} changed {shown}, which it inherited"
                );
                refusal = Some(what);
            } else if let Some((index, member)) = place {
                let what = format!(
                    "the place {index} of {shown} was changed, which the checkpoint {member} names"
                );
                refusal = Some(what);
            }
        }
        seen.refused.extend(refusal);
    }
}

impl Vfs for Watch {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        let file = self.observed(self.fs.open(path, mode))?;
        let (number, owner) = self.identity(path);
        Ok(Box::new(Watched {
            file,
            path: path.to_path_buf(),
            number,
            owner,
            syncs: AtomicU64::new(0),
            watch: self.clone(),
        }))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if other_fs(from) != other_fs(to) {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        self.observed(self.fs.rename(from, to))
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        if other_fs(original) != other_fs(link) {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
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
        let guard = self.observed(self.fs.lock(path))?;
        Ok(self.held(guard, path))
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        let guard = self.observed(self.fs.lock_existing(path))?;
        Ok(self.held(guard, path))
    }

    fn lock_shared_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        let guard = self.observed(self.fs.lock_shared_existing(path))?;
        Ok(self.held(guard, path))
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.fs.links(path)
    }
}

impl Watch {
    fn held(&self, guard: Box<dyn VfsLock>, path: &Path) -> Box<dyn VfsLock> {
        let (number, owner) = self.identity(path);
        Box::new(Held {
            guard,
            path: path.to_path_buf(),
            number,
            owner,
            watch: self.clone(),
        })
    }
}

struct Watched {
    file: Box<dyn VfsFile>,
    path: PathBuf,
    /// Which file it is, and whose directory it was opened in.
    number: Option<u64>,
    owner: Option<usize>,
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

    fn touching(&self, touch: Touch) {
        (self.watch).touching(&self.path, self.number, self.owner, touch);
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
        self.touching(Touch::Range(offset, offset + buf.len() as u64));
        self.watch.observed(self.file.write_at(buf, offset))
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<()> {
        self.touching(Touch::Range(offset, offset + len));
        self.watch.observed(self.file.punch_hole(offset, len))
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.touching(Touch::End);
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
        self.touching(Touch::Len(len));
        self.watch.observed(self.file.set_len(len))
    }
}

/// A guard of a lock file, whose file is watched as any other: what a
/// store writes into a marker through its guard is a write boundary too.
struct Held {
    guard: Box<dyn VfsLock>,
    path: PathBuf,
    number: Option<u64>,
    owner: Option<usize>,
    watch: Watch,
}

impl Held {
    fn inner(&self) -> io::Result<&dyn VfsFile> {
        (self.guard.file()).ok_or_else(|| io::ErrorKind::Unsupported.into())
    }

    fn touching(&self, touch: Touch) {
        (self.watch).touching(&self.path, self.number, self.owner, touch);
    }
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Held({})", self.path.display())
    }
}

impl VfsLock for Held {
    fn is_at(&self, path: &Path) -> io::Result<bool> {
        self.guard.is_at(path)
    }

    fn links(&self) -> io::Result<u64> {
        self.guard.links()
    }

    fn file(&self) -> Option<&dyn VfsFile> {
        self.guard.file().map(|_| self as &dyn VfsFile)
    }
}

impl VfsFile for Held {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.watch.observed(self.inner()?.read_at(buf, offset))
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.touching(Touch::Range(offset, offset + buf.len() as u64));
        self.watch.observed(self.inner()?.write_at(buf, offset))
    }

    fn punch_hole(&self, offset: u64, len: u64) -> io::Result<()> {
        self.touching(Touch::Range(offset, offset + len));
        self.watch.observed(self.inner()?.punch_hole(offset, len))
    }

    fn append(&self, buf: &[u8]) -> io::Result<u64> {
        self.touching(Touch::End);
        self.watch.observed(self.inner()?.append(buf))
    }

    fn sync_data(&self) -> io::Result<()> {
        self.watch.observed(self.inner()?.sync_data())
    }

    fn sync_all(&self) -> io::Result<()> {
        self.watch.observed(self.inner()?.sync_all())
    }

    fn len(&self) -> io::Result<u64> {
        self.watch.observed(self.inner()?.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.touching(Touch::Len(len));
        self.watch.observed(self.inner()?.set_len(len))
    }
}

#[cfg(test)]
mod tests {
    use lignin_io::{sim::SimConfig, Create};

    use super::*;
    use crate::crash::v2::model::{Member, Origin, Pinned, Shares};

    const PAGE: u64 = PAGE_SIZE as u64;
    const INHERITED: &str =
        "the store of the checkpoint 1 changed /c1/pages/01.pg, which it inherited";

    fn p(path: &str) -> &Path {
        Path::new(path)
    }

    /// A store and one checkpoint of it that stands: it inherited the
    /// page file 1, and names the places 0 and 2 of it.
    fn world() -> World {
        let mut world = World::of(Expect::default());
        let of = Origin {
            parent: 0,
            pinned: Arc::new(Pinned::default()),
            other: false,
            copy: false,
        };
        let shares = Shares {
            files: vec![1],
            places: vec![(1, 0), (1, 2)],
        };
        world.members.push(Member {
            of: Some(Arc::new(of)),
            pin: Some(7),
            shares: Some(Arc::new(shares)),
            ..world.members[0].clone()
        });
        world
    }

    /// The files of that world: two page files of four places in the
    /// store, the first with a second name in the checkpoint.
    fn files() -> SimVfs {
        let fs = SimVfs::new(SimConfig::new(5));
        for dir in ["/db", "/db/pages", "/c1", "/c1/pages", "/x2"] {
            fs.create_dir(p(dir)).expect("a directory");
        }
        for name in [page_file_name(1), page_file_name(2)] {
            let path = p("/db/pages").join(name);
            let file = (fs.open(&path, OpenMode::Write(Create::New))).expect("a file");
            (file.write_at(&vec![1; 4 * PAGE_SIZE], 0)).expect("its pages");
        }
        (fs.hard_link(p("/db/pages/01.pg"), p("/c1/pages/01.pg"))).expect("a second name");
        fs
    }

    fn open(watch: &Watch, path: &str) -> Box<dyn VfsFile> {
        (watch.open(p(path), OpenMode::Write(Create::Never))).expect("a handle")
    }

    #[test]
    fn a_change_of_what_a_checkpoint_shares_is_kept_as_a_refusal() {
        let watch = Watch::new(files(), world(), None);
        let image = [2; PAGE_SIZE];
        // The store changes the places of the shared file that the
        // checkpoint does not name, and a file that it does not share.
        let shared = open(&watch, "/db/pages/01.pg");
        shared.write_at(&image, PAGE).expect("a write");
        shared.punch_hole(3 * PAGE, PAGE).expect("a hole");
        let own = open(&watch, "/db/pages/02.pg");
        own.write_at(&image, 0).expect("a write");
        own.punch_hole(2 * PAGE, PAGE).expect("a hole");
        own.set_len(2 * PAGE).expect("a length");
        assert_eq!(watch.refusals(), Vec::<String>::new());

        // A place that the checkpoint names: written, punched, and
        // reached by a write that begins at the place before it.
        shared.write_at(&image, 2 * PAGE).expect("a write");
        shared.punch_hole(0, PAGE).expect("a hole");
        (shared.write_at(&[2; 2 * PAGE_SIZE], PAGE)).expect("a write");
        let refusals = watch.refusals();
        assert_eq!(refusals.len(), 3, "{refusals:?}");
        for (refusal, place) in refusals.iter().zip([2, 0, 2]) {
            let want = format!("the place {place} of /db/pages/01.pg was changed");
            assert!(refusal.starts_with(&want), "{refusal}");
            assert!(
                refusal.ends_with("which the checkpoint 1 names"),
                "{refusal}"
            );
        }
        // The length of a file with two names, also where that cuts
        // nothing.
        shared.set_len(4 * PAGE).expect("a length");
        let refusals = watch.refusals();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(refusals[0].ends_with("it has two names"), "{refusals:?}");

        // The store of the checkpoint changes nothing of the file that
        // it inherited, at whatever place.
        let heir = open(&watch, "/c1/pages/01.pg");
        heir.write_at(&image, PAGE).expect("a write");
        heir.punch_hole(3 * PAGE, PAGE).expect("a hole");
        heir.set_len(4 * PAGE).expect("a length");
        let refusals = watch.refusals();
        assert_eq!(refusals.len(), 3, "{refusals:?}");
        for refusal in &refusals {
            assert_eq!(refusal, INHERITED);
        }
        // A read is no change.
        (heir.read_at(&mut [0; 16], 0)).expect("a read");
        (shared.read_at(&mut [0; 16], 2 * PAGE)).expect("a read");
        assert_eq!(watch.refusals(), Vec::<String>::new());

        // Once the directory of the checkpoint is being removed nothing
        // is held for it.
        watch.unguard(1);
        shared.write_at(&image, 2 * PAGE).expect("a write");
        heir.write_at(&image, 0).expect("a write");
        assert_eq!(watch.refusals(), Vec::<String>::new());
    }

    #[test]
    fn an_append_to_a_file_that_a_checkpoint_inherited_is_kept_as_a_refusal() {
        let watch = Watch::new(files(), world(), None);
        let append = |path: &str| {
            let end = watch.open(p(path), OpenMode::Append(Create::Never));
            end.expect("a handle").append(b"more").expect("an append");
        };
        // The store appends to its file, which names no place there.
        append("/db/pages/01.pg");
        assert_eq!(watch.refusals(), Vec::<String>::new());
        append("/c1/pages/01.pg");
        assert_eq!(watch.refusals(), [INHERITED]);
    }

    #[test]
    fn a_checkpoint_that_does_not_stand_has_nothing_held_for_it() {
        for stands in [
            Stands::InDoubt,
            Stands::Going,
            Stands::Removed,
            Stands::Gone,
        ] {
            let mut world = world();
            world.members[1].stands = stands;
            let watch = Watch::new(files(), world, None);
            let shared = open(&watch, "/db/pages/01.pg");
            (shared.write_at(&[2; PAGE_SIZE], 2 * PAGE)).expect("a write");
            assert_eq!(watch.refusals(), Vec::<String>::new(), "{stands:?}");
            // It is held from the moment it stands.
            watch.changing(|world| world.members[1].stands = Stands::Made);
            watch.guard(1);
            (shared.write_at(&[2; PAGE_SIZE], 2 * PAGE)).expect("a write");
            assert_eq!(watch.refusals().len(), 1, "{stands:?}");
        }
    }

    #[test]
    fn a_file_that_a_standing_checkpoint_shares_and_that_is_not_there_is_a_refusal() {
        let fs = files();
        fs.remove_file(p("/c1/pages/01.pg")).expect("the name goes");
        let watch = Watch::new(fs, world(), None);
        let refusals = watch.refusals();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        let want = "the checkpoint 1 stands, and /c1/pages/01.pg that it inherited is not found";
        assert!(refusals[0].starts_with(want), "{refusals:?}");
        // Nothing is held for a file that was not found.
        let shared = open(&watch, "/db/pages/01.pg");
        (shared.write_at(&[2; PAGE_SIZE], 2 * PAGE)).expect("a write");
        assert_eq!(watch.refusals(), Vec::<String>::new());
    }

    #[test]
    fn no_file_is_linked_or_moved_between_the_two_file_systems() {
        let watch = Watch::new(files(), world(), None);
        watch.drain();
        let kind = |result: io::Result<()>| result.expect_err("it is refused").kind();
        let crosses = io::ErrorKind::CrossesDevices;
        let (here, there) = (p("/db/pages/02.pg"), p("/x2/02.pg"));
        assert_eq!(kind(watch.hard_link(here, there)), crosses);
        assert_eq!(kind(watch.rename(here, there)), crosses);
        assert_eq!(kind(watch.rename(p("/x2"), p("/db/x2"))), crosses);
        // Nothing was asked of the file system for them.
        assert_eq!(watch.drain().len(), 0);
        // Inside each of the two a file is linked and moved.
        (watch.hard_link(here, p("/c1/pages/02.pg"))).expect("a link");
        drop(
            watch
                .open(there, OpenMode::Write(Create::New))
                .expect("a file"),
        );
        (watch.hard_link(there, p("/x2/again.pg"))).expect("a link");
        (watch.rename(p("/x2/again.pg"), p("/x2/moved.pg"))).expect("a rename");
        assert_eq!(watch.links(there).expect("its names"), 2);
        assert_eq!(watch.drain().len(), 4);
    }

    #[test]
    fn what_is_written_through_the_guard_of_a_lock_file_is_a_write_boundary() {
        let watch = Watch::new(files(), world(), None);
        watch.drain();
        let mark = p("/db/MARK");
        let guard = watch.lock(mark).expect("a guard");
        assert_eq!(watch.drain().len(), 1);
        let file = guard.file().expect("its file");
        file.write_at(b"held", 0).expect("a write");
        assert_eq!(watch.drain().len(), 1);
        file.set_len(4).expect("a length");
        file.sync_all().expect("a sync");
        assert_eq!(watch.drain().len(), 1);
        let mut read = [0; 4];
        (file.read_exact_at(&mut read, 0)).expect("a read");
        assert_eq!(&read, b"held");
        assert!(guard.is_at(mark).expect("asked"));
        assert_eq!(guard.links().expect("its names"), 1);
        // The length of a file with one name is its holder's to set.
        assert_eq!(watch.refusals(), Vec::<String>::new());
        drop(guard);

        // Shared guards are passed on, any number of them, and a guard
        // that is alone is refused beside them.
        let first = watch.lock_shared_existing(mark).expect("a shared guard");
        let second = watch.lock_shared_existing(mark).expect("another");
        let refused = watch.lock_existing(mark).expect_err("it is held");
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(first.file().expect("its file").len().expect("asked"), 4);
        drop((first, second));
        drop(watch.lock_existing(mark).expect("a guard that is alone"));
    }

    #[test]
    fn what_a_session_says_is_expected_it_says_of_the_store_it_is_in() {
        let watch = Watch::new(files(), world(), None);
        watch.drain();
        watch.expecting(|expect| expect.last = 5);
        assert_eq!(watch.enter(1), 0);
        watch.expecting(|expect| expect.last = 9);
        assert_eq!(watch.expect().last, 9);
        // An image is taken with what was expected of every store.
        watch.create_dir(p("/c1/log")).expect("a directory");
        assert_eq!(watch.enter(0), 1);
        assert_eq!(watch.expect().last, 5);
        watch.expecting(|expect| expect.last = 6);
        let taken = watch.drain();
        assert_eq!(taken.len(), 1);
        let world = &taken[0].world;
        let last: Vec<u64> = (world.members.iter())
            .map(|member| member.expect.last)
            .collect();
        assert_eq!((last, world.current), (vec![5, 9], 1));
        assert_eq!(watch.now().world.members[0].expect.last, 6);
    }
}
