//! What a version pin costs write-back and whoever commits
//! (`transactions.md` PN7, FL5, PV3). The page versions that no pin can
//! see fold and go as they do with no pin, and the ones a pin can see make
//! no committer wait.

use super::*;

/// A store whose committers are made to wait at 100 bytes of pending
/// values.
fn small_bound() -> Db {
    Db::with(FlushConfig {
        max_pending_bytes: 100,
        ..FlushConfig::new(Db::SIZE)
    })
}

fn value(at: (u32, u16), value: Val) -> Op {
    Op::Value {
        page: page(at.0),
        slot: slot(at.1),
        value,
    }
}

/// FL5 under a held snapshot: the snapshot reads a page version that was
/// superseded with its value pending. The pool keeps that version, value
/// and all, for as long as the snapshot lives, and no turn of write-back
/// can lower it. It is more than the bound on pending bytes, and no
/// committer waits for it: what a committer waits for must be able to
/// happen while it waits.
#[test]
fn a_committer_never_waits_for_the_values_a_pin_keeps() {
    let db = small_bound();
    // The snapshot pins the commit that gave the cell its long value, and
    // the next commit replaces the value before write-back has placed it.
    let pinned = db.commit(&[insert((3, 1), b"c", long(1, 2000))]);
    db.versions.pin(pinned);
    db.commit(&[value((3, 1), long(2, 2000))]);
    assert!(!db.wb().has_room(), "two pending values of 2000 bytes");

    // The turn the committer waits for places the second value and keeps
    // the snapshot's page version for its readers. That is all a turn can
    // do, and it is enough.
    assert_eq!(db.wb().wait_for_room().expect("room"), Room::Free);
    assert_eq!((db.pool.held_bytes(), db.pool.pending_bytes()), (2000, 0));
    assert_eq!(db.pool.reclaim(&db.versions), 0, "the snapshot reads it");
    assert!(db.wb().has_room());

    // Commit after commit finds room at once, with the snapshot held and
    // its value in the pool.
    let before = db.stats();
    for round in 0..5 {
        db.commit(&[hash((3, 1), round)]);
        assert!(db.wb().has_room());
        assert_eq!(db.wb().wait_for_room().expect("room"), Room::Free);
        assert_eq!(db.pool.reclaim(&db.versions), 0);
    }
    let after = db.stats();
    assert_eq!(
        (after.room_waits, after.room_stalls),
        (before.room_waits, 0)
    );
    assert_eq!(db.pool.held_bytes(), 2000);
    db.check_warm();

    // The snapshot goes, and what was kept for it goes with it.
    db.versions.unpin();
    assert_eq!(db.pool.reclaim(&db.versions), 1);
    assert_eq!(db.pool.held_bytes(), 0);
    db.wb().pass().expect("a pass");
    db.check_cold();
}

/// PN7 under a held snapshot: a pin never blocks a commit, and costs
/// memory for the page versions it can see and no others. Commits that
/// each replace a pending value leave page versions that were born after
/// the snapshot and superseded since, each kept in the pool with its
/// value, and together more bytes than the bound on pending values. No
/// pin can see them, so they go at the next reclaim, with the snapshot
/// held, and no commit waits.
#[test]
fn the_versions_born_and_superseded_after_a_pin_wait_for_no_pin() {
    let db = small_bound();
    db.commit(&[insert((3, 1), b"c", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    let pinned = db.versions.pin_latest();

    for round in 0..10 {
        db.commit(&[value((3, 1), long(round, 2000))]);
    }
    // One pass: the nine versions in between were superseded with their
    // values pending, and are kept for readers. A copy carries on what is
    // attached to the page, so the version after the first value holds
    // one value, the next two, and the ninth nine.
    let pass = db.wb().pass().expect("a pass");
    assert_eq!((pass.written, pass.held), (1, 9));
    assert_eq!(db.pool.census().held, 9);
    assert_eq!(db.pool.held_bytes(), (1..=9).sum::<usize>() * 2000);
    assert!(db.pool.held_bytes() > db.state.config().max_pending_bytes);

    // No pin is on a version at which one of them is the page.
    assert_eq!(db.pool.reclaim(&db.versions), 9);
    assert_eq!((db.pool.census().held, db.pool.held_bytes()), (0, 0));
    assert_eq!(db.wb().wait_for_room().expect("room"), Room::Free);
    assert_eq!(db.stats().room_stalls, 0);
    assert_eq!(db.versions.readable(), [pinned, db.latest()]);
    db.check_warm();
    db.check_cold();
}

/// The versions of a page that are born and superseded after a snapshot
/// was taken fold into one block, as they do with no snapshot: no pin can
/// see them, so none of them needs a block of its own.
#[test]
fn the_commits_after_a_pin_fold_into_one_run() {
    let db = Db::new();
    db.commit(&[insert((1, 1), b"k", inline(&noise(1, 1000)))]);
    db.wb().pass().expect("a pass");
    let pinned = db.commit(&[hash((1, 1), 100)]);
    db.wb().pass().expect("a pass");
    db.versions.pin(pinned);
    let before = db.stats();
    for round in 0..4u8 {
        db.commit(&[hash((1, 1), round)]);
    }

    let pass = db.wb().pass().expect("a pass");
    assert_eq!((pass.written, pass.held, pass.waiting), (1, 3, 0));
    let after = db.stats();
    assert_eq!(db.shape(page(1)), "Bdd");
    let versions: Vec<_> = (db.chain(page(1)).iter())
        .map(|link| link.version)
        .collect();
    assert_eq!(versions, [version(1), pinned, db.latest()]);
    // One run with the four hashes.
    assert_eq!(after.delta_bytes - before.delta_bytes, 4 + 4 * 35);
    assert_eq!(db.pool.reclaim(&db.versions), 3);
    db.check_cold();
}

/// Two snapshots, and versions between them that neither can see: each
/// folds into the next version that a snapshot, or a reader of the latest
/// version, reads.
#[test]
fn a_version_between_two_pins_folds_into_the_next_that_a_pin_reads() {
    let db = Db::new();
    db.commit(&[insert((1, 1), b"k", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    db.commit(&[hash((1, 1), 2)]);
    let first = db.commit(&[hash((1, 1), 3)]);
    db.commit(&[hash((1, 1), 4)]);
    let second = db.commit(&[hash((1, 1), 5)]);
    db.commit(&[hash((1, 1), 6)]);
    db.commit(&[hash((1, 1), 7)]);
    db.versions.pin(first);
    db.versions.pin_second(second);

    let pass = db.wb().pass().expect("a pass");
    assert_eq!((pass.written, pass.held), (3, 3));
    assert_eq!(db.shape(page(1)), "Bddd");
    let versions: Vec<u64> = (db.chain(page(1)).iter())
        .map(|link| link.version.get())
        .collect();
    assert_eq!(versions, [1, 3, 5, 7]);
    assert_eq!(db.pool.reclaim(&db.versions), 3);
    assert_eq!(db.versions.readable(), [first, second, db.latest()]);
    db.check_warm();
    db.check_cold();
}

/// A page that is made and freed after a snapshot was taken, with nothing
/// of it written back, keeps no frame for that snapshot: round after
/// round, what the pool holds for readers is back at nothing.
#[test]
fn a_page_made_and_freed_after_a_pin_keeps_no_frame_for_it() {
    let db = Db::new();
    db.commit(&[insert((1, 1), b"k", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    db.versions.pin_latest();

    for round in 0..8u8 {
        db.commit(&[insert((5, 1), b"k", inline(b"v"))]);
        db.commit(&[hash((5, 1), round)]);
        db.commit(&[Op::Free { page: page(5) }]);
        assert_eq!(db.pool.census().held, 2, "round {round}");
        // What was never written back of it is held for readers, and no
        // reader can see a page that was made after the oldest pin.
        assert_eq!(db.pool.reclaim(&db.versions), 2, "round {round}");
        assert_eq!(db.pool.census().held, 0);
    }
    db.wb().pass().expect("a pass");
    db.check_warm();
    db.check_cold();
}

/// Two snapshots, and images of a page between them that neither is
/// given. The pass that writes a newer image trims them, with both
/// snapshots held, and each snapshot reads its page version from the
/// segments as before (`page-table.md` T11). No page waits for a
/// snapshot to go.
#[test]
fn the_links_between_two_pins_go_while_both_are_held() {
    let db = Db::with(FlushConfig {
        max_chain_deltas: 0,
        ..FlushConfig::new(Db::SIZE)
    });
    let waiting = |db: &Db| db.state.files.lock().expect("the files").untrimmed.len();
    let first = db.commit(&[insert((1, 1), b"k", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    db.versions.pin(first);
    for round in 0..3 {
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
        // The first snapshot's image, and the newest.
        assert_eq!(db.shape(page(1)), "BB");
    }
    assert_eq!(db.dead_blocks(), 2);
    let second = db.latest();
    db.versions.pin_second(second);
    for round in 3..6 {
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
        assert_eq!(db.shape(page(1)), "BBB");
        assert_eq!(waiting(&db), 0);
    }
    let born = |db: &Db| -> Vec<CommitVersion> {
        (db.chain(page(1)).iter().map(|link| link.version)).collect()
    };
    assert_eq!(born(&db), [first, second, db.latest()]);
    assert_eq!(db.dead_blocks(), 4);
    db.check_cold();

    // The first snapshot goes. The next image of the page takes with it
    // what that snapshot alone was given.
    db.versions.unpin();
    db.commit(&[hash((1, 1), 9)]);
    db.wb().pass().expect("a pass");
    assert_eq!(born(&db), [second, db.latest()]);
    assert_eq!(db.dead_blocks(), 6);
    db.check_cold();
}

/// A page that is freed and made again under its id after a snapshot was
/// taken. The snapshot reads the old page. While no reader is on a version
/// at which the page is free, the free link goes from between the two
/// images as soon as the new page has its own. A snapshot that is on such
/// a version keeps the free link, which says to it that the page has no
/// version there.
#[test]
fn a_free_link_stays_between_two_images_only_for_a_pin_that_finds_the_page_free() {
    let db = Db::new();
    db.commit(&[
        insert((5, 1), b"old", inline(b"v")),
        insert((6, 1), b"k", inline(b"v")),
    ]);
    db.wb().pass().expect("a pass");
    db.versions.pin(db.latest());
    db.commit(&[Op::Free { page: page(5) }]);
    db.commit(&[insert((5, 3), b"new", inline(b"w"))]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(5)), "BB");
    db.check_cold();

    // The page is freed again, and a second snapshot is taken while it is
    // free. The page that is made under the id after that leaves the free
    // link where it is, and the image of the page between the snapshots
    // goes.
    db.commit(&[Op::Free { page: page(5) }]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(5)), "BBF");
    let free_at = db.latest();
    db.versions.pin_second(free_at);
    db.commit(&[insert((5, 2), b"again", inline(b"x"))]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(5)), "BFB");
    let cold = new_pool(db.size);
    let found = db
        .loader(&cold)
        .get(page(5), free_at, &mut LoadBuffers::new());
    assert!(
        matches!(found, Err(LoadError::NoPage { freed, .. }) if freed == Some(free_at)),
        "the page at {free_at}"
    );
    db.check_cold();
}
