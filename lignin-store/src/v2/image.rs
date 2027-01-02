//! An image, held against the place it lies at and the number it is asked
//! for by.
//!
//! The formats take an image in two ways (`docs/lignindb/v2-format.md`,
//! section 5): opened from bytes, with its place and its number, or taken
//! as it was opened before. The store is where bytes are opened. It holds
//! an image to its place (P3) and to its number (P4) once: when the image
//! is handed to it to be written, and when it comes into memory from a
//! file. From then on a reader takes the image as one that was opened.

use std::fmt;

use lignin_format::v2::{
    kind_at, FlatBranch, FlatLeaf, LongIndexPage, LongPage, PageKind, PageNumber, Place, SpinePage,
    ValuePage,
};

/// Why bytes are not the image of a page number at a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFault {
    /// The bytes are no page, were sealed for another place, are torn or
    /// damaged, or hold another number than the one asked for.
    Format(lignin_format::v2::Error),
    /// The image is a page of a kind that has no page number: a page of
    /// the table, of its directory or of the free map, which the store
    /// writes for itself and which no table names.
    Unnumbered(PageKind),
}

impl fmt::Display for ImageFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(error) => error.fmt(f),
            Self::Unnumbered(kind) => write!(f, "a {kind} page has no page number"),
        }
    }
}

impl std::error::Error for ImageFault {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Format(error) => Some(error),
            Self::Unnumbered(_) => None,
        }
    }
}

impl From<lignin_format::v2::Error> for ImageFault {
    fn from(error: lignin_format::v2::Error) -> Self {
        Self::Format(error)
    }
}

/// Holds `bytes` to being the image of the page `page` at `place`, and
/// says of which kind it is.
///
/// This is the opening of a page from bytes, by the opener of its kind:
/// the length, the checksum with the place, the kind, what that opener
/// holds the page's header to (that the page is not empty, and for some
/// kinds a count or a link of the header), and the number the page names
/// itself by. No record or entry of the page is read.
pub fn held(bytes: &[u8], page: PageNumber, place: Place) -> Result<PageKind, ImageFault> {
    let kind = match bytes.first().map(|&code| PageKind::from_code(code)) {
        Some(Ok(kind)) => kind,
        // The first byte is no kind, or there is none: the bytes are cut,
        // torn or of no page, and the reader of a kind says which.
        _ => kind_at(bytes, place)?,
    };
    match kind {
        PageKind::Spine => SpinePage::open(bytes, page, place).map(drop),
        PageKind::ValueOwn | PageKind::ValueShared => ValuePage::open(bytes, page, place).map(drop),
        PageKind::Long => LongPage::open(bytes, page, place).map(drop),
        PageKind::LongIndex => LongIndexPage::open(bytes, page, place).map(drop),
        PageKind::FlatLeaf => FlatLeaf::open(bytes, page, place).map(drop),
        PageKind::FlatBranch => FlatBranch::open(bytes, page, place).map(drop),
        PageKind::Table | PageKind::TableDirectory | PageKind::FreeMap => {
            kind_at(bytes, place)?;
            return Err(ImageFault::Unnumbered(kind));
        }
    }?;
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use lignin_format::v2::{
        long_index_page, long_page, table_directory_page, table_page, EntryValue, Error,
        FlatBranchBuilder, FlatLeafBuilder, FreeMapBuilder, Hosting, Identity, Image, MerkLen,
        Node, PageKind, PageNumber, Place, Slot, SpineBuilder, Value, ValueBuilder, ValueEntry,
        PAGE_SIZE,
    };
    use lignin_format::Checksum;

    use super::{held, ImageFault};

    fn page(number: u32) -> PageNumber {
        PageNumber::new(number).expect("a page number")
    }

    fn place(index: u32) -> Place {
        Place::new(1, index).expect("a place")
    }

    fn long(number: u32, at: Place) -> Image {
        long_page(page(number), b"some bytes of a long value", at).expect("a long page")
    }

    #[test]
    fn an_image_is_held_to_its_place_and_to_its_number() {
        let image = long(7, place(40));
        assert_eq!(held(&image, page(7), place(40)), Ok(PageKind::Long));
        // Sealed for another place than the one it is said to lie at.
        assert!(matches!(
            held(&image, page(7), place(41)),
            Err(ImageFault::Format(Error::Checksum { .. }))
        ));
        // The image of another page than the one asked for.
        assert_eq!(
            held(&image, page(9), place(40)),
            Err(ImageFault::Format(Error::WrongNumber {
                found: 7,
                expected: 9
            }))
        );
    }

    #[test]
    fn bytes_that_are_no_page_are_refused_by_what_they_fail_first() {
        let image = long(7, place(40));
        // Cut, and nothing at all: the length.
        assert_eq!(
            held(&image[..100], page(7), place(40)),
            Err(ImageFault::Format(Error::PageLength { len: 100 }))
        );
        assert_eq!(
            held(&[], page(7), place(40)),
            Err(ImageFault::Format(Error::PageLength { len: 0 }))
        );
        // Torn in its body, and torn in its first byte: the checksum, also
        // where the first byte is no kind any more.
        for at in [0, 1, 2_000, PAGE_SIZE - 1] {
            let mut torn = image;
            torn[at] ^= 0x40;
            assert!(
                matches!(
                    held(&torn, page(7), place(40)),
                    Err(ImageFault::Format(Error::Checksum { .. }))
                ),
                "byte {at}"
            );
        }
        // A place that was never written, or was punched.
        assert!(matches!(
            held(&[0; PAGE_SIZE], page(7), place(40)),
            Err(ImageFault::Format(_))
        ));
    }

    #[test]
    fn a_whole_image_of_no_kind_is_refused_by_its_kind() {
        // Bytes with the checksum of their place and a first byte that is
        // no kind of this store: a kind of the store before it, and none.
        let sealed = |kind: u8| {
            let mut image = long(7, place(40));
            image[0] = kind;
            let checksum = Checksum::of(&[&place(40).encode(), &image[..PAGE_SIZE - 4]]);
            image[PAGE_SIZE - 4..].copy_from_slice(&checksum.encode());
            image
        };
        assert_eq!(
            held(&sealed(2), page(7), place(40)),
            Err(ImageFault::Format(Error::OldPageKind { code: 2 }))
        );
        assert_eq!(
            held(&sealed(200), page(7), place(40)),
            Err(ImageFault::Format(Error::UnknownPageKind { code: 200 }))
        );
        // The same bytes at another place fail their checksum first.
        assert!(matches!(
            held(&sealed(200), page(7), place(41)),
            Err(ImageFault::Format(Error::Checksum { .. }))
        ));
    }

    #[test]
    fn a_page_of_every_numbered_kind_is_held_to_its_number() {
        let at = place(40);
        let seven = page(7);
        let node = Identity::new(1).expect("an identity");
        // A value lies in a value page where it is too long for its record.
        let long_value = [7; 200];
        let entry = ValueEntry {
            identity: node,
            merk_len: MerkLen::of(2 + 1 + 64 + long_value.len() as u64),
            key: b"key",
            value: EntryValue::Whole(&long_value),
        };
        let spine = {
            let mut builder = SpineBuilder::new(seven);
            let record = Node {
                identity: node,
                key: b"key",
                left: None,
                right: None,
                feature: &[0],
                value_hash: None,
                hosting: Hosting::Nothing,
                value: Value::Inline(b"a value"),
            };
            builder.push(Slot::MIN, &record).expect("a record");
            builder.finish(at).expect("a spine page")
        };
        let own = {
            let mut builder = ValueBuilder::own(seven, None, None).expect("a value page");
            builder.push(&entry).expect("an entry");
            builder.finish(at).expect("a value page")
        };
        let shared = {
            let mut builder = ValueBuilder::shared(seven);
            builder.push(&entry).expect("an entry");
            builder.finish(at).expect("a shared value page")
        };
        let leaf = {
            let mut builder = FlatLeafBuilder::new(seven, b"").expect("a leaf");
            builder
                .push(b"key", &EntryValue::Whole(b"a value"))
                .expect("an entry");
            builder.finish(at).expect("a leaf")
        };
        let branch = {
            let mut builder = FlatBranchBuilder::new(seven, 1, b"", page(8)).expect("a branch");
            builder.push(b"key", page(9)).expect("a separator");
            builder.finish(at).expect("a branch")
        };
        let images = [
            (PageKind::Spine, spine),
            (PageKind::ValueOwn, own),
            (PageKind::ValueShared, shared),
            (PageKind::Long, long(7, at)),
            (
                PageKind::LongIndex,
                long_index_page(seven, 1, &[page(8), page(9)], at).expect("an index page"),
            ),
            (PageKind::FlatLeaf, leaf),
            (PageKind::FlatBranch, branch),
        ];
        for (kind, image) in images {
            assert_eq!(held(&image, seven, at), Ok(kind), "{kind}");
            assert_eq!(
                held(&image, page(8), at),
                Err(ImageFault::Format(Error::WrongNumber {
                    found: 7,
                    expected: 8
                })),
                "{kind}"
            );
            assert!(
                matches!(
                    held(&image, seven, place(41)),
                    Err(ImageFault::Format(Error::Checksum { .. }))
                ),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_page_of_the_stores_own_has_no_number() {
        let at = place(40);
        let table = table_page(0, &[Some(place(1))], at).expect("a table page");
        let directory = table_directory_page(0, &[Some(place(2))], at).expect("a directory page");
        let free_map = FreeMapBuilder::new(1, 0)
            .expect("a free map page")
            .finish(at);
        for (kind, image) in [
            (PageKind::Table, table),
            (PageKind::TableDirectory, directory),
            (PageKind::FreeMap, free_map),
        ] {
            assert_eq!(
                held(&image, page(1), at),
                Err(ImageFault::Unnumbered(kind)),
                "{kind}"
            );
            // At another place it is no image at all, whatever its kind.
            assert!(
                matches!(
                    held(&image, page(1), place(41)),
                    Err(ImageFault::Format(Error::Checksum { .. }))
                ),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_fault_says_in_one_line_what_failed() {
        let format = ImageFault::from(Error::PageLength { len: 3 });
        assert_eq!(format.to_string(), Error::PageLength { len: 3 }.to_string());
        assert!(format.source().is_some());
        let own = ImageFault::Unnumbered(PageKind::Table);
        assert_eq!(own.to_string(), "a table page has no page number");
        assert!(own.source().is_none());
    }
}
