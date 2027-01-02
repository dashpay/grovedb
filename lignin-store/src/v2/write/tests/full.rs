//! A file layer that refuses, and a device with no room, in a store that
//! has checkpoints: the store goes on or says that it is to be opened
//! again, no checkpoint is half open, and room comes back by the steps.

use super::{
    inherit::{checkpoint_dir, covered_store, open_at, reads_pages},
    marks::{remove_tree, taken},
    *,
};
use crate::v2::mark::PINS_DIR;

/// Whether a device with no room caused `error`: the file layer's error
/// is among its sources and says so.
pub(super) fn of_a_full_device(error: &Error) -> bool {
    let mut next: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = next {
        let full = (error.downcast_ref::<std::io::Error>())
            .is_some_and(|error| error.kind() == std::io::ErrorKind::StorageFull);
        if full {
            return true;
        }
        next = error.source();
    }
    false
}

fn checkpoint_at(n: u32) -> PathBuf {
    PathBuf::from(format!("/checkpoint-{n}"))
}

/// Removes the directory `dir` with all it holds, as far as the file
/// layer lets it.
fn remove_what_goes(vfs: &SimVfs, dir: &Path) -> std::io::Result<()> {
    for entry in vfs.read_dir(dir)? {
        let path = dir.join(&entry.name);
        match entry.kind {
            lignin_io::EntryKind::Dir => remove_what_goes(vfs, &path)?,
            _ => vfs.remove_file(&path)?,
        }
    }
    vfs.remove_dir(dir)
}

/// Removes the directory `dir`, by someone who does it again where the
/// file layer refused.
fn remove_until_gone(vfs: &SimVfs, dir: &Path) {
    for _ in 0..4 {
        match remove_what_goes(vfs, dir) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {}
        }
    }
    panic!("{} stays", dir.display());
}

/// A look at the markers, behind a base where the journal takes no
/// record before one.
fn look(store: &Store) -> Result<(), Error> {
    match store.give_back(usize::MAX) {
        Err(Error::NotReady { .. }) => {
            store.base()?;
            store.give_back(usize::MAX).map(drop)
        }
        other => other.map(drop),
    }
}

/// How many markers the store at `/db` has.
fn markers(vfs: &SimVfs) -> usize {
    (vfs.read_dir(&dir().join(PINS_DIR))).map_or(0, |entries| entries.len())
}

/// The life of a store that makes two checkpoints, removes the first and
/// goes on, by a caller that goes on as the answers of the store allow.
/// Answered is the handle of the second checkpoint, where it was made.
fn life_with_checkpoints(vfs: &SimVfs, store: &Store) -> Option<Store> {
    let mut told = Told::default();
    drop(store.checkpoint(&checkpoint_at(1)));
    write_back_until_made(store, &mut told, MADE_AT + 1, &[3, 4], 0, &[], 5);
    let second = store.checkpoint(&checkpoint_at(2)).ok();
    remove_until_gone(vfs, &checkpoint_at(1));
    // The store finds the first one gone and releases its pin, and gives
    // back what it has to spare.
    if let Err(Error::NotReady { .. }) = store.give_back_spare() {
        let _ = store.base();
        let _ = store.give_back_spare();
    }
    write_back_until_made(store, &mut told, MADE_AT + 1, &[6], 0, &[], 6);
    second
}

#[test]
fn a_fault_at_any_operation_of_a_life_with_checkpoints_leaves_no_checkpoint_half_open() {
    for fault in [Fault::Eio, Fault::Enospc] {
        let (mut lives, mut ended, mut whole, mut dead) = (0, 0, 0, 0);
        // The lives behind which a marker lay in the store that no pin
        // had: the removal of the file was what the fault met.
        let mut marker_stayed = 0;
        for op in 1.. {
            let vfs = sim(131);
            let (store, before_all) = covered_store(&vfs, in_order());
            let taken_before = taken(&store);
            // What the second checkpoint holds where the write-back
            // before it is in force.
            let mut behind_one = before_all.clone();
            behind_one.extend([(3, 5), (4, 5)]);
            let before = vfs.stats();
            vfs.add_rule(FaultRule::new(fault).from_op(before.ops + op).times(1));
            let second = life_with_checkpoints(&vfs, &store);
            let fell = vfs.stats().faults > before.faults;
            vfs.clear_rules();
            if !fell {
                // The life had fewer operations: every one of them was
                // met by a fault.
                assert!(second.is_some());
                break;
            }
            lives += 1;
            let at = format!("{fault:?} at operation {op}");
            drop(second);

            // The store goes on, or it says that it has ended and opens
            // again.
            let store = match store.ended() {
                None => store,
                Some(_) => {
                    ended += 1;
                    drop(store);
                    open(&vfs, in_order()).unwrap_or_else(|error| panic!("{at}: {error}"))
                }
            };
            look(&store).unwrap_or_else(|error| panic!("{at}: a look: {error}"));

            // No checkpoint is half open: the directory of the second is
            // a store at one of the two states it can be of, with its
            // pin held, or it does not open.
            let second = checkpoint_at(2);
            if vfs.read_dir(&second).is_ok() {
                match open_at(&vfs, &second) {
                    Ok(inner) => {
                        whole += 1;
                        let reads = [&before_all, &behind_one]
                            .iter()
                            .any(|pages| reads_pages(&inner, pages).is_ok());
                        assert!(reads, "{at}: the checkpoint reads neither state");
                        let pins = store.epoch_pins();
                        let held = pins.iter().filter(|pin| pin.marker == Some(second.clone()));
                        assert_eq!(held.count(), 1, "{at}: {pins:?}");
                    }
                    Err(Error::NoStore | Error::Unfinished | Error::NotHeld { .. }) => dead += 1,
                    Err(other) => panic!("{at}: {other}"),
                }
            }

            // Room comes back by the steps: the checkpoints are removed,
            // a look releases their pins, and what they held is free.
            remove_until_gone(&vfs, &second);
            look(&store).unwrap_or_else(|error| panic!("{at}: the last look: {error}"));
            assert!(
                store.epoch_pins().is_empty(),
                "{at}: {:?}",
                store.epoch_pins()
            );
            // A marker that could not be removed is no pin: it lies there
            // until the store is opened again (MR4).
            let store = match markers(&vfs) {
                0 => store,
                _ => {
                    marker_stayed += 1;
                    drop(store);
                    let store = open(&vfs, in_order()).expect("the store");
                    assert!(store.epoch_pins().is_empty(), "{at}");
                    store
                }
            };
            assert_eq!(markers(&vfs), 0, "{at}");
            assert_eq!(taken(&store), taken_before, "{at}");

            // And the store goes on.
            let mut told = Told::default();
            assert!(
                write_back_until_made(&store, &mut told, MADE_AT + 1, &[8], 0, &[], 7),
                "{at}"
            );
        }
        eprintln!(
            "{fault:?} at each operation of a life with checkpoints: {lives} lives, {ended} of \
             them ended the session; the second checkpoint was whole in {whole} and did not open \
             in {dead}; a marker with no pin stayed until the next open in {marker_stayed}"
        );
        assert!(
            lives >= 60 && ended > 0 && whole > 0 && dead > 0,
            "{fault:?}"
        );
    }
}

#[test]
fn where_the_look_is_refused_what_is_free_is_punched_and_the_error_answered() {
    let vfs = sim(71);
    let (store, mut pages) = covered_store(&vfs, in_order());
    drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
    // Three pages are written twice behind the checkpoint: the places of
    // the first writing are free, and the pin holds those before it.
    for salt in [3, 4] {
        let (made, _) =
            write_back(&store, MADE_AT + 1, &[3, 4, 6], 0, &[], salt).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    pages.extend([(3, 4), (4, 4), (6, 4)]);
    let taken_with_the_pin = taken(&store);
    let holes_before = store.stats().holes;

    // The checkpoint goes, and the device has no room for the record of
    // the release.
    remove_tree(&vfs, &checkpoint_dir());
    vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Append).times(1));
    let refused = store
        .give_back(usize::MAX)
        .expect_err("the look is refused");
    vfs.clear_rules();
    assert!(of_a_full_device(&refused), "{refused}");
    assert!(store.ended().is_none());
    // The pin stands, and what was free without its release is punched.
    assert_eq!(store.epoch_pins().len(), 1);
    assert_eq!(taken(&store), taken_with_the_pin);
    assert_eq!(store.stats().holes, holes_before + 3);

    // The journal takes no record before a base has begun another file;
    // behind one the look releases the pin, and what it held goes back.
    assert!(matches!(
        store.give_back(usize::MAX),
        Err(Error::NotReady { .. })
    ));
    store.base().expect("a base");
    let given = store.give_back(usize::MAX).expect("holes");
    assert!(store.epoch_pins().is_empty());
    assert!(given.places > 0 && given.left == 0, "{given:?}");
    assert!(taken(&store) < taken_with_the_pin);
    assert_eq!(reads_pages(&store, &pages), Ok(()));
}

#[test]
fn where_the_look_ends_the_session_nothing_is_punched() {
    let vfs = sim(72);
    let (store, _) = covered_store(&vfs, in_order());
    drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
    // Three pages are written twice behind the checkpoint: the places of
    // the first writing are free.
    for salt in [3, 4] {
        let (made, _) =
            write_back(&store, MADE_AT + 1, &[3, 4, 6], 0, &[], salt).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    let holes_before = store.stats().holes;
    let free = store.state().ledger.unpunched().expect("a count");
    assert!(free >= 3, "{free}");

    // The checkpoint goes, and the sync of the record of the release is
    // refused: whether the record is in force is not known, and the
    // session has ended.
    remove_tree(&vfs, &checkpoint_dir());
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncData).times(1));
    let refused = store
        .give_back(usize::MAX)
        .expect_err("the look is refused");
    vfs.clear_rules();
    assert!(matches!(refused, Error::Unsettled { .. }), "{refused}");
    assert!(store.ended().is_some());
    // Nothing was punched, by that call or by the next, which says that
    // the session has ended.
    assert_eq!(store.stats().holes, holes_before);
    assert!(matches!(
        store.give_back(usize::MAX),
        Err(Error::Ended { .. })
    ));
    assert_eq!(store.stats().holes, holes_before);
    assert_eq!(store.state().ledger.unpunched().expect("a count"), free);
}

#[test]
fn on_a_device_with_no_room_the_steps_bring_room_back() {
    let vfs = sim(73);
    let (store, mut pages) = covered_store(&vfs, in_order());
    let taken_before = taken(&store);
    // A reserve of whoever calls the store, in the store's directory: a
    // file that the store neither names nor touches.
    let reserve = dir().join("RESERVE");
    let file = (vfs.open(&reserve, OpenMode::Write(Create::New))).expect("a file");
    file.write_at(&[0; 64 * 1024], 0).expect("a write");
    file.sync_all().expect("a sync");
    drop(file);
    vfs.sync_dir(&dir()).expect("a sync");

    drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
    // No checkpoint takes it along.
    let of_the_checkpoint = vfs.read_dir(&checkpoint_dir()).expect("the checkpoint");
    assert!(!of_the_checkpoint
        .iter()
        .any(|entry| entry.name == "RESERVE"));
    for salt in [3, 4] {
        let (made, _) =
            write_back(&store, MADE_AT + 1, &[3, 4, 6], 0, &[], salt).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    pages.extend([(3, 4), (4, 4), (6, 4)]);
    assert!(taken(&store) > taken_before);

    // The device is full from here on: nothing that needs room is taken.
    remove_tree(&vfs, &checkpoint_dir());
    vfs.set_capacity(Some(vfs.used_bytes()));
    let holes_before = store.stats().holes;
    let refused =
        write_back(&store, MADE_AT + 1, &[8], 0, &[], 9).expect_err("a write-back with no room");
    assert!(of_a_full_device(&refused), "{refused}");
    assert!(store.ended().is_none());

    // The first step gives back what needs no room: the look has none
    // for the word in the marker, and what is free is punched all the
    // same.
    let refused = store
        .give_back(usize::MAX)
        .expect_err("a look with no room");
    assert!(of_a_full_device(&refused), "{refused}");
    assert!(store.ended().is_none());
    assert_eq!(store.epoch_pins().len(), 1);
    assert!(store.stats().holes > holes_before);
    assert_eq!(vfs.links(&reserve).expect("the reserve"), 1);

    // The caller lets its reserve go, and the look is made again: the
    // pin is released, and what it held is free and given back.
    vfs.remove_file(&reserve).expect("the reserve goes");
    look(&store).expect("a look with room");
    assert!(store.epoch_pins().is_empty());
    assert_eq!(markers(&vfs), 0);
    assert_eq!(taken(&store), taken_before);
    assert_eq!(reads_pages(&store, &pages), Ok(()));

    // The store goes on in the room that the reserve gave, and opens
    // with a reserve in its directory.
    let (made, _) = write_back(&store, MADE_AT + 1, &[8], 0, &[], 9).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    pages.insert(8, 9);
    drop(store);
    let file = (vfs.open(&reserve, OpenMode::Write(Create::New))).expect("a file");
    drop(file);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(reads_pages(&store, &pages), Ok(()));
    assert_eq!(vfs.links(&reserve).expect("the reserve"), 1);
}
