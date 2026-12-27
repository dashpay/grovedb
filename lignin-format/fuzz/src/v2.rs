//! What the targets of the new store's pages share.
//!
//! An input is the control byte, one image, and what the target does with
//! the page behind it. An image that is shorter than a page is filled with
//! zeros. Bit 0 of the control byte keeps the checksum as the input has it;
//! when it is clear the image gets the checksum of the place it lies at.
//! Bit 1 reads the page from another place than that, and bit 2 asks for
//! another number than the page names: both must be refused.

use std::fmt::Write as _;

use lignin_format::{
    v2::{
        kind_at, long_index_page, long_page, table_directory_page, table_page, Epoch, Error, Fault,
        FlatBranch, FlatLeaf, FreeMapPage, Generation, Hosting, Identity, Image, LongIndexPage,
        LongPage, LongShape, NodePlace, PageKind, PageList, PageNumber, Patch, Place, Slot,
        SpineBuilder, SpinePage, SpineRecord, TableDirectoryPage, TablePage, TablePosition,
        ValueBuilder, ValuePage, PAGE_SIZE, TABLE_ENTRIES,
    },
    Checksum,
};

use crate::{v2_files::touch_free_map, Input};

/// Where the image of an input lies.
pub fn home() -> Place {
    Place::new(1, 1).expect("a place")
}

/// Another place than [`home`].
pub fn elsewhere() -> Place {
    Place::new(2, 1).expect("a place")
}

/// Writes the checksum of `image` as it lies at `place`.
pub fn seal(image: &mut Image, place: Place) {
    let (body, stored) = image.split_at_mut(PAGE_SIZE - 4);
    stored.copy_from_slice(&Checksum::of(&[&place.encode()[..], body]).encode());
}

/// Formats an error, so that every `Display` arm a reader can reach runs.
pub fn show(error: &Error) {
    let mut text = String::new();
    write!(text, "{error} {error:?}").expect("formatting into a string");
    assert!(!text.is_empty());
}

/// Formats the error of a result, if it has one, and gives the value back.
pub fn ok<T>(result: Result<T, Error>) -> Option<T> {
    result.inspect_err(show).ok()
}

/// The image of an input, where it is read, and the bytes behind it.
pub struct Page<'a> {
    pub image: Image,
    /// The place the page is read from.
    pub place: Place,
    /// The bytes of the input behind the image.
    pub rest: &'a [u8],
    /// The image has the checksum of another place than it is read from.
    pub moved: bool,
    /// The page is asked for under another number than it names.
    pub renamed: bool,
}

impl<'a> Page<'a> {
    pub fn split(input: &Input<'a>) -> Self {
        let (front, rest) = input.bytes.split_at(input.bytes.len().min(PAGE_SIZE));
        let mut image = [0; PAGE_SIZE];
        image[..front.len()].copy_from_slice(front);
        if !input.keeps_checksums() {
            seal(&mut image, home());
        }
        Page {
            image,
            place: if input.bit(1) { elsewhere() } else { home() },
            rest,
            moved: input.bit(1) && !input.keeps_checksums(),
            renamed: input.bit(2),
        }
    }

    /// The number to ask for a page that names itself in the four bytes at
    /// `at`: that number, or the one behind it.
    pub fn asked(&self, at: usize) -> u32 {
        let named = u32::from_le_bytes(self.image[at..at + 4].try_into().expect("four bytes"));
        named.wrapping_add(u32::from(self.renamed))
    }

    /// Holds an open of the page to what the control byte did to it, and
    /// gives back what opened.
    pub fn opened<T>(&self, opened: Result<T, Error>) -> Option<T> {
        if self.moved {
            assert!(matches!(opened, Err(Error::Checksum { .. })));
        }
        let page = ok(opened)?;
        assert!(!self.renamed, "a page opened under another number");
        Some(page)
    }

    /// The `index`-th run of `len` bytes behind the image, filled with
    /// zeros where the input ends.
    pub fn bytes<const N: usize>(&self, index: usize) -> [u8; N] {
        let mut out = [0; N];
        if let Some(found) = self.rest.chunks(N).nth(index) {
            out[..found.len()].copy_from_slice(found);
        }
        out
    }
}

/// A slice of another length than a page is no page of any kind.
pub fn refuse_other_lengths(bytes: &[u8]) {
    if bytes.len() == PAGE_SIZE {
        return;
    }
    let (number, place) = (PageNumber::MIN, home());
    let len = bytes.len();
    assert_eq!(
        SpinePage::open(bytes, number, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        ValuePage::open(bytes, number, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        LongPage::open(bytes, number, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        TablePage::open(bytes, 0, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        FlatLeaf::open(bytes, number, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        FlatBranch::open(bytes, number, place).err(),
        Some(Error::PageLength { len })
    );
    assert_eq!(
        FreeMapPage::open(bytes, 1, 1, place).err(),
        Some(Error::PageLength { len })
    );
}

/// Asks a record for each of its fields. Where the whole record reads,
/// each field is the field of the whole, and the two ways to the length of
/// Merk's record agree wherever the record lies.
fn touch_record(record: &SpineRecord<'_>) {
    let (identity, key) = (record.identity(), record.key());
    let (left, right) = (record.left(), record.right());
    let (left_child, right_child) = (record.left_child(), record.right_child());
    let (feature, value_hash) = (record.feature(), record.value_hash());
    let (hosting, value) = (record.hosting(), record.value());
    let (lengths, len) = (record.lengths(), record.merk_record_len_by_arithmetic());
    assert_eq!(lengths.map(|lengths| lengths.merk_record_len()), len);
    let stored = record.merk_record_len();
    let places = record.places();
    assert!(!format!("{record:?}").is_empty());
    let Some(node) = ok(record.node()) else {
        for error in [identity.err(), key.err(), feature.err(), len.err()] {
            error.iter().for_each(show);
        }
        return;
    };
    assert_eq!(identity, Ok(node.identity));
    assert_eq!(key, Ok(node.key));
    assert_eq!(left, Ok(node.left));
    assert_eq!(right, Ok(node.right));
    assert_eq!(left_child, Ok(node.left.map(|link| link.child)));
    assert_eq!(right_child, Ok(node.right.map(|link| link.child)));
    assert_eq!(feature, Ok(node.feature));
    assert_eq!(value_hash, Ok(node.value_hash));
    assert_eq!(hosting, Ok(node.hosting));
    assert_eq!(value, Ok(node.value));
    // The places that the record names, read in one pass, are those of
    // the whole, unless the record names its own slot.
    if let Some(places) = ok(places) {
        let mut named = [None; 6];
        named[0] = node.left.map(|link| link.child);
        named[1] = node.right.map(|link| link.child);
        if let Hosting::Merks(merks) = node.hosting {
            for (name, merk) in named[2..].iter_mut().zip(merks.iter()) {
                *name = merk.root;
            }
        }
        assert_eq!(places, named);
    }
    let links: usize = [node.left, node.right]
        .iter()
        .flatten()
        .map(|link| 35 + usize::from(link.key_len) + link.aggregate.len())
        .sum();
    let merk = 2 + links + node.feature.len() + 64 + node.value.len();
    assert_eq!(len, Ok(merk as u64));
    // A record that reads whole stores the length its lengths give.
    assert_eq!(stored, len);
}

/// Reads all of a spine page that opened: every record, a search from
/// every slot, the whole check, and for a page that passes it the same
/// image out of a builder.
pub fn touch_spine(page: &SpinePage<'_>, input: &Page<'_>) {
    let again = SpinePage::from_opened(&input.image).expect("an image that opened");
    assert_eq!(again.number(), page.number());
    assert_eq!(again.slots(), page.slots());
    let key = &input.rest[..input.rest.len().min(8)];
    for index in 0..Slot::PER_PAGE {
        let slot = Slot::new(index).expect("a slot");
        if let Some(record) = ok(page.record(slot)).flatten() {
            touch_record(&record);
        }
        ok(page.node(slot));
        let mut shown = 0;
        let found = page.find_with(slot, key, |record| {
            shown += 1;
            record.key().map(|_| ())
        });
        assert!(shown <= page.slots() + 1);
        assert_eq!(found, page.find(slot, key));
        ok(found);
    }
    // Each record by its bytes into a builder: copied, and patched with
    // the places it names. Whatever the record is, the builder refuses
    // it or holds its bytes as they were.
    let held: Vec<Slot> = (0..Slot::PER_PAGE)
        .filter_map(Slot::new)
        .filter(|&slot| matches!(page.record(slot), Ok(Some(_))))
        .collect();
    // A builder that took one record holds its bytes and its slots, and
    // is finished to the image, in which the record lies as it was, or
    // refused for a slot that the record names and that holds none.
    let same_bytes = |builder: SpineBuilder, slot: Slot, record: &SpineRecord<'_>| {
        assert_eq!(
            builder.used(),
            record.bytes().len() + 2 * (slot.index() + 1)
        );
        match builder.finish(input.place) {
            Ok(image) => {
                let made = SpinePage::from_opened(&image).expect("a page that a builder finished");
                let copy = made.record(slot).expect("its slot").expect("its record");
                assert_eq!(copy.bytes(), record.bytes());
            }
            Err(error) => assert_eq!(error, Error::Page(Fault::NoRecord)),
        }
    };
    for &slot in &held {
        let record = page.record(slot).expect("it read").expect("a record");
        let mut copied = SpineBuilder::new(page.number());
        if ok(copied.push_records(page, slot, slot)).is_some() {
            same_bytes(copied, slot, &record);
        }
        if let Some(places) = ok(record.places()) {
            let mut patched = SpineBuilder::new(page.number());
            let patch = Patch {
                places,
                ..Patch::default()
            };
            if ok(patched.push_patched(slot, &record, &patch)).is_some() {
                same_bytes(patched, slot, &record);
            }
        }
    }
    let ends = held.first().copied().zip(held.last().copied());
    if let Some((first, last)) = ends {
        let mut run = SpineBuilder::new(page.number());
        if ok(run.push_records(page, first, last)).is_some() {
            if let Err(error) = run.finish(input.place) {
                assert_eq!(error, Error::Page(Fault::NoRecord));
            }
        }
    }
    if ok(page.check()).is_none() {
        return;
    }
    let mut builder = SpineBuilder::new(page.number());
    for entry in page.nodes() {
        let (slot, node) = entry.expect("the check passed");
        builder.push(slot, &node).expect("it fitted before");
    }
    assert_eq!(builder.finish(input.place), Ok(input.image));
    // A page that passed the check gives the same image by the bytes of
    // its records: in one run, and each record patched with the places it
    // names.
    let (first, last) = ends.expect("a page that passed the check holds a record");
    let mut run = SpineBuilder::new(page.number());
    (run.push_records(page, first, last)).expect("the records of a page that passed the check");
    assert_eq!(run.finish(input.place), Ok(input.image));
    let mut patched = SpineBuilder::new(page.number());
    for &slot in &held {
        let record = page.record(slot).expect("it read").expect("a record");
        let patch = Patch {
            places: record.places().expect("the check passed"),
            ..Patch::default()
        };
        (patched.push_patched(slot, &record, &patch)).expect("it fitted before");
    }
    assert_eq!(patched.finish(input.place), Ok(input.image));
}

/// Reads all of a value page that opened: every entry, a search by an
/// identity, the whole check, and for a page that passes it the same image
/// out of a builder.
pub fn touch_value(page: &ValuePage<'_>, input: &Page<'_>) {
    let again = ValuePage::from_opened(&input.image).expect("an image that opened");
    assert_eq!(again.number(), page.number());
    assert_eq!(
        (again.is_own(), again.next(), again.before()),
        (page.is_own(), page.next(), page.before())
    );
    assert!(!page.is_before(page.number()));
    for position in 0..=page.count() {
        // An entry that reads states a length of Merk's record that a
        // record of its value can have.
        if let Some(entry) = ok(page.entry(position)).flatten() {
            assert!(entry.merk_len.fits_value(entry.value.len()));
        }
    }
    let wanted = Identity::decode(input.bytes(0)).unwrap_or(Identity::MIN);
    for identity in [wanted, Identity::MIN, Identity::MAX] {
        if let Some((position, entry)) = ok(page.find(identity)).flatten() {
            assert_eq!(entry.identity, identity);
            assert_eq!(page.entry(position), Ok(Some(entry)));
        }
    }
    if ok(page.check()).is_none() {
        return;
    }
    let mut builder = match page.is_own() {
        true => ValueBuilder::own(page.number(), page.next(), page.before())
            .expect("checked when the page was taken"),
        false => ValueBuilder::shared(page.number()),
    };
    for entry in page.entries() {
        builder
            .push(&entry.expect("the check passed"))
            .expect("it fitted before");
    }
    assert_eq!(builder.finish(input.place), Ok(input.image));
}

/// Reads all of a page of a long value that opened, and for one that passes
/// its check makes the same image again.
pub fn touch_long(page: &LongPage<'_>, number: PageNumber, input: &Page<'_>) {
    let again = LongPage::from_opened(&input.image).expect("an image that opened");
    assert_eq!(again.bytes(), page.bytes());
    if ok(page.check()).is_some() {
        assert_eq!(
            long_page(number, page.bytes(), input.place),
            Ok(input.image)
        );
    }
}

/// Reads all of an index page of a long value that opened, and for one
/// that passes its check makes the same image again.
pub fn touch_long_index(page: &LongIndexPage<'_>, number: PageNumber, input: &Page<'_>) {
    let again = LongIndexPage::from_opened(&input.image).expect("an image that opened");
    assert_eq!(again.level(), page.level());
    let list = page.pages();
    assert_eq!(list.is_empty(), list.iter().next().is_none());
    assert_eq!(list.as_bytes().len(), 4 * list.len());
    for position in 0..=list.len() {
        let _ = list.get(position);
    }
    assert!(!format!("{list:?}").is_empty());
    if ok(page.check()).is_some() {
        let numbers: Vec<PageNumber> = (list.iter())
            .map(|number| number.expect("the check passed"))
            .collect();
        assert_eq!(
            long_index_page(number, page.level(), &numbers, input.place),
            Ok(input.image)
        );
    }
}

/// Reads all of a table page that opened, and for one that passes its
/// check makes the same image again.
pub fn touch_table(page: &TablePage<'_>, input: &Page<'_>) {
    let again = TablePage::from_opened(&input.image).expect("an image that opened");
    assert_eq!((again.index(), again.count()), (page.index(), page.count()));
    for position in 0..=page.count() {
        ok(page.place(position));
    }
    if ok(page.check()).is_some() {
        let places: Vec<Option<Place>> = (0..page.count())
            .map(|position| page.place(position).expect("the check passed"))
            .collect();
        assert_eq!(
            table_page(page.index(), &places, input.place),
            Ok(input.image)
        );
    }
}

/// Reads all of a directory page of the table that opened, and for one
/// that passes its check makes the same image again.
pub fn touch_table_directory(page: &TableDirectoryPage<'_>, input: &Page<'_>) {
    let again = TableDirectoryPage::from_opened(&input.image).expect("an image that opened");
    assert_eq!((again.index(), again.count()), (page.index(), page.count()));
    for position in 0..=page.count() {
        ok(page.place(position));
    }
    if ok(page.check()).is_some() {
        let places: Vec<Option<Place>> = (0..page.count())
            .map(|position| page.place(position).expect("the check passed"))
            .collect();
        assert_eq!(
            table_directory_page(page.index(), &places, input.place),
            Ok(input.image)
        );
    }
}

/// The target `v2_spine`.
pub fn spine(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    refuse_other_lengths(input.bytes);
    let page = Page::split(&input);
    let Some(number) = PageNumber::new(page.asked(2)) else {
        return;
    };
    if let Some(spine) = page.opened(SpinePage::open(&page.image, number, page.place)) {
        touch_spine(&spine, &page);
    }
}

/// The target `v2_value`.
pub fn value(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    refuse_other_lengths(input.bytes);
    let page = Page::split(&input);
    let Some(number) = PageNumber::new(page.asked(2)) else {
        return;
    };
    if let Some(value) = page.opened(ValuePage::open(&page.image, number, page.place)) {
        touch_value(&value, &page);
    }
}

/// The target `v2_long`.
pub fn long(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    refuse_other_lengths(input.bytes);
    let page = Page::split(&input);
    // A list of page numbers as an entry of a value page holds it.
    if let Some(list) = PageList::new(page.rest) {
        assert_eq!(list.as_bytes(), page.rest);
        let read = list.iter().filter(|number| number.is_ok()).count();
        assert!(read <= list.len());
        for position in 0..=list.len() {
            let _ = list.get(position);
        }
    }
    let [a, b, c, d, tail_low, tail_high, level, _] = page.bytes(0);
    let len = u32::from_le_bytes([a, b, c, d]);
    let tail = usize::from(u16::from_le_bytes([tail_low, tail_high]));
    if let Some(shape) = LongShape::of(len, tail, level) {
        assert!(shape.pages >= 1 && shape.last >= 1);
        assert!(shape.listed(level) >= 1);
    }
    if let Some(number) = PageNumber::new(page.asked(3))
        && let Some(long) = page.opened(LongPage::open(&page.image, number, page.place))
    {
        touch_long(&long, number, &page);
    }
    if let Some(number) = PageNumber::new(page.asked(4))
        && let Some(index) = page.opened(LongIndexPage::open(&page.image, number, page.place))
    {
        touch_long_index(&index, number, &page);
    }
}

/// The target `v2_table`.
pub fn table(data: &[u8]) {
    let Some(input) = Input::split(data) else {
        return;
    };
    refuse_other_lengths(input.bytes);
    let page = Page::split(&input);
    // What says of which kind an image is agrees with the kind's own code.
    if let Some(kind) = ok(kind_at(&page.image, page.place)) {
        assert_eq!(kind.code(), page.image[0]);
        assert_eq!(PageKind::from_code(kind.code()), Ok(kind));
    }
    // Each number reads back to the bytes it was read from.
    let five: [u8; 5] = page.bytes(0);
    let four = [five[0], five[1], five[2], five[3]];
    if let Some(number) = PageNumber::decode(four) {
        assert_eq!(number.encode(), four);
        let position = TablePosition::of(number);
        assert!(position.in_table < TABLE_ENTRIES);
        assert_eq!(
            TablePosition::number(position.table_page, position.in_table),
            Some(number)
        );
    }
    if let Ok(Some(place)) = Place::decode(four) {
        assert_eq!(place.encode(), four);
        assert_eq!(Place::new(place.file(), place.index()), Some(place));
    }
    if let Some(place) = NodePlace::decode(five) {
        assert_eq!(place.encode(), five);
    }
    if let Some(identity) = Identity::decode(five) {
        assert_eq!(identity.encode(), five);
    }
    if let Some(generation) = Generation::decode(five) {
        assert_eq!(generation.encode(), five);
    }
    if let Some(slot) = Slot::decode(five[0]) {
        assert_eq!(slot.encode(), five[0]);
    }
    let eight: [u8; 8] = page.bytes(0);
    assert_eq!(Epoch::decode(eight).encode(), eight);
    let index = page.asked(4);
    if let Some(table) = page.opened(TablePage::open(&page.image, index, page.place)) {
        touch_table(&table, &page);
    }
    if let Some(directory) = page.opened(TableDirectoryPage::open(&page.image, index, page.place)) {
        touch_table_directory(&directory, &page);
    }
    // A page of the free map names its file in its second byte and the
    // index it begins at where a table page names its own.
    let map = FreeMapPage::open(&page.image, page.image[1], index, page.place);
    if let Some(map) = page.opened(map) {
        touch_free_map(&map, &page);
    }
}

#[cfg(test)]
#[path = "../../tests/v2_pages/mod.rs"]
pub(crate) mod v2_pages;

#[cfg(test)]
mod tests {
    use super::{long, spine, table, v2_pages, value};
    use crate::v2_files::flat;

    /// A generator of its own: the run is the same every time.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    /// Without a fuzzer: every target takes each page of each kind as a
    /// seed, and a few thousand inputs made of it by changing bytes,
    /// cutting it and giving it every control byte, and panics on none.
    #[test]
    fn every_target_takes_the_pages_and_what_is_made_of_them() {
        let targets: [fn(&[u8]); 5] = [spine, value, long, table, flat];
        let mut rng = Rng(0xF022);
        for (_, _, image) in v2_pages::pages() {
            for control in 0..=u8::MAX {
                let mut input = vec![control];
                input.extend_from_slice(&image);
                input.extend_from_slice(b"f\x00\x00\x00\x00\x00\x00\x00");
                targets.iter().for_each(|target| target(&input));
            }
            for _ in 0..3000 {
                let mut input = vec![(rng.next() as u8) & 0b1111_1000];
                input.extend_from_slice(&image);
                for _ in 0..rng.below(12) {
                    input.push(rng.next() as u8);
                }
                for _ in 0..1 + rng.below(4) {
                    // Most changes go where the page has something.
                    let at = match rng.below(4) {
                        0 => 1 + rng.below(image.len()),
                        1 => 1 + rng.below(64),
                        _ => {
                            let used: Vec<usize> =
                                (0..image.len()).filter(|&at| image[at] != 0).collect();
                            1 + used[rng.below(used.len())]
                        }
                    };
                    input[at] ^= 1 << rng.below(8);
                }
                if rng.below(50) == 0 {
                    input.truncate(1 + rng.below(input.len()));
                }
                targets.iter().for_each(|target| target(&input));
            }
        }
    }
}
