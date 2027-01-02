//! A store is made, opened and read; what a making may clear; and what a
//! crash at any moment of a making leaves.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use lignin_format::{
    v2::{
        file::FileKind, long_page, table_page, Counter, EntryValue, Epoch, Identity, LongPage,
        MerkLen, PageKind, PageNumber, Place, ValueBuilder, ValueEntry, FREE_MAP_PLACES, PAGE_SIZE,
        TABLE_ENTRIES,
    },
    Checksum, CommitVersion,
};
use lignin_io::{
    sim::{CrashPoint, SimConfig},
    Create, DirEntry, OpenMode, SimVfs, SyncItem, Vfs, VfsFile, VfsLock,
};

use super::{kind_index, Options, Store, StoreStats};
use crate::v2::{
    error::{Error, Refusal},
    files::{page_file_path, read_manifest, CHANGED, LOCK, MANIFEST, MARKER, NO_MANIFEST_FILE},
    image::ImageFault,
    make::{First, Making},
    rules::{Rule, Rules},
    seam::{Load, Pages, Places},
};

fn sim() -> SimVfs {
    SimVfs::new(SimConfig::new(7))
}

fn dir() -> PathBuf {
    PathBuf::from("/db")
}

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

/// What the page `number` of a test store holds: bytes of its number, so
/// that no two pages hold the same.
fn payload(number: u32, salt: u8) -> Vec<u8> {
    let mut bytes = number.to_le_bytes().to_vec();
    bytes.extend([salt; 40]);
    bytes
}

fn first(flat_root: Option<PageNumber>) -> First {
    First {
        covers: version(41),
        counter: Counter::at(Identity::new(9_000).expect("an identity")),
        flat_root,
    }
}

/// Writes `count` pages of long values into a making, the pages of each
/// ten in another order than that of their numbers.
fn try_fill(making: &mut Making, count: u32, salt: u8) -> Result<(), Error> {
    let numbers = (0..count)
        .map(|_| making.number())
        .collect::<Result<Vec<_>, _>>()?;
    let places = making.places(count as usize)?;
    for ten in 0..count.div_ceil(10) as usize {
        let range = ten * 10..(ten * 10 + 10).min(count as usize);
        for index in range.rev() {
            let bytes = payload(numbers[index].get(), salt);
            let image = long_page(numbers[index], &bytes, places[index]).expect("a long page");
            making.write(numbers[index], places[index], &image)?;
        }
    }
    Ok(())
}

fn fill(making: &mut Making, count: u32, salt: u8) {
    try_fill(making, count, salt).expect("the pages of a making");
}

fn made(vfs: &SimVfs, options: Options, count: u32, salt: u8) -> Result<Store, Error> {
    let mut making = Store::make(Arc::new(vfs.clone()), &dir(), options)?;
    try_fill(&mut making, count, salt)?;
    making.finish(first((count > 0).then(|| page(1))))
}

fn open(vfs: &SimVfs, options: Options) -> Result<Store, Error> {
    Store::open(Arc::new(vfs.clone()), &dir(), options)
}

/// Reads every page of `store` and holds it to what `fill` wrote.
fn reads_whole(store: &Store, count: u32, salt: u8) -> Result<(), String> {
    let view = store.view();
    let numbers: Vec<_> = view.numbers().collect();
    if numbers != (1..=count).map(page).collect::<Vec<_>>() {
        return Err(format!("the store has the pages {numbers:?}"));
    }
    for number in numbers {
        let pin = view.page(number).map_err(|error| error.to_string())?;
        let long = LongPage::from_opened(&pin).map_err(|error| error.to_string())?;
        if long.bytes() != payload(number.get(), salt) {
            return Err(format!("page {number} holds other bytes than were written"));
        }
    }
    store.verify().map_err(|error| error.to_string())
}

#[test]
fn a_store_is_made_opened_and_read() {
    let vfs = sim();
    // Pages of three table pages.
    let count = 2_500;
    let store = made(&vfs, Options::default(), count, 1).expect("a store");
    assert_eq!(store.dir(), dir());
    assert_eq!(store.options(), Options::default());
    let view = store.view();
    assert_eq!(view.epoch(), Epoch::FIRST);
    let head = view.table().head();
    assert_eq!((head.covers, head.flat_root), (version(41), Some(page(1))));
    assert_eq!(head.counter, first(None).counter);
    assert_eq!(view.table().len(), count as usize);
    assert_eq!(view.moved(Identity::MIN), None);
    assert!(matches!(
        view.page(page(count + 1)),
        Err(Error::NoPage { page: missing }) if missing == page(count + 1)
    ));
    assert_eq!(reads_whole(&store, count, 1), Ok(()));

    // Each page was read from its file once: the second read is the
    // pool's.
    let before = store.stats();
    assert_eq!(
        before.brought_in,
        u64::from(count),
        "one read a page, and none for the check"
    );
    assert_eq!(before.pool.frames, u64::from(count));
    for number in 1..=count {
        view.page(page(number)).expect("a page");
    }
    assert_eq!(store.stats().brought_in, before.brought_in);
    let shown = format!("{store:?} {view:?}");
    assert!(shown.contains("Store") && shown.contains("View"), "{shown}");

    // Opened again, it is the same store.
    drop(view);
    drop(store);
    let store = open(&vfs, Options::default()).expect("the store");
    assert_eq!(store.view().table().head(), head);
    assert_eq!(reads_whole(&store, count, 1), Ok(()));
}

#[test]
fn a_store_with_no_page_is_a_store() {
    let vfs = sim();
    let store = made(&vfs, Options::default(), 0, 0).expect("a store");
    assert!(store.view().table().is_empty());
    assert_eq!(store.view().table().head().flat_root, None);
    assert_eq!(reads_whole(&store, 0, 0), Ok(()));
    drop(store);
    assert_eq!(
        reads_whole(&open(&vfs, Options::default()).expect("the store"), 0, 0),
        Ok(())
    );
}

#[test]
fn a_page_file_that_is_full_is_followed_by_the_next() {
    let vfs = sim();
    let options = Options {
        file_places: 64,
        ..Options::default()
    };
    let store = made(&vfs, options, 200, 3).expect("a store");
    let table = Arc::clone(store.view().table());
    let files: Vec<u8> = table.pages().map(|(_, place)| place.file()).collect();
    assert_eq!((files[0], files[199]), (1, 4));
    assert!(table.pages().all(|(_, place)| place.index() <= 64));
    assert_eq!(reads_whole(&store, 200, 3), Ok(()));
    drop(store);
    assert_eq!(
        reads_whole(&open(&vfs, options).expect("the store"), 200, 3),
        Ok(())
    );
}

#[test]
fn a_small_pool_evicts_and_a_pin_keeps_its_image() {
    let vfs = sim();
    let options = Options {
        pool_bytes: 16 * 4096,
        ..Options::default()
    };
    let store = made(&vfs, options, 300, 5).expect("a store");
    let view = store.view();
    let pin = view.page(page(1)).expect("page 1");
    let read = store.stats().brought_in;
    for number in 2..=300 {
        view.page(page(number)).expect("a page");
    }
    let stats = store.stats();
    assert_eq!(
        stats.brought_in,
        read + 299,
        "every page is a miss of a pool this small"
    );
    assert!(stats.pool.evicted >= 280, "{stats:?}");
    assert!(stats.pool.frames <= 16, "{stats:?}");
    // They are counted by their kind as well: every page of this store
    // is a page of a long value.
    for kind in PageKind::ALL {
        let of_the_kind = match kind {
            PageKind::Long => stats.brought_in,
            _ => 0,
        };
        assert_eq!(stats.brought_in_of(kind), of_the_kind, "{kind:?}");
    }
    // The pin's image is the one it was given, and its frame was not
    // evicted while it was held: asked again, the page is in the pool.
    assert_eq!(
        LongPage::from_opened(&pin).map(|long| long.bytes().to_vec()),
        Ok(payload(1, 5))
    );
    assert!(format!("{pin:?}").contains("frame"));
    view.page(page(1)).expect("page 1");
    assert_eq!(store.stats().brought_in, stats.brought_in);
    // A page that left the pool is read from its file again.
    view.page(page(2)).expect("page 2");
    assert_eq!(store.stats().brought_in, stats.brought_in + 1);
}

#[test]
fn the_images_read_from_a_file_are_counted_under_every_kind_that_the_format_has() {
    // Every byte that the format reads as the kind of a page has a count
    // of its own, in the order of the format's kinds, and no other byte
    // has one. So a kind that the format is given has a count with it,
    // whatever its code.
    let mut counted = Vec::new();
    for code in 0..=u8::MAX {
        match (PageKind::from_code(code), kind_index(code)) {
            (Ok(kind), Some(index)) => {
                assert_eq!(PageKind::ALL[index], kind, "the code {code}");
                counted.push(index);
            }
            (Err(_), None) => {}
            (kind, index) => panic!("the code {code}: {kind:?}, and the count {index:?}"),
        }
    }
    let counts = StoreStats::default().brought_in_kinds.len();
    assert_eq!(counted, (0..counts).collect::<Vec<_>>());

    // A store of a long page and a value page of each kind, whose codes
    // do not follow the other kinds' in a row. Opened anew, each is read
    // from its file once and counted under its kind, and the counts by
    // kind are all the images that were read.
    let vfs = sim();
    let mut making =
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()).expect("a making");
    let numbers: Vec<PageNumber> = (0..3).map(|_| making.number().expect("a number")).collect();
    let places = making.places(3).expect("places");
    let value = [7; 200];
    let entry = ValueEntry {
        identity: Identity::new(1).expect("an identity"),
        merk_len: MerkLen::of(2 + 64 + value.len() as u64),
        key: b"key",
        value: EntryValue::Whole(&value),
    };
    let long = long_page(numbers[0], &payload(1, 5), places[0]).expect("a long page");
    let own = {
        let mut builder = ValueBuilder::own(numbers[1], None, None).expect("a value page");
        builder.push(&entry).expect("an entry");
        builder.finish(places[1]).expect("a value page")
    };
    let shared = {
        let mut builder = ValueBuilder::shared(numbers[2]);
        builder.push(&entry).expect("an entry");
        builder.finish(places[2]).expect("a shared value page")
    };
    for (index, image) in [long, own, shared].iter().enumerate() {
        (making.write(numbers[index], places[index], image)).expect("a page of the making");
    }
    drop(making.finish(first(None)).expect("a store"));
    let store = open(&vfs, Options::default()).expect("the store");
    let view = store.view();
    let before = store.stats();
    for &number in &numbers {
        view.page(number).expect("a page");
    }
    let after = store.stats();
    assert_eq!(after.brought_in, before.brought_in + 3);
    for kind in PageKind::ALL {
        let of_the_kind = match kind {
            PageKind::Long | PageKind::ValueOwn | PageKind::ValueShared => 1,
            _ => 0,
        };
        let read = after.brought_in_of(kind) - before.brought_in_of(kind);
        assert_eq!(read, of_the_kind, "{kind:?}");
    }
    let by_kind: u64 = (PageKind::ALL.iter())
        .map(|&kind| after.brought_in_of(kind))
        .sum();
    assert_eq!(by_kind, after.brought_in);
}

#[test]
fn the_top_is_kept_in_memory_and_read_with_no_frame_of_the_pool() {
    let vfs = sim();
    let options = Options {
        pool_bytes: 16 * 4096,
        ..Options::default()
    };
    let store = made(&vfs, options, 100, 2).expect("a store");
    let older = store.view();
    assert_eq!(older.kept(), 0);
    let kept = store
        .keep_top(&[(page(1), 1), (page(2), 2), (page(3), 2), (page(1), 3)])
        .expect("the top");
    assert_eq!(kept.kept(), 3, "a page that is named twice is kept once");
    assert_eq!(
        store.view().kept(),
        3,
        "the newest view is the one that keeps them"
    );
    let read = store.stats().brought_in;
    assert_eq!(read, 3);

    // Whatever the pool evicts, the pages of the top are read with no
    // read of a file.
    for number in 4..=100 {
        kept.page(page(number)).expect("a page");
    }
    assert!(store.stats().pool.evicted > 0);
    let before = store.stats().brought_in;
    for number in 1..=3 {
        let pin = kept.page(page(number)).expect("a page of the top");
        assert!(format!("{pin:?}").contains("kept by the view"));
        assert_eq!(
            LongPage::from_opened(&pin).map(|long| long.bytes().to_vec()),
            Ok(payload(number, 2))
        );
    }
    assert_eq!(store.stats().brought_in, before);
    // A top that is kept again is taken from the view that keeps it,
    // with no read of a file.
    let again = store
        .keep_top(&[(page(1), 1), (page(2), 2), (page(3), 2)])
        .expect("the top");
    assert_eq!(again.kept(), 3);
    assert_eq!(store.stats().brought_in, before);
    // The view that was taken before reads the same pages, through the
    // pool.
    assert_eq!(
        LongPage::from_opened(&older.page(page(2)).expect("page 2"))
            .map(|long| long.bytes().to_vec()),
        Ok(payload(2, 2))
    );
    // A page that the table does not have cannot be kept.
    assert!(matches!(
        store.keep_top(&[(page(101), 1)]),
        Err(Error::NoPage { .. })
    ));
    assert_eq!(store.view().kept(), 3);
}

#[test]
fn a_view_of_the_background_takes_no_frame_of_the_pool() {
    let vfs = sim();
    let store = made(&vfs, Options::default(), 50, 4).expect("a store");
    store.keep_top(&[(page(1), 1)]).expect("the top");
    let background = store.view().for_background();
    assert_eq!(background.kept(), 1);
    let before = store.stats();
    for _ in 0..2 {
        for number in 1..=50 {
            let pin = background.page(page(number)).expect("a page");
            assert_eq!(
                LongPage::from_opened(&pin).map(|long| long.bytes().to_vec()),
                Ok(payload(number, 4))
            );
        }
    }
    let after = store.stats();
    assert_eq!(after.pool, before.pool, "nothing came into the pool");
    assert_eq!(
        after.brought_in,
        before.brought_in + 2 * 49,
        "each read but the top's is a read of a file"
    );
    // What the foreground has in the pool, the background reads from it.
    store.view().page(page(7)).expect("page 7");
    let read = store.stats().brought_in;
    background.page(page(7)).expect("page 7");
    assert_eq!(store.stats().brought_in, read);
}

#[test]
fn a_page_whose_image_is_damaged_is_refused_by_the_name_of_its_place() {
    let vfs = sim();
    let store = made(&vfs, Options::default(), 20, 1).expect("a store");
    let place = store.view().table().place(page(7)).expect("a place");
    drop(store);
    // One byte of the image is another.
    let file = (vfs.open(
        &page_file_path(&dir(), place.file()),
        OpenMode::Write(Create::IfMissing),
    ))
    .expect("the page file");
    let at = u64::from(place.index()) * PAGE_SIZE as u64 + 100;
    let mut byte = [0];
    file.read_exact_at(&mut byte, at).expect("a byte");
    file.write_at(&[byte[0] ^ 0x40], at).expect("a write");
    drop(file);

    let store = open(&vfs, Options::default()).expect("the store");
    let view = store.view();
    match view.page(page(7)) {
        Err(Error::Image {
            page: found,
            place: at,
            ..
        }) => assert_eq!((found, at), (page(7), place)),
        other => panic!("{other:?}"),
    }
    // The pages beside it read, and the store as a whole does not hold.
    for number in [6, 8] {
        assert_eq!(
            LongPage::from_opened(&view.page(page(number)).expect("a page"))
                .map(|long| long.bytes().to_vec()),
            Ok(payload(number, 1))
        );
    }
    assert!(matches!(store.verify(), Err(Error::Image { .. })));
}

#[test]
fn a_page_file_that_is_shorter_than_the_manifest_says_is_damage() {
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    let manifest = (read_manifest(&vfs, &dir()).expect("a manifest")).expect("a manifest");
    let said = (manifest.files.iter())
        .find(|file| file.kind() == FileKind::Pages)
        .expect("a page file")
        .valid_len();
    let file = (vfs.open(
        &page_file_path(&dir(), 1),
        OpenMode::Write(Create::IfMissing),
    ))
    .expect("the page file");
    file.set_len(said - 1).expect("a shorter file");
    drop(file);
    let before = fingerprint(&vfs);
    match open(&vfs, Options::default()) {
        Err(Error::Damaged { what }) => {
            assert!(what.contains("shorter than the manifest"), "{what}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fingerprint(&vfs), before);
}

#[test]
fn a_making_writes_what_it_was_given_once() {
    let vfs = sim();
    let mut making =
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()).expect("a making");
    assert!(format!("{making:?}").contains("Making"));
    let one = making.number().expect("a number");
    let two = making.number().expect("a number");
    assert_eq!((one, two), (page(1), page(2)));
    let at = making.place().expect("a place");
    let next = making.place().expect("a place");
    assert_eq!(
        (at, next),
        (
            Place::new(1, 1).expect("a place"),
            Place::new(1, 2).expect("a place")
        )
    );
    let image =
        |number: PageNumber, place: Place| long_page(number, b"bytes", place).expect("a long page");
    let refused = |making: &mut Making, number: PageNumber, place: Place, image: &_| match making
        .write(number, place, image)
    {
        Err(Error::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    };

    assert_eq!(
        refused(&mut making, page(3), at, &image(page(3), at)),
        Refusal::ForeignPage { page: page(3) }
    );
    let far = Place::new(1, 9).expect("a place");
    assert_eq!(
        refused(&mut making, one, far, &image(one, far)),
        Refusal::ForeignPlace { place: far }
    );
    // The image of another number, an image sealed for another place, and
    // a page of the store's own.
    assert!(matches!(
        refused(&mut making, one, at, &image(two, at)),
        Refusal::Image {
            fault: ImageFault::Format(lignin_format::v2::Error::WrongNumber { .. }),
            ..
        }
    ));
    assert!(matches!(
        refused(&mut making, one, at, &image(one, next)),
        Refusal::Image {
            fault: ImageFault::Format(lignin_format::v2::Error::Checksum { .. }),
            ..
        }
    ));
    let own = table_page(0, &[Some(at)], at).expect("a table page");
    assert!(matches!(
        refused(&mut making, one, at, &own),
        Refusal::Image {
            fault: ImageFault::Unnumbered(_),
            ..
        }
    ));
    making.write(one, at, &image(one, at)).expect("a write");
    assert_eq!(
        refused(&mut making, one, next, &image(one, next)),
        Refusal::PageTwice { page: one }
    );
    assert_eq!(
        refused(&mut making, two, at, &image(two, at)),
        Refusal::PlaceTwice { place: at }
    );

    // A flat root that the making did not write.
    let unwritten = match making.finish(first(Some(two))) {
        Err(Error::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    };
    assert_eq!(unwritten, Refusal::NoSuchPage { page: two });
}

#[test]
fn what_a_making_was_given_and_did_not_write_is_free_in_the_store() {
    let vfs = sim();
    let mut making =
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()).expect("a making");
    let numbers: Vec<_> = (0..3).map(|_| making.number().expect("a number")).collect();
    let places = making.places(5).expect("places");
    // The first and the fourth place are written, under the numbers 1
    // and 3; the number 2 is not written.
    for (number, place) in [(numbers[0], places[0]), (numbers[2], places[3])] {
        let image = long_page(number, &payload(number.get(), 0), place).expect("a long page");
        making.write(number, place, &image).expect("a write");
    }
    let store = making.finish(first(None)).expect("a store");
    let table = Arc::clone(store.view().table());
    assert_eq!(
        table.numbers().collect::<Vec<_>>(),
        [numbers[0], numbers[2]]
    );
    assert_eq!(table.place(numbers[2]), Some(places[3]));
    store.verify().expect("a whole store");
    // The pages of the base took the places that were not written.
    drop(store);
    let store = open(&vfs, Options::default()).expect("the store");
    assert_eq!(store.view().table().numbers().count(), 2);
    store.verify().expect("a whole store");
}

/// What the directory of the store holds, as one number.
fn fingerprint(vfs: &SimVfs) -> u64 {
    vfs.fingerprint()
}

fn put(vfs: &SimVfs, name: &str, bytes: &[u8]) {
    let file = (vfs.open(&dir().join(name), OpenMode::Write(Create::IfMissing))).expect("a file");
    file.set_len(0).expect("an empty file");
    file.write_at(bytes, 0).expect("a write");
}

fn there(vfs: &SimVfs, name: &str) -> bool {
    vfs.open(&dir().join(name), OpenMode::Read).is_ok()
}

#[test]
fn a_making_starts_in_a_directory_that_holds_nothing() {
    // No directory, an empty one, and one with nothing but a lock file.
    for prepare in 0..3 {
        let vfs = sim();
        if prepare >= 1 {
            vfs.create_dir(&dir()).expect("a directory");
        }
        if prepare == 2 {
            put(&vfs, LOCK, b"");
        }
        assert!(
            matches!(open(&vfs, Options::default()), Err(Error::NoStore)),
            "{prepare}"
        );
        let store = made(&vfs, Options::default(), 20, 1).expect("a store");
        assert_eq!(reads_whole(&store, 20, 1), Ok(()), "{prepare}");
        assert!(
            !there(&vfs, MARKER),
            "the store is made: its marker is gone"
        );
    }
}

#[test]
fn a_making_makes_again_what_a_making_left_that_did_not_end() {
    let vfs = sim();
    let mut making =
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()).expect("a making");
    fill(&mut making, 30, 1);
    drop(making);
    assert!(there(&vfs, MARKER) && !there(&vfs, MANIFEST));
    assert!(matches!(
        open(&vfs, Options::default()),
        Err(Error::Unfinished)
    ));

    // The new making has none of the pages of the one before.
    let store = made(&vfs, Options::default(), 12, 2).expect("a store");
    assert_eq!(reads_whole(&store, 12, 2), Ok(()));
    drop(store);
    assert_eq!(
        reads_whole(&open(&vfs, Options::default()).expect("the store"), 12, 2),
        Ok(())
    );
}

#[test]
fn a_making_refuses_a_store_and_changes_nothing() {
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    let before = fingerprint(&vfs);
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    assert_eq!(fingerprint(&vfs), before);

    // A manifest that does not read is a damaged store, and no unfinished
    // making: neither an open nor a making takes it.
    put(&vfs, MANIFEST, b"no manifest at all");
    let damaged = fingerprint(&vfs);
    assert!(matches!(
        open(&vfs, Options::default()),
        Err(Error::Manifest(_))
    ));
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    assert_eq!(fingerprint(&vfs), damaged);
    // Also with the marker of a making beside it.
    put(&vfs, MARKER, b"");
    let marked = fingerprint(&vfs);
    assert!(matches!(
        open(&vfs, Options::default()),
        Err(Error::Manifest(_))
    ));
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    assert_eq!(fingerprint(&vfs), marked);
}

#[test]
fn a_store_whose_manifest_was_taken_away_is_not_made_again() {
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    vfs.remove_file(&dir().join(MANIFEST))
        .expect("the manifest");
    let before = fingerprint(&vfs);
    assert!(matches!(
        open(&vfs, Options::default()),
        Err(Error::NoStore)
    ));
    match Store::make(Arc::new(vfs.clone()), &dir(), Options::default()) {
        Err(Error::NotAMaking { name }) => assert_eq!(name, "journal/00000002.jnl"),
        other => panic!("{other:?}"),
    }
    assert_eq!(fingerprint(&vfs), before, "byte for byte as it was");
}

#[test]
fn a_making_refuses_a_directory_that_holds_what_no_making_wrote() {
    for (name, in_pages, marker) in [
        ("notes.txt", false, false),
        ("notes.txt", false, true),
        ("pages/notes.txt", true, true),
        ("pages/64.pg", true, true),
    ] {
        let vfs = sim();
        vfs.create_dir(&dir()).expect("a directory");
        if in_pages {
            vfs.create_dir(&dir().join("pages")).expect("a directory");
        }
        if marker {
            put(&vfs, MARKER, b"");
        }
        put(&vfs, name, b"someone's notes");
        let before = fingerprint(&vfs);
        match Store::make(Arc::new(vfs.clone()), &dir(), Options::default()) {
            Err(Error::NotAMaking { name: found }) => assert_eq!(found, name),
            other => panic!("{name}: {other:?}"),
        }
        assert!(
            matches!(open(&vfs, Options::default()), Err(Error::NoStore)),
            "{name}"
        );
        assert_eq!(
            fingerprint(&vfs),
            before,
            "{name}: nothing was changed, and no lock file made"
        );
    }
}

/// What another process does to a directory between a look at it and its
/// lock.
type Meddling = Box<dyn FnOnce(&SimVfs) + Send>;

/// A file layer over a simulated one that does something of its own to
/// the file system just before the first lock is taken, or just after it
/// was, and keeps what the file system held right after.
struct Between {
    inner: SimVfs,
    then: Mutex<Option<Meddling>>,
    /// Whether it is done once the lock is held.
    under: bool,
    after: Mutex<Option<u64>>,
}

impl Between {
    /// Does `then` between the look at a directory and its lock.
    fn new(inner: &SimVfs, then: impl FnOnce(&SimVfs) + Send + 'static) -> Arc<Self> {
        Self::at(inner, false, then)
    }

    /// Does `then` once the lock is held, before the directory is looked
    /// at under it.
    fn under(inner: &SimVfs, then: impl FnOnce(&SimVfs) + Send + 'static) -> Arc<Self> {
        Self::at(inner, true, then)
    }

    fn at(inner: &SimVfs, under: bool, then: impl FnOnce(&SimVfs) + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            inner: inner.clone(),
            then: Mutex::new(Some(Box::new(then))),
            under,
            after: Mutex::new(None),
        })
    }

    /// Takes a lock with the meddling before it or after it.
    fn locked(&self, lock: io::Result<Box<dyn VfsLock>>) -> io::Result<Box<dyn VfsLock>> {
        let lock = lock?;
        if self.under {
            self.meddle();
        }
        Ok(lock)
    }

    fn meddle(&self) {
        if let Some(then) = self.then.lock().expect("no panic").take() {
            then(&self.inner);
            *self.after.lock().expect("no panic") = Some(self.inner.fingerprint());
        }
    }

    /// What the file system held right after it was meddled with.
    fn after(&self) -> u64 {
        (self.after.lock().expect("no panic")).expect("a lock was asked for")
    }
}

impl fmt::Debug for Between {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Between").finish_non_exhaustive()
    }
}

impl Vfs for Between {
    fn open(&self, path: &Path, mode: OpenMode) -> io::Result<Box<dyn VfsFile>> {
        self.inner.open(path, mode)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename(from, to)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        self.inner.hard_link(original, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_file(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.inner.read_dir(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.sync_dir(path)
    }

    fn sync_together(&self, items: &[SyncItem<'_>]) -> io::Result<()> {
        self.inner.sync_together(items)
    }

    fn lock(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        if !self.under {
            self.meddle();
        }
        self.locked(self.inner.lock(path))
    }

    fn lock_existing(&self, path: &Path) -> io::Result<Box<dyn VfsLock>> {
        if !self.under {
            self.meddle();
        }
        self.locked(self.inner.lock_existing(path))
    }
}

fn names(vfs: &SimVfs) -> Vec<String> {
    let mut names: Vec<String> = (vfs.read_dir(&dir()).expect("the directory").into_iter())
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

fn notes(vfs: &SimVfs) {
    put(vfs, "notes.txt", b"someone's notes");
}

fn no_lock_file(vfs: &SimVfs) {
    vfs.remove_file(&dir().join(LOCK)).expect("the lock file");
}

/// Puts another file in the place of the lock file.
fn another_lock_file(vfs: &SimVfs) {
    no_lock_file(vfs);
    put(vfs, LOCK, b"");
}

/// Puts a directory in the place of the lock file.
fn a_directory_for_a_lock_file(vfs: &SimVfs) {
    no_lock_file(vfs);
    vfs.create_dir(&dir().join(LOCK)).expect("a directory");
}

#[test]
fn a_directory_that_is_filled_between_the_look_and_the_lock_is_refused() {
    // A directory that listed a lock file, empty or with what a making
    // left: nothing in it is changed.
    for marker in [false, true] {
        let vfs = sim();
        vfs.create_dir(&dir()).expect("a directory");
        put(&vfs, LOCK, b"");
        if marker {
            put(&vfs, MARKER, b"");
        }
        let between = Between::new(&vfs, notes);
        match Store::make(between.clone(), &dir(), Options::default()) {
            Err(Error::NotAMaking { name }) => assert_eq!(name, "notes.txt"),
            other => panic!("{marker}: {other:?}"),
        }
        assert_eq!(fingerprint(&vfs), between.after(), "{marker}");
    }
    // A directory that listed none, and one that the making made, were
    // given the lock file before they were looked at again, and nothing
    // else (MK6).
    for there in [false, true] {
        let vfs = sim();
        if there {
            vfs.create_dir(&dir()).expect("a directory");
        }
        let between = Between::new(&vfs, notes);
        match Store::make(between.clone(), &dir(), Options::default()) {
            Err(Error::NotAMaking { name }) => assert_eq!(name, "notes.txt"),
            other => panic!("{there}: {other:?}"),
        }
        assert_eq!(names(&vfs), [LOCK, "notes.txt"], "{there}");
        let lock = (vfs.open(&dir().join(LOCK), OpenMode::Read)).expect("the lock file");
        assert_eq!(lock.len().expect("a length"), 0);
    }
}

#[test]
fn a_lock_file_that_goes_between_the_look_and_the_lock_is_not_made_again() {
    // By a making, in a directory that is empty and in one that a making
    // left.
    for marker in [false, true] {
        let vfs = sim();
        vfs.create_dir(&dir()).expect("a directory");
        put(&vfs, LOCK, b"");
        if marker {
            put(&vfs, MARKER, b"");
        }
        let between = Between::new(&vfs, no_lock_file);
        match Store::make(between.clone(), &dir(), Options::default()) {
            Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
            other => panic!("{marker}: {other:?}"),
        }
        assert_eq!(fingerprint(&vfs), between.after(), "{marker}");
        assert!(!there(&vfs, LOCK));
    }
    // By an open.
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    let between = Between::new(&vfs, no_lock_file);
    match Store::open(between.clone(), &dir(), Options::default()) {
        Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
        other => panic!("{other:?}"),
    }
    assert_eq!(fingerprint(&vfs), between.after());
    assert!(!there(&vfs, LOCK));
    // A store that lists no lock file is not opened, and is given none.
    let before = fingerprint(&vfs);
    assert!(matches!(
        open(&vfs, Options::default()),
        Err(Error::NoLockFile)
    ));
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    assert_eq!(fingerprint(&vfs), before);
    // With an empty file of the lock file's name it is the store it was.
    put(&vfs, LOCK, b"");
    let store = open(&vfs, Options::default()).expect("the store");
    assert_eq!(reads_whole(&store, 20, 1), Ok(()));
}

#[test]
fn a_lock_that_is_not_the_lock_of_what_the_directory_lists_is_refused() {
    // The lock file is replaced by another file, or by a directory, once
    // the lock is held: the lock is on a file that the directory lists
    // no more, and nothing is written.
    for meddling in [another_lock_file, a_directory_for_a_lock_file] {
        // By a making, in a directory that is empty and in one that a
        // making left.
        for marker in [false, true] {
            let vfs = sim();
            vfs.create_dir(&dir()).expect("a directory");
            put(&vfs, LOCK, b"");
            if marker {
                put(&vfs, MARKER, b"");
            }
            let between = Between::under(&vfs, meddling);
            match Store::make(between.clone(), &dir(), Options::default()) {
                Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
                other => panic!("{marker}: {other:?}"),
            }
            assert_eq!(fingerprint(&vfs), between.after(), "{marker}");
        }
        // By an open.
        let vfs = sim();
        drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
        let between = Between::under(&vfs, meddling);
        match Store::open(between.clone(), &dir(), Options::default()) {
            Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
            other => panic!("{other:?}"),
        }
        assert_eq!(fingerprint(&vfs), between.after());
    }
    // The store is gone from under the lock: what is there is not opened.
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    let between = Between::under(&vfs, |vfs: &SimVfs| {
        vfs.remove_file(&dir().join(MANIFEST))
            .expect("the manifest");
    });
    match Store::open(between.clone(), &dir(), Options::default()) {
        Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
        other => panic!("{other:?}"),
    }
    assert_eq!(fingerprint(&vfs), between.after());
}

#[test]
fn what_has_the_name_of_the_manifest_or_of_the_lock_file_and_is_no_file_is_refused() {
    // A directory under the manifest's name, with the marker of a making
    // beside it and without: neither a store to open nor a making to
    // make again.
    for marker in [false, true] {
        let vfs = sim();
        drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
        vfs.remove_file(&dir().join(MANIFEST))
            .expect("the manifest");
        vfs.create_dir(&dir().join(MANIFEST)).expect("a directory");
        if marker {
            put(&vfs, MARKER, b"");
        }
        let before = fingerprint(&vfs);
        match open(&vfs, Options::default()) {
            Err(Error::Damaged { what }) => assert_eq!(what, NO_MANIFEST_FILE),
            other => panic!("{marker}: {other:?}"),
        }
        match Store::make(Arc::new(vfs.clone()), &dir(), Options::default()) {
            Err(Error::Damaged { what }) => assert_eq!(what, NO_MANIFEST_FILE),
            other => panic!("{marker}: {other:?}"),
        }
        assert_eq!(fingerprint(&vfs), before, "{marker}");
    }
    // A directory under the lock file's name: the store is not locked in
    // it, and what is no store with it is not a making's.
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    no_lock_file(&vfs);
    vfs.create_dir(&dir().join(LOCK)).expect("a directory");
    let before = fingerprint(&vfs);
    match open(&vfs, Options::default()) {
        Err(Error::Damaged { what }) => assert!(what.contains("lock file"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    assert_eq!(fingerprint(&vfs), before);
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    vfs.create_dir(&dir().join(LOCK)).expect("a directory");
    let before = fingerprint(&vfs);
    match Store::make(Arc::new(vfs.clone()), &dir(), Options::default()) {
        Err(Error::NotAMaking { name }) => assert_eq!(name, LOCK),
        other => panic!("{other:?}"),
    }
    assert_eq!(fingerprint(&vfs), before);
}

/// The pages of the table and of the free map that the base of the store
/// in `vfs` has, and the last place of its one page file that is taken.
fn base_pages(vfs: &SimVfs, store: &Store) -> (usize, usize, u64) {
    let manifest = (read_manifest(vfs, &dir()).expect("a manifest")).expect("a manifest");
    let files: Vec<u64> = (manifest.files.iter())
        .filter(|file| file.kind() == FileKind::Pages)
        .map(|file| file.valid_len() / PAGE_SIZE as u64 - 1)
        .collect();
    assert_eq!(files.len(), 1, "one page file");
    let table = store.view().table().parts().len();
    (table, manifest.base.free_map.len(), files[0])
}

#[test]
fn a_store_at_the_last_entry_of_a_table_page_opens() {
    let entries = TABLE_ENTRIES as u32;
    for (count, table_pages) in [(entries - 1, 1), (entries, 1), (entries + 1, 2)] {
        let vfs = sim();
        let store = made(&vfs, Options::default(), count, 5).expect("a store");
        assert_eq!(base_pages(&vfs, &store).0, table_pages, "{count}");
        drop(store);
        let store = open(&vfs, Options::default()).expect("the store");
        assert_eq!(base_pages(&vfs, &store).0, table_pages, "{count}");
        assert_eq!(reads_whole(&store, count, 5), Ok(()), "{count}");
    }
}

#[test]
fn a_store_at_the_last_place_of_a_page_of_the_free_map_opens() {
    // 32 table pages, a directory page and a page of the free map lie
    // beside the pages: with 32,638 pages the last place that one page of
    // the free map has a bit for is taken, with one page fewer the one
    // below it, and with one page more the free map has a second page.
    let places = FREE_MAP_PLACES as u64;
    let pages = FREE_MAP_PLACES as u32 - 34;
    for (count, free_map, extent) in [
        (pages - 1, 1, places - 1),
        (pages, 1, places),
        (pages + 1, 2, places + 2),
    ] {
        let vfs = sim();
        let store = made(&vfs, Options::default(), count, 6).expect("a store");
        assert_eq!(base_pages(&vfs, &store), (32, free_map, extent), "{count}");
        drop(store);
        let store = open(&vfs, Options::default()).expect("the store");
        assert_eq!(base_pages(&vfs, &store), (32, free_map, extent), "{count}");
        assert_eq!(reads_whole(&store, count, 6), Ok(()), "{count}");
    }
}

#[test]
fn an_open_removes_the_marker_that_a_crash_left_beside_the_manifest() {
    let vfs = sim();
    drop(made(&vfs, Options::default(), 20, 1).expect("a store"));
    put(&vfs, MARKER, b"");
    put(&vfs, "MANIFEST.tmp", b"half a manifest");
    let store = open(&vfs, Options::default()).expect("the manifest counts");
    assert!(!there(&vfs, MARKER) && !there(&vfs, "MANIFEST.tmp"));
    assert_eq!(reads_whole(&store, 20, 1), Ok(()));
}

#[test]
fn a_store_of_another_version_is_refused_by_name_with_nothing_written() {
    // A manifest of the store before this one, and one of a version that
    // this build does not know: each in a directory with nothing else, so
    // that a lock file would show.
    let header = |version: u16| {
        let mut bytes = lignin_format::v2::file::FileHeader::new(
            lignin_format::v2::file::FileKind::Manifest,
            0,
        )
        .expect("a header")
        .encode();
        bytes[10..12].copy_from_slice(&version.to_le_bytes());
        let checksum = Checksum::of(&[&bytes[..16]]);
        bytes[16..].copy_from_slice(&checksum.encode());
        bytes
    };
    for (version, name) in [(1, "OldStore"), (3, "UnknownVersion")] {
        let vfs = sim();
        vfs.create_dir(&dir()).expect("a directory");
        put(&vfs, MANIFEST, &header(version));
        let before = fingerprint(&vfs);
        match open(&vfs, Options::default()) {
            Err(Error::Manifest(error)) => {
                assert!(format!("{error:?}").contains(name), "{error:?}")
            }
            other => panic!("{version}: {other:?}"),
        }
        assert!(!there(&vfs, LOCK), "{version}: no lock file was made");
        assert_eq!(fingerprint(&vfs), before, "{version}");
    }
}

#[test]
fn a_store_is_open_once() {
    let vfs = sim();
    let store = made(&vfs, Options::default(), 5, 1).expect("a store");
    assert!(matches!(open(&vfs, Options::default()), Err(Error::Locked)));
    assert!(matches!(
        Store::make(Arc::new(vfs.clone()), &dir(), Options::default()),
        Err(Error::Exists)
    ));
    // A view keeps the store's files and its lock.
    let view = store.view();
    drop(store);
    assert!(matches!(open(&vfs, Options::default()), Err(Error::Locked)));
    view.page(page(1))
        .expect("a view reads for as long as it is held");
    drop(view);
    open(&vfs, Options::default()).expect("the store");
}

// What a crash leaves of a making.

const PAGES: u32 = 5;

/// What an open of a state that a crash left may answer, and what follows
/// from it: the whole store, or no store, which a making then makes.
fn settle(after: &SimVfs, salt: u8, counts: &mut [u64; 3]) -> Result<(), String> {
    match open(after, Options::default()) {
        Ok(store) => {
            counts[0] += 1;
            reads_whole(&store, PAGES, salt)
        }
        Err(error @ (Error::Unfinished | Error::NoStore)) => {
            counts[if matches!(error, Error::Unfinished) {
                1
            } else {
                2
            }] += 1;
            // A making makes it, and the store it makes is whole.
            let store = made(after, Options::default(), PAGES, salt.wrapping_add(1))
                .map_err(|error| format!("a making after the crash: {error}"))?;
            reads_whole(&store, PAGES, salt.wrapping_add(1))?;
            drop(store);
            let store = open(after, Options::default()).map_err(|error| error.to_string())?;
            reads_whole(&store, PAGES, salt.wrapping_add(1))
        }
        Err(error) => Err(format!("an open after the crash: {error}")),
    }
}

/// Crashes a making of `rules` after each of its changes, in the file
/// system `start` gives, and settles the states that the crash plans
/// leave. Answers the states it settled, by what the open said.
fn crash_a_making(start: &dyn Fn() -> SimVfs, rules: Rules, salt: u8) -> Result<[u64; 3], String> {
    let options = Options {
        rules,
        ..Options::default()
    };
    let mut counts = [0; 3];
    for point in 1.. {
        let vfs = start();
        let from = vfs.stats().changes;
        vfs.crash_at(CrashPoint::AfterChange(from + point));
        let result = made(&vfs, options, PAGES, salt);
        let ended = !vfs.is_powered_off();
        if ended {
            result.map_err(|error| format!("a making with no crash: {error}"))?;
        }
        let image = vfs.crash_image();
        let mut plans = vec![image.lose_all(), image.keep_all()];
        match image.every_plan(32) {
            Some(every) => plans.extend(every),
            None => {
                plans.extend(image.prefixes());
                plans.extend(image.holes());
                plans.extend((0..4).map(|draw| image.sample(draw)));
            }
        }
        for plan in &plans {
            let after = image.recover(plan).map_err(|error| error.to_string())?;
            settle(&after, salt, &mut counts)
                .map_err(|error| format!("after change {point}, {plan:?}: {error}"))?;
        }
        if ended {
            return Ok(counts);
        }
    }
    unreachable!("a making ends")
}

#[test]
fn a_crash_at_any_moment_of_a_making_leaves_the_store_or_none() {
    let counts = crash_a_making(&sim, Rules::ALL, 1).unwrap_or_else(|error| panic!("{error}"));
    eprintln!("a making: the states settled, by what the open said (whole, unfinished, no store): {counts:?}");
    let [whole, unfinished, none] = counts;
    assert!(whole > 10 && unfinished > 100 && none > 2, "{counts:?}");
}

#[test]
fn a_crash_at_any_moment_of_the_clearing_leaves_what_a_making_makes_again() {
    // The making begins in what an earlier one left: a marker, page files
    // with pages, and the directories.
    let left = || {
        let vfs = sim();
        let mut making =
            Store::make(Arc::new(vfs.clone()), &dir(), Options::default()).expect("a making");
        fill(&mut making, 12, 9);
        drop(making);
        // Its names are durable, as those of a making that ran for long.
        for name in ["pages", "log", "journal", ""] {
            vfs.sync_dir(&dir().join(name)).expect("a sync");
        }
        vfs
    };
    let counts = crash_a_making(&left, Rules::ALL, 3).unwrap_or_else(|error| panic!("{error}"));
    eprintln!("a clearing: the states settled (whole, unfinished, no store): {counts:?}");
    let [whole, unfinished, none] = counts;
    assert!(whole > 10 && unfinished > 100, "{counts:?}");
    assert_eq!(
        none, 0,
        "the marker was durable: what is left is always a making's"
    );
}

#[test]
fn a_manifest_that_is_not_the_last_thing_made_durable_is_found_by_a_crash() {
    let rules = Rules::ALL.without(Rule::ManifestLast);
    let failure = crash_a_making(&sim, rules, 1).expect_err("the defect is found");
    eprintln!("manifest-last out: {failure}");
    assert!(
        failure.contains("an open after the crash") || failure.contains("page"),
        "{failure}"
    );
    // With no crash the store it makes is whole: only a crash shows it.
    let vfs = sim();
    let options = Options {
        rules,
        ..Options::default()
    };
    assert_eq!(
        reads_whole(&made(&vfs, options, PAGES, 1).expect("a store"), PAGES, 1),
        Ok(())
    );
}

#[test]
fn a_path_is_read_as_the_file_layer_reads_it() {
    // A store in a directory below another, which the making makes.
    let vfs = sim();
    vfs.create_dir(Path::new("/data")).expect("a directory");
    let at = Path::new("/data/store");
    let mut making = Store::make(Arc::new(vfs.clone()), at, Options::default()).expect("a making");
    fill(&mut making, 3, 1);
    drop(making.finish(first(None)).expect("a store"));
    Store::open(Arc::new(vfs.clone()), at, Options::default()).expect("the store");
    // Where the directory above is missing, nothing can be made.
    assert!(matches!(
        Store::make(
            Arc::new(vfs),
            Path::new("/nowhere/store"),
            Options::default()
        ),
        Err(Error::Io { .. })
    ));
}

#[test]
fn a_background_view_beside_a_reader_changes_nothing_of_a_small_pool() {
    // A reader walks 400 pages in a drawn order through a pool that holds
    // a twentieth of them and a fifth of them. The same walk with a view
    // of the background that reads four other pages behind each of its
    // reads brings in and evicts as many frames, read for read.
    const PAGES: u32 = 400;
    const READS: u32 = 2_000;
    for frames in [20, 80] {
        let walk = |beside: bool| {
            let vfs = sim();
            let options = Options {
                pool_bytes: frames * PAGE_SIZE,
                ..Options::default()
            };
            let store = made(&vfs, options, PAGES, 4).expect("a store");
            let view = store.view();
            let background = view.for_background();
            let mut draws = [0x9E37_79B9_7F4A_7C15_u64, 0xD1B5_4A32_D192_ED03];
            let mut draw = |which: usize| {
                let state = &mut draws[which];
                *state ^= *state << 13;
                *state ^= *state >> 7;
                *state ^= *state << 17;
                1 + (*state % u64::from(PAGES)) as u32
            };
            let before = store.stats();
            let mut misses = Vec::with_capacity(READS as usize);
            for _ in 0..READS {
                let inserted = store.stats().pool.inserted;
                view.page(page(draw(0))).expect("a page");
                misses.push(store.stats().pool.inserted != inserted);
                for _ in 0..4 * u32::from(beside) {
                    background.page(page(draw(1))).expect("a page");
                }
            }
            let after = store.stats();
            let read_from_files = after.brought_in - before.brought_in;
            (
                misses,
                after.pool.inserted - before.pool.inserted,
                after.pool.evicted - before.pool.evicted,
                read_from_files,
            )
        };
        let (alone, inserted, evicted, read) = walk(false);
        let (beside, inserted_beside, evicted_beside, read_beside) = walk(true);
        eprintln!(
            "a pool of {frames} frames for {PAGES} pages, {READS} reads of a reader: \
             {inserted} frames brought in and {evicted} evicted alone, {inserted_beside} and \
             {evicted_beside} beside a background view that read {} pages from the files",
            read_beside - inserted_beside
        );
        assert_eq!(
            alone, beside,
            "{frames}: the reader misses at the same reads"
        );
        assert_eq!((inserted, evicted), (inserted_beside, evicted_beside));
        assert_eq!(
            read, inserted,
            "{frames}: a reader's miss is a read of a file"
        );
        assert!(inserted > u64::from(READS) / 2 && evicted > 0, "{frames}");
    }
}
