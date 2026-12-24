//! The table from page number to place, in pages of its own, and the
//! directory of those pages.
//!
//! See `docs/lignindb/v2-table-page.md`.

use super::{
    error::{Error, Fault},
    ids::{PageNumber, Place},
    page::{
        expect_kind, expect_number, expect_zeros, seal, u16_at, u32_at, verified, Image, PageKind,
        BODY_END, PAGE_SIZE,
    },
};

/// The bytes of a table page before its places: kind, a reserved byte,
/// count, index.
const HEADER: usize = 8;

/// The places one table page holds, and the places of table pages one
/// directory page holds.
pub const TABLE_ENTRIES: usize = (BODY_END - HEADER) / Place::ENCODED_LEN;

/// Where the place of a page number stands in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TablePosition {
    /// The index of the directory page that names the table page.
    pub directory_page: u32,
    /// The position of the table page's place in that directory page.
    pub in_directory: usize,
    /// The index of the table page: it counts from 0 over the whole table.
    pub table_page: u32,
    /// The position of the place in the table page.
    pub in_table: usize,
}

impl TablePosition {
    /// Where the place of the page `number` stands.
    pub const fn of(number: PageNumber) -> Self {
        let position = (number.get() - 1) as usize;
        let table_page = position / TABLE_ENTRIES;
        Self {
            directory_page: (table_page / TABLE_ENTRIES) as u32,
            in_directory: table_page % TABLE_ENTRIES,
            table_page: table_page as u32,
            in_table: position % TABLE_ENTRIES,
        }
    }

    /// The page number whose place stands at `in_table` of the table page
    /// `table_page`, or `None` where there is none: the last table page
    /// ends with the last page number.
    pub const fn number(table_page: u32, in_table: usize) -> Option<PageNumber> {
        if in_table >= TABLE_ENTRIES {
            return None;
        }
        let number = table_page as u64 * TABLE_ENTRIES as u64 + in_table as u64 + 1;
        if number > u32::MAX as u64 {
            return None;
        }
        PageNumber::new(number as u32)
    }
}

/// A page of places that was checked against its own place and its index:
/// a table page or a directory page.
#[derive(Debug, Clone, Copy)]
struct Places<'a> {
    image: &'a Image,
}

impl<'a> Places<'a> {
    fn open(bytes: &'a [u8], kind: PageKind, index: u32, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?, kind)?;
        expect_number(u32_at(page.image, 4), index)?;
        Ok(page)
    }

    fn from_opened(image: &'a Image, kind: PageKind) -> Result<Self, Error> {
        expect_kind(image, kind)?;
        if image[1] != 0 {
            return Err(Error::Page(Fault::Reserved));
        }
        match usize::from(u16_at(image, 2)) {
            0 => return Err(Error::Page(Fault::Empty)),
            1..=TABLE_ENTRIES => {}
            _ => return Err(Error::Page(Fault::TooMany)),
        }
        Ok(Self { image })
    }

    fn count(&self) -> usize {
        usize::from(u16_at(self.image, 2))
    }

    fn get(&self, position: usize) -> Result<Option<Place>, Error> {
        if position >= self.count() {
            return Ok(None);
        }
        let at = HEADER + Place::ENCODED_LEN * position;
        Place::decode(u32_at(self.image, at).to_le_bytes()).map_err(|_| Error::Record {
            // A place of the page is named by its position, as far as one
            // byte says it.
            at: position.min(usize::from(u8::MAX)) as u8,
            fault: Fault::Place,
        })
    }

    fn check(&self) -> Result<(), Error> {
        let count = self.count();
        for position in 0..count {
            self.get(position)?;
        }
        if self.get(count - 1)?.is_none() {
            return Err(Error::Page(Fault::FreeLastSlot));
        }
        expect_zeros(&self.image[HEADER + Place::ENCODED_LEN * count..BODY_END])
    }
}

fn places_page(
    kind: PageKind,
    index: u32,
    places: &[Option<Place>],
    place: Place,
) -> Result<Image, Error> {
    match places {
        [] => return Err(Error::Page(Fault::Empty)),
        [.., None] => return Err(Error::Page(Fault::FreeLastSlot)),
        _ if places.len() > TABLE_ENTRIES => return Err(Error::Page(Fault::TooMany)),
        _ => {}
    }
    let mut image = [0; PAGE_SIZE];
    image[0] = kind.code();
    image[2..4].copy_from_slice(&(places.len() as u16).to_le_bytes());
    image[4..8].copy_from_slice(&index.to_le_bytes());
    let fields = image[HEADER..].as_chunks_mut().0;
    for (field, entry) in fields.iter_mut().zip(places) {
        *field = Place::encode_optional(*entry);
    }
    seal(&mut image, place);
    Ok(image)
}

macro_rules! places_reader {
    ($(#[$doc:meta])* $name:ident, $kind:expr, $index:literal, $entry:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy)]
        pub struct $name<'a>(Places<'a>);

        impl<'a> $name<'a> {
            #[doc = concat!("Takes `bytes` as the ", $index, " `index` that was read from `place`.")]
            ///
            /// Checks the length, the checksum with the place, the kind
            /// and the index. A place is checked when it is read.
            pub fn open(bytes: &'a [u8], index: u32, place: Place) -> Result<Self, Error> {
                Places::open(bytes, $kind, index, place).map(Self)
            }

            /// Takes an image that [`Self::open`] took before, as a pool
            /// holds it: the checksum is not made again. Checks the kind
            /// and the count.
            pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
                Places::from_opened(image, $kind).map(Self)
            }

            /// The page's index.
            pub fn index(&self) -> u32 {
                u32_at(self.0.image, 4)
            }

            /// How many positions the page has. The last one holds a
            /// place.
            pub fn count(&self) -> usize {
                self.0.count()
            }

            #[doc = concat!("The place of the ", $entry, " at `position`, or `None` where it has none or the page ends before it.")]
            pub fn place(&self, position: usize) -> Result<Option<Place>, Error> {
                self.0.get(position)
            }

            /// Checks all of the page: every field is a place or none, the
            /// last is a place, and every byte behind them is zero.
            pub fn check(&self) -> Result<(), Error> {
                self.0.check()
            }
        }
    };
}

places_reader!(
    /// A table page: the places of up to [`TABLE_ENTRIES`] pages whose
    /// numbers follow one another.
    ///
    /// A table page is never changed. A hand-over makes new ones for the
    /// places it changes.
    TablePage,
    PageKind::Table,
    "table page",
    "page"
);

places_reader!(
    /// A directory page: the places of up to [`TABLE_ENTRIES`] table pages
    /// whose indexes follow one another.
    TableDirectoryPage,
    PageKind::TableDirectory,
    "directory page",
    "table page"
);

/// The image of the table page `index` with the places of its page
/// numbers, as it will lie at `place`: `places[i]` is the place of the
/// page number `index * TABLE_ENTRIES + i + 1`, or `None` where no page has
/// that number. The last one is a place.
pub fn table_page(index: u32, places: &[Option<Place>], place: Place) -> Result<Image, Error> {
    places_page(PageKind::Table, index, places, place)
}

/// The image of the directory page `index` with the places of its table
/// pages, as it will lie at `place`: `places[i]` is the place of the table
/// page `index * TABLE_ENTRIES + i`, or `None` where no page number of
/// that table page is in use. The last one is a place.
pub fn table_directory_page(
    index: u32,
    places: &[Option<Place>],
    place: Place,
) -> Result<Image, Error> {
    places_page(PageKind::TableDirectory, index, places, place)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_util::SplitMix64,
        v2::spine::tests::{number, place},
    };

    fn any_places(rng: &mut SplitMix64, count: usize) -> Vec<Option<Place>> {
        let mut places: Vec<_> = (0..count)
            .map(|_| match rng.next_u64() % 5 {
                0 => None,
                _ => Some(place(
                    1 + (rng.next_u64() % 63) as u8,
                    1 + (rng.next_u64() % u64::from(Place::MAX_INDEX)) as u32,
                )),
            })
            .collect();
        *places.last_mut().expect("a place") = Some(place(1, 1));
        places
    }

    #[test]
    fn a_table_page_gives_back_the_places_it_was_given() {
        assert_eq!(TABLE_ENTRIES, 1021);
        let mut rng = SplitMix64::new(0x7AB1E);
        for (round, count) in [1, 2, 17, 1020, TABLE_ENTRIES].into_iter().enumerate() {
            let places = any_places(&mut rng, count);
            let (index, here) = (round as u32 * 1000, place(4, 9 + round as u32));
            let image = table_page(index, &places, here).expect("a page");
            let page = TablePage::open(&image, index, here).expect("the page at its place");
            assert_eq!((page.index(), page.count()), (index, count));
            page.check().expect("in its one form");
            for (position, expected) in places.iter().enumerate() {
                assert_eq!(page.place(position), Ok(*expected));
            }
            assert_eq!(page.place(count), Ok(None));
            assert_eq!(page.place(usize::MAX), Ok(None));
            assert_eq!(image[..2], [23, 0]);
            assert_eq!(image[2..4], (count as u16).to_le_bytes());
            assert_eq!(image[4..8], index.to_le_bytes());

            let image = table_directory_page(index, &places, here).expect("a page");
            let page =
                TableDirectoryPage::open(&image, index, here).expect("the page at its place");
            assert_eq!((page.index(), page.count()), (index, count));
            page.check().expect("in its one form");
            for (position, expected) in places.iter().enumerate() {
                assert_eq!(page.place(position), Ok(*expected));
            }
            assert_eq!(image[0], 24);
        }
    }

    #[test]
    fn the_bytes_of_a_small_table_page() {
        // Table page 2 at index 6 of file 1: the pages 2043 and 2045 lie at
        // index 9 of file 1 and index 3 of file 2; no page has the number
        // 2044.
        let here = place(1, 6);
        let places = [Some(place(1, 9)), None, Some(place(2, 3))];
        let image = table_page(2, &places, here).expect("a page");
        let mut expected = vec![23, 0, 3, 0, 2, 0, 0, 0];
        expected.extend_from_slice(&[9, 0, 0, 0x04]);
        expected.extend_from_slice(&[0, 0, 0, 0]);
        expected.extend_from_slice(&[3, 0, 0, 0x08]);
        expected.resize(BODY_END, 0);
        assert_eq!(image[..BODY_END], expected[..]);
        assert_eq!(
            image[BODY_END..],
            crate::Checksum::of(&[&here.encode(), &expected]).encode()
        );
        assert_eq!(TablePosition::number(2, 0), Some(number(2043)));
        assert_eq!(TablePosition::number(2, 2), Some(number(2045)));
    }

    #[test]
    fn a_page_number_has_one_position_in_the_table() {
        let first = TablePosition::of(PageNumber::MIN);
        assert_eq!(
            first,
            TablePosition {
                directory_page: 0,
                in_directory: 0,
                table_page: 0,
                in_table: 0
            }
        );
        assert_eq!(TablePosition::of(number(1021)).in_table, 1020);
        assert_eq!(TablePosition::of(number(1021)).table_page, 0);
        assert_eq!(TablePosition::of(number(1022)).table_page, 1);
        assert_eq!(TablePosition::of(number(1022)).in_table, 0);
        let entries = TABLE_ENTRIES as u32;
        let second = TablePosition::of(number(entries * entries + 1));
        assert_eq!((second.directory_page, second.in_directory), (1, 0));
        assert_eq!((second.table_page, second.in_table), (entries, 0));
        let last = TablePosition::of(PageNumber::MAX);
        assert_eq!(last.directory_page, 4120);
        assert_eq!(last.table_page, 4_206_628);
        assert_eq!(
            TablePosition::number(last.table_page, last.in_table),
            Some(PageNumber::MAX)
        );
        assert_eq!(
            TablePosition::number(last.table_page, last.in_table + 1),
            None
        );
        assert_eq!(TablePosition::number(0, TABLE_ENTRIES), None);
        assert_eq!(TablePosition::number(u32::MAX, 0), None);
        let mut rng = SplitMix64::new(0x905);
        for _ in 0..20_000 {
            let page = number(rng.next_u64() as u32 | 1);
            let position = TablePosition::of(page);
            assert!(position.in_table < TABLE_ENTRIES && position.in_directory < TABLE_ENTRIES);
            assert_eq!(
                position.table_page,
                position.directory_page * entries + position.in_directory as u32
            );
            assert_eq!(
                TablePosition::number(position.table_page, position.in_table),
                Some(page)
            );
        }
    }

    #[test]
    fn a_table_page_is_refused_where_it_is_not_itself() {
        let here = place(1, 6);
        let places = [Some(place(1, 9)), None, Some(place(2, 3))];
        let image = table_page(2, &places, here).expect("a page");
        assert!(matches!(
            TablePage::open(&image, 2, place(1, 7)),
            Err(Error::Checksum { .. })
        ));
        assert_eq!(
            TablePage::open(&image, 3, here).map(|_| ()),
            Err(Error::WrongNumber {
                found: 2,
                expected: 3
            })
        );
        assert_eq!(
            TablePage::open(&image[..8], 2, here).map(|_| ()),
            Err(Error::PageLength { len: 8 })
        );
        // A table page is no directory page, and the other way round.
        assert_eq!(
            TableDirectoryPage::open(&image, 2, here).map(|_| ()),
            Err(Error::WrongPageKind {
                found: PageKind::Table,
                expected: PageKind::TableDirectory
            })
        );
        let directory = table_directory_page(2, &places, here).expect("a page");
        assert_eq!(
            TablePage::open(&directory, 2, here).map(|_| ()),
            Err(Error::WrongPageKind {
                found: PageKind::TableDirectory,
                expected: PageKind::Table
            })
        );
        let with = |change: &dyn Fn(&mut Image)| {
            let mut image = image;
            change(&mut image);
            seal(&mut image, here);
            image
        };
        let reserved = with(&|image| image[1] = 1);
        assert_eq!(
            TablePage::open(&reserved, 2, here).map(|_| ()),
            Err(Error::Page(Fault::Reserved))
        );
        let empty = with(&|image| image[2..4].fill(0));
        assert_eq!(
            TablePage::open(&empty, 2, here).map(|_| ()),
            Err(Error::Page(Fault::Empty))
        );
        let many = with(&|image| image[2..4].copy_from_slice(&1022u16.to_le_bytes()));
        assert_eq!(
            TablePage::open(&many, 2, here).map(|_| ()),
            Err(Error::Page(Fault::TooMany))
        );
        // A field that is no place: a file with no index, an index with no
        // file.
        for bytes in [[0, 0, 0, 0x04], [5, 0, 0, 0]] {
            let bad = with(&|image| image[8..12].copy_from_slice(&bytes));
            let page = TablePage::open(&bad, 2, here).expect("the page opens");
            let error = Error::Record {
                at: 0,
                fault: Fault::Place,
            };
            assert_eq!(page.place(0), Err(error));
            assert_eq!(page.place(2), Ok(places[2]));
            assert_eq!(page.check(), Err(error));
        }
        // The last position free, and a byte behind the places.
        let free_last = with(&|image| image[16..20].fill(0));
        let page = TablePage::open(&free_last, 2, here).expect("the page opens");
        assert_eq!(page.check(), Err(Error::Page(Fault::FreeLastSlot)));
        let padded = with(&|image| image[20] = 1);
        let page = TablePage::open(&padded, 2, here).expect("the page opens");
        assert_eq!(page.check(), Err(Error::Page(Fault::Padding)));
    }

    #[test]
    fn an_image_that_was_opened_is_taken_again_without_its_checksum() {
        let here = place(1, 6);
        let places = [Some(place(1, 9)), None, Some(place(2, 3))];
        let mut image = table_page(2, &places, here).expect("a page");
        image[BODY_END] ^= 1;
        assert!(TablePage::open(&image, 2, here).is_err());
        let page = TablePage::from_opened(&image).expect("the page");
        assert_eq!((page.index(), page.count()), (2, 3));
        assert_eq!(page.place(2), Ok(places[2]));
        assert!(TableDirectoryPage::from_opened(&image).is_err());
        let mut image = table_directory_page(2, &places, here).expect("a page");
        image[BODY_END] ^= 1;
        assert!(TableDirectoryPage::from_opened(&image).is_ok());
        assert!(TablePage::from_opened(&image).is_err());
    }

    #[test]
    fn the_builder_refuses_what_is_no_table_page() {
        let here = place(1, 1);
        let one = Some(place(1, 2));
        assert_eq!(table_page(0, &[], here), Err(Error::Page(Fault::Empty)));
        assert_eq!(
            table_page(0, &[one, None], here),
            Err(Error::Page(Fault::FreeLastSlot))
        );
        assert_eq!(
            table_page(0, &[one; TABLE_ENTRIES + 1], here),
            Err(Error::Page(Fault::TooMany))
        );
        assert_eq!(
            table_directory_page(0, &[None], here),
            Err(Error::Page(Fault::FreeLastSlot))
        );
    }

    #[test]
    fn no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form() {
        let mut rng = SplitMix64::new(0x7AB);
        let (mut passed, mut refused) = (0, 0);
        for round in 0..2000 {
            let count = 1 + (rng.next_u64() % 40) as usize;
            let places = any_places(&mut rng, count);
            let (index, here) = (round, place(1, 1 + round));
            let mut image = table_page(index, &places, here).expect("a page");
            for _ in 0..1 + rng.next_u64() % 2 {
                let at = (rng.next_u64() % (HEADER + 4 * count + 8) as u64) as usize;
                image[at] ^= 1 << (rng.next_u64() % 8);
            }
            seal(&mut image, here);
            let Ok(page) = TablePage::open(&image, index, here) else {
                refused += 1;
                continue;
            };
            let read: Result<Vec<_>, _> = (0..page.count()).map(|at| page.place(at)).collect();
            if page.check().is_err() {
                refused += 1;
                continue;
            }
            let read = read.expect("the check passed");
            assert_eq!(table_page(index, &read, here).expect("a page"), image);
            passed += 1;
        }
        assert!(
            passed > 300 && refused > 300,
            "{passed} passed, {refused} refused"
        );
    }
}
