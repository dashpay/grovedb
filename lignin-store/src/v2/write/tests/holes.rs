//! Holes: free places that are given back to the file system.

use lignin_format::v2::{Image, PAGE_SIZE};

use super::*;
use crate::v2::{base::ReadPlace, space::PlaceState, GivenBack};

/// What lies at `place` in its file.
fn raw(store: &Store, place: Place) -> Image {
    let mut image: Image = [0xEE; PAGE_SIZE];
    store.core.read(place, &mut image).expect("a read");
    image
}

fn is_zeros(store: &Store, place: Place) -> bool {
    raw(store, place).iter().all(|byte| *byte == 0)
}

fn state_of(store: &Store, place: Place) -> PlaceState {
    store.state().ledger.space().state(place)
}

fn is_hole(store: &Store, place: Place) -> bool {
    store.state().ledger.space().is_hole(place)
}

/// The places that the pages `numbers` have in the newest state.
fn places_of(store: &Store, numbers: &[u32]) -> Vec<Place> {
    let view = store.view();
    (numbers.iter())
        .map(|number| view.table().place(page(*number)).expect("a place"))
        .collect()
}

/// A store with a commit, and no free place that a hole can be made of.
fn store_with_no_hole_to_make(vfs: &SimVfs, options: Options) -> Store {
    let store = made(vfs, options);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    assert!(store.give_back(usize::MAX).expect("holes").holes);
    let none = GivenBack {
        holes: true,
        ..GivenBack::default()
    };
    assert_eq!(store.give_back(usize::MAX).expect("holes"), none);
    store
}

#[test]
fn free_places_are_given_back_as_holes_once_and_given_out_again() {
    let vfs = sim(41);
    let store = store_with_no_hole_to_make(&vfs, in_order());
    let before = store.stats().holes;
    let left = places_of(&store, &[2, 5, 7]);

    // A write-back that is recorded and not handed over has freed
    // nothing yet.
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    assert_eq!(store.give_back(usize::MAX).expect("holes").places, 0);
    assert!(left.iter().all(|place| !is_zeros(&store, *place)));
    drop(made.hand_over().expect("a hand-over"));

    // Its hand-over has: the places are punched, the highest first (H4)
    // and no more than asked for, and each once.
    assert!(left.is_sorted());
    let given = store.give_back(2).expect("holes");
    assert_eq!((given.places, given.left, given.holes), (2, 1, true));
    assert!(is_zeros(&store, left[1]) && is_zeros(&store, left[2]));
    assert!(!is_zeros(&store, left[0]));
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.calls, given.left), (1, 1, 0));
    for place in &left {
        assert!(is_zeros(&store, *place), "{place:?}");
        assert_eq!(state_of(&store, *place), PlaceState::Free, "{place:?}");
        assert!(is_hole(&store, *place), "{place:?}");
    }
    assert_eq!(store.give_back(usize::MAX).expect("holes").places, 0);
    assert_eq!(store.stats().holes, before + 3);
    let mut after = made_pages();
    after.remove(&7);
    after.extend([(2, 1), (5, 1), (PAGES + 1, 1)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));

    // The holes are given out like any free place, and what is written
    // into them is read.
    let (made, new) = write_back(&store, MADE_AT + 1, &[3], 2, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    after.extend([(3, 2), (new[0], 2), (new[1], 2)]);
    let mut written = places_of(&store, &[3, new[0], new[1]]);
    written.sort_unstable();
    let mut holes = left.clone();
    holes.sort_unstable();
    assert_eq!(written, holes);
    assert!(holes.iter().all(|place| !is_hole(&store, *place)));
    assert_eq!(reads(&store, &expected(&after)), Ok(()));

    // Places that follow one another are one call of the file layer.
    let row = places_of(&store, &[8, 9, 10]);
    assert_eq!(row[1].index(), row[0].index() + 1);
    assert_eq!(row[2].index(), row[0].index() + 2);
    let (made, _) = write_back(&store, MADE_AT + 1, &[8, 9, 10], 0, &[], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    after.extend([(8, 3), (9, 3), (10, 3)]);
    // The place that the page 3 left is one of those they were written
    // to.
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.calls, given.left), (3, 1, 0));
    assert!(row.iter().all(|place| is_hole(&store, *place)));
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
    drop(store);

    // An open knows of no hole: what is free is punched again, and the
    // store holds what it held.
    let store = open(&vfs, in_order()).expect("the store");
    assert!(row.iter().all(|place| !is_hole(&store, *place)));
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.calls, given.left), (3, 1, 0));
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
}

#[test]
fn a_place_of_a_file_that_was_never_made_is_no_hole_that_a_call_made() {
    // Page files of 64 places. A session is given places until one lies
    // in a second file, writes nothing and is dropped: the first file
    // has free places that were given out, and the second was never made.
    let options = Options {
        file_places: 64,
        ..in_order()
    };
    let vfs = sim(47);
    let store = store_with_no_hole_to_make(&vfs, options);
    let before = store.stats().holes;
    let mut session = store.write_back().expect("a session");
    let mut first = 0u64;
    let beyond = loop {
        let place = session.place().expect("a place");
        if place.file() != 1 {
            break place;
        }
        first += 1;
    };
    drop(session);
    assert!(first > 0);
    assert_eq!((beyond.file(), beyond.index()), (2, 1));
    assert_eq!(state_of(&store, beyond), PlaceState::Free);
    let listed = |vfs: &SimVfs| {
        (vfs.read_dir(&dir().join(PAGES_DIR))
            .expect("the page files"))
        .len()
    };
    assert_eq!(listed(&vfs), 1);

    // What is said to be punched is what a call of the file layer was
    // made for: the places of the first file. The place of the file that
    // is not there needs no hole, and is asked for no more.
    let ops = vfs.stats().ops;
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.left, given.holes), (first, 0, true));
    assert!((1..=first).contains(&given.calls), "{given:?}");
    assert_eq!(vfs.stats().ops - ops, given.calls);
    assert_eq!(store.stats().holes - before, first);
    assert!(is_hole(&store, beyond));
    assert_eq!(listed(&vfs), 1);
    let none = GivenBack {
        holes: true,
        ..GivenBack::default()
    };
    assert_eq!(store.give_back(usize::MAX).expect("holes"), none);
}

#[test]
fn a_place_that_a_held_state_names_is_no_hole_until_the_state_is_let_go_of() {
    for out in [None, Some(Rule::PunchFree)] {
        let rules = out.map_or(Rules::ALL, |rule| Rules::ALL.without(rule));
        let options = Options {
            rules,
            ..in_order()
        };
        let vfs = sim(43);
        let store = store_with_no_hole_to_make(&vfs, options);
        let left = places_of(&store, &[2, 5, 7]);
        let held = store.view();
        let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 0, &[7], 1).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        let given = store.give_back(usize::MAX).expect("holes");
        let read = |number: u32| -> Result<Vec<u8>, String> {
            let pin = (held.page(page(number))).map_err(|error| error.to_string())?;
            let long = LongPage::from_opened(&pin).map_err(|error| error.to_string())?;
            Ok(long.bytes().to_vec())
        };
        match out {
            None => {
                assert_eq!(given.places, 0);
                for (number, place) in [2, 5, 7].into_iter().zip(&left) {
                    assert_eq!(state_of(&store, *place), PlaceState::Held);
                    assert_eq!(read(number), Ok(payload(number, 0)));
                }
                // Once nobody holds the state, its places are holes.
                drop(held);
                let given = store.give_back(usize::MAX).expect("holes");
                assert_eq!((given.places, given.left), (3, 0));
                assert!(left.iter().all(|place| is_zeros(&store, *place)));
                store.verify().expect("the store holds");
            }
            // The defect: the places of the held state are punched, and
            // it reads no page there.
            Some(rule) => {
                assert!(left.iter().all(|place| is_zeros(&store, *place)), "{rule}");
                let found = read(2).expect_err("a page that was punched");
                assert!(
                    found.contains("is not the image of page 2"),
                    "{rule}: {found}"
                );
            }
        }
    }
}

#[test]
fn a_file_layer_that_makes_no_holes_is_asked_once_and_nothing_changes() {
    // The file layer of the tests that hold a sync has no call for holes.
    let vfs = sim(47);
    let layer = Holding::new(&vfs, &Arc::new(Gate::default()));
    let store = made_through(layer, &vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let left = places_of(&store, &[2, 5, 7]);
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 0, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let free = store.state().ledger.unpunched().expect("a count");
    assert!(free >= 3);
    let operations = vfs.stats().ops;
    let none = GivenBack {
        left: free,
        ..GivenBack::default()
    };
    assert_eq!(store.give_back(usize::MAX).expect("no holes"), none);
    // Nothing was changed, and the file layer is not asked again.
    assert_eq!(vfs.stats().ops, operations);
    assert_eq!(store.give_back(usize::MAX).expect("no holes"), none);
    assert_eq!(vfs.stats().ops, operations);
    assert_eq!(store.stats().holes, 0);
    for place in &left {
        assert!(!is_zeros(&store, *place), "{place:?}");
        assert_eq!(state_of(&store, *place), PlaceState::Free, "{place:?}");
    }
    assert_eq!(store.ended(), None);
    // The store goes on, and the places are given out as they are.
    let (made, _) = write_back(&store, MADE_AT + 1, &[3], 0, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    assert_eq!(
        places_of(&store, &[3]),
        [left.iter().copied().min().expect("a place")]
    );
    store.verify().expect("the store holds");
}

#[test]
fn a_punch_that_fails_leaves_the_places_free_and_the_session_going() {
    let vfs = sim(53);
    let store = store_with_no_hole_to_make(&vfs, in_order());
    let left = places_of(&store, &[2, 5, 7]);
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 0, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));

    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::Write).times(1));
    match store.give_back(usize::MAX) {
        Err(Error::Io { doing, .. }) => assert_eq!(doing, "making holes of free places"),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.ended(), None);
    for place in &left {
        assert_eq!(state_of(&store, *place), PlaceState::Free, "{place:?}");
        assert!(!is_hole(&store, *place), "{place:?}");
    }
    assert_eq!(store.state().ledger.unpunched().expect("a count"), 3);
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.left, given.holes), (3, 0, true));
    assert!(left.iter().all(|place| is_zeros(&store, *place)));
    let mut after = made_pages();
    after.remove(&7);
    after.extend([(2, 1), (5, 1)]);
    assert_eq!(reads(&store, &expected(&after)), Ok(()));
}

#[test]
fn a_punch_that_is_refused_has_made_holes_of_the_highest_places_first() {
    let vfs = sim(59);
    let store = store_with_no_hole_to_make(&vfs, in_order());
    let mut left = places_of(&store, &[2, 5, 7]);
    left.sort();
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 5], 0, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    // Three places, none beside another: three ranges that a call can
    // punch. The call of the file layer for the highest goes through,
    // the next is refused, and none is made for the lowest.
    assert!(left
        .windows(2)
        .all(|pair| { pair[0].file() != pair[1].file() || pair[0].index() + 1 < pair[1].index() }));
    let lowest = raw(&store, left[0]);
    let refusal = FaultRule::new(Fault::Eio).on(OpKind::Write).skip(1);
    vfs.add_rule(refusal.times(1));
    match store.give_back(usize::MAX) {
        Err(Error::Io { doing, .. }) => assert_eq!(doing, "making holes of free places"),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.ended(), None);
    for place in &left {
        assert_eq!(state_of(&store, *place), PlaceState::Free, "{place:?}");
    }
    // The call that went through was for the highest place. The place
    // of the call that was refused counts as no hole, whatever the file
    // layer made of its bytes, and the lowest holds what it held.
    assert!(is_hole(&store, left[2]) && is_zeros(&store, left[2]));
    assert!(!is_hole(&store, left[1]) && !is_hole(&store, left[0]));
    assert!(raw(&store, left[0]) == lowest);
    assert_eq!(store.state().ledger.unpunched().expect("a count"), 2);
    // What is left is what a write-back is given next, and it is no
    // hole.
    let (made, _) = write_back(&store, MADE_AT + 1, &[3], 0, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    assert_eq!(places_of(&store, &[3]), [left[0]]);
    // The rest is punched by the next call, the place that the
    // write-back freed with it.
    let given = store.give_back(usize::MAX).expect("holes");
    assert_eq!((given.places, given.left, given.holes), (2, 0, true));
    store.verify().expect("the store holds");
}

/// The life of `life_with_write_backs`, in which every free place is
/// punched behind each hand-over and at the end.
fn life_with_holes(store: &Store, reached: &mut Reached, holes: &mut u64) -> Result<(), Error> {
    (reached.durable, reached.last) = (MADE_AT, MADE_AT);
    store.commit(&group(MADE_AT + 1, &[]), None)?;
    reached.last = MADE_AT + 1;
    *holes += store.give_back(usize::MAX)?.places;
    let (first, _) = write_back(store, MADE_AT + 1, &[2, 5], 1, &[7], 1)?;
    (reached.in_force, reached.durable) = (1, MADE_AT + 1);
    first.hand_over()?;
    *holes += store.give_back(usize::MAX)?.places;
    let mut load = store.load()?;
    let adopted = fill_or(&mut load, 2, 5)?;
    reached.adopted = adopted.iter().map(|adopted| adopted.page.get()).collect();
    let load = load.finish()?;
    store.commit(&group(MADE_AT + 2, &adopted), Some(&load))?;
    reached.last = MADE_AT + 2;
    let (second, _) = write_back(
        store,
        MADE_AT + 2,
        &[reached.adopted[0], PAGES + 1],
        0,
        &[],
        2,
    )?;
    (reached.in_force, reached.durable) = (2, MADE_AT + 2);
    second.hand_over()?;
    *holes += store.give_back(usize::MAX)?.places;
    store.commit(&group(MADE_AT + 3, &[]), None)?;
    reached.last = MADE_AT + 3;
    *holes += store.give_back(usize::MAX)?.places;
    Ok(())
}

#[test]
fn a_crash_at_any_moment_of_holes_leaves_the_state_of_the_records_that_are_durable() {
    let mut met = BTreeSet::new();
    let (mut states, mut most) = (0, 0);
    for point in 1.. {
        let vfs = sim(59);
        let store = made(&vfs, in_order());
        let first = store.view().epoch().get();
        vfs.crash_at(CrashPoint::AfterChange(vfs.stats().changes + point));
        let mut reached = Reached::default();
        let mut holes = 0;
        let lived = life_with_holes(&store, &mut reached, &mut holes);
        most = most.max(holes);
        let ended = !vfs.is_powered_off();
        drop(store);
        for after in crash_states(&vfs) {
            let found = settle_life(&after, &reached, first)
                .unwrap_or_else(|error| panic!("after change {point}: {error}\n{reached:?}"));
            met.insert(found);
            states += 1;
        }
        if ended {
            lived.expect("a life with no crash");
            break;
        }
    }
    eprintln!(
        "holes: {states} states settled, as (write-backs, version): {met:?}; a life made {most} \
         holes"
    );
    let records: BTreeSet<u64> = met.iter().map(|(records, _)| *records).collect();
    assert_eq!(records.into_iter().collect::<Vec<_>>(), [0, 1, 2]);
    assert!(met.contains(&(2, MADE_AT + 3)));
    // The places that the two write-backs left, and what the load left
    // behind it.
    assert!(most >= 4, "{most} holes");
}
