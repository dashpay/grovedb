//! The store of a checkpoint that is made of copies (MK8): where the
//! file system makes no link from the store to the directory of the
//! checkpoint.

use std::io;

use lignin_io::{DirEntry, SyncItem, VfsFile, VfsLock};

use super::{
    inherit::{
        checkpoint_dir, manifest_at, names, one_pin, open_at, page_files, reads_pages,
        store_with_commits,
    },
    marks::{bytes_at, made_on_the_system, remove_tree, taken},
    *,
};
use crate::v2::{
    files::page_file_name,
    mark::{PINS_DIR, STANDS_DIR},
};

/// A file layer over the simulated one that does not make every link.
/// The tree under `other` is another file system: a link from inside it
/// to outside it, or the other way, is refused. With no such tree the
/// file system has no links, and every link is refused. A link that is
/// refused is refused with `why`.
#[derive(Debug)]
struct Volumes {
    sim: SimVfs,
    other: Option<PathBuf>,
    why: io::ErrorKind,
}

/// The directory that is another file system.
fn other() -> PathBuf {
    PathBuf::from("/other")
}

/// The file layer in which `other()` is another file system.
fn two_volumes(sim: &SimVfs) -> Arc<dyn Vfs> {
    Arc::new(Volumes {
        sim: sim.clone(),
        other: Some(other()),
        why: io::ErrorKind::CrossesDevices,
    })
}

/// The file layer that refuses every link with `why`.
fn without_links(sim: &SimVfs, why: io::ErrorKind) -> Arc<dyn Vfs> {
    Arc::new(Volumes {
        sim: sim.clone(),
        other: None,
        why,
    })
}

impl Vfs for Volumes {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        self.sim.open(path, mode)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.sim.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        let made = match &self.other {
            Some(other) => original.starts_with(other) == link.starts_with(other),
            None => false,
        };
        match made {
            true => self.sim.hard_link(original, link),
            false => Err(self.why.into()),
        }
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.sim.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.sim.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.sim.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.sim.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.sim.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        self.sim.sync_together(items)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.sim.lock(path)
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.sim.lock_existing(path)
    }

    fn lock_shared_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        self.sim.lock_shared_existing(path)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        self.sim.links(path)
    }
}

/// The store of `store_with_commits`, opened through `vfs`, with the
/// directory `other()` beside it: a covered state, and two commits above
/// it of which the second adopts pages.
fn store_through(sim: &SimVfs, vfs: &Arc<dyn Vfs>) -> (Store, Expected, u64) {
    store_through_with(sim, vfs, in_order())
}

/// As `store_through`, with the options `options`.
fn store_through_with(
    sim: &SimVfs,
    vfs: &Arc<dyn Vfs>,
    options: Options,
) -> (Store, Expected, u64) {
    let (store, pages, last) = store_with_commits(sim, options);
    drop(store);
    sim.create_dir(&other()).expect("a directory");
    sim.sync_dir(Path::new("/")).expect("a sync");
    let store = Store::open(Arc::clone(vfs), &dir(), options).expect("the store");
    (store, pages, last)
}

/// How many markers the store at `dir` has for its pins.
fn markers(sim: &SimVfs, dir: &Path) -> usize {
    match sim.read_dir(&dir.join(PINS_DIR)) {
        Ok(markers) => markers.len(),
        Err(_) => 0,
    }
}

/// Holds the store at `to` to what a copy is: its manifest names no pin,
/// it has no marker, and each of its page files is its own, under one
/// name.
pub(super) fn stands_on_nothing(sim: &SimVfs, to: &Path) {
    let manifest = manifest_at(sim, to);
    assert_eq!(manifest.stands_on, None);
    assert!(manifest.pins.is_empty());
    assert!(sim.read_dir(&to.join(STANDS_DIR)).is_err());
    for (number, own) in page_files(&manifest) {
        assert!(own, "page file {number}");
        let path = to.join(PAGES_DIR).join(page_file_name(number as u8));
        assert_eq!(sim.links(&path).expect("a page file"), 1, "{number}");
    }
}

#[test]
fn a_checkpoint_on_another_file_system_is_made_of_copies_and_stands_on_no_pin() {
    let sim = sim(101);
    let vfs = two_volumes(&sim);
    let (store, mut pages, last) = store_through(&sim, &vfs);
    let before = taken(&store);
    let to = other().join("checkpoint");
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");

    // It is at the commit it was made at, with the pages of that state,
    // and each lies where it lies in the store.
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    checkpoint.verify().expect("every page at its place");
    for number in pages.keys() {
        let place = |of: &Store| of.view().table().place(page(*number));
        assert!(place(&store).is_some(), "page {number}");
        assert_eq!(place(&checkpoint), place(&store), "page {number}");
    }
    // It stands on no pin, and its base is its own, with a free map.
    stands_on_nothing(&sim, &to);
    let manifest = manifest_at(&sim, &to);
    assert!(!page_files(&manifest).is_empty());
    assert!(!manifest.base.free_map.is_empty());
    assert_eq!(manifest.base.covers, version(MADE_AT + 1));
    // The pin of the call is released before the call answers, and its
    // marker is gone: the store holds what it held before.
    assert!(store.epoch_pins().is_empty());
    assert_eq!(markers(&sim, &dir()), 0);
    assert_eq!(taken(&store), before);
    drop(checkpoint);

    // The store goes on and is removed. The copy reads what it read.
    (store.commit(&group(last + 1, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, last + 1, &[1, 2, 3], 1, &[5], 6).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    store.give_back(usize::MAX).expect("holes");
    drop(store);
    remove_tree(&sim, &dir());
    let checkpoint = Store::open(Arc::clone(&vfs), &to, in_order()).expect("the copy");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));

    // It is a store as any other: a write-back takes places of the files
    // that were copied, a base is made in them, and an open finds it.
    let files = page_files(&manifest_at(&sim, &to));
    (checkpoint.commit(&group(last + 1, &[]), None)).expect("a commit");
    let (made, new) = write_back(&checkpoint, last + 1, &[4], 1, &[6], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    pages.remove(&6);
    pages.extend([(4, 3), (new[0], 3)]);
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    checkpoint.give_back(usize::MAX).expect("holes");
    checkpoint.base().expect("a base");
    checkpoint.verify().expect("every page at its place");
    drop(checkpoint);
    let checkpoint = Store::open(Arc::clone(&vfs), &to, in_order()).expect("the copy");
    assert_eq!(checkpoint.versions().0, version(last + 1));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    assert_eq!(page_files(&manifest_at(&sim, &to)), files);
    stands_on_nothing(&sim, &to);
}

#[test]
fn a_link_that_is_refused_as_one_that_is_never_made_gives_a_copy_and_any_other_fails_the_call() {
    for why in [
        io::ErrorKind::CrossesDevices,
        io::ErrorKind::Unsupported,
        io::ErrorKind::PermissionDenied,
    ] {
        let sim = sim(103);
        let vfs = without_links(&sim, why);
        let (store, pages, last) = store_through(&sim, &vfs);
        let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        assert_eq!(checkpoint.versions().0, version(last), "{why}");
        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{why}");
        stands_on_nothing(&sim, &checkpoint_dir());
        assert!(store.epoch_pins().is_empty(), "{why}");
        assert_eq!(markers(&sim, &dir()), 0, "{why}");
    }

    // A link that fails otherwise fails the call. Nothing is copied: the
    // directory holds no store, and the pin of the call is released
    // before the call answers.
    let sim = sim(103);
    let vfs = without_links(&sim, io::ErrorKind::OutOfMemory);
    let (store, pages, last) = store_through(&sim, &vfs);
    let refused = store.checkpoint(&checkpoint_dir());
    assert!(
        matches!(&refused, Err(Error::Io { error, .. }) if error.kind() == io::ErrorKind::OutOfMemory),
        "{refused:?}"
    );
    assert!(store.epoch_pins().is_empty());
    assert_eq!(markers(&sim, &dir()), 0);
    assert!(matches!(
        open_at(&sim, &checkpoint_dir()),
        Err(Error::NoStore | Error::Unfinished)
    ));
    // Where the links are made, the call made again clears what was left
    // and makes the checkpoint, which stands on its pin.
    drop(store);
    let store = open(&sim, in_order()).expect("the store");
    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    let pin = one_pin(&store);
    assert_eq!(manifest_at(&sim, &checkpoint_dir()).stands_on, Some(pin.id));
    assert_eq!(names(&sim, &dir(), pin.id), 2);
}

#[test]
fn a_copy_is_made_of_a_checkpoint_and_a_checkpoint_of_a_copy() {
    let sim = sim(107);
    let vfs = two_volumes(&sim);
    let (store, pages, last) = store_through(&sim, &vfs);
    // A checkpoint beside the store: its page files are the store's.
    let first = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    let pin = one_pin(&store);
    assert_eq!(manifest_at(&sim, &checkpoint_dir()).stands_on, Some(pin.id));

    // A checkpoint of it on the other file system is a copy: its pages
    // are read through the files that the first one inherited. It stands
    // on nothing, the first one holds no pin for it, and the pin that the
    // first one stands on is as it was.
    let copy_at = other().join("copy");
    let copy = first.checkpoint(&copy_at).expect("a copy");
    assert_eq!(copy.versions().0, version(last));
    assert_eq!(reads_pages(&copy, &pages), Ok(()));
    copy.verify().expect("every page at its place");
    stands_on_nothing(&sim, &copy_at);
    assert!(first.epoch_pins().is_empty());
    assert_eq!(markers(&sim, &checkpoint_dir()), 0);
    assert_eq!(one_pin(&store), pin);
    assert_eq!(names(&sim, &dir(), pin.id), 2);

    // A checkpoint of the copy beside it is linked, and stands on a pin
    // of the copy and on no other.
    let nested_at = other().join("nested");
    let nested = copy
        .checkpoint(&nested_at)
        .expect("a checkpoint of the copy");
    assert_eq!(reads_pages(&nested, &pages), Ok(()));
    let inner = one_pin(&copy);
    assert_eq!(inner.marker, Some(nested_at.clone()));
    assert_eq!(manifest_at(&sim, &nested_at).stands_on, Some(inner.id));
    let stands = (sim.read_dir(&nested_at.join(STANDS_DIR))).expect("its markers");
    assert_eq!(stands.len(), 1);
    assert!(page_files(&manifest_at(&sim, &nested_at))
        .iter()
        .all(|(_, own)| !own));

    // The store and its checkpoint are removed: the copy and its
    // checkpoint open and read.
    drop((nested, copy, first, store));
    remove_tree(&sim, &checkpoint_dir());
    remove_tree(&sim, &dir());
    let copy = Store::open(Arc::clone(&vfs), &copy_at, in_order()).expect("the copy");
    let nested = Store::open(Arc::clone(&vfs), &nested_at, in_order()).expect("its checkpoint");
    assert_eq!(reads_pages(&copy, &pages), Ok(()));
    assert_eq!(reads_pages(&nested, &pages), Ok(()));
    assert_eq!(one_pin(&copy), inner);
}

#[test]
fn a_checkpoint_of_a_store_with_no_page_has_nothing_to_link_and_stands_on_no_pin() {
    let sim = sim(109);
    let making = Store::make(Arc::new(sim.clone()), &dir(), in_order()).expect("a making");
    let store = (making.finish(First {
        covers: version(MADE_AT),
        counter: Counter::at(Identity::new(COUNTER).expect("an identity")),
        flat_root: None,
    }))
    .expect("a store");
    sim.sync_dir(Path::new("/")).expect("a sync");
    assert!(page_files(&manifest_at(&sim, &dir())).is_empty());
    (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");

    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 1));
    stands_on_nothing(&sim, &checkpoint_dir());
    assert!(store.epoch_pins().is_empty());
    assert_eq!(markers(&sim, &dir()), 0);
    drop(checkpoint);
    let checkpoint = open_at(&sim, &checkpoint_dir()).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 1));
}

#[test]
fn a_copy_has_every_page_file_up_to_the_last_one_that_holds_a_page_of_the_state() {
    // Page files of eight places. A pin holds the places that the state
    // lies at while every page is written again, twice: the first time
    // into what is free among those places and behind them, the second
    // time behind all of that. Then the pin is released, and the state
    // lies behind files that hold nothing of it.
    let options = Options {
        file_places: 8,
        ..in_order()
    };
    let sim = sim(131);
    let vfs = two_volumes(&sim);
    let (store, mut pages, mut last) = store_through_with(&sim, &vfs, options);
    let numbers: Vec<u32> = pages.keys().copied().collect();
    let pin = store.pin_epoch(&store.view()).expect("a pin");
    for salt in [8, 9] {
        last += 1;
        (store.commit(&group(last, &[]), None)).expect("a commit");
        let (made, _) = write_back(&store, last, &numbers, 0, &[], salt).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    store.release_pin(pin.id).expect("a release");
    pages.values_mut().for_each(|salt| *salt = 9);
    let lowest = (numbers.iter())
        .map(|number| {
            let place = store.view().table().place(page(*number));
            place.expect("a place").file()
        })
        .min()
        .expect("a page");
    assert!(lowest > 2, "the state begins in file {lowest}");

    // The copy has a file for each number up to the last one that holds
    // a page of the state: its base lies in the first, and at least one
    // of them holds nothing. Each is its own, the manifest lists them
    // all, and the directory holds no other.
    let to = other().join("checkpoint");
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    checkpoint.verify().expect("every page at its place");
    stands_on_nothing(&sim, &to);
    let files = page_files(&manifest_at(&sim, &to));
    let last_file = files.len() as u32;
    assert!(last_file > u32::from(lowest));
    assert_eq!(
        files,
        (1..=last_file)
            .map(|number| (number, true))
            .collect::<Vec<_>>()
    );
    let listed = (sim.read_dir(&to.join(PAGES_DIR))).expect("the page files");
    assert_eq!(listed.len(), files.len());
    {
        let state = checkpoint.state();
        let space = state.ledger.space();
        assert_eq!(space.own_files().count(), files.len());
        let empty = (1..lowest)
            .filter(|file| space.taken_extent(*file) == 0)
            .count();
        assert!(empty > 0);
        assert!(space.taken_extent(1) > 0);
    }
    drop(checkpoint);
    let checkpoint = Store::open(Arc::clone(&vfs), &to, options).expect("the copy");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    assert_eq!(page_files(&manifest_at(&sim, &to)), files);
}

#[test]
fn a_copy_whose_making_fails_is_there_or_is_not_and_its_pin_is_released() {
    let (mut none, mut there, mut ended, mut made_all_the_same, mut waited) = (0, 0, 0, 0, 0);
    let mut name_left = 0;
    let to = other().join("checkpoint");
    for op in 1.. {
        let sim = sim(113);
        let vfs = two_volumes(&sim);
        let (store, pages, last) = store_through(&sim, &vfs);
        let before = sim.stats();
        sim.add_rule(FaultRule::new(Fault::Eio).from_op(before.ops + op).times(1));
        let made = store.checkpoint(&to);
        let fell = sim.stats().faults > before.faults;
        sim.clear_rules();
        if !fell {
            // The making, and the look behind it, had fewer operations:
            // each was met by a fault.
            made.expect("a checkpoint that no fault met");
            break;
        }
        if store.ended().is_some() {
            // A sync was refused, of the log, of a page file, of the
            // pin's record or of the word of the release. The next open
            // settles the pin: it has a marker of one name at most.
            drop((made, store));
            let store = open(&sim, in_order()).expect("the store");
            assert!(store.epoch_pins().is_empty(), "operation {op}");
            assert_eq!(markers(&sim, &dir()), 0, "operation {op}");
            assert_eq!(reads_pages(&store, &pages), Ok(()), "operation {op}");
            match open_at(&sim, &to) {
                Ok(checkpoint) => {
                    assert_eq!(checkpoint.versions().0, version(last), "operation {op}");
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                    stands_on_nothing(&sim, &to);
                }
                Err(Error::NoStore | Error::Unfinished) => {}
                Err(other) => panic!("operation {op}: {other}"),
            }
            ended += 1;
            continue;
        }
        match made {
            // A fault that the making got over, or one that met the look
            // behind it: the next look releases the pin.
            Ok(checkpoint) => {
                assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                made_all_the_same += 1;
            }
            // An error does not say that there is no store. The call made
            // again does.
            Err(_) => {
                let again = match store.checkpoint(&to) {
                    Err(Error::NotReady { .. }) => {
                        waited += 1;
                        store.base().expect("a base");
                        store.checkpoint(&to)
                    }
                    other => other,
                };
                match again {
                    Ok(checkpoint) => {
                        none += 1;
                        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                    }
                    Err(Error::Exists) => {
                        there += 1;
                        let checkpoint = open_at(&sim, &to).expect("the copy");
                        assert_eq!(checkpoint.versions().0, version(last), "operation {op}");
                        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                    }
                    Err(other) => panic!("operation {op}: {other}"),
                }
            }
        }
        stands_on_nothing(&sim, &to);
        // A look, behind a base where the record of the release was not
        // appended: the journal takes records again in the file that a
        // base begins.
        if let Err(Error::NotReady { .. }) = store.give_back(0) {
            waited += 1;
            store.base().expect("a base");
            store.give_back(0).expect("a look");
        }
        assert!(store.epoch_pins().is_empty(), "operation {op}");
        assert_eq!(reads_pages(&store, &pages), Ok(()), "operation {op}");
        // A marker whose name the release could not remove says that
        // its pin is released, and the next open removes it.
        for marker in (sim.read_dir(&dir().join(PINS_DIR))).expect("the markers") {
            let bytes = bytes_at(&sim, &dir().join(PINS_DIR).join(&marker.name));
            assert_eq!(bytes[0], b'R', "operation {op}");
            name_left += 1;
        }
        drop(store);
        let store = open(&sim, in_order()).expect("the store");
        assert!(store.epoch_pins().is_empty(), "operation {op}");
        assert_eq!(markers(&sim, &dir()), 0, "operation {op}");
    }
    eprintln!(
        "the making of a copy that a fault meets: {none} left no store, {there} left the store \
         and answered an error, {ended} ended the session, {made_all_the_same} were made all the \
         same; {waited} of the calls and looks behind them waited for a base, and {name_left} \
         releases left the name of a marker to the next open"
    );
    assert!(none > 5 && there > 0 && ended > 0 && made_all_the_same > 0 && name_left > 0);
}

#[test]
fn a_crash_at_any_moment_of_the_making_of_a_copy_leaves_a_whole_store_or_none_and_no_pin() {
    let (mut none, mut whole, mut states) = (0, 0, 0);
    let to = other().join("checkpoint");
    for point in 1.. {
        let sim = sim(127);
        let vfs = two_volumes(&sim);
        let (store, pages, last) = store_through(&sim, &vfs);
        sim.crash_at(CrashPoint::AfterChange(sim.stats().changes + point));
        let made = store.checkpoint(&to);
        let ended = !sim.is_powered_off();
        drop((made, store));
        for after in crash_states(&sim) {
            states += 1;
            // The store it is made of is as it was, and its open has
            // looked at the markers: a copy holds no pin, whatever is
            // there of it.
            let source = open(&after, in_order()).expect("the store");
            assert_eq!(reads_pages(&source, &pages), Ok(()), "after change {point}");
            assert!(source.epoch_pins().is_empty(), "after change {point}");
            assert_eq!(markers(&after, &dir()), 0, "after change {point}");
            match open_at(&after, &to) {
                Ok(checkpoint) => {
                    whole += 1;
                    assert_eq!(checkpoint.versions().0, version(last), "{point}");
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{point}");
                    checkpoint.verify().expect("every page at its place");
                    stands_on_nothing(&after, &to);
                }
                Err(Error::NoStore | Error::Unfinished) => none += 1,
                Err(other) => panic!("after change {point}: {other}"),
            }
        }
        if ended {
            break;
        }
    }
    eprintln!(
        "the making of a copy: {states} states, of which {none} hold no store there and {whole} \
         the whole one"
    );
    assert!(none > 10 && whole > 0);
}

/// Run by hand: `LIGNIN_OTHER_FS` names a directory on another file
/// system than the one of the temporary directory. It makes the call
/// through the file layer of the system, where the tests above make it
/// through a file layer that refuses links. The store is made in the
/// temporary directory, which `TMPDIR` names, and the checkpoint in the
/// other one:
///
/// ```text
/// TMPDIR=/mnt/one LIGNIN_OTHER_FS=/mnt/other cargo test -p lignin-store --lib -- --ignored \
///     --exact v2::write::tests::copied::a_checkpoint_across_two_file_systems_of_the_system_is_made_of_copies
/// ```
#[test]
#[ignore = "needs LIGNIN_OTHER_FS: a directory on another file system than the temporary one"]
fn a_checkpoint_across_two_file_systems_of_the_system_is_made_of_copies() {
    let elsewhere = std::env::var_os("LIGNIN_OTHER_FS").expect("LIGNIN_OTHER_FS names a directory");
    let home = tempfile::tempdir().expect("a directory");
    let away = tempfile::tempdir_in(elsewhere).expect("a directory on the other file system");
    let vfs: Arc<dyn Vfs> = Arc::new(lignin_io::StdVfs);
    // The system makes no link from the one to the other, and says it
    // as the store takes it.
    let (one, two) = (home.path().join("one"), away.path().join("two"));
    drop((vfs.open(&one, OpenMode::Write(Create::New))).expect("a file"));
    let refused = (vfs.hard_link(&one, &two)).expect_err("a link across two file systems");
    assert_eq!(refused.kind(), io::ErrorKind::CrossesDevices, "{refused}");

    let dir = home.path().join("db");
    let (store, pages, last) = made_on_the_system(&vfs, &dir);

    // The checkpoint is a copy, at the last commit, and stands on no pin.
    let to = away.path().join("checkpoint");
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    checkpoint.verify().expect("every page at its place");
    let manifest = (read_manifest(&*vfs, &to).expect("a manifest that reads")).expect("a manifest");
    assert_eq!(manifest.stands_on, None);
    let files = page_files(&manifest);
    assert!(!files.is_empty() && files.iter().all(|(_, own)| *own));
    assert!(store.epoch_pins().is_empty());

    // The store is removed, and the copy opens and reads.
    drop((checkpoint, store));
    std::fs::remove_dir_all(&dir).expect("the store is removed");
    let checkpoint = Store::open(Arc::clone(&vfs), &to, in_order()).expect("the copy");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
}
