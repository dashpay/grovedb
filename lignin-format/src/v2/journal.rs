//! The journal: the files that hold the write-back records and the records
//! of the pins.
//!
//! See `docs/lignindb/v2-files.md`.
//!
//! A journal file is its file header and then records, back to back. A
//! record is one or more *parts*, each in the default frame of
//! `docs/lignindb/format.md`. The payload of a part:
//!
//! ```text
//! 0  the record's kind
//! 1  flags: bit 0 is set in the last part of its record, the others zero
//! 2  the part's number in its record, from zero (4)
//! 6  the next bytes of the record's body, at least one
//! ```
//!
//! The body of a record is the bytes of its parts, joined. A record counts
//! only when all its parts are there: a journal ends where the first
//! record begins that is not whole.
//!
//! ```text
//! code  record        body
//!    1  write-back    the epoch it makes (8), the commit it covers (8),
//!                     the identity counter (5), the root of the flat tree
//!                     (4), the lengths of its four lists in fields (4
//!                     each), and the lists
//!    2  pin made      the pin's id (8), its epoch (8), the count of its
//!                     directory's places (2) and those places (4 each),
//!                     the count of the places it takes back (4) and
//!                     those places
//!    3  pin released  the pin's id (8), the count of the places it frees
//!                     (4) and those places
//! ```
//!
//! The lists of a write-back record, and the places a pin takes back or
//! frees, each in ascending order of its first field and with none of
//! those twice:
//!
//! ```text
//! pages    page number (4), place (4)     the place its image has now;
//!                                         zero where the number is given up
//! freed    place (4)                      the places it frees: none that a
//!                                         pin holds
//! adopted  page number (4), place (4)     pages that the commits it covers
//!                                         adopted from a load
//! moved    identity (5), node place (5)   every node it gave a place
//! ```

use std::{borrow::Cow, iter::FusedIterator};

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
const PIN_MADE: u8 = 2;
const PIN_RELEASED: u8 = 3;

/// The bytes of a part before the bytes of its record's body: kind,
/// flags, number.
const PART_HEAD: usize = 1 + 1 + 4;
const LAST: u8 = 1;

/// The most bytes of a record's body that one part holds.
pub const MAX_PART_LEN: usize = RecordHeader::MAX_PAYLOAD_LEN - PART_HEAD;

/// The bytes of a write-back record's body before its lists.
const WRITE_BACK_HEAD: usize =
    Epoch::ENCODED_LEN + CommitVersion::ENCODED_LEN + Counter::ENCODED_LEN + 4 + 4 * 4;

/// The bytes of a pin before the places of its directory.
const PIN_HEAD: usize = 8 + Epoch::ENCODED_LEN + 2;

/// Appends the record of the kind `kind` whose body is `body` to `out`:
/// its parts, each with at most `limit` bytes of the body. On an error
/// `out` is as it was.
fn write_parts(kind: u8, body: &[u8], limit: usize, out: &mut Vec<u8>) -> Result<(), Error> {
    let start = out.len();
    let limit = limit.clamp(1, MAX_PART_LEN);
    let mut payload = Vec::with_capacity(PART_HEAD + body.len().min(limit));
    let last = body.len().saturating_sub(1) / limit;
    let mut written = Ok(());
    // A record has a part even where its body has no byte, which no body
    // of these records is.
    for (number, chunk) in body.chunks(limit).enumerate() {
        let Ok(part) = u32::try_from(number) else {
            written = Err(Error::Body(Fault::TooMany));
            break;
        };
        payload.clear();
        payload.extend_from_slice(&[kind, if number == last { LAST } else { 0 }]);
        payload.extend_from_slice(&part.to_le_bytes());
        payload.extend_from_slice(chunk);
        written = write_record(&payload, out).map_err(Error::Frame);
        if written.is_err() {
            break;
        }
    }
    if written.is_err() {
        out.truncate(start);
    }
    written
}

/// Appends the places `places` behind their count, or says why they are
/// no list.
fn put_places(places: &[Place], out: &mut Vec<u8>) -> Result<(), Fault> {
    let count = u32::try_from(places.len()).map_err(|_| Fault::TooMany)?;
    out.extend_from_slice(&count.to_le_bytes());
    List::encode(places, out)
}

/// Reads a count and that many places, which ascend.
fn places<'a>(fields: &mut Fields<'a>) -> Result<List<'a, Place>, Fault> {
    let count = fields.u32()? as usize;
    List::new(fields.take(count.saturating_mul(Place::LEN))?)
}

/// A pin as its writer gives it: what a checkpoint holds of the store it
/// was made from. Its id is never zero.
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
            if id == 0 {
                return Err(Fault::NoPin);
            }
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
        if pins.iter().any(|pin| pin.id == 0) {
            return Err(Fault::NoPin);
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
    /// Each page it wrote, with its new place, and each number it gave up,
    /// with no place.
    pub pages: &'a [PagePlace],
    /// The places it frees. A place that a pin holds is not among them.
    pub freed: &'a [Place],
    /// The pages that the commits it covers adopted from a load.
    pub adopted: &'a [Adopted],
    /// Every node it gave a place: its first, or a new one.
    pub moved: &'a [Moved],
}

impl WriteBackParts<'_> {
    /// Appends the record to `out`, in the frames of its parts.
    ///
    /// A list that does not ascend is refused. On an error `out` is as it
    /// was.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.write_with_limit(MAX_PART_LEN, out)
    }

    /// As [`Self::write`], with parts of at most `limit` bytes of the
    /// body: for the tests of a record of several parts.
    pub(crate) fn write_with_limit(&self, limit: usize, out: &mut Vec<u8>) -> Result<(), Error> {
        let count = |len: usize| u32::try_from(len).map_err(|_| Error::Body(Fault::TooMany));
        let mut body = Vec::with_capacity(
            WRITE_BACK_HEAD
                + PagePlace::LEN * (self.pages.len() + self.adopted.len())
                + Place::LEN * self.freed.len()
                + Moved::LEN * self.moved.len(),
        );
        body.extend_from_slice(&self.epoch.encode());
        body.extend_from_slice(&self.covers.encode());
        body.extend_from_slice(&self.counter.encode());
        body.extend_from_slice(&PageNumber::encode_optional(self.flat_root));
        for len in [
            self.pages.len(),
            self.freed.len(),
            self.adopted.len(),
            self.moved.len(),
        ] {
            body.extend_from_slice(&count(len)?.to_le_bytes());
        }
        List::encode(self.pages, &mut body).map_err(Error::Body)?;
        List::encode(self.freed, &mut body).map_err(Error::Body)?;
        List::encode(self.adopted, &mut body).map_err(Error::Body)?;
        List::encode(self.moved, &mut body).map_err(Error::Body)?;
        write_parts(WRITE_BACK, &body, limit, out)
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
}

impl<'a> WriteBack<'a> {
    fn read(fields: &mut Fields<'a>) -> Result<Self, Fault> {
        let epoch = Epoch::decode(*fields.array()?);
        let covers =
            CommitVersion::new(u64::from_le_bytes(*fields.array()?)).ok_or(Fault::NoVersion)?;
        let counter = Counter::decode(*fields.array()?);
        let flat_root = PageNumber::decode(*fields.array()?);
        let mut counts = [0usize; 4];
        for count in &mut counts {
            *count = fields.u32()? as usize;
        }
        let mut list = |len: usize, width: usize| fields.take(len.saturating_mul(width));
        Ok(Self {
            epoch,
            covers,
            counter,
            flat_root,
            pages: List::new(list(counts[0], PagePlace::LEN)?)?,
            freed: List::new(list(counts[1], Place::LEN)?)?,
            adopted: List::new(list(counts[2], Adopted::LEN)?)?,
            moved: List::new(list(counts[3], Moved::LEN)?)?,
        })
    }
}

/// The record of a pin that is made, as its writer gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinMadeParts<'a> {
    /// The pin: its id, the epoch of the view it holds, and the places of
    /// the directory pages of that view's table.
    pub pin: PinParts<'a>,
    /// The places it takes back: those that a write-back after its epoch
    /// has recorded as freed and that its table still names.
    pub taken_back: &'a [Place],
}

impl PinMadeParts<'_> {
    /// Appends the record to `out`, in the frames of its parts. On an
    /// error `out` is as it was.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.write_with_limit(MAX_PART_LEN, out)
    }

    /// As [`Self::write`], with parts of at most `limit` bytes of the
    /// body.
    pub(crate) fn write_with_limit(&self, limit: usize, out: &mut Vec<u8>) -> Result<(), Error> {
        let mut body = Vec::new();
        Pins::encode(&[self.pin], &mut body).map_err(Error::Body)?;
        put_places(self.taken_back, &mut body).map_err(Error::Body)?;
        write_parts(PIN_MADE, &body, limit, out)
    }
}

/// The record of a pin that was made, read where it lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinMade<'a> {
    /// The pin.
    pub pin: Pin<'a>,
    /// The places it takes back.
    pub taken_back: List<'a, Place>,
}

/// The record of a pin that was released, read where it lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinReleased<'a> {
    /// The pin's id.
    pub id: u64,
    /// The places it frees: those that nothing else holds.
    pub freed: List<'a, Place>,
}

/// A record of the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Record<'a> {
    /// A write-back that was made durable.
    WriteBack(WriteBack<'a>),
    /// A pin was made: the places its table names are held.
    PinMade(PinMade<'a>),
    /// A pin was released: what it alone held is free.
    PinReleased(PinReleased<'a>),
}

impl<'a> Record<'a> {
    /// Reads the record of the kind `kind` from its body.
    pub fn decode(kind: u8, body: &'a [u8]) -> Result<Self, Error> {
        let mut fields = Fields::new(body);
        let record = match kind {
            WRITE_BACK => WriteBack::read(&mut fields).map(Self::WriteBack),
            PIN_MADE => (|| {
                let pins = Pins::read(&mut fields, 1)?;
                let pin = pins.iter().next().ok_or(Fault::Cut)?;
                Ok(Self::PinMade(PinMade {
                    pin,
                    taken_back: places(&mut fields)?,
                }))
            })(),
            PIN_RELEASED => (|| {
                let id = u64::from_le_bytes(*fields.array()?);
                if id == 0 {
                    return Err(Fault::NoPin);
                }
                Ok(Self::PinReleased(PinReleased {
                    id,
                    freed: places(&mut fields)?,
                }))
            })(),
            _ => Err(Fault::RecordKind),
        };
        match record {
            Ok(_) if !fields.is_empty() => Err(Error::Body(Fault::Trailing)),
            Ok(record) => Ok(record),
            Err(fault) => Err(Error::Body(fault)),
        }
    }
}

/// Appends the record that releases the pin `id` and frees `freed` to
/// `out`, in the frames of its parts. On an error `out` is as it was.
pub fn write_pin_released(id: u64, freed: &[Place], out: &mut Vec<u8>) -> Result<(), Error> {
    write_pin_released_with_limit(id, freed, MAX_PART_LEN, out)
}

/// As [`write_pin_released`], with parts of at most `limit` bytes of the
/// body.
pub(crate) fn write_pin_released_with_limit(
    id: u64,
    freed: &[Place],
    limit: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    if id == 0 {
        return Err(Error::Body(Fault::NoPin));
    }
    let mut body = id.to_le_bytes().to_vec();
    put_places(freed, &mut body).map_err(Error::Body)?;
    write_parts(PIN_RELEASED, &body, limit, out)
}

/// A record of the journal as a scan gives it: its kind and its body,
/// which lies in the file where the record is one part and was joined
/// from its parts where it is several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framed<'a> {
    kind: u8,
    body: Cow<'a, [u8]>,
    parts: u32,
}

impl Framed<'_> {
    /// The record. It was read once when the scan gave it.
    pub fn record(&self) -> Result<Record<'_>, Error> {
        Record::decode(self.kind, &self.body)
    }

    /// How many parts the record has in its file.
    pub const fn parts(&self) -> u32 {
        self.parts
    }
}

/// Reads the record that begins at the front of `bytes`, all its parts,
/// and answers it with the bytes it takes.
fn read_framed(bytes: &[u8]) -> Result<(Framed<'_>, usize), Error> {
    let body = |fault| Error::Body(fault);
    let mut rest = bytes;
    let mut first: Option<(u8, &[u8])> = None;
    let mut joined: Option<Vec<u8>> = None;
    let mut number = 0u32;
    loop {
        let (payload, behind) =
            read_record(rest, RecordHeader::MAX_PAYLOAD_LEN).map_err(Error::Frame)?;
        rest = behind;
        let (head, chunk) = (payload.split_first_chunk::<PART_HEAD>()).ok_or(body(Fault::Cut))?;
        let [kind, flags, a, b, c, d] = *head;
        if flags & !LAST != 0 {
            return Err(body(Fault::Reserved));
        }
        if u32::from_le_bytes([a, b, c, d]) != number {
            return Err(body(Fault::Order));
        }
        if chunk.is_empty() {
            return Err(body(Fault::Empty));
        }
        match first {
            None => first = Some((kind, chunk)),
            Some((of_the_first, _)) if of_the_first != kind => {
                return Err(body(Fault::RecordKind));
            }
            Some((_, front)) => {
                (joined.get_or_insert_with(|| front.to_vec())).extend_from_slice(chunk)
            }
        }
        if flags & LAST != 0 {
            let framed = Framed {
                kind,
                body: match joined {
                    Some(joined) => Cow::Owned(joined),
                    None => Cow::Borrowed(chunk),
                },
                parts: number + 1,
            };
            framed.record()?;
            return Ok((framed, bytes.len() - rest.len()));
        }
        number = number.checked_add(1).ok_or(body(Fault::TooMany))?;
    }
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

impl Scan<'_> {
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
    type Item = (u64, Framed<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended.is_some() || self.at >= self.file.len() {
            return None;
        }
        match read_framed(&self.file[self.at..]) {
            Ok((framed, len)) => {
                let at = self.at as u64;
                self.at += len;
                Some((at, framed))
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
