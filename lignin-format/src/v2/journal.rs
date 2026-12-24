//! The journal: the files that hold the write-back records.
//!
//! See `docs/lignindb/v2-files.md`.
//!
//! A journal file is its file header and then records, back to back, each
//! in the default frame of `docs/lignindb/format.md`. The payload of a
//! record begins with its kind:
//!
//! ```text
//! code  record        payload after the kind byte
//!    1  write-back    a reserved byte, the epoch it makes (8), the commit
//!                     it covers (8), the identity counter (5), the root of
//!                     the flat tree (4), the lengths of its five lists in
//!                     fields (4 each), and the lists
//!    2  pin released  the pin's id (8)
//! ```
//!
//! The lists of a write-back record, each in ascending order of its first
//! field and with none of those twice:
//!
//! ```text
//! pages    page number (4), place (4)     the place its image has now;
//!                                         zero where the number is given up
//! freed    place (4)                      the places it frees
//! adopted  page number (4), place (4)     pages that the commits it covers
//!                                         adopted from a load
//! moved    identity (5), node place (5)   every node it gave a place
//! pins     id (8), epoch (8), count (2),  the pins that hold places, each
//!          places (4 each)                with the directory of its table
//! ```
//!
//! A journal ends where its first record that is not whole begins.

use std::iter::FusedIterator;

use super::{
    error::{Error, Fault},
    file::{FileHeader, FileKind},
    ids::{Counter, Epoch, PageNumber, Place},
    list::{Adopted, Item, List, Moved, PagePlace},
    page::Fields,
};
use crate::{
    header::{read_record, write_record, RecordHeader},
    ids::CommitVersion,
};

const WRITE_BACK: u8 = 1;
const PIN_RELEASED: u8 = 2;

/// The bytes of a write-back record before its lists.
const WRITE_BACK_HEAD: usize =
    1 + 1 + Epoch::ENCODED_LEN + CommitVersion::ENCODED_LEN + Counter::ENCODED_LEN + 4 + 5 * 4;

/// The bytes of a pin before the places of its directory.
const PIN_HEAD: usize = 8 + Epoch::ENCODED_LEN + 2;

/// A pin as its writer gives it: what a checkpoint holds of the store it
/// was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinParts<'a> {
    /// The pin's id.
    pub id: u64,
    /// The epoch of the view the pin holds.
    pub epoch: Epoch,
    /// The places of the directory pages of that view's table.
    pub directory: &'a [Place],
}

/// A pin, read where it lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin<'a> {
    /// The pin's id.
    pub id: u64,
    /// The epoch of the view the pin holds.
    pub epoch: Epoch,
    /// The places of the directory pages of that view's table, in the
    /// order of the directory.
    pub directory: &'a [u8],
}

impl<'a> Pin<'a> {
    /// The places of the directory pages, in the order of the directory.
    pub fn places(&self) -> impl Iterator<Item = Place> + 'a {
        (self
            .directory
            .as_chunks::<{ Place::ENCODED_LEN }>()
            .0
            .iter())
        .filter_map(|field| Place::read(field).ok())
    }
}

/// The pins of a record, read where they lie. They ascend by their ids.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pins<'a> {
    bytes: &'a [u8],
    count: usize,
}

impl<'a> Pins<'a> {
    /// Takes the next `count` pins of `fields`.
    pub(crate) fn read(fields: &mut Fields<'a>, count: usize) -> Result<Self, Fault> {
        let all = *fields;
        let mut before = None;
        for _ in 0..count {
            let id = u64::from_le_bytes(*fields.array()?);
            let _epoch: &[u8; 8] = fields.array()?;
            let places = usize::from(u16::from_le_bytes(*fields.array()?));
            let directory = fields.take(places * Place::ENCODED_LEN)?;
            for field in directory.as_chunks::<{ Place::ENCODED_LEN }>().0 {
                Place::read(field)?;
            }
            if before.is_some_and(|before| before >= id) {
                return Err(Fault::Order);
            }
            before = Some(id);
        }
        let all = all.rest();
        Ok(Self {
            bytes: &all[..all.len() - fields.rest().len()],
            count,
        })
    }

    /// Appends `pins`, or says why they are no list of pins.
    pub(crate) fn encode(pins: &[PinParts<'_>], out: &mut Vec<u8>) -> Result<(), Fault> {
        if pins.windows(2).any(|pair| pair[0].id >= pair[1].id) {
            return Err(Fault::Order);
        }
        for pin in pins {
            let places = u16::try_from(pin.directory.len()).map_err(|_| Fault::TooMany)?;
            out.extend_from_slice(&pin.id.to_le_bytes());
            out.extend_from_slice(&pin.epoch.encode());
            out.extend_from_slice(&places.to_le_bytes());
            pin.directory.iter().for_each(|place| place.write(out));
        }
        Ok(())
    }

    /// How many pins there are.
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Whether there is no pin.
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The pins in the order of their ids.
    pub fn iter(&self) -> impl Iterator<Item = Pin<'a>> + 'a {
        let mut rest = self.bytes;
        std::iter::from_fn(move || {
            let (head, behind) = rest.split_first_chunk::<PIN_HEAD>()?;
            let places = usize::from(u16::from_le_bytes([head[16], head[17]]));
            let (directory, behind) = behind.split_at_checked(places * Place::ENCODED_LEN)?;
            rest = behind;
            Some(Pin {
                id: u64::from_le_bytes(head[..8].try_into().ok()?),
                epoch: Epoch::decode(head[8..16].try_into().ok()?),
                directory,
            })
        })
    }
}

impl std::fmt::Debug for Pins<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// A write-back record as its writer gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBackParts<'a> {
    /// The epoch the write-back makes.
    pub epoch: Epoch,
    /// The commit it covers: every change of that commit and of those
    /// before it is in the pages.
    pub covers: CommitVersion,
    /// The identity counter.
    pub counter: Counter,
    /// The root of the flat tree, or `None` for a store with no flat page.
    pub flat_root: Option<PageNumber>,
    /// Each page it wrote, with its new place, and each number it gave up.
    pub pages: &'a [PagePlace],
    /// The places it frees.
    pub freed: &'a [Place],
    /// The pages that the commits it covers adopted from a load.
    pub adopted: &'a [Adopted],
    /// Every node it gave a place: its first, or a new one.
    pub moved: &'a [Moved],
    /// The pins that hold places.
    pub pins: &'a [PinParts<'a>],
}

impl WriteBackParts<'_> {
    /// Appends the record to `out`, in its frame.
    ///
    /// A list that does not ascend is refused, and so is a record that is
    /// longer than a frame carries.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        let count = |len: usize| u32::try_from(len).map_err(|_| Error::Body(Fault::TooMany));
        let mut payload = Vec::with_capacity(
            WRITE_BACK_HEAD
                + PagePlace::LEN * (self.pages.len() + self.adopted.len())
                + Place::LEN * self.freed.len()
                + Moved::LEN * self.moved.len(),
        );
        payload.extend_from_slice(&[WRITE_BACK, 0]);
        payload.extend_from_slice(&self.epoch.encode());
        payload.extend_from_slice(&self.covers.encode());
        payload.extend_from_slice(&self.counter.encode());
        payload.extend_from_slice(&PageNumber::encode_optional(self.flat_root));
        for len in [
            self.pages.len(),
            self.freed.len(),
            self.adopted.len(),
            self.moved.len(),
            self.pins.len(),
        ] {
            payload.extend_from_slice(&count(len)?.to_le_bytes());
        }
        List::encode(self.pages, &mut payload).map_err(Error::Body)?;
        List::encode(self.freed, &mut payload).map_err(Error::Body)?;
        List::encode(self.adopted, &mut payload).map_err(Error::Body)?;
        List::encode(self.moved, &mut payload).map_err(Error::Body)?;
        Pins::encode(self.pins, &mut payload).map_err(Error::Body)?;
        write_record(&payload, out).map_err(Error::Frame)
    }
}

/// A write-back record, read where it lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBack<'a> {
    /// The epoch the write-back makes.
    pub epoch: Epoch,
    /// The commit it covers.
    pub covers: CommitVersion,
    /// The identity counter.
    pub counter: Counter,
    /// The root of the flat tree, or `None` for a store with no flat page.
    pub flat_root: Option<PageNumber>,
    /// Each page it wrote, with its new place, and each number it gave up.
    pub pages: List<'a, PagePlace>,
    /// The places it frees.
    pub freed: List<'a, Place>,
    /// The pages that the commits it covers adopted from a load.
    pub adopted: List<'a, Adopted>,
    /// Every node it gave a place.
    pub moved: List<'a, Moved>,
    /// The pins that hold places.
    pub pins: Pins<'a>,
}

impl<'a> WriteBack<'a> {
    fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        if fields.byte()? != 0 {
            return Err(Fault::Reserved);
        }
        let epoch = Epoch::decode(*fields.array()?);
        let covers =
            CommitVersion::new(u64::from_le_bytes(*fields.array()?)).ok_or(Fault::NoVersion)?;
        let counter = Counter::decode(*fields.array()?);
        let flat_root = PageNumber::decode(*fields.array()?);
        let mut counts = [0usize; 5];
        for count in &mut counts {
            *count = fields.u32()? as usize;
        }
        let mut list = |len: usize, width: usize| fields.take(len.saturating_mul(width));
        let pages = List::new(list(counts[0], PagePlace::LEN)?)?;
        let freed = List::new(list(counts[1], Place::LEN)?)?;
        let adopted = List::new(list(counts[2], Adopted::LEN)?)?;
        let moved = List::new(list(counts[3], Moved::LEN)?)?;
        let pins = Pins::read(fields, counts[4])?;
        if !fields.is_empty() {
            return Err(Fault::Trailing);
        }
        Ok(Self {
            epoch,
            covers,
            counter,
            flat_root,
            pages,
            freed,
            adopted,
            moved,
            pins,
        })
    }
}

/// A record of the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Record<'a> {
    /// A write-back that was made durable.
    WriteBack(WriteBack<'a>),
    /// A pin was released: what it alone held is free.
    PinReleased {
        /// The pin's id.
        id: u64,
    },
}

impl<'a> Record<'a> {
    /// Reads a record from the payload of its frame.
    pub fn decode(payload: &'a [u8]) -> Result<Self, Error> {
        let mut fields = Fields::new(payload);
        let record = match fields.byte() {
            Ok(WRITE_BACK) => WriteBack::read(&mut fields).map(Self::WriteBack),
            Ok(PIN_RELEASED) => (fields.array())
                .map(|id| Self::PinReleased {
                    id: u64::from_le_bytes(*id),
                })
                .and_then(|record| match fields.is_empty() {
                    true => Ok(record),
                    false => Err(Fault::Trailing),
                }),
            Ok(_) => Err(Fault::RecordKind),
            Err(fault) => Err(fault),
        };
        record.map_err(Error::Body)
    }
}

/// Appends the record that releases the pin `id` to `out`, in its frame.
pub fn write_pin_released(id: u64, out: &mut Vec<u8>) -> Result<(), Error> {
    let mut payload = [PIN_RELEASED; 9];
    payload[1..].copy_from_slice(&id.to_le_bytes());
    write_record(&payload, out).map_err(Error::Frame)
}

/// Appends the header of the journal file `header` to `out`.
pub fn write_file_start(header: &FileHeader, out: &mut Vec<u8>) -> Result<(), Error> {
    if header.kind() != FileKind::Journal {
        return Err(Error::WrongFileKind {
            found: header.kind(),
            expected: FileKind::Journal,
        });
    }
    out.extend_from_slice(&header.encode());
    Ok(())
}

/// The records of a journal file, from its start, with where each begins.
///
/// The scan ends at the first record that is not whole or not valid: what
/// lies behind it is no part of the journal.
#[derive(Debug, Clone)]
pub struct Scan<'a> {
    file: &'a [u8],
    at: usize,
    ended: Option<Error>,
}

/// Reads the header of a journal file and gives the scan of its records.
pub fn scan(file: &[u8]) -> Result<(FileHeader, Scan<'_>), Error> {
    let header = FileHeader::decode_as(file, FileKind::Journal)?;
    Ok((
        header,
        Scan {
            file,
            at: FileHeader::ENCODED_LEN,
            ended: None,
        },
    ))
}

impl<'a> Scan<'a> {
    /// The length of the file's valid part: where the record that the scan
    /// reads next begins, or after the scan's end, where the first record
    /// begins that is no record.
    pub const fn valid_len(&self) -> u64 {
        self.at as u64
    }

    /// Why the scan ended before the end of the file, once it has ended:
    /// `None` for a file that ends with a whole record.
    pub const fn failure(&self) -> Option<Error> {
        self.ended
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = (u64, Record<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended.is_some() || self.at >= self.file.len() {
            return None;
        }
        let read = read_record(&self.file[self.at..], RecordHeader::MAX_PAYLOAD_LEN)
            .map_err(Error::Frame)
            .and_then(|(payload, _)| Ok((payload.len(), Record::decode(payload)?)));
        match read {
            Ok((len, record)) => {
                let at = self.at as u64;
                self.at += RecordHeader::ENCODED_LEN + len;
                Some((at, record))
            }
            Err(error) => {
                self.ended = Some(error);
                None
            }
        }
    }
}

impl FusedIterator for Scan<'_> {}

#[cfg(test)]
mod tests;
