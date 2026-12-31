//! What a write-back wrote, in the pool from its hand-over on (W16).

use lignin_format::v2::PAGE_SIZE;

use super::*;
use crate::v2::store::View;

/// The place that the newest state of `store` has `number` at.
fn place_of(store: &Store, number: u32) -> Place {
    let view = store.view();
    (view.table().place(page(number))).expect("the page has a place")
}

/// Reads the page `number` through `view` and holds it to the bytes it
/// was written with.
fn read(view: &View, number: u32, salt: u8) {
    let pin = view.page(page(number)).expect("a page");
    let long = LongPage::from_opened(&pin).expect("a long page");
    assert_eq!(long.bytes(), payload(number, salt), "page {number}");
}

/// What the pool counted as come in, and how many frames it has.
fn in_the_pool(store: &Store) -> (u64, u64) {
    let pool = store.stats().pool;
    (pool.inserted, pool.frames)
}

#[test]
fn what_a_write_back_wrote_is_read_behind_its_hand_over_with_no_image_from_a_file() {
    let vfs = sim(71);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // A reader has the page 1, which the write-backs name as their top,
    // and the pages 2, 3 and 5 in the pool. The page 4 was never asked
    // for.
    for number in [1, 2, 3, 5] {
        read(&store.view(), number, 0);
    }
    let before: Vec<(u32, Place)> = [2, 3, 4, 5]
        .map(|number| (number, place_of(&store, number)))
        .to_vec();
    for (number, place) in &before {
        assert_eq!(store.core.pool.holds(*place), *number != 4, "page {number}");
    }

    // A write-back writes the four again and two new pages. Until its
    // hand-over nothing of it is in the pool.
    let waiting = in_the_pool(&store);
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 3, 4, 5], 2, &[], 1).expect("made");
    assert_eq!(in_the_pool(&store), waiting);
    let counted = store.stats();
    let view = made.hand_over().expect("a hand-over");

    // Behind it the pool has the new image of each page whose image
    // before it held, and of each new page; and not that of the page 4.
    let written: Vec<u32> = [2, 3, 5].into_iter().chain(new.iter().copied()).collect();
    for number in &written {
        assert!(
            store.core.pool.holds(place_of(&store, *number)),
            "page {number}"
        );
    }
    assert!(!store.core.pool.holds(place_of(&store, 4)));
    // The images before are gone from it: nothing holds the state
    // before, so their places are free.
    for (number, place) in &before {
        assert!(!store.core.pool.holds(*place), "page {number}, as it was");
    }
    // Whoever touches those pages again is given them with no image
    // from a file, and nothing was evicted for them.
    for number in &written {
        read(&view, *number, 1);
    }
    let after = store.stats();
    assert_eq!(after.brought_in, counted.brought_in);
    assert_eq!(after.pool.evicted, 0);
    assert_eq!(after.pool.overflowed, 0);
    // The page 4 comes from its file, as it would have before.
    read(&view, 4, 1);
    assert_eq!(store.stats().brought_in, counted.brought_in + 1);

    // A view of this epoch is held over the next hand-over, which writes
    // the pages 2 and 3 again.
    let held = store.view();
    let before: Vec<(u32, Place)> = [2, 3]
        .map(|number| (number, place_of(&store, number)))
        .to_vec();
    let (made, _) = write_back(&store, MADE_AT + 1, &[2, 3], 0, &[], 2).expect("made");
    let next = made.hand_over().expect("a hand-over");
    let counted = store.stats().brought_in;
    // The new images are in the pool, and those before stay in it: the
    // view that is held reads its own with no image from a file.
    for (number, place) in &before {
        assert!(store.core.pool.holds(*place), "page {number}, as it was");
        assert!(
            store.core.pool.holds(place_of(&store, *number)),
            "page {number}"
        );
        read(&held, *number, 1);
        read(&next, *number, 2);
    }
    assert_eq!(store.stats().brought_in, counted);
    // Once nothing holds that state, the beginning of the next
    // write-back finds its places free, and the pool lets go of them.
    drop((held, view));
    for (number, place) in &before {
        assert!(store.core.pool.holds(*place), "page {number}, as it was");
    }
    drop(store.write_back().expect("a session"));
    for (number, place) in &before {
        assert!(!store.core.pool.holds(*place), "page {number}, as it was");
        assert!(
            store.core.pool.holds(place_of(&store, *number)),
            "page {number}"
        );
    }
    assert_eq!(store.stats().pool.evicted, 0);

    let mut all = made_pages();
    all.extend([(2, 2), (3, 2), (4, 1), (5, 1)]);
    all.extend(new.iter().map(|number| (*number, 1)));
    assert_eq!(reads(&store, &expected(&all)), Ok(()));
}

#[test]
fn a_pool_smaller_than_a_write_back_keeps_its_bound_and_brings_in_no_more_than_it_did() {
    /// The frames that the pool of this test has room for, in one ring.
    const ROOM: u64 = 8;
    let vfs = sim(72);
    let options = Options {
        pool_bytes: ROOM as usize * PAGE_SIZE,
        ..in_order()
    };
    let store = made(&vfs, options);
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let bounded = |store: &Store| {
        let pool = store.stats().pool;
        assert!(pool.frames <= ROOM && pool.overflowed == 0, "{pool:?}");
    };
    // A reader fills the pool: the page 1, which the write-back names as
    // its top and does not write, and the pages 2 to 8.
    for number in 1..=8 {
        read(&store.view(), number, 0);
    }
    assert_eq!(store.stats().pool.frames, ROOM);

    // A write-back of 30 pages: the pages 2 to 5 again, whose images the
    // pool holds, the pages 9 to 12 again, whose images it does not
    // hold, and 22 new ones.
    let again = [2, 3, 4, 5, 9, 10, 11, 12];
    let waiting = in_the_pool(&store);
    let (made, new) = write_back(&store, MADE_AT + 1, &again, 22, &[], 1).expect("made");
    assert_eq!(in_the_pool(&store), waiting);
    let written: Vec<u32> = again.iter().chain(&new).copied().collect();
    assert_eq!(written.len(), 30);
    let counted = store.stats();
    let view = made.hand_over().expect("a hand-over");
    let handed = store.stats();
    bounded(&store);
    // The hand-over read nothing. It brought in as many frames as the
    // pool has room for beside the top, and no more.
    assert_eq!(handed.brought_in, counted.brought_in);
    let came_in = handed.pool.inserted - counted.pool.inserted;
    assert_eq!(came_in, ROOM - 1, "{handed:?}");
    let there: Vec<u32> = (written.iter().copied())
        .filter(|number| store.core.pool.holds(place_of(&store, *number)))
        .collect();
    // Each of the four whose images before the pool held is in it, and
    // took no frame of another: the frames of the images before had
    // left. Three new pages are in it too, and each of those evicted
    // one frame, as its first read would have: the pages 6, 7 and 8 of
    // the reader. No page whose image before the pool did not hold is
    // in it. The top stays.
    let evicted = handed.pool.evicted - counted.pool.evicted;
    assert_eq!(evicted, 3, "{handed:?}");
    assert_eq!(there[..4], [2, 3, 4, 5]);
    assert_eq!(there[4..], new[..3]);
    for number in [1, 6, 7, 8] {
        let stays = number == 1;
        assert_eq!(
            store.core.pool.holds(place_of(&store, number)),
            stays,
            "page {number}"
        );
    }

    // Those are read with no image from a file.
    for number in &there {
        read(&view, *number, 1);
    }
    assert_eq!(store.stats().brought_in, counted.brought_in);
    bounded(&store);
    // Every page that it wrote is touched once. A store that kept only
    // the top read each of the 30 from its file; this one reads those
    // that the pool did not hold, each once.
    for number in &written {
        read(&view, *number, 1);
        bounded(&store);
    }
    let back = store.stats().brought_in - counted.brought_in;
    assert_eq!(back, (written.len() - there.len()) as u64);
    assert!(back < written.len() as u64);

    let mut all = made_pages();
    all.extend(written.iter().map(|number| (*number, 1)));
    assert_eq!(reads(&store, &expected(&all)), Ok(()));
    bounded(&store);
}

#[test]
fn a_write_back_that_fails_or_is_unsettled_or_waits_leaves_nothing_in_the_pool() {
    let vfs = sim(73);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // A view of the epoch before, which has the page 1, the top of the
    // write-backs, and the pages 2 and 3 in the pool.
    let older = store.view();
    for number in [1, 2, 3] {
        read(&older, number, 0);
    }
    let waiting = in_the_pool(&store);
    let unread = store.stats().brought_in;
    let as_before = |salts: [u8; 2]| {
        assert_eq!(in_the_pool(&store), waiting);
        read(&older, 2, 0);
        read(&older, 3, 0);
        read(&store.view(), 2, salts[0]);
        read(&store.view(), 3, salts[1]);
        assert_eq!(store.stats().brought_in, unread);
    };

    // The write of its images is refused: it is not made.
    vfs.add_rule(FaultRule::new(Fault::Enospc).on(OpKind::Write).times(1));
    assert!(matches!(
        write_back(&store, MADE_AT + 1, &[2, 3], 2, &[], 1),
        Err(Error::Io { .. })
    ));
    as_before([0, 0]);

    // One that is in force and waits for its hand-over.
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 3], 2, &[], 1).expect("made");
    as_before([0, 0]);
    // The hand-over brings in the four. The view of the epoch before is
    // held, so its images stay, and it reads them.
    let view = made.hand_over().expect("a hand-over");
    assert_eq!(in_the_pool(&store), (waiting.0 + 4, waiting.1 + 4));
    read(&older, 2, 0);
    read(&older, 3, 0);
    for number in [2, 3].into_iter().chain(new.iter().copied()) {
        read(&view, number, 1);
    }
    assert_eq!(store.stats().brought_in, unread);

    // The sync of the journal is refused: whether the next one is in
    // force is not known, and the session has ended. Nothing of it is in
    // the pool, and each view reads its own images.
    let waiting = in_the_pool(&store);
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::SyncData)
            .skip(1)
            .times(1),
    );
    assert!(matches!(
        write_back(&store, MADE_AT + 1, &[2, 3], 1, &[], 2),
        Err(Error::Unsettled { .. })
    ));
    assert!(store.ended().is_some());
    assert_eq!(in_the_pool(&store), waiting);
    read(&older, 2, 0);
    read(&older, 3, 0);
    for number in [2, 3].into_iter().chain(new.iter().copied()) {
        read(&view, number, 1);
        read(&store.view(), number, 1);
    }
    assert_eq!(store.stats().brought_in, unread);
}

#[test]
fn what_a_write_back_wrote_stays_out_of_the_pool_behind_a_hand_over_that_overtook_its_own() {
    let vfs = sim(74);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // A reader has the pages 1, 2 and 3 in the pool.
    for number in [1, 2, 3] {
        read(&store.view(), number, 0);
    }

    // A write-back writes the page 2 again. Its hand-over goes as far as
    // the newest state of the store, and its frame waits.
    let (mut first, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("made");
    let epoch = first.publish().expect("the first part of a hand-over");
    assert_eq!(store.view().table().epoch(), epoch);
    assert_eq!(first.written.len(), 1);
    let lay = place_of(&store, 2);
    assert!(!store.core.pool.holds(lay));

    // Two more are handed over before it comes in, as another thread
    // hands them over: one writes the page 2 again, which leaves its
    // place free, and the next is given that place and writes the page 3
    // there.
    let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 2).expect("made");
    drop(made.hand_over().expect("a hand-over"));
    assert!(place_of(&store, 2) != lay);
    let (made, _) = write_back(&store, MADE_AT + 1, &[3], 0, &[], 3).expect("made");
    let view = made.hand_over().expect("a hand-over");
    assert_eq!(place_of(&store, 3), lay);
    assert!(store.core.pool.holds(lay));

    // The rest of the first hand-over. Its frame is the image of the
    // page 2 as it was, for a place that has the page 3 now: it stays
    // out, and the page 3 is read as it is, with no image from a file.
    let waiting = in_the_pool(&store);
    let counted = store.stats().brought_in;
    store.keep_top(&first.top).expect("a view");
    store.bring_in(epoch, first.written);
    assert_eq!(in_the_pool(&store), waiting);
    read(&view, 3, 3);
    assert_eq!(store.stats().brought_in, counted);
    // The page 2 as the second one wrote it comes from its file: when
    // that one was made, the pool had no image of the page.
    read(&store.view(), 2, 2);
    assert_eq!(store.stats().brought_in, counted + 1);

    let mut all = made_pages();
    all.extend([(2, 2), (3, 3)]);
    assert_eq!(reads(&store, &expected(&all)), Ok(()));
}

#[test]
fn what_a_write_back_wrote_comes_in_behind_a_commit_that_adopted_a_page_meanwhile() {
    let vfs = sim(75);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    for number in [1, 2] {
        read(&store.view(), number, 0);
    }
    let (mut made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("made");
    let epoch = made.publish().expect("the first part of a hand-over");
    let table = Arc::clone(store.view().table());

    // A commit adopts the page of a load before the frame comes in. The
    // newest state is another one, of the same epoch, in which every
    // page of the write-back lies where it lay.
    let (load, adopted) = loaded(&store, 1, 7);
    (store.commit(&group(MADE_AT + 2, &adopted), Some(&load))).expect("a commit");
    assert!(!Arc::ptr_eq(store.view().table(), &table));
    assert_eq!(store.view().table().epoch(), epoch);
    let lay = place_of(&store, 2);
    assert_eq!(table.place(page(2)), Some(lay));
    assert!(!store.core.pool.holds(lay));

    // The rest of the hand-over brings it in, and the page is read with
    // no image from a file.
    let view = store.keep_top(&made.top).expect("a view");
    store.bring_in(epoch, made.written);
    assert!(store.core.pool.holds(lay));
    let counted = store.stats().brought_in;
    read(&view, 2, 1);
    assert_eq!(store.stats().brought_in, counted);
}

#[test]
fn a_place_that_a_load_was_given_since_it_was_free_keeps_its_frame_when_a_write_back_begins() {
    let vfs = sim(76);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    for number in [1, 2] {
        read(&store.view(), number, 0);
    }
    // A view of this epoch is held over a hand-over that writes the page
    // 2 again: the place of its image before is not free, and the pool
    // keeps the frame.
    let held = store.view();
    let lay = place_of(&store, 2);
    let (made, _) = write_back(&store, MADE_AT + 1, &[2], 0, &[], 1).expect("made");
    drop(made.hand_over().expect("a hand-over"));
    assert!(store.core.pool.holds(lay));

    // The view is let go of. The load that begins then finds the place
    // free and is given it: it writes a page there, which a commit
    // adopts and a reader asks for.
    drop(held);
    let (load, adopted) = loaded(&store, 1, 7);
    assert_eq!(adopted[0].place, lay);
    assert!(!store.core.pool.holds(lay));
    (store.commit(&group(MADE_AT + 2, &adopted), Some(&load))).expect("a commit");
    let number = adopted[0].page.get();
    read(&store.view(), number, 7);
    assert!(store.core.pool.holds(lay));

    // The write-back that begins next takes from the ledger the places
    // that became free since the last one. This one is free no more: the
    // pool keeps its frame, and the page is read with no image from a
    // file.
    let counted = store.stats().brought_in;
    drop(store.write_back().expect("a session"));
    assert!(store.core.pool.holds(lay));
    read(&store.view(), number, 7);
    assert_eq!(store.stats().brought_in, counted);
}

#[test]
fn a_hand_over_that_cannot_read_its_top_brings_in_nothing_of_what_it_wrote() {
    let vfs = sim(77);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    // A reader has the pages 2 and 3 in the pool, and not the page 1,
    // which the write-back names as its top and does not write.
    for number in [2, 3] {
        read(&store.view(), number, 0);
    }
    let before = [2, 3].map(|number| place_of(&store, number));
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 3], 1, &[], 1).expect("made");
    let written: Vec<u32> = [2, 3].into_iter().chain(new.iter().copied()).collect();

    // The hand-over reads the top for the view that keeps it, and the
    // read is refused: the call fails behind its publication.
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::Read).times(1));
    assert!(matches!(made.hand_over(), Err(Error::Io { .. })));
    // The newest state is that of the write-back. The images before are
    // gone from the pool, whose places are free, and none of those that
    // it wrote came in.
    assert_eq!(store.stats().pool.frames, 0);
    for place in before {
        assert!(!store.core.pool.holds(place));
    }
    // Each is read from its file, as the write-back left it.
    let counted = store.stats().brought_in;
    for number in &written {
        read(&store.view(), *number, 1);
    }
    assert_eq!(store.stats().brought_in, counted + written.len() as u64);

    let mut all = made_pages();
    all.extend(written.iter().map(|number| (*number, 1)));
    assert_eq!(reads(&store, &expected(&all)), Ok(()));
}
