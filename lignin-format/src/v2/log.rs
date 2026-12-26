//! The log of the new store: its files, the groups of its commits and
//! their entries.
//!
//! See `docs/lignindb/v2-log.md`.
//!
//! A log file is its file header, a start record, and then commit groups,
//! each one or more group parts. The start record, the group part and the
//! frame of both are those of the store before (`docs/lignindb/log-format.md`,
//! 4.1 and 4.4), byte for byte:
//!
//! ```text
//! code  record      payload after the kind byte
//!    1  start       base (8), after (8)
//!    4  group part  flags (1), version (8), part (4), length of the
//!                   entries (4), entries
//! ```
//!
//! The entries are the new store's. An entry is one byte, its kind, and
//! then:
//!
//! ```text
//! code  entry        after the kind byte
//!   16  counter      the identity counter (5)
//!   17  merk         generation (5): a Merk that an element or a drop
//!                    record hosts
//!   18  record       identity (5), place (5), flags (1), the record
//!   19  change       identity (5), place (5), mask (1), what it names
//!   20  removed      identity (5), place (5), key length (1), key
//!   21  value bytes  length (4), bytes
//!   22  flat put     flags (1), key length (2), key, the value
//!   23  flat remove  key length (2), key
//!   24  adopted      page number (4), place (4)
//!   25  namespace    tree type (1), flags (1), columns (1), prefix (32),
//!                    generation (5), and the root where the flags say
//!                    so: identity (5), place (5)
//!   26  drop record  as a namespace
//!   27  merk         generation (5): the base Merk
//!   28  merk         generation (5), prefix (32): another Merk that
//!                    nothing hosts
//! ```
//!
//! The key of a flat put and of a flat remove is a key of the flat tree
//! (`v2::rows`), whole. The entry of a namespace and a drop record are put
//! by the entries 25 and 26, which name the root by its identity, and
//! never by a flat put; a flat remove removes any row.

use std::iter::FusedIterator;

use super::{
    error::{Error, Fault},
    file::{FileHeader, FileKind},
    ids::{Counter, Identity, NodePlace},
    list::Adopted,
    page::Fields,
};
use crate::{
    checksum::Checksum,
    header::{read_record, write_record, RecordHeader},
    ids::CommitVersion,
};

mod entry;

pub use entry::{
    Change, Entry, LogHosting, LogLink, LogMerk, LogMerks, LogNamespace, LogRecord, LogUnhosted,
    LogValue, MerkEntry, Prefix,
};

const START: u8 = 1;
const PART: u8 = 4;
const START_PAYLOAD_LEN: usize = 1 + 8 + 8;
const PART_FIELDS_LEN: usize = 1 + 1 + CommitVersion::ENCODED_LEN + 4 + 4;
const PART_HEADER_LEN: usize = RecordHeader::ENCODED_LEN + PART_FIELDS_LEN;
const FLAGS_AT: usize = RecordHeader::ENCODED_LEN + 1;
const ENTRIES_LEN_AT: usize = PART_HEADER_LEN - 4;
const LAST: u8 = 1;

/// The most bytes of entries a group part holds.
pub const MAX_ENTRIES_LEN: usize = RecordHeader::MAX_PAYLOAD_LEN - PART_FIELDS_LEN;

/// The offset of the first group of a log file: behind the file header and
/// the start record.
pub const FIRST_ITEM_OFFSET: u64 =
    (FileHeader::ENCODED_LEN + RecordHeader::ENCODED_LEN + START_PAYLOAD_LEN) as u64;

/// The largest address a byte of the log has.
pub const MAX_LOG_OFFSET: u64 = i64::MAX as u64;

/// The start record of a log file: where the file begins in the log, and
/// which commit it comes after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogStart {
    /// The address in the log of the file's first byte.
    pub base: u64,
    /// The version of the last commit before the file: the first group in
    /// it has the next one.
    pub after: CommitVersion,
}

impl LogStart {
    /// The start record of the first log file of a store.
    pub const FIRST: Self = Self {
        base: 0,
        after: CommitVersion::EMPTY,
    };
}

/// Appends the header and the start record of the log file `header` to
/// `out`.
pub fn write_file_start(
    header: &FileHeader,
    start: &LogStart,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    if header.kind() != FileKind::Log {
        return Err(Error::WrongFileKind {
            found: header.kind(),
            expected: FileKind::Log,
        });
    }
    if start.base > MAX_LOG_OFFSET {
        return Err(Error::Body(Fault::Position));
    }
    let mut payload = [START; START_PAYLOAD_LEN];
    payload[1..9].copy_from_slice(&start.base.to_le_bytes());
    payload[9..].copy_from_slice(&start.after.encode());
    out.extend_from_slice(&header.encode());
    write_record(&payload, out).map_err(Error::Frame)
}

/// Writes the group of one commit to the end of a byte string: its
/// entries, cut into parts where one part cannot hold them.
///
/// The group is in the byte string once [`Self::finish`] has returned. A
/// writer that is dropped before that, or one of whose entries was
/// refused, takes its bytes off the byte string again.
#[derive(Debug)]
pub struct GroupWriter<'o> {
    out: &'o mut Vec<u8>,
    start: usize,
    version: CommitVersion,
    limit: usize,
    part: u32,
    part_at: usize,
    in_merk: bool,
    failed: Option<Error>,
    finished: bool,
}

impl Drop for GroupWriter<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.out.truncate(self.start);
        }
    }
}

impl<'o> GroupWriter<'o> {
    /// Starts the group of the commit `version` at the end of `out`. Its
    /// first entry is the identity counter after the commit.
    pub fn new(version: CommitVersion, counter: Counter, out: &'o mut Vec<u8>) -> Self {
        Self::with_limit(version, counter, out, MAX_ENTRIES_LEN)
    }

    /// As [`Self::new`], with parts of at most `limit` bytes of entries:
    /// for the tests of what happens where a part ends.
    pub(crate) fn with_limit(
        version: CommitVersion,
        counter: Counter,
        out: &'o mut Vec<u8>,
        limit: usize,
    ) -> Self {
        let mut writer = Self {
            start: out.len(),
            part_at: out.len(),
            out,
            version,
            limit: limit.min(MAX_ENTRIES_LEN),
            part: 0,
            in_merk: false,
            failed: None,
            finished: false,
        };
        writer.open_part();
        let written = match version == CommitVersion::EMPTY {
            true => Err(Error::Body(Fault::NoVersion)),
            false => writer.entry(&Entry::Counter(counter)),
        };
        let _ = writer.guard(written);
        writer
    }

    /// Bytes of the group so far.
    pub fn encoded_len(&self) -> usize {
        self.out.len() - self.start
    }

    fn open_part(&mut self) {
        self.part_at = self.out.len();
        self.out.extend_from_slice(&[0; RecordHeader::ENCODED_LEN]);
        self.out.extend_from_slice(&[PART, 0]);
        self.out.extend_from_slice(&self.version.encode());
        self.out.extend_from_slice(&self.part.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]);
    }

    /// Bytes of entries in the part that is being filled.
    fn entries_len(&self) -> usize {
        self.out.len() - self.part_at - PART_HEADER_LEN
    }

    fn close_part(&mut self, last: bool) {
        let at = self.part_at;
        let entries_len = (self.entries_len() as u32).to_le_bytes();
        self.out[at + FLAGS_AT] = if last { LAST } else { 0 };
        self.out[at + ENTRIES_LEN_AT..at + PART_HEADER_LEN].copy_from_slice(&entries_len);
        let payload = &self.out[at + RecordHeader::ENCODED_LEN..];
        let payload_len = (payload.len() as u32).to_le_bytes();
        let checksum = Checksum::of(&[&payload_len, payload]).encode();
        self.out[at..at + 4].copy_from_slice(&payload_len);
        self.out[at + 4..at + RecordHeader::ENCODED_LEN].copy_from_slice(&checksum);
    }

    /// Ends the part that is being filled and begins the next.
    fn next_part(&mut self) -> Result<(), Error> {
        let next = (self.part.checked_add(1)).ok_or(Error::Body(Fault::TooMany))?;
        self.close_part(false);
        self.part = next;
        self.open_part();
        Ok(())
    }

    /// Makes the entry that was written at `at` the last of the part that
    /// is being filled, or the first of the next part where that one has
    /// no room for it.
    ///
    /// `false` for an entry that is longer than a part may be: its bytes
    /// are taken off again, and the part that is being filled is empty.
    fn fit(&mut self, at: usize) -> Result<bool, Error> {
        if self.entries_len() <= self.limit {
            return Ok(true);
        }
        let whole = self.out.len() - at <= self.limit;
        let entry = match whole {
            true => self.out.split_off(at),
            false => Vec::new(),
        };
        self.out.truncate(at);
        if self.entries_len() != 0 {
            self.next_part()?;
        }
        self.out.extend_from_slice(&entry);
        Ok(whole)
    }

    /// Appends one entry that states no value.
    fn entry(&mut self, entry: &Entry<'_>) -> Result<(), Error> {
        let at = self.out.len();
        entry.write(self.out).map_err(Error::Body)?;
        match self.fit(at)? {
            true => Ok(()),
            false => Err(Error::Body(Fault::TooMany)),
        }
    }

    /// Appends the entry that `make` makes of the bytes of `value` that the
    /// entry itself holds. Those are all, unless the entry would be longer
    /// than a part may be: the rest follows then in entries of value bytes,
    /// each the first of a part.
    fn valued<'v>(
        &mut self,
        value: &'v [u8],
        make: impl Fn(LogValue<'v>) -> Entry<'v>,
    ) -> Result<(), Error> {
        let body = Error::Body;
        let len = u32::try_from(value.len()).map_err(|_| body(Fault::ValueLength))?;
        let at = self.out.len();
        make(LogValue::whole(value)).write(self.out).map_err(body)?;
        if self.fit(at)? {
            return Ok(());
        }
        // The entry without a byte of the value says how many it has room
        // for.
        let at = self.out.len();
        let head = make(LogValue::Stated { len, here: &[] });
        head.write(self.out).map_err(body)?;
        let room = (self.limit + at).checked_sub(self.out.len());
        self.out.truncate(at);
        let room = room.ok_or(body(Fault::TooMany))?;
        let (here, mut rest) = value.split_at(room.min(value.len()));
        let first = make(LogValue::Stated { len, here });
        first.write(self.out).map_err(body)?;
        // A part that has room for the fields of an entry that states a
        // value has room for a byte of a value behind five bytes.
        let room = self.limit.saturating_sub(Entry::VALUE_BYTES_HEAD).max(1);
        while !rest.is_empty() {
            self.next_part()?;
            let (bytes, behind) = rest.split_at(room.min(rest.len()));
            (Entry::ValueBytes(bytes).write(self.out)).map_err(body)?;
            rest = behind;
        }
        Ok(())
    }

    /// Keeps the first refusal: a group with a refused entry is not
    /// written.
    fn guard(&mut self, written: Result<(), Error>) -> Result<(), Error> {
        if let (None, Err(error)) = (self.failed, written) {
            self.failed = Some(error);
        }
        written
    }

    fn node(&mut self, entry: &Entry<'_>) -> Result<(), Error> {
        let written = match self.in_merk {
            true => self.entry(entry),
            false => Err(Error::Body(Fault::EntryOrder)),
        };
        self.guard(written)
    }

    /// Names the Merk of the node entries that follow, as what it is after
    /// this commit.
    pub fn merk(&mut self, merk: MerkEntry<'_>) -> Result<(), Error> {
        self.in_merk = true;
        let written = self.entry(&Entry::Merk(merk));
        self.guard(written)
    }

    /// The whole record of a node of the Merk that was named last.
    ///
    /// A value that the record states is given whole: `here` holds every
    /// byte of it.
    pub fn record(&mut self, record: &LogRecord<'_>) -> Result<(), Error> {
        let LogValue::Stated { len, here } = record.value else {
            return self.node(&Entry::Record(*record));
        };
        let written = if !self.in_merk {
            Err(Error::Body(Fault::EntryOrder))
        } else if here.len() as u64 != u64::from(len) {
            Err(Error::Body(Fault::ValueLength))
        } else {
            self.valued(here, |value| Entry::Record(LogRecord { value, ..*record }))
        };
        self.guard(written)
    }

    /// What the commit changed of a node of the Merk that was named last,
    /// whose record it did not write whole: its hashes only, or an edit of
    /// its record.
    pub fn change(&mut self, change: &Change<'_>) -> Result<(), Error> {
        self.node(&Entry::Change(*change))
    }

    /// A node of the Merk that was named last was removed.
    pub fn removed(
        &mut self,
        identity: Identity,
        hint: Option<NodePlace>,
        key: &[u8],
    ) -> Result<(), Error> {
        self.node(&Entry::Removed {
            identity,
            hint,
            key,
        })
    }

    /// The row of the flat tree with the key `key` was written with the
    /// value `value`: a flat record, a mark, a bound or a prefix of the
    /// fringe.
    pub fn flat_put(&mut self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        let written = self.valued(value, |value| Entry::FlatPut { key, value });
        self.guard(written)
    }

    /// The row of the flat tree with the key `key` was removed.
    pub fn flat_remove(&mut self, key: &[u8]) -> Result<(), Error> {
        let written = self.entry(&Entry::FlatRemove(key));
        self.guard(written)
    }

    /// The entry of a namespace was written.
    pub fn namespace(&mut self, entry: &LogNamespace<'_>) -> Result<(), Error> {
        let written = self.entry(&Entry::Namespace(*entry));
        self.guard(written)
    }

    /// A drop record was written.
    pub fn dropped(&mut self, record: &LogNamespace<'_>) -> Result<(), Error> {
        let written = self.entry(&Entry::Dropped(*record));
        self.guard(written)
    }

    /// The commit adopted a page that a load wrote.
    pub fn adopted(&mut self, adopted: Adopted) -> Result<(), Error> {
        let written = self.entry(&Entry::Adopted(adopted));
        self.guard(written)
    }

    /// Ends the group and answers how many bytes it took.
    ///
    /// A group one of whose entries was refused is not written, and the
    /// first refusal is the answer.
    pub fn finish(mut self) -> Result<usize, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        self.close_part(true);
        self.finished = true;
        Ok(self.encoded_len())
    }
}

/// The fields of a group part before its entries, and its entries.
struct Part<'a> {
    last: bool,
    version: CommitVersion,
    part: u32,
    entries: &'a [u8],
}

fn read_part(payload: &[u8]) -> Result<Part<'_>, Fault> {
    let mut fields = Fields::new(payload);
    if fields.byte()? != PART {
        return Err(Fault::RecordKind);
    }
    let flags = fields.byte()?;
    if flags & !LAST != 0 {
        return Err(Fault::Reserved);
    }
    let version =
        CommitVersion::new(u64::from_le_bytes(*fields.array()?)).ok_or(Fault::NoVersion)?;
    let part = fields.u32()?;
    let len = fields.u32()? as usize;
    let entries = fields.rest();
    // The part says how long its entries are, apart from what its frame
    // says: a frame whose length was changed is found out.
    match len.cmp(&entries.len()) {
        std::cmp::Ordering::Less => Err(Fault::Trailing),
        std::cmp::Ordering::Greater => Err(Fault::Cut),
        std::cmp::Ordering::Equal => Ok(Part {
            last: flags & LAST != 0,
            version,
            part,
            entries,
        }),
    }
}

/// The group of one commit, read where it lies. It was read whole and
/// held to its rules when the scan gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group<'a> {
    version: CommitVersion,
    counter: Counter,
    records: &'a [u8],
}

impl<'a> Group<'a> {
    /// The version of the commit.
    pub const fn version(&self) -> CommitVersion {
        self.version
    }

    /// The identity counter after the commit.
    pub const fn counter(&self) -> Counter {
        self.counter
    }

    /// The bytes the group takes in its file.
    pub const fn encoded_len(&self) -> usize {
        self.records.len()
    }

    /// The entries of the group, in their order, through all its parts.
    pub fn entries(&self) -> Entries<'a> {
        Entries {
            records: self.records,
            entries: Fields::new(&[]),
        }
    }
}

/// The entries of a group, through all its parts.
#[derive(Clone, Copy)]
pub struct Entries<'a> {
    records: &'a [u8],
    entries: Fields<'a>,
}

impl<'a> Iterator for Entries<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Entry<'a>> {
        // The group was read whole and its checksums were held when the
        // scan gave it: a part is taken by its length here.
        while self.entries.is_empty() {
            let (len, rest) = self.records.split_first_chunk::<4>()?;
            let (part, rest) = rest.split_at_checked(4 + u32::from_le_bytes(*len) as usize)?;
            self.records = rest;
            self.entries = Fields::new(part.get(4 + PART_FIELDS_LEN..)?);
        }
        Entry::read(&mut self.entries).ok()
    }
}

impl FusedIterator for Entries<'_> {}

/// Reads the group that begins at the front of `bytes`, which is to have
/// the version `version`, and answers it with how many bytes it took.
fn read_group(bytes: &[u8], version: CommitVersion) -> Result<Group<'_>, Error> {
    let body = |fault| Error::Body(fault);
    let mut rest = bytes;
    let mut counter = None;
    // What the entries so far leave to be said: whether a Merk was named,
    // and how many bytes of a value are still to come.
    let (mut in_merk, mut missing) = (false, 0u32);
    let mut number = 0u32;
    loop {
        let (payload, behind) =
            read_record(rest, RecordHeader::MAX_PAYLOAD_LEN).map_err(Error::Frame)?;
        rest = behind;
        let part = read_part(payload).map_err(body)?;
        if part.version != version {
            return Err(body(Fault::Version));
        }
        if part.part != number {
            return Err(body(Fault::Order));
        }
        let mut entries = Fields::new(part.entries);
        if entries.is_empty() {
            return Err(body(Fault::Empty));
        }
        while !entries.is_empty() {
            let entry = Entry::read(&mut entries).map_err(body)?;
            // The counter comes first and only there; the bytes of a value
            // follow the entry that states it, and nothing else does.
            let in_order = match entry {
                Entry::Counter(first) => counter.replace(first).is_none(),
                _ if counter.is_none() => false,
                Entry::ValueBytes(bytes) => {
                    let len = bytes.len() as u32;
                    let follows = missing >= len;
                    missing = missing.saturating_sub(len);
                    follows
                }
                _ if missing != 0 => false,
                Entry::Merk(_) => {
                    in_merk = true;
                    true
                }
                Entry::Record(_) | Entry::Change(_) | Entry::Removed { .. } => in_merk,
                Entry::FlatPut { .. }
                | Entry::FlatRemove(_)
                | Entry::Adopted(_)
                | Entry::Namespace(_)
                | Entry::Dropped(_) => true,
            };
            if !in_order {
                return Err(body(Fault::EntryOrder));
            }
            missing += entry.missing();
        }
        if part.last {
            let Some(counter) = counter.filter(|_| missing == 0) else {
                return Err(body(Fault::ValueLength));
            };
            return Ok(Group {
                version,
                counter,
                records: &bytes[..bytes.len() - rest.len()],
            });
        }
        number = number.checked_add(1).ok_or(body(Fault::TooMany))?;
    }
}

/// The groups of a log file, from its start, with where each begins.
///
/// The scan ends at the first group that is not whole or not valid: a
/// group counts whole or not at all, and what lies behind the last whole
/// one is no part of the log.
#[derive(Debug, Clone)]
pub struct Scan<'a> {
    file: &'a [u8],
    at: usize,
    after: CommitVersion,
    ended: Option<Error>,
}

/// Reads the header and the start record of a log file and gives the scan
/// of its groups.
pub fn scan(file: &[u8]) -> Result<(FileHeader, LogStart, Scan<'_>), Error> {
    let header = FileHeader::decode_as(file, FileKind::Log)?;
    let (payload, _) =
        read_record(&file[FileHeader::ENCODED_LEN..], START_PAYLOAD_LEN).map_err(Error::Frame)?;
    let mut fields = Fields::new(payload);
    let read = (|| {
        if fields.byte()? != START {
            return Err(Fault::RecordKind);
        }
        let base = u64::from_le_bytes(*fields.array()?);
        let after =
            CommitVersion::new(u64::from_le_bytes(*fields.array()?)).ok_or(Fault::NoVersion)?;
        if base > MAX_LOG_OFFSET {
            return Err(Fault::Position);
        }
        Ok(LogStart { base, after })
    })();
    let start = read.map_err(Error::Body)?;
    if !fields.is_empty() {
        return Err(Error::Body(Fault::Trailing));
    }
    Ok((
        header,
        start,
        Scan {
            file,
            at: FIRST_ITEM_OFFSET as usize,
            after: start.after,
            ended: None,
        },
    ))
}

impl Scan<'_> {
    /// The length of the file's valid part: where the group that the scan
    /// reads next begins, or after the scan's end, where the first group
    /// begins that is none.
    pub const fn valid_len(&self) -> u64 {
        self.at as u64
    }

    /// The version of the last group the scan gave, or of the commit the
    /// file comes after.
    pub const fn version(&self) -> CommitVersion {
        self.after
    }

    /// Why the scan ended before the end of the file, once it has ended:
    /// `None` for a file that ends with a whole group.
    pub const fn failure(&self) -> Option<Error> {
        self.ended
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = (u64, Group<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended.is_some() || self.at >= self.file.len() {
            return None;
        }
        let read = match self.after.next() {
            Some(version) => read_group(&self.file[self.at..], version),
            None => Err(Error::Body(Fault::Version)),
        };
        match read {
            Ok(group) => {
                let at = self.at as u64;
                self.at += group.encoded_len();
                self.after = group.version();
                Some((at, group))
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
