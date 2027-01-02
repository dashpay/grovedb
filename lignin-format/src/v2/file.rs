//! The header that every file of the new store starts with.
//!
//! See `docs/lignindb/v2-files.md`.
//!
//! It is the header of the store before (`docs/lignindb/format.md`, "File
//! header") with another format version, so that each store refuses the
//! files of the other by name:
//!
//! ```text
//! offset  size  field
//!      0     8  magic "LIGNINDB"
//!      8     2  file kind
//!     10     2  format version: 2
//!     12     4  sequence
//!     16     4  checksum of bytes 0..16
//! ```

use std::fmt;

use super::{
    error::Error,
    ids::{Place, PAGE_FILES},
};
use crate::{checksum::Checksum, error::FormatError, ids::FileId};

/// The format version of the new store's files.
pub const FORMAT_VERSION: u16 = 2;

/// The format version of the store before, whose files are refused by
/// name: a store of that version is not converted.
pub const OLD_FORMAT_VERSION: u16 = 1;

/// What a file of the new store holds. The code is stored in the file
/// header.
///
/// The manifest and the log keep the codes they have in the store before.
/// A page file and the journal have codes that no file of that store has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum FileKind {
    /// The manifest: the base the store starts from, its pins and its
    /// files.
    Manifest = 1,
    /// A file of the log.
    Log = 2,
    /// A page file: places of 4 KiB behind the page that holds the header.
    Pages = 6,
    /// A file of the journal, which holds the write-back records.
    Journal = 7,
}

impl FileKind {
    /// Every file kind of the new store.
    pub const ALL: [Self; 4] = [Self::Manifest, Self::Log, Self::Pages, Self::Journal];

    /// The code stored in the file header.
    pub const fn code(self) -> u16 {
        self as u16
    }

    /// The kind with this code.
    pub const fn from_code(code: u16) -> Result<Self, Error> {
        match code {
            1 => Ok(Self::Manifest),
            2 => Ok(Self::Log),
            6 => Ok(Self::Pages),
            7 => Ok(Self::Journal),
            code => Err(Error::UnknownFileKind { code }),
        }
    }
}

impl fmt::Display for FileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Manifest => "manifest",
            Self::Log => "log",
            Self::Pages => "page",
            Self::Journal => "journal",
        })
    }
}

/// The 20 bytes every file of the new store starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileHeader {
    kind: FileKind,
    sequence: u32,
}

impl FileHeader {
    /// Bytes the header takes on disk.
    pub const ENCODED_LEN: usize = 20;
    /// The first eight bytes of every LigninDB file, of either store.
    pub const MAGIC: [u8; 8] = crate::header::FileHeader::MAGIC;

    const KIND_AT: usize = 8;
    const VERSION_AT: usize = 10;
    const SEQUENCE_AT: usize = 12;
    const CHECKSUM_AT: usize = 16;

    /// A header for a file of `kind`.
    ///
    /// `sequence` is zero for the manifest, the file's number for a page
    /// file, which is the file of every [`Place`] in it (1 to 63), and
    /// the file's id for a file of the log or of the journal.
    pub const fn new(kind: FileKind, sequence: u32) -> Result<Self, Error> {
        let valid = match kind {
            FileKind::Manifest => sequence == 0,
            FileKind::Pages => sequence >= 1 && sequence <= PAGE_FILES as u32,
            FileKind::Log | FileKind::Journal => FileId::new(sequence).is_some(),
        };
        if !valid {
            return Err(Error::FileNumber { kind, sequence });
        }
        Ok(Self { kind, sequence })
    }

    /// What the file holds.
    pub const fn kind(&self) -> FileKind {
        self.kind
    }

    /// The sequence field as stored.
    pub const fn sequence(&self) -> u32 {
        self.sequence
    }

    /// The number of a page file: the file of the places in it.
    pub const fn page_file(&self) -> Option<u8> {
        match self.kind {
            FileKind::Pages => Some(self.sequence as u8),
            _ => None,
        }
    }

    /// The id of a file of the log or of the journal.
    pub const fn file_id(&self) -> Option<FileId> {
        match self.kind {
            FileKind::Log | FileKind::Journal => FileId::new(self.sequence),
            _ => None,
        }
    }

    /// The bytes written at the start of the file.
    pub fn encode(&self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[..Self::KIND_AT].copy_from_slice(&Self::MAGIC);
        bytes[Self::KIND_AT..Self::VERSION_AT].copy_from_slice(&self.kind.code().to_le_bytes());
        bytes[Self::VERSION_AT..Self::SEQUENCE_AT].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes[Self::SEQUENCE_AT..Self::CHECKSUM_AT].copy_from_slice(&self.sequence.to_le_bytes());
        let checksum = Checksum::of(&[&bytes[..Self::CHECKSUM_AT]]);
        bytes[Self::CHECKSUM_AT..].copy_from_slice(&checksum.encode());
        bytes
    }

    /// Reads the header from the first [`Self::ENCODED_LEN`] bytes of a
    /// file. Later bytes are not looked at.
    ///
    /// The checks run in a fixed order: length, magic, checksum, format
    /// version, file kind, sequence. A file of the store before is
    /// refused as [`Error::OldStore`] before its kind is looked at.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let Some(bytes) = bytes.first_chunk::<{ Self::ENCODED_LEN }>() else {
            return Err(Error::Frame(FormatError::Truncated {
                needed: Self::ENCODED_LEN,
                available: bytes.len(),
            }));
        };
        let (covered, checksum) = bytes.split_at(Self::CHECKSUM_AT);
        if covered[..Self::KIND_AT] != Self::MAGIC {
            return Err(Error::Frame(FormatError::BadMagic));
        }
        let stored = Checksum::decode([checksum[0], checksum[1], checksum[2], checksum[3]]);
        stored.verify(&[covered]).map_err(Error::Frame)?;
        let u16_at = |at: usize| u16::from_le_bytes([covered[at], covered[at + 1]]);
        match u16_at(Self::VERSION_AT) {
            FORMAT_VERSION => {}
            OLD_FORMAT_VERSION => return Err(Error::OldStore),
            version => return Err(Error::UnknownVersion { version }),
        }
        let kind = FileKind::from_code(u16_at(Self::KIND_AT))?;
        let sequence = u32::from_le_bytes([covered[12], covered[13], covered[14], covered[15]]);
        Self::new(kind, sequence)
    }

    /// Reads the header of a file that is to be of `kind`.
    pub fn decode_as(bytes: &[u8], kind: FileKind) -> Result<Self, Error> {
        let header = Self::decode(bytes)?;
        if header.kind != kind {
            return Err(Error::WrongFileKind {
                found: header.kind,
                expected: kind,
            });
        }
        Ok(header)
    }
}

/// The place of the page with the index `index` of the page file whose
/// header is `header`, or `None` for a file of another kind and for an
/// index that is none.
pub const fn place_in(header: &FileHeader, index: u32) -> Option<Place> {
    match header.page_file() {
        Some(file) => Place::new(file, index),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{header::FileHeader as OldHeader, FileKind as OldKind, FormatVersion};

    #[test]
    fn a_header_round_trips_for_every_kind() {
        for (kind, sequence) in [
            (FileKind::Manifest, 0),
            (FileKind::Log, 1),
            (FileKind::Log, u32::MAX - 1),
            (FileKind::Pages, 1),
            (FileKind::Pages, 63),
            (FileKind::Journal, 77),
        ] {
            let header = FileHeader::new(kind, sequence).expect("a header");
            let bytes = header.encode();
            assert_eq!(FileHeader::decode(&bytes), Ok(header));
            assert_eq!(FileHeader::decode_as(&bytes, kind), Ok(header));
            assert_eq!((header.kind(), header.sequence()), (kind, sequence));
            // Bytes behind the header are not looked at.
            let mut longer = bytes.to_vec();
            longer.extend_from_slice(&[0xEE; 9]);
            assert_eq!(FileHeader::decode(&longer), Ok(header));
            assert_eq!(FileKind::from_code(kind.code()), Ok(kind));
            assert!(!kind.to_string().is_empty());
        }
        let pages = FileHeader::new(FileKind::Pages, 5).expect("a header");
        assert_eq!((pages.page_file(), pages.file_id()), (Some(5), None));
        assert_eq!(place_in(&pages, 9), Place::new(5, 9));
        assert_eq!(place_in(&pages, 0), None);
        let log = FileHeader::new(FileKind::Log, 5).expect("a header");
        assert_eq!((log.page_file(), log.file_id()), (None, FileId::new(5)));
        assert_eq!(place_in(&log, 9), None);
    }

    #[test]
    fn the_bytes_of_a_header() {
        let header = FileHeader::new(FileKind::Pages, 3).expect("a header");
        let bytes = header.encode();
        assert_eq!(&bytes[..8], b"LIGNINDB");
        assert_eq!(bytes[8..16], [6, 0, 2, 0, 3, 0, 0, 0]);
        assert_eq!(bytes[16..], Checksum::of(&[&bytes[..16]]).encode());
    }

    #[test]
    fn a_sequence_that_its_kind_does_not_have_is_refused() {
        for (kind, sequence) in [
            (FileKind::Manifest, 1),
            (FileKind::Pages, 0),
            (FileKind::Pages, 64),
            (FileKind::Log, 0),
            (FileKind::Log, u32::MAX),
            (FileKind::Journal, 0),
            (FileKind::Journal, u32::MAX),
        ] {
            assert_eq!(
                FileHeader::new(kind, sequence),
                Err(Error::FileNumber { kind, sequence })
            );
            // And where the bytes say so under a right checksum.
            let mut bytes = FileHeader::new(kind, if kind == FileKind::Manifest { 0 } else { 1 })
                .expect("a header")
                .encode();
            bytes[12..16].copy_from_slice(&sequence.to_le_bytes());
            let checksum = Checksum::of(&[&bytes[..16]]).encode();
            bytes[16..].copy_from_slice(&checksum);
            assert_eq!(
                FileHeader::decode(&bytes),
                Err(Error::FileNumber { kind, sequence })
            );
        }
    }

    #[test]
    fn a_header_that_is_cut_damaged_or_of_another_kind_is_refused() {
        let header = FileHeader::new(FileKind::Journal, 4).expect("a header");
        let bytes = header.encode();
        for len in 0..bytes.len() {
            assert_eq!(
                FileHeader::decode(&bytes[..len]),
                Err(Error::Frame(FormatError::Truncated {
                    needed: 20,
                    available: len
                }))
            );
        }
        for bit in 0..bytes.len() * 8 {
            let mut damaged = bytes;
            damaged[bit / 8] ^= 1 << (bit % 8);
            let error = FileHeader::decode(&damaged).expect_err("a flipped bit");
            match bit / 8 {
                0..=7 => assert_eq!(error, Error::Frame(FormatError::BadMagic)),
                _ => assert!(
                    matches!(error, Error::Frame(FormatError::ChecksumMismatch { .. })),
                    "{error}"
                ),
            }
        }
        assert_eq!(
            FileHeader::decode_as(&bytes, FileKind::Log),
            Err(Error::WrongFileKind {
                found: FileKind::Journal,
                expected: FileKind::Log
            })
        );
        // A kind that no file of the new store has, under a right checksum:
        // a segment, a value log and a page table of the store before
        // among them.
        for code in [0u16, 3, 4, 5, 8, 0xFFFF] {
            let mut other = bytes;
            other[8..10].copy_from_slice(&code.to_le_bytes());
            let checksum = Checksum::of(&[&other[..16]]).encode();
            other[16..].copy_from_slice(&checksum);
            assert_eq!(
                FileHeader::decode(&other),
                Err(Error::UnknownFileKind { code })
            );
        }
    }

    #[test]
    fn each_store_refuses_the_files_of_the_other_by_name() {
        // A file of the store before, of every kind it has.
        for kind in OldKind::ALL {
            let sequence = u32::from(kind.is_numbered());
            let old = OldHeader::new(kind, FormatVersion::V1, sequence).expect("a header");
            assert_eq!(FileHeader::decode(&old.encode()), Err(Error::OldStore));
        }
        // A file of the new store, read by the store before.
        for kind in FileKind::ALL {
            let sequence = u32::from(kind != FileKind::Manifest);
            let new = FileHeader::new(kind, sequence).expect("a header");
            assert_eq!(
                OldHeader::decode(&new.encode()),
                Err(FormatError::UnsupportedFormatVersion {
                    found: FORMAT_VERSION
                })
            );
        }
        // A version that neither has.
        let mut later = FileHeader::new(FileKind::Manifest, 0)
            .expect("a header")
            .encode();
        later[10..12].copy_from_slice(&3u16.to_le_bytes());
        let checksum = Checksum::of(&[&later[..16]]).encode();
        later[16..].copy_from_slice(&checksum);
        assert_eq!(
            FileHeader::decode(&later),
            Err(Error::UnknownVersion { version: 3 })
        );
    }
}
