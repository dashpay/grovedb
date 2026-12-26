//! Recovery: a record is applied only where it fits the table before it.

use std::sync::Arc;

use lignin_format::{
    v2::{Adopted, Counter, Epoch, Identity, PageNumber, PagePlace, Place},
    CommitVersion,
};

use super::apply;
use crate::v2::{
    error::Error,
    journal::Recorded,
    table::{Edit, Head, Table},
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

fn counter(raw: u64) -> Counter {
    Counter::at(Identity::new(raw).expect("an identity"))
}

/// The table of the epoch 3, which covers the commit 20: the pages 1, 2
/// and 3 at the places 11, 12 and 13.
fn table() -> Table {
    let empty = Table::empty(Arc::default());
    let mut edit = Edit::of(&empty);
    for number in 1..=3 {
        edit.set(page(number), Some(place(10 + number)));
    }
    let head = Head {
        epoch: Epoch::new(3),
        covers: version(20),
        counter: counter(500),
        flat_root: None,
    };
    edit.finish(head, Arc::from([]), 0)
}

/// A record that fits it: page 2 written again at the place 30, page 3
/// given up, and page 9 adopted at the place 40.
fn record() -> Recorded {
    Recorded {
        epoch: Epoch::new(4),
        covers: version(22),
        counter: counter(520),
        flat_root: Some(page(1)),
        pages: vec![
            PagePlace {
                page: page(2),
                place: Some(place(30)),
            },
            PagePlace {
                page: page(3),
                place: None,
            },
        ],
        freed: vec![place(12), place(13)],
        adopted: vec![Adopted {
            page: page(9),
            place: place(40),
        }],
        moved: Vec::new(),
    }
}

fn damaged(table: &Table, record: &Recorded) -> &'static str {
    match apply(table, record, 1) {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_record_that_fits_makes_the_table_of_its_epoch() {
    let after = apply(&table(), &record(), 1).expect("the table of the epoch");
    assert_eq!(
        after.pages().collect::<Vec<_>>(),
        [
            (page(1), place(11)),
            (page(2), place(30)),
            (page(9), place(40))
        ]
    );
    let head = after.head();
    assert_eq!(
        (head.epoch, head.covers, head.counter, head.flat_root),
        (Epoch::new(4), version(22), counter(520), Some(page(1)))
    );
    // A record that covers nothing new and writes nothing fits as well.
    let nothing = Recorded {
        covers: version(20),
        counter: counter(500),
        flat_root: None,
        pages: Vec::new(),
        freed: Vec::new(),
        adopted: Vec::new(),
        ..record()
    };
    let same = apply(&table(), &nothing, 1).expect("the table of the epoch");
    assert_eq!(same.pages().count(), 3);
}

#[test]
fn a_record_that_does_not_follow_the_one_before_it_is_damage() {
    let table = table();
    for epoch in [3, 5] {
        let other = Recorded {
            epoch: Epoch::new(epoch),
            ..record()
        };
        assert!(
            damaged(&table, &other).contains("the epoch after"),
            "{epoch}"
        );
    }
    let back = Recorded {
        covers: version(19),
        ..record()
    };
    assert!(damaged(&table, &back).contains("below the one before"));
    let back = Recorded {
        counter: counter(499),
        ..record()
    };
    assert!(damaged(&table, &back).contains("below the one before"));
}

#[test]
fn a_record_frees_exactly_the_places_that_its_pages_left() {
    let table = table();
    // A place too few, a place too many, and another place.
    for freed in [
        vec![place(12)],
        vec![place(11), place(12), place(13)],
        vec![place(12), place(14)],
    ] {
        let other = Recorded { freed, ..record() };
        assert!(damaged(&table, &other).contains("frees other places"));
    }
    // A page that is given up and is not there.
    let mut other = record();
    other.pages.push(PagePlace {
        page: page(7),
        place: None,
    });
    assert!(damaged(&table, &other).contains("gives up a page"));
    // A root of the flat tree that the epoch has no page for.
    let other = Recorded {
        flat_root: Some(page(3)),
        ..record()
    };
    assert!(damaged(&table, &other).contains("a root of the flat tree"));
}

#[test]
fn an_adoption_is_nothing_new_only_where_number_and_place_agree_with_the_table() {
    let table = table();
    // The page is there at that place: the record changes nothing by it.
    let agrees = Recorded {
        adopted: vec![Adopted {
            page: page(1),
            place: place(11),
        }],
        ..record()
    };
    let after = apply(&table, &agrees, 1).expect("the table of the epoch");
    assert_eq!(after.place(page(1)), Some(place(11)));
    assert_eq!(after.pages().count(), 2);
    // The same number at another place.
    let elsewhere = Recorded {
        adopted: vec![Adopted {
            page: page(1),
            place: place(40),
        }],
        ..record()
    };
    assert!(damaged(&table, &elsewhere).contains("has at another place"));
}
