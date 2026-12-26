//! The pages of a value that is longer than a page: whole pages of its
//! bytes, and index pages where the list of their numbers does not fit the
//! value's entry.
//!
//! See "Long values" in `docs/lignindb/v2-value-page.md`.

use super::{
    error::{Error, Fault},
    ids::{PageNumber, Place},
    page::{
        expect_kind, expect_number, expect_zeros, seal, u16_at, u32_at, verified, Image, PageKind,
        BODY_END, PAGE_SIZE,
    },
};

/// The bytes of a long page before the value's: kind, length, number.
const LONG_HEADER: usize = 7;
/// The bytes of a value that one long page holds.
pub const LONG_ROOM: usize = BODY_END - LONG_HEADER;

/// The bytes of an index page before its numbers: kind, level, count,
/// number.
const INDEX_HEADER: usize = 8;
/// The page numbers one index page holds.
pub const INDEX_ENTRIES: usize = (BODY_END - INDEX_HEADER) / PageNumber::ENCODED_LEN;

/// The highest level of an index page: one whose numbers name index pages
/// of level 1.
pub const MAX_LEVEL: u8 = 2;

/// A list of page numbers, read where it lies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PageList<'a> {
    bytes: &'a [u8],
}

impl<'a> PageList<'a> {
    /// The list whose numbers are `bytes`, four bytes each, or `None`
    /// where the bytes are not whole numbers.
    pub const fn new(bytes: &'a [u8]) -> Option<Self> {
        if !bytes.len().is_multiple_of(PageNumber::ENCODED_LEN) {
            return None;
        }
        Some(Self { bytes })
    }

    /// The bytes of the list of `numbers`.
    pub fn encode(numbers: &[PageNumber]) -> Vec<u8> {
        numbers.iter().flat_map(|number| number.encode()).collect()
    }

    /// How many numbers the list has.
    pub const fn len(&self) -> usize {
        self.bytes.len() / PageNumber::ENCODED_LEN
    }

    /// Whether the list has no number.
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The list's own bytes.
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// The list's fields, four bytes each.
    fn fields(&self) -> &'a [[u8; PageNumber::ENCODED_LEN]] {
        self.bytes.as_chunks().0
    }

    /// The number at `position`, `None` past the end of the list, and an
    /// error where the field holds no page number.
    pub fn get(&self, position: usize) -> Result<Option<PageNumber>, Fault> {
        let Some(field) = self.fields().get(position) else {
            return Ok(None);
        };
        PageNumber::decode(*field).map(Some).ok_or(Fault::NoPage)
    }

    /// The numbers in order. A field that holds no page number is an
    /// error.
    pub fn iter(&self) -> impl Iterator<Item = Result<PageNumber, Fault>> + 'a {
        self.fields()
            .iter()
            .map(|field| PageNumber::decode(*field).ok_or(Fault::NoPage))
    }

    /// Checks that every field holds a page number.
    pub(crate) fn check(&self) -> Result<(), Fault> {
        self.iter().try_for_each(|number| number.map(|_| ()))
    }
}

impl std::fmt::Debug for PageList<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.iter().map(|number| number.map_or(0, PageNumber::get)))
            .finish()
    }
}

/// How a long value lies in its pages: how many long pages hold the bytes
/// that are not in the tail, and how many index pages of each level name
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongShape {
    /// The long pages. Every one is full but the last.
    pub pages: u32,
    /// The bytes of the value in the last long page.
    pub last: usize,
    /// The index pages of level 1, which name the long pages: zero where
    /// the value's entry names them itself.
    pub index_pages: u32,
    /// The index pages of level 2, which name those of level 1: zero where
    /// the value's entry names those, or the long pages.
    pub top_pages: u32,
}

impl LongShape {
    /// The shape of a value of `len` bytes of which `tail` lie in its
    /// entry, where the entry's list is of `level`: 0 for the long pages
    /// themselves, 1 and 2 for index pages of that level. `None` where the
    /// tail leaves no byte for a long page, or the level is none.
    pub const fn of(len: u32, tail: usize, level: u8) -> Option<Self> {
        if tail >= len as usize || level > MAX_LEVEL {
            return None;
        }
        let in_pages = len as usize - tail;
        let pages = in_pages.div_ceil(LONG_ROOM);
        let last = in_pages - (pages - 1) * LONG_ROOM;
        let index_pages = if level >= 1 {
            pages.div_ceil(INDEX_ENTRIES)
        } else {
            0
        };
        let top_pages = if level >= 2 {
            index_pages.div_ceil(INDEX_ENTRIES)
        } else {
            0
        };
        Some(Self {
            pages: pages as u32,
            last,
            index_pages: index_pages as u32,
            top_pages: top_pages as u32,
        })
    }

    /// How many numbers the value's entry lists at `level`.
    pub const fn listed(&self, level: u8) -> u32 {
        match level {
            0 => self.pages,
            1 => self.index_pages,
            _ => self.top_pages,
        }
    }
}

/// A whole page of a long value, checked against its place and its
/// number.
#[derive(Debug, Clone, Copy)]
pub struct LongPage<'a> {
    image: &'a Image,
}

impl<'a> LongPage<'a> {
    /// Takes `bytes` as the long page with the number `number` that was
    /// read from `place`.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(u32_at(page.image, 3), number.get())?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again. Checks the kind and the length.
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        expect_kind(image, PageKind::Long)?;
        match usize::from(u16_at(image, 1)) {
            0 => return Err(Error::Page(Fault::Empty)),
            1..=LONG_ROOM => {}
            _ => return Err(Error::Page(Fault::TooMany)),
        }
        Ok(Self { image })
    }

    /// The bytes of the value that this page holds.
    pub fn bytes(&self) -> &'a [u8] {
        &self.image[LONG_HEADER..LONG_HEADER + usize::from(u16_at(self.image, 1))]
    }

    /// Checks all of the page: every byte behind the value's is zero.
    pub fn check(&self) -> Result<(), Error> {
        expect_zeros(&self.image[LONG_HEADER + self.bytes().len()..BODY_END])
    }
}

/// The image of the long page `number` that holds `bytes` of a value, as
/// it will lie at `place`. One to [`LONG_ROOM`] bytes.
pub fn long_page(number: PageNumber, bytes: &[u8], place: Place) -> Result<Image, Error> {
    match bytes.len() {
        0 => return Err(Error::Page(Fault::Empty)),
        1..=LONG_ROOM => {}
        _ => return Err(Error::Page(Fault::TooMany)),
    }
    let mut image = [0; PAGE_SIZE];
    image[0] = PageKind::Long.code();
    image[1..3].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
    image[3..7].copy_from_slice(&number.encode());
    image[LONG_HEADER..LONG_HEADER + bytes.len()].copy_from_slice(bytes);
    seal(&mut image, place);
    Ok(image)
}

/// An index page of a long value, checked against its place and its
/// number.
#[derive(Debug, Clone, Copy)]
pub struct LongIndexPage<'a> {
    image: &'a Image,
}

impl<'a> LongIndexPage<'a> {
    /// Takes `bytes` as the index page with the number `number` that was
    /// read from `place`.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(u32_at(page.image, 4), number.get())?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again. Checks the kind, the level and the
    /// count.
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        expect_kind(image, PageKind::LongIndex)?;
        if image[1] == 0 || image[1] > MAX_LEVEL {
            return Err(Error::Page(Fault::Level));
        }
        match usize::from(u16_at(image, 2)) {
            0 => return Err(Error::Page(Fault::Empty)),
            1..=INDEX_ENTRIES => {}
            _ => return Err(Error::Page(Fault::TooMany)),
        }
        Ok(Self { image })
    }

    /// What the page's numbers name: long pages (1) or index pages of
    /// level 1 (2).
    pub fn level(&self) -> u8 {
        self.image[1]
    }

    /// The page numbers, in the order of the value's bytes.
    pub fn pages(&self) -> PageList<'a> {
        let count = usize::from(u16_at(self.image, 2));
        PageList {
            bytes: &self.image[INDEX_HEADER..INDEX_HEADER + PageNumber::ENCODED_LEN * count],
        }
    }

    /// Checks all of the page: every field is a page number, and every
    /// byte behind them is zero.
    pub fn check(&self) -> Result<(), Error> {
        self.pages().check().map_err(Error::Page)?;
        expect_zeros(&self.image[INDEX_HEADER + self.pages().as_bytes().len()..BODY_END])
    }
}

/// The image of the index page `number` of `level` that names `pages`, as
/// it will lie at `place`. One to [`INDEX_ENTRIES`] numbers.
pub fn long_index_page(
    number: PageNumber,
    level: u8,
    pages: &[PageNumber],
    place: Place,
) -> Result<Image, Error> {
    if level == 0 || level > MAX_LEVEL {
        return Err(Error::Page(Fault::Level));
    }
    match pages.len() {
        0 => return Err(Error::Page(Fault::Empty)),
        1..=INDEX_ENTRIES => {}
        _ => return Err(Error::Page(Fault::TooMany)),
    }
    let mut image = [0; PAGE_SIZE];
    image[0] = PageKind::LongIndex.code();
    image[1] = level;
    image[2..4].copy_from_slice(&(pages.len() as u16).to_le_bytes());
    image[4..8].copy_from_slice(&number.encode());
    let fields = image[INDEX_HEADER..].as_chunks_mut().0;
    for (field, page) in fields.iter_mut().zip(pages) {
        *field = page.encode();
    }
    seal(&mut image, place);
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_util::SplitMix64,
        v2::spine::tests::{number, place},
    };

    #[test]
    fn a_long_page_holds_one_to_4085_bytes_of_a_value() {
        assert_eq!(LONG_ROOM, 4085);
        let mut rng = SplitMix64::new(0x1076);
        let (own, here) = (number(9), place(1, 4));
        for len in [1, 2, 100, LONG_ROOM - 1, LONG_ROOM] {
            let bytes = rng.bytes(len);
            let image = long_page(own, &bytes, here).expect("a page");
            let page = LongPage::open(&image, own, here).expect("the page at its place");
            assert_eq!(page.bytes(), &bytes[..]);
            page.check().expect("in its one form");
            assert_eq!(image[0], 19);
            assert_eq!(image[1..3], (len as u16).to_le_bytes());
            assert_eq!(image[3..7], [9, 0, 0, 0]);
            assert_eq!(image[7..7 + len], bytes[..]);
        }
        assert_eq!(long_page(own, &[], here), Err(Error::Page(Fault::Empty)));
        assert_eq!(
            long_page(own, &[0; LONG_ROOM + 1], here),
            Err(Error::Page(Fault::TooMany))
        );
    }

    #[test]
    fn a_long_page_is_refused_where_it_is_not_itself() {
        let (own, here) = (number(9), place(1, 4));
        let image = long_page(own, b"value", here).expect("a page");
        assert!(matches!(
            LongPage::open(&image, own, place(1, 5)),
            Err(Error::Checksum { .. })
        ));
        assert_eq!(
            LongPage::open(&image, number(10), here).map(|_| ()),
            Err(Error::WrongNumber {
                found: 9,
                expected: 10
            })
        );
        assert_eq!(
            LongPage::open(&image[1..], own, here).map(|_| ()),
            Err(Error::PageLength { len: PAGE_SIZE - 1 })
        );
        assert_eq!(
            LongIndexPage::open(&image, own, here).map(|_| ()),
            Err(Error::WrongPageKind {
                found: PageKind::Long,
                expected: PageKind::LongIndex
            })
        );
        let with = |change: &dyn Fn(&mut Image)| {
            let mut image = image;
            change(&mut image);
            seal(&mut image, here);
            image
        };
        let empty = with(&|image| image[1..3].fill(0));
        assert_eq!(
            LongPage::open(&empty, own, here).map(|_| ()),
            Err(Error::Page(Fault::Empty))
        );
        let long =
            with(&|image| image[1..3].copy_from_slice(&(LONG_ROOM as u16 + 1).to_le_bytes()));
        assert_eq!(
            LongPage::open(&long, own, here).map(|_| ()),
            Err(Error::Page(Fault::TooMany))
        );
        let padded = with(&|image| image[BODY_END - 1] = 1);
        let page = LongPage::open(&padded, own, here).expect("the page opens");
        assert_eq!(page.bytes(), b"value");
        assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));
    }

    #[test]
    fn an_index_page_holds_one_to_1021_page_numbers() {
        assert_eq!(INDEX_ENTRIES, 1021);
        let mut rng = SplitMix64::new(0x1DE);
        let (own, here) = (number(12), place(2, 8));
        for count in [1, 2, 500, INDEX_ENTRIES] {
            for level in 1..=MAX_LEVEL {
                let pages: Vec<_> = (0..count)
                    .map(|_| number(rng.next_u64() as u32 | 1))
                    .collect();
                let image = long_index_page(own, level, &pages, here).expect("a page");
                let page = LongIndexPage::open(&image, own, here).expect("the page at its place");
                assert_eq!(page.level(), level);
                page.check().expect("in its one form");
                let list = page.pages();
                assert_eq!(list.len(), count);
                assert!(!list.is_empty());
                assert_eq!(list.as_bytes(), &PageList::encode(&pages)[..]);
                assert_eq!(
                    list.iter().collect::<Result<Vec<_>, _>>(),
                    Ok(pages.clone())
                );
                assert_eq!(list.get(0), Ok(Some(pages[0])));
                assert_eq!(list.get(count - 1), Ok(Some(pages[count - 1])));
                assert_eq!(list.get(count), Ok(None));
                assert_eq!(image[..2], [20, level]);
                assert_eq!(image[2..4], (count as u16).to_le_bytes());
                assert_eq!(image[4..8], [12, 0, 0, 0]);
            }
        }
        let one = [number(1)];
        assert_eq!(
            long_index_page(own, 0, &one, here),
            Err(Error::Page(Fault::Level))
        );
        assert_eq!(
            long_index_page(own, 3, &one, here),
            Err(Error::Page(Fault::Level))
        );
        assert_eq!(
            long_index_page(own, 1, &[], here),
            Err(Error::Page(Fault::Empty))
        );
        assert_eq!(
            long_index_page(own, 1, &[number(1); INDEX_ENTRIES + 1], here),
            Err(Error::Page(Fault::TooMany))
        );
    }

    #[test]
    fn an_index_page_is_refused_where_it_is_not_itself() {
        let (own, here) = (number(12), place(2, 8));
        let image = long_index_page(own, 1, &[number(5), number(6)], here).expect("a page");
        assert!(matches!(
            LongIndexPage::open(&image, own, place(2, 9)),
            Err(Error::Checksum { .. })
        ));
        assert_eq!(
            LongIndexPage::open(&image, number(13), here).map(|_| ()),
            Err(Error::WrongNumber {
                found: 12,
                expected: 13
            })
        );
        assert_eq!(
            LongPage::open(&image, own, here).map(|_| ()),
            Err(Error::WrongPageKind {
                found: PageKind::LongIndex,
                expected: PageKind::Long
            })
        );
        let with = |change: &dyn Fn(&mut Image)| {
            let mut image = image;
            change(&mut image);
            seal(&mut image, here);
            image
        };
        for level in [0, 3, 255] {
            let bad = with(&|image| image[1] = level);
            assert_eq!(
                LongIndexPage::open(&bad, own, here).map(|_| ()),
                Err(Error::Page(Fault::Level))
            );
        }
        let empty = with(&|image| image[2..4].fill(0));
        assert_eq!(
            LongIndexPage::open(&empty, own, here).map(|_| ()),
            Err(Error::Page(Fault::Empty))
        );
        let many = with(&|image| image[2..4].copy_from_slice(&1022u16.to_le_bytes()));
        assert_eq!(
            LongIndexPage::open(&many, own, here).map(|_| ()),
            Err(Error::Page(Fault::TooMany))
        );
        // A field that is no page number, and a byte behind the numbers.
        let no_page = with(&|image| image[12..16].fill(0));
        let page = LongIndexPage::open(&no_page, own, here).expect("the page opens");
        assert_eq!(page.pages().get(0), Ok(Some(number(5))));
        assert_eq!(page.pages().get(1), Err(Fault::NoPage));
        assert!(page
            .pages()
            .iter()
            .any(|number| number == Err(Fault::NoPage)));
        assert_eq!(page.check(), Err(Error::Page(Fault::NoPage)));
        assert_eq!(format!("{:?}", page.pages()), "[5, 0]");
        let padded = with(&|image| image[16] = 1);
        let page = LongIndexPage::open(&padded, own, here).expect("the page opens");
        assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));
    }

    #[test]
    fn an_image_that_was_opened_is_taken_again_without_its_checksum() {
        let (own, here) = (number(9), place(1, 4));
        let mut image = long_page(own, b"value", here).expect("a page");
        image[BODY_END] ^= 1;
        assert!(LongPage::open(&image, own, here).is_err());
        assert_eq!(
            LongPage::from_opened(&image).expect("the page").bytes(),
            b"value"
        );
        assert!(LongIndexPage::from_opened(&image).is_err());
        let mut image = long_index_page(own, 2, &[number(5)], here).expect("a page");
        image[BODY_END] ^= 1;
        assert!(LongIndexPage::open(&image, own, here).is_err());
        let page = LongIndexPage::from_opened(&image).expect("the page");
        assert_eq!((page.level(), page.pages().len()), (2, 1));
        assert!(LongPage::from_opened(&image).is_err());
        let mut rng = SplitMix64::new(0x0C0);
        for round in 0..2000 {
            let mut bytes: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
            bytes[0] = [PageKind::Long, PageKind::LongIndex][round % 2].code();
            bytes[2] &= 0x0F;
            bytes[3] &= 0x03;
            if let Ok(page) = LongPage::from_opened(&bytes) {
                assert!(!page.bytes().is_empty());
                let _ = page.check();
            }
            if let Ok(page) = LongIndexPage::from_opened(&bytes) {
                let _ = page.pages().iter().count();
                let _ = page.check();
            }
        }
    }

    #[test]
    fn a_list_of_page_numbers_is_whole_numbers() {
        assert!(PageList::new(&[]).expect("no number").is_empty());
        for len in [1, 2, 3, 5, 7] {
            assert!(PageList::new(&vec![1; len]).is_none());
        }
        let list = PageList::new(&[1, 0, 0, 0, 2, 0, 0, 0]).expect("two numbers");
        assert_eq!(list.len(), 2);
        assert_eq!(list.check(), Ok(()));
        assert_eq!(format!("{list:?}"), "[1, 2]");
    }

    #[test]
    fn the_shape_of_a_long_value() {
        let room = LONG_ROOM as u32;
        // A tail that leaves nothing for a page, and a level that is none.
        assert_eq!(LongShape::of(100, 100, 0), None);
        assert_eq!(LongShape::of(100, 101, 0), None);
        assert_eq!(LongShape::of(0, 0, 0), None);
        assert_eq!(LongShape::of(100, 0, 3), None);
        let shape = |len, tail, level| LongShape::of(len, tail, level).expect("a shape");
        assert_eq!(
            shape(1, 0, 0),
            LongShape {
                pages: 1,
                last: 1,
                index_pages: 0,
                top_pages: 0
            }
        );
        assert_eq!(shape(room, 0, 0).pages, 1);
        assert_eq!(shape(room, 0, 0).last, LONG_ROOM);
        assert_eq!(shape(room + 1, 0, 0).pages, 2);
        assert_eq!(shape(room + 1, 0, 0).last, 1);
        assert_eq!(shape(room + 1, 1, 0).pages, 1);
        assert_eq!(shape(3 * room + 77, 77, 0).pages, 3);
        assert_eq!(shape(3 * room + 77, 77, 0).last, LONG_ROOM);
        // Index pages: one for each 1,021 long pages, and of level 2 one for
        // each 1,021 of those.
        let entries = INDEX_ENTRIES as u32;
        let just = shape(entries * room, 0, 1);
        assert_eq!(
            (just.pages, just.index_pages, just.top_pages),
            (entries, 1, 0)
        );
        let over = shape(entries * room + 1, 0, 1);
        assert_eq!((over.pages, over.index_pages), (entries + 1, 2));
        let largest = shape(u32::MAX, 0, 2);
        assert_eq!(largest.pages, u32::MAX.div_ceil(room));
        assert_eq!(largest.index_pages, largest.pages.div_ceil(entries));
        assert_eq!(largest.top_pages, 2);
        assert_eq!(
            (largest.listed(0), largest.listed(1), largest.listed(2)),
            (largest.pages, largest.index_pages, 2)
        );
        // Every byte is in one place: the pages' bytes and the tail are the
        // value's length.
        let mut rng = SplitMix64::new(0x54A9E);
        for _ in 0..10_000 {
            let len = (rng.next_u64() >> (32 + rng.next_u64() % 31)) as u32 | 1;
            let tail = (rng.next_u64() % u64::from(len)) as usize % 4000;
            let shape = shape(len, tail, 0);
            assert!(shape.last >= 1 && shape.last <= LONG_ROOM);
            assert_eq!(
                (shape.pages as usize - 1) * LONG_ROOM + shape.last + tail,
                len as usize
            );
        }
    }
}
