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
struct OwnedWriteBack {
    epoch: Epoch,
    covers: CommitVersion,
    counter: Counter,
    flat_root: Option<PageNumber>,
    pages: Vec<PagePlace>,
    freed: Vec<Place>,
    adopted: Vec<Adopted>,
    moved: Vec<Moved>,
}

/// A record of the journal, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owned {
    WriteBack(OwnedWriteBack),
    PinMade {
        id: u64,
        epoch: Epoch,
        directory: Vec<Place>,
        taken_back: Vec<Place>,
    },
    PinReleased {
        id: u64,
        freed: Vec<Place>,
    },
}

impl Owned {
    /// The record in its frames, with parts of at most `limit` bytes.
    fn written_with(&self, limit: usize) -> Result<Vec<u8>, Error> {
        let mut out = vec![0xEE];
        let written = match self {
            Self::WriteBack(record) => WriteBackParts {
                epoch: record.epoch,
                covers: record.covers,
                counter: record.counter,
                flat_root: record.flat_root,
                pages: &record.pages,
                freed: &record.freed,
                adopted: &record.adopted,
                moved: &record.moved,
            }
            .write_with_limit(limit, &mut out),
            Self::PinMade {
                id,
                epoch,
                directory,
                taken_back,
            } => PinMadeParts {
                pin: PinParts {
                    id: *id,
                    epoch: *epoch,
                    directory,
                },
                taken_back,
            }
            .write_with_limit(limit, &mut out),
            Self::PinReleased { id, freed } => {
                write_pin_released_with_limit(*id, freed, limit, &mut out)
            }
        };
        // What a writer refuses leaves nothing behind.
        if written.is_err() {
            assert_eq!(out, [0xEE]);
        }
        written.map(|()| out.split_off(1))
    }

    fn written(&self) -> Result<Vec<u8>, Error> {
        self.written_with(MAX_PART_LEN)
    }

    fn of(record: &Record<'_>) -> Self {
        match record {
            Record::WriteBack(record) => Self::WriteBack(OwnedWriteBack {
                epoch: record.epoch,
                covers: record.covers,
                counter: record.counter,
                flat_root: record.flat_root,
                pages: record.pages.iter().collect(),
                freed: record.freed.iter().collect(),
                adopted: record.adopted.iter().collect(),
                moved: record.moved.iter().collect(),
            }),
            Record::PinMade(made) => Self::PinMade {
                id: made.pin.id,
                epoch: made.pin.epoch,
                directory: made.pin.places().collect(),
                taken_back: made.taken_back.iter().collect(),
            },
            Record::PinReleased(released) => Self::PinReleased {
                id: released.id,
                freed: released.freed.iter().collect(),
            },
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

/// Up to `most` places, ascending, none twice.
fn any_places(rng: &mut SplitMix64, most: u64) -> Vec<Place> {
    let mut places: Vec<Place> = (0..below(rng, most + 1)).map(|_| any_place(rng)).collect();
    places.sort_by_key(|place| place.order());
    places.dedup();
    places
}

fn any_write_back(rng: &mut SplitMix64) -> OwnedWriteBack {
    let count = |rng: &mut SplitMix64| below(rng, 40);
    let n = count(rng);
    let pages = (ascending(rng, n, 1 << 22).into_iter())
        .map(|page| PagePlace {
            page: number(page as u32),
            place: (below(rng, 8) != 0).then(|| any_place(rng)),
        })
        .collect();
    let freed = any_places(rng, 40);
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
    OwnedWriteBack {
        epoch: Epoch::new(rng.next_u64()),
        covers: version(below(rng, u64::MAX)),
        counter: Counter::decode([rng.next_u64() as u8; 5]),
        flat_root: (below(rng, 4) != 0).then(|| number(1 + below(rng, 1 << 22) as u32)),
        pages,
        freed,
        adopted,
        moved,
    }
}

fn any_record(rng: &mut SplitMix64) -> Owned {
    match below(rng, 5) {
        0 => Owned::PinMade {
            id: rng.next_u64(),
            epoch: Epoch::new(rng.next_u64()),
            // The directory is in its own order, which is no ascending one.
            directory: (0..below(rng, 5)).map(|_| any_place(rng)).collect(),
            taken_back: any_places(rng, 60),
        },
        1 => Owned::PinReleased {
            id: rng.next_u64(),
            freed: any_places(rng, 60),
        },
        _ => Owned::WriteBack(any_write_back(rng)),
    }
}

/// The one record that `bytes` hold, all of them.
fn framed(bytes: &[u8]) -> Framed<'_> {
    let (framed, len) = read_framed(bytes).expect("a record");
    assert_eq!(len, bytes.len());
    framed
}

/// The payload of the one frame that `bytes` hold.
fn payload(bytes: &[u8]) -> &[u8] {
    let (payload, rest) = read_record(bytes, RecordHeader::MAX_PAYLOAD_LEN).expect("a frame");
    assert!(rest.is_empty());
    payload
}

fn small() -> OwnedWriteBack {
    OwnedWriteBack {
        epoch: Epoch::new(9),
        covers: version(1800),
        counter: Counter::at(Identity::new(0x0001_0203_0405).expect("an identity")),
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
    }
}

fn small_pin() -> Owned {
    Owned::PinMade {
        id: 5,
        epoch: Epoch::new(4),
        directory: vec![place(1, 3), place(1, 2)],
        taken_back: vec![place(1, 12), place(2, 3)],
    }
}

#[test]
fn a_record_gives_back_what_it_was_given() {
    let mut rng = SplitMix64::new(0x10A2);
    let (mut several, mut kinds) = (0, [0; 3]);
    for round in 0..900 {
        let record = any_record(&mut rng);
        let limit = match round % 3 {
            0 => MAX_PART_LEN,
            _ => 1 + below(&mut rng, 90) as usize,
        };
        let bytes = record.written_with(limit).expect("a record");
        let read = framed(&bytes);
        assert_eq!(Owned::of(&read.record().expect("it reads")), record);
        // A record of one part is read where it lies; one of several is
        // joined.
        let body_len = read.body.len();
        assert_eq!(read.parts() as usize, body_len.div_ceil(limit));
        assert_eq!(matches!(read.body, Cow::Borrowed(_)), read.parts() == 1);
        assert_eq!(
            bytes.len(),
            body_len + read.parts() as usize * (8 + PART_HEAD)
        );
        several += usize::from(read.parts() > 1);
        // In its one form: the body is the same whatever the parts are, and
        // what was read writes the same bytes.
        let whole = record.written().expect("a record");
        assert_eq!(framed(&whole).body, read.body);
        assert_eq!(
            Owned::of(&read.record().expect("it reads")).written_with(limit),
            Ok(bytes.clone())
        );
        assert!(!format!("{:?}", read.record()).is_empty());
        match read.record().expect("it reads") {
            Record::WriteBack(read) => {
                let Owned::WriteBack(record) = &record else {
                    panic!("a write-back record");
                };
                kinds[0] += 1;
                // The lists answer by position and by what orders them.
                assert_eq!(read.pages.len(), record.pages.len());
                assert_eq!(read.pages.is_empty(), record.pages.is_empty());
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
            }
            Record::PinMade(_) => kinds[1] += 1,
            Record::PinReleased(_) => kinds[2] += 1,
        }
    }
    // The fixtures hold what the test is about.
    assert!(
        several > 400 && kinds.iter().all(|count| *count > 100),
        "{several} {kinds:?}"
    );
}

#[test]
fn the_bytes_of_a_small_write_back_record() {
    let bytes = Owned::WriteBack(small()).written().expect("a record");
    // The part: a write-back record, its last part, part 0.
    let mut expected = vec![1, 1, 0, 0, 0, 0];
    expected.extend_from_slice(&9u64.to_le_bytes());
    expected.extend_from_slice(&1800u64.to_le_bytes());
    expected.extend_from_slice(&[5, 4, 3, 2, 1]);
    expected.extend_from_slice(&1u32.to_le_bytes());
    for count in [2u32, 2, 1, 1] {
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
    assert_eq!(payload(&bytes), expected);
    assert_eq!(WRITE_BACK_HEAD, 41);
    assert_eq!(bytes.len(), 8 + expected.len());
}

#[test]
fn the_bytes_of_the_records_of_a_pin() {
    let bytes = small_pin().written().expect("a record");
    // The part: a pin made, its last part, part 0.
    let mut expected = vec![2, 1, 0, 0, 0, 0];
    expected.extend_from_slice(&5u64.to_le_bytes());
    expected.extend_from_slice(&4u64.to_le_bytes());
    // Two directory pages, in the directory's order.
    expected.extend_from_slice(&[2, 0, 3, 0, 0, 4, 2, 0, 0, 4]);
    // Two places taken back.
    expected.extend_from_slice(&[2, 0, 0, 0, 12, 0, 0, 4, 3, 0, 0, 8]);
    assert_eq!(payload(&bytes), expected);

    let released = Owned::PinReleased {
        id: 0x0102_0304_0506_0708,
        freed: vec![place(1, 12)],
    };
    let bytes = released.written().expect("a record");
    assert_eq!(
        payload(&bytes),
        [3, 1, 0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1, 1, 0, 0, 0, 12, 0, 0, 4]
    );
    assert_eq!(
        Owned::of(&framed(&bytes).record().expect("it reads")),
        released
    );
    // A pin that held nothing of its own.
    let nothing = Owned::PinReleased {
        id: 6,
        freed: Vec::new(),
    };
    let bytes = nothing.written().expect("a record");
    assert_eq!(payload(&bytes).len(), PART_HEAD + 8 + 4);
    assert_eq!(
        Owned::of(&framed(&bytes).record().expect("it reads")),
        nothing
    );
}

fn fault_of(kind: u8, body: &[u8]) -> Result<(), Fault> {
    match Record::decode(kind, body) {
        Ok(_) => Ok(()),
        Err(Error::Body(fault)) => Err(fault),
        Err(error) => panic!("another error: {error}"),
    }
}

#[test]
fn a_record_that_is_not_in_its_form_is_refused_by_name() {
    let bytes = Owned::WriteBack(small()).written().expect("a record");
    let good = framed(&bytes).body.to_vec();
    assert_eq!(fault_of(1, &good), Ok(()));
    for kind in [0, 4, 9, 255] {
        assert_eq!(fault_of(kind, &good), Err(Fault::RecordKind));
    }
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(1, &bytes)
    };
    // No commit version.
    assert_eq!(with(&|b| b[8..16].fill(0xFF)), Err(Fault::NoVersion));
    // The lists begin behind the head.
    let pages_at = WRITE_BACK_HEAD;
    let freed_at = pages_at + 16;
    let adopted_at = freed_at + 8;
    let moved_at = adopted_at + 8;
    assert_eq!(good.len(), moved_at + 10);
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
    // A count that says more than the record holds, and less.
    assert_eq!(with(&|b| b[25..29].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[37..41].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[37] = 2), Err(Fault::Cut));
    assert_eq!(with(&|b| b[37] = 0), Err(Fault::Trailing));
    assert_eq!(with(&|b| b.push(0)), Err(Fault::Trailing));
    // Cut anywhere.
    for len in 0..good.len() {
        assert_eq!(fault_of(1, &good[..len]), Err(Fault::Cut), "cut at {len}");
    }

    // A pin that is made: its directory's places, the places it takes back.
    let bytes = small_pin().written().expect("a record");
    let good = framed(&bytes).body.to_vec();
    assert_eq!(fault_of(2, &good), Ok(()));
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(2, &bytes)
    };
    let (directory_at, taken_at) = (PIN_HEAD, PIN_HEAD + 8 + 4);
    assert_eq!(
        with(&|b| b[directory_at..directory_at + 4].fill(0)),
        Err(Fault::Place)
    );
    assert_eq!(with(&|b| b[16..18].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(
        with(&|b| b[taken_at - 4..taken_at].fill(0xFF)),
        Err(Fault::Cut)
    );
    assert_eq!(with(&|b| b[taken_at - 4] = 1), Err(Fault::Trailing));
    assert_eq!(with(&|b| b[taken_at + 3] = 8), Err(Fault::Order));
    assert_eq!(
        with(&|b| b[taken_at..taken_at + 4].fill(0)),
        Err(Fault::Place)
    );
    assert_eq!(with(&|b| b.push(0)), Err(Fault::Trailing));
    for len in 0..good.len() {
        assert_eq!(fault_of(2, &good[..len]), Err(Fault::Cut), "cut at {len}");
    }
    // The body of one kind is no body of another.
    assert!(fault_of(1, &good).is_err() && fault_of(3, &good).is_err());

    // A pin that is released.
    let released = Owned::PinReleased {
        id: 6,
        freed: vec![place(1, 12), place(2, 3)],
    };
    let bytes = released.written().expect("a record");
    let good = framed(&bytes).body.to_vec();
    assert_eq!(fault_of(3, &good), Ok(()));
    let with = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        fault_of(3, &bytes)
    };
    assert_eq!(with(&|b| b[8..12].fill(0xFF)), Err(Fault::Cut));
    assert_eq!(with(&|b| b[8] = 1), Err(Fault::Trailing));
    assert_eq!(with(&|b| b[15] = 8), Err(Fault::Order));
    assert_eq!(with(&|b| b[12..16].fill(0)), Err(Fault::Place));
    assert_eq!(with(&|b| b.push(0)), Err(Fault::Trailing));
    for len in 0..good.len() {
        assert_eq!(fault_of(3, &good[..len]), Err(Fault::Cut), "cut at {len}");
    }
}

#[test]
fn the_writers_refuse_lists_that_do_not_ascend() {
    let order = Err(Error::Body(Fault::Order));
    let refused = |change: &dyn Fn(&mut OwnedWriteBack)| {
        let mut record = small();
        change(&mut record);
        Owned::WriteBack(record).written().map(|_| ())
    };
    assert_eq!(refused(&|_| ()), Ok(()));
    assert_eq!(refused(&|r| r.pages.reverse()), order);
    assert_eq!(refused(&|r| r.freed.reverse()), order);
    assert_eq!(refused(&|r| r.freed.push(place(2, 3))), order);
    assert_eq!(refused(&|r| r.adopted.insert(0, r.adopted[0])), order);
    assert_eq!(refused(&|r| r.moved.insert(0, r.moved[0])), order);
    // The places a pin takes back and the places it frees.
    let pin = |directory: Vec<Place>, taken_back: Vec<Place>| {
        let made = Owned::PinMade {
            id: 5,
            epoch: Epoch::new(4),
            directory,
            taken_back,
        };
        made.written().map(|_| ())
    };
    assert_eq!(pin(vec![place(1, 3), place(1, 2)], Vec::new()), Ok(()));
    assert_eq!(pin(Vec::new(), vec![place(2, 3), place(1, 12)]), order);
    assert_eq!(pin(Vec::new(), vec![place(1, 12); 2]), order);
    assert_eq!(
        pin(vec![place(1, 1); 1 << 16], Vec::new()),
        Err(Error::Body(Fault::TooMany))
    );
    // A pin's id is never zero.
    let no_pin = Err(Error::Body(Fault::NoPin));
    let nameless = Owned::PinMade {
        id: 0,
        epoch: Epoch::new(4),
        directory: Vec::new(),
        taken_back: Vec::new(),
    };
    assert_eq!(nameless.written().map(|_| ()), no_pin);
    let nameless = Owned::PinReleased {
        id: 0,
        freed: Vec::new(),
    };
    assert_eq!(nameless.written().map(|_| ()), no_pin);
    assert_eq!(fault_of(2, &[0; PIN_HEAD + 4]), Err(Fault::NoPin));
    assert_eq!(fault_of(3, &[0; 12]), Err(Fault::NoPin));
    let released = |freed: Vec<Place>| Owned::PinReleased { id: 5, freed }.written().map(|_| ());
    assert_eq!(released(vec![place(2, 3), place(1, 12)]), order);
    assert_eq!(released(vec![place(1, 12), place(2, 3)]), Ok(()));
}

/// A part under a right checksum.
fn part(kind: u8, flags: u8, number: u32, chunk: &[u8]) -> Vec<u8> {
    let mut payload = vec![kind, flags];
    payload.extend_from_slice(&number.to_le_bytes());
    payload.extend_from_slice(chunk);
    let mut out = Vec::new();
    write_record(&payload, &mut out).expect("a frame");
    out
}

#[test]
fn a_record_counts_only_when_all_its_parts_are_there() {
    let fault = |bytes: &[u8]| match read_framed(bytes) {
        Ok((_, len)) => {
            assert_eq!(len, bytes.len());
            Ok(())
        }
        Err(Error::Body(fault)) => Err(fault),
        Err(other) => panic!("{other:?}"),
    };
    let released = Owned::PinReleased {
        id: 6,
        freed: vec![place(1, 12), place(2, 3)],
    };
    let bytes = released.written().expect("a record");
    let body = framed(&bytes).body.to_vec();
    assert_eq!(body.len(), 20);
    let join = |parts: &[Vec<u8>]| parts.concat();
    // The same body in one part, in two and in twenty.
    assert_eq!(fault(&part(3, 1, 0, &body)), Ok(()));
    let two = join(&[part(3, 0, 0, &body[..7]), part(3, 1, 1, &body[7..])]);
    assert_eq!(fault(&two), Ok(()));
    assert_eq!(framed(&two).body, body);
    assert_eq!(
        released.written_with(1).map(|bytes| framed(&bytes).parts()),
        Ok(20)
    );
    // The parts count from zero without a gap.
    let numbered = |first: u32, second: u32| {
        join(&[
            part(3, 0, first, &body[..7]),
            part(3, 1, second, &body[7..]),
        ])
    };
    assert_eq!(fault(&numbered(1, 2)), Err(Fault::Order));
    assert_eq!(fault(&numbered(0, 2)), Err(Fault::Order));
    assert_eq!(fault(&numbered(0, 0)), Err(Fault::Order));
    assert_eq!(fault(&part(3, 1, 1, &body)), Err(Fault::Order));
    // All parts of a record are of its kind.
    let mixed = join(&[part(3, 0, 0, &body[..7]), part(1, 1, 1, &body[7..])]);
    assert_eq!(fault(&mixed), Err(Fault::RecordKind));
    // No bit of the flags but the one, no part without a byte, no part
    // without its six bytes.
    assert_eq!(fault(&part(3, 3, 0, &body)), Err(Fault::Reserved));
    assert_eq!(fault(&part(3, 0x80, 0, &body)), Err(Fault::Reserved));
    assert_eq!(fault(&part(3, 1, 0, &[])), Err(Fault::Empty));
    let empty = join(&[part(3, 0, 0, &body), part(3, 1, 1, &[])]);
    assert_eq!(fault(&empty), Err(Fault::Empty));
    let mut short = Vec::new();
    write_record(&[3, 1, 0, 0, 0], &mut short).expect("a frame");
    assert_eq!(fault(&short), Err(Fault::Cut));
    // The joined body is held to the record's form as one part's is.
    let cut = join(&[part(3, 0, 0, &body[..7]), part(3, 1, 1, &body[7..19])]);
    assert_eq!(fault(&cut), Err(Fault::Cut));
    let kind = join(&[part(9, 0, 0, &body[..7]), part(9, 1, 1, &body[7..])]);
    assert_eq!(fault(&kind), Err(Fault::RecordKind));
    // A record whose last part is missing is no record.
    assert!(matches!(
        read_framed(&part(3, 0, 0, &body)),
        Err(Error::Frame(FormatError::Truncated { .. }))
    ));
}

#[test]
fn a_journal_is_its_records_up_to_the_first_that_is_not_whole() {
    let header = FileHeader::new(FileKind::Journal, 3).expect("a header");
    let mut file = Vec::new();
    write_file_start(&header, &mut file).expect("a journal file");
    let mut rng = SplitMix64::new(0x7A11);
    let mut written = Vec::new();
    for round in 0..8 {
        let at = file.len() as u64;
        let record = any_record(&mut rng);
        // Every third record in parts of 50 bytes.
        let limit = match round % 3 {
            2 => 50,
            _ => MAX_PART_LEN,
        };
        file.extend_from_slice(&record.written_with(limit).expect("a record"));
        written.push((at, record));
    }
    let whole = file.len();
    let read = |file: &[u8]| {
        let (found, mut scan) = scan(file).expect("a journal file");
        assert_eq!(found, header);
        let mut records = Vec::new();
        for (at, framed) in scan.by_ref() {
            records.push((at, Owned::of(&framed.record().expect("the scan read it"))));
        }
        assert!(scan.next().is_none());
        (records, scan.valid_len(), scan.failure())
    };
    assert_eq!(read(&file), (written.clone(), whole as u64, None));
    let ends: Vec<usize> = (written.iter().skip(1))
        .map(|record| record.0 as usize)
        .chain([whole])
        .collect();
    assert!(
        ends.windows(2).any(|pair| pair[1] - pair[0] > 3 * 64),
        "a record of several parts"
    );
    // The records that lie whole before `at`, and where the last ends.
    let before = |at: usize| {
        let records = ends.iter().take_while(|end| **end <= at).count();
        (records, ends[..records].last().copied().unwrap_or(20))
    };
    // Cut anywhere, the journal is the records that are whole: a record
    // some of whose parts are there is none.
    for len in 20..=whole {
        let (records, valid, failure) = read(&file[..len]);
        let (count, end) = before(len);
        assert_eq!(records, written[..count], "cut at {len}");
        assert_eq!(valid, end as u64);
        match failure {
            None => assert_eq!(len, end),
            Some(Error::Frame(FormatError::Truncated { .. })) => assert!(len > end),
            other => panic!("{other:?} at {len}"),
        }
    }
    // A flipped bit ends the journal before the record it is in.
    for at in (20..whole).step_by(3) {
        let mut damaged = file.clone();
        damaged[at] ^= 1 << (at % 8);
        let (records, valid, failure) = read(&damaged);
        let (count, end) = before(at);
        assert_eq!(records, written[..count], "damaged at {at}");
        assert_eq!(valid, end as u64);
        assert!(failure.is_some());
    }
    // A record of no kind, under a right checksum, does too.
    let third = written[2].0 as usize;
    let mut other = file[..third].to_vec();
    other.extend_from_slice(&part(9, 1, 0, &[9, 9, 9]));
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
fn no_bytes_make_the_reader_panic() {
    let mut rng = SplitMix64::new(0xBAD0);
    let mut read = 0;
    for round in 0..6000 {
        // Random bodies, and bodies of records with a byte changed.
        let (kind, body) = match round % 2 {
            0 => {
                let len = below(&mut rng, 120) as usize;
                (1 + below(&mut rng, 3) as u8, rng.bytes(len))
            }
            _ => {
                let bytes = any_record(&mut rng).written().expect("a record");
                let framed = framed(&bytes);
                let mut body = framed.body.to_vec();
                let at = below(&mut rng, body.len() as u64) as usize;
                body[at] ^= 1 << below(&mut rng, 8);
                (framed.kind, body)
            }
        };
        if let Ok(record) = Record::decode(kind, &body) {
            // What reads is in its one form.
            let bytes = Owned::of(&record).written().expect("it was read");
            assert_eq!(framed(&bytes).body, body);
            read += 1;
        }
        // The same bytes as a file's tail, in parts of any length.
        let mut file = FileHeader::new(FileKind::Journal, 1)
            .expect("a header")
            .encode()
            .to_vec();
        let limit = 1 + below(&mut rng, 40) as usize;
        let _ = write_parts(kind, &body, limit, &mut file);
        let extra = below(&mut rng, 30) as usize;
        file.extend_from_slice(&rng.bytes(extra));
        let (_, scan) = scan(&file).expect("a journal file");
        let _ = scan.count();
    }
    assert!(read > 300, "{read} changed records were records");
}

#[test]
fn a_list_is_whole_items_and_pins_say_how_many_they_are() {
    assert_eq!(
        List::<Place>::new(&[12, 0, 0, 4, 1]).err(),
        Some(Fault::Cut)
    );
    assert_eq!(List::<Moved>::new(&[0; 9]).err(), Some(Fault::Cut));
    let list = List::<Place>::new(&[12, 0, 0, 4]).expect("a list");
    assert_eq!((list.len(), list.is_empty()), (1, false));
    assert_eq!(list.as_bytes(), [12, 0, 0, 4]);

    let pin = PinParts {
        id: 5,
        epoch: Epoch::new(4),
        directory: &[place(1, 3)],
    };
    let mut bytes = Vec::new();
    Pins::encode(&[pin], &mut bytes).expect("pins");
    let pins = Pins::read(&mut Fields::new(&bytes), 1).expect("pins");
    assert_eq!((pins.len(), pins.is_empty()), (1, false));
    assert!(format!("{pins:?}").contains("id: 5"));
    let none = Pins::read(&mut Fields::new(&[]), 0).expect("no pin");
    assert_eq!((none.len(), none.is_empty()), (0, true));
}
