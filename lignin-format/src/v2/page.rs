//! What every page of the new store shares: its size, its kind, its
//! checksum.
//!
//! See "The page" in `docs/lignindb/v2-format.md`.

use std::fmt;

use super::{error::Error, error::Fault, ids::Place};
use crate::checksum::Checksum;

/// The bytes of a page: every image is exactly this long, on disk and in
/// memory.
pub const PAGE_SIZE: usize = 4096;

/// Where a page's checksum begins: everything a page holds lies before it.
pub(crate) const BODY_END: usize = PAGE_SIZE - Checksum::ENCODED_LEN;

/// One image of a page.
pub type Image = [u8; PAGE_SIZE];

/// A hash as Merk makes it.
pub type Hash = [u8; 32];

/// What a page holds, as its first byte says.
///
/// The codes of the store before this one (1, 2 and 3) are none of these,
/// so an image of that store is never taken for one of this.
///
/// The codes 17 and 18 are none of these either. They are withdrawn: a
/// value page whose entries hold no length of Merk's record was written
/// under them. No page is written under them, and none is read: each is
/// refused by a name of its own and is never given again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PageKind {
    /// Records of Merk nodes.
    Spine = 16,
    /// A whole page of a value that is longer than a page.
    Long = 19,
    /// The numbers of a long value's pages, where they do not fit its
    /// entry.
    LongIndex = 20,
    /// A leaf of the flat tree.
    FlatLeaf = 21,
    /// A branch of the flat tree.
    FlatBranch = 22,
    /// Places of pages, by page number.
    Table = 23,
    /// Places of table pages.
    TableDirectory = 24,
    /// A page of the free map: one bit for each place of a run of places of
    /// one page file.
    FreeMap = 25,
    /// Values of one Merk, in key order, with the number of its next page.
    ValueOwn = 26,
    /// Values of several small Merks.
    ValueShared = 27,
}

impl PageKind {
    /// Every kind, in the order of the codes.
    pub const ALL: [Self; 10] = [
        Self::Spine,
        Self::Long,
        Self::LongIndex,
        Self::FlatLeaf,
        Self::FlatBranch,
        Self::Table,
        Self::TableDirectory,
        Self::FreeMap,
        Self::ValueOwn,
        Self::ValueShared,
    ];

    /// The largest page kind code of the store before this one.
    const LAST_OLD_CODE: u8 = 3;

    /// The codes that are withdrawn: the value pages whose entries hold no
    /// length of Merk's record, a Merk's own and shared.
    pub const WITHDRAWN: [u8; 2] = [17, 18];

    /// The byte written to disk.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The kind with this code.
    pub const fn from_code(code: u8) -> Result<Self, Error> {
        Ok(match code {
            16 => Self::Spine,
            19 => Self::Long,
            20 => Self::LongIndex,
            21 => Self::FlatLeaf,
            22 => Self::FlatBranch,
            23 => Self::Table,
            24 => Self::TableDirectory,
            25 => Self::FreeMap,
            26 => Self::ValueOwn,
            27 => Self::ValueShared,
            1..=Self::LAST_OLD_CODE => return Err(Error::OldPageKind { code }),
            17 | 18 => return Err(Error::WithdrawnPageKind { code }),
            _ => return Err(Error::UnknownPageKind { code }),
        })
    }
}

impl fmt::Display for PageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Spine => "spine",
            Self::ValueOwn => "value",
            Self::ValueShared => "shared value",
            Self::Long => "long value",
            Self::LongIndex => "long value index",
            Self::FlatLeaf => "flat leaf",
            Self::FlatBranch => "flat branch",
            Self::Table => "table",
            Self::TableDirectory => "table directory",
            Self::FreeMap => "free map",
        })
    }
}

/// The checksum of an image that lies, or will lie, at `place`.
fn checksum(place: Place, body: &[u8]) -> Checksum {
    Checksum::of(&[&place.encode(), body])
}

/// Writes the checksum of `image` at `place` into its last four bytes.
pub(crate) fn seal(image: &mut Image, place: Place) {
    let (body, stored) = image.split_at_mut(BODY_END);
    stored.copy_from_slice(&checksum(place, body).encode());
}

/// Checks that `bytes` are one image whose checksum is that of the place
/// it was read from.
pub(crate) fn verified(bytes: &[u8], place: Place) -> Result<&Image, Error> {
    let image: &Image = bytes
        .try_into()
        .map_err(|_| Error::PageLength { len: bytes.len() })?;
    let (body, stored) = image.split_at(BODY_END);
    let stored = Checksum::decode([stored[0], stored[1], stored[2], stored[3]]);
    let computed = checksum(place, body);
    if stored != computed {
        return Err(Error::Checksum {
            stored: stored.get(),
            computed: computed.get(),
        });
    }
    Ok(image)
}

/// Checks that `bytes` are one image of the place they were read from and
/// says of which kind.
///
/// It is what a reader that does not know what lies at a place asks first.
pub fn kind_at(bytes: &[u8], place: Place) -> Result<PageKind, Error> {
    PageKind::from_code(verified(bytes, place)?[0])
}

/// Checks the first byte of an image against the kind asked for.
#[inline]
pub(crate) fn expect_kind(image: &Image, expected: PageKind) -> Result<(), Error> {
    if image[0] == expected.code() {
        return Ok(());
    }
    Err(other_kind(image[0], expected))
}

/// Why an image whose first byte is `code` is no page of the kind
/// `expected`.
#[cold]
fn other_kind(code: u8, expected: PageKind) -> Error {
    match PageKind::from_code(code) {
        Ok(found) => Error::WrongPageKind { found, expected },
        Err(error) => error,
    }
}

/// Checks the number an image holds against the one it was asked for by.
pub(crate) fn expect_number(found: u32, expected: u32) -> Result<(), Error> {
    if found != expected {
        return Err(Error::WrongNumber { found, expected });
    }
    Ok(())
}

/// Checks that every byte of `bytes` is zero.
pub(crate) fn expect_zeros(bytes: &[u8]) -> Result<(), Error> {
    if bytes.iter().any(|&byte| byte != 0) {
        return Err(Error::Page(Fault::Padding));
    }
    Ok(())
}

/// The little-endian `u16` at `at`.
#[inline]
pub(crate) fn u16_at(image: &Image, at: usize) -> u16 {
    let (bytes, _) = image[at..at + 2].as_chunks();
    u16::from_le_bytes(bytes[0])
}

/// The little-endian `u32` at `at`.
#[inline]
pub(crate) fn u32_at(image: &Image, at: usize) -> u32 {
    let (bytes, _) = image[at..at + 4].as_chunks();
    u32::from_le_bytes(bytes[0])
}

/// The bytes of a record that are still to be read.
#[derive(Clone, Copy)]
pub(crate) struct Fields<'a> {
    rest: &'a [u8],
}

impl<'a> Fields<'a> {
    #[inline]
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    /// The next byte.
    #[inline]
    pub(crate) fn byte(&mut self) -> Result<u8, Fault> {
        let (&byte, rest) = self.rest.split_first().ok_or(Fault::Cut)?;
        self.rest = rest;
        Ok(byte)
    }

    /// The next `len` bytes.
    #[inline]
    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8], Fault> {
        let (head, rest) = self.rest.split_at_checked(len).ok_or(Fault::Cut)?;
        self.rest = rest;
        Ok(head)
    }

    /// The next `N` bytes.
    #[inline]
    pub(crate) fn array<const N: usize>(&mut self) -> Result<&'a [u8; N], Fault> {
        let (head, rest) = self.rest.split_first_chunk::<N>().ok_or(Fault::Cut)?;
        self.rest = rest;
        Ok(head)
    }

    /// The next little-endian `u32`.
    #[inline]
    pub(crate) fn u32(&mut self) -> Result<u32, Fault> {
        self.array().map(|bytes| u32::from_le_bytes(*bytes))
    }

    /// A length in its shortest form: seven bits a byte, the lowest first,
    /// the high bit set on every byte but the last.
    pub(crate) fn varint(&mut self) -> Result<u32, Fault> {
        let mut value = 0u32;
        for shift in (0..35).step_by(7) {
            let byte = self.byte()?;
            let bits = u32::from(byte & 0x7F);
            if shift == 28 && bits > 0x0F {
                return Err(Fault::Varint);
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                if byte == 0 && shift != 0 {
                    return Err(Fault::Varint);
                }
                return Ok(value);
            }
        }
        Err(Fault::Varint)
    }

    /// What is left.
    #[inline]
    pub(crate) const fn rest(self) -> &'a [u8] {
        self.rest
    }

    /// Whether nothing is left.
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }
}

/// The bytes [`Fields::varint`] reads `value` from.
pub(crate) const fn varint_len(value: u32) -> usize {
    match value {
        0..=0x7F => 1,
        0x80..=0x3FFF => 2,
        0x4000..=0x1F_FFFF => 3,
        0x20_0000..=0x0FFF_FFFF => 4,
        _ => 5,
    }
}

/// Writes `value` at the front of `out` in the form [`Fields::varint`]
/// reads, and answers how many bytes that took. `out` holds at least
/// [`varint_len`] bytes.
pub(crate) fn put_varint(out: &mut [u8], mut value: u32) -> usize {
    let mut at = 0;
    while value >= 0x80 {
        out[at] = value as u8 | 0x80;
        value >>= 7;
        at += 1;
    }
    out[at] = value as u8;
    at + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::SplitMix64;

    fn place(file: u8, index: u32) -> Place {
        Place::new(file, index).expect("a place")
    }

    #[test]
    fn a_kind_has_one_code_and_no_code_of_the_store_before() {
        for kind in PageKind::ALL {
            assert_eq!(PageKind::from_code(kind.code()), Ok(kind));
            assert!(kind.code() > PageKind::LAST_OLD_CODE);
            assert!(!kind.to_string().is_empty());
        }
        let (mut known, mut withdrawn) = (0, Vec::new());
        for code in 0..=u8::MAX {
            match PageKind::from_code(code) {
                Ok(kind) => {
                    assert_eq!(kind.code(), code);
                    known += 1;
                }
                Err(Error::OldPageKind { code: found }) => {
                    assert_eq!(found, code);
                    assert!((1..=3).contains(&code));
                }
                Err(Error::WithdrawnPageKind { code: found }) => {
                    assert_eq!(found, code);
                    withdrawn.push(code);
                }
                Err(error) => assert_eq!(error, Error::UnknownPageKind { code }),
            }
        }
        assert_eq!(known, PageKind::ALL.len());
        // The two codes that are withdrawn are no kind, and the value pages
        // have codes of their own.
        assert_eq!(withdrawn, PageKind::WITHDRAWN);
        assert_eq!(withdrawn, [17, 18]);
        assert_eq!(
            (PageKind::ValueOwn.code(), PageKind::ValueShared.code()),
            (26, 27)
        );
        assert!(PageKind::ALL.is_sorted_by_key(|kind| kind.code()));
        assert_eq!(
            PageKind::from_code(0),
            Err(Error::UnknownPageKind { code: 0 })
        );
    }

    #[test]
    fn a_sealed_image_verifies_at_its_place_and_at_no_other() {
        let mut rng = SplitMix64::new(11);
        let mut image: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        image[0] = PageKind::Spine.code();
        let here = place(1, 7);
        seal(&mut image, here);
        assert_eq!(verified(&image, here), Ok(&image));
        assert_eq!(kind_at(&image, here), Ok(PageKind::Spine));
        for other in [place(1, 8), place(2, 7), place(63, 7), place(1, 6)] {
            assert!(
                matches!(verified(&image, other), Err(Error::Checksum { .. })),
                "an image of {here} is refused at {other}"
            );
            assert!(matches!(
                kind_at(&image, other),
                Err(Error::Checksum { .. })
            ));
        }
    }

    #[test]
    fn an_image_that_is_cut_or_too_long_is_refused_by_its_length() {
        let mut image = [0u8; PAGE_SIZE];
        image[0] = PageKind::Table.code();
        let here = place(1, 1);
        seal(&mut image, here);
        for len in [0, 1, 4, PAGE_SIZE - 1] {
            assert_eq!(
                verified(&image[..len], here),
                Err(Error::PageLength { len })
            );
        }
        let mut long = image.to_vec();
        long.push(0);
        assert_eq!(
            verified(&long, here),
            Err(Error::PageLength { len: PAGE_SIZE + 1 })
        );
    }

    #[test]
    fn every_flipped_bit_of_an_image_is_refused() {
        let mut rng = SplitMix64::new(12);
        let mut image: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        let here = place(5, 99);
        seal(&mut image, here);
        for bit in 0..PAGE_SIZE * 8 {
            image[bit / 8] ^= 1 << (bit % 8);
            assert!(matches!(
                verified(&image, here),
                Err(Error::Checksum { .. })
            ));
            image[bit / 8] ^= 1 << (bit % 8);
        }
        assert!(verified(&image, here).is_ok());
    }

    #[test]
    fn a_torn_image_is_refused() {
        let mut rng = SplitMix64::new(13);
        let here = place(1, 3);
        let mut old: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        let mut new: Image = rng.bytes(PAGE_SIZE).try_into().expect("a page");
        seal(&mut old, here);
        seal(&mut new, here);
        for cut in (512..PAGE_SIZE).step_by(512) {
            let mut torn = old;
            torn[..cut].copy_from_slice(&new[..cut]);
            assert!(matches!(verified(&torn, here), Err(Error::Checksum { .. })));
            let mut zeroed = new;
            zeroed[cut..].fill(0);
            assert!(matches!(
                verified(&zeroed, here),
                Err(Error::Checksum { .. })
            ));
        }
    }

    #[test]
    fn a_place_that_reads_as_zeros_is_no_page_even_where_its_checksum_fits() {
        // For one place in 2^32 the checksum of 4,092 zero bytes is the four
        // zero bytes that follow them. The kind keeps such a hole from being
        // a page: here the same thing is made by sealing zeros.
        let here = place(1, 1);
        let zeros = [0u8; PAGE_SIZE];
        assert!(matches!(
            verified(&zeros, here),
            Err(Error::Checksum { .. })
        ));
        let mut sealed = zeros;
        seal(&mut sealed, here);
        assert!(verified(&sealed, here).is_ok());
        assert_eq!(
            kind_at(&sealed, here),
            Err(Error::UnknownPageKind { code: 0 })
        );
        for kind in PageKind::ALL {
            assert_eq!(
                verified(&sealed, here).and_then(|image| expect_kind(image, kind)),
                Err(Error::UnknownPageKind { code: 0 })
            );
        }
    }

    #[test]
    fn an_image_of_another_kind_or_of_the_store_before_is_refused_by_name() {
        let here = place(2, 2);
        let mut image = [0u8; PAGE_SIZE];
        image[0] = PageKind::ValueOwn.code();
        seal(&mut image, here);
        let as_kind =
            |image: &Image, kind| verified(image, here).and_then(|image| expect_kind(image, kind));
        assert_eq!(as_kind(&image, PageKind::ValueOwn), Ok(()));
        assert_eq!(
            as_kind(&image, PageKind::Spine),
            Err(Error::WrongPageKind {
                found: PageKind::ValueOwn,
                expected: PageKind::Spine
            })
        );
        for code in 1..=3 {
            image[0] = code;
            seal(&mut image, here);
            assert_eq!(
                as_kind(&image, PageKind::Spine),
                Err(Error::OldPageKind { code })
            );
        }
        // A code that is withdrawn is refused by its own name, whatever
        // kind is asked for, the value pages too.
        for code in PageKind::WITHDRAWN {
            image[0] = code;
            seal(&mut image, here);
            assert_eq!(
                kind_at(&image, here),
                Err(Error::WithdrawnPageKind { code })
            );
            for kind in PageKind::ALL {
                assert_eq!(
                    as_kind(&image, kind),
                    Err(Error::WithdrawnPageKind { code })
                );
            }
        }
        assert_eq!(expect_number(7, 7), Ok(()));
        assert_eq!(
            expect_number(7, 8),
            Err(Error::WrongNumber {
                found: 7,
                expected: 8
            })
        );
        assert_eq!(expect_zeros(&[0; 9]), Ok(()));
        assert_eq!(expect_zeros(&[0, 0, 1]), Err(Error::Page(Fault::Padding)));
    }

    #[test]
    fn a_length_has_one_form_and_every_other_is_refused() {
        let mut rng = SplitMix64::new(14);
        let borders = [
            0u32,
            1,
            0x7F,
            0x80,
            0x3FFF,
            0x4000,
            0x1F_FFFF,
            0x20_0000,
            0x0FFF_FFFF,
            0x1000_0000,
            u32::MAX,
        ];
        for value in borders
            .into_iter()
            .chain((0..5000).map(|_| (rng.next_u64() >> (rng.next_u64() % 64)) as u32))
        {
            let mut out = [0u8; 5];
            let len = put_varint(&mut out, value);
            assert_eq!(len, varint_len(value));
            let mut fields = Fields::new(&out[..len]);
            assert_eq!(fields.varint(), Ok(value));
            assert!(fields.is_empty());
            for cut in 0..len {
                assert_eq!(Fields::new(&out[..cut]).varint(), Err(Fault::Cut));
            }
        }
        // A zero byte behind a continued one says nothing: not the shortest form.
        assert_eq!(Fields::new(&[0x80, 0x00]).varint(), Err(Fault::Varint));
        assert_eq!(
            Fields::new(&[0xFF, 0x80, 0x00]).varint(),
            Err(Fault::Varint)
        );
        // More than 32 bits.
        assert_eq!(
            Fields::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x10]).varint(),
            Err(Fault::Varint)
        );
        assert_eq!(
            Fields::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]).varint(),
            Err(Fault::Varint)
        );
        assert_eq!(
            Fields::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x0F]).varint(),
            Ok(u32::MAX)
        );
        // Every string of up to five bytes is a length that writes back to
        // the same bytes, or is refused.
        for _ in 0..20_000 {
            let bytes = rng.bytes(5);
            let mut fields = Fields::new(&bytes);
            if let Ok(value) = fields.varint() {
                let read = 5 - fields.rest().len();
                let mut out = [0u8; 5];
                assert_eq!(put_varint(&mut out, value), read);
                assert_eq!(out[..read], bytes[..read]);
            }
        }
    }

    #[test]
    fn fields_are_read_in_order_and_never_past_the_end() {
        let bytes = [1u8, 2, 3, 4, 5, 6, 7, 8, 9];
        let mut fields = Fields::new(&bytes);
        assert_eq!(fields.byte(), Ok(1));
        assert_eq!(fields.take(2), Ok(&bytes[1..3]));
        assert_eq!(fields.array::<2>(), Ok(&[4, 5]));
        assert_eq!(fields.byte(), Ok(6));
        assert_eq!(fields.rest(), &bytes[6..]);
        assert_eq!(fields.u32(), Err(Fault::Cut));
        assert_eq!(fields.take(4), Err(Fault::Cut));
        assert_eq!(fields.array::<4>(), Err(Fault::Cut));

        assert_eq!(fields.take(3), Ok(&bytes[6..]));
        assert!(fields.is_empty());
        assert_eq!(fields.byte(), Err(Fault::Cut));
        assert_eq!(Fields::new(&[1, 0, 0, 0]).u32(), Ok(1));
        let image = {
            let mut image = [0u8; PAGE_SIZE];
            image[10..14].copy_from_slice(&[1, 2, 3, 4]);
            image
        };
        assert_eq!(u16_at(&image, 10), 0x0201);
        assert_eq!(u32_at(&image, 10), 0x0403_0201);
    }
}
