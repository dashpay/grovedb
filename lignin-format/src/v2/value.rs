//! The value page: values that are longer than a record holds, each with
//! the identity of its node, the length of Merk's record of the node and
//! its key, found by the identity.
//!
//! See `docs/lignindb/v2-value-page.md`.

use super::{
    error::{Error, Fault},
    ids::{Identity, PageNumber, Place},
    long::{LongShape, PageList, INDEX_ENTRIES, LONG_ROOM, MAX_LEVEL},
    page::{
        expect_number, expect_zeros, seal, u16_at, u32_at, verified, Fields, Image, PageKind,
        BODY_END, PAGE_SIZE,
    },
    spine::{MerkLen, INLINE_VALUE_MAX},
};

/// The bytes of a value page of a Merk's own before its directory: kind,
/// count, number, the next page, the page before.
const OWN_HEADER: usize = 14;
/// The bytes of a shared value page before its directory: kind, count,
/// number.
const SHARED_HEADER: usize = 6;
/// The bytes of one directory entry.
const DIRECTORY_ENTRY: usize = 2;

const OFFSET_BITS: u16 = 0x0FFF;
const FORM_SHIFT: u16 = 12;
const FORM_BITS: u16 = 0b11;
const RESERVED_BITS: u16 = 0xC000;

/// The bytes entries and their directory can take in a value page of a
/// Merk's own.
pub const OWN_ROOM: usize = BODY_END - OWN_HEADER;
/// The bytes entries and their directory can take in a shared value page.
pub const SHARED_ROOM: usize = BODY_END - SHARED_HEADER;
/// The longest entry: one that alone fills a value page of a Merk's own.
/// A value whose entry would be longer is a long value.
pub const MAX_ENTRY: usize = OWN_ROOM - DIRECTORY_ENTRY;

/// The bytes of an entry before its key: the identity, the length of
/// Merk's record and the key length.
pub const ENTRY_HEAD: usize = Identity::ENCODED_LEN + MerkLen::ENCODED_LEN + 1;
/// Where the length of Merk's record stands in an entry: behind the
/// identity.
const MERK_LEN_AT: usize = Identity::ENCODED_LEN;
/// Where the key length stands in an entry: the last byte before the key.
const KEY_LEN_AT: usize = ENTRY_HEAD - 1;
/// The bytes of a long value's entry between its key and its list: the
/// value's length and the count of the list.
const LONG_HEAD: usize = 4 + 2;

/// A value in a value page or in a leaf of the flat tree, or what of it
/// lies there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryValue<'a> {
    /// The whole value.
    Whole(&'a [u8]),
    /// A value that is longer than a page: its last bytes, and the numbers
    /// of the pages that hold the bytes before them.
    Long {
        /// The length of the whole value.
        len: u32,
        /// What the list names: the long pages themselves (0), or index
        /// pages of level 1 or 2.
        level: u8,
        /// The page numbers, in the order of the value's bytes.
        list: PageList<'a>,
        /// The value's last bytes.
        tail: &'a [u8],
    },
}

impl EntryValue<'_> {
    /// The length of the whole value.
    pub const fn len(&self) -> usize {
        match self {
            Self::Whole(value) => value.len(),
            Self::Long { len, .. } => *len as usize,
        }
    }

    /// Whether the value has no byte, which no value of a value page has.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One entry of a value page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueEntry<'a> {
    /// The identity of the value's node.
    pub identity: Identity,
    /// The length of Merk's record of the node, as the node's record
    /// states it. A range's row is charged by it, with no record read.
    pub merk_len: MerkLen,
    /// The node's key.
    pub key: &'a [u8],
    /// The value.
    pub value: EntryValue<'a>,
}

/// Whether a value of `len` bytes under a key of `key_len` bytes lies whole
/// in a value page. A longer one is a long value.
pub const fn is_whole(key_len: usize, len: usize) -> bool {
    ENTRY_HEAD + key_len + len <= MAX_ENTRY
}

/// The level of the list in the entry of a long value of `len` bytes under
/// a key of `key_len` bytes: 0 where the numbers of all its long pages fit
/// one entry, else the lowest level of index pages whose numbers do.
pub const fn list_level(key_len: usize, len: u32) -> u8 {
    let room = (MAX_ENTRY - ENTRY_HEAD - key_len - LONG_HEAD) / PageNumber::ENCODED_LEN;
    let pages = (len as usize).div_ceil(LONG_ROOM);
    if pages <= room {
        0
    } else if pages.div_ceil(INDEX_ENTRIES) <= room {
        1
    } else {
        MAX_LEVEL
    }
}

impl<'a> ValueEntry<'a> {
    fn form(&self) -> u16 {
        match self.value {
            EntryValue::Whole(_) => 0,
            EntryValue::Long { level, .. } => 1 + u16::from(level),
        }
    }

    /// The bytes the entry takes without its directory entry, or what
    /// keeps it from being an entry.
    pub fn encoded_len(&self) -> Result<usize, Fault> {
        if self.key.len() > usize::from(u8::MAX) {
            return Err(Fault::KeyLength);
        }
        let head = ENTRY_HEAD + self.key.len();
        let len = match self.value {
            EntryValue::Whole(value) => {
                if value.len() <= INLINE_VALUE_MAX || !is_whole(self.key.len(), value.len()) {
                    return Err(Fault::ValueLength);
                }
                head + value.len()
            }
            EntryValue::Long {
                len,
                level,
                list,
                tail,
            } => {
                if is_whole(self.key.len(), len as usize) {
                    return Err(Fault::ValueLength);
                }
                let shape = LongShape::of(len, tail.len(), level).ok_or(Fault::LongList)?;
                if level != list_level(self.key.len(), len)
                    || list.len() != shape.listed(level) as usize
                {
                    return Err(Fault::LongList);
                }
                list.check()?;
                head + LONG_HEAD + list.as_bytes().len() + tail.len()
            }
        };
        // Merk's record holds the value: no record of the value is as
        // short as a length below it says.
        if !self.merk_len.fits_value(self.value.len()) {
            return Err(Fault::MerkLength);
        }
        Ok(len)
    }

    /// Writes the entry into `out`, which is [`Self::encoded_len`] long.
    fn write(&self, out: &mut [u8]) {
        out[..MERK_LEN_AT].copy_from_slice(&self.identity.encode());
        out[MERK_LEN_AT..KEY_LEN_AT].copy_from_slice(&self.merk_len.encode());
        out[KEY_LEN_AT] = self.key.len() as u8;
        let mut at = ENTRY_HEAD + self.key.len();
        out[ENTRY_HEAD..at].copy_from_slice(self.key);
        match self.value {
            EntryValue::Whole(value) => out[at..].copy_from_slice(value),
            EntryValue::Long {
                len, list, tail, ..
            } => {
                out[at..at + 4].copy_from_slice(&len.to_le_bytes());
                out[at + 4..at + 6].copy_from_slice(&(list.len() as u16).to_le_bytes());
                at += LONG_HEAD;
                out[at..at + list.as_bytes().len()].copy_from_slice(list.as_bytes());
                out[at + list.as_bytes().len()..].copy_from_slice(tail);
            }
        }
    }

    /// Reads the entry of the form `form` whose bytes are `body`. What
    /// does not write back to these bytes is not an entry.
    #[inline]
    fn read(body: &'a [u8], form: u16) -> Result<Self, Fault> {
        let (head, rest) = (body.split_first_chunk::<ENTRY_HEAD>()).ok_or(Fault::Cut)?;
        let [a, b, c, d, e, low, high, key_len] = *head;
        let identity = Identity::decode([a, b, c, d, e]).ok_or(Fault::NoIdentity)?;
        let merk_len = MerkLen::decode([low, high]);
        let (key, rest) = (rest.split_at_checked(usize::from(key_len))).ok_or(Fault::Cut)?;
        if form != 0 {
            return Self::read_long(identity, merk_len, key, rest, form);
        }
        if rest.len() <= INLINE_VALUE_MAX || !is_whole(key.len(), rest.len()) {
            return Err(Fault::ValueLength);
        }
        if !merk_len.fits_value(rest.len()) {
            return Err(Fault::MerkLength);
        }
        Ok(Self {
            identity,
            merk_len,
            key,
            value: EntryValue::Whole(rest),
        })
    }

    /// Reads the entry of a long value behind its key.
    fn read_long(
        identity: Identity,
        merk_len: MerkLen,
        key: &'a [u8],
        rest: &'a [u8],
        form: u16,
    ) -> Result<Self, Fault> {
        let mut fields = Fields::new(rest);
        let len = fields.u32()?;
        let [low, high] = *fields.array()?;
        let count = usize::from(u16::from_le_bytes([low, high]));
        let list = PageList::new(fields.take(count * PageNumber::ENCODED_LEN)?)
            .expect("whole numbers were taken");
        let entry = Self {
            identity,
            merk_len,
            key,
            value: EntryValue::Long {
                len,
                level: (form - 1) as u8,
                list,
                tail: fields.rest(),
            },
        };
        entry.encoded_len()?;
        Ok(entry)
    }
}

/// A value page that was checked against its place and its number, read in
/// the bytes it was given.
#[derive(Debug, Clone, Copy)]
pub struct ValuePage<'a> {
    image: &'a Image,
    header: usize,
}

impl<'a> ValuePage<'a> {
    /// Takes `bytes` as the value page with the number `number` that was
    /// read from `place`: a page of a Merk's own, or a shared one.
    ///
    /// Checks the length, the checksum with the place, the kind and the
    /// number. An entry is checked when it is read.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(page.number().get(), number.get())?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again.
    ///
    /// Checks the kind, that the page has an entry and a number, and that
    /// it names itself neither as its next page nor as the one before.
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        let header = match PageKind::from_code(image[0])? {
            PageKind::ValueOwn => OWN_HEADER,
            PageKind::ValueShared => SHARED_HEADER,
            found => {
                return Err(Error::WrongPageKind {
                    found,
                    expected: PageKind::ValueOwn,
                })
            }
        };
        if image[1] == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        let Some(number) = PageNumber::new(u32_at(image, 2)) else {
            return Err(Error::Page(Fault::NoPage));
        };
        let page = Self { image, header };
        if [page.next(), page.before()].contains(&Some(number)) {
            return Err(Error::Page(Fault::SelfLink));
        }
        Ok(page)
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        PageNumber::new(u32_at(self.image, 2)).expect("checked when the page was taken")
    }

    /// Whether the page holds the values of one Merk, in key order, and no
    /// other. A shared page holds those of several small Merks.
    pub fn is_own(&self) -> bool {
        self.header == OWN_HEADER
    }

    /// The number of the Merk's next value page in key order, or `None`
    /// for its last page and for a shared page.
    ///
    /// It is always true: a page that leaves its Merk's pages has the page
    /// before it written again.
    pub fn next(&self) -> Option<PageNumber> {
        match self.is_own() {
            true => PageNumber::new(u32_at(self.image, 6)),
            false => None,
        }
    }

    /// A hint at the number of the Merk's value page before this one, or
    /// `None`.
    ///
    /// It is true only if the page it names is a page of a Merk's own
    /// whose next page is this one ([`Self::is_before`]). No page is
    /// written again for this number alone.
    pub fn before(&self) -> Option<PageNumber> {
        match self.is_own() {
            true => PageNumber::new(u32_at(self.image, 10)),
            false => None,
        }
    }

    /// Whether this page is the one before `later` among its Merk's pages:
    /// a page of a Merk's own whose next page is `later`. It is what a
    /// reader asks of the page that `later` names as the one before it.
    pub fn is_before(&self, later: PageNumber) -> bool {
        self.next() == Some(later)
    }

    /// How many entries the page has.
    pub fn count(&self) -> usize {
        usize::from(self.image[1])
    }

    fn directory_end(&self) -> usize {
        self.header + DIRECTORY_ENTRY * self.count()
    }

    fn directory(&self, position: usize) -> u16 {
        u16_at(self.image, self.header + DIRECTORY_ENTRY * position)
    }

    /// Where the entry at `position` begins, and its form.
    fn start(&self, position: usize) -> Result<(usize, u16), Error> {
        let fail = |fault| Error::Record {
            at: position as u8,
            fault,
        };
        let field = self.directory(position);
        if field & RESERVED_BITS != 0 {
            return Err(fail(Fault::Reserved));
        }
        let start = usize::from(field & OFFSET_BITS);
        // The entry before it in the directory lies behind it in the page;
        // the first ends where the checksum begins.
        let end = match position {
            0 => BODY_END,
            _ => usize::from(self.directory(position - 1) & OFFSET_BITS),
        };
        if start < self.directory_end() || start >= end || end > BODY_END {
            return Err(fail(Fault::Offset));
        }
        Ok((start, (field >> FORM_SHIFT) & FORM_BITS))
    }

    fn end(&self, position: usize) -> usize {
        match position {
            0 => BODY_END,
            _ => usize::from(self.directory(position - 1) & OFFSET_BITS),
        }
    }

    /// The entry at `position` of the page, counted from 0 in the order of
    /// the page, or `None` past the last.
    pub fn entry(&self, position: usize) -> Result<Option<ValueEntry<'a>>, Error> {
        if position >= self.count() {
            return Ok(None);
        }
        let (start, form) = self.start(position)?;
        ValueEntry::read(&self.image[start..self.end(position)], form)
            .map(Some)
            .map_err(|fault| Error::Record {
                at: position as u8,
                fault,
            })
    }

    /// The entry of the node `identity` with its position, or `None` where
    /// the page has none.
    ///
    /// Of each entry it passes it reads where the entry lies and its
    /// identity, and it reads the whole of the one entry it answers with.
    #[inline]
    pub fn find(&self, identity: Identity) -> Result<Option<(usize, ValueEntry<'a>)>, Error> {
        const IDENTITY: u64 = (1 << (8 * Identity::ENCODED_LEN)) - 1;
        let (wanted, low) = (identity.get(), self.directory_end());
        let (directory, _) = self.image[self.header..low].as_chunks::<DIRECTORY_ENTRY>();
        let mut end = BODY_END;
        for (position, field) in directory.iter().enumerate() {
            let field = u16::from_le_bytes(*field);
            let start = usize::from(field & OFFSET_BITS);
            if field & RESERVED_BITS != 0 || start < low || start + ENTRY_HEAD > end {
                return Err(self.no_entry(position));
            }
            // An entry is at least an identity, the length of Merk's record
            // and the length of a key: eight bytes from its start lie in
            // the page, and the first five are its identity.
            let Some(front) = self.image[start..].first_chunk() else {
                return Err(self.no_entry(position));
            };
            if u64::from_le_bytes(*front) & IDENTITY == wanted {
                // Where the entry lies was checked as `Self::entry` does.
                let form = (field >> FORM_SHIFT) & FORM_BITS;
                return match ValueEntry::read(&self.image[start..end], form) {
                    Ok(entry) => Ok(Some((position, entry))),
                    Err(_) => Err(self.no_entry(position)),
                };
            }
            end = start;
        }
        Ok(None)
    }

    /// Why the entry at `position` is no entry.
    #[cold]
    fn no_entry(&self, position: usize) -> Error {
        match self.entry(position) {
            Err(error) => error,
            Ok(_) => Error::Record {
                at: position as u8,
                fault: Fault::Cut,
            },
        }
    }

    /// The entries in the order of the page: for a page of a Merk's own
    /// the order of the keys.
    pub fn entries(&self) -> impl Iterator<Item = Result<ValueEntry<'a>, Error>> + '_ {
        (0..self.count()).filter_map(|position| self.entry(position).transpose())
    }

    /// Checks all of the page: that it is in the one form its entries
    /// have.
    ///
    /// Every entry is whole and lies behind the one after it with nothing
    /// between them, every unused byte is zero, no two entries have one
    /// identity, and in a page of a Merk's own the keys ascend.
    pub fn check(&self) -> Result<(), Error> {
        let mut before: Option<ValueEntry<'a>> = None;
        for (position, entry) in self.entries().enumerate() {
            let entry = entry?;
            let fail = |fault| Error::Record {
                at: position as u8,
                fault,
            };
            if self.is_own() && before.is_some_and(|before| before.key >= entry.key) {
                return Err(fail(Fault::Order));
            }
            if (self.entries().take(position).flatten())
                .any(|other| other.identity == entry.identity)
            {
                return Err(fail(Fault::Duplicate));
            }
            before = Some(entry);
        }
        let (low, _) = self.start(self.count() - 1)?;
        expect_zeros(&self.image[self.directory_end()..low])
    }
}

/// Lays entries out in one value page and says when the page is full.
///
/// Entries are given in the order they will have in the page: in a page of
/// a Merk's own the order of their keys.
#[derive(Clone)]
pub struct ValueBuilder {
    image: Image,
    header: usize,
    count: usize,
    /// Where the lowest entry begins.
    low: usize,
}

impl ValueBuilder {
    /// A builder of the value page `number` of a Merk's own, with no
    /// entry. `next` is the Merk's next value page in key order and
    /// `before` a hint at the one before.
    pub fn own(
        number: PageNumber,
        next: Option<PageNumber>,
        before: Option<PageNumber>,
    ) -> Result<Self, Error> {
        if [next, before].contains(&Some(number)) {
            return Err(Error::Page(Fault::SelfLink));
        }
        let mut builder = Self::new(PageKind::ValueOwn, OWN_HEADER, number);
        builder.image[6..10].copy_from_slice(&PageNumber::encode_optional(next));
        builder.image[10..14].copy_from_slice(&PageNumber::encode_optional(before));
        Ok(builder)
    }

    /// A builder of the shared value page `number`, with no entry.
    pub fn shared(number: PageNumber) -> Self {
        Self::new(PageKind::ValueShared, SHARED_HEADER, number)
    }

    fn new(kind: PageKind, header: usize, number: PageNumber) -> Self {
        let mut image = [0; PAGE_SIZE];
        image[0] = kind.code();
        image[2..6].copy_from_slice(&number.encode());
        Self {
            image,
            header,
            count: 0,
            low: BODY_END,
        }
    }

    /// How many entries the page has so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// The bytes that entries and their directory have taken.
    pub fn used(&self) -> usize {
        DIRECTORY_ENTRY * self.count + (BODY_END - self.low)
    }

    /// The bytes the next entry may have.
    pub fn room(&self) -> usize {
        let directory_end = self.header + DIRECTORY_ENTRY * (self.count + 1);
        self.low.saturating_sub(directory_end)
    }

    /// The entries the page has so far.
    fn entries(&self) -> impl Iterator<Item = &[u8]> + '_ {
        (0..self.count).map(|position| {
            let field = u16_at(&self.image, self.header + DIRECTORY_ENTRY * position);
            &self.image[usize::from(field & OFFSET_BITS)..]
        })
    }

    /// Puts `entry` behind the entries given before.
    ///
    /// [`Error::PageFull`] says that the entry does not fit behind the
    /// ones the page holds; the builder is then as it was.
    pub fn push(&mut self, entry: &ValueEntry<'_>) -> Result<(), Error> {
        let at = self.count.min(usize::from(u8::MAX)) as u8;
        let fail = move |fault| Error::Record { at, fault };
        let len = entry.encoded_len().map_err(fail)?;
        let identity = entry.identity.encode();
        if self.entries().any(|other| other.starts_with(&identity)) {
            return Err(fail(Fault::Duplicate));
        }
        // In a page of a Merk's own the keys ascend.
        let last_key = (self.entries().last())
            .filter(|_| self.header == OWN_HEADER)
            .map(|last| &last[ENTRY_HEAD..ENTRY_HEAD + usize::from(last[KEY_LEN_AT])]);
        if last_key.is_some_and(|key| key >= entry.key) {
            return Err(fail(Fault::Order));
        }
        if len > self.room() || self.count == usize::from(u8::MAX) {
            return Err(Error::PageFull);
        }
        let start = self.low - len;
        entry.write(&mut self.image[start..self.low]);
        let field = start as u16 | (entry.form() << FORM_SHIFT);
        let at = self.header + DIRECTORY_ENTRY * self.count;
        self.image[at..at + DIRECTORY_ENTRY].copy_from_slice(&field.to_le_bytes());
        self.low = start;
        self.count += 1;
        Ok(())
    }

    /// The image of the page as it will lie at `place`. A page with no
    /// entry is refused.
    pub fn finish(mut self, place: Place) -> Result<Image, Error> {
        if self.count == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        self.image[1] = self.count as u8;
        seal(&mut self.image, place);
        Ok(self.image)
    }
}

#[cfg(test)]
mod tests;
