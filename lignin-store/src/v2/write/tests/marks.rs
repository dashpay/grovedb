//! The markers of the pins that checkpoints stand on: what the store of a
//! checkpoint asks of them when it is opened, and when the store that
//! holds the pins looks at them and releases a pin.

use lignin_io::EntryKind;

use super::{
    inherit::{
        checkpoint_dir, covered_store, manifest_at, names, one_pin, open_at, reads_pages,
        store_with_commits,
    },
    *,
};
use crate::v2::{
    mark::{
        pin_mark_name, pin_stand_name, stand_mark_name, Mark, MARK_LOCKED, MISSING, NO_MARKER,
        ONE_MORE, OTHER_PIN, OTHER_PINS_BEHIND, PINS_DIR, SAYS_RELEASED, STANDS_DIR,
    },
    space::PlaceState,
};

/// Removes the directory `dir` with all it holds, as whoever removes a
/// checkpoint does: the names of its files, and then its own.
pub(super) fn remove_tree(vfs: &SimVfs, dir: &Path) {
    for entry in vfs.read_dir(dir).expect("a directory") {
        let path = dir.join(&entry.name);
        match entry.kind {
            EntryKind::Dir => remove_tree(vfs, &path),
            _ => vfs.remove_file(&path).expect("a file is removed"),
        }
    }
    vfs.remove_dir(dir).expect("the directory is removed");
}

/// Makes at `to` a copy of the directory `from` that keeps the links: a
/// name more for each of its files.
fn link_tree(vfs: &SimVfs, from: &Path, to: &Path) {
    vfs.create_dir(to).expect("a directory");
    for entry in vfs.read_dir(from).expect("a directory") {
        let (from, to) = (from.join(&entry.name), to.join(&entry.name));
        match entry.kind {
            EntryKind::Dir => link_tree(vfs, &from, &to),
            _ => vfs.hard_link(&from, &to).expect("a name"),
        }
    }
}

/// Makes at `to` a copy of the bytes of the directory `from`.
pub(super) fn copy_tree(vfs: &SimVfs, from: &Path, to: &Path) {
    vfs.create_dir(to).expect("a directory");
    for entry in vfs.read_dir(from).expect("a directory") {
        let (from, to) = (from.join(&entry.name), to.join(&entry.name));
        match entry.kind {
            EntryKind::Dir => copy_tree(vfs, &from, &to),
            _ => {
                let bytes = bytes_at(vfs, &from);
                let file = (vfs.open(&to, OpenMode::Write(Create::New))).expect("a file");
                file.write_at(&bytes, 0).expect("its bytes");
            }
        }
    }
}

fn stand(dir: &Path, n: usize) -> PathBuf {
    dir.join(STANDS_DIR).join(stand_mark_name(n))
}

fn not_held(result: Result<Store, Error>) -> (usize, &'static str) {
    match result {
        Err(Error::NotHeld { marker, why }) => (marker, why),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("it opened"),
    }
}

/// The bytes of the file at `path`.
pub(super) fn bytes_at(vfs: &SimVfs, path: &Path) -> Vec<u8> {
    let file = vfs.open(path, OpenMode::Read).expect("a file");
    let mut bytes = vec![0; file.len().expect("a length") as usize];
    file.read_exact_at(&mut bytes, 0).expect("a read");
    bytes
}

/// Changes the files at `one` and `other` for one another.
fn change(vfs: &SimVfs, one: &Path, other: &Path) {
    let aside = one.with_extension("aside");
    vfs.rename(one, &aside).expect("a rename");
    vfs.rename(other, one).expect("a rename");
    vfs.rename(&aside, other).expect("a rename");
}

/// How many places of the store are taken.
pub(super) fn taken(store: &Store) -> usize {
    store
        .state()
        .ledger
        .space()
        .places(PlaceState::Taken)
        .count()
}

#[test]
fn the_store_of_a_checkpoint_opens_only_where_its_marker_holds_its_pin() {
    // Two checkpoints of one store, each with a pin and a marker.
    let made = || {
        let vfs = sim(91);
        let (store, pages) = covered_store(&vfs, in_order());
        drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
        drop(store.checkpoint(Path::new("/other")).expect("a second one"));
        (vfs, store, pages)
    };
    let (vfs, store, pages) = made();
    let pins = store.epoch_pins();
    assert_eq!(pins.len(), 2);
    let first = stand(&checkpoint_dir(), 1);
    let said = bytes_at(&vfs, &first);
    assert_eq!(said[0], b'H');
    let text = String::from_utf8_lossy(&said).into_owned();
    assert!(text.contains(&format!("\npin {}\nthrough\nfor /checkpoint\n", pins[0].id)));
    // As it is made, it opens, and opens again.
    for _ in 0..2 {
        let checkpoint = open_at(&vfs, &checkpoint_dir()).expect("the checkpoint");
        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    }

    // The marker of another pin: the first names the manifest's.
    change(&vfs, &first, &stand(Path::new("/other"), 1));
    assert_eq!(not_held(open_at(&vfs, &checkpoint_dir())), (1, OTHER_PIN));
    assert_eq!(not_held(open_at(&vfs, Path::new("/other"))), (1, OTHER_PIN));
    change(&vfs, &first, &stand(Path::new("/other"), 1));
    drop(open_at(&vfs, &checkpoint_dir()).expect("the checkpoint"));

    // A marker more than the first says there are.
    let more = stand(&checkpoint_dir(), 2);
    (vfs.hard_link(&stand(Path::new("/other"), 1), &more)).expect("a name");
    assert_eq!(not_held(open_at(&vfs, &checkpoint_dir())), (2, ONE_MORE));
    vfs.remove_file(&more).expect("it is removed");
    drop(open_at(&vfs, &checkpoint_dir()).expect("the checkpoint"));

    // A file that is no marker: one of no bytes, one that is cut, and one
    // with another byte in front.
    for how in [0usize, 1, 2] {
        let (vfs, _store, _) = made();
        let file = (vfs.open(&first, OpenMode::Write(Create::Never))).expect("the marker");
        match how {
            0 => file.set_len(0).expect("it is cut to nothing"),
            1 => file.set_len(said.len() as u64 - 1).expect("it is cut"),
            _ => file.write_at(b"X", 0).expect("a byte"),
        }
        drop(file);
        assert_eq!(
            not_held(open_at(&vfs, &checkpoint_dir())),
            (1, NO_MARKER),
            "{how}"
        );
    }

    // One that another holds alone, as a making and a release do: the
    // open is not ready, and is taken once the guard is let go of.
    let (vfs, _store, _) = made();
    let alone = vfs.lock_existing(&first).expect("the guard, alone");
    assert!(matches!(
        open_at(&vfs, &checkpoint_dir()),
        Err(Error::NotReady { why }) if why == MARK_LOCKED
    ));
    drop(alone);
    drop(open_at(&vfs, &checkpoint_dir()).expect("the checkpoint"));

    // One that says that the pin is released.
    let (vfs, store, _) = made();
    let file = (vfs.open(&first, OpenMode::Write(Create::Never))).expect("the marker");
    file.write_at(b"R", 0).expect("the word");
    drop(file);
    assert_eq!(
        not_held(open_at(&vfs, &checkpoint_dir())),
        (1, SAYS_RELEASED)
    );
    // The store that holds the pin reads what its markers say when it
    // is opened, and releases a pin whose marker says released whatever
    // names the marker has: a crash can bring a directory back behind a
    // release, and this is what it brings back.
    store.give_back(0).expect("a look");
    assert_eq!(store.epoch_pins().len(), 2);
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    let left = store.epoch_pins();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].marker, Some(PathBuf::from("/other")));

    // One that is not there. Nothing of a refused directory was changed.
    let (vfs, store, pages) = made();
    vfs.remove_file(&first).expect("the name goes");
    let before = vfs.fingerprint();
    assert_eq!(not_held(open_at(&vfs, &checkpoint_dir())), (1, MISSING));
    assert_eq!(vfs.fingerprint(), before);
    assert!(Error::NotHeld {
        marker: 1,
        why: MISSING
    }
    .to_string()
    .contains("marker 1 of the pins it stands on does not hold its pin: it is not there"));
    // The other checkpoint is untouched by all of it.
    let other = open_at(&vfs, Path::new("/other")).expect("the other checkpoint");
    assert_eq!(reads_pages(&other, &pages), Ok(()));
    drop(store);
}

#[test]
fn a_checkpoint_of_a_checkpoint_holds_every_marker_that_its_first_one_names() {
    // A store, a checkpoint of it that has written pages of its own, and
    // a checkpoint of that.
    let nested = PathBuf::from("/nested");
    // With `other_ids` the checkpoint has made and released a pin before:
    // its pin then has another id than the pin of the store behind it.
    let made_with = |other_ids: bool| {
        let vfs = sim(93);
        let (store, mut pages) = covered_store(&vfs, in_order());
        let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        (checkpoint.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        let (made, _) =
            write_back(&checkpoint, MADE_AT + 2, &[3], 0, &[], 4).expect("a write-back");
        let view = made.hand_over().expect("a hand-over");
        pages.insert(3, 4);
        if other_ids {
            let pin = checkpoint.pin_epoch(&view).expect("a pin");
            checkpoint.release_pin(pin.id).expect("a release");
        }
        drop(view);
        drop(checkpoint.checkpoint(&nested).expect("a checkpoint of it"));
        (vfs, store, checkpoint, pages)
    };
    let made = || made_with(false);
    let (vfs, store, checkpoint, pages) = made();
    let outer = one_pin(&store);
    let inner = one_pin(&checkpoint);
    assert_eq!(manifest_at(&vfs, &nested).stands_on, Some(inner.id));
    // Its first marker is that of the pin it was made on, and names the
    // pin behind it; the second is that one's.
    let first = String::from_utf8_lossy(&bytes_at(&vfs, &stand(&nested, 1))).into_owned();
    assert!(
        first.contains(&format!(
            "\npin {}\nthrough {}\nfor /nested\n",
            inner.id, outer.id
        )),
        "{first}"
    );
    assert_eq!(
        bytes_at(&vfs, &stand(&nested, 2)),
        bytes_at(&vfs, &stand(&checkpoint_dir(), 1))
    );
    assert_eq!(names(&vfs, &dir(), outer.id), 3);
    assert_eq!(names(&vfs, &checkpoint_dir(), inner.id), 2);
    let opened = open_at(&vfs, &nested).expect("the checkpoint of the checkpoint");
    assert_eq!(reads_pages(&opened, &pages), Ok(()));
    drop(opened);

    // That many are there: the second is missing.
    vfs.remove_file(&stand(&nested, 2)).expect("the name goes");
    assert_eq!(not_held(open_at(&vfs, &nested)), (2, MISSING));

    // The two are changed for one another. Each store numbers its own
    // pins, so the two pins may have one id: then the marker in the first
    // place names the manifest's pin, and what gives it away is that it
    // names no pin behind it while a second marker is there.
    let mut found = BTreeSet::new();
    for other_ids in [false, true] {
        let (vfs, store, checkpoint, _) = made_with(other_ids);
        let same_id = one_pin(&store).id == one_pin(&checkpoint).id;
        change(&vfs, &stand(&nested, 1), &stand(&nested, 2));
        let refused = not_held(open_at(&vfs, &nested));
        let expected = if same_id {
            (2, ONE_MORE)
        } else {
            (1, OTHER_PIN)
        };
        assert_eq!(refused, expected, "{other_ids}");
        found.insert(same_id);
    }
    assert_eq!(found.len(), 2, "pins of one id, and pins of two");

    // The second says that its pin is released.
    let (vfs, ..) = made();
    let file = (vfs.open(&stand(&nested, 2), OpenMode::Write(Create::Never))).expect("it");
    file.write_at(b"R", 0).expect("the word");
    drop(file);
    assert_eq!(not_held(open_at(&vfs, &nested)), (2, SAYS_RELEASED));

    // The second is the marker of another pin of the store behind: of a
    // second checkpoint of it.
    let (vfs, store, checkpoint, _) = made();
    drop(store.checkpoint(Path::new("/other")).expect("a second one"));
    vfs.remove_file(&stand(&nested, 2)).expect("the name goes");
    (vfs.hard_link(&stand(Path::new("/other"), 1), &stand(&nested, 2))).expect("a name");
    assert_eq!(not_held(open_at(&vfs, &nested)), (2, OTHER_PIN));

    // The second names the right pin, and a pin behind it that the first
    // does not say it has.
    vfs.remove_file(&stand(&nested, 2)).expect("the name goes");
    let forged = Mark {
        held: true,
        pin: outer.id,
        through: vec![7],
        target: checkpoint_dir(),
    };
    let file = (vfs.open(&stand(&nested, 2), OpenMode::Write(Create::New))).expect("a file");
    file.write_at(&forged.encode(), 0).expect("its bytes");
    drop(file);
    assert_eq!(not_held(open_at(&vfs, &nested)), (2, OTHER_PINS_BEHIND));
    drop((store, checkpoint));
}

#[test]
fn a_pin_is_released_at_the_next_look_once_its_checkpoint_is_gone() {
    // Each of the four moments at which a store looks.
    for moment in ["a making", "a hand-over", "space given back", "an open"] {
        let vfs = sim(95);
        let (store, pages) = covered_store(&vfs, in_order());
        let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        let pin = one_pin(&store);
        let held = taken(&store);
        // The store goes on and replaces pages of the state: the pin
        // keeps the places of the images it holds.
        (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        let (made, _) =
            write_back(&store, MADE_AT + 2, &[1, 2, 3], 0, &[], 6).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        assert_eq!(one_pin(&store), pin, "{moment}");
        let with_pin = taken(&store);
        assert!(with_pin > held, "{moment}");

        // The directory is removed under the open checkpoint: its
        // handles read on, and its guard keeps the pin through a look.
        remove_tree(&vfs, &checkpoint_dir());
        assert_eq!(names(&vfs, &dir(), pin.id), 1);
        store.give_back(0).expect("a look");
        assert_eq!(one_pin(&store), pin, "{moment}");
        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{moment}");
        drop(checkpoint);
        assert_eq!(taken(&store), with_pin, "{moment}");

        // Nobody says that it is gone. The next look finds it out.
        let store = match moment {
            "a making" => {
                drop(store.checkpoint(Path::new("/next")).expect("the next one"));
                let next = one_pin(&store);
                assert_eq!(next.marker, Some(PathBuf::from("/next")));
                assert_ne!(next.id, pin.id);
                store
            }
            "a hand-over" => {
                let (made, _) =
                    write_back(&store, MADE_AT + 2, &[4], 0, &[], 7).expect("a write-back");
                // The record of the write-back releases nothing: the
                // hand-over's look does.
                assert_eq!(one_pin(&store), pin);
                drop(made.hand_over().expect("a hand-over"));
                assert!(store.epoch_pins().is_empty());
                store
            }
            "space given back" => {
                let given = store.give_back(usize::MAX).expect("holes");
                assert!(store.epoch_pins().is_empty());
                // What the pin alone held is among what was punched.
                assert!(given.places >= 3, "{given:?}");
                store
            }
            _ => {
                drop(store);
                let store = open(&vfs, in_order()).expect("the store");
                assert!(store.epoch_pins().is_empty());
                store
            }
        };
        // What the pin alone held is free, and its marker is gone.
        if moment != "a making" {
            assert!(taken(&store) < with_pin, "{moment}");
            let markers = (vfs.read_dir(&dir().join(PINS_DIR))).expect("the markers");
            assert!(markers.is_empty(), "{moment}");
        }
        assert!(
            matches!(store.release_pin(pin.id), Err(Error::NoPin { id }) if id == pin.id),
            "{moment}"
        );
        // And the release is durable: an open finds no such pin.
        drop(store);
        let store = open(&vfs, in_order()).expect("the store");
        assert!(store.epoch_pins().iter().all(|left| left.id != pin.id));
    }
}

#[test]
fn a_hundred_checkpoints_made_and_removed_with_no_write_back_between_leave_what_the_kept_ones_need()
{
    let vfs = sim(97);
    let (store, pages) = covered_store(&vfs, in_order());
    // The newest three are kept, as a node keeps them.
    let name = |round: usize| PathBuf::from(format!("/checkpoint-{round}"));
    let mut most_taken = 0;
    let mut after_three = None;
    for round in 0..100 {
        drop(store.checkpoint(&name(round)).expect("a checkpoint"));
        if round >= 3 {
            remove_tree(&vfs, &name(round - 3));
        }
        // No write-back, no hand-over and no space given back: the next
        // making is the only look there is.
        let pins = store.epoch_pins();
        assert!(pins.len() <= 4, "round {round}: {}", pins.len());
        most_taken = most_taken.max(taken(&store));
        if round == 3 {
            after_three = Some(taken(&store));
        }
    }
    // Never more pins than the three that are kept and the one whose
    // directory was removed behind the last making; and the places that
    // are taken stay at what those need, round after round.
    assert_eq!(most_taken, after_three.expect("four rounds"));
    let pins = store.epoch_pins();
    let kept: Vec<Option<PathBuf>> = (97..100).map(|round| Some(name(round))).collect();
    let standing: Vec<Option<PathBuf>> = (pins.iter().rev().take(3).rev())
        .map(|pin| pin.marker.clone())
        .collect();
    assert_eq!(standing, kept);
    // One look more, and what is left is the three.
    store.give_back(0).expect("a look");
    let pins = store.epoch_pins();
    assert_eq!(pins.len(), 3);
    let markers = (vfs.read_dir(&dir().join(PINS_DIR))).expect("the markers");
    assert_eq!(markers.len(), 3);
    for round in 97..100 {
        let checkpoint = open_at(&vfs, &name(round)).expect("a kept checkpoint");
        assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "round {round}");
    }
    // An open finds the same three.
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.epoch_pins(), pins);
}

#[test]
fn a_pin_whose_marker_lost_its_name_in_the_store_is_shown_and_released_by_nothing() {
    let vfs = sim(99);
    let (store, pages) = covered_store(&vfs, in_order());
    drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
    let pin = one_pin(&store);
    assert_eq!(pin.marker, Some(checkpoint_dir()));
    // Someone removes the store's name of the marker by hand.
    (vfs.remove_file(&dir().join(PINS_DIR).join(pin_mark_name(pin.id)))).expect("it goes");
    // The checkpoint holds the other name and opens as before.
    let checkpoint = open_at(&vfs, &checkpoint_dir()).expect("the checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    drop(checkpoint);
    // The next look finds the pin without a marker: it stands, and the
    // list of the pins shows it as one that has none.
    store.give_back(0).expect("a look");
    let shown = one_pin(&store);
    assert_eq!((shown.id, shown.marker.clone()), (pin.id, None));
    // No look releases it, whatever becomes of the checkpoint, in this
    // session or behind an open.
    remove_tree(&vfs, &checkpoint_dir());
    store.give_back(0).expect("a look");
    assert_eq!(one_pin(&store), shown);
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(one_pin(&store), shown);
    // It is a pin with no marker: the call releases it.
    store.release_pin(pin.id).expect("a release");
    assert!(store.epoch_pins().is_empty());
}

#[test]
fn a_store_that_is_no_longer_at_its_path_makes_no_checkpoint() {
    let vfs = sim(101);
    let (store, pages) = covered_store(&vfs, in_order());
    let checkpoint = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    let pin = one_pin(&store);

    // The directory of the checkpoint is removed under it. It reads on,
    // and it makes no checkpoint of itself: its files have no names that
    // could be linked.
    remove_tree(&vfs, &checkpoint_dir());
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    let nested = PathBuf::from("/nested");
    assert!(matches!(checkpoint.checkpoint(&nested), Err(Error::Moved)));
    assert!(vfs.read_dir(&nested).is_err());
    assert!(checkpoint.epoch_pins().is_empty());
    assert_eq!(checkpoint.ended(), None);
    assert!(Error::Moved.to_string().contains("no longer at its path"));
    // Another directory under its name does not change that.
    vfs.create_dir(&checkpoint_dir()).expect("a directory");
    assert!(matches!(checkpoint.checkpoint(&nested), Err(Error::Moved)));
    drop(checkpoint);
    vfs.remove_dir(&checkpoint_dir()).expect("it goes");

    // A store whose directory was renamed is refused too, and takes a
    // checkpoint again once it is back at its path.
    let aside = PathBuf::from("/aside");
    vfs.rename(&dir(), &aside).expect("a rename");
    assert!(matches!(
        store.checkpoint(&checkpoint_dir()),
        Err(Error::Moved)
    ));
    assert_eq!(one_pin(&store), pin);
    vfs.rename(&aside, &dir()).expect("a rename");
    let again = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
    assert_eq!(reads_pages(&again, &pages), Ok(()));
    // The look before that making released the pin of the one that is
    // gone.
    let left = one_pin(&store);
    assert_ne!(left.id, pin.id);
}

#[test]
fn a_copy_of_a_checkpoint_opens_and_a_copy_with_its_links_kept_holds_the_pin() {
    let vfs = sim(103);
    let (store, pages) = covered_store(&vfs, in_order());
    drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
    let pin = one_pin(&store);

    // A copy that keeps the links: more names of the same files.
    let linked = PathBuf::from("/linked");
    link_tree(&vfs, &checkpoint_dir(), &linked);
    assert_eq!(names(&vfs, &dir(), pin.id), 3);
    // The checkpoint it was copied from goes, and the pin stands for the
    // copy, which opens.
    remove_tree(&vfs, &checkpoint_dir());
    store.give_back(0).expect("a look");
    assert_eq!(one_pin(&store), pin);
    let copy = open_at(&vfs, &linked).expect("the copy");
    assert_eq!(reads_pages(&copy, &pages), Ok(()));
    drop(copy);

    // A copy of the bytes: files of its own, and a marker of its own
    // with one name, which says held. It opens: nobody else writes its
    // files.
    let copied = PathBuf::from("/copied");
    copy_tree(&vfs, &linked, &copied);
    assert_eq!(names(&vfs, &dir(), pin.id), 2);
    remove_tree(&vfs, &linked);
    store.give_back(usize::MAX).expect("a look, and holes");
    assert!(store.epoch_pins().is_empty());
    // The store goes on and writes the places that the pin held.
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (made, _) =
        write_back(&store, MADE_AT + 2, &[1, 2, 3, 4], 3, &[], 8).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let copy = open_at(&vfs, &copied).expect("the copy of the bytes");
    assert_eq!(reads_pages(&copy, &pages), Ok(()));
}

#[test]
fn a_crash_at_any_moment_of_a_release_leaves_the_pin_or_what_it_held_free() {
    let (mut stands, mut released, mut half_removed, mut states) = (0, 0, 0, 0);
    for point in 1.. {
        let vfs = sim(105);
        let (store, pages) = covered_store(&vfs, in_order());
        drop(store.checkpoint(&checkpoint_dir()).expect("a checkpoint"));
        let pin = one_pin(&store);
        (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
        let (made, _) = write_back(&store, MADE_AT + 2, &[1, 2], 0, &[], 6).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        let mut after_pages = pages.clone();
        after_pages.extend([(1, 6), (2, 6)]);
        vfs.sync_dir(Path::new("/"))
            .expect("the checkpoint's name is durable");
        // The checkpoint is removed, and the removal is as durable as a
        // crash leaves it: the look that follows is cut at every change.
        remove_tree(&vfs, &checkpoint_dir());
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let looked = store.give_back(0);
        let ended = !vfs.is_powered_off();
        drop((looked, store));
        for after in crash_states(&vfs) {
            states += 1;
            // Whatever the crash kept of the removal and of the release:
            // the store opens and reads its newest state.
            let source = open(&after, in_order()).expect("the store");
            assert_eq!(reads_pages(&source, &after_pages), Ok(()), "{point}");
            let pins = source.epoch_pins();
            let second_name = after.links(&stand(&checkpoint_dir(), 1)).is_ok();
            match open_at(&after, &checkpoint_dir()) {
                // The crash brought the directory back whole, with a
                // marker that says held: the pin stands, and it reads
                // the state.
                Ok(checkpoint) => {
                    stands += 1;
                    assert_eq!(pins.len(), 1, "after change {point}");
                    assert_eq!(pins[0].id, pin.id);
                    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()), "{point}");
                }
                // It does not open, and the pin is released, at the
                // latest by the open of the store: no directory, one
                // without its marker, or one whose marker says released.
                Err(_) if pins.is_empty() => released += 1,
                // It does not open, and its marker is there and says
                // held: what a removal left that was half made. The pin
                // stands until that directory is removed again.
                Err(_) => {
                    half_removed += 1;
                    assert!(second_name, "after change {point}: {pins:?}");
                    assert_eq!(pins[0].id, pin.id);
                    remove_tree(&after, &checkpoint_dir());
                    source.give_back(0).expect("a look");
                    assert!(source.epoch_pins().is_empty(), "after change {point}");
                }
            }
        }
        if ended {
            break;
        }
    }
    eprintln!(
        "the release of a pin whose checkpoint is gone: {states} states, in {stands} the \
         checkpoint is back and its pin stands, in {released} it does not open and the pin is \
         released, in {half_removed} it does not open and holds the pin until it is removed"
    );
    assert!(
        stands > 0 && released > 10,
        "{stands} {released} {half_removed}"
    );
}

/// Opens what is at `/nested`, a checkpoint of the checkpoint `first`:
/// the whole one, which reads `pages` and stands on a pin of `first`, or
/// a directory that does not open, and then `first` holds no pin.
fn what_is_at_nested(vfs: &SimVfs, first: &Store, pages: &Expected, at: &str) -> Option<Store> {
    let nested = Path::new("/nested");
    match open_at(vfs, nested) {
        Ok(inner) => {
            assert_eq!(reads_pages(&inner, pages), Ok(()), "{at}");
            let pin = one_pin(first);
            assert_eq!(pin.marker, Some(nested.to_path_buf()), "{at}");
            assert_eq!(manifest_at(vfs, nested).stands_on, Some(pin.id), "{at}");
            Some(inner)
        }
        Err(Error::NoStore | Error::Unfinished) => {
            assert!(first.epoch_pins().is_empty(), "{at}");
            None
        }
        Err(Error::NotHeld { marker: 1, why }) => {
            assert_eq!(why, MISSING, "{at}");
            assert!(first.epoch_pins().is_empty(), "{at}");
            None
        }
        Err(other) => panic!("{at}: {other}"),
    }
}

/// The directories of names that makings left among the markers of the
/// store at `dir`.
fn names_left(vfs: &SimVfs, dir: &Path) -> usize {
    match vfs.read_dir(&dir.join(PINS_DIR)) {
        Ok(entries) => (entries.iter())
            .filter(|entry| entry.kind == EntryKind::Dir)
            .count(),
        Err(_) => 0,
    }
}

#[test]
fn a_crash_at_any_moment_of_the_making_of_a_checkpoint_of_a_checkpoint_leaves_no_pin_to_what_does_not_open(
) {
    let nested = PathBuf::from("/nested");
    let (mut dead, mut whole, mut states) = (0, 0, 0);
    for point in 1.. {
        let vfs = sim(113);
        let (store, pages) = covered_store(&vfs, in_order());
        let first = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        let outer = one_pin(&store);
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let made = first.checkpoint(&nested);
        let ended = !vfs.is_powered_off();
        drop((made, first, store));
        // Each state twice: the first checkpoint is opened and then
        // removed, or removed as the crash left it.
        for (a, b) in crash_states(&vfs).into_iter().zip(crash_states(&vfs)) {
            states += 1;
            let at = format!("after change {point}");
            let root = open(&a, in_order()).expect("the store");
            assert_eq!(one_pin(&root), outer, "{at}");
            let first = open_at(&a, &checkpoint_dir()).expect("the first checkpoint");
            assert_eq!(reads_pages(&first, &pages), Ok(()), "{at}");
            let inner = what_is_at_nested(&a, &first, &pages, &at);
            let opens = inner.is_some();
            // The open of the first checkpoint removed what a making
            // left of names. The marker of the store's pin has its name
            // there, one in the first checkpoint, and one in the second
            // only where that opens.
            assert_eq!(names_left(&a, &checkpoint_dir()), 0, "{at}");
            assert_eq!(names(&a, &dir(), outer.id), 2 + u64::from(opens), "{at}");
            drop((inner, first));
            // The first checkpoint is removed. The second holds the
            // store's pin where it opens, and nothing holds it where it
            // does not.
            remove_tree(&a, &checkpoint_dir());
            root.give_back(0).expect("a look");
            match opens {
                true => {
                    whole += 1;
                    assert_eq!(one_pin(&root), outer, "{at}");
                    let inner = open_at(&a, &nested).expect("the second checkpoint");
                    assert_eq!(reads_pages(&inner, &pages), Ok(()), "{at}");
                }
                false => {
                    dead += 1;
                    assert!(root.epoch_pins().is_empty(), "{at}");
                }
            }

            // The same state, with the first checkpoint removed before
            // anything opened it.
            let root = open(&b, in_order()).expect("the store");
            remove_tree(&b, &checkpoint_dir());
            root.give_back(0).expect("a look");
            match open_at(&b, &nested) {
                Ok(inner) => {
                    assert!(opens, "{at}");
                    assert_eq!(reads_pages(&inner, &pages), Ok(()), "{at}");
                    assert_eq!(one_pin(&root), outer, "{at}");
                }
                Err(Error::NoStore | Error::Unfinished) => {
                    assert!(!opens && root.epoch_pins().is_empty(), "{at}");
                }
                Err(Error::NotHeld { marker: 1, why }) => {
                    assert_eq!(why, MISSING, "{at}");
                    assert!(!opens && root.epoch_pins().is_empty(), "{at}");
                }
                Err(other) => panic!("{at}: {other}"),
            }
        }
        if ended {
            break;
        }
    }
    eprintln!(
        "the making of a checkpoint of a checkpoint: {states} states, in {dead} of which it does \
         not open and no pin is held for it, and in {whole} of which it is whole"
    );
    assert!(dead > 10 && whole > 0, "{dead} {whole}");
}

#[test]
fn a_checkpoint_of_a_checkpoint_whose_making_fails_has_no_name_of_a_marker_where_it_does_not_open()
{
    let nested = PathBuf::from("/nested");
    let (mut dead, mut whole, mut ended, mut names_stayed) = (0, 0, 0, 0);
    // The makings that failed behind the rename: at a sync of one of the
    // two directories, or at the open of the store that was made.
    let mut behind_the_rename = 0;
    for op in 1.. {
        let vfs = sim(127);
        let (store, pages) = covered_store(&vfs, in_order());
        let first = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        let outer = one_pin(&store);
        let before = vfs.stats();
        vfs.add_rule(FaultRule::new(Fault::Eio).from_op(before.ops + op).times(1));
        let made = first.checkpoint(&nested);
        let fell = vfs.stats().faults > before.faults;
        vfs.clear_rules();
        if !fell {
            made.expect("a checkpoint that no fault met");
            break;
        }
        let failed = made.is_err();
        drop(made);
        let at = format!("operation {op}");
        // A call that failed with the names in the second checkpoint
        // failed behind the rename: the checkpoint has its names, and
        // none is left in the first.
        if failed && vfs.read_dir(&nested.join(STANDS_DIR)).is_ok() {
            behind_the_rename += 1;
            assert_eq!(names_left(&vfs, &checkpoint_dir()), 0, "{at}");
            assert!(first.ended().is_none(), "{at}");
            assert_eq!(one_pin(&first).marker, Some(nested.clone()), "{at}");
            assert!(open_at(&vfs, &nested).is_ok(), "{at}");
        }
        if first.ended().is_some() {
            // A sync was refused before anything was made in the
            // directory: the crashes of the making hold what an open
            // finds of it.
            ended += 1;
            continue;
        }
        // A look of the first checkpoint, behind a base where the record
        // of a release was not appended.
        if let Err(Error::NotReady { .. }) = first.give_back(0) {
            first.base().expect("a base");
            first.give_back(0).expect("a look");
        }
        // Where the making could not remove the names it had made, they
        // lie in the first checkpoint until it is opened again: a look
        // of this session counts them, and the open removes them.
        let first = match names_left(&vfs, &checkpoint_dir()) {
            0 => first,
            _ => {
                names_stayed += 1;
                drop(first);
                let first = open_at(&vfs, &checkpoint_dir()).expect("the first checkpoint");
                assert_eq!(names_left(&vfs, &checkpoint_dir()), 0, "{at}");
                first
            }
        };
        let opens = what_is_at_nested(&vfs, &first, &pages, &at).is_some();
        match opens {
            true => whole += 1,
            false => dead += 1,
        }
        // The marker of the store's pin has a name in the second
        // checkpoint only where that opens.
        assert_eq!(names(&vfs, &dir(), outer.id), 2 + u64::from(opens), "{at}");
        drop(first);
        remove_tree(&vfs, &checkpoint_dir());
        store.give_back(0).expect("a look");
        assert_eq!(store.epoch_pins().len(), usize::from(opens), "{at}");
    }
    eprintln!(
        "the making of a checkpoint of a checkpoint that a fault meets: {dead} left a directory \
         that does not open and no name of a marker in it, {whole} left the whole one, {ended} \
         ended the session; in {names_stayed} the names stayed in the store until it was opened; \
         {behind_the_rename} failed behind the rename, with the names in the checkpoint"
    );
    assert!(dead > 5 && whole > 0, "{dead} {whole}");
    // The two syncs behind the rename are among them.
    assert!(behind_the_rename > 2, "{behind_the_rename}");
}

/// A store, a checkpoint of it, and a making of a checkpoint of that one
/// at `/nested` that failed at the rename of its names and could not
/// remove them: they lie in the first checkpoint. Answered with the pin
/// of the store and the id of the pin that the making made.
fn names_that_stayed(vfs: &SimVfs) -> (Store, Store, Expected, crate::v2::EpochPin, u64) {
    let nested = PathBuf::from("/nested");
    // The id that the pin of the second checkpoint gets, from a run in
    // which nothing fails.
    let chain = |vfs: &SimVfs| {
        let (store, pages) = covered_store(vfs, in_order());
        let first = store.checkpoint(&checkpoint_dir()).expect("a checkpoint");
        (store, first, pages)
    };
    let id = {
        let vfs = sim(131);
        let (_store, first, _) = chain(&vfs);
        drop(first.checkpoint(&nested).expect("a checkpoint of it"));
        one_pin(&first).id
    };
    let (store, first, pages) = chain(vfs);
    let outer = one_pin(&store);
    // The rename that gives the second checkpoint the names of its
    // markers fails, and so does the removal of what was made of them.
    let made_in = checkpoint_dir().join(PINS_DIR).join(pin_stand_name(id));
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::Rename)
            .at(nested.join(STANDS_DIR)),
    );
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::ReadDir).at(&made_in));
    let faults = vfs.stats().faults;
    assert!(first.checkpoint(&nested).is_err());
    assert_eq!(vfs.stats().faults, faults + 2);
    vfs.clear_rules();
    (store, first, pages, outer, id)
}

#[test]
fn the_names_that_a_failed_making_could_not_remove_stay_in_its_store_until_the_next_open() {
    let nested = PathBuf::from("/nested");
    let vfs = sim(131);
    let (store, first, pages, outer, id) = names_that_stayed(&vfs);
    let made_in = checkpoint_dir().join(PINS_DIR).join(pin_stand_name(id));

    // The names lie in the first checkpoint: the second name of the new
    // pin's marker, and one name more of the marker that the first
    // checkpoint stands on. The second checkpoint has none, and does not
    // open.
    assert_eq!(names_left(&vfs, &checkpoint_dir()), 1);
    assert_eq!(vfs.read_dir(&made_in).expect("the names").len(), 2);
    assert_eq!(names(&vfs, &dir(), outer.id), 3);
    assert_eq!(names(&vfs, &checkpoint_dir(), id), 2);
    assert_eq!(not_held(open_at(&vfs, &nested)), (1, MISSING));
    // A look of this session counts two names, and leaves the pin.
    first.give_back(0).expect("a look");
    let pin = one_pin(&first);
    assert_eq!((pin.id, pin.marker), (id, Some(nested.clone())));

    // The next open of the first checkpoint removes the names, and its
    // look releases the pin. The marker of the store's pin has the two
    // names it had.
    drop(first);
    let first = open_at(&vfs, &checkpoint_dir()).expect("the first checkpoint");
    assert_eq!(names_left(&vfs, &checkpoint_dir()), 0);
    assert!(first.epoch_pins().is_empty());
    assert_eq!(names(&vfs, &dir(), outer.id), 2);
    assert_eq!(one_pin(&store), outer);
    assert_eq!(reads_pages(&first, &pages), Ok(()));
    // What is left at the path is a store that never opens, and no
    // making clears it.
    assert_eq!(not_held(open_at(&vfs, &nested)), (1, MISSING));
    assert!(matches!(first.checkpoint(&nested), Err(Error::Exists)));
}

#[test]
fn a_removal_that_stops_before_the_names_a_making_left_keeps_the_pin_until_it_is_finished() {
    let vfs = sim(131);
    let (store, first, _, outer, id) = names_that_stayed(&vfs);
    let made_in = checkpoint_dir().join(PINS_DIR).join(pin_stand_name(id));
    drop(first);
    // The first checkpoint is removed, and the removal stops before the
    // directory of names that the making left among its markers: what
    // is left does not open, and nothing opens it to remove them.
    for entry in (vfs.read_dir(&checkpoint_dir())).expect("the checkpoint") {
        let path = checkpoint_dir().join(&entry.name);
        match entry.kind {
            EntryKind::Dir if entry.name.to_str() == Some(PINS_DIR) => {}
            EntryKind::Dir => remove_tree(&vfs, &path),
            _ => vfs.remove_file(&path).expect("a file is removed"),
        }
    }
    assert!(matches!(
        open_at(&vfs, &checkpoint_dir()),
        Err(Error::NoStore | Error::Unfinished)
    ));
    // One of the names is a name of the marker of the store's pin. The
    // store counts it, and the pin stands through every look.
    assert_eq!(vfs.read_dir(&made_in).expect("the names").len(), 2);
    assert_eq!(names(&vfs, &dir(), outer.id), 2);
    store.give_back(0).expect("a look");
    assert_eq!(one_pin(&store), outer);
    // The directory is one to remove again. Once it is gone the next
    // look releases the pin.
    remove_tree(&vfs, &checkpoint_dir());
    assert_eq!(names(&vfs, &dir(), outer.id), 1);
    store.give_back(0).expect("a look");
    assert!(store.epoch_pins().is_empty());
}

#[test]
fn what_a_marker_reads_as_is_what_it_was_made_with() {
    // Seen from the store: the list of its pins says what the marker
    // names, also behind an open.
    let vfs = sim(107);
    let (store, _) = covered_store(&vfs, in_order());
    let target = PathBuf::from("/a checkpoint, with a name of several words");
    drop(store.checkpoint(&target).expect("a checkpoint"));
    assert_eq!(one_pin(&store).marker, Some(target.clone()));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(one_pin(&store).marker, Some(target));
}

/// A store of `PAGES` long pages in `dir`, made through `vfs`, behind a
/// write-back and with a commit above it, and what its state says. The
/// tests that make a call through the file layer of the system begin
/// with it.
pub(super) fn made_on_the_system(vfs: &Arc<dyn Vfs>, dir: &Path) -> (Store, Expected, u64) {
    let mut making = Store::make(Arc::clone(vfs), dir, in_order()).expect("a making");
    for _ in 0..PAGES {
        let number = making.number().expect("a number");
        let place = making.place().expect("a place");
        let image = long_page(number, &payload(number.get(), 0), place).expect("a long page");
        making.write(number, place, &image).expect("a write");
    }
    let store = (making.finish(First {
        covers: version(MADE_AT),
        counter: Counter::at(Identity::new(COUNTER).expect("an identity")),
        flat_root: None,
    }))
    .expect("a store");
    (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    (store.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let mut pages = made_pages();
    pages.remove(&7);
    pages.extend([(2, 1), (5, 1), (new[0], 1)]);
    (store, pages, MADE_AT + 2)
}

#[test]
fn a_checkpoint_through_the_file_layer_of_the_system_holds_its_pin_until_it_is_gone() {
    // The files, the names and the guards of the system, where every
    // other test of the markers has those of the simulated file layer.
    let home = tempfile::tempdir().expect("a directory");
    let vfs: Arc<dyn Vfs> = Arc::new(lignin_io::StdVfs);
    let (dir, to) = (home.path().join("db"), home.path().join("checkpoint"));
    let (store, pages, last) = made_on_the_system(&vfs, &dir);

    // The checkpoint beside the store is linked: its page files and its
    // marker are the store's, under a second name.
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    let pin = one_pin(&store);
    assert_eq!(pin.marker, Some(to.clone()));
    let marker = dir.join(PINS_DIR).join(pin_mark_name(pin.id));
    assert_eq!(vfs.links(&marker).expect("the names of the marker"), 2);
    let second = to.join(STANDS_DIR).join(stand_mark_name(1));
    assert_eq!(vfs.links(&second).expect("the names of the marker"), 2);
    let manifest = (read_manifest(&*vfs, &to).expect("a manifest that reads")).expect("a manifest");
    assert_eq!(manifest.stands_on, Some(pin.id));
    let mut linked = 0;
    for file in (manifest.files.iter()).filter(|file| file.kind() == FileKind::Pages) {
        assert_eq!(file.state(), FileState::Inherited);
        let name = crate::v2::files::page_file_name(file.number() as u8);
        assert_eq!(
            vfs.links(&dir.join(PAGES_DIR).join(name)).expect("a file"),
            2
        );
        linked += 1;
    }
    assert!(linked > 0);

    // It is closed and opened: its guards are let go of and taken again,
    // and a look of the store between them finds two names.
    drop(checkpoint);
    store.give_back(0).expect("a look");
    assert_eq!(one_pin(&store), pin);
    let checkpoint = Store::open(Arc::clone(&vfs), &to, in_order()).expect("the checkpoint");
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));

    // The store goes on and replaces pages of the state. The directory
    // of the checkpoint is removed while it is open: the marker has one
    // name, the open checkpoint has its guard, and the pin stands
    // through a look. The checkpoint reads on through its handles.
    (store.commit(&group(last + 1, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, last + 1, &[1, 2, 3], 0, &[], 6).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    std::fs::remove_dir_all(&to).expect("the checkpoint is removed");
    assert_eq!(vfs.links(&marker).expect("the names of the marker"), 1);
    store.give_back(usize::MAX).expect("a look, and holes");
    assert_eq!(one_pin(&store), pin);
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));

    // Once it is closed the next look releases the pin, and the marker
    // is gone.
    drop(checkpoint);
    store.give_back(0).expect("a look");
    assert!(store.epoch_pins().is_empty());
    assert!(matches!(
        vfs.links(&marker),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    ));
    // The release is durable in the journal: an open finds no pin, and
    // the store reads its own state.
    drop(store);
    let store = Store::open(Arc::clone(&vfs), &dir, in_order()).expect("the store");
    assert!(store.epoch_pins().is_empty());
    let mut after = pages.clone();
    after.extend([(1, 6), (2, 6), (3, 6)]);
    assert_eq!(reads_pages(&store, &after), Ok(()));
}

#[test]
fn a_checkpoint_in_a_directory_inside_its_store_s_own_is_held_and_released_as_any_other() {
    // Where a node makes its checkpoints: in a directory of its own that
    // lies inside the directory of the store. The store did not make
    // that directory, and leaves it and whatever lies in it alone.
    let vfs = sim(97);
    let (store, pages, last) = store_with_commits(&vfs, in_order());
    let within = dir().join("checkpoints");
    vfs.create_dir(&within).expect("the caller's directory");
    let (first, second) = (within.join("1"), within.join("2"));
    let named = |at: &Path| -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = (vfs.read_dir(at).expect("a directory"))
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        names
    };

    // The checkpoint stands on a pin whose marker has two names, and
    // the caller's directory is no part of it: nothing of that name is
    // in the checkpoint.
    let checkpoint = store.checkpoint(&first).expect("a checkpoint");
    assert_eq!(checkpoint.versions().0, version(last));
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    let pin = one_pin(&store);
    assert_eq!(pin.marker, Some(first.clone()));
    assert_eq!(names(&vfs, &dir(), pin.id), 2);
    assert!(!named(&first).iter().any(|name| name == "checkpoints"));

    // The store goes on and is closed. Its open finds the caller's
    // directory with a checkpoint in it, and that checkpoint open: it
    // removes nothing there, and the pin stands.
    (store.commit(&group(last + 1, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, last + 1, &[1, 2, 3], 0, &[], 6).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(one_pin(&store), pin);
    assert_eq!(named(&within), ["1"]);
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));

    // A second checkpoint beside the first, of the newer state: each
    // stands on a pin of its own, and neither lies in the other.
    let mut newer = pages.clone();
    newer.extend([(1, 6), (2, 6), (3, 6)]);
    let other = store.checkpoint(&second).expect("a second checkpoint");
    assert_eq!(reads_pages(&other, &newer), Ok(()));
    assert_eq!(store.epoch_pins().len(), 2);
    assert!(!named(&second).iter().any(|name| name == "checkpoints"));
    assert_eq!(named(&within), ["1", "2"]);

    // The first is removed under its open handle, and closed: the next
    // look releases its pin and no other. The caller's directory and
    // the second checkpoint are as they were.
    remove_tree(&vfs, &first);
    store.give_back(0).expect("a look");
    assert_eq!(store.epoch_pins().len(), 2);
    assert_eq!(reads_pages(&checkpoint, &pages), Ok(()));
    drop(checkpoint);
    store.give_back(usize::MAX).expect("a look, and holes");
    let left = one_pin(&store);
    assert_eq!(left.marker, Some(second.clone()));
    assert_eq!(named(&within), ["2"]);
    assert_eq!(reads_pages(&other, &newer), Ok(()));
    drop(other);
    let other = open_at(&vfs, &second).expect("the second checkpoint");
    assert_eq!(reads_pages(&other, &newer), Ok(()));

    // The store reads its own state, and an open finds the one pin.
    assert_eq!(reads_pages(&store, &newer), Ok(()));
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(one_pin(&store), left);
}
