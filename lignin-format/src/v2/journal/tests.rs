use std::collections::BTreeSet;

use super::*;
use crate::{
    error::FormatError,
    test_util::SplitMix64,
    v2::{
        ids::{Identity, NodePlace, Slot},
        spine::tests::{number, place},
    },
};

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

/// What a write-back record holds, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owned {
    epoch: Epoch,
    covers: CommitVersion,
    counter: Counter,
    flat_root: Option<PageNumber>,
    pages: Vec<PagePlace>,
    freed: Vec<Place>,
    adopted: Vec<Adopted>,
    moved: Vec<Moved>,
    pins: Vec<(u64, Epoch, Vec<Place>)>,
}

impl Owned {
    fn written(&self) -> Result<Vec<u8>, Error> {
        let pins: Vec<PinParts<'_>> = (self.pins.iter())
            .map(|(id, epoch, directory)| PinParts {
                id: *id,
                epoch: *epoch,
                directory,
            })
            .collect();
        let mut out = Vec::new();
        WriteBackParts {
            epoch: self.epoch,
            covers: self.covers,
            counter: self.counter,
            flat_root: self.flat_root,
            pages: &self.pages,
            freed: &self.freed,
            adopted: &self.adopted,
            moved: &self.moved,
            pins: &pins,
        }
        .write(&mut out)?;
        Ok(out)
    }

    fn of(record: &WriteBack<'_>) -> Self {
        Self {
            epoch: record.epoch,
            covers: record.covers,
            counter: record.counter,
            flat_root: record.flat_root,
            pages: record.pages.iter().collect(),
            freed: record.freed.iter().collect(),
            adopted: record.adopted.iter().collect(),
            moved: record.moved.iter().collect(),
            pins: (record.pins.iter())
                .map(|pin| (pin.id, pin.epoch, pin.places().collect()))
                .collect(),
        }
    }
}

fn any_place(rng: &mut SplitMix64) -> Place {
    place(1 + below(rng, 63) as u8, 1 + below(rng, 1 << 20) as u32)
}

/// `count` numbers below `bound`, ascending, none twice, none zero.
fn ascending(rng: &mut SplitMix64, count: u64, bound: u64) -> Vec<u64> {
    let set: BTreeSet<u64> = (0..count).map(|_| 1 + below(rng, bound - 1)).collect();
    set.into_iter().collect()
}

fn any_record(rng: &mut SplitMix64) -> Owned {
    let count = |rng: &mut SplitMix64| below(rng, 40);
    let n = count(rng);
    let pages = (ascending(rng, n, 1 << 22).into_iter())
        .map(|page| PagePlace {
            page: number(page as u32),
            place: (below(rng, 8) != 0).then(|| any_place(rng)),
        })
        .collect();
    let n = count(rng);
    let mut freed: Vec<Place> = (0..n).map(|_| any_place(rng)).collect();
    freed.sort_by_key(|place| place.order());
    freed.dedup();
    let n = count(rng);
    let adopted = (ascending(rng, n, 1 << 22).into_iter())
        .map(|page| Adopted {
            page: number(page as u32),
            place: any_place(rng),
        })
        .collect();
    let n = count(rng);
    let moved = (ascending(rng, n, 1 << 40).into_iter())
        .map(|identity| Moved {
            identity: Identity::new(identity).expect("an identity"),
            place: NodePlace::new(
                number(1 + below(rng, 1 << 22) as u32),
                Slot::new(below(rng, 255) as usize).expect("a slot"),
            ),
        })
        .collect();
    let n = below(rng, 4);
    let pins = (ascending(rng, n, u64::MAX).into_iter())
        .map(|id| {
            let places = (0..below(rng, 5)).map(|_| any_place(rng)).collect();
            (id, Epoch::new(rng.next_u64()), places)
        })
        .collect();
    Owned {
        epoch: Epoch::new(rng.next_u64()),
        covers: version(below(rng, u64::MAX)),
        counter: Counter::decode([rng.next_u64() as u8; 5]),
        flat_root: (below(rng, 4) != 0).then(|| number(1 + below(rng, 1 << 22) as u32)),
        pages,
        freed,
        adopted,
        moved,
        pins,
    }
}

/// The payload of the one record that `framed` holds.
fn payload(framed: &[u8]) -> &[u8] {
    let (payload, rest) =
        read_record(framed, RecordHeader::MAX_PAYLOAD_LEN).expect("a framed record");
    assert!(rest.is_empty());
    payload
}

fn small() -> Owned {
    Owned {
        epoch: Epoch::new(9),
        covers: version(1800),
        counter: Counter::at(Identity::new(0x0102030405).expect("an identity")),
        flat_root: Some(number(1)),
        pages: vec![
            PagePlace {
                page: number(7),
                place: Some(place(1, 40)),
            },
            PagePlace {
                page: number(8),
                place: None,
            },
        ],
        freed: vec![place(1, 12), place(2, 3)],
        adopted: vec![Adopted {
            page: number(900),
            place: place(3, 5),
        }],
        moved: vec![Moved {
            identity: Identity::new(77).expect("an identity"),
            place: NodePlace::new(number(7), Slot::new(2).expect("a slot")),
        }],
        pins: vec![(5, Epoch::new(4), vec![place(1, 2), place(1, 3)])],
    }
}

#[test]
fn a_write_back_record_gives_back_what_it_was_given() {
    let mut rng = SplitMix64::new(0x10A2);
    for _ in 0..500 {
        let record = any_record(&mut rng);
        let framed = record.written().expect("a record");
        let Record::WriteBack(read) = Record::decode(payload(&framed)).expect("it reads") else {
            panic!("a write-back record");
        };
        assert_eq!(Owned::of(&read), record);
        // The lists answer by position and by what orders them.
        assert_eq!(read.pages.len(), record.pages.len());
        assert_eq!(read.pages.is_empty(), record.pages.is_empty());
        assert_eq!(read.pins.len(), record.pins.len());
        assert_eq!(read.pins.is_empty(), record.pins.is_empty());
        for (position, moved) in record.moved.iter().enumerate() {
            assert_eq!(read.moved.get(position), Some(*moved));
            assert_eq!(read.moved.find(moved.identity.get()), Some(*moved));
        }
        assert_eq!(read.moved.get(record.moved.len()), None);
        assert_eq!(read.moved.find(0), None);
        assert_eq!(
            read.pages.as_bytes().len(),
            PagePlace::LEN * record.pages.len()
        );
        assert!(!format!("{read:?}").is_empty());
        // In its one form: what was read writes the same bytes.
        assert_eq!(Owned::of(&read).written(), Ok(framed));
    }
}

#[test]
fn the_bytes_of_a_small_write_back_record() {
    let framed = small().written().expect("a record");
    let mut expected = vec![1, 0];
    expected.extend_from_slice(&9u64.to_le_bytes());
    expected.extend_from_slice(&1800u64.to_le_bytes());
    expected.extend_from_slice(&[5, 4, 3, 2, 1]);
    expected.extend_from_slice(&1u32.to_le_bytes());
    for count in [2u32, 2, 1, 1, 1] {
        expected.extend_from_slice(&count.to_le_bytes());
    }
    // Two pages: 7 at file 1, index 40, and 8 given up.
    expected.extend_from_slice(&[7, 0, 0, 0, 40, 0, 0, 4]);
    expected.extend_from_slice(&[8, 0, 0, 0, 0, 0, 0, 0]);
    // Two freed places.
    expected.extend_from_slice(&[12, 0, 0, 4, 3, 0, 0, 8]);
    // One adopted page: 900 at file 3, index 5.
    expected.extend_from_slice(&[0x84, 3, 0, 0, 5, 0, 0, 12]);
    // One node moved: 77 to page 7, slot 2.
    expected.extend_from_slice(&[77, 0, 0, 0, 0, 7, 0, 0, 0, 2]);
    // One pin: 5, of epoch 4, with two directory pages.
    expected.extend_from_slice(&5u64.to_le_bytes());
    expected.extend_from_slice(&4u64.to_le_bytes());
    expected.extend_from_slice(&[2, 0, 2, 0, 0, 4, 3, 0, 0, 4]);
    assert_eq!(payload(&framed), expected);
    assert_eq!(WRITE_BACK_HEAD, 47);
    assert_eq!(framed.len(), 8 + expected.len());
}

fn fault_of(payload: &[u8]) -> Result<(), Fault> {
    match Record::decode(payload) {
        Ok(_) => Ok(()),
        Err(Error::Body(fault)) => Err(fault),
        Err(error) => panic!("another error: {error}"),
    }
}

#[test]
fn a_record_that_is_not_in_its_form_is_refused_by_name() {
    let framed = small().written().expect("a record");
    let good = payload(&framed).to_vec();
    assert_eq!(fault_of(&good), Ok(()));
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(&bytes)
    };
    assert_eq!(with(&|b| b[0] = 0), Err(Fault::RecordKind));
    assert_eq!(with(&|b| b[0] = 3), Err(Fault::RecordKind));
    assert_eq!(with(&|b| b[1] = 1), Err(Fault::Reserved));
    // No commit version.
    assert_eq!(with(&|b| b[10..18].fill(0xFF)), Err(Fault::NoVersion));
    // The lists begin behind the head.
    let pages_at = WRITE_BACK_HEAD;
    let freed_at = pages_at + 16;
    let adopted_at = freed_at + 8;
    let moved_at = adopted_at + 8;
    let pins_at = moved_at + 10;
    // A list that does not ascend, and one with a field twice.
    assert_eq!(with(&|b| b[pages_at] = 9), Err(Fault::Order));
    assert_eq!(with(&|b| b[pages_at] = 8), Err(Fault::Order));
    assert_eq!(with(&|b| b[freed_at + 3] = 8), Err(Fault::Order));
    // A field that is no page number, no place, no identity.
    assert_eq!(
        with(&|b| b[pages_at..pages_at + 4].fill(0)),
        Err(Fault::NoPage)
    );
    assert_eq!(with(&|b| b[pages_at + 7] = 0), Err(Fault::Place));
    assert_eq!(
        with(&|b| b[freed_at..freed_at + 4].fill(0)),
        Err(Fault::Place)
    );
    assert_eq!(
        with(&|b| b[adopted_at + 4..adopted_at + 8].fill(0)),
        Err(Fault::Place)
    );
    assert_eq!(
        with(&|b| b[adopted_at..adopted_at + 4].fill(0)),
        Err(Fault::NoPage)
    );
    assert_eq!(
        with(&|b| b[moved_at..moved_at + 5].fill(0)),
        Err(Fault::NoIdentity)
    );
    assert_eq!(
        with(&|b| b[moved_at + 5..moved_at + 9].fill(0)),
        Err(Fault::NoPage)
    );
    assert_eq!(with(&|b| b[moved_at + 9] = 255), Err(Fault::NoPage));
    assert_eq!(
        with(&|b| b[pins_at + 18..pins_at + 22].fill(0)),
        Err(Fault::Place)
    );
    // A count that says more than the record holds, and less.
    assert_eq!(with(&|b| b[27..31].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[39..43].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[43] = 2), Err(Fault::Cut));
    assert_eq!(with(&|b| b[pins_at + 16] = 3), Err(Fault::Cut));
    assert_eq!(with(&|b| b[pins_at + 16] = 1), Err(Fault::Trailing));
    assert_eq!(with(&|b| b.push(0)), Err(Fault::Trailing));
    // Cut anywhere.
    for len in 0..good.len() {
        assert_eq!(fault_of(&good[..len]), Err(Fault::Cut), "cut at {len}");
    }
}

#[test]
fn the_writer_refuses_lists_that_do_not_ascend() {
    let refused = |change: &dyn Fn(&mut Owned)| {
        let mut record = small();
        change(&mut record);
        record.written()
    };
    assert_eq!(
        refused(&|r| r.pages.reverse()),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.freed.reverse()),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.freed.push(place(2, 3))),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.adopted.insert(0, r.adopted[0])),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.moved.insert(0, r.moved[0])),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.pins.insert(0, (5, Epoch::new(1), Vec::new()))),
        Err(Error::Body(Fault::Order))
    );
    assert_eq!(
        refused(&|r| r.pins[0].2 = vec![place(1, 1); 1 << 16]),
        Err(Error::Body(Fault::TooMany))
    );
}

#[test]
fn a_journal_is_its_records_up_to_the_first_that_is_not_whole() {
    let header = FileHeader::new(FileKind::Journal, 3).expect("a header");
    let mut file = Vec::new();
    write_file_start(&header, &mut file).expect("a journal file");
    let mut rng = SplitMix64::new(0x7A11);
    let mut written = Vec::new();
    for round in 0..6 {
        let at = file.len() as u64;
        if round == 3 {
            write_pin_released(88, &mut file).expect("a record");
            written.push((at, None));
        } else {
            let record = any_record(&mut rng);
            file.extend_from_slice(&record.written().expect("a record"));
            written.push((at, Some(record)));
        }
    }
    let whole = file.len();
    let read = |file: &[u8]| {
        let (found, mut scan) = scan(file).expect("a journal file");
        assert_eq!(found, header);
        let mut records = Vec::new();
        for (at, record) in scan.by_ref() {
            records.push((
                at,
                match record {
                    Record::WriteBack(record) => Some(Owned::of(&record)),
                    Record::PinReleased { id } => {
                        assert_eq!(id, 88);
                        None
                    }
                },
            ));
        }
        assert_eq!(scan.next(), None);
        (records, scan.valid_len(), scan.failure())
    };
    assert_eq!(read(&file), (written.clone(), whole as u64, None));
    // Cut anywhere inside the last record, the journal ends before it.
    let last = written.last().expect("a record").0;
    for len in [last + 1, last + 8, last + 9, whole as u64 - 1] {
        let (records, valid, failure) = read(&file[..len as usize]);
        assert_eq!(records, written[..written.len() - 1]);
        assert_eq!(valid, last);
        assert!(
            matches!(failure, Some(Error::Frame(FormatError::Truncated { .. }))),
            "{failure:?}"
        );
    }
    // A flipped bit in a record ends the journal before that record.
    let third = written[2].0 as usize;
    let mut damaged = file.clone();
    damaged[third + 20] ^= 1;
    let (records, valid, failure) = read(&damaged);
    assert_eq!((records.len(), valid), (2, third as u64));
    assert!(matches!(
        failure,
        Some(Error::Frame(FormatError::ChecksumMismatch { .. }))
    ));
    // A record of no kind, under a right checksum, does too.
    let mut other = file[..third].to_vec();
    crate::header::write_record(&[9, 9, 9], &mut other).expect("a frame");
    let (records, valid, failure) = read(&other);
    assert_eq!((records.len(), valid), (2, third as u64));
    assert_eq!(failure, Some(Error::Body(Fault::RecordKind)));
    // A journal with no record.
    assert_eq!(read(&file[..20]), (Vec::new(), 20, None));
}

#[test]
fn a_file_that_is_no_journal_is_refused() {
    let log = FileHeader::new(FileKind::Log, 3).expect("a header");
    assert_eq!(
        scan(&log.encode()).map(|_| ()),
        Err(Error::WrongFileKind {
            found: FileKind::Log,
            expected: FileKind::Journal
        })
    );
    assert_eq!(
        write_file_start(&log, &mut Vec::new()),
        Err(Error::WrongFileKind {
            found: FileKind::Log,
            expected: FileKind::Journal
        })
    );
    assert!(matches!(
        scan(&[0; 19]).map(|_| ()),
        Err(Error::Frame(FormatError::Truncated { .. }))
    ));
}

#[test]
fn a_released_pin_round_trips_and_is_nine_bytes() {
    let mut framed = Vec::new();
    write_pin_released(0x0102_0304_0506_0708, &mut framed).expect("a record");
    let payload = payload(&framed);
    assert_eq!(payload, [2, 8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(
        Record::decode(payload),
        Ok(Record::PinReleased {
            id: 0x0102_0304_0506_0708
        })
    );
    assert_eq!(fault_of(&payload[..8]), Err(Fault::Cut));
    let mut longer = payload.to_vec();
    longer.push(0);
    assert_eq!(fault_of(&longer), Err(Fault::Trailing));
    assert_eq!(fault_of(&[]), Err(Fault::Cut));
}

#[test]
fn no_bytes_make_the_reader_panic() {
    let mut rng = SplitMix64::new(0xBAD0);
    let mut read = 0;
    for round in 0..4000 {
        // Random bytes, and records with a byte changed.
        let payload = match round % 2 {
            0 => {
                let len = below(&mut rng, 120) as usize;
                let mut bytes = rng.bytes(len);
                if let Some(kind) = bytes.first_mut() {
                    *kind = 1 + *kind % 2;
                }
                bytes
            }
            _ => {
                let framed = any_record(&mut rng).written().expect("a record");
                let mut bytes = payload(&framed).to_vec();
                let at = below(&mut rng, bytes.len() as u64) as usize;
                bytes[at] ^= 1 << below(&mut rng, 8);
                bytes
            }
        };
        if let Ok(Record::WriteBack(record)) = Record::decode(&payload) {
            // What reads is in its one form.
            let framed = Owned::of(&record).written().expect("it was read");
            assert_eq!(self::payload(&framed), payload);
            read += 1;
        }
    }
    assert!(read > 100, "{read} changed records were records");
}
