//! The manifest of the new store: the base it starts from, its pins and
//! its files.
//!
//! See `docs/lignindb/v2-files.md`.
//!
//! ```text
//! file header   20 bytes: kind 1 (manifest), sequence 0
//! one record    in the default frame; its payload is the body
//! ```
//!
//! ```text
//! offset  size  field of the body
//!      0     4  page size in bytes: 4,096
//!      4     4  last file id used for a log file, or 0
//!      8     4  last file id used for a journal file, or 0
//!     12     8  the base: its epoch
//!     20     8  the commit it covers
//!     28     5  the identity counter
//!     33     4  the root of the flat tree: a page number, or 0
//!     37     4  the highest page number in use, or 0
//!     41    12  where the log goes on: file id (4), offset (8)
//!     53    12  where the journal goes on: file id (4), offset (8)
//!     65    20  the lengths of the five lists, in fields (4 each)
//!     85     8  the pin this store stands on: the id of a pin of the
//!               store it is a checkpoint of, or 0
//!     93        the lists
//! ```
//!
//! ```text
//! directory  place (4)                     the directory pages of the
//!                                          table, by their indexes
//! free map   place (4)                     the pages of the free map
//! moved      identity (5), node place (5)  the nodes that the base's
//!                                          epoch gave a place, ascending
//! pins       id (8), epoch (8), count (2), the pins, by their ids
//!            places (4 each)
//! files      kind (2), state (1), zero     the files, by kind and by
//!            (1), id or number (4),        id or number
//!            valid length (8)
//! ```

use super::{
    error::{Error, Fault},
    file::{FileHeader, FileKind},
    ids::{Counter, Epoch, PageNumber, Place},
    journal::{PinParts, Pins},
    list::{Item, List, Moved},
    page::{Fields, PAGE_SIZE},
    table::TABLE_ENTRIES,
};
use crate::{
    header::{read_record, write_record, RecordHeader},
    ids::{CommitVersion, FileId},
};

const HEAD: usize = 93;
const FILE_ENTRY: usize = 16;

/// A place in the log or in the journal: a file and an offset in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    /// The file.
    pub file: FileId,
    /// The offset in the file. It lies behind the file's header.
    pub offset: u64,
}

/// What a store does with a file of its manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FileState {
    /// The store writes the file. A file of the log or of the journal
    /// ends where a reader finds its first record that is not whole, at
    /// or behind its valid length.
    Open = 1,
    /// A file of the log or of the journal that ends at its valid length.
    Closed = 2,
    /// A page file that the store inherited from the store its checkpoint
    /// was made of. It is read and never written, truncated or punched.
    Inherited = 3,
}

impl FileState {
    /// The byte written to disk.
    pub const fn code(self) -> u8 {
        self as u8
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Open),
            2 => Some(Self::Closed),
            3 => Some(Self::Inherited),
            _ => None,
        }
    }
}

/// A file of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveFile {
    kind: FileKind,
    state: FileState,
    number: u32,
    valid_len: u64,
}

impl LiveFile {
    /// The largest valid length of a page file: its header and every
    /// place an index names.
    pub const MAX_PAGE_FILE_LEN: u64 = (Place::MAX_INDEX as u64 + 1) * PAGE_SIZE as u64;

    /// A file of `kind` with the id or number `number`.
    ///
    /// A file of the log or of the journal has a file id, is open or
    /// closed and is at least its header long. A page file has a number
    /// from 1 to 63, is open or inherited, and is its header and whole
    /// pages long.
    pub const fn new(
        kind: FileKind,
        state: FileState,
        number: u32,
        valid_len: u64,
    ) -> Result<Self, Error> {
        let valid = match kind {
            FileKind::Manifest => false,
            FileKind::Log | FileKind::Journal => {
                FileId::new(number).is_some()
                    && !matches!(state, FileState::Inherited)
                    && valid_len >= FileHeader::ENCODED_LEN as u64
            }
            FileKind::Pages => {
                number >= 1
                    && number <= Place::MAX_FILE as u32
                    && !matches!(state, FileState::Closed)
                    && valid_len >= PAGE_SIZE as u64
                    && valid_len <= Self::MAX_PAGE_FILE_LEN
                    && valid_len.is_multiple_of(PAGE_SIZE as u64)
            }
        };
        if !valid {
            return Err(Error::Body(Fault::File));
        }
        Ok(Self {
            kind,
            state,
            number,
            valid_len,
        })
    }

    /// What the file holds.
    pub const fn kind(&self) -> FileKind {
        self.kind
    }

    /// What the store does with it.
    pub const fn state(&self) -> FileState {
        self.state
    }

    /// The file id of a file of the log or of the journal, the number of
    /// a page file.
    pub const fn number(&self) -> u32 {
        self.number
    }

    /// The length of the file's valid part in bytes.
    pub const fn valid_len(&self) -> u64 {
        self.valid_len
    }

    fn order(&self) -> (u16, u32) {
        (self.kind.code(), self.number)
    }
}

/// A pin of the manifest: what a checkpoint holds of this store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPin {
    /// The pin's id.
    pub id: u64,
    /// The epoch of the view the pin holds.
    pub epoch: Epoch,
    /// The places of the directory pages of that view's table.
    pub directory: Vec<Place>,
}

/// What a store starts from: the state that one write-back left, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The epoch the base stands for.
    pub epoch: Epoch,
    /// The commit it covers.
    pub covers: CommitVersion,
    /// The identity counter.
    pub counter: Counter,
    /// The root of the flat tree, or `None` for a store with no flat page.
    pub flat_root: Option<PageNumber>,
    /// The highest page number in use, or `None` for a store with no
    /// page.
    pub pages: Option<PageNumber>,
    /// Where the log goes on: the groups from here on are above the
    /// covered commit or are skipped as covered.
    pub log: Position,
    /// Where the journal goes on: the write-back records from here on are
    /// applied to the base.
    pub journal: Position,
    /// The places of the directory pages of the table, by their indexes:
    /// as many as the page numbers in use need.
    pub directory: Vec<Place>,
    /// The places of the pages of the free map.
    pub free_map: Vec<Place>,
    /// The nodes that the base's epoch gave a place, in ascending order.
    pub moved: Vec<Moved>,
}

impl Base {
    /// How many directory pages the table of a store has whose highest
    /// page number in use is `pages`.
    pub const fn directory_pages(pages: Option<PageNumber>) -> usize {
        match pages {
            None => 0,
            Some(pages) => {
                let table_pages = (pages.get() as usize).div_ceil(TABLE_ENTRIES);
                table_pages.div_ceil(TABLE_ENTRIES)
            }
        }
    }
}

/// The manifest: all that an open reads before it reads a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The last file id used for a file of the log, or `None`.
    pub last_log: Option<FileId>,
    /// The last file id used for a file of the journal, or `None`.
    pub last_journal: Option<FileId>,
    /// What the store starts from.
    pub base: Base,
    /// The pin this store stands on: the id of the pin that the store it
    /// is a checkpoint of made for it, or `None` for a store that stands on
    /// none. A checkpoint that stands on a pin shares pages with that
    /// store and opens only while the pin is held; files that were copied
    /// stand on none.
    pub stands_on: Option<u64>,
    /// The pins this store holds for its own checkpoints, by their ids.
    pub pins: Vec<ManifestPin>,
    /// The files, by kind and by id or number.
    pub files: Vec<LiveFile>,
}

impl Manifest {
    /// Checks that the manifest is one: what [`Self::encode`] refuses to
    /// write and [`Self::decode`] to read.
    fn check(&self) -> Result<(), Fault> {
        if (self.files.windows(2)).any(|pair| pair[0].order() >= pair[1].order()) {
            return Err(Fault::Order);
        }
        // No file has an id above the last one given to its kind.
        for (kind, last) in [
            (FileKind::Log, self.last_log),
            (FileKind::Journal, self.last_journal),
        ] {
            let last = last.map_or(0, FileId::get);
            if (self.files.iter()).any(|file| file.kind == kind && file.number > last) {
                return Err(Fault::File);
            }
        }
        // The base goes on in files the manifest lists, behind their
        // headers.
        for (kind, position) in [
            (FileKind::Log, self.base.log),
            (FileKind::Journal, self.base.journal),
        ] {
            let listed = (self.files.iter())
                .any(|file| file.kind == kind && file.number == position.file.get());
            if !listed || position.offset < FileHeader::ENCODED_LEN as u64 {
                return Err(Fault::Position);
            }
        }
        // Every place lies in a page file the manifest lists.
        let listed = |place: &Place| {
            (self.files.iter())
                .any(|file| file.kind == FileKind::Pages && file.number == u32::from(place.file()))
        };
        let pinned = self.pins.iter().flat_map(|pin| pin.directory.iter());
        if !(self.base.directory.iter())
            .chain(&self.base.free_map)
            .chain(pinned)
            .all(listed)
        {
            return Err(Fault::Place);
        }
        if self.base.directory.len() != Base::directory_pages(self.base.pages) {
            return Err(Fault::TooMany);
        }
        if self.stands_on == Some(0) {
            return Err(Fault::NoPin);
        }
        Ok(())
    }

    /// The bytes of the whole manifest file.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.check().map_err(Error::Body)?;
        let count = |len: usize| u32::try_from(len).map_err(|_| Error::Body(Fault::TooMany));
        let base = &self.base;
        let mut body = Vec::with_capacity(HEAD + FILE_ENTRY * self.files.len());
        body.extend_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
        for last in [self.last_log, self.last_journal] {
            body.extend_from_slice(&last.map_or(0, FileId::get).to_le_bytes());
        }
        body.extend_from_slice(&base.epoch.encode());
        body.extend_from_slice(&base.covers.encode());
        body.extend_from_slice(&base.counter.encode());
        body.extend_from_slice(&PageNumber::encode_optional(base.flat_root));
        body.extend_from_slice(&PageNumber::encode_optional(base.pages));
        for position in [base.log, base.journal] {
            body.extend_from_slice(&position.file.get().to_le_bytes());
            body.extend_from_slice(&position.offset.to_le_bytes());
        }
        for len in [
            base.directory.len(),
            base.free_map.len(),
            base.moved.len(),
            self.pins.len(),
            self.files.len(),
        ] {
            body.extend_from_slice(&count(len)?.to_le_bytes());
        }
        body.extend_from_slice(&self.stands_on.unwrap_or(0).to_le_bytes());
        debug_assert_eq!(body.len(), HEAD);
        for place in base.directory.iter().chain(&base.free_map) {
            place.write(&mut body);
        }
        List::encode(&base.moved, &mut body).map_err(Error::Body)?;
        let pins: Vec<PinParts<'_>> = (self.pins.iter())
            .map(|pin| PinParts {
                id: pin.id,
                epoch: pin.epoch,
                directory: &pin.directory,
            })
            .collect();
        Pins::encode(&pins, &mut body).map_err(Error::Body)?;
        for file in &self.files {
            body.extend_from_slice(&file.kind.code().to_le_bytes());
            body.extend_from_slice(&[file.state.code(), 0]);
            body.extend_from_slice(&file.number.to_le_bytes());
            body.extend_from_slice(&file.valid_len.to_le_bytes());
        }
        let header = FileHeader::new(FileKind::Manifest, 0)?;
        let mut out = header.encode().to_vec();
        write_record(&body, &mut out).map_err(Error::Frame)?;
        Ok(out)
    }

    /// Reads a whole manifest file.
    ///
    /// A file of the store before is refused as [`Error::OldStore`], and
    /// bytes behind the record are refused too: a manifest is replaced
    /// whole, never appended to.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        FileHeader::decode_as(bytes, FileKind::Manifest)?;
        let (body, rest) = read_record(
            &bytes[FileHeader::ENCODED_LEN..],
            RecordHeader::MAX_PAYLOAD_LEN,
        )
        .map_err(Error::Frame)?;
        if !rest.is_empty() {
            return Err(Error::Body(Fault::Trailing));
        }
        let manifest = Self::read(body).map_err(Error::Body)?;
        manifest.check().map_err(Error::Body)?;
        Ok(manifest)
    }

    fn read(body: &[u8]) -> Result<Self, Fault> {
        let mut fields = Fields::new(body);
        if fields.u32()? as usize != PAGE_SIZE {
            return Err(Fault::PageSize);
        }
        // A field of zero is no file id; the reserved id is none either.
        let last = |raw: u32| match raw {
            0 => Ok(None),
            raw => FileId::new(raw).map(Some).ok_or(Fault::File),
        };
        let last_log = last(fields.u32()?)?;
        let last_journal = last(fields.u32()?)?;
        let epoch = Epoch::decode(*fields.array()?);
        let covers =
            CommitVersion::new(u64::from_le_bytes(*fields.array()?)).ok_or(Fault::NoVersion)?;
        let counter = Counter::decode(*fields.array()?);
        let flat_root = PageNumber::decode(*fields.array()?);
        let pages = PageNumber::decode(*fields.array()?);
        let mut position = || {
            Ok(Position {
                file: FileId::new(fields.u32()?).ok_or(Fault::Position)?,
                offset: u64::from_le_bytes(*fields.array()?),
            })
        };
        let (log, journal) = (position()?, position()?);
        let mut counts = [0usize; 5];
        for count in &mut counts {
            *count = fields.u32()? as usize;
        }
        let stands_on = match u64::from_le_bytes(*fields.array()?) {
            0 => None,
            id => Some(id),
        };
        let mut places = |count: usize| {
            let bytes = fields.take(count.saturating_mul(Place::LEN))?;
            (bytes.as_chunks::<4>().0.iter())
                .map(|field| Place::read(field))
                .collect::<Result<Vec<Place>, Fault>>()
        };
        let directory = places(counts[0])?;
        let free_map = places(counts[1])?;
        let moved = List::<Moved>::new(fields.take(counts[2].saturating_mul(Moved::LEN))?)?;
        let pins = Pins::read(&mut fields, counts[3])?;
        let mut files = Vec::with_capacity(counts[4].min(1024));
        for _ in 0..counts[4] {
            let entry: &[u8; FILE_ENTRY] = fields.array()?;
            let kind = FileKind::from_code(u16::from_le_bytes([entry[0], entry[1]]))
                .map_err(|_| Fault::File)?;
            let state = FileState::from_code(entry[2]).ok_or(Fault::File)?;
            if entry[3] != 0 {
                return Err(Fault::Reserved);
            }
            let number = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            let mut valid_len = [0; 8];
            valid_len.copy_from_slice(&entry[8..]);
            let file = LiveFile::new(kind, state, number, u64::from_le_bytes(valid_len))
                .map_err(|_| Fault::File)?;
            files.push(file);
        }
        if !fields.is_empty() {
            return Err(Fault::Trailing);
        }
        Ok(Self {
            last_log,
            last_journal,
            base: Base {
                epoch,
                covers,
                counter,
                flat_root,
                pages,
                log,
                journal,
                directory,
                free_map,
                moved: moved.iter().collect(),
            },
            stands_on,
            pins: (pins.iter())
                .map(|pin| ManifestPin {
                    id: pin.id,
                    epoch: pin.epoch,
                    directory: pin.places().collect(),
                })
                .collect(),
            files,
        })
    }
}

#[cfg(test)]
mod tests;
