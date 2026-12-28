//! A base is laid out as pages and read back; its free map is what its
//! table and its own pages leave free.

use std::{cell::RefCell, collections::HashMap, sync::Arc};

use lignin_format::{
    v2::{
        manifest::{Base, Position},
        Counter, Epoch, Identity, Image, Moved, NodePlace, PageNumber, Place, Slot,
        FREE_MAP_PLACES, TABLE_ENTRIES,
    },
    CommitVersion, FileId,
};

use super::{
    check_free_map, lay_out, read_table, space_of, table_page_count, table_pages_at, take_places,
    Lies, OwnPage, ReadPlace,
};
use crate::v2::{
    error::Error,
    space::{PlaceState, Space},
    table::{Edit, Head, Table},
};

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn place(file: u8, index: u32) -> Place {
    Place::new(file, index).expect("a place")
}

const PER_PART: u32 = TABLE_ENTRIES as u32;

/// The places of a store in memory.
#[derive(Default)]
struct Disk {
    images: RefCell<HashMap<Place, Image>>,
}

impl Disk {
    fn write(&self, pages: &[OwnPage]) {
        for page in pages {
            self.images.borrow_mut().insert(page.place, page.image);
        }
    }
}

impl ReadPlace for Disk {
    fn read(&self, place: Place, image: &mut Image) -> Result<(), Error> {
        *image = self
            .images
            .borrow()
            .get(&place)
            .copied()
            .unwrap_or([0; 4096]);
        Ok(())
    }
}

fn head() -> Head {
    Head {
        epoch: Epoch::new(6),
        covers: CommitVersion::new(1_200).expect("a version"),
        counter: Counter::at(Identity::new(77).expect("an identity")),
        flat_root: Some(page(2)),
    }
}

/// A table of `pages`, each at its place, and the account in which those
/// places are taken.
fn table_of(pages: &[(u32, Place)], moved: &[Moved]) -> (Table, Space) {
    let mut edit = Edit::of(&Table::empty(Arc::default()));
    let mut space = Space::new(Place::MAX_INDEX);
    for &(number, at) in pages {
        edit.set(page(number), Some(at));
        space
            .change(at, PlaceState::Free, PlaceState::Taken)
            .expect("a free place");
    }
    (edit.finish(head(), Arc::from(moved), 0), space)
}

fn base_of(table: &Table, lies: &Lies) -> Base {
    let one = FileId::MIN;
    Base {
        epoch: table.head().epoch,
        covers: table.head().covers,
        counter: table.head().counter,
        flat_root: table.head().flat_root,
        pages: table.highest(),
        log: Position {
            file: one,
            offset: 64,
        },
        journal: Position {
            file: one,
            offset: 20,
        },
        directory: lies.directory.clone(),
        free_map: lies.free_map.clone(),
        moved: table.moved_nodes().to_vec(),
    }
}

/// The last place of each of `files` that the account has as taken.
fn extents(space: &Space, files: &[u8]) -> Vec<(u8, u32)> {
    files
        .iter()
        .map(|&file| (file, space.taken_extent(file)))
        .collect()
}

fn damaged(result: Result<impl std::fmt::Debug, Error>) -> &'static str {
    match result {
        Err(Error::Damaged { what }) => what,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_base_is_laid_out_and_read_back() {
    // Pages of three table pages, with numbers that are not in use
    // between them, and a node that the epoch's hand-over gave a place.
    let pages: Vec<(u32, Place)> = [1, 2, 5, PER_PART, PER_PART + 1, 2 * PER_PART + 9]
        .iter()
        .enumerate()
        .map(|(at, &number)| (number, place(1, 10 + at as u32)))
        .collect();
    let moved = [Moved {
        identity: Identity::new(40).expect("an identity"),
        place: NodePlace::new(page(5), Slot::MIN),
    }];
    let (table, mut space) = table_of(&pages, &moved);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    assert_eq!(lies.table.len(), 3);
    assert_eq!((lies.directory.len(), lies.free_map.len()), (1, 1));
    assert_eq!(
        own.len(),
        5,
        "three table pages, a directory page, a page of the free map"
    );
    // The pages of the base took the lowest free places, and each of them
    // is taken.
    let places: Vec<Place> = lies.places().collect();
    assert_eq!(
        places,
        (1..=5).map(|index| place(1, index)).collect::<Vec<_>>()
    );
    assert!(places
        .iter()
        .all(|at| space.state(*at) == PlaceState::Taken));

    let disk = Disk::default();
    disk.write(&own);
    let (read, read_lies) =
        read_table(&base_of(&table, &lies), &disk, Arc::default()).expect("the base");
    assert_eq!(
        read.pages().collect::<Vec<_>>(),
        table.pages().collect::<Vec<_>>()
    );
    assert_eq!(read.head(), table.head());
    assert_eq!(read.moved_nodes(), moved);
    assert_eq!(read_lies, lies);

    // The account made from what was read is the one the base was laid
    // out from, and the free map says the same.
    let again =
        space_of(&read, &read_lies, &[], &[(1, true)], Place::MAX_INDEX).expect("an account");
    assert_eq!(
        again.places(PlaceState::Taken).collect::<Vec<_>>(),
        space.places(PlaceState::Taken).collect::<Vec<_>>()
    );
    check_free_map(&again, &lies.free_map, &extents(&again, &[1]), &disk, true)
        .expect("the free map");
}

#[test]
fn a_store_with_no_page_has_a_base_of_no_page() {
    let (table, mut space) = table_of(&[], &[]);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    assert_eq!(lies, Lies::default());
    assert!(own.is_empty());
    let disk = Disk::default();
    let (read, read_lies) =
        read_table(&base_of(&table, &lies), &disk, Arc::default()).expect("the base");
    assert!(read.is_empty());
    assert_eq!(read_lies, lies);
    let space = space_of(&read, &read_lies, &[], &[], Place::MAX_INDEX).expect("an account");
    check_free_map(&space, &[], &[], &disk, true).expect("no free map");
}

#[test]
fn a_table_page_that_did_not_change_stays_where_it_lies() {
    let pages = [
        (1, place(1, 100)),
        (PER_PART + 1, place(1, 101)),
        (2 * PER_PART + 1, place(1, 102)),
    ];
    let (first, mut space) = table_of(&pages, &[]);
    let (lies, own) = lay_out(&first, &mut space, None).expect("a base");
    let disk = Disk::default();
    disk.write(&own);

    // The next epoch writes a page of the second table page again.
    let mut edit = Edit::of(&first);
    edit.set(page(PER_PART + 1), Some(place(1, 103)));
    let second = edit.finish(head(), Arc::from([]), 1);
    space
        .change(place(1, 103), PlaceState::Free, PlaceState::Taken)
        .expect("a free place");
    let (next, own) = lay_out(&second, &mut space, Some((&first, &lies))).expect("a base");
    assert_eq!(next.table[0], lies.table[0]);
    assert_ne!(next.table[1], lies.table[1]);
    assert_eq!(next.table[2], lies.table[2]);
    assert_eq!(
        own.len(),
        3,
        "one table page, the directory page, the page of the free map"
    );
    disk.write(&own);
    let (read, _) = read_table(&base_of(&second, &next), &disk, Arc::default()).expect("the base");
    assert_eq!(
        read.pages().collect::<Vec<_>>(),
        second.pages().collect::<Vec<_>>()
    );
}

#[test]
fn the_free_map_has_a_page_for_every_32672_places_of_each_file() {
    // Two files; the first has places taken beyond what one page of the
    // free map has bits for.
    let far = FREE_MAP_PLACES as u32 + 500;
    let pages = [(1, place(1, 3)), (2, place(1, far)), (3, place(2, 7))];
    let (table, mut space) = table_of(&pages, &[]);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    assert_eq!(
        lies.free_map.len(),
        3,
        "two pages for the first file, one for the second"
    );
    let disk = Disk::default();
    disk.write(&own);
    let (read, read_lies) =
        read_table(&base_of(&table, &lies), &disk, Arc::default()).expect("the base");
    let files = [(1, true), (2, true)];
    let again = space_of(&read, &read_lies, &[], &files, Place::MAX_INDEX).expect("an account");
    let extents = extents(&again, &[1, 2]);
    assert_eq!(extents, [(1, far), (2, 7)]);
    check_free_map(&again, &lies.free_map, &extents, &disk, true).expect("the free map");

    // A free map that has a page too few or too many for its files.
    let fewer = &lies.free_map[..2];
    assert!(damaged(check_free_map(&again, fewer, &extents, &disk, true)).contains("fewer pages"));
    let mut more = lies.free_map.clone();
    more.push(place(2, 99));
    assert!(damaged(check_free_map(&again, &more, &extents, &disk, true)).contains("more pages"));
    // The pages in another order are not the pages of their files.
    let mut turned = lies.free_map.clone();
    turned.swap(0, 2);
    assert!(matches!(
        check_free_map(&again, &turned, &extents, &disk, true),
        Err(Error::File(_))
    ));
}

#[test]
fn the_free_map_has_no_page_for_a_file_that_the_store_inherited() {
    // The pages of the table lie in a file that the store inherited: the
    // pages of its base go to a file of its own, and the map is of that
    // file alone.
    let mut edit = Edit::of(&Table::empty(Arc::default()));
    let mut space = Space::new(Place::MAX_INDEX);
    space.add_file(1, false);
    for (number, at) in [(1, place(1, 3)), (2, place(1, 9))] {
        edit.set(page(number), Some(at));
        space
            .change(at, PlaceState::Free, PlaceState::Taken)
            .expect("a free place");
    }
    let table = edit.finish(head(), Arc::from([]), 0);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    assert!(own.iter().all(|page| page.place.file() == 2));
    assert_eq!(lies.free_map.len(), 1);
    assert_eq!(space.files().collect::<Vec<_>>(), [(1, false), (2, true)]);

    let disk = Disk::default();
    disk.write(&own);
    let (read, read_lies) =
        read_table(&base_of(&table, &lies), &disk, Arc::default()).expect("the base");
    let files = [(1, false), (2, true)];
    let again = space_of(&read, &read_lies, &[], &files, Place::MAX_INDEX).expect("an account");
    let extents = extents(&again, &[2]);
    check_free_map(&again, &lies.free_map, &extents, &disk, true).expect("the free map");
}

#[test]
fn a_place_that_is_held_above_the_last_taken_one_is_no_place_of_the_base() {
    // Places are held just above the last one that is taken and where a
    // second page of the free map would have its bits, and one is held
    // below.
    let pages = [(1, place(1, 3)), (2, place(1, 40))];
    let held = [
        place(1, 5),
        place(1, 41),
        place(1, FREE_MAP_PLACES as u32 + 1),
    ];
    let (table, mut space) = table_of(&pages, &[]);
    for at in held {
        space
            .change(at, PlaceState::Free, PlaceState::Held)
            .expect("a free place");
    }
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    // The base took none of them, and has no page of the free map for a
    // place that is only held.
    assert!(lies.places().all(|at| !held.contains(&at)));
    assert_eq!(lies.free_map.len(), 1);
    assert_eq!(space.taken_extent(1), 40);
    assert!(held.iter().all(|at| space.state(*at) == PlaceState::Held));

    // What is read back has them as free: a place that is held is held by
    // what is in memory, and nothing of it is written.
    let disk = Disk::default();
    disk.write(&own);
    let (read, read_lies) =
        read_table(&base_of(&table, &lies), &disk, Arc::default()).expect("the base");
    let again =
        space_of(&read, &read_lies, &[], &[(1, true)], Place::MAX_INDEX).expect("an account");
    assert!(held.iter().all(|at| again.state(*at) == PlaceState::Free));
    assert_eq!(extents(&again, &[1]), [(1, 40)]);
    check_free_map(&again, &lies.free_map, &extents(&again, &[1]), &disk, true)
        .expect("the free map");
}

#[test]
fn a_free_map_that_says_otherwise_than_the_table_is_damage() {
    let pages = [(1, place(1, 10)), (2, place(1, 11))];
    let (table, mut space) = table_of(&pages, &[]);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    let disk = Disk::default();
    disk.write(&own);
    // The account of a table that names a place more, and of one that
    // names a place less, than the free map was made for.
    for (number, at, to) in [
        (3, place(1, 12), PlaceState::Taken),
        (2, place(1, 11), PlaceState::Free),
    ] {
        let mut other = space.clone();
        let from = other.state(at);
        other.change(at, from, to).expect("a change");
        let what = damaged(check_free_map(
            &other,
            &lies.free_map,
            &[(1, 12)],
            &disk,
            true,
        ));
        assert!(
            what.contains("not what its table and its own pages leave free"),
            "page {number}: {what}"
        );
    }
    // A base that names one place twice: a page of the table at the place
    // of a page of the store.
    let mut twice = lies.clone();
    twice.directory[0] = place(1, 10);
    assert!(damaged(space_of(
        &table,
        &twice,
        &[],
        &[(1, true)],
        Place::MAX_INDEX
    ))
    .contains("twice"));
}

#[test]
fn a_base_that_does_not_read_is_refused() {
    let pages = [(1, place(1, 10)), (PER_PART + 1, place(1, 11))];
    let (table, mut space) = table_of(&pages, &[]);
    let (lies, own) = lay_out(&table, &mut space, None).expect("a base");
    let disk = Disk::default();
    disk.write(&own);
    let base = base_of(&table, &lies);

    // The directory at another place than the manifest names.
    let mut elsewhere = base.clone();
    elsewhere.directory[0] = place(1, 500);
    assert!(matches!(
        read_table(&elsewhere, &disk, Arc::default()),
        Err(Error::File(_))
    ));
    // A table page that was lost.
    let lost = lies.table[1].expect("the second table page");
    let kept = disk
        .images
        .borrow_mut()
        .remove(&lost)
        .expect("it was written");
    assert!(matches!(
        read_table(&base, &disk, Arc::default()),
        Err(Error::File(_))
    ));
    disk.images.borrow_mut().insert(lost, kept);
    // A manifest that names another highest page number than the table
    // has.
    let mut higher = base.clone();
    higher.pages = Some(page(PER_PART + 2));
    assert!(damaged(read_table(&higher, &disk, Arc::default())).contains("highest page number"));
    read_table(&base, &disk, Arc::default()).expect("the base as it is");
}

#[test]
fn a_table_with_a_gap_of_a_whole_directory_page_is_not_laid_out() {
    // One page whose number stands in the second directory page, and none
    // in the first.
    let number = PER_PART * PER_PART + 1;
    let (table, mut space) = table_of(&[(number, place(1, 10))], &[]);
    let what = damaged(lay_out(&table, &mut space, None));
    assert!(what.contains("a gap of a whole directory page"), "{what}");
}

#[test]
fn no_place_is_left_for_a_base_in_a_store_that_is_full() {
    // One file of four places, three of them taken by pages.
    let mut edit = Edit::of(&Table::empty(Arc::default()));
    let mut space = Space::new(4);
    for index in 1..=3 {
        edit.set(page(index), Some(place(1, index)));
        space
            .change(place(1, index), PlaceState::Free, PlaceState::Taken)
            .expect("free");
    }
    // The files above the first are used up as well.
    for file in 2..=Place::MAX_FILE {
        for index in 1..=4 {
            space
                .change(place(file, index), PlaceState::Free, PlaceState::Taken)
                .expect("free");
        }
    }
    let table = edit.finish(head(), Arc::from([]), 0);
    let taken = space.count(PlaceState::Taken);
    assert!(matches!(
        lay_out(&table, &mut space, None),
        Err(Error::NoPlace)
    ));
    // The one place that was left went to the table page, and the
    // directory page found none. A layout that was not made holds
    // nothing: the place is free as it was.
    assert_eq!(space.state(place(1, 4)), PlaceState::Free);
    assert_eq!(space.count(PlaceState::Taken), taken);
    // So it is with the places of a table alone, which a pin takes: the
    // table page and its directory page are two, and one place is left.
    assert_eq!(table_page_count(&table), 2);
    assert!(matches!(
        take_places(&mut space, table_page_count(&table)),
        Err(Error::NoPlace)
    ));
    assert_eq!(space.state(place(1, 4)), PlaceState::Free);
    assert_eq!(space.count(PlaceState::Taken), taken);
    // And the pages of a table are made at the places that were taken
    // for them, and at no other: with one place too few none is made.
    assert!(matches!(
        table_pages_at(&table, &[place(1, 4)]),
        Err(Error::NoPlace)
    ));
    let (lies, pages) = table_pages_at(&table, &[place(1, 4), place(2, 9)]).expect("two pages");
    assert_eq!(lies.table, [Some(place(1, 4))]);
    assert_eq!(lies.directory, [place(2, 9)]);
    let at: Vec<Place> = pages.iter().map(|page| page.place).collect();
    assert_eq!(at, [place(1, 4), place(2, 9)]);
}
