//! The accounting and the trimming: what is live, what a pin keeps, and
//! which chains a pass shortens.

use super::*;

/// The accounting agrees with a walk over every segment and a read of
/// every chain, block for block, while pages are written again and again.
#[test]
fn a_block_is_live_while_a_link_points_to_it() {
    let db = churned(13);
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    assert!(
        space.segments.len() > 3,
        "{} segments",
        space.segments.len()
    );
    // Write-back trimmed what it superseded, so most of what the sealed
    // segments hold is dead, and nothing is pinned.
    assert!(space.dead_bytes() > space.live_bytes(), "{space:?}");
    assert_eq!(space.pinned_bytes(), 0);
    assert_eq!(space.block_bytes(), space.live_bytes() + space.dead_bytes());
    let share = space.dead_bytes() as f64 * 100.0 / space.block_bytes() as f64;
    assert!((space.dead_percent() - share).abs() < 1e-9);
    assert_eq!(space.oldest_pin, Some(db.latest()));
    // The read changed nothing.
    assert_eq!(state.stats(), CleanerStats::default());
    assert_eq!(state.space(), Space::default());
}

/// A store with no block has no dead space, and a share of nothing is 0.
#[test]
fn a_store_with_no_block_has_no_dead_space() {
    let db = Db::with(small_segments());
    let state = CleanerState::new(eager());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    assert!(space.segments.is_empty());
    assert_eq!((space.block_bytes(), space.dead_percent()), (0, 0.0));
    assert!(space.segment(FileId::MIN).is_none());
    let pass = cleaner.pass().expect("a pass");
    assert!(pass.scanned && !pass.progressed(), "{pass:?}");
}

/// The footer of a sealed segment is no block: a segment whose blocks all
/// have their links has no dead byte, sealed or not.
#[test]
fn headers_and_footers_are_not_counted() {
    let db = Db::with(small_segments());
    for id in 1..=6 {
        db.commit(&[insert((id, 1), b"key", inline(&noise(u64::from(id), 200)))]);
    }
    db.wb().pass().expect("a pass");
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    let sealed = space
        .segments
        .iter()
        .filter(|segment| segment.state == FileState::Sealed)
        .count();
    assert!(sealed >= 1 && sealed < space.segments.len(), "{space:?}");
    assert_eq!(space.dead_bytes(), 0);
    for segment in &space.segments {
        let extent = db.segments.extents();
        let end = extent
            .iter()
            .find(|extent| extent.file == segment.file)
            .expect("the segment")
            .end;
        let sealed = segment.state == FileState::Sealed;
        assert_eq!(end - 20 > segment.block_bytes, sealed, "{segment:?}");
        assert_eq!(segment.has_writer, !sealed);
    }
    // Nothing is dead, so a pass moves nothing and retires nothing.
    let pass = cleaner.pass().expect("a pass");
    assert_eq!((pass.blocks_moved, pass.retired), (0, 0));
}

/// A version pin keeps the links that readers at it are given, and the
/// accounting says how many bytes that is (PN7). They are live: the
/// cleaner moves them like any other block and trims nothing a pinned
/// reader needs.
#[test]
fn what_a_pin_keeps_is_live_and_is_reported() {
    let db = Db::with(small_segments());
    db.commit(&[insert((1, 1), b"a", inline(&noise(1, 150)))]);
    db.wb().pass().expect("a pass");
    db.versions.pin(db.latest());
    for round in 1..=6 {
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
    }
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    // The page has the image the pin reads and its newest one: write-back
    // trimmed the versions between them, which no reader is given. A
    // reader at the latest version needs the newest image alone.
    assert_eq!(db.shape(page(1)), "BB");
    let newest = db
        .chain(page(1))
        .last()
        .and_then(Link::location)
        .expect("an image");
    assert_eq!(
        space.pinned_bytes(),
        space.live_bytes() - u64::from(newest.len)
    );
    assert_eq!(space.oldest_pin, Some(version(1)));

    let done = settle(&cleaner);
    assert_eq!(done.links_trimmed, 0, "{done:?}");
    assert_eq!(db.shape(page(1)), "BB");
    db.check_cold();

    // Once the pin is gone, its link goes, and with it what it kept.
    db.versions.unpin();
    let done = settle(&cleaner);
    assert_eq!(done.links_trimmed, 1, "{done:?}");
    assert_eq!(db.shape(page(1)), "B");
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    assert_eq!(space.pinned_bytes(), 0);
    db.check_cold();
}

/// The chain of a freed page goes whole once no reader is below the
/// freeing version, and not before (`page-table.md` T11). Write-back does
/// not trim it: the page gets no base image any more.
#[test]
fn the_chain_of_a_freed_page_goes_once_no_reader_can_ask_for_the_page() {
    let db = Db::with(small_segments());
    db.commit(&[
        insert((1, 1), b"a", inline(&noise(1, 150))),
        insert((2, 1), b"b", inline(&noise(2, 150))),
    ]);
    db.wb().pass().expect("a pass");
    db.commit(&[hash((1, 1), 1)]);
    db.wb().pass().expect("a pass");
    let before = db.latest();
    db.versions.pin(before);
    db.commit(&[Op::Free { page: page(1) }]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BdF");

    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let pass = cleaner.pass().expect("a pass");
    assert_eq!(pass.links_trimmed, 0, "a reader at {before} reads the page");
    assert_eq!(db.shape(page(1)), "BdF");
    assert_eq!(db.table.trimmed_free(), None);
    db.check_warm();

    db.versions.unpin();
    let pass = cleaner.pass().expect("a pass");
    assert_eq!(pass.links_trimmed, 2, "{pass:?}");
    assert_eq!(db.shape(page(1)), "");
    assert_eq!(db.table.trimmed_free(), Some(db.latest()));
    assert_eq!(state.stats().links_trimmed, 2);
    assert!(state.stats().bytes_trimmed > 0);
    // Write-back counts them as dead, as it counts its own trims.
    let dead: u64 = (db.state.dead_space().values())
        .map(|dead| dead.blocks)
        .sum();
    assert_eq!(dead, 2);
    check_space(&db, &cleaner.space().expect("the space"));
    db.check_warm();
    db.check_cold();

    // The id is used again, and the new page is a page like any other.
    db.commit(&[insert((1, 1), b"again", inline(&noise(7, 90)))]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    settle(&cleaner);
    db.check_cold();
}

/// A free link under the base image of a page that was made again under
/// its id goes once no reader is on a version at which the page is free,
/// and what is older goes with the last reader that is given it. The
/// newer page stays.
#[test]
fn a_free_link_under_a_newer_page_is_trimmed_with_what_is_older() {
    let db = Db::with(small_segments());
    db.commit(&[insert((1, 1), b"a", inline(&noise(1, 150)))]);
    db.wb().pass().expect("a pass");
    db.versions.pin(db.latest());
    db.commit(&[Op::Free { page: page(1) }]);
    db.commit(&[insert((1, 1), b"b", inline(&noise(2, 150)))]);
    db.wb().pass().expect("a pass");
    // The pin is below the freeing version, and no reader is between
    // that version and the one that made the page again.
    assert_eq!(db.shape(page(1)), "BB");
    db.check_cold();
    db.versions.unpin();
    // What the pin was given is the cleaner's to trim.
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let pass = cleaner.pass().expect("a pass");
    assert_eq!(pass.links_trimmed, 1, "{pass:?}");
    assert_eq!(db.shape(page(1)), "B");
    db.check_cold();
}

/// The links that an earlier session left under a newer base image are
/// trimmed: write-back remembers the chains it has to trim for a session
/// only.
#[test]
fn chains_that_an_earlier_session_left_are_trimmed() {
    let db = Db::with(small_segments());
    db.commit(&[insert((1, 1), b"a", inline(&noise(1, 150)))]);
    db.wb().pass().expect("a pass");
    // An operation goes on running, and holds every trim back.
    db.versions.hold_guard();
    for round in 1..=3 {
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
    }
    assert_eq!(db.shape(page(1)), "BddB");
    // The session ends with its operation.
    let db = db.reopen();
    assert_eq!(db.shape(page(1)), "BddB");
    db.wb().pass().expect("a pass");
    assert_eq!(
        db.shape(page(1)),
        "BddB",
        "write-back has nothing to trim by"
    );

    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let pass = cleaner.pass().expect("a pass");
    assert_eq!(pass.links_trimmed, 3, "{pass:?}");
    assert_eq!(db.shape(page(1)), "B");
    db.check_cold();
}

/// Two pins, and versions of a page between them that neither is given.
/// What the accounting calls kept by a pin is the page version each of
/// them reads, and nothing else is left of the page but what the latest
/// version reads. When the older pin goes, the cleaner trims what that pin
/// alone was given, with the newer pin held.
#[test]
fn each_pin_keeps_the_page_version_it_is_given_and_no_other() {
    let db = Db::with(small_segments());
    db.commit(&[insert((1, 1), b"a", inline(&noise(1, 150)))]);
    db.wb().pass().expect("a pass");
    let churn = |rounds: std::ops::Range<u8>| {
        for round in rounds {
            db.commit(&[hash((1, 1), round)]);
            db.wb().pass().expect("a pass");
        }
    };
    churn(1..3);
    let first = db.latest();
    db.versions.pin(first);
    churn(3..10);
    let second = db.latest();
    db.versions.pin_second(second);
    churn(10..17);

    // The blocks a reader at a version is given, by the table.
    let given = |at: CommitVersion| {
        let mut blocks = Vec::new();
        db.table.read(page(1), at, &mut blocks).expect("a version");
        blocks
    };
    let bytes =
        |blocks: &[BlockLocation]| -> u64 { blocks.iter().map(|block| u64::from(block.len)).sum() };
    let (old, mid, new) = (given(first), given(second), given(db.latest()));
    assert!(old
        .iter()
        .all(|block| !mid.contains(block) && !new.contains(block)));
    assert!(mid.iter().all(|block| !new.contains(block)));
    // Every link of the chain is one that a reader is given.
    assert_eq!(db.chain(page(1)).len(), old.len() + mid.len() + new.len());
    assert!(db.dead_blocks() >= 10, "{}", db.dead_blocks());

    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    assert_eq!(space.pinned_bytes(), bytes(&old) + bytes(&mid));
    assert_eq!(space.live_bytes(), space.pinned_bytes() + bytes(&new));
    assert_eq!(space.oldest_pin, Some(first));
    let done = settle(&cleaner);
    assert_eq!(done.links_trimmed, 0, "{done:?}");
    db.check_cold();

    // The older pin goes. What it alone was given is trimmed, and the
    // newer pin reads what it read.
    db.versions.unpin();
    let done = settle(&cleaner);
    assert_eq!(done.links_trimmed, old.len() as u64, "{done:?}");
    assert_eq!(db.chain(page(1)).len(), mid.len() + new.len());
    let space = cleaner.space().expect("the space");
    check_space(&db, &space);
    assert_eq!(space.pinned_bytes(), bytes(&given(second)));
    assert_eq!(space.oldest_pin, Some(second));
    db.check_cold();

    db.versions.unpin_second();
    let done = settle(&cleaner);
    assert_eq!(done.links_trimmed, mid.len() as u64, "{done:?}");
    assert_eq!(db.chain(page(1)).len(), new.len());
    assert_eq!(cleaner.space().expect("the space").pinned_bytes(), 0);
    db.check_cold();
}

#[test]
#[ignore = "prints the fixture"]
fn print_the_fixture() {
    let db = churned(13);
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    let space = cleaner.space().expect("the space");
    println!("{}", describe(&db, &space));
    println!("{:?}", settle(&cleaner));
    let space = cleaner.space().expect("the space");
    println!("{}", describe(&db, &space));
}

/// A chain is trimmed only once the operations that were running when the
/// oldest pin was found to allow it have ended (PN6). An operation that
/// holds no pin reads the latest version of its beginning, and has not
/// looked up every page it will read.
#[test]
fn a_trim_waits_for_the_operations_that_were_running() {
    let db = Db::with(small_segments());
    db.commit(&[insert((1, 1), b"a", inline(&noise(1, 150)))]);
    db.wb().pass().expect("a pass");
    let state = CleanerState::new(moving_only());
    let cleaner = Cleaner::new(db.wb(), &state);
    assert_eq!(cleaner.pass().expect("a pass").links_trimmed, 0);

    // An operation begins and reads the latest version. Then a commit
    // frees the page, and nothing is pinned.
    let reads_at = db.latest();
    db.versions.hold_guard();
    db.commit(&[Op::Free { page: page(1) }]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.versions.oldest_pin(), db.latest());
    for _ in 0..6 {
        let pass = cleaner.pass().expect("a pass");
        assert_eq!(pass.links_trimmed, 0, "an operation reads at {reads_at}");
        assert!(pass.scanned, "the cleaner waits, and looks again");
    }
    assert_eq!(db.shape(page(1)), "BF");
    // The operation looks the page up at its version, with nothing of it
    // in memory, and finds it.
    let cold = crate::flush::tests::new_pool(db.size);
    let loader = crate::load::PageLoader::new(&cold, &db.table, &db.segments, db.size);
    let found = (loader.expect("a loader")).get(page(1), reads_at, &mut Default::default());
    assert_eq!(found.expect("the page at its version").born(), reads_at);

    db.versions.release_guard();
    let pass = cleaner.pass().expect("a pass");
    assert_eq!(pass.links_trimmed, 1, "{pass:?}");
    assert_eq!(db.shape(page(1)), "");
    // An answer about the oldest pin that is lower than one before it
    // allows nothing more, and starts no epoch.
    let epoch = db.versions.next_epoch();
    db.versions.pin(version(1));
    cleaner.pass().expect("a pass");
    db.versions.unpin();
    cleaner.pass().expect("a pass");
    assert_eq!(db.versions.next_epoch().get(), epoch.get() + 1);
}
