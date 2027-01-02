//! The free map: for each place of a page file, whether it is free.
//!
//! See `docs/lignindb/v2-files.md`.
//!
//! ```text
//! 0     kind = 25
//! 1     file: the page file, 1 to 63
//! 2     zero (2 bytes)
//! 4     first: the index of the first place the page has a bit for (4)
//! 8     bits: one a place, 32,672 of them; the place first + 8j + i is
//!       bit i of byte j, and is free where the bit is set
//! 4092  checksum
//! ```
//!
//! The pages of one file follow one another: the page `n` of a file,
//! counted from 0, begins at the index `1 + 32,672 n`. A place behind the
//! end of its file has its bit clear.

use super::{
    error::{Error, Fault},
    ids::Place,
    page::{
        expect_kind, expect_number, seal, u32_at, verified, Image, PageKind, BODY_END, PAGE_SIZE,
    },
};

const HEADER: usize = 8;

/// How many places a page of the free map has a bit for.
pub const FREE_MAP_PLACES: usize = (BODY_END - HEADER) * 8;

/// The index of the first place that the free map page `page` of a file
/// has a bit for, counted from 0, or `None` behind the last index.
pub const fn first_index(page: u32) -> Option<u32> {
    let first = page as u64 * FREE_MAP_PLACES as u64 + 1;
    if first > Place::MAX_INDEX as u64 {
        return None;
    }
    Some(first as u32)
}

/// A page of the free map, checked against its place, its file and the
/// index it begins at.
#[derive(Debug, Clone, Copy)]
pub struct FreeMapPage<'a> {
    image: &'a Image,
}

impl<'a> FreeMapPage<'a> {
    /// Takes `bytes` as the free map page of the file `file` that begins
    /// at the index `first` and was read from `place`.
    ///
    /// Checks the length, the checksum with the place, the kind, the file
    /// and the index.
    pub fn open(bytes: &'a [u8], file: u8, first: u32, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(u32::from(page.file()), u32::from(file))?;
        expect_number(page.first(), first)?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again. Checks the kind, that the file is
    /// one, that the bytes behind it are zero and that the index is one a
    /// page begins at.
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        expect_kind(image, PageKind::FreeMap)?;
        if image[1] == 0 || image[1] > Place::MAX_FILE {
            return Err(Error::Page(Fault::Place));
        }
        if image[2] != 0 || image[3] != 0 {
            return Err(Error::Page(Fault::Reserved));
        }
        let first = u32_at(image, 4);
        if first == 0
            || first > Place::MAX_INDEX
            || !(first - 1).is_multiple_of(FREE_MAP_PLACES as u32)
        {
            return Err(Error::Page(Fault::Offset));
        }
        Ok(Self { image })
    }

    /// The page file whose places the page is of.
    pub fn file(&self) -> u8 {
        self.image[1]
    }

    /// The index of the first place the page has a bit for.
    pub fn first(&self) -> u32 {
        u32_at(self.image, 4)
    }

    fn bits(&self) -> &'a [u8] {
        &self.image[HEADER..BODY_END]
    }

    /// Whether the place with the index `index` of the page's file is
    /// free, or `None` for an index the page has no bit for.
    pub fn is_free(&self, index: u32) -> Option<bool> {
        let bit = index.checked_sub(self.first())? as usize;
        let byte = self.bits().get(bit / 8)?;
        Some(byte >> (bit % 8) & 1 != 0)
    }

    /// How many places the page says are free.
    pub fn free(&self) -> usize {
        self.bits()
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }

    /// The free places of the page, in ascending order.
    pub fn places(&self) -> impl Iterator<Item = Place> + 'a {
        let (file, first) = (self.file(), self.first());
        (self.bits().iter().enumerate())
            .filter(|(_, byte)| **byte != 0)
            .flat_map(move |(at, byte)| {
                (0..8)
                    .filter(move |bit| byte >> bit & 1 != 0)
                    .filter_map(move |bit| {
                        Place::new(file, first.checked_add((at * 8 + bit) as u32)?)
                    })
            })
    }

    /// Checks all of the page: no bit is set for an index that no place
    /// has.
    pub fn check(&self) -> Result<(), Error> {
        let places = (Place::MAX_INDEX - self.first()) as usize + 1;
        let beyond =
            (places..FREE_MAP_PLACES).any(|bit| self.bits()[bit / 8] >> (bit % 8) & 1 != 0);
        if beyond {
            return Err(Error::Page(Fault::Padding));
        }
        Ok(())
    }
}

/// Makes one page of the free map.
#[derive(Clone)]
pub struct FreeMapBuilder {
    image: Image,
}

impl FreeMapBuilder {
    /// A builder of the free map page `page` of the file `file`, counted
    /// from 0, with no place free.
    pub fn new(file: u8, page: u32) -> Result<Self, Error> {
        if file == 0 || file > Place::MAX_FILE {
            return Err(Error::Page(Fault::Place));
        }
        let first = first_index(page).ok_or(Error::Page(Fault::Offset))?;
        let mut image = [0; PAGE_SIZE];
        image[0] = PageKind::FreeMap.code();
        image[1] = file;
        image[4..8].copy_from_slice(&first.to_le_bytes());
        Ok(Self { image })
    }

    /// Says that `place` is free. A place of another file, or one the page
    /// has no bit for, is refused.
    pub fn free(&mut self, place: Place) -> Result<(), Error> {
        let first = u32_at(&self.image, 4);
        let bit = (place.index().checked_sub(first))
            .map(|bit| bit as usize)
            .filter(|bit| place.file() == self.image[1] && *bit < FREE_MAP_PLACES)
            .ok_or(Error::Page(Fault::Place))?;
        self.image[HEADER + bit / 8] |= 1 << (bit % 8);
        Ok(())
    }

    /// The image of the page as it will lie at `place`.
    pub fn finish(mut self, place: Place) -> Image {
        seal(&mut self.image, place);
        self.image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_util::SplitMix64, v2::spine::tests::place};

    #[test]
    fn a_page_says_which_of_its_places_are_free() {
        let mut rng = SplitMix64::new(0xF4EE);
        for (file, page) in [(1, 0), (63, 1), (7, 2054)] {
            let first = first_index(page).expect("a page");
            let mut builder = FreeMapBuilder::new(file, page).expect("a builder");
            let mut free = std::collections::BTreeSet::new();
            for _ in 0..500 {
                let index = first + (rng.next_u64() % FREE_MAP_PLACES as u64) as u32;
                if let Some(place) = Place::new(file, index) {
                    builder.free(place).expect("a place of the page");
                    free.insert(index);
                }
            }
            let here = place(1, 9);
            let image = builder.finish(here);
            let map = FreeMapPage::open(&image, file, first, here).expect("the page opens");
            map.check().expect("in its one form");
            assert_eq!((map.file(), map.first()), (file, first));
            assert_eq!(map.free(), free.len());
            let places: Vec<u32> = map.places().map(|place| place.index()).collect();
            assert_eq!(places, free.iter().copied().collect::<Vec<_>>());
            assert!(map.places().all(|place| place.file() == file));
            for index in first..first + 300 {
                assert_eq!(map.is_free(index), Some(free.contains(&index)));
            }
            assert_eq!(map.is_free(first - 1), None);
            assert_eq!(
                map.is_free(first.wrapping_add(FREE_MAP_PLACES as u32)),
                None
            );
            let again = FreeMapPage::from_opened(&image).expect("an image that opened");
            assert_eq!(again.free(), map.free());
        }
    }

    #[test]
    fn the_bytes_of_a_small_free_map_page() {
        let mut builder = FreeMapBuilder::new(2, 1).expect("a builder");
        for index in [32_673, 32_674, 32_681, 32_673 + 32_671] {
            builder.free(place(2, index)).expect("a place of the page");
        }
        let image = builder.finish(place(1, 5));
        // Kind 25, file 2, the first index 32,673.
        assert_eq!(image[..8], [25, 2, 0, 0, 0xA1, 0x7F, 0, 0]);
        assert_eq!(image[8..10], [0b0000_0011, 0b0000_0001]);
        assert_eq!(image[BODY_END - 1], 0b1000_0000);
        assert!(image[10..BODY_END - 1].iter().all(|byte| *byte == 0));
        assert_eq!(FREE_MAP_PLACES, 32_672);
        assert_eq!(first_index(0), Some(1));
        assert_eq!(first_index(1), Some(32_673));
        // The last page of a file begins below the last index.
        assert_eq!(first_index(2054), Some(2054 * 32_672 + 1));
        assert_eq!(first_index(2055), None);
    }

    #[test]
    fn a_page_is_refused_where_it_is_not_itself() {
        let here = place(1, 5);
        let image = FreeMapBuilder::new(2, 1).expect("a builder").finish(here);
        let open = |image: &Image, file, first, place| {
            FreeMapPage::open(image, file, first, place).map(|_| ())
        };
        assert_eq!(open(&image, 2, 32_673, here), Ok(()));
        assert!(matches!(
            open(&image, 2, 32_673, place(1, 6)),
            Err(Error::Checksum { .. })
        ));
        assert_eq!(
            open(&image, 3, 32_673, here),
            Err(Error::WrongNumber {
                found: 2,
                expected: 3
            })
        );
        assert_eq!(
            open(&image, 2, 1, here),
            Err(Error::WrongNumber {
                found: 32_673,
                expected: 1
            })
        );
        assert_eq!(
            FreeMapPage::open(&image[..100], 2, 32_673, here).map(|_| ()),
            Err(Error::PageLength { len: 100 })
        );
        let with = |change: &dyn Fn(&mut Image)| {
            let mut image = image;
            change(&mut image);
            seal(&mut image, here);
            FreeMapPage::open(&image, image[1], u32_at(&image, 4), here)
                .and_then(|page| page.check())
        };
        assert_eq!(with(&|_| ()), Ok(()));
        assert_eq!(
            with(&|image| image[0] = PageKind::Table.code()),
            Err(Error::WrongPageKind {
                found: PageKind::Table,
                expected: PageKind::FreeMap
            })
        );
        assert_eq!(with(&|image| image[1] = 0), Err(Error::Page(Fault::Place)));
        assert_eq!(with(&|image| image[1] = 64), Err(Error::Page(Fault::Place)));
        assert_eq!(
            with(&|image| image[2] = 1),
            Err(Error::Page(Fault::Reserved))
        );
        assert_eq!(
            with(&|image| image[3] = 1),
            Err(Error::Page(Fault::Reserved))
        );
        assert_eq!(
            with(&|image| image[4] += 1),
            Err(Error::Page(Fault::Offset))
        );
        assert_eq!(
            with(&|image| image[4..8].fill(0)),
            Err(Error::Page(Fault::Offset))
        );
        assert_eq!(
            with(&|image| image[4..8].fill(0xFF)),
            Err(Error::Page(Fault::Offset))
        );
        // A bit behind the last index of the file, in the file's last
        // page of the free map.
        let last = first_index(2054).expect("the last page");
        let mut image = FreeMapBuilder::new(2, 2054)
            .expect("a builder")
            .finish(here);
        let page = FreeMapPage::open(&image, 2, last, here).expect("the page opens");
        assert_eq!(page.check(), Ok(()));
        let beyond = (Place::MAX_INDEX - last) as usize + 1;
        image[HEADER + beyond / 8] |= 1 << (beyond % 8);
        seal(&mut image, here);
        let page = FreeMapPage::open(&image, 2, last, here).expect("the page opens");
        assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));
        assert_eq!(page.places().count(), 0);
    }

    #[test]
    fn the_builder_refuses_a_place_that_is_not_the_pages() {
        assert_eq!(
            FreeMapBuilder::new(0, 0).map(|_| ()),
            Err(Error::Page(Fault::Place))
        );
        assert_eq!(
            FreeMapBuilder::new(64, 0).map(|_| ()),
            Err(Error::Page(Fault::Place))
        );
        assert_eq!(
            FreeMapBuilder::new(1, 2055).map(|_| ()),
            Err(Error::Page(Fault::Offset))
        );
        let mut builder = FreeMapBuilder::new(2, 1).expect("a builder");
        for other in [
            place(3, 32_673),
            place(2, 32_672),
            place(2, 32_673 + 32_672),
        ] {
            assert_eq!(builder.free(other), Err(Error::Page(Fault::Place)));
        }
        assert_eq!(builder.free(place(2, 32_673)), Ok(()));
    }
}
