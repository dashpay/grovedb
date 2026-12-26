//! The pool: what it answers, what it evicts, and what a top keeps.

use std::sync::Arc;

use lignin_format::v2::{long_page, Image, LongPage, PageNumber, Place};

use super::{Frame, Pin, Pool, PoolStats, Top};
use crate::v2::{error::Error, image::ImageFault};

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn place(index: u32) -> Place {
    Place::new(1, index).expect("a place")
}

fn image(number: u32, at: Place) -> Image {
    long_page(page(number), &number.to_le_bytes(), at).expect("a long page")
}

/// The frame of the page `number` at the place of the same index.
fn frame(number: u32) -> Arc<Frame> {
    Frame::of(&image(number, place(number)), page(number), place(number))
}

fn holds(pool: &Pool, number: u32) -> bool {
    pool.holds(place(number))
}

#[test]
fn a_frame_is_an_image_with_its_place_and_its_number() {
    let mut blank = Frame::blank(page(7), place(40));
    assert_eq!(blank.image()[..], [0; 4096][..]);
    let bytes = image(7, place(40));
    Frame::fill(&mut blank)
        .expect("nobody else holds it")
        .copy_from_slice(&bytes);
    assert_eq!((blank.page, blank.place), (page(7), place(40)));
    assert_eq!(blank.image(), &bytes);
    assert_eq!(format!("{blank:?}"), "Frame(page#7 at file#1@40)");
    // A frame that a second holder has is not filled again.
    let mut shared = Arc::clone(&blank);
    assert!(Frame::fill(&mut shared).is_none());

    // What is made for each page that comes into memory: the image, its
    // number and its place, and the two counts of its holders.
    assert_eq!(std::mem::size_of::<Frame>(), 4096 + 8);
    assert_eq!(
        std::mem::size_of::<Frame>() + 2 * std::mem::size_of::<usize>(),
        4_120
    );
}

#[test]
fn a_pin_is_the_image_it_holds() {
    let frame = frame(7);
    let kept = Pin::kept(frame.image());
    let pooled = Pin::frame(Arc::clone(&frame));
    assert_eq!(*kept, *frame.image());
    assert_eq!(*pooled, *frame.image());
    assert_eq!(
        LongPage::from_opened(&pooled).map(|long| long.bytes().to_vec()),
        Ok(7u32.to_le_bytes().to_vec())
    );
    assert_eq!(format!("{kept:?}"), "Pin(kept by the view)");
    assert_eq!(format!("{pooled:?}"), "Pin(a frame)");
}

#[test]
fn the_pool_answers_for_a_place_with_the_frame_that_was_brought_in() {
    let pool = Pool::new(64);
    assert_eq!(pool.stats(), PoolStats::default());
    assert!(matches!(pool.get(page(7), place(7)), Ok(None)));
    assert!(!holds(&pool, 7));
    let first = pool.insert(frame(7)).expect("a frame");
    assert!(holds(&pool, 7));
    let again = pool
        .get(page(7), place(7))
        .expect("the page")
        .expect("in the pool");
    assert!(Arc::ptr_eq(&first, &again));

    // A second reader that brought the same image in is given the first
    // one's frame.
    let second = pool.insert(frame(7)).expect("a frame");
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(pool.stats().inserted, 1);
    assert_eq!(pool.stats().frames, 1);

    // The pool is asked by place: a frame that holds another page than
    // the one asked for there is a table that names a wrong place.
    for wrong in [
        pool.get(page(8), place(7)).map(drop),
        pool.insert(Frame::of(&image(8, place(7)), page(8), place(7)))
            .map(drop),
    ] {
        match wrong {
            Err(Error::Image {
                page: asked,
                place: at,
                fault:
                    ImageFault::Format(lignin_format::v2::Error::WrongNumber {
                        found: 7,
                        expected: 8,
                    }),
            }) => assert_eq!((asked, at), (page(8), place(7))),
            other => panic!("{other:?}"),
        }
    }
    assert!(format!("{pool:?}").contains("Pool"));
}

#[test]
fn a_place_that_is_written_again_gets_another_frame() {
    let pool = Pool::new(64);
    let old = pool.insert(frame(7)).expect("a frame");
    // The place 7 is written again, with the image of page 9.
    let new = Frame::of(&image(9, place(7)), page(9), place(7));
    pool.replace(Arc::clone(&new));
    let found = pool
        .get(page(9), place(7))
        .expect("the page")
        .expect("in the pool");
    assert!(Arc::ptr_eq(&found, &new));
    // Whoever held the old frame has its image still.
    assert_eq!(old.page, page(7));
    assert_eq!(old.image(), &image(7, place(7)));
    assert_eq!(pool.stats().frames, 1);

    // A place the pool had nothing for.
    pool.replace(frame(3));
    assert!(holds(&pool, 3));
    // A place that holds no image any more.
    pool.forget(place(3));
    pool.forget(place(3));
    assert!(!holds(&pool, 3));
}

#[test]
fn a_full_pool_evicts_what_was_not_asked_for_and_nothing_that_is_held() {
    // One shard of eight frames.
    let pool = Pool::new(8);
    let pinned = pool.insert(frame(1)).expect("a frame");
    for number in 2..=8 {
        pool.insert(frame(number)).expect("a frame");
    }
    assert_eq!(pool.stats().frames, 8);

    // Every frame was asked for when it came in. The ninth makes the hand
    // go round once to clear that, and takes the first frame that nobody
    // holds: the second.
    pool.insert(frame(9)).expect("a frame");
    assert!(holds(&pool, 1), "a frame that is held is not evicted");
    assert!(!holds(&pool, 2));
    assert_eq!(pool.stats().evicted, 1);

    // A frame that is asked for again is passed over once more.
    pool.get(page(3), place(3))
        .expect("the page")
        .expect("in the pool");
    pool.insert(frame(10)).expect("a frame");
    assert!(holds(&pool, 3) && !holds(&pool, 4));

    // A frame that was retired is taken when the hand comes to it, though
    // it was asked for since the hand last came by: the three frames
    // before it go first, and then it.
    pool.get(page(8), place(8))
        .expect("the page")
        .expect("in the pool");
    pool.retire(place(8));
    pool.retire(place(77));
    for number in 11..=13 {
        pool.insert(frame(number)).expect("a frame");
    }
    assert!(holds(&pool, 8) && !holds(&pool, 7));
    pool.insert(frame(14)).expect("a frame");
    assert!(!holds(&pool, 8));
    assert_eq!(pool.stats().frames, 8);
    assert_eq!(pool.stats().evicted, 6);
    drop(pinned);
}

#[test]
fn a_pool_whose_every_frame_is_held_grows() {
    let pool = Pool::new(8);
    let held: Vec<_> = (1..=8)
        .map(|number| pool.insert(frame(number)).expect("a frame"))
        .collect();
    pool.insert(frame(9)).expect("a frame");
    let stats = pool.stats();
    assert_eq!((stats.frames, stats.overflowed, stats.evicted), (9, 1, 0));
    // Once the frames are let go of, the pool takes them back in turn.
    drop(held);
    for number in 10..=30 {
        pool.insert(frame(number)).expect("a frame");
    }
    let stats = pool.stats();
    assert_eq!(stats.frames, 9, "{stats:?}");
    assert_eq!(stats.evicted, 21, "{stats:?}");
}

#[test]
fn a_frame_that_left_the_pool_otherwise_gives_its_turn_to_the_next() {
    let pool = Pool::new(8);
    for number in 1..=8 {
        pool.insert(frame(number)).expect("a frame");
    }
    // The place 1 holds no image any more: its frame leaves the pool and
    // the hand's round, so the next frame comes in with nothing evicted,
    // and the one after it evicts one.
    pool.forget(place(1));
    assert_eq!(pool.stats().frames, 7);
    pool.insert(frame(9)).expect("a frame");
    assert_eq!((pool.stats().frames, pool.stats().evicted), (8, 0));
    pool.insert(frame(10)).expect("a frame");
    let stats = pool.stats();
    assert_eq!((stats.frames, stats.evicted), (8, 1), "{stats:?}");
    assert!(!holds(&pool, 1));
}

#[test]
fn a_pool_has_room_for_what_it_was_made_for() {
    // Small and large pools, and one of no frame at all, which has one.
    for (frames, shards) in [
        (0, 1),
        (1, 1),
        (8, 1),
        (15, 1),
        (16, 2),
        (100, 8),
        (65_536, 64),
    ] {
        let pool = Pool::new(frames);
        assert_eq!(pool.shards.len(), shards, "{frames}");
        assert!(pool.room * shards >= frames.max(1), "{frames}");
        assert!(pool.room * shards < frames.max(1) + shards, "{frames}");
    }
    // Frames of many places spread over the shards: none takes them all.
    let pool = Pool::new(1_024);
    for number in 1..=1_024 {
        pool.insert(frame(number)).expect("a frame");
    }
    let stats = pool.stats();
    assert!(stats.frames > 900, "{stats:?}");
    for number in 1..=1_024 {
        if let Some(found) = pool.get(page(number), place(number)).expect("the page") {
            assert_eq!(found.page, page(number));
        }
    }
}

#[test]
fn a_top_finds_the_pages_it_keeps() {
    let none = Top::default();
    assert_eq!(none.len(), 0);
    assert!(none.get(page(1)).is_none());
    assert_eq!(none.frames().count(), 0);
    assert_eq!(format!("{none:?}"), "Top(0 pages)");
    assert_eq!(Top::of(Vec::new()).len(), 0);

    // Three hundred pages, some of them named twice.
    let frames: Vec<_> = (1..=300).chain(1..=20).map(frame).collect();
    let top = Top::of(frames);
    assert_eq!(top.len(), 300);
    assert_eq!(top.frames().count(), 300);
    for number in 1..=300 {
        assert_eq!(
            top.get(page(number)).map(|frame| frame.page),
            Some(page(number))
        );
    }
    for number in [301, 4_000, u32::MAX] {
        assert!(top.get(page(number)).is_none(), "{number}");
    }
    assert_eq!(format!("{top:?}"), "Top(300 pages)");
}
