//! The typed error every decoder and builder of the new store's formats
//! returns.

use std::fmt;

use super::{file::FileKind, page::PageKind};
use crate::error::FormatError;

/// Why bytes are not a page of the new store, or why a page cannot be
/// built.
///
/// No decoder panics on any bytes. It returns one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The bytes are not one page long: an image that was cut, or more than
    /// one image.
    PageLength {
        /// The number of bytes given.
        len: usize,
    },
    /// The stored checksum does not match the image at this place. The
    /// image is torn or damaged, or it is the image of another place.
    Checksum {
        /// The checksum read from the image, in its stored (masked) form.
        stored: u32,
        /// The checksum of the image's bytes at the place it was read
        /// from, in the same form.
        computed: u32,
    },
    /// The first byte is a page kind of the store before this one, whose
    /// pages this format does not read.
    OldPageKind {
        /// The code found.
        code: u8,
    },
    /// The first byte is a page kind that is withdrawn: 17 or 18, under
    /// which a value page was written whose entries hold no length of
    /// Merk's record. This format does not read such a page.
    WithdrawnPageKind {
        /// The code found.
        code: u8,
    },
    /// The first byte is no page kind.
    UnknownPageKind {
        /// The code found.
        code: u8,
    },
    /// The image is a page of another kind than the one asked for.
    WrongPageKind {
        /// The kind of the image.
        found: PageKind,
        /// The kind that was asked for.
        expected: PageKind,
    },
    /// The image holds another number than the one it was asked for by: a
    /// table entry names the image of another page.
    WrongNumber {
        /// The number in the image.
        found: u32,
        /// The number that was asked for.
        expected: u32,
    },
    /// The page's header or its layout is not valid.
    Page(Fault),
    /// A record of a spine page, or an entry of a value page, is not
    /// valid, or cannot be encoded.
    Record {
        /// The record's slot, or the entry's position.
        at: u8,
        /// What is wrong with it.
        fault: Fault,
    },
    /// An entry of a flat page is not valid, or cannot be encoded.
    Entry {
        /// The entry's position in its page.
        at: u16,
        /// What is wrong with it.
        fault: Fault,
    },
    /// The page has no room for what was given to its builder. Nothing was
    /// added.
    PageFull,
    /// A record of the journal or of the manifest, or an entry of a group
    /// of the log, is not valid or cannot be written.
    Body(Fault),
    /// The bytes are not the file header or the framed record they were
    /// read as: they are cut, begin with another magic, fail their
    /// checksum, or state a length that no record has.
    Frame(FormatError),
    /// The file is of the store before this one. Such a store is not
    /// converted and not read: it is refused before anything is created
    /// or changed.
    OldStore,
    /// The file is of a format version that this build does not know.
    UnknownVersion {
        /// The version found.
        version: u16,
    },
    /// The file header holds a kind that no file of this store has.
    UnknownFileKind {
        /// The code found.
        code: u16,
    },
    /// The file is of another kind than the one asked for.
    WrongFileKind {
        /// The kind of the file.
        found: FileKind,
        /// The kind that was asked for.
        expected: FileKind,
    },
    /// The sequence of a file header is none its kind has: the manifest
    /// has zero, a page file a number from 1 to 63, a file of the log or
    /// of the journal a file id.
    FileNumber {
        /// The kind of the file.
        kind: FileKind,
        /// The sequence found.
        sequence: u32,
    },
}

/// What is wrong with a page, a record or an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A page, a part of a group or an entry with no record, entry or
    /// byte, which is never written.
    Empty,
    /// More records, entries or bytes than one page, one list or one part
    /// of a group holds, or more parts than a group has.
    TooMany,
    /// A reserved byte or bit is not zero.
    Reserved,
    /// The directory names a place outside the page's bodies, or bodies
    /// that are not in the directory's order.
    Offset,
    /// The last slot of the directory is free: a directory ends with a
    /// record.
    FreeLastSlot,
    /// Bytes between the directory and the bodies, or behind what a page
    /// holds, are not zero.
    Padding,
    /// A slot or a position that was given before, or one below it, or a
    /// part of a group with another number than the one after the part
    /// before it.
    Order,
    /// The bytes end before the record does.
    Cut,
    /// Bytes are left behind the record's last field.
    Trailing,
    /// A link's form is none of "no link", "this page" and "another page".
    LinkForm,
    /// A link in the form for another page names the page it stands in,
    /// or the builder was given a link to the record itself.
    OwnPage,
    /// A field that names a page holds no page number.
    NoPage,
    /// A field that names a slot holds the byte that is no slot.
    NoSlot,
    /// A link or a root names a slot of its own page that holds no record,
    /// or the record it stands in.
    NoRecord,
    /// The identity field holds no identity.
    NoIdentity,
    /// The generation field holds no generation.
    NoGeneration,
    /// The heights of a link are not in their one form.
    Heights,
    /// A feature and aggregates that have the short form are written out,
    /// or the builder was given a link whose aggregate is longer than 255
    /// bytes, or a feature that is.
    Features,
    /// A value hash is left out of a record whose value is not in it.
    ValueHash,
    /// The hosting byte is zero, counts more than four Merks, sets a flag
    /// of a Merk it does not count, or says both that the node hosts and
    /// that something hangs under an element that is no tree.
    Hosting,
    /// A hosted Merk's flags have a bit that means nothing, or say that
    /// the root lies in another page where there is no root. In the entry
    /// of a namespace: it says what a host says of its Merk though an
    /// element hosts the Merk, or a drop record says that an element
    /// hosts what it holds.
    HostedFlags,
    /// A value in the record that is longer than a record may hold, or a
    /// value outside the record that is short enough to lie in it. In the
    /// log: a value whose bytes, in its entry and behind it, are not as
    /// many as its length says.
    ValueLength,
    /// A length that is not in its shortest form, or is more than 32 bits.
    Varint,
    /// A key of more than 255 bytes, or the key of a flat record of more
    /// than 65,535.
    KeyLength,
    /// The list of a long value's pages is empty, or does not agree with
    /// the value's length.
    LongList,
    /// The level of an index page is neither 1 nor 2, or a flat page's
    /// level is not its kind's: zero in a leaf, one or more in a branch.
    Level,
    /// A place field that names no file or no index in its file.
    Place,
    /// A page names itself as the next page or as the page before.
    SelfLink,
    /// The links of a page lead back to a record that was passed already.
    Cycle,
    /// Two entries of one value page have the same identity.
    Duplicate,
    /// The first byte of a record or of an entry is no kind that stands
    /// in its place: a code that this version does not give, a record of
    /// a log file of another kind than the one its place has, or a part
    /// of a record of the journal whose kind is not that of the record's
    /// first part.
    RecordKind,
    /// A field that holds a commit version holds none.
    NoVersion,
    /// The manifest states another page size than 4,096 bytes.
    PageSize,
    /// A file of the manifest has a kind, a state, a number or a length
    /// that such a file does not have, or a last file id is below a file's.
    File,
    /// A position in the log or in the journal names a file that the
    /// manifest does not list, or lies in the file's header.
    Position,
    /// A group of the log has another version than the one after the
    /// group before it.
    Version,
    /// An entry of a group stands where it may not: the counter is not the
    /// first entry or comes again, a node's entry comes before a Merk is
    /// named, or bytes of a value do not follow the entry that states it.
    EntryOrder,
    /// The length of Merk's record that a record of a spine page stores is
    /// not the one its own lengths give, or the one that an entry of a
    /// value page states is shorter than any record of its value.
    MerkLength,
    /// A field that names a pin holds zero, which is no pin's id.
    NoPin,
    /// A key that a builder of a flat page was given does not begin with
    /// the page's prefix.
    Prefix,
    /// The first byte of a key of the flat tree is no column, a field
    /// that names a line names a column that holds no records, or a flat
    /// put of the log names a row whose put is an entry of its own. In the
    /// entry of a namespace: it says that its Merk holds a record that no
    /// node links and does not name the data column, where one lies.
    Column,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageLength { len } => {
                write!(f, "an image of {len} bytes is not one page")
            }
            Self::Checksum { stored, computed } => write!(
                f,
                "checksum mismatch at this place: stored {stored:#010x}, computed {computed:#010x}"
            ),
            Self::OldPageKind { code } => {
                write!(f, "page kind {code} is a page of the store before this one")
            }
            Self::WithdrawnPageKind { code } => write!(
                f,
                "page kind {code} is withdrawn: a value page without the lengths of Merk's records"
            ),
            Self::UnknownPageKind { code } => write!(f, "unknown page kind {code}"),
            Self::WrongPageKind { found, expected } => {
                write!(f, "a {found} page where a {expected} page was asked for")
            }
            Self::WrongNumber { found, expected } => {
                write!(f, "the image holds number {found}, asked for {expected}")
            }
            Self::Page(fault) => write!(f, "page: {fault}"),
            Self::Record { at, fault } => write!(f, "record {at}: {fault}"),
            Self::Entry { at, fault } => write!(f, "entry {at}: {fault}"),
            Self::PageFull => write!(f, "the page has no room for it"),
            Self::Body(fault) => write!(f, "record: {fault}"),
            Self::Frame(error) => write!(f, "{error}"),
            Self::OldStore => write!(
                f,
                "the file is of the store before this one, which is not converted"
            ),
            Self::UnknownVersion { version } => write!(f, "unknown format version {version}"),
            Self::UnknownFileKind { code } => write!(f, "unknown file kind {code}"),
            Self::WrongFileKind { found, expected } => {
                write!(f, "a {found} file where a {expected} file was asked for")
            }
            Self::FileNumber { kind, sequence } => {
                write!(f, "a {kind} file has no sequence {sequence}")
            }
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "holds nothing",
            Self::TooMany => "more than its page, list or part holds",
            Self::Reserved => "a reserved byte or bit is not zero",
            Self::Offset => "the directory names a place outside the bodies or out of order",
            Self::FreeLastSlot => "the last slot of the directory is free",
            Self::Padding => "unused bytes are not zero",
            Self::Order => "a slot or position out of order",
            Self::Cut => "the bytes end before the record does",
            Self::Trailing => "bytes are left behind the last field",
            Self::LinkForm => "a link has no known form",
            Self::OwnPage => "a link to another page names its own page or record",
            Self::NoPage => "a page field holds no page number",
            Self::NoSlot => "a slot field holds no slot",
            Self::NoRecord => "a link names a slot of its page that holds no other record",
            Self::NoIdentity => "the identity field holds no identity",
            Self::NoGeneration => "the generation field holds no generation",
            Self::Heights => "the heights of a link are not in their one form",
            Self::Features => "a feature or aggregate is not in its one form or is too long",
            Self::ValueHash => "the value hash is left out though the value is outside the record",
            Self::Hosting => "the hosting byte is not valid",
            Self::HostedFlags => "the flags of a hosted Merk are not valid",
            Self::ValueLength => "the value's length does not fit where the value is",
            Self::Varint => "a length is not in its shortest form or over 32 bits",
            Self::KeyLength => "a key longer than its length field counts",
            Self::LongList => "the list of a long value's pages does not fit its length",
            Self::Level => "the level is none that the page's kind has",
            Self::Place => "a place field names no file or no index",
            Self::SelfLink => "a page names itself as its neighbour",
            Self::Cycle => "the links of the page lead back to a record already passed",
            Self::Duplicate => "two entries of the page have one identity",
            Self::RecordKind => {
                "the first byte is no kind that a record or an entry has in its place"
            }
            Self::NoVersion => "a field holds no commit version",
            Self::PageSize => "the page size is not 4,096 bytes",
            Self::File => "a file has a kind, a state, a number or a length it cannot have",
            Self::Position => "a position names no listed file, or lies in a file's header",
            Self::Version => "a group has another version than the one after the group before it",
            Self::EntryOrder => "an entry of a group stands where it may not",
            Self::MerkLength => "the stored length of Merk's record is not the record's own",
            Self::NoPin => "a pin field holds no pin's id",
            Self::Prefix => "a key does not begin with its page's prefix",
            Self::Column => "a column that the flat tree does not have there",
        })
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::{Error, Fault};
    use crate::{
        v2::{FileKind, PageKind},
        FormatError,
    };

    const FAULTS: [Fault; 41] = [
        Fault::Empty,
        Fault::TooMany,
        Fault::Reserved,
        Fault::Offset,
        Fault::FreeLastSlot,
        Fault::Padding,
        Fault::Order,
        Fault::Cut,
        Fault::Trailing,
        Fault::LinkForm,
        Fault::OwnPage,
        Fault::NoPage,
        Fault::NoSlot,
        Fault::NoRecord,
        Fault::NoIdentity,
        Fault::NoGeneration,
        Fault::Heights,
        Fault::Features,
        Fault::ValueHash,
        Fault::Hosting,
        Fault::HostedFlags,
        Fault::ValueLength,
        Fault::Varint,
        Fault::KeyLength,
        Fault::LongList,
        Fault::Level,
        Fault::Place,
        Fault::SelfLink,
        Fault::Cycle,
        Fault::Duplicate,
        Fault::RecordKind,
        Fault::NoVersion,
        Fault::PageSize,
        Fault::File,
        Fault::Position,
        Fault::Version,
        Fault::EntryOrder,
        Fault::MerkLength,
        Fault::NoPin,
        Fault::Prefix,
        Fault::Column,
    ];

    /// The position of a fault in [`FAULTS`]: a fault that is added has to
    /// be given one here, and so in the list.
    fn position(fault: Fault) -> usize {
        match fault {
            Fault::Empty => 0,
            Fault::TooMany => 1,
            Fault::Reserved => 2,
            Fault::Offset => 3,
            Fault::FreeLastSlot => 4,
            Fault::Padding => 5,
            Fault::Order => 6,
            Fault::Cut => 7,
            Fault::Trailing => 8,
            Fault::LinkForm => 9,
            Fault::OwnPage => 10,
            Fault::NoPage => 11,
            Fault::NoSlot => 12,
            Fault::NoRecord => 13,
            Fault::NoIdentity => 14,
            Fault::NoGeneration => 15,
            Fault::Heights => 16,
            Fault::Features => 17,
            Fault::ValueHash => 18,
            Fault::Hosting => 19,
            Fault::HostedFlags => 20,
            Fault::ValueLength => 21,
            Fault::Varint => 22,
            Fault::KeyLength => 23,
            Fault::LongList => 24,
            Fault::Level => 25,
            Fault::Place => 26,
            Fault::SelfLink => 27,
            Fault::Cycle => 28,
            Fault::Duplicate => 29,
            Fault::RecordKind => 30,
            Fault::NoVersion => 31,
            Fault::PageSize => 32,
            Fault::File => 33,
            Fault::Position => 34,
            Fault::Version => 35,
            Fault::EntryOrder => 36,
            Fault::MerkLength => 37,
            Fault::NoPin => 38,
            Fault::Prefix => 39,
            Fault::Column => 40,
        }
    }

    fn one_line(text: &str) {
        assert!(!text.is_empty() && !text.contains('\n'), "{text:?}");
    }

    #[test]
    fn every_error_says_in_one_line_what_it_is() {
        let mut texts = std::collections::BTreeSet::new();
        for (index, fault) in FAULTS.into_iter().enumerate() {
            assert_eq!(position(fault), index);
            let text = fault.to_string();
            one_line(&text);
            assert!(texts.insert(text), "{fault:?} says what another fault says");
            // A fault of a page and a fault of a record say which it is.
            let of_page = Error::Page(fault).to_string();
            let of_record = Error::Record { at: 9, fault }.to_string();
            let of_entry = Error::Entry { at: 300, fault }.to_string();
            let of_body = Error::Body(fault).to_string();
            one_line(&of_page);
            one_line(&of_record);
            one_line(&of_body);
            assert!(of_page.contains(&fault.to_string()));
            assert!(of_record.contains(&fault.to_string()) && of_record.contains('9'));
            assert!(of_body.contains(&fault.to_string()));
            one_line(&of_entry);
            assert!(of_entry.contains(&fault.to_string()) && of_entry.contains("300"));
            assert_ne!(of_entry, of_record);
            assert_ne!(of_page, of_record);
            assert_ne!(of_page, of_body);
        }
        let errors = [
            Error::PageLength { len: 4095 },
            Error::Checksum {
                stored: 0xAABB_CCDD,
                computed: 0x1122_3344,
            },
            Error::OldPageKind { code: 2 },
            Error::WithdrawnPageKind { code: 17 },
            Error::UnknownPageKind { code: 200 },
            Error::WrongPageKind {
                found: PageKind::Spine,
                expected: PageKind::Table,
            },
            Error::WrongNumber {
                found: 71,
                expected: 72,
            },
            Error::PageFull,
            Error::Frame(FormatError::BadMagic),
            Error::OldStore,
            Error::UnknownVersion { version: 3 },
            Error::UnknownFileKind { code: 5 },
            Error::WrongFileKind {
                found: FileKind::Log,
                expected: FileKind::Journal,
            },
            Error::FileNumber {
                kind: FileKind::Pages,
                sequence: 64,
            },
        ];
        let mut texts = std::collections::BTreeSet::new();
        for error in errors {
            let text = error.to_string();
            one_line(&text);
            assert!(texts.insert(text), "{error:?} says what another error says");
            let boxed: Box<dyn std::error::Error> = Box::new(error);
            assert_eq!(boxed.to_string(), error.to_string());
        }
        // An error names what it found.
        assert!(Error::PageLength { len: 4095 }.to_string().contains("4095"));
        assert!(Error::OldPageKind { code: 2 }.to_string().contains('2'));
        assert!(Error::WithdrawnPageKind { code: 18 }
            .to_string()
            .contains("18"));
        assert!(Error::UnknownPageKind { code: 200 }
            .to_string()
            .contains("200"));
        let number = Error::WrongNumber {
            found: 71,
            expected: 72,
        }
        .to_string();
        assert!(number.contains("71") && number.contains("72"));
    }
}
