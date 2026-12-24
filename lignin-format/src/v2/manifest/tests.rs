use super::*;
use crate::{
    error::FormatError,
    test_util::SplitMix64,
    v2::{
        ids::{Identity, NodePlace, Slot},
        spine::tests::{number, place},
    },
};

fn file_id(raw: u32) -> FileId {
    FileId::new(raw).expect("a file id")
}

fn file(kind: FileKind, state: FileState, number: u32, valid_len: u64) -> LiveFile {
    LiveFile::new(kind, state, number, valid_len).expect("a file")
}

fn small() -> Manifest {
    Manifest {
        last_log: Some(file_id(9)),
        last_journal: Some(file_id(4)),
        base: Base {
            epoch: Epoch::new(31),
            covers: CommitVersion::new(6200).expect("a version"),
            counter: Counter::at(Identity::new(0x0102030405).expect("an identity")),
            flat_root: Some(number(1)),
            pages: Some(number(2000)),
            log: Position {
                file: file_id(9),
                offset: 4_000,
            },
            journal: Position {
                file: file_id(4),
                offset: 20,
            },
            directory: vec![place(1, 77)],
            free_map: vec![place(1, 78), place(2, 5)],
            moved: vec![Moved {
                identity: Identity::new(12).expect("an identity"),
                place: NodePlace::new(number(3), Slot::new(4).expect("a slot")),
            }],
        },
        stands_on: Some(0x0A0B),
        pins: vec![ManifestPin {
            id: 6,
            epoch: Epoch::new(30),
            directory: vec![place(2, 9)],
        }],
        files: vec![
            file(FileKind::Log, FileState::Closed, 8, 1 << 20),
            file(FileKind::Log, FileState::Open, 9, 45),
            file(FileKind::Pages, FileState::Inherited, 1, 4096 * 100),
            file(FileKind::Pages, FileState::Open, 2, 4096 * 10),
            file(FileKind::Journal, FileState::Open, 4, 20),
        ],
    }
}

#[test]
fn a_manifest_gives_back_what_it_was_given() {
    let manifest = small();
    let bytes = manifest.encode().expect("a manifest");
    assert_eq!(Manifest::decode(&bytes), Ok(manifest.clone()));
    let read = Manifest::decode(&bytes).expect("it reads");
    assert_eq!(read.encode(), Ok(bytes));
    assert_eq!(read.files[2].kind(), FileKind::Pages);
    assert_eq!(read.files[2].state(), FileState::Inherited);
    assert_eq!(
        (read.files[2].number(), read.files[2].valid_len()),
        (1, 409_600)
    );
    // A store that no write-back was made in: no page, no list.
    let empty = Manifest {
        last_log: Some(file_id(1)),
        last_journal: Some(file_id(1)),
        base: Base {
            epoch: Epoch::FIRST,
            covers: CommitVersion::EMPTY,
            counter: Counter::NONE,
            flat_root: None,
            pages: None,
            log: Position {
                file: file_id(1),
                offset: 45,
            },
            journal: Position {
                file: file_id(1),
                offset: 20,
            },
            directory: Vec::new(),
            free_map: Vec::new(),
            moved: Vec::new(),
        },
        stands_on: None,
        pins: Vec::new(),
        files: vec![
            file(FileKind::Log, FileState::Open, 1, 45),
            file(FileKind::Pages, FileState::Open, 1, 4096),
            file(FileKind::Journal, FileState::Open, 1, 20),
        ],
    };
    let bytes = empty.encode().expect("a manifest");
    assert_eq!(bytes.len(), 20 + 8 + HEAD + 3 * FILE_ENTRY);
    assert_eq!(Manifest::decode(&bytes), Ok(empty));
}

#[test]
fn the_bytes_of_a_small_manifest() {
    let bytes = small().encode().expect("a manifest");
    assert_eq!(&bytes[..8], b"LIGNINDB");
    // Kind 1, format version 2, sequence 0.
    assert_eq!(bytes[8..16], [1, 0, 2, 0, 0, 0, 0, 0]);
    let (body, rest) = read_record(&bytes[20..], RecordHeader::MAX_PAYLOAD_LEN).expect("a record");
    assert!(rest.is_empty());
    let mut expected = Vec::new();
    expected.extend_from_slice(&4096u32.to_le_bytes());
    expected.extend_from_slice(&9u32.to_le_bytes());
    expected.extend_from_slice(&4u32.to_le_bytes());
    expected.extend_from_slice(&31u64.to_le_bytes());
    expected.extend_from_slice(&6200u64.to_le_bytes());
    expected.extend_from_slice(&[5, 4, 3, 2, 1]);
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(&2000u32.to_le_bytes());
    expected.extend_from_slice(&9u32.to_le_bytes());
    expected.extend_from_slice(&4000u64.to_le_bytes());
    expected.extend_from_slice(&4u32.to_le_bytes());
    expected.extend_from_slice(&20u64.to_le_bytes());
    for count in [1u32, 2, 1, 1, 5] {
        expected.extend_from_slice(&count.to_le_bytes());
    }
    // The pin of another store that this one stands on.
    expected.extend_from_slice(&0x0A0Bu64.to_le_bytes());
    assert_eq!(expected.len(), HEAD);
    assert_eq!(HEAD, 93);
    // The directory page, then the two pages of the free map.
    expected.extend_from_slice(&[77, 0, 0, 4, 78, 0, 0, 4, 5, 0, 0, 8]);
    // The node 12 at page 3, slot 4.
    expected.extend_from_slice(&[12, 0, 0, 0, 0, 3, 0, 0, 0, 4]);
    // The pin 6 of epoch 30 with one directory page.
    expected.extend_from_slice(&6u64.to_le_bytes());
    expected.extend_from_slice(&30u64.to_le_bytes());
    expected.extend_from_slice(&[1, 0, 9, 0, 0, 8]);
    // The files: two of the log, two page files, one of the journal.
    for (kind, state, number, valid_len) in [
        (2u16, 2u8, 8u32, 1u64 << 20),
        (2, 1, 9, 45),
        (6, 3, 1, 409_600),
        (6, 1, 2, 40_960),
        (7, 1, 4, 20),
    ] {
        expected.extend_from_slice(&kind.to_le_bytes());
        expected.extend_from_slice(&[state, 0]);
        expected.extend_from_slice(&number.to_le_bytes());
        expected.extend_from_slice(&valid_len.to_le_bytes());
    }
    assert_eq!(body, expected);
}

#[test]
fn each_store_refuses_the_manifest_of_the_other_by_name() {
    let bytes = small().encode().expect("a manifest");
    // The store before reads the version first and knows none above its
    // own.
    assert_eq!(
        crate::manifest::Manifest::decode(&bytes).map(|_| ()),
        Err(FormatError::UnsupportedFormatVersion { found: 2 })
    );
    // A manifest of the store before is not read and not converted.
    let old = crate::manifest::Manifest::new(
        crate::PageSize::DEFAULT,
        crate::manifest::LastFileIds {
            wal: None,
            segment: None,
            value_log: None,
            page_table: None,
        },
        None,
        Vec::new(),
    )
    .expect("a manifest of the store before")
    .encode()
    .expect("its bytes");
    assert_eq!(Manifest::decode(&old), Err(Error::OldStore));
    // A file of the new store that is no manifest.
    let log = FileHeader::new(FileKind::Log, 1)
        .expect("a header")
        .encode();
    assert_eq!(
        Manifest::decode(&log),
        Err(Error::WrongFileKind {
            found: FileKind::Log,
            expected: FileKind::Manifest
        })
    );
}

fn refused(change: &dyn Fn(&mut Manifest)) -> Result<Vec<u8>, Error> {
    let mut manifest = small();
    change(&mut manifest);
    manifest.encode()
}

#[test]
fn a_manifest_that_is_not_one_is_refused_by_the_writer() {
    let body = |fault| Err(Error::Body(fault));
    // The files out of their order, and one twice.
    assert_eq!(refused(&|m| m.files.swap(0, 1)), body(Fault::Order));
    assert_eq!(
        refused(&|m| m.files.insert(0, m.files[0])),
        body(Fault::Order)
    );
    // A file above the last id of its kind.
    assert_eq!(
        refused(&|m| m.last_log = Some(file_id(8))),
        body(Fault::File)
    );
    assert_eq!(refused(&|m| m.last_journal = None), body(Fault::File));
    // A pin with no id, and a store that stands on no pin's id.
    assert_eq!(refused(&|m| m.pins[0].id = 0), body(Fault::NoPin));
    assert_eq!(refused(&|m| m.stands_on = Some(0)), body(Fault::NoPin));
    for stands_on in [None, Some(1), Some(u64::MAX)] {
        let bytes = refused(&|m| m.stands_on = stands_on).expect("a manifest");
        let read = Manifest::decode(&bytes).expect("it reads");
        assert_eq!(read.stands_on, stands_on);
    }
    // The base goes on in a file that is not listed, or in a header.
    assert_eq!(
        refused(&|m| m.base.log.file = file_id(7)),
        body(Fault::Position)
    );
    assert_eq!(
        refused(&|m| m.base.journal.file = file_id(3)),
        body(Fault::Position)
    );
    assert_eq!(refused(&|m| m.base.log.offset = 19), body(Fault::Position));
    assert_eq!(
        refused(&|m| m.base.journal.offset = 0),
        body(Fault::Position)
    );
    // A place in a page file that is not listed.
    assert_eq!(
        refused(&|m| m.base.directory[0] = place(3, 1)),
        body(Fault::Place)
    );
    assert_eq!(
        refused(&|m| m.base.free_map[1] = place(3, 1)),
        body(Fault::Place)
    );
    assert_eq!(
        refused(&|m| m.pins[0].directory[0] = place(63, 1)),
        body(Fault::Place)
    );
    // More or fewer directory pages than the page numbers in use need.
    assert_eq!(refused(&|m| m.base.directory.clear()), body(Fault::TooMany));
    assert_eq!(
        refused(&|m| m.base.directory.push(place(1, 79))),
        body(Fault::TooMany)
    );
    assert_eq!(refused(&|m| m.base.pages = None), body(Fault::TooMany));
    // The lists that ascend.
    assert_eq!(
        refused(&|m| m.base.moved.push(m.base.moved[0])),
        body(Fault::Order)
    );
    assert_eq!(
        refused(&|m| m.pins.push(ManifestPin {
            id: 6,
            epoch: Epoch::FIRST,
            directory: Vec::new()
        })),
        body(Fault::Order)
    );
    assert_eq!(refused(&|_| ()).map(|_| ()), Ok(()));
}

#[test]
fn how_many_directory_pages_a_table_has() {
    assert_eq!(Base::directory_pages(None), 0);
    for (pages, directory_pages) in [
        (1, 1),
        (1021, 1),
        (1022, 1),
        (1021 * 1021, 1),
        (1021 * 1021 + 1, 2),
        (u32::MAX, 4121),
    ] {
        assert_eq!(
            Base::directory_pages(Some(number(pages))),
            directory_pages,
            "{pages}"
        );
    }
}

#[test]
fn a_file_that_its_kind_does_not_have_is_refused() {
    let no = |kind, state, number, valid_len| {
        assert_eq!(
            LiveFile::new(kind, state, number, valid_len),
            Err(Error::Body(Fault::File)),
            "{kind} {state:?} {number} {valid_len}"
        );
    };
    no(FileKind::Manifest, FileState::Open, 0, 100);
    no(FileKind::Log, FileState::Inherited, 1, 100);
    no(FileKind::Log, FileState::Open, 0, 100);
    no(FileKind::Log, FileState::Open, u32::MAX, 100);
    no(FileKind::Log, FileState::Open, 1, 19);
    no(FileKind::Journal, FileState::Inherited, 1, 100);
    no(FileKind::Journal, FileState::Closed, 1, 0);
    no(FileKind::Pages, FileState::Closed, 1, 4096);
    no(FileKind::Pages, FileState::Open, 0, 4096);
    no(FileKind::Pages, FileState::Open, 64, 4096);
    no(FileKind::Pages, FileState::Open, 1, 0);
    no(FileKind::Pages, FileState::Open, 1, 4097);
    no(
        FileKind::Pages,
        FileState::Open,
        1,
        LiveFile::MAX_PAGE_FILE_LEN + 4096,
    );
    assert!(LiveFile::new(
        FileKind::Pages,
        FileState::Open,
        63,
        LiveFile::MAX_PAGE_FILE_LEN
    )
    .is_ok());
    assert_eq!(LiveFile::MAX_PAGE_FILE_LEN, 1 << 38);
}

/// The manifest's file with the body `body` in its frame.
fn framed(body: &[u8]) -> Vec<u8> {
    let mut bytes = FileHeader::new(FileKind::Manifest, 0)
        .expect("a header")
        .encode()
        .to_vec();
    write_record(body, &mut bytes).expect("a frame");
    bytes
}

fn body_of(bytes: &[u8]) -> Vec<u8> {
    let (body, _) = read_record(&bytes[20..], RecordHeader::MAX_PAYLOAD_LEN).expect("a record");
    body.to_vec()
}

#[test]
fn a_body_that_is_not_in_its_form_is_refused_by_name() {
    let good = body_of(&small().encode().expect("a manifest"));
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut body = good.clone();
        change(&mut body);
        match Manifest::decode(&framed(&body)) {
            Ok(_) => Ok(()),
            Err(Error::Body(fault)) => Err(fault),
            Err(error) => panic!("another error: {error}"),
        }
    };
    assert_eq!(with(&|_| ()), Ok(()));
    assert_eq!(with(&|b| b[1] = 0x20), Err(Fault::PageSize));
    assert_eq!(with(&|b| b[4..8].fill(0xFF)), Err(Fault::File));
    assert_eq!(with(&|b| b[20..28].fill(0xFF)), Err(Fault::NoVersion));
    assert_eq!(with(&|b| b[41..45].fill(0)), Err(Fault::Position));
    assert_eq!(with(&|b| b[53..57].fill(0xFF)), Err(Fault::Position));
    // The directory's place, the first of the lists.
    assert_eq!(with(&|b| b[HEAD..HEAD + 4].fill(0)), Err(Fault::Place));
    // The files begin behind the lists: 12 bytes of places, a moved node
    // of 10, a pin of 22.
    let files_at = HEAD + 12 + 10 + 22;
    assert_eq!(with(&|b| b[files_at] = 3), Err(Fault::File));
    assert_eq!(with(&|b| b[files_at] = 1), Err(Fault::File));
    assert_eq!(with(&|b| b[files_at + 2] = 0), Err(Fault::File));
    assert_eq!(with(&|b| b[files_at + 2] = 3), Err(Fault::File));
    assert_eq!(with(&|b| b[files_at + 3] = 1), Err(Fault::Reserved));
    assert_eq!(
        with(&|b| b[files_at + 4..files_at + 8].fill(0)),
        Err(Fault::File)
    );
    assert_eq!(
        with(&|b| b[files_at + 8..files_at + 16].fill(0)),
        Err(Fault::File)
    );
    // A page file whose length is no whole pages.
    let pages_at = files_at + 2 * FILE_ENTRY;
    assert_eq!(with(&|b| b[pages_at + 8] = 1), Err(Fault::File));
    // What the writer refuses, the reader refuses as well.
    assert_eq!(with(&|b| b[files_at + 4] = 9), Err(Fault::Order));
    assert_eq!(with(&|b| b[4] = 8), Err(Fault::File));
    assert_eq!(with(&|b| b[41] = 7), Err(Fault::Position));
    assert_eq!(with(&|b| b[45..53].fill(0)), Err(Fault::Position));
    assert_eq!(with(&|b| b[HEAD + 3] = 12), Err(Fault::Place));
    assert_eq!(with(&|b| b[37..41].fill(0)), Err(Fault::TooMany));
    // Counts that say more than there is, and bytes behind the last file.
    assert_eq!(with(&|b| b[65..69].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[81..85].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b.push(0)), Err(Fault::Trailing));
    for len in 0..good.len() {
        let read = Manifest::decode(&framed(&good[..len]));
        assert!(
            matches!(read, Err(Error::Body(_))),
            "cut at {len}: {read:?}"
        );
    }
}

#[test]
fn a_manifest_file_that_is_torn_or_has_bytes_behind_it_is_refused() {
    let bytes = small().encode().expect("a manifest");
    for len in 0..bytes.len() {
        assert!(
            matches!(Manifest::decode(&bytes[..len]), Err(Error::Frame(_))),
            "cut at {len}"
        );
    }
    for bit in 0..bytes.len() * 8 {
        let mut damaged = bytes.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        assert!(
            matches!(Manifest::decode(&damaged), Err(Error::Frame(_))),
            "bit {bit}"
        );
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(Manifest::decode(&longer), Err(Error::Body(Fault::Trailing)));
}

#[test]
fn no_body_makes_the_reader_panic() {
    let mut rng = SplitMix64::new(0x3A21);
    let good = body_of(&small().encode().expect("a manifest"));
    let mut read = 0;
    for round in 0..4000 {
        let mut body = match round % 4 {
            0 => {
                let len = (rng.next_u64() % 200) as usize;
                rng.bytes(len)
            }
            _ => good.clone(),
        };
        for _ in 0..1 + rng.next_u64() % 3 {
            if body.is_empty() {
                break;
            }
            let at = (rng.next_u64() % body.len() as u64) as usize;
            body[at] ^= 1 << (rng.next_u64() % 8);
        }
        if let Ok(manifest) = Manifest::decode(&framed(&body)) {
            // What reads is in its one form.
            assert_eq!(body_of(&manifest.encode().expect("it was read")), body);
            read += 1;
        }
    }
    assert!(read > 100, "{read} changed manifests were manifests");
}

#[test]
fn the_pins_of_a_manifest_ascend_by_their_ids() {
    let with = |id: u64| {
        let mut manifest = small();
        manifest.pins.push(ManifestPin {
            id,
            epoch: Epoch::new(30),
            directory: vec![place(2, 9)],
        });
        manifest
    };
    let bytes = with(7).encode().expect("a manifest");
    assert_eq!(Manifest::decode(&bytes), Ok(with(7)));
    for id in [6, 5] {
        assert_eq!(with(id).encode(), Err(Error::Body(Fault::Order)));
    }
    // As a reader finds it: the second pin stands behind the places, the
    // moved node and the first pin's 22 bytes.
    let second_at = HEAD + 12 + 10 + 22;
    for id in [6u64, 5] {
        let mut body = body_of(&bytes);
        assert_eq!(body[second_at..second_at + 8], 7u64.to_le_bytes());
        body[second_at..second_at + 8].copy_from_slice(&id.to_le_bytes());
        assert_eq!(
            Manifest::decode(&framed(&body)),
            Err(Error::Body(Fault::Order))
        );
    }
}
