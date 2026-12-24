//! The flat page: one node of the B+tree that holds the flat records, in
//! the order of their keys.
//!
//! See `docs/lignindb/v2-flat-page.md`.
//!
//! A *leaf* holds keys in ascending order, each with its value. A *branch*
//! holds separators in ascending order between the numbers of its
//! children. Every key of a page begins with the page's *prefix*, which
//! the page holds once; an entry holds the rest of its key, the *suffix*.
//!
//! ```text
//! leaf                                   branch
//!  0  kind: 21                            0  kind: 22
//!  1  zero                                1  level: 1 to 255
//!  2  count of entries (2)                2  count of separators (2)
//!  4  the page's number (4)               4  the page's number (4)
//!  8  length of the prefix (2)            8  length of the prefix (2)
//! 10  the prefix                         10  the first child's number (4)
//!     the directory, 2 bytes an entry    14  the prefix
//!     zeros                                  the directory, zeros
//!     the entries, the last one first        the entries, the last first
//! ```
//!
//! A directory field holds where its entry begins in bits 0 to 11 and, in
//! a leaf, the form of the entry's value in bits 12 and 13: 0 for a value
//! that is whole in its entry, 1 to 3 for a value that is longer than a
//! leaf holds, by the level of its list plus one. The first entry ends
//! where the checksum begins, and each other one where the entry before
//! it begins.
//!
//! ```text
//! entry of a leaf       length of the suffix (2), the suffix, the value
//! a value that is long  the value's length (4), the count of its list (2),
//!                       the list's page numbers (4 each), the tail
//! entry of a branch     the suffix of the separator, the child's number (4)
//! ```

use std::cmp::Ordering;

use super::{
    error::{Error, Fault},
    ids::{Generation, PageNumber, Place},
    long::{LongShape, PageList, INDEX_ENTRIES, LONG_ROOM, MAX_LEVEL},
    page::{
        expect_number, expect_zeros, seal, u16_at, u32_at, verified, Fields, Image, PageKind,
        BODY_END, PAGE_SIZE,
    },
    value::EntryValue,
};

/// The bytes of a leaf before its prefix: kind, a zero, count, number,
/// the length of the prefix.
const LEAF_HEADER: usize = 10;
/// The bytes of a branch before its prefix: those of a leaf, the level in
/// the place of the zero, and the first child's number.
const BRANCH_HEADER: usize = LEAF_HEADER + PageNumber::ENCODED_LEN;
/// The bytes of one directory entry.
const DIRECTORY_ENTRY: usize = 2;

const OFFSET_BITS: u16 = 0x0FFF;
const FORM_SHIFT: u16 = 12;
const FORM_BITS: u16 = 0b11;
const RESERVED_BITS: u16 = 0xC000;

/// The bytes of a leaf's entry before its suffix: the suffix's length.
const SUFFIX_LEN: usize = 2;
/// The bytes of a long value's entry between its suffix and its list: the
/// value's length and the count of the list.
const LONG_HEAD: usize = 4 + 2;
/// The bytes of a branch's entry behind its suffix: the child's number.
const CHILD: usize = PageNumber::ENCODED_LEN;

/// The bytes that the prefix, the directory and the entries of a leaf can
/// take.
pub const LEAF_ROOM: usize = BODY_END - LEAF_HEADER;
/// The bytes that the prefix, the directory and the entries of a branch
/// can take.
pub const BRANCH_ROOM: usize = BODY_END - BRANCH_HEADER;

/// The longest key of the flat tree, with all that names its record: two
/// such keys, as separators with their children, fit one branch, so that
/// a branch can always be split.
pub const MAX_KEY: usize = BRANCH_ROOM / 2 - DIRECTORY_ENTRY - CHILD;

/// The longest entry of a leaf, counted with its whole key: one that alone
/// fills a leaf with no prefix. A value whose entry would be longer is a
/// long value.
pub const MAX_ENTRY: usize = LEAF_ROOM - DIRECTORY_ENTRY;

/// The bytes of a flat record's key before the record's own key: the
/// column, the prefix of its namespace and the namespace's generation.
pub const NAME_HEAD: usize = 1 + 32 + Generation::ENCODED_LEN;

/// The first bytes of the key of a flat record: its column, the prefix of
/// its namespace, and the namespace's generation with its highest byte
/// first, so that the order of the keys is the order of column, prefix,
/// generation and the record's own key.
pub fn name_head(column: u8, prefix: &[u8; 32], generation: Generation) -> [u8; NAME_HEAD] {
    let mut head = [0; NAME_HEAD];
    head[0] = column;
    head[1..33].copy_from_slice(prefix);
    let mut generation = generation.encode();
    generation.reverse();
    head[33..].copy_from_slice(&generation);
    head
}

/// What [`name_head`] was made from and the record's own key, or `None`
/// for a key that is shorter than a name or holds no generation.
pub fn split_name(key: &[u8]) -> Option<(u8, &[u8; 32], Generation, &[u8])> {
    let (head, own) = key.split_first_chunk::<NAME_HEAD>()?;
    let (&column, rest) = head.split_first()?;
    let (prefix, generation) = rest.split_first_chunk::<32>()?;
    let mut generation: [u8; Generation::ENCODED_LEN] = generation.try_into().ok()?;
    generation.reverse();
    Some((column, prefix, Generation::decode(generation)?, own))
}

/// How many leading bytes two keys share.
pub fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// The shortest separator between `left` and `right`, where `left` is
/// below `right`: it is above `left` and not above `right`.
pub fn shortest_separator<'k>(left: &[u8], right: &'k [u8]) -> &'k [u8] {
    &right[..(common_prefix_len(left, right) + 1).min(right.len())]
}

/// Whether a value of `len` bytes under a key of `key_len` bytes lies
/// whole in a leaf. A longer one is a long value.
pub const fn is_whole(key_len: usize, len: usize) -> bool {
    SUFFIX_LEN + key_len + len <= MAX_ENTRY
}

/// The level of the list in the entry of a long value of `len` bytes
/// under a key of `key_len` bytes: 0 where the numbers of all its long
/// pages fit one entry, else the lowest level of index pages whose
/// numbers do.
pub const fn list_level(key_len: usize, len: u32) -> u8 {
    let taken = SUFFIX_LEN + key_len + LONG_HEAD;
    let room = MAX_ENTRY.saturating_sub(taken) / PageNumber::ENCODED_LEN;
    let pages = (len as usize).div_ceil(LONG_ROOM);
    if pages <= room {
        0
    } else if pages.div_ceil(INDEX_ENTRIES) <= room {
        1
    } else {
        MAX_LEVEL
    }
}

/// The form of a value in a leaf's directory.
const fn form_of(value: &EntryValue<'_>) -> u16 {
    match value {
        EntryValue::Whole(_) => 0,
        EntryValue::Long { level, .. } => 1 + *level as u16,
    }
}

/// The bytes `value` takes in the entry of a key of `key_len` bytes, or
/// what keeps it from being the value of such an entry.
fn value_len(key_len: usize, value: &EntryValue<'_>) -> Result<usize, Fault> {
    match *value {
        EntryValue::Whole(value) => match is_whole(key_len, value.len()) {
            true => Ok(value.len()),
            false => Err(Fault::ValueLength),
        },
        EntryValue::Long {
            len,
            level,
            list,
            tail,
        } => {
            if is_whole(key_len, len as usize) {
                return Err(Fault::ValueLength);
            }
            let shape = LongShape::of(len, tail.len(), level).ok_or(Fault::LongList)?;
            if level != list_level(key_len, len) || list.len() != shape.listed(level) as usize {
                return Err(Fault::LongList);
            }
            list.check()?;
            let long = LONG_HEAD + list.as_bytes().len() + tail.len();
            // The entry, with its whole key, fits a leaf.
            match SUFFIX_LEN + key_len + long <= MAX_ENTRY {
                true => Ok(long),
                false => Err(Fault::ValueLength),
            }
        }
    }
}

/// Writes `value` into `out`, which is as long as [`value_len`] says.
fn write_value(value: &EntryValue<'_>, out: &mut [u8]) {
    match *value {
        EntryValue::Whole(value) => out.copy_from_slice(value),
        EntryValue::Long {
            len, list, tail, ..
        } => {
            out[..4].copy_from_slice(&len.to_le_bytes());
            out[4..6].copy_from_slice(&(list.len() as u16).to_le_bytes());
            let list_end = LONG_HEAD + list.as_bytes().len();
            out[LONG_HEAD..list_end].copy_from_slice(list.as_bytes());
            out[list_end..].copy_from_slice(tail);
        }
    }
}

/// Reads the value of the form `form` that `bytes` are, under a key of
/// `key_len` bytes. What does not write back to these bytes is no value.
fn read_value(bytes: &[u8], form: u16, key_len: usize) -> Result<EntryValue<'_>, Fault> {
    let value = match form {
        0 => EntryValue::Whole(bytes),
        _ => {
            let mut fields = Fields::new(bytes);
            let len = fields.u32()?;
            let [low, high] = *fields.array()?;
            let count = usize::from(u16::from_le_bytes([low, high]));
            let list = PageList::new(fields.take(count * PageNumber::ENCODED_LEN)?)
                .expect("whole numbers were taken");
            EntryValue::Long {
                len,
                level: (form - 1) as u8,
                list,
                tail: fields.rest(),
            }
        }
    };
    value_len(key_len, &value)?;
    Ok(value)
}

/// Where a key lies against the keys of a page with the prefix `prefix`:
/// the rest of the key behind the prefix, or on which side of every key of
/// the page the key lies.
#[inline]
fn behind_prefix<'k>(prefix: &[u8], key: &'k [u8]) -> Result<&'k [u8], Ordering> {
    let common = key.len().min(prefix.len());
    match key[..common].cmp(&prefix[..common]) {
        // A key that the prefix begins with is below every key of the page.
        Ordering::Equal if key.len() < prefix.len() => Err(Ordering::Less),
        Ordering::Equal => Ok(&key[prefix.len()..]),
        side => Err(side),
    }
}

/// What a leaf and a branch share: the header, the prefix, the directory.
#[derive(Debug, Clone, Copy)]
struct Flat<'a> {
    image: &'a Image,
    header: usize,
}

impl<'a> Flat<'a> {
    /// Takes an image as a flat page of the kind `kind`: checks the kind,
    /// the level, that the page has an entry and a number, and that its
    /// prefix and its directory lie in it.
    fn from_opened(image: &'a Image, kind: PageKind) -> Result<Self, Error> {
        let found = PageKind::from_code(image[0])?;
        if found != kind {
            return Err(Error::WrongPageKind {
                found,
                expected: kind,
            });
        }
        let header = match kind {
            PageKind::FlatLeaf => LEAF_HEADER,
            _ => BRANCH_HEADER,
        };
        // A leaf has no level; a branch is one to 255 above the leaves.
        if (image[1] == 0) != (kind == PageKind::FlatLeaf) {
            return Err(Error::Page(Fault::Level));
        }
        let page = Self { image, header };
        if page.count() == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        if PageNumber::new(u32_at(image, 4)).is_none() {
            return Err(Error::Page(Fault::NoPage));
        }
        if page.prefix_len() > MAX_KEY || page.directory_end() > BODY_END {
            return Err(Error::Page(Fault::Offset));
        }
        Ok(page)
    }

    fn number(&self) -> PageNumber {
        PageNumber::new(u32_at(self.image, 4)).expect("checked when the page was taken")
    }

    fn count(&self) -> usize {
        usize::from(u16_at(self.image, 2))
    }

    fn prefix_len(&self) -> usize {
        usize::from(u16_at(self.image, 8))
    }

    fn prefix(&self) -> &'a [u8] {
        &self.image[self.header..self.header + self.prefix_len()]
    }

    fn directory_at(&self) -> usize {
        self.header + self.prefix_len()
    }

    fn directory_end(&self) -> usize {
        self.directory_at() + DIRECTORY_ENTRY * self.count()
    }

    #[inline]
    fn directory(&self, position: usize) -> u16 {
        u16_at(self.image, self.directory_at() + DIRECTORY_ENTRY * position)
    }

    /// The entry at `position`, which is below the count, and its form.
    #[inline]
    fn body(&self, position: usize) -> Result<(&'a [u8], u16), Fault> {
        let field = self.directory(position);
        if field & RESERVED_BITS != 0 {
            return Err(Fault::Reserved);
        }
        let start = usize::from(field & OFFSET_BITS);
        // The entry before it in the directory lies behind it in the page;
        // the first ends where the checksum begins.
        let end = match position {
            0 => BODY_END,
            _ => usize::from(self.directory(position - 1) & OFFSET_BITS),
        };
        if start < self.directory_end() || start >= end || end > BODY_END {
            return Err(Fault::Offset);
        }
        Ok((&self.image[start..end], (field >> FORM_SHIFT) & FORM_BITS))
    }

    /// Checks that the bytes between the directory and the entries are
    /// zero.
    fn check_padding(&self) -> Result<(), Error> {
        let low = usize::from(self.directory(self.count() - 1) & OFFSET_BITS);
        match self.image.get(self.directory_end()..low) {
            Some(unused) => expect_zeros(unused),
            None => Err(Error::Page(Fault::Offset)),
        }
    }
}

fn fail(position: usize) -> impl Fn(Fault) -> Error {
    move |fault| Error::Entry {
        at: position.min(usize::from(u16::MAX)) as u16,
        fault,
    }
}

/// One entry of a leaf: the rest of its key behind the page's prefix, and
/// its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlatEntry<'a> {
    /// The key's bytes behind the page's prefix.
    pub suffix: &'a [u8],
    /// The value.
    pub value: EntryValue<'a>,
}

/// A leaf of the flat tree that was checked against its place and its
/// number, read in the bytes it was given.
#[derive(Debug, Clone, Copy)]
pub struct FlatLeaf<'a>(Flat<'a>);

impl<'a> FlatLeaf<'a> {
    /// Takes `bytes` as the leaf with the number `number` that was read
    /// from `place`.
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
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        Flat::from_opened(image, PageKind::FlatLeaf).map(Self)
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        self.0.number()
    }

    /// How many entries the leaf has.
    pub fn count(&self) -> usize {
        self.0.count()
    }

    /// The bytes that every key of the leaf begins with.
    pub fn prefix(&self) -> &'a [u8] {
        self.0.prefix()
    }

    /// The suffix of the key at `position`, which is below the count, with
    /// what lies behind it in its entry and the form of that.
    #[inline]
    fn parts(&self, position: usize) -> Result<(&'a [u8], &'a [u8], u16), Fault> {
        let (body, form) = self.0.body(position)?;
        let (len, rest) = body.split_first_chunk::<SUFFIX_LEN>().ok_or(Fault::Cut)?;
        let len = usize::from(u16::from_le_bytes(*len));
        let (suffix, value) = rest.split_at_checked(len).ok_or(Fault::Cut)?;
        Ok((suffix, value, form))
    }

    /// The entry at `position`, counted from 0 in the order of the keys,
    /// or `None` past the last.
    pub fn entry(&self, position: usize) -> Result<Option<FlatEntry<'a>>, Error> {
        if position >= self.count() {
            return Ok(None);
        }
        let read = || {
            let (suffix, value, form) = self.parts(position)?;
            let key_len = self.0.prefix_len() + suffix.len();
            if key_len > MAX_KEY {
                return Err(Fault::KeyLength);
            }
            Ok(FlatEntry {
                suffix,
                value: read_value(value, form, key_len)?,
            })
        };
        read().map(Some).map_err(fail(position))
    }

    /// Where `key` is among the leaf's keys: `Ok` with its position, or
    /// `Err` with the position it would have.
    ///
    /// It compares the key with the prefix, and then its rest with the
    /// suffixes of the entries a binary search passes, where they lie.
    #[inline]
    pub fn search(&self, key: &[u8]) -> Result<Result<usize, usize>, Error> {
        let rest = match behind_prefix(self.prefix(), key) {
            Ok(rest) => rest,
            Err(Ordering::Less) => return Ok(Err(0)),
            Err(_) => return Ok(Err(self.count())),
        };
        let (mut low, mut high) = (0, self.count());
        while low < high {
            let middle = low + (high - low) / 2;
            let (suffix, ..) = self.parts(middle).map_err(fail(middle))?;
            match suffix.cmp(rest) {
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
                Ordering::Equal => return Ok(Ok(middle)),
            }
        }
        Ok(Err(low))
    }

    /// The value of `key`, or `None` where the leaf has no such key.
    pub fn get(&self, key: &[u8]) -> Result<Option<EntryValue<'a>>, Error> {
        match self.search(key)? {
            Ok(position) => Ok(self.entry(position)?.map(|entry| entry.value)),
            Err(_) => Ok(None),
        }
    }

    /// The entries in the order of their keys.
    pub fn entries(&self) -> impl Iterator<Item = Result<FlatEntry<'a>, Error>> + '_ {
        (0..self.count()).filter_map(|position| self.entry(position).transpose())
    }

    /// Checks all of the page: that it is in the one form its entries
    /// have.
    ///
    /// Every entry is whole and lies behind the one after it with nothing
    /// between them, every unused byte is zero, and the keys ascend.
    pub fn check(&self) -> Result<(), Error> {
        let mut before: Option<&[u8]> = None;
        for (position, entry) in self.entries().enumerate() {
            let entry = entry?;
            if before.is_some_and(|before| before >= entry.suffix) {
                return Err(fail(position)(Fault::Order));
            }
            before = Some(entry.suffix);
        }
        self.0.check_padding()
    }
}

/// A branch of the flat tree that was checked against its place and its
/// number, read in the bytes it was given.
///
/// A branch with *n* separators has *n* + 1 children: the first child, and
/// one behind each separator. Every key under the first child is below the
/// first separator; every key under the child of a separator is that
/// separator or above it, and below the next.
#[derive(Debug, Clone, Copy)]
pub struct FlatBranch<'a>(Flat<'a>);

impl<'a> FlatBranch<'a> {
    /// Takes `bytes` as the branch with the number `number` that was read
    /// from `place`.
    pub fn open(bytes: &'a [u8], number: PageNumber, place: Place) -> Result<Self, Error> {
        let page = Self::from_opened(verified(bytes, place)?)?;
        expect_number(page.number().get(), number.get())?;
        Ok(page)
    }

    /// Takes an image that [`Self::open`] took before, as a pool holds it:
    /// the checksum is not made again. Checks also that the first child is
    /// a page and not the branch itself.
    pub fn from_opened(image: &'a Image) -> Result<Self, Error> {
        let page = Flat::from_opened(image, PageKind::FlatBranch)?;
        match PageNumber::new(u32_at(image, LEAF_HEADER)) {
            None => Err(Error::Page(Fault::NoPage)),
            Some(first) if first == page.number() => Err(Error::Page(Fault::SelfLink)),
            Some(_) => Ok(Self(page)),
        }
    }

    /// The page's number.
    pub fn number(&self) -> PageNumber {
        self.0.number()
    }

    /// How far the branch is above the leaves: 1 where its children are
    /// leaves.
    pub fn level(&self) -> u8 {
        self.0.image[1]
    }

    /// How many separators the branch has: one less than its children.
    pub fn count(&self) -> usize {
        self.0.count()
    }

    /// The bytes that every separator of the branch begins with.
    pub fn prefix(&self) -> &'a [u8] {
        self.0.prefix()
    }

    /// The suffix of the separator at `position`, which is below the
    /// count, and the child behind it.
    #[inline]
    fn parts(&self, position: usize) -> Result<(&'a [u8], PageNumber), Fault> {
        let (body, form) = self.0.body(position)?;
        if form != 0 {
            return Err(Fault::Reserved);
        }
        let (suffix, child) = body.split_last_chunk::<CHILD>().ok_or(Fault::Cut)?;
        let child = PageNumber::decode(*child).ok_or(Fault::NoPage)?;
        if child == self.number() {
            return Err(Fault::SelfLink);
        }
        Ok((suffix, child))
    }

    /// The suffix of the separator at `position` and the child behind it,
    /// or `None` past the last.
    pub fn separator(&self, position: usize) -> Result<Option<(&'a [u8], PageNumber)>, Error> {
        if position >= self.count() {
            return Ok(None);
        }
        let read = || {
            let (suffix, child) = self.parts(position)?;
            match self.0.prefix_len() + suffix.len() > MAX_KEY {
                true => Err(Fault::KeyLength),
                false => Ok((suffix, child)),
            }
        };
        read().map(Some).map_err(fail(position))
    }

    /// The child at `index`: 0 for the first child, and from 1 on the
    /// child behind the separator before it. `None` past the last.
    pub fn child(&self, index: usize) -> Result<Option<PageNumber>, Error> {
        match index {
            0 => Ok(PageNumber::new(u32_at(self.0.image, LEAF_HEADER))),
            _ => Ok(self.separator(index - 1)?.map(|(_, child)| child)),
        }
    }

    /// The index of the child that `key` belongs under: the count of the
    /// separators that are not above the key.
    #[inline]
    pub fn child_index(&self, key: &[u8]) -> Result<usize, Error> {
        let rest = match behind_prefix(self.prefix(), key) {
            Ok(rest) => rest,
            Err(Ordering::Less) => return Ok(0),
            Err(_) => return Ok(self.count()),
        };
        let (mut low, mut high) = (0, self.count());
        while low < high {
            let middle = low + (high - low) / 2;
            let (suffix, _) = self.parts(middle).map_err(fail(middle))?;
            match suffix <= rest {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        Ok(low)
    }

    /// The child that `key` belongs under.
    #[inline]
    pub fn child_for(&self, key: &[u8]) -> Result<PageNumber, Error> {
        let index = self.child_index(key)?;
        match self.child(index)? {
            Some(child) => Ok(child),
            None => Err(Error::Page(Fault::NoPage)),
        }
    }

    /// Checks all of the page: every separator is whole and lies behind
    /// the one after it with nothing between them, every unused byte is
    /// zero, and the separators ascend.
    pub fn check(&self) -> Result<(), Error> {
        let mut before: Option<&[u8]> = None;
        for position in 0..self.count() {
            let Some((suffix, _)) = self.separator(position)? else {
                break;
            };
            if before.is_some_and(|before| before >= suffix) {
                return Err(fail(position)(Fault::Order));
            }
            before = Some(suffix);
        }
        self.0.check_padding()
    }
}

/// What the two builders share: the image, the directory, the entries.
#[derive(Clone)]
struct Builder {
    image: Image,
    header: usize,
    prefix_len: usize,
    count: usize,
    /// Where the lowest entry begins, and where it ends.
    low: usize,
    last_end: usize,
}

impl Builder {
    fn new(kind: PageKind, number: PageNumber, prefix: &[u8]) -> Result<Self, Error> {
        if prefix.len() > MAX_KEY {
            return Err(Error::Page(Fault::KeyLength));
        }
        let header = match kind {
            PageKind::FlatLeaf => LEAF_HEADER,
            _ => BRANCH_HEADER,
        };
        let mut image = [0; PAGE_SIZE];
        image[0] = kind.code();
        image[4..8].copy_from_slice(&number.encode());
        image[8..10].copy_from_slice(&(prefix.len() as u16).to_le_bytes());
        image[header..header + prefix.len()].copy_from_slice(prefix);
        Ok(Self {
            image,
            header,
            prefix_len: prefix.len(),
            count: 0,
            low: BODY_END,
            last_end: BODY_END,
        })
    }

    fn prefix(&self) -> &[u8] {
        &self.image[self.header..self.header + self.prefix_len]
    }

    fn directory_at(&self) -> usize {
        self.header + self.prefix_len
    }

    fn used(&self) -> usize {
        self.prefix_len + DIRECTORY_ENTRY * self.count + (BODY_END - self.low)
    }

    /// The bytes the next entry may have.
    fn room(&self) -> usize {
        let directory_end = self.directory_at() + DIRECTORY_ENTRY * (self.count + 1);
        self.low.saturating_sub(directory_end)
    }

    /// The entry that was pushed last.
    fn last(&self) -> Option<&[u8]> {
        (self.count != 0).then(|| &self.image[self.low..self.last_end])
    }

    /// Makes room for an entry of `len` bytes behind the ones the page
    /// holds and answers where it lies, or says that the page is full.
    fn place(&mut self, len: usize, form: u16) -> Result<&mut [u8], Error> {
        if len > self.room() || self.count == usize::from(u16::MAX) {
            return Err(Error::PageFull);
        }
        let start = self.low - len;
        let field = start as u16 | (form << FORM_SHIFT);
        let at = self.directory_at() + DIRECTORY_ENTRY * self.count;
        self.image[at..at + DIRECTORY_ENTRY].copy_from_slice(&field.to_le_bytes());
        self.last_end = self.low;
        self.low = start;
        self.count += 1;
        Ok(&mut self.image[start..self.last_end])
    }

    fn finish(mut self, place: Place) -> Result<Image, Error> {
        if self.count == 0 {
            return Err(Error::Page(Fault::Empty));
        }
        self.image[2..4].copy_from_slice(&(self.count as u16).to_le_bytes());
        seal(&mut self.image, place);
        Ok(self.image)
    }

    /// The suffix of `key` behind the page's prefix, or the fault of a key
    /// that does not begin with it.
    fn suffix_of<'k>(&self, key: &'k [u8]) -> Result<&'k [u8], Fault> {
        key.strip_prefix(self.prefix()).ok_or(Fault::Prefix)
    }
}

/// Lays entries out in one leaf and says when the leaf is full.
///
/// Entries are given in the order of their keys.
#[derive(Clone)]
pub struct FlatLeafBuilder(Builder);

impl FlatLeafBuilder {
    /// A builder of the leaf `number` whose keys all begin with `prefix`,
    /// with no entry.
    pub fn new(number: PageNumber, prefix: &[u8]) -> Result<Self, Error> {
        Builder::new(PageKind::FlatLeaf, number, prefix).map(Self)
    }

    /// How many entries the leaf has so far.
    pub fn count(&self) -> usize {
        self.0.count
    }

    /// The bytes that the prefix, the directory and the entries have
    /// taken.
    pub fn used(&self) -> usize {
        self.0.used()
    }

    /// The bytes the next entry may have: two for the length of its
    /// suffix, the suffix, and its value.
    pub fn room(&self) -> usize {
        self.0.room()
    }

    /// Puts the entry of `key` behind the entries given before. The key is
    /// the whole key and begins with the leaf's prefix.
    ///
    /// [`Error::PageFull`] says that the entry does not fit behind the
    /// ones the leaf holds; the builder is then as it was.
    pub fn push(&mut self, key: &[u8], value: &EntryValue<'_>) -> Result<(), Error> {
        match self.0.suffix_of(key) {
            Ok(suffix) => self.push_suffix(suffix, value),
            Err(fault) => Err(fail(self.0.count)(fault)),
        }
    }

    /// As [`Self::push`], with the key's bytes behind the leaf's prefix:
    /// for an entry that comes from another page with the same prefix.
    pub fn push_suffix(&mut self, suffix: &[u8], value: &EntryValue<'_>) -> Result<(), Error> {
        let fail = fail(self.0.count);
        let key_len = self.0.prefix_len + suffix.len();
        if key_len > MAX_KEY {
            return Err(fail(Fault::KeyLength));
        }
        let value_len = value_len(key_len, value).map_err(&fail)?;
        let last = self.0.last().map(|last| {
            let len = usize::from(u16::from_le_bytes([last[0], last[1]]));
            &last[SUFFIX_LEN..SUFFIX_LEN + len]
        });
        if last.is_some_and(|last| last >= suffix) {
            return Err(fail(Fault::Order));
        }
        let entry = self
            .0
            .place(SUFFIX_LEN + suffix.len() + value_len, form_of(value))?;
        entry[..SUFFIX_LEN].copy_from_slice(&(suffix.len() as u16).to_le_bytes());
        entry[SUFFIX_LEN..SUFFIX_LEN + suffix.len()].copy_from_slice(suffix);
        write_value(value, &mut entry[SUFFIX_LEN + suffix.len()..]);
        Ok(())
    }

    /// The image of the leaf as it will lie at `place`. A leaf with no
    /// entry is refused.
    pub fn finish(self, place: Place) -> Result<Image, Error> {
        self.0.finish(place)
    }
}

/// Lays separators out in one branch and says when the branch is full.
///
/// Separators are given in their order, each with the child behind it.
#[derive(Clone)]
pub struct FlatBranchBuilder(Builder);

impl FlatBranchBuilder {
    /// A builder of the branch `number`, `level` above the leaves, whose
    /// separators all begin with `prefix`, with its first child and no
    /// separator.
    pub fn new(
        number: PageNumber,
        level: u8,
        prefix: &[u8],
        first_child: PageNumber,
    ) -> Result<Self, Error> {
        if level == 0 {
            return Err(Error::Page(Fault::Level));
        }
        if first_child == number {
            return Err(Error::Page(Fault::SelfLink));
        }
        let mut builder = Builder::new(PageKind::FlatBranch, number, prefix)?;
        builder.image[1] = level;
        builder.image[LEAF_HEADER..BRANCH_HEADER].copy_from_slice(&first_child.encode());
        Ok(Self(builder))
    }

    /// How many separators the branch has so far.
    pub fn count(&self) -> usize {
        self.0.count
    }

    /// The bytes that the prefix, the directory and the entries have
    /// taken.
    pub fn used(&self) -> usize {
        self.0.used()
    }

    /// The bytes the next entry may have: the suffix of its separator and
    /// four for its child.
    pub fn room(&self) -> usize {
        self.0.room()
    }

    /// Puts `separator`, with the child behind it, behind the separators
    /// given before. The separator is whole and begins with the branch's
    /// prefix.
    ///
    /// [`Error::PageFull`] says that it does not fit; the builder is then
    /// as it was.
    pub fn push(&mut self, separator: &[u8], child: PageNumber) -> Result<(), Error> {
        match self.0.suffix_of(separator) {
            Ok(suffix) => self.push_suffix(suffix, child),
            Err(fault) => Err(fail(self.0.count)(fault)),
        }
    }

    /// As [`Self::push`], with the separator's bytes behind the branch's
    /// prefix.
    pub fn push_suffix(&mut self, suffix: &[u8], child: PageNumber) -> Result<(), Error> {
        let fail = fail(self.0.count);
        if self.0.prefix_len + suffix.len() > MAX_KEY {
            return Err(fail(Fault::KeyLength));
        }
        if child.encode() == self.0.image[4..8] {
            return Err(fail(Fault::SelfLink));
        }
        let last = self.0.last().map(|last| &last[..last.len() - CHILD]);
        if last.is_some_and(|last| last >= suffix) {
            return Err(fail(Fault::Order));
        }
        let entry = self.0.place(suffix.len() + CHILD, 0)?;
        entry[..suffix.len()].copy_from_slice(suffix);
        entry[suffix.len()..].copy_from_slice(&child.encode());
        Ok(())
    }

    /// The image of the branch as it will lie at `place`. A branch with no
    /// separator is refused.
    pub fn finish(self, place: Place) -> Result<Image, Error> {
        self.0.finish(place)
    }
}

#[cfg(test)]
mod tests;
