//! Values that lie outside their records: the entries of value pages, the
//! pages of a value that is longer than a page, the value pages of a
//! Merk's own with their chain, and the pages that small Merks share.

use std::collections::VecDeque;

use lignin_format::v2::{
    long::{self, LongShape, PageList},
    long_index_page, long_page,
    value::{self, EntryValue, ValueBuilder, ValueEntry},
    Identity, MerkLen, PageNumber,
};

use lignin_store::v2::Load;

use super::{error::MakeError, held::allocated};

/// The bytes of an entry's field in the directory of its page.
const DIRECTORY_ENTRY: usize = 2;
/// The bytes of an entry before its key, as the format has them.
pub(super) const ENTRY_HEAD: usize = value::ENTRY_HEAD;
/// The bytes of a long value's entry between its key and its list.
const LONG_HEAD: usize = 4 + 2;
/// The entries a value page holds at most.
const MOST_ENTRIES: usize = 255;

/// What an entry holds of its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Body {
    /// All of it.
    Whole(Box<[u8]>),
    /// Its last bytes, and the numbers of the pages that hold the rest.
    Long {
        len: u32,
        level: u8,
        list: Box<[u8]>,
        tail: Box<[u8]>,
    },
}

/// One entry of a value page, until its page is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    /// The held record of the entry's node, for as long as the record
    /// waits to be told its value's page.
    pub node: u32,
    pub identity: Identity,
    /// The length of Merk's record of the node that the entry states: the
    /// one the node's record had when the entry was made, or the one the
    /// entry was read with.
    pub merk_len: MerkLen,
    pub key: Box<[u8]>,
    pub body: Body,
}

impl Body {
    /// The bytes that an entry with this body and a key of `key` bytes
    /// takes in a page, with its field in the directory.
    pub(super) fn len_in_page(&self, key: usize) -> usize {
        let body = match self {
            Body::Whole(value) => value.len(),
            Body::Long { list, tail, .. } => LONG_HEAD + list.len() + tail.len(),
        };
        DIRECTORY_ENTRY + ENTRY_HEAD + key + body
    }

    /// The body as an entry of a page has it.
    pub(super) fn value(&self) -> Result<EntryValue<'_>, MakeError> {
        Ok(match self {
            Body::Whole(value) => EntryValue::Whole(value),
            Body::Long {
                len,
                level,
                list,
                tail,
            } => EntryValue::Long {
                len: *len,
                level: *level,
                list: PageList::new(list).ok_or(MakeError::Broken("a list of no whole numbers"))?,
                tail,
            },
        })
    }
}

/// The bytes that an entry which a page holds takes there, with its
/// field in the directory.
pub(super) fn len_in_page(entry: &ValueEntry<'_>) -> usize {
    let body = match &entry.value {
        EntryValue::Whole(value) => value.len(),
        EntryValue::Long { list, tail, .. } => LONG_HEAD + list.as_bytes().len() + tail.len(),
    };
    DIRECTORY_ENTRY + ENTRY_HEAD + entry.key.len() + body
}

impl Entry {
    /// The bytes the entry takes in a page, with its field in the
    /// directory.
    pub fn len(&self) -> usize {
        self.body.len_in_page(self.key.len())
    }

    /// The memory the entry takes while it waits for its page.
    pub fn memory(&self) -> usize {
        let body = match &self.body {
            Body::Whole(value) => allocated(value.len()),
            Body::Long { list, tail, .. } => allocated(list.len()) + allocated(tail.len()),
        };
        std::mem::size_of::<Self>() + allocated(self.key.len()) + body
    }

    pub(super) fn view(&self) -> Result<ValueEntry<'_>, MakeError> {
        Ok(ValueEntry {
            identity: self.identity,
            merk_len: self.merk_len,
            key: &self.key,
            value: self.body.value()?,
        })
    }
}

/// What the pages of values counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValueCounts {
    /// The memory of the entries that wait for their page: not a count of
    /// what was made, and zero once every page is.
    pub(super) waiting: usize,
    /// Value pages of a Merk's own.
    pub own_pages: u64,
    /// The bytes their entries take, with the fields of the directories.
    pub own_bytes: u64,
    /// Shared value pages.
    pub shared_pages: u64,
    /// The bytes their entries take.
    pub shared_bytes: u64,
    /// Values that are longer than a page.
    pub long_values: u64,
    /// The pages that hold their bytes.
    pub long_pages: u64,
    /// The index pages that list those.
    pub index_pages: u64,
}

/// How a value of `len` bytes under a key of `key_len` bytes lies where
/// it is longer than a page: the level of its entry's list, and the bytes
/// of its tail. The tail is what the whole long pages leave over, where
/// the entry has room for it, and nothing otherwise.
pub(super) fn long_plan(key_len: usize, len: u32, most: usize, level: u8) -> (usize, LongShape) {
    let fits = |tail: usize| {
        let shape = LongShape::of(len, tail, level)?;
        let entry = key_len + LONG_HEAD + 4 * shape.listed(level) as usize + tail;
        (entry <= most).then_some(shape)
    };
    let rest = len as usize % long::LONG_ROOM;
    match fits(rest) {
        Some(shape) => (rest, shape),
        None => (
            0,
            fits(0).unwrap_or(LongShape {
                pages: 0,
                last: 0,
                index_pages: 0,
                top_pages: 0,
            }),
        ),
    }
}

/// Writes the pages of a value that is longer than a page, and says what
/// its entry holds: the list at `level` and the tail of `tail` bytes.
pub(super) fn write_long<L: Load>(
    load: &mut L,
    value: &[u8],
    level: u8,
    tail: usize,
    counts: &mut ValueCounts,
) -> Result<Body, MakeError> {
    let len = u32::try_from(value.len()).map_err(|_| MakeError::value_length())?;
    let (in_pages, tail) = value.split_at(value.len() - tail);
    let mut listed = Vec::with_capacity(in_pages.len().div_ceil(long::LONG_ROOM));
    for chunk in in_pages.chunks(long::LONG_ROOM) {
        let (number, place) = (load.number()?, load.place()?);
        load.write(number, place, &long_page(number, chunk, place)?)?;
        listed.push(number);
        counts.long_pages += 1;
    }
    for index_level in 1..=level {
        let mut above = Vec::with_capacity(listed.len().div_ceil(long::INDEX_ENTRIES));
        for chunk in listed.chunks(long::INDEX_ENTRIES) {
            let (number, place) = (load.number()?, load.place()?);
            load.write(
                number,
                place,
                &long_index_page(number, index_level, chunk, place)?,
            )?;
            above.push(number);
            counts.index_pages += 1;
        }
        listed = above;
    }
    counts.long_values += 1;
    Ok(Body::Long {
        len,
        level,
        list: PageList::encode(&listed).into_boxed_slice(),
        tail: tail.into(),
    })
}

/// The entry of the value `bytes` of the node `identity` with `key`, whose
/// record of Merk has the length that `merk_len` states. A value that is
/// longer than a page has its pages written here.
pub(super) fn entry<L: Load>(
    load: &mut L,
    identity: Identity,
    merk_len: MerkLen,
    key: &[u8],
    bytes: &[u8],
    counts: &mut ValueCounts,
) -> Result<Entry, MakeError> {
    let body = match value::is_whole(key.len(), bytes.len()) {
        true => Body::Whole(bytes.into()),
        false => {
            let len = u32::try_from(bytes.len()).map_err(|_| MakeError::value_length())?;
            let level = value::list_level(key.len(), len);
            let most = value::MAX_ENTRY - ENTRY_HEAD;
            let (tail, _) = long_plan(key.len(), len, most, level);
            write_long(load, bytes, level, tail, counts)?
        }
    };
    let entry = Entry {
        node: super::held::NONE,
        identity,
        merk_len,
        key: key.into(),
        body,
    };
    counts.waiting += entry.memory();
    Ok(entry)
}

/// The value pages of one Merk's own, as its values come in the order of
/// their keys: each page names the next, so a page is made when the one
/// behind it has its number.
#[derive(Debug, Default)]
pub(super) struct OwnPages {
    filling: Option<(PageNumber, Vec<Entry>, usize)>,
    before: Option<PageNumber>,
}

impl OwnPages {
    /// Takes the next entry and says which page it lies in.
    pub fn add<L: Load>(
        &mut self,
        load: &mut L,
        entry: Entry,
        counts: &mut ValueCounts,
    ) -> Result<PageNumber, MakeError> {
        let len = entry.len();
        let is_full = (self.filling.as_ref()).is_some_and(|(_, entries, used)| {
            used + len > value::OWN_ROOM || entries.len() == MOST_ENTRIES
        });
        if is_full {
            let next = load.number()?;
            self.make(load, Some(next), counts)?;
            self.filling = Some((next, Vec::new(), 0));
        }
        let filling = match &mut self.filling {
            Some(filling) => filling,
            none => none.insert((load.number()?, Vec::new(), 0)),
        };
        filling.1.push(entry);
        filling.2 += len;
        Ok(filling.0)
    }

    /// Makes the last page, which names no next one.
    pub fn end<L: Load>(
        &mut self,
        load: &mut L,
        counts: &mut ValueCounts,
    ) -> Result<(), MakeError> {
        self.make(load, None, counts)
    }

    fn make<L: Load>(
        &mut self,
        load: &mut L,
        next: Option<PageNumber>,
        counts: &mut ValueCounts,
    ) -> Result<(), MakeError> {
        let Some((number, entries, used)) = self.filling.take() else {
            return Ok(());
        };
        let mut builder = ValueBuilder::own(number, next, self.before)?;
        for entry in &entries {
            builder.push(&entry.view()?)?;
            counts.waiting = counts.waiting.saturating_sub(entry.memory());
        }
        let place = load.place()?;
        load.write(number, place, &builder.finish(place)?)?;
        self.before = Some(number);
        counts.own_pages += 1;
        counts.own_bytes += used as u64;
        Ok(())
    }
}

/// The values of a Merk that has less than half a page of them, until
/// they get a shared page.
#[derive(Debug, Default)]
pub(super) struct Small {
    pub entries: Vec<Entry>,
    /// The bytes the entries take in a page.
    pub bytes: usize,
    /// The shared page, once it is chosen.
    pub page: Option<PageNumber>,
    /// The held records that still ask which page it is.
    pub asking: usize,
}

/// The shared value pages that are still filled.
///
/// A small Merk's values go together into the first page with room for
/// them among those that can accept entries; where there is none, a new
/// page is begun.
#[derive(Debug, Default)]
pub(super) struct SharedPages {
    filling: VecDeque<(u64, PageNumber, Vec<Entry>, usize)>,
}

impl SharedPages {
    /// Gives the values of a small Merk their page, at the spine page
    /// with the ordinal `at`. Pages begun before the previous spine page
    /// are made first.
    pub fn take<L: Load>(
        &mut self,
        load: &mut L,
        at: u64,
        entries: Vec<Entry>,
        bytes: usize,
        counts: &mut ValueCounts,
    ) -> Result<PageNumber, MakeError> {
        while self.filling.front().is_some_and(|page| page.0 + 1 < at) {
            self.make(load, counts)?;
        }
        let has_room = |page: &(u64, PageNumber, Vec<Entry>, usize)| {
            page.3 + bytes <= value::SHARED_ROOM && page.2.len() + entries.len() <= MOST_ENTRIES
        };
        let page = match self.filling.iter().position(has_room) {
            Some(position) => &mut self.filling[position],
            None => {
                self.filling.push_back((at, load.number()?, Vec::new(), 0));
                self.filling
                    .back_mut()
                    .ok_or(MakeError::Broken("a page that was begun is gone"))?
            }
        };
        page.2.extend(entries);
        page.3 += bytes;
        Ok(page.1)
    }

    /// Makes every page that is still filled.
    pub fn end<L: Load>(
        &mut self,
        load: &mut L,
        counts: &mut ValueCounts,
    ) -> Result<(), MakeError> {
        while !self.filling.is_empty() {
            self.make(load, counts)?;
        }
        Ok(())
    }

    fn make<L: Load>(&mut self, load: &mut L, counts: &mut ValueCounts) -> Result<(), MakeError> {
        let Some((_, number, entries, used)) = self.filling.pop_front() else {
            return Ok(());
        };
        let mut builder = ValueBuilder::shared(number);
        for entry in &entries {
            builder.push(&entry.view()?)?;
            counts.waiting = counts.waiting.saturating_sub(entry.memory());
        }
        let place = load.place()?;
        load.write(number, place, &builder.finish(place)?)?;
        counts.shared_pages += 1;
        counts.shared_bytes += used as u64;
        Ok(())
    }
}
