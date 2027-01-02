//! The ledger's rules one by one, and the places over whole lives of
//! write-backs, loads and held states of the table, held against an
//! account that the test keeps by itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use lignin_format::{
    v2::{long_page, Adopted, Counter, Identity, Image, PageNumber, PagePlace, Place},
    CommitVersion,
};

use super::{Ledger, SessionId};
use crate::v2::{
    error::{Error, Refusal},
    rules::{Rule, Rules},
    seam::WriteBack,
    space::{PlaceState, Space},
    table::{Edit, Table, RANGE},
};

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn place(index: u32) -> Place {
    Place::new(1, index).expect("a place")
}

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

/// A page the store does not look into.
fn image(page: PageNumber, at: Place) -> Image {
    long_page(page, &page.get().to_le_bytes(), at).expect("a long page")
}

fn ledger(rules: Rules) -> Ledger {
    let space = Space::new(Place::MAX_INDEX);
    Ledger::new(
        rules,
        space,
        Table::empty(Arc::default()),
        Vec::new(),
        Vec::new(),
    )
    .expect("a ledger")
}

fn refusal(result: Result<impl std::fmt::Debug, Error>) -> Refusal {
    match result {
        Err(Error::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    }
}

/// A load of `count` pages that the commit `at` adopts.
fn load(ledger: &mut Ledger, count: usize, at: u64) -> Vec<Adopted> {
    let session = ledger.begin().expect("a session");
    for _ in 0..count {
        let number = ledger.number(session).expect("a number");
        let place = ledger.place(session).expect("a place");
        ledger.wrote(session, number, place).expect("a write");
    }
    let staged = ledger.staged(session).expect("the load");
    ledger.adopt(session, version(at)).expect("an adoption");
    staged
}

/// A write-back that covers `covers`, writes `rewrite` again, writes
/// `new` new pages and gives `give_up` up. It is recorded and not handed
/// over.
fn write_back(
    ledger: &mut Ledger,
    covers: u64,
    rewrite: &[u32],
    new: usize,
    give_up: &[u32],
) -> (SessionId, WriteBack) {
    let session = ledger.begin().expect("a session");
    let mut value = WriteBack::new(version(covers), Counter::NONE);
    for &number in rewrite {
        let at = ledger.place(session).expect("a place");
        value.image(page(number), at, image(page(number), at));
    }
    for _ in 0..new {
        let number = ledger.number(session).expect("a number");
        let at = ledger.place(session).expect("a place");
        value.image(number, at, image(number, at));
    }
    for &number in give_up {
        value.give_up(page(number));
    }
    (session, value)
}

fn carried_out(ledger: &mut Ledger, covers: u64, rewrite: &[u32], new: usize, give_up: &[u32]) {
    let (session, value) = write_back(ledger, covers, rewrite, new, give_up);
    let prepared = ledger.prepare(session, &value).expect("a write-back");
    ledger.recorded(session, prepared).expect("a record");
}

fn state(ledger: &Ledger, index: u32) -> PlaceState {
    ledger.space().state(place(index))
}

#[test]
fn a_session_is_given_the_lowest_places_and_gives_back_what_it_did_not_write() {
    let mut ledger = ledger(Rules::ALL);
    let session = ledger.begin().expect("a session");
    assert_eq!(ledger.number(session).expect("a number"), page(1));
    assert_eq!(ledger.number(session).expect("a number"), page(2));
    assert_eq!(ledger.place(session).expect("a place"), place(1));
    assert_eq!(ledger.place(session).expect("a place"), place(2));
    assert_eq!(
        (state(&ledger, 1), state(&ledger, 2)),
        (PlaceState::Held, PlaceState::Held)
    );

    // A second session is given neither a number nor a place of the first.
    let other = ledger.begin().expect("a session");
    assert_eq!(ledger.number(other).expect("a number"), page(3));
    assert_eq!(ledger.place(other).expect("a place"), place(3));

    ledger.drop_session(session).expect("a drop");
    assert_eq!(
        (state(&ledger, 1), state(&ledger, 2)),
        (PlaceState::Free, PlaceState::Free)
    );
    // The second goes on above its last place, and a third begins at the
    // lowest free one.
    assert_eq!(ledger.place(other).expect("a place"), place(4));
    let third = ledger.begin().expect("a session");
    assert_eq!(ledger.place(third).expect("a place"), place(1));
    assert_eq!(ledger.number(third).expect("a number"), page(1));

    // A session that has ended is none.
    assert!(matches!(ledger.place(session), Err(Error::NoSession)));
    assert!(matches!(ledger.number(session), Err(Error::NoSession)));
    assert!(matches!(ledger.staged(session), Err(Error::NoSession)));
    assert!(matches!(
        ledger.wrote(session, page(1), place(1)),
        Err(Error::NoSession)
    ));
    assert!(matches!(
        ledger.adopt(session, version(1)),
        Err(Error::NoSession)
    ));
    ledger
        .drop_session(session)
        .expect("dropping it again changes nothing");
    assert!(matches!(ledger.hand_over(), Err(Error::NoSession)));
}

#[test]
fn what_a_load_wrote_is_held_until_a_write_back_covers_its_commit() {
    let mut ledger = ledger(Rules::ALL);
    let before = ledger.latest();
    let session = ledger.begin().expect("a session");
    let numbers: Vec<_> = (0..3)
        .map(|_| ledger.number(session).expect("a number"))
        .collect();
    let places: Vec<_> = (0..4)
        .map(|_| ledger.place(session).expect("a place"))
        .collect();
    // Written in another order than that of the numbers; the fourth place
    // is not written.
    for index in [2, 0, 1] {
        ledger
            .wrote(session, numbers[index], places[index])
            .expect("a write");
    }
    assert_eq!(ledger.latest().len(), 0, "a staged page is in no table");
    let staged = ledger.staged(session).expect("the load");
    assert_eq!(staged.len(), 3);
    assert!(staged.windows(2).all(|pair| pair[0].page < pair[1].page));

    let adopted = ledger.adopt(session, version(1)).expect("an adoption");
    assert_eq!(adopted.len(), 3);
    assert_eq!(
        before.len(),
        0,
        "the state before the adoption is as it was"
    );
    assert_eq!(adopted.head(), before.head(), "an adoption makes no epoch");
    assert_eq!(adopted.place(numbers[1]), Some(places[1]));
    assert_eq!(ledger.adopted().len(), 3);
    for index in 1..=3 {
        assert_eq!(state(&ledger, index), PlaceState::Held, "place {index}");
    }
    assert_eq!(
        state(&ledger, 4),
        PlaceState::Free,
        "what the load did not write"
    );

    // A write-back that covers the commit names the pages in its record,
    // and with the record they are taken.
    let (session, value) = write_back(&mut ledger, 1, &[], 0, &[]);
    let prepared = ledger.prepare(session, &value).expect("a write-back");
    assert_eq!(prepared.adopted, staged);
    assert!(prepared.pages.is_empty() && prepared.freed.is_empty());
    ledger.recorded(session, prepared).expect("a record");
    for index in 1..=3 {
        assert_eq!(state(&ledger, index), PlaceState::Taken, "place {index}");
    }
    assert!(ledger.adopted().is_empty());
    assert!(ledger.owes_hand_over());
    let table = ledger.hand_over().expect("a hand-over");
    assert!(!ledger.owes_hand_over());
    assert_eq!(table.epoch().get(), 1);
    assert_eq!(table.head().covers, version(1));
    assert_eq!(table.len(), 3);
}

#[test]
fn a_load_writes_what_it_was_given_once() {
    let mut ledger = ledger(Rules::ALL);
    let session = ledger.begin().expect("a session");
    let other = ledger.begin().expect("a session");
    let number = ledger.number(session).expect("a number");
    let second = ledger.number(session).expect("a number");
    let at = ledger.place(session).expect("a place");
    let next = ledger.place(session).expect("a place");
    let foreign_number = ledger.number(other).expect("a number");
    let foreign_place = ledger.place(other).expect("a place");

    assert_eq!(
        refusal(ledger.wrote(session, foreign_number, at)),
        Refusal::ForeignPage {
            page: foreign_number
        }
    );
    assert_eq!(
        refusal(ledger.wrote(session, number, foreign_place)),
        Refusal::ForeignPlace {
            place: foreign_place
        }
    );
    ledger.wrote(session, number, at).expect("a write");
    assert_eq!(
        refusal(ledger.wrote(session, number, next)),
        Refusal::PageTwice { page: number }
    );
    assert_eq!(
        refusal(ledger.wrote(session, second, at)),
        Refusal::PlaceTwice { place: at }
    );
    assert_eq!(ledger.staged(session).expect("the load").len(), 1);
}

#[test]
fn a_replaced_place_is_free_after_the_hand_over_where_no_state_is_held() {
    let mut ledger = ledger(Rules::ALL);
    load(&mut ledger, 3, 1);
    carried_out(&mut ledger, 1, &[], 0, &[]);
    ledger.hand_over().expect("a hand-over");

    // Page 2 is written again, page 3 is given up, one page is new.
    let (session, value) = write_back(&mut ledger, 1, &[2], 1, &[3]);
    let spare = ledger
        .place(session)
        .expect("a place the write-back does not use");
    let prepared = ledger.prepare(session, &value).expect("a write-back");
    assert_eq!(prepared.head.epoch.get(), 2);
    let pages: Vec<_> = prepared
        .pages
        .iter()
        .map(|page| (page.page, page.place))
        .collect();
    assert_eq!(
        pages,
        [
            (page(2), Some(place(4))),
            (page(3), None),
            (page(4), Some(place(5)))
        ],
        "the list of the record is by number"
    );
    assert_eq!(prepared.freed, [place(2), place(3)]);

    // Before the record nothing has changed.
    assert_eq!(
        (state(&ledger, 2), state(&ledger, 4)),
        (PlaceState::Taken, PlaceState::Held)
    );
    ledger.recorded(session, prepared).expect("a record");
    // With it the new places are taken. The old ones are still named by
    // the newest state, which was not handed over.
    assert_eq!(
        (state(&ledger, 4), state(&ledger, 5)),
        (PlaceState::Taken, PlaceState::Taken)
    );
    assert_eq!(
        (state(&ledger, 2), state(&ledger, 3)),
        (PlaceState::Held, PlaceState::Held)
    );
    assert_eq!(ledger.space().state(spare), PlaceState::Free);
    assert_eq!(ledger.latest().place(page(2)), Some(place(2)));

    let table = ledger.hand_over().expect("a hand-over");
    assert_eq!(table.place(page(2)), Some(place(4)));
    assert_eq!(table.place(page(3)), None);
    assert_eq!(table.place(page(4)), Some(place(5)));
    assert_eq!(
        (state(&ledger, 2), state(&ledger, 3)),
        (PlaceState::Free, PlaceState::Free)
    );
    assert_eq!(ledger.blocked(), 0);

    // The number that was given up is the next that is given out.
    let session = ledger.begin().expect("a session");
    assert_eq!(ledger.number(session).expect("a number"), page(3));
    assert_eq!(ledger.place(session).expect("a place"), place(2));
}

#[test]
fn a_replaced_place_is_held_while_a_held_state_names_it() {
    let mut ledger = ledger(Rules::ALL);
    load(&mut ledger, 2, 1);
    carried_out(&mut ledger, 1, &[], 0, &[]);
    let first = ledger.hand_over().expect("a hand-over");

    // Two write-backs write page 1 again while the first state is held,
    // and the state between them is held too.
    carried_out(&mut ledger, 1, &[1], 0, &[]);
    let second = ledger.hand_over().expect("a hand-over");
    carried_out(&mut ledger, 1, &[1], 0, &[]);
    ledger.hand_over().expect("a hand-over");
    assert_eq!(first.place(page(1)), Some(place(1)));
    assert_eq!(second.place(page(1)), Some(place(3)));
    assert_eq!(ledger.latest().place(page(1)), Some(place(4)));
    assert_eq!(
        (state(&ledger, 1), state(&ledger, 3)),
        (PlaceState::Held, PlaceState::Held)
    );
    assert_eq!(ledger.blocked(), 2);

    // No session is given either place.
    let session = ledger.begin().expect("a session");
    assert_eq!(ledger.place(session).expect("a place"), place(5));
    ledger.drop_session(session).expect("a drop");

    // Letting go of the newer state frees the place that only it named.
    drop(second);
    ledger.released().expect("the list");
    assert_eq!(
        (state(&ledger, 1), state(&ledger, 3)),
        (PlaceState::Held, PlaceState::Free)
    );
    drop(first);
    ledger.released().expect("the list");
    assert_eq!(state(&ledger, 1), PlaceState::Free);
    assert_eq!(ledger.blocked(), 0);
}

#[test]
fn a_place_that_two_held_states_name_is_free_when_both_are_let_go_of() {
    let mut ledger = ledger(Rules::ALL);
    load(&mut ledger, 1, 1);
    carried_out(&mut ledger, 1, &[], 0, &[]);
    let older = ledger.hand_over().expect("a hand-over");
    // A commit adopts another page: a newer state that names page 1 at the
    // same place.
    load(&mut ledger, 1, 2);
    let newer = ledger.latest();
    assert_eq!(newer.place(page(1)), older.place(page(1)));
    carried_out(&mut ledger, 2, &[1], 0, &[]);
    ledger.hand_over().expect("a hand-over");
    assert_eq!(state(&ledger, 1), PlaceState::Held);

    // In either order of letting go, the place is free after the second.
    drop(newer);
    ledger.released().expect("the list");
    assert_eq!(
        state(&ledger, 1),
        PlaceState::Held,
        "the older state names it"
    );
    drop(older);
    ledger.released().expect("the list");
    assert_eq!(state(&ledger, 1), PlaceState::Free);
}

#[test]
fn a_write_back_leaves_alone_what_a_commit_above_its_own_adopted() {
    let mut ledger = ledger(Rules::ALL);
    load(&mut ledger, 2, 1);
    load(&mut ledger, 1, 3);
    // It covers commit 2: page 3 was adopted above it.
    let (session, value) = write_back(&mut ledger, 2, &[3], 0, &[]);
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::ForeignPage { page: page(3) }
    );
    ledger.drop_session(session).expect("a drop");
    let (session, value) = write_back(&mut ledger, 2, &[], 0, &[3]);
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::ForeignPage { page: page(3) }
    );
    ledger.drop_session(session).expect("a drop");
    for stays in [true, false] {
        let (session, mut value) = write_back(&mut ledger, 2, &[], 0, &[]);
        if stays {
            value.top(page(3), 1);
        } else {
            value.set_flat_root(Some(page(3)));
        }
        assert_eq!(
            refusal(ledger.prepare(session, &value)),
            Refusal::NoSuchPage { page: page(3) }
        );
        ledger.drop_session(session).expect("a drop");
    }

    // The record names the pages of the commits it covers and no other,
    // and the page of the later commit stays held.
    let (session, mut value) = write_back(&mut ledger, 2, &[1], 0, &[]);
    value.top(page(1), 1);
    value.set_flat_root(Some(page(2)));
    let prepared = ledger.prepare(session, &value).expect("a write-back");
    let adopted: Vec<_> = prepared
        .adopted
        .iter()
        .map(|adopted| adopted.page)
        .collect();
    assert_eq!(adopted, [page(1), page(2)]);
    assert_eq!(
        prepared.freed,
        [place(1)],
        "the place the covered commit adopted"
    );
    assert_eq!(prepared.head.flat_root, Some(page(2)));
    ledger.recorded(session, prepared).expect("a record");
    assert_eq!(
        state(&ledger, 3),
        PlaceState::Held,
        "adopted above the covered commit"
    );
    assert_eq!(ledger.adopted().len(), 1);
    let table = ledger.hand_over().expect("a hand-over");
    assert_eq!(
        table.place(page(3)),
        Some(place(3)),
        "the later adoption is in the new epoch's state"
    );
    assert_eq!(state(&ledger, 1), PlaceState::Free);
}

#[test]
fn a_write_back_is_held_against_the_ledger_before_anything_changes() {
    let mut ledger = ledger(Rules::ALL);
    load(&mut ledger, 2, 1);
    carried_out(&mut ledger, 1, &[], 0, &[]);
    ledger.hand_over().expect("a hand-over");

    // A place the session was not given.
    let (session, mut value) = write_back(&mut ledger, 1, &[], 0, &[]);
    value.image(page(1), place(9), image(page(1), place(9)));
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::ForeignPlace { place: place(9) }
    );
    ledger.drop_session(session).expect("a drop");

    // A number that the table has no place for and the session was not
    // given: written, and given up.
    let (session, mut value) = write_back(&mut ledger, 1, &[], 0, &[]);
    let at = ledger.place(session).expect("a place");
    value.image(page(7), at, image(page(7), at));
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::ForeignPage { page: page(7) }
    );
    ledger.drop_session(session).expect("a drop");
    let (session, value) = write_back(&mut ledger, 1, &[], 0, &[7]);
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::ForeignPage { page: page(7) }
    );
    ledger.drop_session(session).expect("a drop");

    // A page of the top and a flat root that the new epoch has no place
    // for.
    let (session, mut value) = write_back(&mut ledger, 1, &[], 0, &[]);
    value.top(page(7), 2);
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::NoSuchPage { page: page(7) }
    );
    ledger.drop_session(session).expect("a drop");

    // What its own check refuses.
    let (session, mut value) = write_back(&mut ledger, 1, &[1], 0, &[]);
    value.give_up(page(1));
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::PageTwice { page: page(1) }
    );
    ledger.drop_session(session).expect("a drop");

    // A covered commit and a counter that go back.
    carried_out(&mut ledger, 5, &[], 0, &[]);
    ledger.hand_over().expect("a hand-over");
    let (session, value) = write_back(&mut ledger, 4, &[], 0, &[]);
    assert_eq!(
        refusal(ledger.prepare(session, &value)),
        Refusal::Covers {
            covers: version(4),
            covered: version(5)
        }
    );
    ledger.drop_session(session).expect("a drop");
    // A write-back with no page that counts on is taken; one whose
    // counter is below it is not.
    let session = ledger.begin().expect("a session");
    let ahead = Counter::at(Identity::new(9).expect("an identity"));
    let prepared =
        (ledger.prepare(session, &WriteBack::new(version(6), ahead))).expect("a write-back");
    ledger.recorded(session, prepared).expect("a record");
    ledger.hand_over().expect("a hand-over");
    let (session, value) = write_back(&mut ledger, 7, &[], 0, &[]);
    assert_eq!(refusal(ledger.prepare(session, &value)), Refusal::Counter);
    ledger.drop_session(session).expect("a drop");

    // Nothing of all that changed a place or the table.
    assert_eq!(ledger.latest().len(), 2);
    assert_eq!(ledger.space().count(PlaceState::Held), 0);
    assert_eq!(ledger.space().count(PlaceState::Taken), 2);
    let session = ledger.begin().expect("a session");
    assert!(matches!(
        ledger.prepare(
            SessionId(u64::MAX),
            &WriteBack::new(version(5), Counter::NONE)
        ),
        Err(Error::NoSession)
    ));
    assert!(ledger
        .prepare(session, &WriteBack::new(version(6), ahead))
        .is_ok());
}

#[test]
fn a_table_whose_lower_range_has_no_page_is_given_its_filler_by_the_next_write_back() {
    // A table made directly in the state that the format does not write:
    // a page beyond the border of a directory range, and no page of the
    // store's own in the range below.
    let empty = Table::empty(Arc::default());
    let mut edit = Edit::of(&empty);
    let mut space = Space::new(Place::MAX_INDEX);
    for (number, at) in [(5, 1), (RANGE + 7, 2)] {
        edit.set(page(number), Some(place(at)));
        (space.change(place(at), PlaceState::Free, PlaceState::Taken)).expect("a free place");
    }
    let table = edit.finish(empty.head(), Arc::from([]), 0);
    let mut ledger =
        Ledger::new(Rules::ALL, space, table, Vec::new(), Vec::new()).expect("a ledger");
    let nothing = WriteBack::new(version(0), Counter::NONE);
    assert_eq!(ledger.fillers(&nothing), (vec![page(RANGE)], vec![]));

    // The write-back writes it at a place of its own, in its record.
    let session = ledger.begin().expect("a session");
    let at = ledger.place(session).expect("a place");
    let prepared =
        (ledger.prepare_with(session, &nothing, &[(page(RANGE), at)], &[])).expect("a write-back");
    assert_eq!(
        prepared.pages,
        [PagePlace {
            page: page(RANGE),
            place: Some(at)
        }]
    );
    ledger.recorded(session, prepared).expect("a record");
    ledger.hand_over().expect("a hand-over");
    assert_eq!(ledger.latest().place(page(RANGE)), Some(at));
    assert_eq!(ledger.fillers(&nothing), (vec![], vec![]));

    // No session is given the number, below the border or beyond it, and
    // a filler that the store was not given a place for is refused.
    let session = ledger.begin().expect("a session");
    ledger.begin_numbers_at(page(RANGE - 1));
    assert_eq!(ledger.number(session).expect("a number"), page(RANGE - 1));
    assert_eq!(ledger.number(session).expect("a number"), page(RANGE + 1));
    assert_eq!(
        refusal(ledger.prepare_with(session, &nothing, &[(page(2 * RANGE), place(900))], &[])),
        Refusal::ForeignPlace { place: place(900) }
    );
    assert_eq!(
        refusal(ledger.prepare_with(session, &nothing, &[], &[page(2 * RANGE)])),
        Refusal::ForeignPage {
            page: page(2 * RANGE)
        }
    );

    // The page beyond the border is given up: the filler goes with it,
    // in the same record, and its place is free after the hand-over.
    let mut gone = WriteBack::new(version(0), Counter::NONE);
    gone.give_up(page(RANGE + 7));
    assert_eq!(ledger.fillers(&gone), (vec![], vec![page(RANGE)]));
    let prepared =
        (ledger.prepare_with(session, &gone, &[], &[page(RANGE)])).expect("a write-back");
    assert_eq!(prepared.freed, [place(2), at]);
    ledger.recorded(session, prepared).expect("a record");
    ledger.hand_over().expect("a hand-over");
    assert_eq!(ledger.latest().numbers().collect::<Vec<_>>(), [page(5)]);
    assert_eq!(ledger.space().state(at), PlaceState::Free);
}

#[test]
fn a_pin_that_finds_no_place_for_its_table_leaves_the_places_as_they_were() {
    // One file of four places with three pages, and every other file
    // full: one place is left, and the table of a pin needs two.
    let empty = Table::empty(Arc::default());
    let mut edit = Edit::of(&empty);
    let mut space = Space::new(4);
    for index in 1..=3 {
        edit.set(page(index), Some(place(index)));
        (space.change(place(index), PlaceState::Free, PlaceState::Taken)).expect("a free place");
    }
    for file in 2..=Place::MAX_FILE {
        for index in 1..=4 {
            let at = Place::new(file, index).expect("a place");
            (space.change(at, PlaceState::Free, PlaceState::Taken)).expect("a free place");
        }
    }
    let table = edit.finish(empty.head(), Arc::from([]), 0);
    let mut ledger =
        Ledger::new(Rules::ALL, space, table, Vec::new(), Vec::new()).expect("a ledger");
    let taken = ledger.space().count(PlaceState::Taken);
    let latest = ledger.latest();
    assert!(matches!(ledger.lay_out_pin(&latest), Err(Error::NoPlace)));
    assert_eq!(state(&ledger, 4), PlaceState::Free);
    assert_eq!(ledger.space().count(PlaceState::Taken), taken);
    assert_eq!(ledger.pins().count(), 0);

    // The place is there for whoever asks next.
    let session = ledger.begin().expect("a session");
    assert_eq!(ledger.place(session).expect("a place"), place(4));
}

#[test]
fn a_ledger_that_is_opened_holds_what_the_log_adopted() {
    // What a recovery finds: the table and the places as the journal left
    // them, and two pages that commits above the covered one adopted.
    let adoptions = vec![
        (
            version(4),
            Adopted {
                page: page(1),
                place: place(1),
            },
        ),
        (
            version(5),
            Adopted {
                page: page(2),
                place: place(2),
            },
        ),
    ];
    let space = Space::new(Place::MAX_INDEX);
    let mut ledger = Ledger::new(
        Rules::ALL,
        space,
        Table::empty(Arc::default()),
        adoptions,
        Vec::new(),
    )
    .expect("a ledger");
    assert_eq!(ledger.latest().len(), 2);
    assert_eq!(ledger.latest().place(page(2)), Some(place(2)));
    assert_eq!(
        (state(&ledger, 1), state(&ledger, 2)),
        (PlaceState::Held, PlaceState::Held)
    );
    let session = ledger.begin().expect("a session");
    assert_eq!(ledger.place(session).expect("a place"), place(3));
    assert_eq!(ledger.number(session).expect("a number"), page(3));

    // A place that the journal has as taken cannot be adopted.
    let mut space = Space::new(Place::MAX_INDEX);
    space
        .change(place(1), PlaceState::Free, PlaceState::Taken)
        .expect("free");
    let taken = vec![(
        version(4),
        Adopted {
            page: page(1),
            place: place(1),
        },
    )];
    assert!(matches!(
        Ledger::new(
            Rules::ALL,
            space,
            Table::empty(Arc::default()),
            taken,
            Vec::new()
        ),
        Err(Error::Misplaced(_))
    ));
}

// The account of whole lives.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

/// One step of a life of the store. Each is meant by what the store holds
/// when it is made, so that a sequence with steps taken out is a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// A commit that adopts nothing.
    Commit,
    /// A write-back of the commits up to `lag` below the newest: `rewrite`
    /// pages are written again, `new` are new, `give_up` are given up, and
    /// `spare` places are taken and not written.
    WriteBack {
        lag: u8,
        rewrite: u8,
        new: u8,
        give_up: u8,
        spare: u8,
        pick: u8,
    },
    /// The hand-over of a write-back that was recorded.
    HandOver,
    /// A load begins: it writes `pages` pages and takes `spare` places
    /// more.
    Load { pages: u8, spare: u8 },
    /// A commit adopts the pages of the load that began `which` loads ago.
    Adopt { which: u8 },
    /// The load that began `which` loads ago is dropped.
    DropLoad { which: u8 },
    /// The newest state of the table is held.
    Hold,
    /// A held state is let go of.
    Release { which: u8 },
    /// A pin is made of a held state, or of the newest where none is
    /// held.
    Pin { which: u8 },
    /// A pin is released.
    Unpin { which: u8 },
    /// Holes are made of up to `most` free places.
    Punch { most: u8 },
}

fn steps(seed: u64, count: usize) -> Vec<Step> {
    let mut rng = Rng(seed);
    (0..count)
        .map(|_| match rng.below(22) {
            0 => Step::Commit,
            1..=5 => Step::WriteBack {
                lag: rng.below(3) as u8,
                rewrite: rng.below(4) as u8,
                new: rng.below(3) as u8,
                give_up: rng.below(2) as u8,
                spare: rng.below(2) as u8,
                pick: rng.below(251) as u8,
            },
            6 | 7 => Step::HandOver,
            8 | 9 => Step::Load {
                pages: 1 + rng.below(3) as u8,
                spare: rng.below(2) as u8,
            },
            10 | 11 => Step::Adopt {
                which: rng.below(3) as u8,
            },
            12 => Step::DropLoad {
                which: rng.below(3) as u8,
            },
            13 | 14 => Step::Hold,
            15 => Step::Release {
                which: rng.below(5) as u8,
            },
            16 | 17 => Step::Pin {
                which: rng.below(5) as u8,
            },
            18 | 19 => Step::Unpin {
                which: rng.below(3) as u8,
            },
            _ => Step::Punch {
                most: 1 + rng.below(6) as u8,
            },
        })
        .collect()
}

type Pages = BTreeMap<PageNumber, Place>;

/// A load in flight, as the test made it: its session, the pages it wrote
/// and the places it was given.
struct Loading {
    session: SessionId,
    wrote: Vec<(PageNumber, Place)>,
    given: Vec<Place>,
}

/// A write-back that was recorded and not handed over, as the test made
/// it.
struct Recorded {
    covers: u64,
    images: Vec<(PageNumber, Place)>,
    given_up: Vec<PageNumber>,
}

/// A pin as the test made it: its id, the state it holds as it was when
/// the pin was made, and the places that the pages of its table took.
struct Pinning {
    id: u64,
    table: Arc<Table>,
    pages: Pages,
    own: Vec<Place>,
}

/// The ledger beside an account that the test keeps by itself, from the
/// numbers and the places it was given and from what it asked to be done
/// with them, and never from the lists that the ledger makes for a
/// record: the newest state of the table, the table as the records left
/// it, which is what an open after a crash makes, the pages that commits
/// adopted, the loads in flight and the states that are held.
struct World {
    ledger: Ledger,
    version: u64,
    covered: u64,
    newest: Pages,
    recorded: Pages,
    adopted: Vec<(u64, PageNumber, Place)>,
    pending: Option<Recorded>,
    loads: Vec<Loading>,
    held: Vec<(Arc<Table>, Pages)>,
    pins: Vec<Pinning>,
    next_pin: u64,
    /// What the pins took back and what their releases freed beside their
    /// own pages, counted.
    taken_back: usize,
    freed_by_release: usize,
    /// The holes that were made, and those of them that were given out
    /// afterwards.
    punched: BTreeSet<Place>,
    holes: usize,
    holes_given_out: usize,
}

fn told(error: Error) -> String {
    error.to_string()
}

impl World {
    fn new(rules: Rules) -> Self {
        Self {
            ledger: ledger(rules),
            version: 0,
            covered: 0,
            newest: Pages::new(),
            recorded: Pages::new(),
            adopted: Vec::new(),
            pending: None,
            loads: Vec::new(),
            held: Vec::new(),
            pins: Vec::new(),
            next_pin: 0,
            taken_back: 0,
            freed_by_release: 0,
            punched: BTreeSet::new(),
            holes: 0,
            holes_given_out: 0,
        }
    }

    /// Holds a place that was given out, to a session that was given
    /// `own` before or to the table of a pin, against the account: when a
    /// place is given out, nothing names it.
    fn given_out(&mut self, place: Place, own: &[Place]) -> Result<Place, String> {
        if self.punched.remove(&place) {
            self.holes_given_out += 1;
        }
        self.unnamed(place, own, "given out")
    }

    /// Holds a place that is about to be used, `how`, against the
    /// account: nothing names it.
    fn unnamed(&self, place: Place, own: &[Place], how: &str) -> Result<Place, String> {
        let names = |pages: &Pages| pages.values().any(|at| *at == place);
        let given = |loading: &Loading| loading.given.contains(&place);
        let pinned = |pin: &Pinning| names(&pin.pages) || pin.own.contains(&place);
        let why = if names(&self.newest) {
            "the newest state of the table names it"
        } else if self.held.iter().any(|(_, then)| names(then)) {
            "a held state of the table names it"
        } else if names(&self.recorded) {
            "a record names it"
        } else if self.pins.iter().any(pinned) {
            "a pin holds it"
        } else if self.loads.iter().any(given) {
            "a load in flight was given it"
        } else if own.contains(&place) {
            "its session was given it before"
        } else {
            return Ok(place);
        };
        Err(format!("{place:?} was {how} and {why}"))
    }

    /// Asks the ledger for a place for `session`, which was given `own`
    /// before.
    fn place(&mut self, session: SessionId, own: &[Place]) -> Result<Place, String> {
        let place = self.ledger.place(session).map_err(told)?;
        self.given_out(place, own)
    }

    /// Whether something that a crash keeps names `page` at `place`: the
    /// records, or the table of a pin.
    fn durable(&self, page: PageNumber, place: Place) -> bool {
        self.recorded.get(&page) == Some(&place)
            || (self.pins.iter()).any(|pin| pin.pages.get(&page) == Some(&place))
    }

    fn hand_over(&mut self) -> Result<(), String> {
        let Some(recorded) = self.pending.take() else {
            return Ok(());
        };
        self.ledger.hand_over().map_err(told)?;
        for (page, place) in recorded.images {
            self.newest.insert(page, place);
        }
        for page in recorded.given_up {
            self.newest.remove(&page);
        }
        self.covered = recorded.covers;
        Ok(())
    }

    fn apply(&mut self, step: Step) -> Result<(), String> {
        match step {
            Step::Commit => self.version += 1,
            Step::WriteBack {
                lag,
                rewrite,
                new,
                give_up,
                spare,
                pick,
            } => {
                self.hand_over()?;
                let covers = self
                    .version
                    .saturating_sub(u64::from(lag))
                    .max(self.covered);
                let later: BTreeSet<PageNumber> = (self.adopted.iter())
                    .filter(|(at, ..)| *at > covers)
                    .map(|(_, page, _)| *page)
                    .collect();
                let mut own: Vec<PageNumber> = (self.newest.keys().copied())
                    .filter(|page| !later.contains(page))
                    .collect();
                if !own.is_empty() {
                    let turn = usize::from(pick) % own.len();
                    own.rotate_left(turn);
                }
                let rewrite = usize::from(rewrite).min(own.len());
                let give_up = usize::from(give_up).min(own.len() - rewrite);
                let session = self.ledger.begin().map_err(told)?;
                let mut taken = Vec::new();
                let mut value = WriteBack::new(version(covers), Counter::NONE);
                let mut made = Recorded {
                    covers,
                    images: Vec::new(),
                    given_up: own[rewrite..rewrite + give_up].to_vec(),
                };
                for &page in &own[..rewrite] {
                    let at = self.place(session, &taken)?;
                    taken.push(at);
                    value.image(page, at, image(page, at));
                    made.images.push((page, at));
                }
                for _ in 0..new {
                    let page = self.ledger.number(session).map_err(told)?;
                    let at = self.place(session, &taken)?;
                    taken.push(at);
                    value.image(page, at, image(page, at));
                    made.images.push((page, at));
                }
                for &page in &made.given_up {
                    value.give_up(page);
                }
                for _ in 0..spare {
                    let at = self.place(session, &taken)?;
                    taken.push(at);
                }
                // What the record has to say, from what was asked for.
                let mut adopted: Vec<(PageNumber, Place)> = (self.adopted.iter())
                    .filter(|(at, ..)| *at <= covers)
                    .map(|(_, page, place)| (*page, *place))
                    .collect();
                adopted.sort_unstable();
                let mut pages: Vec<(PageNumber, Option<Place>)> = (made.images.iter())
                    .map(|(page, place)| (*page, Some(*place)))
                    .chain(made.given_up.iter().map(|page| (*page, None)))
                    .collect();
                pages.sort_unstable();
                // A place that the table of a pin names is not freed.
                let pinned = |page: &PageNumber, place: &Place| {
                    (self.pins.iter()).any(|pin| pin.pages.get(page) == Some(place))
                };
                let mut freed: Vec<Place> = (pages.iter())
                    .filter_map(|(page, _)| Some((page, self.newest.get(page)?)))
                    .filter(|(page, place)| !pinned(page, place))
                    .map(|(_, place)| *place)
                    .collect();
                freed.sort_unstable();

                let prepared = self.ledger.prepare(session, &value).map_err(told)?;
                let said_adopted: Vec<_> = (prepared.adopted.iter())
                    .map(|adopted| (adopted.page, adopted.place))
                    .collect();
                let said_pages: Vec<_> = (prepared.pages.iter())
                    .map(|page| (page.page, page.place))
                    .collect();
                if said_adopted != adopted || said_pages != pages || prepared.freed != freed {
                    return Err(format!(
                        "the record of the write-back names {said_adopted:?}, {said_pages:?} and \
                         {:?}; it was asked for {adopted:?}, {pages:?} and {freed:?}",
                        prepared.freed
                    ));
                }
                self.ledger.recorded(session, prepared).map_err(told)?;
                self.recorded.extend(adopted);
                for (page, place) in pages {
                    match place {
                        Some(place) => self.recorded.insert(page, place),
                        None => self.recorded.remove(&page),
                    };
                }
                self.adopted.retain(|(at, ..)| *at > covers);
                self.pending = Some(made);
            }
            Step::HandOver => self.hand_over()?,
            Step::Load { pages, spare } => {
                let session = self.ledger.begin().map_err(told)?;
                let mut loading = Loading {
                    session,
                    wrote: Vec::new(),
                    given: Vec::new(),
                };
                for _ in 0..pages {
                    let page = self.ledger.number(session).map_err(told)?;
                    let at = self.place(session, &loading.given)?;
                    loading.given.push(at);
                    self.ledger.wrote(session, page, at).map_err(told)?;
                    loading.wrote.push((page, at));
                }
                for _ in 0..spare {
                    let at = self.place(session, &loading.given)?;
                    loading.given.push(at);
                }
                self.loads.push(loading);
            }
            Step::Adopt { which } => {
                if let Some(loading) = self.load(which) {
                    self.version += 1;
                    self.ledger
                        .adopt(loading.session, version(self.version))
                        .map_err(told)?;
                    for (page, place) in loading.wrote {
                        self.adopted.push((self.version, page, place));
                        self.newest.insert(page, place);
                    }
                }
            }
            Step::DropLoad { which } => {
                if let Some(loading) = self.load(which) {
                    self.ledger.drop_session(loading.session).map_err(told)?;
                }
            }
            Step::Hold => self.held.push((self.ledger.latest(), self.newest.clone())),
            Step::Release { which } => {
                if !self.held.is_empty() {
                    let at = usize::from(which) % self.held.len();
                    self.held.remove(at);
                    self.ledger.released().map_err(told)?;
                }
            }
            Step::Pin { which } => {
                let (table, then) = match self.held.is_empty() {
                    true => (self.ledger.latest(), self.newest.clone()),
                    false => {
                        let (table, then) = &self.held[usize::from(which) % self.held.len()];
                        (Arc::clone(table), then.clone())
                    }
                };
                // What the pin has to take back, from what was asked for:
                // each place of its state that nothing a crash keeps
                // names.
                let mut back: Vec<Place> = (then.iter())
                    .filter(|(page, place)| !self.durable(**page, **place))
                    .map(|(_, place)| *place)
                    .collect();
                back.sort_unstable();
                let plan = self.ledger.lay_out_pin(&table).map_err(told)?;
                let own: Vec<Place> = plan.lies.places().collect();
                for (at, &place) in own.iter().enumerate() {
                    self.given_out(place, &own[..at])?;
                }
                if own.len() != plan.pages.len() {
                    return Err("the table of a pin shares a page".to_owned());
                }
                if plan.taken_back != back {
                    return Err(format!(
                        "the pin takes {:?} back; it was asked for {back:?}",
                        plan.taken_back
                    ));
                }
                self.next_pin += 1;
                let id = self.next_pin;
                (self.ledger.pin_made(id, Arc::clone(&table), &plan)).map_err(told)?;
                self.taken_back += back.len();
                self.pins.push(Pinning {
                    id,
                    table,
                    pages: then,
                    own,
                });
            }
            Step::Unpin { which } => {
                if !self.pins.is_empty() {
                    let at = usize::from(which) % self.pins.len();
                    let pin = self.pins.remove(at);
                    // What its release has to free, from what was asked
                    // for: the pages of its table, and each place of its
                    // state that nothing else a crash keeps names.
                    let alone: Vec<Place> = (pin.pages.iter())
                        .filter(|(page, place)| !self.durable(**page, **place))
                        .map(|(_, place)| *place)
                        .collect();
                    let mut freed: Vec<Place> = pin.own.iter().chain(&alone).copied().collect();
                    freed.sort_unstable();
                    let said = self.ledger.release_plan(pin.id).map_err(told)?;
                    if said != freed {
                        return Err(format!(
                            "the release of a pin frees {said:?}; it was asked for {freed:?}"
                        ));
                    }
                    self.ledger.pin_released(pin.id, &said).map_err(told)?;
                    self.freed_by_release += alone.len();
                    // The test's own hold on the state ends too.
                    drop(pin);
                    self.ledger.released().map_err(told)?;
                }
            }
            Step::Punch { most } => {
                let (reserved, others) =
                    (self.ledger.reserve_holes(usize::from(most))).map_err(told)?;
                // A place is punched where it may be written: nothing
                // names it, and it was not punched since it was given out
                // last.
                for &place in reserved.iter().chain(&others) {
                    self.unnamed(place, &[], "punched")?;
                    if !self.punched.insert(place) {
                        return Err(format!("{place:?} was punched twice"));
                    }
                }
                self.holes += reserved.len();
                (self.ledger.holes_made(&reserved, reserved.len())).map_err(told)?;
            }
        }
        Ok(())
    }

    fn load(&mut self, which: u8) -> Option<Loading> {
        let count = self.loads.len();
        let at = count.checked_sub(1 + usize::from(which) % count.max(1))?;
        Some(self.loads.remove(at))
    }

    /// What must hold after every step.
    fn check(&self) -> Result<(), String> {
        let space = self.ledger.space();
        // The newest state of the table is the one that was asked for, and
        // a state that is held is as it was when it was taken.
        let latest: Pages = self.ledger.latest().pages().collect();
        if latest != self.newest {
            return Err(format!(
                "the newest state of the table is {latest:?}; it was asked for {:?}",
                self.newest
            ));
        }
        for (table, then) in &self.held {
            if table.pages().collect::<Pages>() != *then {
                return Err("a held state of the table changed".to_owned());
            }
        }
        for pin in &self.pins {
            if pin.table.pages().collect::<Pages>() != pin.pages {
                return Err("the state of a pin changed".to_owned());
            }
        }
        let standing: Vec<u64> = self.pins.iter().map(|pin| pin.id).collect();
        let mut said: Vec<u64> = self.ledger.pins().collect();
        said.sort_unstable();
        let mut asked = standing.clone();
        asked.sort_unstable();
        if said != asked {
            return Err(format!(
                "the pins {said:?} stand; {asked:?} were made and not released"
            ));
        }
        // No two pages of a state lie at one place.
        let places: BTreeSet<Place> = self.newest.values().copied().collect();
        if places.len() != self.newest.len() {
            return Err("two pages of the newest state lie at one place".to_owned());
        }
        // Every place that something names, and why.
        let mut named: BTreeMap<Place, &str> = BTreeMap::new();
        for pages in self.held.iter().map(|(_, then)| then).chain([&self.newest]) {
            for &place in pages.values() {
                named.insert(place, "a state of the table names it");
            }
        }
        let mut given = BTreeSet::new();
        for loading in &self.loads {
            for &(_, place) in &loading.wrote {
                named.insert(place, "a load wrote it");
            }
            given.extend(loading.given.iter().copied());
        }
        let mut taken: BTreeSet<Place> = self.recorded.values().copied().collect();
        if taken.len() != self.recorded.len() {
            return Err("the records name one place for two pages".to_owned());
        }
        // What a crash keeps: the records, and the pins with the pages
        // of their tables.
        for pin in &self.pins {
            for &place in pin.pages.values() {
                named.insert(place, "the table of a pin names it");
                taken.insert(place);
            }
            for &place in &pin.own {
                if !taken.insert(place) {
                    return Err(format!(
                        "{place:?} holds a page of a pin's table and is named"
                    ));
                }
                named.insert(place, "the table of a pin lies in it");
            }
        }
        for (&place, why) in &named {
            if space.state(place) == PlaceState::Free {
                return Err(format!("{place:?} is free and named: {why}"));
            }
        }
        for &place in &given {
            if space.state(place) == PlaceState::Free {
                return Err(format!(
                    "{place:?} is free and a load in flight was given it"
                ));
            }
        }
        let extent = space.extent(1);
        for index in 1..=extent {
            let place = place(index);
            let state = space.state(place);
            if (state == PlaceState::Taken) != taken.contains(&place) {
                return Err(format!(
                    "{place:?} is {state}; the records {} it",
                    if taken.contains(&place) {
                        "name"
                    } else {
                        "do not name"
                    }
                ));
            }
            if state == PlaceState::Held && !named.contains_key(&place) && !given.contains(&place) {
                return Err(format!(
                    "{place:?} is held and nothing names it: it is lost"
                ));
            }
        }
        if let Some(beyond) = taken.iter().find(|place| place.index() > extent) {
            return Err(format!(
                "the records name {beyond:?}, which the account has as free"
            ));
        }
        Ok(())
    }
}

/// Runs `steps` and says after which step what did not hold.
fn run(steps: &[Step], rules: Rules) -> Result<(), (usize, String)> {
    let mut world = World::new(rules);
    for (at, &step) in steps.iter().enumerate() {
        world.apply(step).map_err(|error| (at, error))?;
        world.check().map_err(|error| (at, error))?;
    }
    // At the end every load is dropped, every held state is let go of and
    // the last write-back is handed over: then no place is held but those
    // of the pages that were adopted and that no record covers.
    let end = steps.len();
    while let Some(loading) = world.loads.pop() {
        (world.ledger.drop_session(loading.session)).map_err(|error| (end, told(error)))?;
    }
    while !world.pins.is_empty() {
        (world.apply(Step::Unpin { which: 0 })).map_err(|error| (end, error))?;
        world.check().map_err(|error| (end, error))?;
    }
    world.held.clear();
    world.hand_over().map_err(|error| (end, error))?;
    world
        .ledger
        .released()
        .map_err(|error| (end, told(error)))?;
    world.check().map_err(|error| (end, error))?;
    let adopted = world.adopted.len() as u64;
    let held = world.ledger.space().count(PlaceState::Held);
    if held != adopted || world.ledger.blocked() != 0 {
        return Err((
            end,
            format!("at the end {held} places are held, and {adopted} pages are adopted and not covered"),
        ));
    }
    Ok(())
}

/// The shortest sequence found that still fails, by taking steps out.
fn shrink(mut steps: Vec<Step>, rules: Rules) -> Vec<Step> {
    let mut chunk = steps.len().div_ceil(2).max(1);
    loop {
        let mut at = 0;
        let mut shorter = false;
        while at < steps.len() {
            let mut without = steps.clone();
            without.drain(at..(at + chunk).min(steps.len()));
            if run(&without, rules).is_err() {
                steps = without;
                shorter = true;
            } else {
                at += chunk;
            }
        }
        if chunk == 1 && !shorter {
            return steps;
        }
        chunk = chunk.div_ceil(2).max(1);
    }
}

const SEEDS: u64 = 400;
const STEPS: usize = 80;

#[test]
fn no_place_is_both_free_and_named_and_none_is_lost() {
    let mut write_backs = 0;
    let mut blocked = 0;
    let (mut pins, mut taken_back, mut freed_by_release) = (0, 0, 0);
    let (mut holes, mut holes_given_out) = (0, 0);
    for seed in 0..SEEDS {
        let steps = steps(seed, STEPS);
        if let Err((at, error)) = run(&steps, Rules::ALL) {
            let short = shrink(steps, Rules::ALL);
            let failure = run(&short, Rules::ALL).expect_err("the shrunk sequence fails");
            panic!("seed {seed}, step {at}: {error}\nshrunk to {short:?}: {failure:?}");
        }
        // What the runs met, so that "nothing failed" is not said of runs
        // in which the thing never happened.
        let mut world = World::new(Rules::ALL);
        for &step in &steps {
            world.apply(step).expect("the run passed");
            write_backs += usize::from(matches!(step, Step::WriteBack { .. }));
            blocked += world.ledger.blocked();
        }
        pins += world.next_pin;
        taken_back += world.taken_back;
        freed_by_release += world.freed_by_release;
        holes += world.holes;
        holes_given_out += world.holes_given_out;
    }
    eprintln!(
        "{SEEDS} seeds of {STEPS} steps: {write_backs} write-backs, {blocked} times a held state \
         kept a place, {pins} pins that took {taken_back} places back and whose releases freed \
         {freed_by_release} places beside the pages of their tables, {holes} holes of which \
         {holes_given_out} were given out again"
    );
    assert!(holes > 2_000, "{holes} holes");
    assert!(
        holes_given_out > 1_000,
        "{holes_given_out} holes given out again"
    );
    assert!(write_backs > 5_000, "{write_backs} write-backs");
    assert!(blocked > 5_000, "{blocked} times a held state kept a place");
    assert!(pins > 2_000, "{pins} pins");
    assert!(taken_back > 500, "{taken_back} places taken back");
    assert!(
        freed_by_release > 500,
        "{freed_by_release} places freed by a release"
    );
}

#[test]
fn a_ledger_that_does_not_keep_a_rule_is_found_out() {
    // Which check a run without a rule fails first depends on the
    // sequence. A place that is free too early is met where it is free and
    // named, for one, or where it is given out again, or by the ledger's
    // own account when a step finds it in another state than it left it
    // in. That the rule is what a run fails for is held by the same
    // sequence with the rule kept, which passes: every seed does in the
    // test above, and the shrunk sequence does here. What the lack of each
    // rule looks like is held by a sequence of its own, in the test below.
    for rule in [
        Rule::HeldTables,
        Rule::Reserved,
        Rule::FreePlaces,
        Rule::PinnedKept,
        Rule::TakenBack,
        Rule::ReleaseAlone,
        Rule::PunchFree,
    ] {
        let rules = Rules::ALL.without(rule);
        let mut found = 0;
        let mut shortest: Option<Vec<Step>> = None;
        for seed in 0..SEEDS {
            let steps = steps(seed, STEPS);
            if run(&steps, rules).is_ok() {
                continue;
            }
            found += 1;
            if shortest.is_none() {
                let short = shrink(steps, rules);
                let (_, failure) = run(&short, rules).expect_err("the shrunk sequence fails");
                assert_eq!(run(&short, Rules::ALL), Ok(()), "{rule}: {short:?}");
                eprintln!("{rule} out: the first failing seed shrinks to {short:?}: {failure}");
                shortest = Some(short);
            }
        }
        let shortest = shortest.unwrap_or_else(|| panic!("{rule}: no seed found it"));
        eprintln!("{rule} out: {found} of {SEEDS} seeds fail");
        assert!(
            found >= SEEDS / 4,
            "{rule}: {found} of {SEEDS} seeds found it"
        );
        assert!(
            shortest.len() <= 8,
            "{rule}: shrunk to {} steps: {shortest:?}",
            shortest.len()
        );
    }
}

#[test]
fn the_lack_of_each_rule_fails_a_sequence_of_its_own() {
    let write = |rewrite, new| Step::WriteBack {
        lag: 0,
        rewrite,
        new,
        give_up: 0,
        spare: 0,
        pick: 0,
    };
    let load = Step::Load { pages: 1, spare: 0 };
    let pin = Step::Pin { which: 0 };
    for (rule, steps, at, failure) in [
        // A page is written again. The state that has it at its first
        // place is held once that write-back is recorded and before it is
        // handed over: the hand-over frees that place.
        (
            Rule::HeldTables,
            vec![write(0, 1), write(1, 0), Step::Hold, Step::HandOver],
            3,
            "file#1@1 is free and named: a state of the table names it",
        ),
        // The place a load is given is not kept for it.
        (
            Rule::Reserved,
            vec![load],
            0,
            "file#1@1 is free and named: a load wrote it",
        ),
        // A load is given the place of a page that a record names.
        (
            Rule::FreePlaces,
            vec![write(0, 1), load],
            1,
            "file#1@1 was given out and a record names it",
        ),
        // A page that the table of a pin names is written again: the
        // record of that write-back frees the place it had.
        (
            Rule::PinnedKept,
            vec![write(0, 1), Step::HandOver, pin, write(1, 0)],
            3,
            "the record of the write-back names [], [(page#1, Some(file#1@4))] and [file#1@1]; \
             it was asked for [], [(page#1, Some(file#1@4))] and []",
        ),
        // A pin is made of a held state that names a place which a record
        // freed since: its record takes nothing back.
        (
            Rule::TakenBack,
            vec![
                write(0, 1),
                Step::HandOver,
                Step::Hold,
                write(1, 0),
                Step::HandOver,
                pin,
            ],
            5,
            "the pin takes [] back; it was asked for [file#1@1]",
        ),
        // A pin of the newest state is released: its record frees the
        // place of a page that the records still name.
        (
            Rule::ReleaseAlone,
            vec![write(0, 1), Step::HandOver, pin, Step::Unpin { which: 0 }],
            3,
            "the release of a pin frees [file#1@1, file#1@2, file#1@3]; it was asked for \
             [file#1@2, file#1@3]",
        ),
        // A load in flight has written a place: it is punched.
        (
            Rule::PunchFree,
            vec![load, Step::Punch { most: 1 }],
            1,
            "file#1@1 was punched and a load in flight was given it",
        ),
    ] {
        assert_eq!(run(&steps, Rules::ALL), Ok(()), "{rule}");
        assert_eq!(
            run(&steps, Rules::ALL.without(rule)),
            Err((at, failure.to_owned())),
            "{rule}"
        );
    }
}
