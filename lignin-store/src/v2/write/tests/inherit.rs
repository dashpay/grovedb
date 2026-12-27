//! The store of a checkpoint: it stands on a pin of the store it is made
//! of, and reads that store's page files and never writes them.

use lignin_format::v2::manifest::Manifest;
use lignin_io::EntryKind;

use super::*;
use crate::v2::{files::LOCK, space::PlaceState, EpochPin, View};

fn checkpoint_dir() -> PathBuf {
    PathBuf::from("/checkpoint")
}

fn manifest_at(vfs: &SimVfs, dir: &Path) -> Manifest {
    (read_manifest(vfs, dir).expect("a manifest that reads")).expect("a manifest")
}

/// The page files a manifest lists, each with its number and whether the
/// store writes it.
fn page_files(manifest: &Manifest) -> Vec<(u32, bool)> {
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
fn reads_pages(store: &Store, pages: &Expected) -> Result<(), String> {
    reads(store, &expected(pages))
}

/// A store with a write-back that covers its one commit, the view of
/// that write-back and a pin of it, and what the state says.
fn pinned_store(vfs: &SimVfs, options: Options) -> (Store, View, EpochPin, Expected) {
    let store = made(vfs, options);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    let view = made.hand_over().expect("a hand-over");
    let pin = store.pin_epoch(&view).expect("a pin");
    let mut pages = made_pages();
    pages.remove(&7);
    pages.extend([(2, 1), (5, 1), (new[0], 1)]);
    (store, view, pin, pages)
}

#[test]
fn the_store_of_a_checkpoint_stands_on_its_pin_and_never_writes_what_it_inherited() {
    let vfs = sim(61);
    let (store, view, pin, pages) = pinned_store(&vfs, in_order());
    let source_files = page_files(&manifest_at(&vfs, &dir()));
    assert!(source_files.iter().all(|(_, own)| *own));

    let checkpoint = (store.checkpoint(&view, &pin, &checkpoint_dir())).expect("a checkpoint");
    drop(view);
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
    drop(checkpoint);

    // The store goes on: it writes pages of the state again and gives
    // one up, punches what is free, and makes a base. The checkpoint
    // reads what it read.
    let (made, _) = write_back(&store, MADE_AT + 1, &[1, 2, 3], 2, &[5], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    store.give_back(usize::MAX).expect("holes");
    store.base().expect("a base");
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
    // numbers, its own among them.
    let (made, _) = write_back(&checkpoint, MADE_AT + 2, &[8], 0, &[], 6).expect("a write-back");
    let view = made.hand_over().expect("a hand-over");
    after.insert(8, 6);
    let second = checkpoint.pin_epoch(&view).expect("a pin");
    let nested = PathBuf::from("/nested");
    let inner = (checkpoint.checkpoint(&view, &second, &nested)).expect("a checkpoint of it");
    let manifest = manifest_at(&vfs, &nested);
    assert_eq!(manifest.stands_on, Some(second.id));
    let all: Vec<(u32, bool)> = (files.iter()).map(|(number, _)| (*number, false)).collect();
    assert_eq!(page_files(&manifest), all);
    assert_eq!(reads_pages(&inner, &after), Ok(()));
    let (made, _) = write_back(&inner, MADE_AT + 2, &[9], 0, &[], 7).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let place = (inner.view().table().place(page(9))).expect("a place");
    assert_eq!(place.file(), own_number + 1);
}

fn open_at(vfs: &SimVfs, dir: &Path) -> Result<Store, Error> {
    Store::open(Arc::new(vfs.clone()), dir, in_order())
}

fn not_ready_why<T>(result: Result<T, Error>) -> &'static str {
    match result {
        Err(Error::NotReady { why }) => why,
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("it was made"),
    }
}

#[test]
fn a_checkpoint_is_made_of_a_state_that_its_pin_holds_and_that_the_records_cover_whole() {
    let vfs = sim(67);
    let (store, view, pin, pages) = pinned_store(&vfs, in_order());
    let to = checkpoint_dir();

    // No such pin, and a pin of another state than the view reads.
    let no_pin = EpochPin {
        id: pin.id + 1,
        ..pin.clone()
    };
    assert!(matches!(
        store.checkpoint(&view, &no_pin, &to),
        Err(Error::NoPin { id }) if id == pin.id + 1
    ));
    let (load, adopted) = loaded(&store, 2, 5);
    (store.commit(&group(MADE_AT + 2, &adopted), Some(&load))).expect("a commit");
    drop(load);
    let newest = store.view();
    let why = not_ready_why(store.checkpoint(&newest, &pin, &to));
    assert!(
        why.contains("the pin is not one that this session made"),
        "{why}"
    );

    // A state with a page that only the log brings.
    let logged = store.pin_epoch(&newest).expect("a pin");
    let why = not_ready_why(store.checkpoint(&newest, &logged, &to));
    assert!(why.contains("a write-back has to cover it first"), "{why}");
    store.release_pin(logged.id).expect("a release");
    assert!(
        matches!(vfs.read_dir(&to), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    );

    // Once a write-back covers the commit, the state of its hand-over
    // is one.
    let (made, _) = write_back(&store, MADE_AT + 2, &[], 0, &[], 0).expect("a write-back");
    let covered = made.hand_over().expect("a hand-over");
    let second = store.pin_epoch(&covered).expect("a pin");
    let mut with_load = pages.clone();
    with_load.extend(adopted.iter().map(|adopted| (adopted.page.get(), 5)));
    let other = PathBuf::from("/other");
    let checkpoint = store
        .checkpoint(&covered, &second, &other)
        .expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 2));
    assert_eq!(reads_pages(&checkpoint, &with_load), Ok(()));
    drop(checkpoint);

    // The first pin is of the older state, and its checkpoint is that.
    let checkpoint = store.checkpoint(&view, &pin, &to).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(MADE_AT + 1));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    drop(checkpoint);
    // A directory that holds a store takes no checkpoint.
    assert!(matches!(
        store.checkpoint(&view, &pin, &to),
        Err(Error::Exists)
    ));

    // A pin that an open found keeps the epoch alone: no checkpoint is
    // made of it.
    drop((store, view, newest, covered));
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.epoch_pins().len(), 2);
    let why = not_ready_why(store.checkpoint(&store.view(), &pin, &PathBuf::from("/third")));
    assert!(
        why.contains("the pin is not one that this session made"),
        "{why}"
    );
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
    let pin = store.pin_epoch(&view).expect("a pin");
    let checkpoint = (store.checkpoint(&view, &pin, &checkpoint_dir())).expect("a checkpoint");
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
    let (mut none, mut there, mut made_all_the_same) = (0, 0, 0);
    for op in 1.. {
        let vfs = sim(79);
        let (store, view, pin, pages) = pinned_store(&vfs, in_order());
        let before = vfs.stats();
        vfs.add_rule(FaultRule::new(Fault::Eio).from_op(before.ops + op).times(1));
        let made = store.checkpoint(&view, &pin, &checkpoint_dir());
        let fell = vfs.stats().faults > before.faults;
        vfs.clear_rules();
        // The store it is made of goes on, and its pin stands.
        assert_eq!(store.ended(), None, "operation {op}");
        assert_eq!(store.epoch_pins(), std::slice::from_ref(&pin));
        if !fell {
            // The making had fewer operations: each was met by a fault.
            made.expect("a checkpoint that no fault met");
            break;
        }
        if let Ok(checkpoint) = made {
            // A fault that the making got over.
            assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
            made_all_the_same += 1;
            continue;
        }
        // An error does not say that there is no store. The call made
        // again does: it makes the checkpoint where there is none, and
        // answers that a store is there where the manifest had its name.
        match store.checkpoint(&view, &pin, &checkpoint_dir()) {
            Ok(checkpoint) => {
                none += 1;
                assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
            }
            Err(Error::Exists) => {
                there += 1;
                let checkpoint = (open_at(&vfs, &checkpoint_dir()))
                    .unwrap_or_else(|error| panic!("operation {op}: {error}"));
                assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "operation {op}");
                let manifest = manifest_at(&vfs, &checkpoint_dir());
                assert_eq!(manifest.stands_on, Some(pin.id));
            }
            Err(other) => panic!("operation {op}: {other}"),
        }
    }
    eprintln!(
        "the making of a checkpoint that a fault meets: {none} left no store, {there} left the          store and answered an error, {made_all_the_same} were made all the same"
    );
    assert!(none > 5 && there > 0, "{none} {there}");
}

#[test]
fn a_checkpoint_into_a_directory_that_another_has_locked_is_refused_each_time_it_is_asked() {
    let vfs = sim(83);
    let (store, view, pin, pages) = pinned_store(&vfs, in_order());
    // Another holds the lock of the directory, which holds nothing else.
    vfs.create_dir(&checkpoint_dir()).expect("a directory");
    let lock = (vfs.lock(&checkpoint_dir().join(LOCK))).expect("a lock");
    let listed = |vfs: &SimVfs| (vfs.read_dir(&checkpoint_dir()).expect("a directory")).len();
    assert_eq!(listed(&vfs), 1);

    // The call is refused, and made again it is refused again: the
    // answer is neither that a store is there nor a checkpoint. Nothing
    // is made in the directory, the store goes on and its pin stands.
    for _ in 0..2 {
        assert!(matches!(
            store.checkpoint(&view, &pin, &checkpoint_dir()),
            Err(Error::Locked)
        ));
        assert_eq!(listed(&vfs), 1);
    }
    assert_eq!(store.ended(), None);
    assert_eq!(store.epoch_pins(), std::slice::from_ref(&pin));

    // Once the lock is let go of, the call makes the checkpoint.
    drop(lock);
    let checkpoint = (store.checkpoint(&view, &pin, &checkpoint_dir())).expect("a checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
}

#[test]
fn a_crash_at_any_moment_of_the_making_of_a_checkpoint_leaves_no_store_there_or_the_whole_one() {
    let (mut none, mut whole, mut states) = (0, 0, 0);
    for point in 1.. {
        let vfs = sim(73);
        let (store, view, pin, pages) = pinned_store(&vfs, in_order());
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let made = store.checkpoint(&view, &pin, &checkpoint_dir());
        let ended = !vfs.is_powered_off();
        drop((made, view, store));
        for after in crash_states(&vfs) {
            states += 1;
            // The store it is made of is as it was, and its pin stands.
            let source = open(&after, in_order()).expect("the store");
            assert_eq!(reads_pages(&source, &pages), Ok(()), "after change {point}");
            assert_eq!(source.epoch_pins(), std::slice::from_ref(&pin));
            drop(source);
            match open_at(&after, &checkpoint_dir()) {
                Ok(checkpoint) => {
                    whole += 1;
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{point}");
                    let manifest = manifest_at(&after, &checkpoint_dir());
                    assert_eq!(manifest.stands_on, Some(pin.id));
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
        "the making of a checkpoint: {states} states, of which {none} hold no store there and \
         {whole} the whole one"
    );
    assert!(none > 10 && whole > 0, "{none} {whole}");
}
