//! Pins: a state of the table that the store keeps whole across a crash
//! until the pin is released.

use lignin_format::v2::{manifest::ManifestPin, Image, PAGE_SIZE};

use super::*;
use crate::v2::{base::ReadPlace, space::PlaceState, PinnedPages};

/// The bytes of the long page `number`, read at `place` whatever the
/// newest state of the table says of the page.
fn long_at(store: &Store, number: u32, place: Place) -> Result<Vec<u8>, String> {
    let mut image: Image = [0; PAGE_SIZE];
    (store.core.read(place, &mut image))
        .map_err(|error| format!("a read at {place:?}: {error}"))?;
    let long = LongPage::open(&image, page(number), place)
        .map_err(|error| format!("page {number} at {place:?}: {error}"))?;
    Ok(long.bytes().to_vec())
}

fn state_of(store: &Store, place: Place) -> PlaceState {
    store.state().ledger.space().state(place)
}

#[test]
fn a_pin_keeps_its_state_through_write_backs_an_open_and_a_base_until_its_release() {
    let vfs = sim(31);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let view = store.view();
    let places: Vec<(u32, Place)> = [2, 5, 7]
        .map(|number| (number, view.table().place(page(number)).expect("a place")))
        .to_vec();
    let pin = store.pin_epoch(&view).expect("a pin");
    assert_ne!(pin.id, 0);
    assert_eq!(pin.epoch, view.epoch());
    assert_eq!(store.epoch_pins(), std::slice::from_ref(&pin));
    drop(view);

    // A write-back writes two pages of the state again and gives one up:
    // the places they had stay taken, and hold what they held.
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let mut after = made_pages();
    after.remove(&7);
    after.extend([(2, 1), (5, 1), (PAGES + 1, 1)]);
    let held = |store: &Store| {
        for &(number, place) in &places {
            assert_eq!(state_of(store, place), PlaceState::Taken, "page {number}");
            assert_eq!(long_at(store, number, place), Ok(payload(number, 0)));
        }
    };
    held(&store);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);

    // An open finds the pin and what it holds, and gives none of it to a
    // write-back.
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.epoch_pins(), std::slice::from_ref(&pin));
    held(&store);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    let (made, _) = write_back(&store, MADE_AT + 1, &[3], 2, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    held(&store);

    // A base names the pin, and an open that starts from it finds it.
    store.base().expect("a base");
    assert_eq!(
        manifest_of(&vfs).pins,
        [ManifestPin {
            id: pin.id,
            epoch: pin.epoch,
            directory: pin.directory.clone(),
        }]
    );
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert_eq!(store.epoch_pins(), std::slice::from_ref(&pin));
    held(&store);
    store.verify().expect("the store holds");

    // Its release frees what it alone held and the pages of its table,
    // and a second release finds no pin.
    store.release_pin(pin.id).expect("a release");
    assert!(store.epoch_pins().is_empty());
    for &(number, place) in &places {
        assert_eq!(state_of(&store, place), PlaceState::Free, "page {number}");
    }
    for place in &pin.directory {
        assert_eq!(state_of(&store, *place), PlaceState::Free);
    }
    assert!(matches!(
        store.release_pin(pin.id),
        Err(Error::NoPin { id }) if id == pin.id
    ));
    store.verify().expect("the store holds");
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    assert!(store.epoch_pins().is_empty());
    for &(number, place) in &places {
        assert_eq!(state_of(&store, place), PlaceState::Free, "page {number}");
    }
    store.verify().expect("the store holds");
}

/// What a life with a pin was told when it ended or the power went.
#[derive(Debug, Default)]
struct PinLife {
    /// The id of the pin, once its making had answered.
    made: Option<u64>,
    /// Whether its release was asked for, and whether that answered.
    release_asked: bool,
    released: bool,
}

/// A life with a pin: the pin of the state the store was made with, two
/// write-backs that write pages of that state again, a base between
/// them, the release, and a write-back behind it.
fn life_with_a_pin(store: &Store, reached: &mut PinLife) -> Result<(), Error> {
    store.commit(&group(MADE_AT + 1, &[]), None)?;
    let view = store.view();
    let pin = store.pin_epoch(&view)?;
    reached.made = Some(pin.id);
    drop(view);
    let (first, _) = write_back(store, MADE_AT + 1, &[2, 5], 1, &[7], 1)?;
    first.hand_over()?;
    store.base()?;
    let (second, _) = write_back(store, MADE_AT + 1, &[2, 3], 0, &[], 2)?;
    second.hand_over()?;
    reached.release_asked = true;
    store.release_pin(pin.id)?;
    reached.released = true;
    let (third, _) = write_back(store, MADE_AT + 1, &[4], 2, &[], 3)?;
    third.hand_over()?;
    Ok(())
}

/// Opens what a crash left of the life and holds it to what the life was
/// told. Answers whether the pin stands.
fn settle_pin(after: &SimVfs, reached: &PinLife) -> Result<bool, String> {
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    let pins = store.epoch_pins();
    let stands = match pins.as_slice() {
        [] => false,
        [pin] if reached.made.is_none_or(|id| id == pin.id) => true,
        other => return Err(format!("the pins {other:?} stand")),
    };
    // A pin that was answered stands until its release is asked for, and
    // one whose release was answered does not.
    if reached.made.is_some() && !reached.release_asked && !stands {
        return Err("the pin was made and does not stand".to_owned());
    }
    if reached.released && stands {
        return Err("the pin was released and stands".to_owned());
    }
    // Where it stands, every page of its state is as it was pinned.
    if stands {
        let standing = store.state().ledger.standing();
        let (_, table, _) = &standing[0];
        let numbers: Vec<u32> = table.numbers().map(PageNumber::get).collect();
        if numbers != (1..=PAGES).collect::<Vec<_>>() {
            return Err(format!("the pin holds the pages {numbers:?}"));
        }
        for (number, place) in table.pages() {
            if long_at(&store, number.get(), place)? != payload(number.get(), 0) {
                return Err(format!("page {number:?} of the pin holds other bytes"));
            }
            if state_of(&store, place) != PlaceState::Taken {
                return Err(format!("{place:?} of the pin is not taken"));
            }
        }
    }
    store
        .verify()
        .map_err(|error| format!("the store: {error}"))?;
    // It goes on: a commit, a write-back, the release where the pin
    // stands, and an open finds no pin.
    let at = store.versions().0.get();
    (store.commit(&group(at + 1, &[]), None)).map_err(|error| format!("a commit: {error}"))?;
    let (made, _) = write_back(&store, at + 1, &[1], 1, &[], 9)
        .map_err(|error| format!("a write-back: {error}"))?;
    made.hand_over()
        .map_err(|error| format!("a hand-over: {error}"))?;
    if let [pin] = pins.as_slice() {
        (store.release_pin(pin.id)).map_err(|error| format!("a release: {error}"))?;
    }
    store
        .verify()
        .map_err(|error| format!("the store: {error}"))?;
    drop(store);
    let store = open(after, in_order()).map_err(|error| format!("an open: {error}"))?;
    if !store.epoch_pins().is_empty() {
        return Err("a pin stands behind its release".to_owned());
    }
    store
        .verify()
        .map_err(|error| format!("the store: {error}"))?;
    Ok(stands)
}

#[test]
fn a_crash_at_any_moment_of_a_pin_and_its_release_leaves_the_pin_whole_or_none() {
    let (mut states, mut stood) = (0, 0);
    for point in 1.. {
        let vfs = sim(33);
        let store = made(&vfs, in_order());
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = PinLife::default();
        let lived = life_with_a_pin(&store, &mut reached);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let stands = settle_pin(&after, &reached)
                .unwrap_or_else(|error| panic!("after change {point}: {error}\n{reached:?}"));
            stood += usize::from(stands);
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            break;
        }
    }
    eprintln!("a pin: {states} states settled, the pin stood in {stood}");
    assert!(stood > 20, "the pin stood in {stood} states");
    assert!(
        states - stood > 20,
        "no pin stood in {} states",
        states - stood
    );
}

/// Whether some state that a crash leaves of the life with a pin, run by
/// a store that does not keep `rule`, is not what the life was told.
fn found_without(rule: Rule) -> Option<String> {
    let options = Options {
        rules: Rules::ALL.without(rule),
        ..in_order()
    };
    for point in 1.. {
        let vfs = sim(33);
        let store = made(&vfs, options);
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = PinLife::default();
        let lived = life_with_a_pin(&store, &mut reached);
        let ended = !vfs.is_powered_off();
        drop(store);
        if ended && let Err(error) = lived {
            return Some(format!("with no crash: {error}"));
        }
        for after in crash_states(&vfs) {
            if let Err(error) = settle_pin(&after, &reached) {
                return Some(format!("after change {point}: {error}"));
            }
        }
        if ended {
            break;
        }
    }
    None
}

#[test]
fn a_store_that_does_not_keep_a_rule_of_pins_is_found_out_by_a_crash() {
    for rule in [
        Rule::PinnedKept,
        Rule::ReleaseAlone,
        Rule::PinPagesFirst,
        Rule::ReleaseDurable,
    ] {
        let found = found_without(rule).unwrap_or_else(|| panic!("{rule}: no state found it"));
        eprintln!("{rule} out: {found}");
    }
}

#[test]
fn a_pin_of_an_older_state_takes_back_what_a_record_freed_since() {
    for out in [None, Some(Rule::TakenBack)] {
        let rules = out.map_or(Rules::ALL, |rule| Rules::ALL.without(rule));
        let options = Options {
            rules,
            ..in_order()
        };
        let vfs = sim(35);
        let store = made(&vfs, options);
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        // A view is held while a write-back writes two of its pages
        // again and gives one up: the record frees the places they had.
        let older = store.view();
        let places: Vec<(u32, Place)> = [2, 5, 7]
            .map(|number| (number, older.table().place(page(number)).expect("a place")))
            .to_vec();
        let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        for &(number, place) in &places {
            assert_eq!(state_of(&store, place), PlaceState::Held, "page {number}");
        }
        // The pin of that view takes them back by name.
        let pin = store.pin_epoch(&older).expect("a pin");
        drop(older);
        let held = |store: &Store| {
            for &(number, place) in &places {
                assert_eq!(state_of(store, place), PlaceState::Taken, "page {number}");
                assert_eq!(long_at(store, number, place), Ok(payload(number, 0)));
            }
        };
        if out.is_none() {
            held(&store);
        }
        drop(store);
        // An open holds the pin's record to that: one that does not take
        // the places back is damage.
        match (open(&vfs, in_order()), out) {
            (Ok(store), None) => {
                assert_eq!(store.epoch_pins(), [pin]);
                held(&store);
                store.verify().expect("the store holds");
            }
            (Err(Error::Damaged { what }), Some(_)) => {
                assert!(what.contains("does not take back"), "{what}");
            }
            (other, _) => panic!("{out:?}: {:?}", other.map(drop)),
        }
    }
}

/// What `pages` reads: the numbers of the state the store was made with,
/// each with the bytes it was made with.
fn reads_what_was_made(pages: &PinnedPages) -> Result<(), String> {
    let have: Vec<u32> = pages.numbers().map(PageNumber::get).collect();
    let want: Vec<u32> = (1..=PAGES).collect();
    if have != want {
        return Err(format!("the pin has the pages {have:?}, not {want:?}"));
    }
    for number in want {
        let pin = (pages.page(page(number))).map_err(|error| format!("page {number}: {error}"))?;
        let long = LongPage::from_opened(&pin).map_err(|error| error.to_string())?;
        if long.bytes() != payload(number, 0) {
            return Err(format!("page {number} holds other bytes than the pin's"));
        }
    }
    Ok(())
}

#[test]
fn whoever_reads_the_pages_of_a_pin_reads_them_behind_its_release_too() {
    // The pin as the session made it, and as an open found it.
    for reopened in [false, true] {
        let vfs = sim(37);
        let mut store = made(&vfs, in_order());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        let view = store.view();
        let places: Vec<(u32, Place)> = [2, 5, 7]
            .map(|number| (number, view.table().place(page(number)).expect("a place")))
            .to_vec();
        let pin = store.pin_epoch(&view).expect("a pin");
        drop(view);
        let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        if reopened {
            drop(store);
            store = open(&vfs, in_order()).expect("the store");
        }
        let pages = store.pinned_pages(pin.id).expect("the pages of the pin");
        assert_eq!(pages.epoch(), pin.epoch);
        for &(number, place) in &places {
            assert_eq!(pages.place(page(number)), Some(place), "page {number}");
        }
        assert_eq!(reads_what_was_made(&pages), Ok(()), "{reopened}");

        // The release: what the pin alone held is free for nobody while
        // its pages are read, whatever is written.
        store.release_pin(pin.id).expect("a release");
        assert!(matches!(
            store.pinned_pages(pin.id),
            Err(Error::NoPin { id }) if id == pin.id
        ));
        for salt in 2..6 {
            let (made, _) =
                write_back(&store, MADE_AT + 1, &[1, 3, 4], 3, &[], salt).expect("a write-back");
            drop(made.hand_over().expect("a hand-over"));
            for &(number, place) in &places {
                assert_eq!(
                    state_of(&store, place),
                    PlaceState::Held,
                    "{reopened}: page {number}"
                );
            }
            assert_eq!(reads_what_was_made(&pages), Ok(()), "{reopened}: {salt}");
        }
        store.verify().expect("the store holds");

        // Once nobody reads them, the next write-back finds them free.
        drop(pages);
        let (made, _) = write_back(&store, MADE_AT + 1, &[1], 0, &[], 9).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        for &(number, place) in &places {
            let state = state_of(&store, place);
            assert_ne!(state, PlaceState::Held, "{reopened}: page {number}");
        }
        store.verify().expect("the store holds");
    }
}
