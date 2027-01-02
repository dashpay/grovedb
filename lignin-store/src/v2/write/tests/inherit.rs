//! The store of a checkpoint: it stands on a pin of the store it is made
//! of, and reads that store's page files and never writes them.

use lignin_format::v2::manifest::Manifest;
use lignin_io::EntryKind;

use super::*;
use crate::v2::{
    files::LOCK,
    mark::{self, pin_mark_name, stand_mark_name, PINS_DIR, STANDS_DIR},
    space::PlaceState,
    EpochPin,
};

pub(super) fn checkpoint_dir() -> PathBuf {
    PathBuf::from("/checkpoint")
}

pub(super) fn manifest_at(vfs: &SimVfs, dir: &Path) -> Manifest {
    (read_manifest(vfs, dir).expect("a manifest that reads")).expect("a manifest")
}

/// The page files a manifest lists, each with its number and whether the
/// store writes it.
pub(super) fn page_files(manifest: &Manifest) -> Vec<(u32, bool)> {
    (manifest.files.iter())
        .filter(|file| file.kind() == FileKind::Pages)
        .map(|file| (file.number(), file.state() != FileState::Inherited))
        .collect()
}

/// The bytes of every page file under `dir`, by the file's name.
fn page_bytes(vfs: &SimVfs, dir: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let pages = dir.join(PAGES_DIR);
    (vfs.read_dir(&pages).expect("the page files"))
        .into_iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .map(|entry| {
            let file = (vfs.open(&pages.join(&entry.name), OpenMode::Read)).expect("a file");
            let mut bytes = vec![0; file.len().expect("a length") as usize];
            file.read_exact_at(&mut bytes, 0).expect("a read");
            (entry.name, bytes)
        })
        .collect()
}

/// What `store` reads, as `reads` holds it, in a store that does not
/// hold its whole check: the pages by number with their bytes.
pub(super) fn reads_pages(store: &Store, pages: &Expected) -> Result<(), String> {
    reads(store, &expected(pages))
}

/// A store with a write-back that covers its one commit, and what its
/// state says.
pub(super) fn covered_store(vfs: &SimVfs, options: Options) -> (Store, Expected) {
    let store = made(vfs, options);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let mut pages = made_pages();
    pages.remove(&7);
    pages.extend([(2, 1), (5, 1), (new[0], 1)]);
    (store, pages)
}

/// As `covered_store`, with two commits more that no write-back covers
/// and that are durable: the second adopts the pages of a load. Answers
/// the version of the last with it.
pub(super) fn store_with_commits(vfs: &SimVfs, options: Options) -> (Store, Expected, u64) {
    let (store, mut pages) = covered_store(vfs, options);
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (load, adopted) = loaded(&store, 2, 5);
    (store.commit(&group(MADE_AT + 3, &adopted), Some(&load))).expect("a commit");
    drop(load);
    store.sync_log().expect("a sync");
    pages.extend(adopted.iter().map(|adopted| (adopted.page.get(), 5)));
    (store, pages, MADE_AT + 3)
}

/// The one pin of `store`.
pub(super) fn one_pin(store: &Store) -> EpochPin {
    let pins = store.epoch_pins();
    assert_eq!(pins.len(), 1, "{pins:?}");
    pins[0].clone()
}

/// How many names the marker of the pin `id` of the store at `dir` has.
pub(super) fn names(vfs: &SimVfs, dir: &Path, id: u64) -> u64 {
    (vfs.links(&dir.join(PINS_DIR).join(pin_mark_name(id)))).expect("a marker")
}

#[test]
fn the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited() {
    let vfs = sim(61);
    let (store, pages) = covered_store(&vfs, in_order());
    let source_files = page_files(&manifest_at(&vfs, &dir()));
    assert!(source_files.iter().all(|(_, own)| *own));

    let checkpoint = (store.checkpoint(&checkpoint_dir())).expect("a checkpoint");
    // The call made the pin, which has a marker with a name in each of
    // the two directories.
    let pin = one_pin(&store);
    assert_eq!(pin.marker, Some(checkpoint_dir()));
    assert_eq!(names(&vfs, &dir(), pin.id), 2);
    let second_name = checkpoint_dir().join(STANDS_DIR).join(stand_mark_name(1));
    assert_eq!(vfs.links(&second_name).expect("its second name"), 2);
    // Its manifest names the pin, and every page file of the store it
    // is made of under its number, as inherited: it has none of its own,
    // and so no free map.
    let manifest = manifest_at(&vfs, &checkpoint_dir());
    assert_eq!(manifest.stands_on, Some(pin.id));
    assert_eq!(manifest.base.directory, pin.directory);
    assert_eq!(manifest.base.epoch, pin.epoch);
    assert!(manifest.base.free_map.is_empty() && manifest.pins.is_empty());
    let inherited: Vec<(u32, bool)> = (source_files.iter())
        .map(|(number, _)| (*number, false))
        .collect();
    assert_eq!(page_files(&manifest), inherited);
    // It is at the commit that the state covers, and reads the state.
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 1));
    assert_eq!(checkpoint.view().epoch(), pin.epoch);
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    assert!(checkpoint.epoch_pins().is_empty());
    drop(checkpoint);

    // The store goes on: it writes pages of the state again and gives
    // one up, punches what is free, and makes a base. The checkpoint
    // reads what it read, and its pin stands through every look.
    let (made, _) = write_back(&store, MADE_AT + 1, &[1, 2, 3], 2, &[5], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    store.give_back(usize::MAX).expect("holes");
    store.base().expect("a base");
    assert_eq!(one_pin(&store), pin);
    assert!(matches!(
        store.release_pin(pin.id),
        Err(Error::CheckpointsPin { id }) if id == pin.id
    ));
    let checkpoint = open_at(&vfs, &checkpoint_dir()).expect("the checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    drop(store);

    // The checkpoint goes on as a store: a commit, write-backs that write
    // pages again and new ones, holes, a base. Every place it is given
    // lies in a file of its own, which has the first number that is
    // left, and no byte of a file it inherited changes.
    let before = page_bytes(&vfs, &dir());
    let own_number = source_files.len() as u8 + 1;
    (checkpoint.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (made, new) =
        write_back(&checkpoint, MADE_AT + 2, &[2, 3, 4], 2, &[6], 4).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let mut after = pages.clone();
    after.remove(&6);
    after.extend([(2, 4), (3, 4), (4, 4), (new[0], 4), (new[1], 4)]);
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));
    let view = checkpoint.view();
    for number in [2, 3, 4, new[0], new[1]] {
        let place = view.table().place(page(number)).expect("a place");
        assert_eq!(place.file(), own_number, "page {number}");
    }
    drop(view);
    let given = checkpoint.give_back(usize::MAX).expect("holes");
    assert!(given.holes);
    checkpoint.base().expect("a base");
    let (made, _) = write_back(&checkpoint, MADE_AT + 2, &[1, 2], 0, &[], 5).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    after.extend([(1, 5), (2, 5)]);
    checkpoint.give_back(usize::MAX).expect("holes");
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));
    assert_eq!(page_bytes(&vfs, &dir()), before);
    // No place of a file it inherited is free to be given out, and what
    // it left of them is no hole.
    {
        let state = checkpoint.state();
        let space = state.ledger.space();
        let own: Vec<u8> = space.own_files().collect();
        assert_eq!(own, [own_number]);
        assert!(space
            .unpunched(usize::MAX)
            .iter()
            .all(|place| place.file() == own_number));
        let left = (space.places(PlaceState::Free)).filter(|place| place.file() != own_number);
        assert!(left.count() >= 3, "the places of the pages it wrote again");
    }
    drop(checkpoint);

    // An open finds it as it was left: it stands on the pin, its files
    // are what they were, and it holds.
    let checkpoint = open_at(&vfs, &checkpoint_dir()).expect("the checkpoint");
    let manifest = manifest_at(&vfs, &checkpoint_dir());
    assert_eq!(manifest.stands_on, Some(pin.id));
    let mut files = inherited.clone();
    files.push((u32::from(own_number), true));
    assert_eq!(page_files(&manifest), files);
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));
    assert_eq!(page_bytes(&vfs, &dir()), before);

    // A checkpoint of the checkpoint inherits all of them under their
    // numbers, its own among them. It stands on a pin of the checkpoint,
    // and through it on the pin that the checkpoint stands on: it has
    // the markers of both.
    let (made, _) = write_back(&checkpoint, MADE_AT + 2, &[8], 0, &[], 6).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    after.insert(8, 6);
    let nested = PathBuf::from("/nested");
    let inner = (checkpoint.checkpoint(&nested)).expect("a checkpoint of it");
    let second = one_pin(&checkpoint);
    let manifest = manifest_at(&vfs, &nested);
    assert_eq!(manifest.stands_on, Some(second.id));
    let all: Vec<(u32, bool)> = (files.iter()).map(|(number, _)| (*number, false)).collect();
    assert_eq!(page_files(&manifest), all);
    assert_eq!(reads_pages(&inner, &after), Ok(()));
    assert_eq!(names(&vfs, &checkpoint_dir(), second.id), 2);
    assert_eq!(names(&vfs, &dir(), pin.id), 3);
    let behind = nested.join(STANDS_DIR).join(stand_mark_name(2));
    assert_eq!(vfs.links(&behind).expect("the marker behind it"), 3);
    let (made, _) = write_back(&inner, MADE_AT + 2, &[9], 0, &[], 7).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let place = (inner.view().table().place(page(9))).expect("a place");
    assert_eq!(place.file(), own_number + 1);
}

pub(super) fn open_at(vfs: &SimVfs, dir: &Path) -> Result<Store, Error> {
    Store::open(Arc::new(vfs.clone()), dir, in_order())
}

/// A write-back that is in force and not handed over: the newest view is
/// the state before it, and the log is cut up to the commit that its
/// record covers. A checkpoint waits for the hand-over, as a base and the
/// next write-back do, and makes nothing until then.
#[test]
fn a_checkpoint_waits_for_the_hand_over_of_a_write_back_that_is_in_force() {
    let vfs = sim(69);
    // A file of the log is full at its first group: a cut turns the log.
    let options = Options {
        log_file_bytes: 1,
        ..in_order()
    };
    let (store, mut pages) = covered_store(&vfs, options);
    let to = checkpoint_dir();
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    (store.commit(&group(MADE_AT + 3, &[]), None)).expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 3, &[1, 2], 1, &[], 6).expect("a write-back");
    pages.extend([(1, 6), (2, 6), (new[0], 6)]);
    // The log is cut of the files that hold the two groups: a record
    // that is durable covers them, and the newest view does not.
    let begins = |vfs: &SimVfs| manifest_at(vfs, &dir()).base.log.file;
    let before = begins(&vfs);
    store.cut_log().expect("a cut");
    assert!(begins(&vfs) > before);
    assert_eq!(store.view().table().head().covers, version(MADE_AT + 1));
    (store.commit(&group(MADE_AT + 4, &[]), None)).expect("a commit");

    let files = vfs.fingerprint();
    for _ in 0..2 {
        let refused = store.checkpoint(&to).expect_err("it waits");
        let waits = matches!(refused, Error::NotReady { why } if why.contains("hand-over"));
        assert!(waits, "{refused}");
    }
    // Nothing was made: no pin, no marker, no directory.
    assert_eq!(store.epoch_pins(), []);
    assert_eq!(vfs.fingerprint(), files);
    assert_eq!(store.ended(), None);

    drop(made.hand_over().expect("a hand-over"));
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 4));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    assert_eq!(manifest_at(&vfs, &to).base.covers, version(MADE_AT + 3));
    drop(checkpoint);
    let checkpoint = open_at(&vfs, &to).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 4));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
}

#[test]
fn a_checkpoint_is_at_the_last_commit_with_the_groups_that_no_record_covers() {
    let vfs = sim(67);
    let (store, pages) = covered_store(&vfs, in_order());
    let to = checkpoint_dir();

    // Three commits that no write-back covers. The second adopts the
    // pages of a load.
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (load, adopted) = loaded(&store, 2, 5);
    (store.commit(&group(MADE_AT + 3, &adopted), Some(&load))).expect("a commit");
    drop(load);
    (store.commit(&group(MADE_AT + 4, &[]), None)).expect("a commit");
    let mut with_load = pages.clone();
    with_load.extend(adopted.iter().map(|adopted| (adopted.page.get(), 5)));
    let epoch = store.view().epoch();
    assert_eq!(
        store.versions(),
        (version(MADE_AT + 4), version(MADE_AT + 1))
    );

    // The checkpoint is at the last of them. No write-back was made for
    // it: the store is at the epoch it was at, the pin is of that epoch,
    // and the base of the checkpoint covers what the records cover. The
    // log is durable up to the commit the checkpoint is at (P8).
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 4));
    assert_eq!(reads_pages(&checkpoint, &with_load), Ok(()));
    let pin = one_pin(&store);
    assert_eq!((store.view().epoch(), pin.epoch), (epoch, epoch));
    assert_eq!(store.versions().1, version(MADE_AT + 4));
    assert_eq!(manifest_at(&vfs, &to).base.covers, version(MADE_AT + 1));
    drop(checkpoint);
    // An open of it takes the groups as any open does, and finds the
    // pages they adopt in its table.
    for _ in 0..2 {
        let checkpoint = open_at(&vfs, &to).expect("the checkpoint");
        assert_eq!(checkpoint.versions().0, version(MADE_AT + 4));
        assert_eq!(reads_pages(&checkpoint, &with_load), Ok(()));
    }

    // The store goes on. A write-back covers the three commits, writes
    // one of the adopted pages again and gives the other up; holes, a
    // base, a commit more and a write-back that is given free places.
    let (first, second) = (adopted[0].page.get(), adopted[1].page.get());
    let (made, _) =
        write_back(&store, MADE_AT + 4, &[1, 2, first], 1, &[second], 6).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    store.give_back(usize::MAX).expect("holes");
    store.base().expect("a base");
    (store.commit(&group(MADE_AT + 5, &[]), None)).expect("a commit");
    let (made, _) =
        write_back(&store, MADE_AT + 5, &[3, 4, 5, 6], 3, &[], 7).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    store.give_back(usize::MAX).expect("holes");
    assert_eq!(one_pin(&store), pin);
    // The checkpoint reads the state it was made of: the pin holds the
    // places of the pages that the commits above the covered one
    // adopted, as it holds every other place of the state.
    let checkpoint = open_at(&vfs, &to).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 4));
    assert_eq!(reads_pages(&checkpoint, &with_load), Ok(()));

    // The checkpoint goes on as a store from that commit: a commit, a
    // write-back that covers its commits, those it was given among them,
    // a base, and an open.
    (checkpoint.commit(&group(MADE_AT + 5, &[]), None)).expect("a commit");
    let (made, _) = write_back(&checkpoint, MADE_AT + 5, &[2], 0, &[], 8).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let mut after = with_load.clone();
    after.insert(2, 8);
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));
    drop(checkpoint);
    let checkpoint = open_at(&vfs, &to).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 5));
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));
    checkpoint.base().expect("a base");
    drop(checkpoint);
    let checkpoint = open_at(&vfs, &to).expect("the checkpoint");
    assert_eq!(reads_pages(&checkpoint, &after), Ok(()));

    // A checkpoint of that checkpoint, behind a commit of its own that
    // nothing covers, is at that commit.
    (checkpoint.commit(&group(MADE_AT + 6, &[]), None)).expect("a commit");
    let nested = PathBuf::from("/nested");
    let inner = checkpoint.checkpoint(&nested).expect("a checkpoint of it");
    assert_eq!(inner.versions().0, version(MADE_AT + 6));
    assert_eq!(reads_pages(&inner, &after), Ok(()));
    drop((inner, checkpoint));

    // A directory that holds a store takes no checkpoint. The pin that
    // the refused call made has a marker of one name, and the call
    // released it before it answered.
    assert!(matches!(store.checkpoint(&to), Err(Error::Exists)));
    assert_eq!(one_pin(&store), pin);
    let listed = (vfs.read_dir(&dir().join(PINS_DIR))).expect("the markers");
    assert_eq!(listed.len(), 1);

    // A second checkpoint is at the commit that the store is at now, and
    // has a pin and a marker of its own.
    let other = PathBuf::from("/other");
    let second = store.checkpoint(&other).expect("a checkpoint");
    assert_eq!(second.versions().0, version(MADE_AT + 5));
    let pins = store.epoch_pins();
    assert_eq!(pins.len(), 2);
    assert_eq!(pins[0], pin);
    assert_eq!(pins[1].marker, Some(other.clone()));
    assert_ne!(pins[0].directory, pins[1].directory);

    // An open finds both pins with their markers.
    drop((store, second));
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.epoch_pins(), pins);
}

#[test]
fn a_commit_that_is_made_while_a_checkpoint_is_made_is_no_part_of_it() {
    let vfs = sim(69);
    let (store, pages, last) = store_with_commits(&vfs, in_order());
    // Between every two parts of the passes of the checkpoint's pin a
    // commit adopts a page.
    let (committed, adopted) = super::pins::commit_between_parts(&store, last);
    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    super::pins::nothing_between_parts(&store);
    let meanwhile = committed.load(std::sync::atomic::Ordering::Relaxed);
    assert!(meanwhile >= 5, "{meanwhile} commits");
    assert_eq!(store.versions().0, version(last + meanwhile));

    // The checkpoint is at the commit that was the last when the call
    // took the state, and has the pages of that state: none of the
    // commits that were made meanwhile, whole or in part.
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    drop(checkpoint);
    let checkpoint = open_at(&vfs, &checkpoint_dir()).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));

    // The store has them all.
    let mut all = pages.clone();
    all.extend(
        adopted
            .lock()
            .expect("the pages")
            .iter()
            .map(|page| (*page, 9)),
    );
    assert_eq!(reads_pages(&store, &all), Ok(()));
}

#[test]
fn a_checkpoint_that_has_written_no_page_is_made_a_checkpoint_of() {
    let vfs = sim(97);
    let (store, pages) = covered_store(&vfs, in_order());
    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    let files_at = |dir: &Path| page_files(&manifest_at(&vfs, dir));
    // The checkpoint writes none of its page files: each is the store's.
    let linked = files_at(&checkpoint_dir());
    assert!(!linked.is_empty());
    assert!(linked.iter().all(|(_, own)| !own), "{linked:?}");

    // The table of the pin that the second checkpoint stands on lies in
    // a page file that the pin is the first to name: the first file the
    // checkpoint writes, behind all the linked ones.
    let nested = PathBuf::from("/nested");
    let inner = checkpoint.checkpoint(&nested).expect("a checkpoint of it");
    assert_eq!(reads_pages(&inner, &pages), Ok(()));
    drop(inner);
    let own = linked
        .iter()
        .map(|(number, _)| number + 1)
        .max()
        .expect("one");
    let mut with_own = linked.clone();
    with_own.push((own, true));
    assert_eq!(files_at(&checkpoint_dir()), with_own);
    let inherited: Vec<(u32, bool)> = (with_own.iter())
        .map(|(number, _)| (*number, false))
        .collect();
    assert_eq!(files_at(&nested), inherited);
    let pin = one_pin(&checkpoint);
    assert!(!pin.directory.is_empty());
    assert!(
        (pin.directory.iter()).all(|place| u32::from(place.file()) == own),
        "{pin:?}"
    );
    assert_eq!(manifest_at(&vfs, &nested).stands_on, Some(pin.id));

    // It opens again, with the store and the first checkpoint open and
    // with both closed.
    let inner = open_at(&vfs, &nested).expect("the checkpoint of the checkpoint");
    assert_eq!(reads_pages(&inner, &pages), Ok(()));
    drop((inner, checkpoint, store));
    let inner = open_at(&vfs, &nested).expect("the checkpoint of the checkpoint");
    assert_eq!(reads_pages(&inner, &pages), Ok(()));
}

#[test]
fn the_store_of_a_checkpoint_has_a_pool_of_its_own_size() {
    // A pool of one image for a store that stands on a pin, and one with
    // room for every page for a store that stands on none.
    let options = Options {
        pool_bytes: 64 * lignin_format::v2::PAGE_SIZE,
        checkpoint_pool_bytes: lignin_format::v2::PAGE_SIZE,
        ..in_order()
    };
    assert_eq!(Options::default().checkpoint_pool_bytes, 32 << 20);
    assert_eq!(Options::default().pool_bytes, 256 << 20);
    let vfs = sim(89);
    let (store, pages) = covered_store(&vfs, options);
    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    drop(checkpoint);
    let open_with = |dir: &Path| Store::open(Arc::new(vfs.clone()), dir, options).expect("it");
    drop(store);

    // Both read every page of the state twice. The store keeps each
    // image and reads none again; the checkpoint has room for one, and
    // reads each from its file both times.
    let store = open_with(&dir());
    let checkpoint = open_with(&checkpoint_dir());
    for of in [&store, &checkpoint] {
        assert_eq!(reads_pages(of, &pages), Ok(()));
        assert_eq!(reads_pages(of, &pages), Ok(()));
    }
    let (own, shared) = (store.stats(), checkpoint.stats());
    assert_eq!(own.pool.evicted, 0, "{own:?}");
    assert!(own.pool.frames >= pages.len() as u64, "{own:?}");
    assert!(shared.pool.evicted >= pages.len() as u64, "{shared:?}");
    assert!(
        shared.pool.frames <= 1 + shared.pool.overflowed,
        "{shared:?}"
    );
    assert!(shared.brought_in > own.brought_in, "{shared:?} {own:?}");

    // A checkpoint of the checkpoint stands on pins too, and so does a
    // store that is opened with the defaults.
    let nested = PathBuf::from("/nested");
    drop(checkpoint.checkpoint(&nested).expect("a checkpoint of it"));
    let inner = open_with(&nested);
    assert_eq!(reads_pages(&inner, &pages), Ok(()));
    assert_eq!(reads_pages(&inner, &pages), Ok(()));
    assert!(inner.stats().pool.evicted >= pages.len() as u64);
}

#[test]
fn the_sixty_fourth_page_file_is_refused_by_name() {
    // Page files of four places: the store fills 63 of them.
    let options = Options {
        file_places: 4,
        ..in_order()
    };
    let vfs = sim(71);
    let store = made(&vfs, options);
    let mut at = MADE_AT;
    let files = |store: &Store| store.state().ledger.space().own_files().count();
    while files(&store) < 63 {
        let (load, adopted) = loaded(&store, 3, 5);
        at += 1;
        (store.commit(&group(at, &adopted), Some(&load))).expect("a commit");
    }
    let (made, _) = write_back(&store, at, &[], 0, &[], 0).expect("a write-back");
    let view = made.hand_over().expect("a hand-over");
    let checkpoint = (store.checkpoint(&checkpoint_dir())).expect("a checkpoint");
    let manifest = manifest_at(&vfs, &checkpoint_dir());
    let numbers: Vec<u32> = (page_files(&manifest).iter())
        .map(|(number, _)| *number)
        .collect();
    assert_eq!(numbers, (1..=63).collect::<Vec<u32>>());
    assert!(page_files(&manifest).iter().all(|(_, own)| !own));

    // It reads, and takes commits. It has no number left for a page file
    // of its own: the first place it is asked for is refused by name,
    // and nothing is written.
    assert_eq!(checkpoint.view().numbers().count(), view.numbers().count());
    (checkpoint.commit(&group(at + 1, &[]), None)).expect("a commit");
    let mut load = checkpoint.load().expect("a load");
    assert!(matches!(load.place(), Err(Error::NoPlace)));
    drop(load);
    let mut session = checkpoint.write_back().expect("a session");
    assert!(matches!(session.place(), Err(Error::NoPlace)));
    drop(session);
    assert_eq!(checkpoint.ended(), None);
    assert!(Error::NoPlace.to_string().contains("no place is left"));
    let listed = (vfs.read_dir(&checkpoint_dir().join(PAGES_DIR))).expect("the page files");
    assert_eq!(listed.len(), 63);
}

#[test]
fn a_checkpoint_whose_making_fails_is_there_or_is_not_as_the_call_made_again_says() {
    let (mut none, mut there, mut never_opens, mut ended, mut made_all_the_same) = (0, 0, 0, 0, 0);
    let mut waited = 0;
    for op in 1.. {
        let vfs = sim(79);
        let (store, pages) = covered_store(&vfs, in_order());
        let before = vfs.stats();
        vfs.add_rule(FaultRule::new(Fault::Eio).from_op(before.ops + op).times(1));
        let made = store.checkpoint(&checkpoint_dir());
        let fell = vfs.stats().faults > before.faults;
        vfs.clear_rules();
        if !fell {
            // The making had fewer operations: each was met by a fault.
            made.expect("a checkpoint that no fault met");
            break;
        }
        if store.ended().is_some() {
            // A sync of the log, of a page file or of the pin's record
            // was refused: the session has ended before anything was
            // made in the directory. The next open settles the pin: one
            // that stands has a marker of one name, and is released.
            assert!(made.is_err(), "operation {op}");
            drop((made, store));
            let store = open(&vfs, in_order()).expect("the store");
            assert!(store.epoch_pins().is_empty(), "operation {op}");
            assert_eq!(reads_pages(&store, &pages), Ok(()), "operation {op}");
            assert!(vfs.read_dir(&checkpoint_dir()).is_err(), "operation {op}");
            ended += 1;
            continue;
        }
        if let Ok(checkpoint) = made {
            // A fault that the making got over.
            assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
            assert_eq!(one_pin(&store).marker, Some(checkpoint_dir()));
            made_all_the_same += 1;
            continue;
        }
        // An error does not say that there is no store. The call made
        // again does: it makes the checkpoint where there is none, and
        // answers that a store is there where the manifest had its name.
        let again = match store.checkpoint(&checkpoint_dir()) {
            // The record of the pin was not appended: the journal takes
            // records again in the file that a base begins.
            Err(Error::NotReady { .. }) => {
                waited += 1;
                store.base().expect("a base");
                store.checkpoint(&checkpoint_dir())
            }
            other => other,
        };
        match again {
            Ok(checkpoint) => {
                none += 1;
                assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                // The pin of the call that failed is gone: this one's
                // is the only one.
                assert_eq!(names(&vfs, &dir(), one_pin(&store).id), 2);
            }
            Err(Error::Exists) => match open_at(&vfs, &checkpoint_dir()) {
                // The store is there and whole, and its pin stands.
                Ok(checkpoint) => {
                    there += 1;
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                    let manifest = manifest_at(&vfs, &checkpoint_dir());
                    assert_eq!(manifest.stands_on, Some(one_pin(&store).id));
                }
                // The store is there and its marker has no name in it:
                // it never opens, and holds no pin.
                Err(Error::NotHeld { marker: 1, why }) => {
                    never_opens += 1;
                    assert_eq!(why, mark::MISSING, "operation {op}");
                    assert!(store.epoch_pins().is_empty(), "operation {op}");
                }
                Err(other) => panic!("operation {op}: {other}"),
            },
            Err(other) => panic!("operation {op}: {other}"),
        }
    }
    eprintln!(
        "the making of a checkpoint that a fault meets: {none} left no store, {there} left the \
         store and answered an error, {never_opens} left a store that never opens and holds no \
         pin, {ended} ended the session, {made_all_the_same} were made all the same; {waited} of \
         the calls made again waited for a base"
    );
    assert!(none > 5 && there > 0 && never_opens > 0 && ended > 0 && waited > 0);
}

#[test]
fn a_checkpoint_into_a_directory_that_another_has_locked_is_refused_each_time_it_is_asked() {
    let vfs = sim(83);
    let (store, pages) = covered_store(&vfs, in_order());
    // Another holds the lock of the directory, which holds nothing else.
    vfs.create_dir(&checkpoint_dir()).expect("a directory");
    let lock = (vfs.lock(&checkpoint_dir().join(LOCK))).expect("a lock");
    let listed = |vfs: &SimVfs| (vfs.read_dir(&checkpoint_dir()).expect("a directory")).len();
    assert_eq!(listed(&vfs), 1);

    // The call is refused, and made again it is refused again: the
    // answer is neither that a store is there nor a checkpoint. Nothing
    // is made in the directory, the store goes on, and the pin of each
    // call is released before the call answers.
    for _ in 0..2 {
        assert!(matches!(
            store.checkpoint(&checkpoint_dir()),
            Err(Error::Locked)
        ));
        assert_eq!(listed(&vfs), 1);
        assert!(store.epoch_pins().is_empty());
    }
    assert_eq!(store.ended(), None);

    // Once the lock is let go of, the call makes the checkpoint.
    drop(lock);
    let checkpoint = (store.checkpoint(&checkpoint_dir())).expect("a checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    assert_eq!(one_pin(&store).marker, Some(checkpoint_dir()));
}

#[test]
fn a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_a_whole_one_or_no_pin() {
    let (mut none, mut never_opens, mut whole, mut states) = (0, 0, 0, 0);
    for point in 1.. {
        let vfs = sim(73);
        // Two durable commits that no write-back covers, one of which
        // adopts pages: the checkpoint is made at the second.
        let (store, pages, last) = store_with_commits(&vfs, in_order());
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let made = store.checkpoint(&checkpoint_dir());
        let ended = !vfs.is_powered_off();
        drop((made, store));
        for after in crash_states(&vfs) {
            states += 1;
            // The store it is made of is as it was. Its open has looked
            // at the markers: the pin stands exactly where the checkpoint
            // opens.
            let source = open(&after, in_order()).expect("the store");
            assert_eq!(reads_pages(&source, &pages), Ok(()), "after change {point}");
            match open_at(&after, &checkpoint_dir()) {
                Ok(checkpoint) => {
                    whole += 1;
                    // It is at the commit it was made at, and at no
                    // other, with the pages that the commits adopted.
                    assert_eq!(checkpoint.versions().0, version(last), "{point}");
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{point}");
                    let manifest = manifest_at(&after, &checkpoint_dir());
                    let pin = one_pin(&source);
                    assert_eq!(manifest.stands_on, Some(pin.id));
                    assert_eq!(names(&after, &dir(), pin.id), 2);
                }
                Err(Error::NoStore | Error::Unfinished) => {
                    none += 1;
                    assert!(source.epoch_pins().is_empty(), "after change {point}");
                }
                Err(Error::NotHeld { marker: 1, why }) => {
                    never_opens += 1;
                    assert_eq!(why, mark::MISSING, "after change {point}");
                    assert!(source.epoch_pins().is_empty(), "after change {point}");
                }
                Err(other) => panic!("after change {point}: {other}"),
            }
            // No marker is left that no pin has.
            let markers = match after.read_dir(&dir().join(PINS_DIR)) {
                Ok(markers) => markers.len(),
                Err(_) => 0,
            };
            assert_eq!(markers, source.epoch_pins().len(), "after change {point}");
        }
        if ended {
            break;
        }
    }
    eprintln!(
        "the making of a checkpoint: {states} states, of which {none} hold no store there, \
         {never_opens} one that never opens and holds no pin, and {whole} the whole one"
    );
    assert!(none > 10 && never_opens > 0 && whole > 0);
}
