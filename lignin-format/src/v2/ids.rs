//! The numbers of the new store: page numbers, slots, places, identities.
//!
//! See "Numbers and places" in `docs/lignindb/v2-format.md`.

use std::{
    fmt,
    num::{NonZeroU32, NonZeroU64},
};

/// The number of a page: what a record names, and what the table turns into
/// a [`Place`].
///
/// A 32-bit number from 1 up. Zero on disk means "no page". A page that is
/// written again keeps its number and takes a new place.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageNumber(NonZeroU32);

impl PageNumber {
    /// Bytes a page number takes on disk.
    pub const ENCODED_LEN: usize = 4;
    /// The smallest page number, `1`.
    pub const MIN: Self = Self(NonZeroU32::MIN);
    /// The largest page number, `2^32 - 1`.
    pub const MAX: Self = Self(NonZeroU32::MAX);

    /// The page number `raw`, or `None` for zero, which is no page.
    pub const fn new(raw: u32) -> Option<Self> {
        match NonZeroU32::new(raw) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// The number.
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// The bytes written to disk.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        self.get().to_le_bytes()
    }

    /// The bytes of a field that may hold no page: zero for `None`.
    pub const fn encode_optional(number: Option<Self>) -> [u8; Self::ENCODED_LEN] {
        match number {
            Some(number) => number.encode(),
            None => [0; Self::ENCODED_LEN],
        }
    }

    /// Reads a page number field. Zero decodes to `None`.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Option<Self> {
        Self::new(u32::from_le_bytes(bytes))
    }
}

impl fmt::Debug for PageNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "page#{}", self.get())
    }
}

impl fmt::Display for PageNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.get(), f)
    }
}

/// Names one record of a spine page: its entry in the page's directory.
///
/// One byte, from 0 to 254. A slot is a name: a page that is made again
/// keeps the slots of the records that stay in it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(u8);

impl Slot {
    /// Bytes a slot takes on disk.
    pub const ENCODED_LEN: usize = 1;
    /// The most slots one page has.
    pub const PER_PAGE: usize = 255;
    /// The first slot.
    pub const MIN: Self = Self(0);
    /// The last slot a page can have.
    pub const MAX: Self = Self(Self::PER_PAGE as u8 - 1);

    /// The slot at position `index` of a directory, or `None` past the last
    /// slot a page can have.
    pub const fn new(index: usize) -> Option<Self> {
        if index < Self::PER_PAGE {
            Some(Self(index as u8))
        } else {
            None
        }
    }

    /// The slot's position in the directory, counted from 0.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The byte written to disk.
    pub const fn encode(self) -> u8 {
        self.0
    }

    /// Reads a slot. The byte 255 is no slot.
    pub const fn decode(byte: u8) -> Option<Self> {
        Self::new(byte as usize)
    }
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "slot#{}", self.0)
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Where a node's record is: the number of its page and its slot there.
///
/// Five bytes where it stands whole, the page number and then the slot. In
/// a page a link to a record of the same page is the slot alone.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodePlace {
    page: PageNumber,
    slot: Slot,
}

impl NodePlace {
    /// Bytes a whole node place takes on disk.
    pub const ENCODED_LEN: usize = PageNumber::ENCODED_LEN + Slot::ENCODED_LEN;

    /// The place of the record in `slot` of the page `page`.
    pub const fn new(page: PageNumber, slot: Slot) -> Self {
        Self { page, slot }
    }

    /// The page.
    pub const fn page(self) -> PageNumber {
        self.page
    }

    /// The slot in that page.
    pub const fn slot(self) -> Slot {
        self.slot
    }

    /// The bytes written to disk.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let page = self.page.encode();
        [page[0], page[1], page[2], page[3], self.slot.encode()]
    }

    /// Reads a node place, or `None` where the bytes name no page or no
    /// slot.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Option<Self> {
        let page = PageNumber::decode([bytes[0], bytes[1], bytes[2], bytes[3]]);
        match (page, Slot::decode(bytes[4])) {
            (Some(page), Some(slot)) => Some(Self { page, slot }),
            _ => None,
        }
    }
}

impl fmt::Debug for NodePlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}/{}", self.page, self.slot)
    }
}

impl fmt::Display for NodePlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.page, self.slot)
    }
}

/// How many page files a store can have: a place names its file in six
/// bits, and zero is no file.
pub const PAGE_FILES: u8 = Place::MAX_FILE;

/// Where an image of a page lies: a page file and the index of a place of
/// 4 KiB in it.
///
/// Four bytes: the file in the upper [`Self::FILE_BITS`] bits and the index
/// in the lower [`Self::INDEX_BITS`]. Zero on disk means "no place". No
/// file has the number 0, and index 0 of every file is its header, so no
/// place has either.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place(NonZeroU32);

impl Place {
    /// Bytes a place takes on disk.
    pub const ENCODED_LEN: usize = 4;
    /// The bits of a place that name its file.
    pub const FILE_BITS: u32 = 6;
    /// The bits of a place that are the index in its file.
    pub const INDEX_BITS: u32 = 32 - Self::FILE_BITS;
    /// The largest file number: a store has at most this many page files.
    pub const MAX_FILE: u8 = (1 << Self::FILE_BITS) - 1;
    /// The largest index in a file.
    pub const MAX_INDEX: u32 = (1 << Self::INDEX_BITS) - 1;

    /// The place at `index` of the page file `file`, or `None` where the
    /// file is 0 or above [`Self::MAX_FILE`], or the index is 0 or above
    /// [`Self::MAX_INDEX`].
    pub const fn new(file: u8, index: u32) -> Option<Self> {
        if file == 0 || file > Self::MAX_FILE || index == 0 || index > Self::MAX_INDEX {
            return None;
        }
        match NonZeroU32::new(((file as u32) << Self::INDEX_BITS) | index) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// The number of the page file.
    pub const fn file(self) -> u8 {
        (self.0.get() >> Self::INDEX_BITS) as u8
    }

    /// The index of the place in its file: the image begins at this many
    /// times the page size.
    pub const fn index(self) -> u32 {
        self.0.get() & Self::MAX_INDEX
    }

    /// The bytes written to disk, and the bytes a page's checksum covers
    /// before the page's own.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        self.0.get().to_le_bytes()
    }

    /// The bytes of a field that may hold no place: zero for `None`.
    pub const fn encode_optional(place: Option<Self>) -> [u8; Self::ENCODED_LEN] {
        match place {
            Some(place) => place.encode(),
            None => [0; Self::ENCODED_LEN],
        }
    }

    /// Reads a place field: `Ok(None)` for zero, and `Err` with the number
    /// read where it has no file or no index.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Result<Option<Self>, u32> {
        let raw = u32::from_le_bytes(bytes);
        if raw == 0 {
            return Ok(None);
        }
        match Self::new((raw >> Self::INDEX_BITS) as u8, raw & Self::MAX_INDEX) {
            Some(place) => Ok(Some(place)),
            None => Err(raw),
        }
    }
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "file#{}@{}", self.file(), self.index())
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.file(), self.index())
    }
}

macro_rules! forty_bits {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(NonZeroU64);

        impl $name {
            /// Bytes the number takes on disk.
            pub const ENCODED_LEN: usize = 5;
            /// The smallest, `1`.
            pub const MIN: Self = Self(NonZeroU64::MIN);
            /// The largest, `2^40 - 1`.
            pub const MAX: Self = match Self::new((1 << 40) - 1) {
                Some(max) => max,
                None => panic!("2^40 - 1 has forty bits"),
            };

            /// The number `raw`, or `None` for zero and for a number of
            /// more than forty bits.
            pub const fn new(raw: u64) -> Option<Self> {
                if raw >> 40 != 0 {
                    return None;
                }
                match NonZeroU64::new(raw) {
                    Some(raw) => Some(Self(raw)),
                    None => None,
                }
            }

            /// The number.
            pub const fn get(self) -> u64 {
                self.0.get()
            }

            /// The bytes written to disk.
            pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
                let wide = self.get().to_le_bytes();
                [wide[0], wide[1], wide[2], wide[3], wide[4]]
            }

            /// Reads the field. Zero decodes to `None`.
            pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Option<Self> {
                Self::new(u64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], 0, 0, 0,
                ]))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.get())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.get(), f)
            }
        }
    };
}

forty_bits!(
    /// The identity of a node: given once by the store's counter and never
    /// changed or given again.
    ///
    /// Five bytes, from 1 up. Zero on disk is no identity.
    Identity,
    "node#"
);

forty_bits!(
    /// The generation of a subtree: the value the identity counter had when
    /// the subtree was made, so no two subtrees ever have the same.
    ///
    /// Five bytes, from 1 up. Zero on disk is no generation.
    Generation,
    "generation#"
);

/// The identity counter: the largest identity that was given to a node,
/// or zero where none was given.
///
/// Five bytes. It is in every group of the log and in every write-back
/// record, so that no identity which a durable record or image names is
/// given again.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Counter(u64);

impl Counter {
    /// Bytes the counter takes on disk.
    pub const ENCODED_LEN: usize = Identity::ENCODED_LEN;
    /// The counter of a store in which no node was given an identity.
    pub const NONE: Self = Self(0);

    /// The counter that stands at `identity`.
    pub const fn at(identity: Identity) -> Self {
        Self(identity.get())
    }

    /// The largest identity that was given, or `None` where none was.
    pub const fn last(self) -> Option<Identity> {
        Identity::new(self.0)
    }

    /// The identity the next node is given, with the counter that stands
    /// at it, or `None` once the last identity was given.
    pub const fn next(self) -> Option<(Identity, Self)> {
        match Identity::new(self.0 + 1) {
            Some(identity) => Some((identity, Self(self.0 + 1))),
            None => None,
        }
    }

    /// The bytes written to disk.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        let wide = self.0.to_le_bytes();
        [wide[0], wide[1], wide[2], wide[3], wide[4]]
    }

    /// Reads a counter. Every bit pattern is one.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Self {
        Self(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], 0, 0, 0,
        ]))
    }
}

/// The number of a hand-over: each write-back that is made durable makes
/// the next epoch.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Epoch(u64);

impl Epoch {
    /// Bytes an epoch takes on disk.
    pub const ENCODED_LEN: usize = 8;
    /// The epoch of a store that no write-back was made in.
    pub const FIRST: Self = Self(0);

    /// The epoch with this number.
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// The number.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The epoch after this one, or `None` after the last.
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }

    /// The bytes written to disk.
    pub const fn encode(self) -> [u8; Self::ENCODED_LEN] {
        self.0.to_le_bytes()
    }

    /// Reads an epoch. Every bit pattern is one.
    pub const fn decode(bytes: [u8; Self::ENCODED_LEN]) -> Self {
        Self(u64::from_le_bytes(bytes))
    }
}

impl fmt::Display for Epoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::SplitMix64;

    #[test]
    fn a_page_number_round_trips_and_zero_is_none() {
        assert_eq!(PageNumber::new(0), None);
        assert_eq!(PageNumber::decode([0; 4]), None);
        assert_eq!(PageNumber::encode_optional(None), [0; 4]);
        assert_eq!(PageNumber::MIN.get(), 1);
        assert_eq!(PageNumber::MAX.get(), u32::MAX);
        let mut rng = SplitMix64::new(1);
        for raw in [1, 2, 255, 256, 0x0102_0304, u32::MAX]
            .into_iter()
            .chain((0..1000).map(|_| rng.next_u64() as u32 | 1))
        {
            let number = PageNumber::new(raw).expect("not zero");
            assert_eq!(number.get(), raw);
            assert_eq!(number.encode(), raw.to_le_bytes());
            assert_eq!(PageNumber::decode(number.encode()), Some(number));
            assert_eq!(PageNumber::encode_optional(Some(number)), number.encode());
        }
        let seven = PageNumber::new(7).expect("not zero");
        assert_eq!(format!("{seven:?} {seven}"), "page#7 7");
        assert!(PageNumber::MIN < seven);
    }

    #[test]
    fn a_slot_is_one_byte_below_255() {
        assert_eq!(Slot::MIN.index(), 0);
        assert_eq!(Slot::MAX.index(), 254);
        for index in 0..Slot::PER_PAGE {
            let slot = Slot::new(index).expect("a slot of a page");
            assert_eq!(slot.index(), index);
            assert_eq!(usize::from(slot.encode()), index);
            assert_eq!(Slot::decode(slot.encode()), Some(slot));
        }
        assert_eq!(Slot::new(Slot::PER_PAGE), None);
        assert_eq!(Slot::new(usize::MAX), None);
        assert_eq!(Slot::decode(255), None);
        let slot = Slot::new(9).expect("a slot");
        assert_eq!(format!("{slot:?} {slot}"), "slot#9 9");
    }

    #[test]
    fn a_node_place_is_a_page_number_and_a_slot() {
        let page = PageNumber::new(0x0403_0201).expect("not zero");
        let slot = Slot::new(5).expect("a slot");
        let place = NodePlace::new(page, slot);
        assert_eq!((place.page(), place.slot()), (page, slot));
        assert_eq!(place.encode(), [1, 2, 3, 4, 5]);
        assert_eq!(NodePlace::decode([1, 2, 3, 4, 5]), Some(place));
        assert_eq!(NodePlace::decode([0, 0, 0, 0, 5]), None);
        assert_eq!(NodePlace::decode([1, 2, 3, 4, 255]), None);
        assert_eq!(format!("{place:?} {place}"), "page#67305985/5 67305985/5");
        let mut rng = SplitMix64::new(2);
        for _ in 0..1000 {
            let bytes: [u8; 5] = rng.bytes(5).try_into().expect("five bytes");
            match NodePlace::decode(bytes) {
                Some(place) => assert_eq!(place.encode(), bytes),
                None => assert!(bytes[..4] == [0; 4] || bytes[4] == 255),
            }
        }
    }

    #[test]
    fn a_place_is_six_bits_of_file_and_twenty_six_of_index() {
        assert_eq!(Place::FILE_BITS + Place::INDEX_BITS, 32);
        assert_eq!(Place::MAX_FILE, 63);
        assert_eq!(Place::MAX_INDEX, (1 << 26) - 1);
        let place = Place::new(3, 0x0012_3456).expect("a place");
        assert_eq!((place.file(), place.index()), (3, 0x0012_3456));
        assert_eq!(place.encode(), ((3u32 << 26) | 0x0012_3456).to_le_bytes());
        assert_eq!(Place::decode(place.encode()), Ok(Some(place)));
        assert_eq!(Place::encode_optional(Some(place)), place.encode());
        assert_eq!(Place::encode_optional(None), [0; 4]);
        assert_eq!(Place::decode([0; 4]), Ok(None));
        assert_eq!(format!("{place:?} {place}"), "file#3@1193046 3@1193046");
        for (file, index) in [
            (0, 1),
            (64, 1),
            (255, 1),
            (1, 0),
            (63, 0),
            (1, Place::MAX_INDEX + 1),
            (1, u32::MAX),
        ] {
            assert_eq!(Place::new(file, index), None, "file {file} index {index}");
        }
        for (file, index) in [
            (1, 1),
            (63, 1),
            (1, Place::MAX_INDEX),
            (63, Place::MAX_INDEX),
        ] {
            let place = Place::new(file, index).expect("a place");
            assert_eq!((place.file(), place.index()), (file, index));
        }
    }

    #[test]
    fn every_four_bytes_are_a_place_no_place_or_refused() {
        let mut rng = SplitMix64::new(3);
        let fixed = [
            0u32,
            1,
            1 << 26,
            (1 << 26) | 1,
            u32::MAX,
            63 << 26,
            0x03FF_FFFF,
        ];
        for raw in fixed
            .into_iter()
            .chain((0..20_000).map(|_| rng.next_u64() as u32))
        {
            let (file, index) = (raw >> 26, raw & 0x03FF_FFFF);
            match Place::decode(raw.to_le_bytes()) {
                Ok(None) => assert_eq!(raw, 0),
                Ok(Some(place)) => {
                    assert!(file != 0 && index != 0);
                    assert_eq!(place.encode(), raw.to_le_bytes());
                }
                Err(found) => {
                    assert_eq!(found, raw);
                    assert!(raw != 0 && (file == 0 || index == 0));
                }
            }
        }
    }

    #[test]
    fn an_identity_and_a_generation_are_forty_bits_from_one() {
        assert_eq!(Identity::new(0), None);
        assert_eq!(Identity::new(1 << 40), None);
        assert_eq!(Identity::new(u64::MAX), None);
        assert_eq!(Identity::MIN.get(), 1);
        assert_eq!(Identity::MAX.get(), (1 << 40) - 1);
        assert_eq!(Identity::decode([0; 5]), None);
        assert_eq!(Identity::MAX.encode(), [0xFF; 5]);
        assert_eq!(Generation::new(0), None);
        assert_eq!(Generation::new(1 << 40), None);
        assert_eq!(Generation::MIN.get(), 1);
        assert_eq!(Generation::MAX.get(), (1 << 40) - 1);
        assert_eq!(Generation::decode([0; 5]), None);
        let mut rng = SplitMix64::new(4);
        for raw in [1, 255, 256, 0x01_0203_0405, (1 << 40) - 1]
            .into_iter()
            .chain((0..1000).map(|_| (rng.next_u64() >> 24) | 1))
        {
            let identity = Identity::new(raw).expect("forty bits");
            assert_eq!(identity.get(), raw);
            assert_eq!(identity.encode()[..], raw.to_le_bytes()[..5]);
            assert_eq!(Identity::decode(identity.encode()), Some(identity));
            let generation = Generation::new(raw).expect("forty bits");
            assert_eq!(generation.get(), raw);
            assert_eq!(generation.encode(), identity.encode());
            assert_eq!(Generation::decode(generation.encode()), Some(generation));
        }
        let identity = Identity::new(12).expect("forty bits");
        let generation = Generation::new(34).expect("forty bits");
        assert_eq!(format!("{identity:?} {identity}"), "node#12 12");
        assert_eq!(format!("{generation:?} {generation}"), "generation#34 34");
        assert!(Identity::MIN < identity);
    }

    #[test]
    fn the_counter_gives_each_identity_once_and_ends_at_the_last() {
        assert_eq!(Counter::NONE.last(), None);
        assert_eq!(Counter::NONE.encode(), [0; 5]);
        let (first, counter) = Counter::NONE.next().expect("an identity");
        assert_eq!(
            (first, counter),
            (Identity::MIN, Counter::at(Identity::MIN))
        );
        assert_eq!(counter.last(), Some(Identity::MIN));
        let (second, later) = counter.next().expect("an identity");
        assert_eq!(second.get(), 2);
        assert!(later > counter);
        assert_eq!(Counter::decode(later.encode()), later);
        // The last identity is given, and none after it.
        let before_last = Counter::decode([0xFE, 0xFF, 0xFF, 0xFF, 0xFF]);
        let (last, full) = before_last.next().expect("the last identity");
        assert_eq!((last, full), (Identity::MAX, Counter::at(Identity::MAX)));
        assert_eq!(full.next(), None);
        assert_eq!(Counter::decode([0xFF; 5]), full);
    }

    #[test]
    fn an_epoch_counts_up_from_zero() {
        assert_eq!(Epoch::FIRST.get(), 0);
        assert_eq!(Epoch::FIRST.next(), Some(Epoch::new(1)));
        assert_eq!(Epoch::new(u64::MAX).next(), None);
        let epoch = Epoch::new(0x0807_0605_0403_0201);
        assert_eq!(epoch.encode(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(Epoch::decode(epoch.encode()), epoch);
        assert_eq!(format!("{epoch}"), "578437695752307201");
        assert!(Epoch::FIRST < epoch);
    }
}
