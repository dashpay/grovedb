//! The boxes of the images that a layout keeps.
//!
//! A layout keeps a copy of each page that it reads until its images
//! are made, and then gives all of them back at once. Asked of the
//! allocator and given back each time, that memory goes back to the
//! system and comes from it again, with a page fault for each page of
//! it. So a thread keeps the boxes that a layout of it gave back, up to
//! [`MOST`] of them, for its next layout. What a box holds is written
//! over when it is taken: nothing is read from a box that was given
//! back.

use std::cell::RefCell;

use lignin_format::v2::Image;

/// The most boxes that a thread keeps: 16 MiB of images.
const MOST: usize = 4096;

thread_local! {
    static SPARE: RefCell<Vec<Box<Image>>> = const { RefCell::new(Vec::new()) };
}

/// A copy of `image` in a box: in one that a layout of this thread gave
/// back, where there is one.
pub(super) fn copy_of(image: &Image) -> Box<Image> {
    let spare = SPARE.try_with(|spare| spare.borrow_mut().pop());
    match spare.ok().flatten() {
        Some(mut held) => {
            held.copy_from_slice(image);
            held
        }
        None => Box::new(*image),
    }
}

/// Takes the boxes of `images`, which a layout gives back: as many as
/// the thread still keeps. The others go back to the allocator.
pub(super) fn give_back(images: &mut Vec<Box<Image>>) {
    let kept = SPARE.try_with(|spare| {
        let mut spare = spare.borrow_mut();
        let room = MOST.saturating_sub(spare.len());
        spare.extend(images.drain(..).take(room));
    });
    if kept.is_err() {
        images.clear();
    }
}

#[cfg(test)]
mod tests {
    use lignin_format::v2::{Image, PAGE_SIZE};

    use super::{copy_of, give_back, MOST, SPARE};

    fn kept() -> usize {
        SPARE.with(|spare| spare.borrow().len())
    }

    #[test]
    fn a_box_that_was_given_back_holds_the_next_image_and_nothing_of_the_one_before() {
        let (ones, twos): (Image, Image) = ([1; PAGE_SIZE], [2; PAGE_SIZE]);
        // With nothing given back, a copy is a new box.
        assert_eq!(kept(), 0);
        let first = copy_of(&ones);
        assert_eq!(*first, ones);
        let at = std::ptr::from_ref::<Image>(&first);
        let mut images = vec![first];
        give_back(&mut images);
        assert!(images.is_empty());
        assert_eq!(kept(), 1);
        // The box that was given back takes the next copy, and holds
        // that image alone.
        let second = copy_of(&twos);
        assert_eq!(std::ptr::from_ref::<Image>(&second), at);
        assert_eq!(*second, twos);
        assert_eq!(kept(), 0);
        // A thread keeps no more boxes than it may.
        let mut images: Vec<Box<Image>> = (0..MOST + 3).map(|_| Box::new(ones)).collect();
        give_back(&mut images);
        assert!(images.is_empty());
        assert_eq!(kept(), MOST);
        let mut more = vec![second];
        give_back(&mut more);
        assert!(more.is_empty());
        assert_eq!(kept(), MOST);
    }
}
