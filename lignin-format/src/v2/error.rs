//! The typed error every decoder and builder of the new store's formats
//! returns.

use std::fmt;

use super::page::PageKind;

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
    /// The page has no room for what was given to its builder. Nothing was
    /// added.
    PageFull,
}

/// What is wrong with a page, a record or an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A page with no record, entry or byte, which is never written.
    Empty,
    /// More records, entries or bytes than one page holds.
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
    /// A slot or a position that was given before, or one below it.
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
    /// the root lies in another page where there is no root.
    HostedFlags,
    /// A value in the record that is longer than a record may hold, or a
    /// value outside the record that is short enough to lie in it.
    ValueLength,
    /// A length that is not in its shortest form, or is more than 32 bits.
    Varint,
    /// A key of more than 255 bytes.
    KeyLength,
    /// An entry's form is none of those a value page has.
    EntryForm,
    /// The list of a long value's pages is empty, or does not agree with
    /// the value's length.
    LongList,
    /// The level of an index page is neither 1 nor 2.
    Level,
    /// A place field that names no file or no index in its file.
    Place,
    /// A page names itself as the next page or as the page before.
    SelfLink,
    /// The links of a page lead back to a record that was passed already.
    Cycle,
    /// Two entries of one value page have the same identity.
    Duplicate,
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
            Self::UnknownPageKind { code } => write!(f, "unknown page kind {code}"),
            Self::WrongPageKind { found, expected } => {
                write!(f, "a {found} page where a {expected} page was asked for")
            }
            Self::WrongNumber { found, expected } => {
                write!(f, "the image holds number {found}, asked for {expected}")
            }
            Self::Page(fault) => write!(f, "page: {fault}"),
            Self::Record { at, fault } => write!(f, "record {at}: {fault}"),
            Self::PageFull => write!(f, "the page has no room for it"),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "holds nothing",
            Self::TooMany => "more than a page holds",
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
            Self::KeyLength => "a key of more than 255 bytes",
            Self::EntryForm => "an entry has no known form",
            Self::LongList => "the list of a long value's pages does not fit its length",
            Self::Level => "the level of an index page is neither 1 nor 2",
            Self::Place => "a place field names no file or no index",
            Self::SelfLink => "a page names itself as its neighbour",
            Self::Cycle => "the links of the page lead back to a record already passed",
            Self::Duplicate => "two entries of the page have one identity",
        })
    }
}

impl std::error::Error for Error {}
