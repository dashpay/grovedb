//! What the store and the maker of its pages say to each other.
//!
//! The store knows places, page numbers, images and epochs, and no tree.
//! The maker lays out the pages of trees and knows no file. They meet in
//! four things:
//!
//! - **A read** ([`Pages`]): the image of a page number in one state of
//!   the table, held in memory for as long as the answer is.
//! - **Numbers and places** ([`Places`]): the store gives out the page
//!   numbers that nothing names and the places that are free.
//! - **The write-back** ([`WriteBack`]): one value that the maker makes
//!   and the store carries out.
//! - **A load** ([`Load`]): images written under numbers that nothing
//!   names until a commit adopts them.
//!
//! A **session** is one write-back or one load, from the first number or
//! place it is given until it is carried out, adopted or dropped.
//!
//! # Rules
//!
//! - **S1. Whoever makes an image seals it, for the place the store gave.**
//!   The checksum of an image covers its place, and the builders of
//!   `lignin_format::v2` write it when they are given the place. The store
//!   chooses the place before the image is finished. Before it writes an
//!   image it holds it against that place and against the number it was
//!   handed over under ([`held`]).
//! - **S2. A number and a place are given out once.** From the call that
//!   answers with it, it is reserved for the session that asked, and no
//!   other call of any session answers with it. The reservation of a
//!   write-back ends when it is carried out or dropped, that of a load
//!   when a commit has adopted its pages or the load is dropped.
//! - **S3. The places of a session ascend.** A session is first given the
//!   lowest free place, and then the lowest free place above the last it
//!   was given. A place that becomes free below that while the session
//!   runs is for a later session. The images of a write-back are written
//!   in the order they were handed over.
//! - **S4. A page number that is given out is the lowest that nothing
//!   names:** the lowest that the newest state of the table has no place
//!   for and that is not reserved (S2), at the moment of the call. The
//!   answer depends on those two things and on nothing else.
//! - **S5. A page number is in a write-back once,** as one image or as
//!   given up, **and a place has one image.**
//! - **S6. A node is in the moved list once,** and the page its place
//!   names is one the write-back has an image of.
//! - **S7. The top is named whole in every write-back:** the pages of the
//!   first [`TOP_LEVELS`] levels of the spine, each once, at the level
//!   nearest the root at which it is reached. None of them, and not the
//!   root of the flat tree, is a number the write-back gives up.
//! - **S8. A pin keeps its image and its place.** While the answer of
//!   [`Pages::page`] is held, the image stays in memory, and the place it
//!   was read from is neither written nor punched.
//! - **S9. A place that a write-back replaced is used again only when
//!   nothing can read it.** The place an image had before a write-back
//!   wrote its page again, and the place of a number that was given up,
//!   leave the newest state of the table with that write-back. Each is
//!   written or punched only once the record of the write-back is
//!   durable, no state of the table that is still held names it, and no
//!   checkpoint holds it.
//! - **S10. A load writes each of its numbers once and each of its places
//!   once,** an image that is held as S1 has it. What it wrote is in no
//!   state of the table before a commit adopts it.
//! - **S11. The lists of a record are the store's.** A write-back names
//!   its images in the order they are written and its nodes in any order.
//!   The store writes the record of the write-back with its lists in the
//!   order their format asks for.

use std::{collections::HashSet, ops::Deref};

use lignin_format::{
    v2::{Counter, Epoch, Identity, Image, Moved, NodePlace, PageNumber, Place},
    CommitVersion,
};

use super::{
    error::{Error, Refusal},
    image::held,
};

/// How many levels of the spine, counted from the page of the base Merk's
/// root, a write-back names as the top.
pub const TOP_LEVELS: u8 = 3;

/// The pages of one state of the table: what a view reads through.
///
/// One state of the table names one image for a page number, whatever
/// write-backs follow (S9), so every read through one `Pages` is of one
/// state.
pub trait Pages {
    /// What holds an image in memory (S8).
    type Pin<'a>: Deref<Target = Image>
    where
        Self: 'a;

    /// The epoch of this state of the table: the number of the hand-over
    /// that made it.
    fn epoch(&self) -> Epoch;

    /// The image of `page`.
    ///
    /// It was held against its place and against the number `page` when it
    /// came into memory, so a reader takes it as an image that was opened
    /// before.
    fn page(&self, page: PageNumber) -> Result<Self::Pin<'_>, Error>;

    /// The place that the hand-over which made this epoch gave the node
    /// `identity`, or `None` where it gave it none.
    fn moved(&self, identity: Identity) -> Option<NodePlace>;

    /// The page numbers that this state of the table has a place for, in
    /// ascending order.
    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_;
}

/// Gives out page numbers and places, for one session.
pub trait Places {
    /// The lowest page number that the newest state of the table has no
    /// place for and that is not reserved (S2, S4).
    fn number(&mut self) -> Result<PageNumber, Error>;

    /// The lowest free place above the last this session was given (S2,
    /// S3). [`Error::NoPlace`] says that there is none above it, though a
    /// place below it may have become free.
    fn place(&mut self) -> Result<Place, Error>;

    /// The next `count` places of the session, in ascending order: what
    /// `count` calls of [`Self::place`] give.
    ///
    /// Where it fails, the places it took before the failure stay reserved
    /// as any other the session was given.
    fn places(&mut self, count: usize) -> Result<Vec<Place>, Error> {
        (0..count).map(|_| self.place()).collect()
    }
}

/// The writes of a load: images under numbers that nothing names until a
/// commit adopts them (S10).
pub trait Load: Places {
    /// Writes the image of `page`, which is sealed for `place`. Both were
    /// given out by this load, and neither was written by it before. The
    /// images of a load are written in any order.
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), Error>;
}

/// A write-back: what the maker made of the commits up to one of them, as
/// one value that the store carries out.
///
/// The store writes the images, makes them durable and records the new
/// epoch, whose table names the new places. The maker says nothing of the
/// places that leave the table (S9) and nothing of pages that a commit
/// adopted from a load: the store has both in its own account, and the
/// lists of the record are its own to write (S11).
#[derive(Clone)]
pub struct WriteBack {
    covers: CommitVersion,
    counter: Counter,
    flat_root: Option<PageNumber>,
    written: Vec<(PageNumber, Place)>,
    images: Vec<Image>,
    given_up: Vec<PageNumber>,
    moved: Vec<Moved>,
    top: Vec<(PageNumber, u8)>,
}

impl WriteBack {
    /// A write-back of the commits up to `covers`, after which the
    /// identity counter stands at `counter`. It has no image yet.
    pub fn new(covers: CommitVersion, counter: Counter) -> Self {
        Self {
            covers,
            counter,
            flat_root: None,
            written: Vec::new(),
            images: Vec::new(),
            given_up: Vec::new(),
            moved: Vec::new(),
            top: Vec::new(),
        }
    }

    /// Adds the image of `page`, sealed for `place` (S1), which this
    /// write-back was given. The images are written in the order they are
    /// added (S3).
    pub fn image(&mut self, page: PageNumber, place: Place, image: Image) {
        self.written.push((page, place));
        self.images.push(image);
    }

    /// Gives the number `page` up: the table of the new epoch has no place
    /// for it.
    pub fn give_up(&mut self, page: PageNumber) {
        self.given_up.push(page);
    }

    /// Says that the record of the node `identity` lies at `place` from
    /// this write-back on: its first place, or a new one (S6). The nodes
    /// are named in any order (S11).
    pub fn moved(&mut self, identity: Identity, place: NodePlace) {
        self.moved.push(Moved { identity, place });
    }

    /// Names the root of the flat tree in the new epoch, or `None` for a
    /// store with no flat page.
    pub fn set_flat_root(&mut self, root: Option<PageNumber>) {
        self.flat_root = root;
    }

    /// Names a page of the top of the spine, at its level from 1 to
    /// [`TOP_LEVELS`] (S7). The page is one the write-back has an image of
    /// or one that stays as it is.
    pub fn top(&mut self, page: PageNumber, level: u8) {
        self.top.push((page, level));
    }

    /// The commit the write-back covers: every change of that commit and
    /// of those before it is in the pages.
    pub fn covers(&self) -> CommitVersion {
        self.covers
    }

    /// The identity counter after the covered commit.
    pub fn counter(&self) -> Counter {
        self.counter
    }

    /// The root of the flat tree in the new epoch.
    pub fn flat_root(&self) -> Option<PageNumber> {
        self.flat_root
    }

    /// The images, in the order they are written.
    pub fn images(&self) -> Images<'_> {
        Images {
            written: self.written.iter(),
            images: self.images.iter(),
        }
    }

    /// The numbers given up, in the order they were given up.
    pub fn given_up(&self) -> &[PageNumber] {
        &self.given_up
    }

    /// The nodes that were given a place, in the order they were named.
    pub fn moved_nodes(&self) -> &[Moved] {
        &self.moved
    }

    /// The pages of the top, each with its level, in the order they were
    /// named.
    pub fn top_pages(&self) -> &[(PageNumber, u8)] {
        &self.top
    }

    /// Holds the value to what can be said of it without a table: S1, S5
    /// and S6, and of S7 that a page is named once, at a level there is,
    /// and is not given up.
    ///
    /// The store makes this check before it writes anything, and whoever
    /// carries a value out in memory makes it too. What needs the table is
    /// the store's to hold beside it: that each place was given to this
    /// write-back, that each number is one the table has or one this
    /// write-back was given, and that the flat root and the pages of the
    /// top are pages of the new epoch.
    pub fn check(&self) -> Result<(), Refusal> {
        let mut images = HashSet::with_capacity(self.written.len());
        let mut places = HashSet::with_capacity(self.written.len());
        for ((page, place), image) in self.images() {
            if !images.insert(page) {
                return Err(Refusal::PageTwice { page });
            }
            if !places.insert(place) {
                return Err(Refusal::PlaceTwice { place });
            }
            if let Err(fault) = held(image, page, place) {
                return Err(Refusal::Image { page, place, fault });
            }
        }
        let mut given_up = HashSet::with_capacity(self.given_up.len());
        for &page in &self.given_up {
            if images.contains(&page) || !given_up.insert(page) {
                return Err(Refusal::PageTwice { page });
            }
        }
        let mut nodes = HashSet::with_capacity(self.moved.len());
        for moved in &self.moved {
            if !nodes.insert(moved.identity) {
                return Err(Refusal::IdentityTwice {
                    identity: moved.identity,
                });
            }
            if !images.contains(&moved.place.page()) {
                return Err(Refusal::MovedOutside {
                    identity: moved.identity,
                    page: moved.place.page(),
                });
            }
        }
        let mut top = HashSet::with_capacity(self.top.len());
        for &(page, level) in &self.top {
            if level == 0 || level > TOP_LEVELS {
                return Err(Refusal::TopLevel { page, level });
            }
            if !top.insert(page) {
                return Err(Refusal::TopTwice { page });
            }
            if given_up.contains(&page) {
                return Err(Refusal::GivenUp { page });
            }
        }
        match self.flat_root {
            Some(page) if given_up.contains(&page) => Err(Refusal::GivenUp { page }),
            _ => Ok(()),
        }
    }
}

impl std::fmt::Debug for WriteBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteBack")
            .field("covers", &self.covers)
            .field("counter", &self.counter)
            .field("flat_root", &self.flat_root)
            .field("written", &self.written)
            .field("given_up", &self.given_up)
            .field("moved", &self.moved)
            .field("top", &self.top)
            .finish()
    }
}

/// The images of a write-back, in the order they are written: each with
/// its page number and the place it is sealed for.
#[derive(Debug, Clone)]
pub struct Images<'a> {
    written: std::slice::Iter<'a, (PageNumber, Place)>,
    images: std::slice::Iter<'a, Image>,
}

impl<'a> Iterator for Images<'a> {
    type Item = ((PageNumber, Place), &'a Image);

    fn next(&mut self) -> Option<Self::Item> {
        Some((*self.written.next()?, self.images.next()?))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.written.size_hint()
    }
}

impl ExactSizeIterator for Images<'_> {}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use lignin_format::{
        v2::{
            long_page, Counter, Epoch, Identity, Image, LongPage, Moved, NodePlace, PageNumber,
            Place, Slot,
        },
        CommitVersion,
    };

    use super::{Load, Pages, Places, WriteBack, TOP_LEVELS};
    use crate::v2::{
        error::{Error, Refusal},
        image::{held, ImageFault},
    };

    fn page(number: u32) -> PageNumber {
        PageNumber::new(number).expect("a page number")
    }

    fn place(index: u32) -> Place {
        Place::new(1, index).expect("a place")
    }

    fn node(identity: u64) -> Identity {
        Identity::new(identity).expect("an identity")
    }

    fn at(number: u32, slot: usize) -> NodePlace {
        NodePlace::new(page(number), Slot::new(slot).expect("a slot"))
    }

    /// A page the store does not understand: the bytes of a long value.
    fn image(number: u32, at: Place, bytes: &[u8]) -> Image {
        long_page(page(number), bytes, at).expect("a long page")
    }

    fn value() -> WriteBack {
        let version = CommitVersion::new(1_800).expect("a version");
        WriteBack::new(version, Counter::at(node(77)))
    }

    /// A value that breaks none of the rules that need no table: two
    /// images, a number given up, two nodes that were given a place, the
    /// top and the flat root. Its images are pages of long values, which
    /// the store does not look into: no store would have a node or the
    /// flat root in them.
    fn whole() -> WriteBack {
        let mut value = value();
        value.image(page(7), place(40), image(7, place(40), b"seven"));
        value.image(page(3), place(41), image(3, place(41), b"three"));
        value.give_up(page(8));
        value.moved(node(77), at(7, 2));
        value.moved(node(12), at(3, 0));
        value.set_flat_root(Some(page(3)));
        value.top(page(7), 1);
        value.top(page(3), 2);
        value.top(page(900), TOP_LEVELS);
        value
    }

    #[test]
    fn a_write_back_gives_back_what_it_was_given() {
        let value = whole();
        assert_eq!(
            value.covers(),
            CommitVersion::new(1_800).expect("a version")
        );
        assert_eq!(value.counter(), Counter::at(node(77)));
        assert_eq!(value.flat_root(), Some(page(3)));
        let images: Vec<_> = value.images().collect();
        assert_eq!(value.images().len(), 2);
        assert_eq!(images[0].0, (page(7), place(40)));
        assert_eq!(images[1].0, (page(3), place(41)));
        assert_eq!(
            LongPage::open(images[0].1, page(7), place(40)).map(|page| page.bytes()),
            Ok(&b"seven"[..])
        );
        assert_eq!(
            LongPage::open(images[1].1, page(3), place(41)).map(|page| page.bytes()),
            Ok(&b"three"[..])
        );
        assert_eq!(value.given_up(), [page(8)]);
        assert_eq!(
            value.moved_nodes(),
            [
                Moved {
                    identity: node(77),
                    place: at(7, 2)
                },
                Moved {
                    identity: node(12),
                    place: at(3, 0)
                },
            ]
        );
        assert_eq!(
            value.top_pages(),
            [(page(7), 1), (page(3), 2), (page(900), 3)]
        );
        assert_eq!(value.check(), Ok(()));
        let shown = format!("{value:?}");
        assert!(
            shown.contains("page#7") && shown.contains("node#77"),
            "{shown}"
        );
        assert!(
            shown.len() < 1_000,
            "the images are not printed: {}",
            shown.len()
        );
        assert!(format!("{:?}", value.images()).contains("Images"));
    }

    #[test]
    fn a_write_back_with_no_image_is_one() {
        // The first write-back over a load: it covers the commit that
        // adopted the pages, writes none, and names pages of the load as
        // the flat root and the top.
        let mut value = value();
        value.set_flat_root(Some(page(5)));
        value.top(page(1), 1);
        value.top(page(2), 2);
        assert_eq!(value.check(), Ok(()));
        assert_eq!(value.images().len(), 0);
        assert_eq!(
            WriteBack::new(CommitVersion::EMPTY, Counter::NONE).check(),
            Ok(())
        );
    }

    #[test]
    fn a_page_number_is_in_a_write_back_once() {
        let mut twice = whole();
        twice.image(page(7), place(42), image(7, place(42), b"again"));
        assert_eq!(twice.check(), Err(Refusal::PageTwice { page: page(7) }));

        let mut given_up_twice = whole();
        given_up_twice.give_up(page(8));
        assert_eq!(
            given_up_twice.check(),
            Err(Refusal::PageTwice { page: page(8) })
        );

        let mut both = whole();
        both.give_up(page(3));
        assert_eq!(both.check(), Err(Refusal::PageTwice { page: page(3) }));
    }

    #[test]
    fn an_image_is_one_of_its_place_and_a_place_has_one_image() {
        let mut shared = whole();
        shared.image(page(9), place(40), image(9, place(40), b"nine"));
        assert_eq!(
            shared.check(),
            Err(Refusal::PlaceTwice { place: place(40) })
        );

        // Sealed for another place than the one it is handed over for.
        let mut elsewhere = whole();
        elsewhere.image(page(9), place(50), image(9, place(51), b"nine"));
        assert!(matches!(
            elsewhere.check(),
            Err(Refusal::Image {
                page: found,
                place: lies,
                fault: ImageFault::Format(lignin_format::v2::Error::Checksum { .. }),
            }) if found == page(9) && lies == place(50)
        ));

        // The image of page 9, handed over as that of page 10.
        let mut misnamed = whole();
        misnamed.image(page(10), place(50), image(9, place(50), b"nine"));
        assert_eq!(
            misnamed.check(),
            Err(Refusal::Image {
                page: page(10),
                place: place(50),
                fault: ImageFault::Format(lignin_format::v2::Error::WrongNumber {
                    found: 9,
                    expected: 10
                }),
            })
        );

        // Bytes that are no page.
        let mut torn = whole();
        let mut bytes = image(9, place(50), b"nine");
        bytes[100] ^= 1;
        torn.image(page(9), place(50), bytes);
        assert!(matches!(torn.check(), Err(Refusal::Image { .. })));
    }

    #[test]
    fn a_node_is_moved_once_and_into_a_page_that_is_written() {
        let mut twice = whole();
        twice.moved(node(77), at(3, 1));
        assert_eq!(
            twice.check(),
            Err(Refusal::IdentityTwice { identity: node(77) })
        );

        let mut outside = whole();
        outside.moved(node(5), at(900, 0));
        assert_eq!(
            outside.check(),
            Err(Refusal::MovedOutside {
                identity: node(5),
                page: page(900)
            })
        );

        let mut into_given_up = whole();
        into_given_up.moved(node(5), at(8, 0));
        assert_eq!(
            into_given_up.check(),
            Err(Refusal::MovedOutside {
                identity: node(5),
                page: page(8)
            })
        );
    }

    #[test]
    fn the_top_names_a_page_once_at_one_of_its_levels() {
        for level in [0, TOP_LEVELS + 1, u8::MAX] {
            let mut value = whole();
            value.top(page(901), level);
            assert_eq!(
                value.check(),
                Err(Refusal::TopLevel {
                    page: page(901),
                    level
                })
            );
        }
        let mut twice = whole();
        twice.top(page(7), 2);
        assert_eq!(twice.check(), Err(Refusal::TopTwice { page: page(7) }));
    }

    #[test]
    fn a_number_that_is_given_up_is_no_page_that_stays() {
        let mut top = whole();
        top.top(page(8), 3);
        assert_eq!(top.check(), Err(Refusal::GivenUp { page: page(8) }));

        let mut flat_root = whole();
        flat_root.set_flat_root(Some(page(8)));
        assert_eq!(flat_root.check(), Err(Refusal::GivenUp { page: page(8) }));
    }

    /// The seam in memory: the newest state of the table as a map, the
    /// images by place, and what one load holds reserved and has staged.
    #[derive(Default)]
    struct Memory {
        table: BTreeMap<PageNumber, Place>,
        images: BTreeMap<Place, Image>,
        /// What the load wrote and no commit has adopted (S10).
        staged: BTreeMap<PageNumber, Place>,
        /// The numbers and the places the load was given (S2).
        numbers: BTreeSet<PageNumber>,
        places: BTreeSet<Place>,
        /// The last place the load was given (S3).
        last: u32,
        /// How many places the page file has room for.
        room: u32,
        moved: Vec<Moved>,
    }

    impl Memory {
        fn with_room(room: u32) -> Self {
            Self {
                room,
                ..Self::default()
            }
        }

        /// What a commit that adopts the load's pages does to the table,
        /// and the end of the load's session.
        fn adopt(&mut self) {
            self.table.append(&mut self.staged);
            self.numbers.clear();
            self.places.clear();
            self.last = 0;
        }
    }

    impl Pages for Memory {
        type Pin<'a> = &'a Image;

        fn epoch(&self) -> Epoch {
            Epoch::FIRST
        }

        fn page(&self, page: PageNumber) -> Result<&Image, Error> {
            let place = self.table.get(&page).ok_or(Error::NoPage { page })?;
            Ok(&self.images[place])
        }

        fn moved(&self, identity: Identity) -> Option<NodePlace> {
            let found = self.moved.iter().find(|moved| moved.identity == identity)?;
            Some(found.place)
        }

        fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
            self.table.keys().copied()
        }
    }

    impl Places for Memory {
        fn number(&mut self) -> Result<PageNumber, Error> {
            let unnamed = |number: &u32| {
                let number = page(*number);
                !self.table.contains_key(&number) && !self.numbers.contains(&number)
            };
            let number = page((1..=u32::MAX).find(unnamed).ok_or(Error::NoNumber)?);
            self.numbers.insert(number);
            Ok(number)
        }

        fn place(&mut self) -> Result<Place, Error> {
            let free = |index: &u32| !self.images.contains_key(&place(*index));
            let index = (self.last + 1..=self.room)
                .find(free)
                .ok_or(Error::NoPlace)?;
            self.last = index;
            self.places.insert(place(index));
            Ok(place(index))
        }
    }

    impl Load for Memory {
        fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), Error> {
            if !self.numbers.contains(&page) {
                return Err(Refusal::ForeignPage { page }.into());
            }
            if !self.places.contains(&place) {
                return Err(Refusal::ForeignPlace { place }.into());
            }
            if self.staged.contains_key(&page) {
                return Err(Refusal::PageTwice { page }.into());
            }
            if self.images.contains_key(&place) {
                return Err(Refusal::PlaceTwice { place }.into());
            }
            if let Err(fault) = held(image, page, place) {
                return Err(Refusal::Image { page, place, fault }.into());
            }
            self.images.insert(place, *image);
            self.staged.insert(page, place);
            Ok(())
        }
    }

    /// A load of three pages into a store with room for `room` places,
    /// written in another order than that of their numbers.
    fn loaded(room: u32) -> (Memory, Vec<PageNumber>, Vec<Place>) {
        let mut store = Memory::with_room(room);
        let numbers: Vec<_> = (0..3).map(|_| store.number().expect("a number")).collect();
        let places = store.places(3).expect("three places");
        for index in [2, 0, 1] {
            let bytes = [index as u8 + 1; 9];
            let sealed = image(numbers[index].get(), places[index], &bytes);
            store
                .write(numbers[index], places[index], &sealed)
                .expect("a write");
        }
        (store, numbers, places)
    }

    #[test]
    fn the_seam_can_be_stood_in_for_in_memory() {
        let (mut store, numbers, places) = loaded(8);
        assert_eq!(numbers, [page(1), page(2), page(3)]);
        assert_eq!(places, [place(1), place(2), place(3)]);
        store.adopt();
        store.moved.push(Moved {
            identity: node(4),
            place: at(2, 0),
        });

        assert_eq!(store.epoch(), Epoch::FIRST);
        assert_eq!(store.numbers().collect::<Vec<_>>(), numbers);
        let pin = store.page(page(2)).expect("page 2");
        assert_eq!(
            LongPage::from_opened(pin).map(|page| page.bytes()),
            Ok(&[2u8; 9][..])
        );
        assert_eq!(store.moved(node(4)), Some(at(2, 0)));
        assert_eq!(store.moved(node(5)), None);
    }

    #[test]
    fn what_a_load_wrote_is_in_no_table_before_a_commit_adopts_it() {
        let (mut store, numbers, _) = loaded(8);
        for &number in &numbers {
            assert!(
                matches!(store.page(number), Err(Error::NoPage { page: missing }) if missing == number),
                "{number} is staged"
            );
        }
        assert_eq!(store.numbers().count(), 0);
        store.adopt();
        for &number in &numbers {
            assert!(store.page(number).is_ok(), "{number} is adopted");
        }
    }

    #[test]
    fn a_number_and_a_place_are_given_out_once() {
        let mut store = Memory::with_room(8);
        // Before anything is written, no two calls answer with one number
        // or with one place.
        let numbers: Vec<_> = (0..4).map(|_| store.number().expect("a number")).collect();
        assert_eq!(numbers, [page(1), page(2), page(3), page(4)]);
        let mut places = store.places(2).expect("two places");
        places.push(store.place().expect("a third"));
        assert_eq!(places, [place(1), place(2), place(3)]);

        // The next number is the lowest that the table has no place for
        // and that is not reserved: one that was given up comes before the
        // counter's next.
        let (mut store, ..) = loaded(8);
        store.adopt();
        store.table.remove(&page(2));
        assert_eq!(store.number().expect("a number"), page(2));
        assert_eq!(store.number().expect("a number"), page(4));
    }

    #[test]
    fn the_places_of_a_session_ascend_past_one_that_becomes_free_below() {
        let (mut store, ..) = loaded(8);
        store.adopt();
        // A new session takes place 4. Then page 2 is given up and its
        // place becomes free: the session goes on above the last place it
        // was given.
        assert_eq!(store.place().expect("a place"), place(4));
        assert_eq!(store.table.remove(&page(2)), Some(place(2)));
        store.images.remove(&place(2));
        assert_eq!(store.place().expect("a place"), place(5));
        // The session after it begins at the lowest free place, and what
        // the one before it was given and did not write is free again.
        store.adopt();
        assert_eq!(store.place().expect("a place"), place(2));
        assert_eq!(store.place().expect("a place"), place(4));
    }

    #[test]
    fn places_that_were_taken_before_a_failure_stay_reserved() {
        // Room for one place more than the load's three.
        let (mut store, ..) = loaded(4);
        assert!(matches!(store.places(2), Err(Error::NoPlace)));
        assert!(
            store.places.contains(&place(4)),
            "the first of the two was given"
        );
        assert!(matches!(store.place(), Err(Error::NoPlace)));
        assert_eq!(store.places(0).expect("no place asked for"), []);
    }

    #[test]
    fn a_load_writes_a_number_once_a_place_once_and_only_what_it_was_given() {
        let mut store = Memory::with_room(8);
        let first = store.number().expect("a number");
        let second = store.number().expect("a number");
        let places = store.places(2).expect("two places");
        let sealed = image(first.get(), places[0], b"first");
        store.write(first, places[0], &sealed).expect("a write");

        let refused = |store: &mut Memory, number: PageNumber, at: Place, bytes: &Image| match store
            .write(number, at, bytes)
        {
            Err(Error::Refused(refusal)) => refusal,
            other => panic!("{other:?}"),
        };
        // The number again, at the other place.
        let again = image(first.get(), places[1], b"again");
        assert_eq!(
            refused(&mut store, first, places[1], &again),
            Refusal::PageTwice { page: first }
        );
        // Another number at the place that is written.
        let other = image(second.get(), places[0], b"other");
        assert_eq!(
            refused(&mut store, second, places[0], &other),
            Refusal::PlaceTwice { place: places[0] }
        );
        // A number and a place the load was not given.
        let foreign = image(9, places[1], b"foreign");
        assert_eq!(
            refused(&mut store, page(9), places[1], &foreign),
            Refusal::ForeignPage { page: page(9) }
        );
        let elsewhere = image(second.get(), place(7), b"elsewhere");
        assert_eq!(
            refused(&mut store, second, place(7), &elsewhere),
            Refusal::ForeignPlace { place: place(7) }
        );
        // The image of another number than the one it is written under.
        let misnamed = image(first.get(), places[1], b"misnamed");
        assert!(matches!(
            refused(&mut store, second, places[1], &misnamed),
            Refusal::Image {
                fault: ImageFault::Format(lignin_format::v2::Error::WrongNumber { .. }),
                ..
            }
        ));
        // Nothing of the refused writes is staged.
        assert_eq!(store.staged.len(), 1);
        store
            .write(
                second,
                places[1],
                &image(second.get(), places[1], b"second"),
            )
            .expect("a write");
    }
}
