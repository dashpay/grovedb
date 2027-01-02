use super::*;
use crate::{
    error::FormatError,
    test_util::SplitMix64,
    v2::{
        ids::{Generation, Slot},
        page::Hash,
        rows::{Column, Columns, End, Row},
        spine::{
            tests::{number, place},
            Heights, ValueKind,
        },
    },
};

fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

fn identity(raw: u64) -> Identity {
    Identity::new(raw).expect("an identity")
}

fn generation(raw: u64) -> Generation {
    Generation::new(raw).expect("a generation")
}

fn node_place(page: u32, slot: usize) -> NodePlace {
    NodePlace::new(number(page), Slot::new(slot).expect("a slot"))
}

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedLink {
    child: Identity,
    hint: Option<NodePlace>,
    key: Vec<u8>,
    hash: Hash,
    heights: Heights,
    aggregate: Vec<u8>,
}

impl OwnedLink {
    fn link(&self) -> LogLink<'_> {
        LogLink {
            child: self.child,
            hint: self.hint,
            key: &self.key,
            hash: &self.hash,
            heights: self.heights,
            aggregate: &self.aggregate,
        }
    }

    fn of(link: &LogLink<'_>) -> Self {
        Self {
            child: link.child,
            hint: link.hint,
            key: link.key.to_vec(),
            hash: *link.hash,
            heights: link.heights,
            aggregate: link.aggregate.to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnedValue {
    Stated(Vec<u8>),
    Kept { len: u32, kind: ValueKind },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnedHosting {
    Nothing,
    Under,
    Merks(Vec<LogMerk>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedRecord {
    identity: Identity,
    hint: Option<NodePlace>,
    key: Vec<u8>,
    left: Option<OwnedLink>,
    right: Option<OwnedLink>,
    feature: Vec<u8>,
    value_hash: Option<Hash>,
    hosting: OwnedHosting,
    value: OwnedValue,
}

impl OwnedRecord {
    fn leaf(identity_of: u64, key: &[u8], value: &[u8]) -> Self {
        Self {
            identity: identity(identity_of),
            hint: None,
            key: key.to_vec(),
            left: None,
            right: None,
            feature: vec![0],
            value_hash: None,
            hosting: OwnedHosting::Nothing,
            value: OwnedValue::Stated(value.to_vec()),
        }
    }

    fn record(&self) -> LogRecord<'_> {
        LogRecord {
            identity: self.identity,
            hint: self.hint,
            key: &self.key,
            left: self.left.as_ref().map(OwnedLink::link),
            right: self.right.as_ref().map(OwnedLink::link),
            feature: &self.feature,
            value_hash: self.value_hash.as_ref(),
            hosting: match &self.hosting {
                OwnedHosting::Nothing => LogHosting::Nothing,
                OwnedHosting::Under => LogHosting::Under,
                OwnedHosting::Merks(merks) => {
                    LogHosting::Merks(LogMerks::new(merks).expect("one to four Merks"))
                }
            },
            value: match &self.value {
                OwnedValue::Stated(value) => LogValue::whole(value),
                OwnedValue::Kept { len, kind } => LogValue::Kept {
                    len: *len,
                    kind: *kind,
                },
            },
        }
    }

    /// What an entry holds: of a stated value, the bytes that are in it.
    fn of(record: &LogRecord<'_>) -> Self {
        Self {
            identity: record.identity,
            hint: record.hint,
            key: record.key.to_vec(),
            left: record.left.as_ref().map(OwnedLink::of),
            right: record.right.as_ref().map(OwnedLink::of),
            feature: record.feature.to_vec(),
            value_hash: record.value_hash.copied(),
            hosting: match record.hosting {
                LogHosting::Nothing => OwnedHosting::Nothing,
                LogHosting::Under => OwnedHosting::Under,
                LogHosting::Merks(merks) => {
                    assert_eq!(merks.len(), merks.iter().count());
                    assert!(!merks.is_empty());
                    OwnedHosting::Merks(merks.iter().collect())
                }
            },
            value: match record.value {
                LogValue::Stated { here, .. } => OwnedValue::Stated(here.to_vec()),
                LogValue::Kept { len, kind } => OwnedValue::Kept { len, kind },
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedChange {
    identity: Identity,
    hint: Option<NodePlace>,
    hashes: [Option<Hash>; 3],
    heights: [Option<Heights>; 2],
    bytes: [Option<Vec<u8>>; 3],
}

impl OwnedChange {
    fn change(&self) -> Change<'_> {
        Change {
            identity: self.identity,
            hint: self.hint,
            left_hash: self.hashes[0].as_ref(),
            right_hash: self.hashes[1].as_ref(),
            value_hash: self.hashes[2].as_ref(),
            left_heights: self.heights[0],
            right_heights: self.heights[1],
            left_aggregate: self.bytes[0].as_deref(),
            right_aggregate: self.bytes[1].as_deref(),
            feature: self.bytes[2].as_deref(),
        }
    }

    fn of(hashes: &Change<'_>) -> Self {
        Self {
            identity: hashes.identity,
            hint: hashes.hint,
            hashes: [hashes.left_hash, hashes.right_hash, hashes.value_hash].map(|h| h.copied()),
            heights: [hashes.left_heights, hashes.right_heights],
            bytes: [
                hashes.left_aggregate,
                hashes.right_aggregate,
                hashes.feature,
            ]
            .map(|bytes| bytes.map(<[u8]>::to_vec)),
        }
    }
}

/// The key of a flat record, as the flat tree has it.
fn record_key(column: Column, prefix: &Prefix, generation: Generation, key: &[u8]) -> Vec<u8> {
    let row = Row::Record {
        column,
        prefix,
        generation,
        key,
    };
    row.key().expect("a key")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnedNamespace {
    prefix: Prefix,
    generation: Generation,
    tree_type: u8,
    columns: Columns,
    unlinked: bool,
    unhosted: Option<LogUnhosted>,
}

impl OwnedNamespace {
    fn entry(&self) -> LogNamespace<'_> {
        LogNamespace {
            prefix: &self.prefix,
            generation: self.generation,
            tree_type: self.tree_type,
            columns: self.columns,
            unlinked: self.unlinked,
            unhosted: self.unhosted,
        }
    }

    fn of(entry: &LogNamespace<'_>) -> Self {
        Self {
            prefix: *entry.prefix,
            generation: entry.generation,
            tree_type: entry.tree_type,
            columns: entry.columns,
            unlinked: entry.unlinked,
            unhosted: entry.unhosted,
        }
    }
}

/// A Merk entry that owns its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnedMerk {
    Hosted(Generation),
    Base(Generation),
    Unhosted(Generation, Prefix),
}

impl OwnedMerk {
    fn entry(&self) -> MerkEntry<'_> {
        match self {
            Self::Hosted(generation) => MerkEntry::Hosted(*generation),
            Self::Base(generation) => MerkEntry::Base(*generation),
            Self::Unhosted(generation, prefix) => MerkEntry::Unhosted(*generation, prefix),
        }
    }

    fn of(entry: MerkEntry<'_>) -> Self {
        match entry {
            MerkEntry::Hosted(generation) => Self::Hosted(generation),
            MerkEntry::Base(generation) => Self::Base(generation),
            MerkEntry::Unhosted(generation, prefix) => Self::Unhosted(generation, *prefix),
        }
    }
}

/// One thing a writer is told.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    Merk(OwnedMerk),
    Record(OwnedRecord),
    Change(OwnedChange),
    Removed(Identity, Option<NodePlace>, Vec<u8>),
    FlatPut(Vec<u8>, Vec<u8>),
    FlatRemove(Vec<u8>),
    Adopted(Adopted),
    Namespace(OwnedNamespace),
    Dropped(OwnedNamespace),
}

impl Op {
    fn write(&self, writer: &mut GroupWriter<'_>) -> Result<(), Error> {
        match self {
            Self::Merk(merk) => writer.merk(merk.entry()),
            Self::Record(record) => writer.record(&record.record()),
            Self::Change(change) => writer.change(&change.change()),
            Self::Removed(identity, hint, key) => writer.removed(*identity, *hint, key),
            Self::FlatPut(key, value) => writer.flat_put(key, value),
            Self::FlatRemove(key) => writer.flat_remove(key),
            Self::Adopted(adopted) => writer.adopted(*adopted),
            Self::Namespace(entry) => writer.namespace(&entry.entry()),
            Self::Dropped(record) => writer.dropped(&record.entry()),
        }
    }
}

/// What a group says, as what its writer was told: the bytes of a value
/// that go on behind its entry are joined to it. Answers with them how many
/// entries of value bytes the group has.
fn ops_of(group: &Group<'_>) -> (Vec<Op>, usize) {
    let mut ops = Vec::new();
    let mut entries = group.entries();
    assert_eq!(entries.next(), Some(Entry::Counter(group.counter())));
    let (mut owed, mut continued) = (0, 0);
    for entry in entries {
        if let Entry::ValueBytes(bytes) = entry {
            let (Some(Op::Record(OwnedRecord {
                value: OwnedValue::Stated(value),
                ..
            }))
            | Some(Op::FlatPut(_, value))) = ops.last_mut()
            else {
                panic!("bytes of a value behind an entry that states none");
            };
            value.extend_from_slice(bytes);
            owed -= bytes.len() as u32;
            continued += 1;
            continue;
        }
        assert_eq!(owed, 0, "an entry before the end of a value");
        owed = entry.missing();
        ops.push(match entry {
            Entry::Merk(merk) => Op::Merk(OwnedMerk::of(merk)),
            Entry::Record(record) => Op::Record(OwnedRecord::of(&record)),
            Entry::Change(hashes) => Op::Change(OwnedChange::of(&hashes)),
            Entry::Removed {
                identity,
                hint,
                key,
            } => Op::Removed(identity, hint, key.to_vec()),
            Entry::FlatPut { key, value } => {
                let LogValue::Stated { here, .. } = value else {
                    panic!("a flat record that keeps its value");
                };
                Op::FlatPut(key.to_vec(), here.to_vec())
            }
            Entry::FlatRemove(key) => Op::FlatRemove(key.to_vec()),
            Entry::Adopted(adopted) => Op::Adopted(adopted),
            Entry::Namespace(entry) => Op::Namespace(OwnedNamespace::of(&entry)),
            Entry::Dropped(record) => Op::Dropped(OwnedNamespace::of(&record)),
            Entry::Counter(_) | Entry::ValueBytes(_) => panic!("a second counter"),
        });
    }
    assert_eq!(owed, 0, "a group that ends inside a value");
    (ops, continued)
}

/// The parts of a group: for each whether it is the last, its number and
/// the bytes of its entries.
fn parts_of<'a>(group: &Group<'a>) -> Vec<(bool, u32, &'a [u8])> {
    let mut rest = group.records;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (payload, behind) = read_record(rest, usize::MAX).expect("a frame");
        let part = read_part(payload).expect("a part");
        assert_eq!(part.version, group.version());
        parts.push((part.last, part.part, part.entries));
        rest = behind;
    }
    parts
}

fn any_identity(rng: &mut SplitMix64) -> Identity {
    identity(1 + below(rng, (1 << 40) - 1))
}

fn any_hint(rng: &mut SplitMix64) -> Option<NodePlace> {
    match below(rng, 3) {
        0 => None,
        _ => Some(node_place(
            1 + below(rng, 1 << 22) as u32,
            below(rng, 255) as usize,
        )),
    }
}

fn any_bytes(rng: &mut SplitMix64, max: u64) -> Vec<u8> {
    let len = below(rng, max + 1) as usize;
    rng.bytes(len)
}

fn any_hash(rng: &mut SplitMix64) -> Hash {
    rng.bytes(32).try_into().expect("32 bytes")
}

fn any_heights(rng: &mut SplitMix64) -> Heights {
    Heights {
        left: rng.next_u64() as u8,
        right: rng.next_u64() as u8,
    }
}

fn any_prefix(rng: &mut SplitMix64) -> Prefix {
    any_hash(rng)
}

fn any_generation(rng: &mut SplitMix64) -> Generation {
    generation(1 + below(rng, (1 << 40) - 1))
}

fn any_merk(rng: &mut SplitMix64) -> OwnedMerk {
    let generation = any_generation(rng);
    match below(rng, 3) {
        0 => OwnedMerk::Hosted(generation),
        1 => OwnedMerk::Base(generation),
        _ => OwnedMerk::Unhosted(generation, any_prefix(rng)),
    }
}

fn any_link(rng: &mut SplitMix64, short: bool) -> OwnedLink {
    OwnedLink {
        child: any_identity(rng),
        hint: any_hint(rng),
        key: any_bytes(rng, 40),
        hash: any_hash(rng),
        heights: any_heights(rng),
        aggregate: match short {
            true => vec![0],
            false => any_bytes(rng, 17),
        },
    }
}

fn any_record(rng: &mut SplitMix64, longest: u64) -> OwnedRecord {
    let short = below(rng, 4) != 0;
    let kept = below(rng, 4) == 0;
    let link = |rng: &mut SplitMix64| (below(rng, 2) == 0).then(|| any_link(rng, short));
    OwnedRecord {
        identity: any_identity(rng),
        hint: any_hint(rng),
        key: any_bytes(rng, 40),
        left: link(rng),
        right: link(rng),
        feature: match short {
            true => vec![0],
            false => any_bytes(rng, 9),
        },
        value_hash: (kept || below(rng, 2) == 0).then(|| any_hash(rng)),
        hosting: match below(rng, 6) {
            0 => OwnedHosting::Under,
            1 => OwnedHosting::Merks(
                (0..1 + below(rng, 4))
                    .map(|_| LogMerk {
                        tree_type: rng.next_u64() as u8,
                        generation: any_generation(rng),
                        root: (below(rng, 4) != 0).then(|| (any_identity(rng), any_hint(rng))),
                        unlinked: below(rng, 2) == 0,
                    })
                    .collect(),
            ),
            _ => OwnedHosting::Nothing,
        },
        value: match kept {
            true => OwnedValue::Kept {
                len: rng.next_u64() as u32 >> below(rng, 32),
                kind: ValueKind([rng.next_u64() as u8, rng.next_u64() as u8]),
            },
            false => OwnedValue::Stated(any_value(rng, longest)),
        },
    }
}

/// A value: most are short, one in eight is up to `longest` bytes.
fn any_value(rng: &mut SplitMix64, longest: u64) -> Vec<u8> {
    match below(rng, 8) {
        0 => any_bytes(rng, longest),
        _ => any_bytes(rng, 150),
    }
}

fn any_change(rng: &mut SplitMix64) -> OwnedChange {
    let mask = 1 + below(rng, 255);
    let has = |bit: u32| (mask >> bit) & 1 != 0;
    OwnedChange {
        identity: any_identity(rng),
        hint: any_hint(rng),
        hashes: [0, 1, 2].map(|bit| has(bit).then(|| any_hash(rng))),
        heights: [3, 4].map(|bit| has(bit).then(|| any_heights(rng))),
        bytes: [5, 6, 7].map(|bit| has(bit).then(|| any_bytes(rng, 17))),
    }
}

/// The key of a row of the flat tree: one that a flat put may name, or
/// with `any` every row.
fn any_row_key(rng: &mut SplitMix64, any: bool) -> Vec<u8> {
    let prefix = any_prefix(rng);
    let generation = any_generation(rng);
    let line = Column::RECORDS[below(rng, 4) as usize];
    let end = [End::Low, End::High][below(rng, 2) as usize];
    let key = any_bytes(rng, 300);
    let row = match below(rng, if any { 9 } else { 7 }) {
        0..=3 => Row::Record {
            column: line,
            prefix: &prefix,
            generation,
            key: &key,
        },
        4 => Row::Mark {
            line,
            prefix: &prefix,
        },
        5 => Row::Bound { line, end },
        6 => Row::Fringe {
            line,
            end,
            prefix: &prefix,
        },
        7 => Row::Namespace {
            prefix: &prefix,
            generation,
        },
        _ => Row::Drop {
            prefix: &prefix,
            generation,
        },
    };
    row.key().expect("a key")
}

fn any_namespace(rng: &mut SplitMix64, dropped: bool) -> OwnedNamespace {
    let mut columns = Columns::NONE;
    for column in Column::RECORDS {
        if below(rng, 2) == 0 {
            columns = columns.with(column).expect("a column of records");
        }
    }
    let unhosted = (dropped || below(rng, 3) != 0).then(|| LogUnhosted {
        root: (below(rng, 4) != 0).then(|| (any_identity(rng), any_hint(rng))),
    });
    let unlinked = below(rng, 2) == 0;
    if unlinked {
        columns = columns.with(Column::Data).expect("a column of records");
    }
    if unhosted.is_none() && columns.is_empty() {
        columns = columns.with(Column::Aux).expect("a column of records");
    }
    OwnedNamespace {
        prefix: any_prefix(rng),
        generation: any_generation(rng),
        tree_type: rng.next_u64() as u8,
        columns,
        unlinked,
        unhosted,
    }
}

/// What one commit tells its writer: node entries only behind a Merk.
fn any_ops(rng: &mut SplitMix64, longest: u64) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut in_merk = false;
    for _ in 0..below(rng, 30) {
        let op = match below(rng, 14) {
            0 => Op::Merk(any_merk(rng)),
            1..=3 => Op::Record(any_record(rng, longest)),
            4..=7 => Op::Change(any_change(rng)),
            8 => Op::Removed(any_identity(rng), any_hint(rng), any_bytes(rng, 40)),
            9 => Op::FlatPut(any_row_key(rng, false), any_value(rng, longest)),
            10 => Op::FlatRemove(any_row_key(rng, true)),
            11 => Op::Namespace(any_namespace(rng, false)),
            12 => Op::Dropped(any_namespace(rng, true)),
            _ => Op::Adopted(Adopted {
                page: number(1 + below(rng, 1 << 22) as u32),
                place: place(1 + below(rng, 63) as u8, 1 + below(rng, 1 << 20) as u32),
            }),
        };
        let of_a_node = matches!(op, Op::Record(_) | Op::Change(_) | Op::Removed(..));
        if of_a_node && !in_merk {
            ops.push(Op::Merk(any_merk(rng)));
        }
        in_merk |= of_a_node || matches!(op, Op::Merk(..));
        ops.push(op);
    }
    ops
}

fn header() -> FileHeader {
    FileHeader::new(FileKind::Log, 7).expect("a header")
}

/// The groups of a file: where each begins, its version, its counter and
/// what its writer was told.
type Written = Vec<(u64, CommitVersion, Counter, Vec<Op>)>;

/// A log file with the groups of `commits`, written with parts of `limit`
/// bytes.
fn file_of(start: &LogStart, limit: usize, commits: Vec<(Counter, Vec<Op>)>) -> (Vec<u8>, Written) {
    let mut file = Vec::new();
    write_file_start(&header(), start, &mut file).expect("a log file");
    assert_eq!(file.len() as u64, FIRST_ITEM_OFFSET);
    let mut written = Vec::new();
    let mut version = start.after;
    for (counter, ops) in commits {
        version = version.next().expect("a version");
        let at = file.len();
        let mut writer = GroupWriter::with_limit(version, counter, &mut file, limit);
        for op in &ops {
            op.write(&mut writer).expect("an entry");
        }
        assert_eq!(writer.encoded_len(), writer.out.len() - at);
        let len = writer.finish().expect("a group");
        assert_eq!(file.len(), at + len);
        written.push((at as u64, version, counter, ops));
    }
    (file, written)
}

/// What a scan of `file` gives, with the length of the valid part and why
/// the scan ended.
fn read(file: &[u8]) -> (Written, u64, Option<Error>) {
    let (_, start, mut scan) = scan(file).expect("a log file");
    let mut groups = Vec::new();
    let mut version = start.after;
    for (at, group) in scan.by_ref() {
        version = group.version();
        groups.push((at, version, group.counter(), ops_of(&group).0));
    }
    assert_eq!(scan.next(), None);
    assert_eq!(scan.version(), version);
    (groups, scan.valid_len(), scan.failure())
}

#[test]
fn groups_give_back_what_they_were_given() {
    let (mut many_parts, mut continued, mut groups) = (0, 0, 0);
    for seed in 0..400 {
        let mut rng = SplitMix64::new(0x106 + seed);
        let start = LogStart {
            base: below(&mut rng, 1 << 40),
            after: version(below(&mut rng, 1000)),
        };
        let limit = match seed % 3 {
            0 => MAX_ENTRIES_LEN,
            _ => 512 + below(&mut rng, 2048) as usize,
        };
        let commits = (0..1 + below(&mut rng, 4))
            .map(|_| {
                let counter = match below(&mut rng, 8) {
                    0 => Counter::NONE,
                    _ => Counter::at(any_identity(&mut rng)),
                };
                (counter, any_ops(&mut rng, 9000))
            })
            .collect();
        let (file, written) = file_of(&start, limit, commits);
        let (found, found_start, scan) = scan(&file).expect("a log file");
        assert_eq!((found, found_start), (header(), start));
        for (_, group) in scan {
            let parts = parts_of(&group);
            // The parts count from zero, only the last says it is the last,
            // and none is longer than the limit.
            for (number, (last, part, entries)) in parts.iter().enumerate() {
                assert_eq!(*part as usize, number);
                assert_eq!(*last, number == parts.len() - 1);
                assert!(!entries.is_empty() && entries.len() <= limit);
            }
            many_parts += usize::from(parts.len() > 1);
            continued += ops_of(&group).1;
            groups += 1;
        }
        assert_eq!(
            read(&file),
            (written, file.len() as u64, None),
            "seed {seed}"
        );
    }
    // The fixtures hold what the test is about.
    assert!(groups > 800 && many_parts > 200 && continued > 100);
    println!("{groups} groups, {many_parts} of several parts, {continued} entries of value bytes");
}

fn payload(framed: &[u8]) -> &[u8] {
    let (payload, rest) = read_record(framed, usize::MAX).expect("a frame");
    assert!(rest.is_empty());
    payload
}

#[test]
fn the_bytes_of_a_small_group() {
    let mut out = vec![0xEE];
    let mut writer = GroupWriter::new(version(9), Counter::at(identity(0x0A0B)), &mut out);
    writer
        .merk(MerkEntry::Hosted(generation(3)))
        .expect("an entry");
    let hashes = Change {
        left_hash: Some(&[0x11; 32]),
        ..Change::of(identity(5), Some(node_place(0x0102, 6)))
    };
    writer.change(&hashes).expect("an entry");
    writer
        .removed(identity(6), None, b"gone")
        .expect("an entry");
    let name = record_key(Column::Aux, &[8; 32], generation(4), b"key");
    writer.flat_put(&name, b"value").expect("an entry");
    writer.flat_remove(&name).expect("an entry");
    let adopted = Adopted {
        page: number(0x0A),
        place: place(3, 0x0B),
    };
    writer.adopted(adopted).expect("an entry");
    let len = writer.finish().expect("a group");
    assert_eq!(out[0], 0xEE);
    assert_eq!(len, out.len() - 1);

    let mut entries = Vec::new();
    // The counter.
    entries.extend([16, 0x0B, 0x0A, 0, 0, 0]);
    // The Merk, which an element hosts: its generation.
    entries.extend([17, 3, 0, 0, 0, 0]);
    // What changed of a node: 44 bytes with one hash.
    let hashes_at = entries.len();
    entries.push(19);
    entries.extend([5, 0, 0, 0, 0]);
    entries.extend([0x02, 0x01, 0, 0, 6]);
    entries.push(0b1);
    entries.extend([0x11; 32]);
    assert_eq!(entries.len() - hashes_at, 44);
    // The node that was removed, with no hint, and its key.
    entries.push(20);
    entries.extend([6, 0, 0, 0, 0]);
    entries.extend([0; 5]);
    entries.extend([4, b'g', b'o', b'n', b'e']);
    // The flat record that was written: its key of 41 bytes is column 2,
    // the prefix, the generation with its highest byte first, and the
    // record's own key.
    entries.extend([22, 0, 41, 0, 2]);
    entries.extend([8; 32]);
    entries.extend([0, 0, 0, 0, 4]);
    entries.extend(b"key");
    entries.push(5);
    entries.extend(b"value");
    // The flat record that was removed.
    entries.extend([23, 41, 0, 2]);
    entries.extend([8; 32]);
    entries.extend([0, 0, 0, 0, 4]);
    entries.extend(b"key");
    // The page that was adopted: its number, and its place in file 3.
    entries.push(24);
    entries.extend([0x0A, 0, 0, 0]);
    entries.extend((3u32 << 26 | 0x0B).to_le_bytes());

    // The part: a group part, the last, of version 9, part 0.
    let mut part = vec![4, 1];
    part.extend(9u64.to_le_bytes());
    part.extend(0u32.to_le_bytes());
    part.extend((entries.len() as u32).to_le_bytes());
    part.extend(&entries);
    assert_eq!(payload(&out[1..]), part);
}

fn written(entry: &Entry<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    entry.write(&mut out).expect("an entry");
    out
}

fn entry_of(bytes: &[u8]) -> Result<Entry<'_>, Fault> {
    let mut fields = Fields::new(bytes);
    let entry = Entry::read(&mut fields)?;
    assert!(fields.is_empty(), "bytes behind the entry");
    Ok(entry)
}

/// A record with everything a record can have.
fn full_record() -> OwnedRecord {
    OwnedRecord {
        identity: identity(0x0001_0203_0405),
        hint: Some(node_place(9, 2)),
        key: b"node".to_vec(),
        left: Some(OwnedLink {
            child: identity(0x21),
            hint: None,
            key: b"l".to_vec(),
            hash: [0xA1; 32],
            heights: Heights { left: 2, right: 1 },
            aggregate: vec![1, 7],
        }),
        right: Some(OwnedLink {
            child: identity(0x22),
            hint: Some(node_place(0x0A0B_0C0D, 254)),
            key: b"rr".to_vec(),
            hash: [0xA2; 32],
            heights: Heights { left: 0, right: 0 },
            aggregate: vec![0],
        }),
        feature: vec![4, 9, 9],
        value_hash: Some([0xA3; 32]),
        hosting: OwnedHosting::Merks(vec![
            LogMerk {
                tree_type: 5,
                generation: generation(0x31),
                root: Some((identity(0x32), Some(node_place(0x33, 4)))),
                unlinked: false,
            },
            LogMerk {
                tree_type: 0,
                generation: generation(0x34),
                root: None,
                unlinked: true,
            },
        ]),
        value: OwnedValue::Kept {
            len: 300,
            kind: ValueKind([6, 1]),
        },
    }
}

#[test]
fn the_bytes_of_a_record() {
    let full = full_record();
    let mut bytes = vec![18];
    bytes.extend([5, 4, 3, 2, 1]);
    bytes.extend([9, 0, 0, 0, 2]);
    // Both links, a kept value, features written out, hosting.
    bytes.push(0b011_0111);
    bytes.extend([4, b'n', b'o', b'd', b'e']);
    // The left link: child, no hint, key, hash, heights, aggregate.
    bytes.extend([0x21, 0, 0, 0, 0]);
    bytes.extend([0; 5]);
    bytes.extend([1, b'l']);
    bytes.extend([0xA1; 32]);
    bytes.extend([2, 1]);
    bytes.extend([2, 1, 7]);
    // The right link.
    bytes.extend([0x22, 0, 0, 0, 0]);
    bytes.extend([0x0D, 0x0C, 0x0B, 0x0A, 254]);
    bytes.extend([2, b'r', b'r']);
    bytes.extend([0xA2; 32]);
    bytes.extend([0, 0]);
    bytes.extend([1, 0]);
    // The feature, the value hash.
    bytes.extend([3, 4, 9, 9]);
    bytes.extend([0xA3; 32]);
    // Two hosted Merks: one with a root, one with no root and an unlinked
    // record.
    bytes.push(2);
    bytes.extend([0b01, 5, 0x31, 0, 0, 0, 0]);
    bytes.extend([0x32, 0, 0, 0, 0, 0x33, 0, 0, 0, 4]);
    bytes.extend([0b10, 0, 0x34, 0, 0, 0, 0]);
    // The value that is kept: its length, 300, and its kind.
    bytes.extend([0xAC, 0x02, 6, 1]);
    assert_eq!(written(&Entry::Record(full.record())), bytes);
    assert_eq!(entry_of(&bytes), Ok(Entry::Record(full.record())));

    // A leaf that states its value, in the short form: 14 bytes and the
    // key and the value.
    let leaf = OwnedRecord::leaf(7, b"k", b"val");
    let mut bytes = vec![18, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    bytes.push(0b000_1000);
    bytes.extend([1, b'k']);
    bytes.extend([3, b'v', b'a', b'l']);
    assert_eq!(written(&Entry::Record(leaf.record())), bytes);
    assert_eq!(entry_of(&bytes), Ok(Entry::Record(leaf.record())));

    // Something hangs under a node whose element is no tree.
    let under = OwnedRecord {
        hosting: OwnedHosting::Under,
        ..leaf.clone()
    };
    let bytes = written(&Entry::Record(under.record()));
    assert_eq!(bytes[11], 0b010_1000);
    assert_eq!(bytes[14], 0x80);
    assert_eq!(entry_of(&bytes), Ok(Entry::Record(under.record())));
}

/// The entry of `record` with the byte at `at` changed by `change`.
fn changed(record: &OwnedRecord, at: usize, change: impl Fn(u8) -> u8) -> Vec<u8> {
    let mut bytes = written(&Entry::Record(record.record()));
    bytes[at] = change(bytes[at]);
    bytes
}

#[test]
fn an_entry_that_is_not_in_its_form_is_refused_by_name() {
    let fault = |bytes: &[u8]| entry_of(bytes).map(|_| ());
    let full = full_record();
    let leaf = OwnedRecord::leaf(7, b"k", b"val");
    // Where the fields of the full record lie.
    let (flags, left, right) = (11, 17, 17 + 5 + 5 + 2 + 32 + 2 + 3);
    let hosting = right + 5 + 5 + 3 + 32 + 2 + 2 + 4 + 32;

    // No kind of entry.
    for kind in [0, 1, 4, 15, 29, 255] {
        assert_eq!(fault(&[kind, 0, 0, 0, 0, 0, 0]), Err(Fault::RecordKind));
    }
    // A record.
    assert_eq!(fault(&changed(&full, 1, |_| 0)), Ok(()));
    let mut no_identity = written(&Entry::Record(full.record()));
    no_identity[1..6].fill(0);
    assert_eq!(fault(&no_identity), Err(Fault::NoIdentity));
    let mut slot_only = written(&Entry::Record(leaf.record()));
    slot_only[10] = 3;
    assert_eq!(fault(&slot_only), Err(Fault::NoPage));
    assert_eq!(fault(&changed(&full, 10, |_| 255)), Err(Fault::NoSlot));
    assert_eq!(
        fault(&changed(&full, flags, |f| f | 0x80)),
        Err(Fault::Reserved)
    );
    // A kept value with no value hash, and one that goes on.
    assert_eq!(
        fault(&changed(&full, flags, |f| f | 8)),
        Err(Fault::ValueHash)
    );
    assert_eq!(
        fault(&changed(&full, flags, |f| f | 0x40)),
        Err(Fault::ValueHash)
    );
    // A child that is no identity, a hint that is no place.
    let mut no_child = written(&Entry::Record(full.record()));
    no_child[left..left + 5].fill(0);
    assert_eq!(fault(&no_child), Err(Fault::NoIdentity));
    assert_eq!(
        fault(&changed(&full, right + 9, |_| 255)),
        Err(Fault::NoSlot)
    );
    // The hosting byte, and the flags and the generation of a hosted Merk.
    assert_eq!(full_bytes_at(hosting), 2);
    for byte in [0, 5, 7, 0x81, 0x82, 0xFF] {
        assert_eq!(
            fault(&changed(&full, hosting, |_| byte)),
            Err(Fault::Hosting)
        );
    }
    for bit in [4, 8, 0x80] {
        assert_eq!(
            fault(&changed(&full, hosting + 1, |f| f | bit)),
            Err(Fault::HostedFlags)
        );
    }
    assert_eq!(
        fault(&changed(&full, hosting + 3, |_| 0)),
        Err(Fault::NoGeneration)
    );
    // Features that are written out though they have the short form.
    let plain = OwnedRecord {
        feature: vec![0],
        left: None,
        right: None,
        ..full.clone()
    };
    let mut written_out = written(&Entry::Record(plain.record()));
    assert_eq!(written_out[flags] & 0x10, 0);
    written_out[flags] |= 0x10;
    written_out.splice(17..17, [1, 0]);
    assert_eq!(&written_out[17..19], [1, 0]);
    assert_eq!(fault(&written_out), Err(Fault::Features));
    // A length that is not in its shortest form.
    let mut long_length = written(&Entry::Record(leaf.record()));
    long_length.splice(14..15, [0x83, 0x00]);
    assert_eq!(fault(&long_length), Err(Fault::Varint));
    // A value that goes on though the entry holds all of it, or more.
    for here in [3u32, 4] {
        let mut goes_on = written(&Entry::Record(leaf.record()));
        goes_on[flags] |= 0x40;
        goes_on.splice(15..15, here.to_le_bytes());
        goes_on.push(0);
        assert_eq!(fault(&goes_on), Err(Fault::ValueLength), "{here}");
    }
    // What changed of a node, with nothing changed.
    let hashes = Change::of(identity(5), None);
    assert_eq!(
        Entry::Change(hashes).write(&mut Vec::new()),
        Err(Fault::Empty)
    );
    assert_eq!(
        fault(&[19, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        Err(Fault::Empty)
    );
    // Bytes of a value with no byte.
    assert_eq!(
        Entry::ValueBytes(&[]).write(&mut Vec::new()),
        Err(Fault::Empty)
    );
    assert_eq!(fault(&[21, 0, 0, 0, 0]), Err(Fault::Empty));
    // A flat record: its flags, its generation, its column, a key that
    // ends inside its name.
    let name = record_key(Column::Aux, &[8; 32], generation(4), b"key");
    let put = written(&Entry::FlatPut {
        key: &name,
        value: LogValue::whole(b"value"),
    });
    let mut flags_of_put = put.clone();
    flags_of_put[1] = 2;
    assert_eq!(fault(&flags_of_put), Err(Fault::Reserved));
    let mut no_generation = put.clone();
    no_generation[37..42].fill(0);
    assert_eq!(fault(&no_generation), Err(Fault::NoGeneration));
    let mut no_column = put.clone();
    no_column[4] = 5;
    assert_eq!(fault(&no_column), Err(Fault::Column));
    let mut removed = written(&Entry::FlatRemove(&name));
    removed[36..41].fill(0);
    assert_eq!(fault(&removed), Err(Fault::NoGeneration));
    let mut short = vec![23, 37, 0];
    short.extend(&name[..37]);
    assert_eq!(fault(&short), Err(Fault::Cut));
    assert_eq!(
        Entry::FlatRemove(&name[..37]).write(&mut Vec::new()),
        Err(Fault::Cut)
    );
    // A Merk with no generation, whichever of the three it is; a page that
    // was adopted with no number.
    for mut merk in merk_entries() {
        merk[1] = 0;
        assert_eq!(fault(&merk), Err(Fault::NoGeneration));
    }
    assert_eq!(fault(&[24, 0, 0, 0, 0, 1, 0, 0, 4]), Err(Fault::NoPage));
    // A node that was removed: no identity.
    assert_eq!(
        fault(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        Err(Fault::NoIdentity)
    );

    // Every entry that is cut is refused as cut, wherever the cut is.
    let hashes = Change {
        value_hash: Some(&[1; 32]),
        left_heights: Some(Heights { left: 1, right: 2 }),
        feature: Some(&[1, 2, 3]),
        ..Change::of(identity(5), None)
    };
    let [hosted, base, unhosted] = merk_entries();
    let whole = [
        written(&Entry::Counter(Counter::NONE)),
        written(&Entry::Record(full.record())),
        written(&Entry::Record(leaf.record())),
        written(&Entry::Change(hashes)),
        written(&Entry::ValueBytes(b"bytes")),
        written(&Entry::Removed {
            identity: identity(6),
            hint: None,
            key: b"gone",
        }),
        put,
        hosted,
        base,
        unhosted,
        vec![24, 1, 0, 0, 0, 1, 0, 0, 4],
    ];
    for entry in &whole {
        assert!(fault(entry).is_ok());
        for len in 0..entry.len() {
            assert_eq!(fault(&entry[..len]), Err(Fault::Cut), "{entry:?} at {len}");
        }
    }
}

#[test]
fn an_entry_that_names_more_than_hashes_is_an_edit_of_the_record() {
    let only = Change {
        left_hash: Some(&[1; 32]),
        right_hash: Some(&[2; 32]),
        value_hash: Some(&[3; 32]),
        ..Change::of(identity(5), None)
    };
    assert!(only.hash_only());
    // The mask: the three hashes are its bits 0 to 2.
    assert_eq!(written(&Entry::Change(only))[11], 0b111);
    assert_eq!(written(&Entry::Change(only)).len(), 12 + 3 * 32);
    let heights = Heights { left: 2, right: 1 };
    let edits = [
        (
            Change {
                left_heights: Some(heights),
                ..only
            },
            0b1000,
        ),
        (
            Change {
                right_heights: Some(heights),
                ..only
            },
            0b1_0000,
        ),
        (
            Change {
                left_aggregate: Some(&[4, 200, 1]),
                ..only
            },
            0b10_0000,
        ),
        (
            Change {
                right_aggregate: Some(&[4, 9]),
                ..only
            },
            0b100_0000,
        ),
        (
            Change {
                feature: Some(&[3, 7]),
                ..only
            },
            0b1000_0000,
        ),
    ];
    for (edit, bit) in edits {
        assert!(!edit.hash_only());
        let bytes = written(&Entry::Change(edit));
        assert_eq!(bytes[11], 0b111 | bit);
        assert_eq!(entry_of(&bytes), Ok(Entry::Change(edit)));
    }
    // An edit with no hash at all.
    let edit = Change {
        feature: Some(&[3, 7]),
        ..Change::of(identity(5), None)
    };
    assert!(!edit.hash_only());
    assert_eq!(written(&Entry::Change(edit))[11..], [0x80, 2, 3, 7]);
}

fn full_bytes_at(at: usize) -> u8 {
    written(&Entry::Record(full_record().record()))[at]
}

/// The three Merk entries: of a Merk that an element or a drop record
/// hosts, of the base Merk, and of another that nothing hosts.
fn merk_entries() -> [Vec<u8>; 3] {
    [
        MerkEntry::Hosted(generation(3)),
        MerkEntry::Base(generation(3)),
        MerkEntry::Unhosted(generation(3), &[7; 32]),
    ]
    .map(|merk| written(&Entry::Merk(merk)))
}

#[test]
fn a_merk_entry_says_which_of_three_the_merk_is() {
    let [hosted, base, unhosted] = merk_entries();
    // A Merk that an element or a drop record hosts, and the base Merk:
    // the generation and no more.
    assert_eq!(hosted, [17, 3, 0, 0, 0, 0]);
    assert_eq!(base, [27, 3, 0, 0, 0, 0]);
    // Another Merk that nothing hosts: the prefix behind the generation.
    let mut with_prefix = vec![28, 3, 0, 0, 0, 0];
    with_prefix.extend([7; 32]);
    assert_eq!(unhosted, with_prefix);
    assert_eq!(
        entry_of(&hosted),
        Ok(Entry::Merk(MerkEntry::Hosted(generation(3))))
    );
    assert_eq!(
        entry_of(&base),
        Ok(Entry::Merk(MerkEntry::Base(generation(3))))
    );
    let read = entry_of(&unhosted).expect("an entry");
    assert_eq!(
        read,
        Entry::Merk(MerkEntry::Unhosted(generation(3), &[7; 32]))
    );
    let Entry::Merk(merk) = read else {
        panic!("a Merk entry");
    };
    assert_eq!(merk.generation(), generation(3));
    // The prefix stands in the third form alone: behind another it is no
    // part of the entry, and the third is cut without it.
    for kind in [17, 27] {
        let mut long = with_prefix.clone();
        long[0] = kind;
        let mut fields = Fields::new(&long);
        assert!(Entry::read(&mut fields).is_ok());
        assert_eq!(fields.take(32), Ok(&[7; 32][..]));
    }
    let mut short = hosted.clone();
    short[0] = 28;
    assert_eq!(entry_of(&short).map(|_| ()), Err(Fault::Cut));

    // Each of the three names the Merk of the node entries behind it.
    for merk in [
        MerkEntry::Hosted(generation(3)),
        MerkEntry::Base(generation(1)),
        MerkEntry::Unhosted(generation(4), &[9; 32]),
    ] {
        let mut out = Vec::new();
        let mut writer = GroupWriter::new(version(2), Counter::NONE, &mut out);
        assert_eq!(
            writer.removed(identity(6), None, b"gone"),
            Err(Error::Body(Fault::EntryOrder))
        );
        drop(writer);
        let mut writer = GroupWriter::new(version(2), Counter::NONE, &mut out);
        writer.merk(merk).expect("an entry");
        writer
            .removed(identity(6), None, b"gone")
            .expect("an entry");
        writer.finish().expect("a group");
        let group = read_group(&out, version(2)).expect("a group");
        let said: Vec<Entry<'_>> = group.entries().collect();
        assert_eq!(said[1], Entry::Merk(merk));
        assert!(matches!(said[2], Entry::Removed { .. }));
    }
}

#[test]
fn the_writer_refuses_what_is_no_group() {
    let leaf = OwnedRecord::leaf(7, b"k", b"val");
    // What a writer answers to `tell`, and what its group is then.
    let refused = |tell: &dyn Fn(&mut GroupWriter<'_>) -> Result<(), Error>| {
        let mut out = vec![1, 2, 3];
        let mut writer = GroupWriter::new(version(4), Counter::NONE, &mut out);
        let told = tell(&mut writer);
        // What comes after a refusal is taken, and the group is refused
        // with the first refusal all the same.
        writer
            .merk(MerkEntry::Hosted(generation(1)))
            .expect("an entry");
        writer.removed(identity(1), None, b"k").expect("an entry");
        let finished = writer.finish().map(|_| ());
        assert_eq!(told, finished);
        assert_eq!(out.len() > 3, told.is_ok());
        assert_eq!(out[..3], [1, 2, 3]);
        told.map_err(|error| match error {
            Error::Body(fault) => fault,
            other => panic!("{other:?}"),
        })
    };
    assert_eq!(refused(&|_| Ok(())), Ok(()));
    // The entry of a node before a Merk is named.
    assert_eq!(
        refused(&|w| w.record(&leaf.record())),
        Err(Fault::EntryOrder)
    );
    let kept = OwnedRecord {
        value: OwnedValue::Kept {
            len: 3,
            kind: ValueKind([1, 0]),
        },
        value_hash: Some([9; 32]),
        ..leaf.clone()
    };
    assert_eq!(
        refused(&|w| w.record(&kept.record())),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        refused(&|w| w.removed(identity(1), None, b"k")),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        refused(&|w| w.change(&Change {
            feature: Some(&[1]),
            ..Change::of(identity(1), None)
        })),
        Err(Fault::EntryOrder)
    );
    let in_merk = |tell: &dyn Fn(&mut GroupWriter<'_>) -> Result<(), Error>| {
        refused(&|w| {
            w.merk(MerkEntry::Base(generation(2))).expect("an entry");
            tell(w)
        })
    };
    assert_eq!(in_merk(&|w| w.record(&leaf.record())), Ok(()));
    assert_eq!(in_merk(&|w| w.record(&kept.record())), Ok(()));
    // A kept value with no value hash.
    let no_hash = OwnedRecord {
        value_hash: None,
        ..kept.clone()
    };
    assert_eq!(
        in_merk(&|w| w.record(&no_hash.record())),
        Err(Fault::ValueHash)
    );
    // A stated value that is not given whole, or with more bytes than its
    // length.
    for len in [2, 4] {
        let record = LogRecord {
            value: LogValue::Stated { len, here: b"val" },
            ..leaf.record()
        };
        assert_eq!(in_merk(&|w| w.record(&record)), Err(Fault::ValueLength));
        assert_eq!(
            Entry::Record(record).write(&mut Vec::new()).is_err(),
            len == 2
        );
    }
    // A key, an aggregate and a feature of more than 255 bytes.
    let long_key = OwnedRecord {
        key: vec![1; 256],
        ..leaf.clone()
    };
    assert_eq!(
        in_merk(&|w| w.record(&long_key.record())),
        Err(Fault::KeyLength)
    );
    let long_feature = OwnedRecord {
        feature: vec![1; 256],
        ..leaf.clone()
    };
    assert_eq!(
        in_merk(&|w| w.record(&long_feature.record())),
        Err(Fault::Features)
    );
    let mut link = full_record().left.expect("a link");
    link.aggregate = vec![1; 256];
    let long_aggregate = OwnedRecord {
        left: Some(link.clone()),
        ..leaf.clone()
    };
    assert_eq!(
        in_merk(&|w| w.record(&long_aggregate.record())),
        Err(Fault::Features)
    );
    link.aggregate = vec![0];
    link.key = vec![1; 256];
    let long_child_key = OwnedRecord {
        right: Some(link),
        ..leaf.clone()
    };
    assert_eq!(
        in_merk(&|w| w.record(&long_child_key.record())),
        Err(Fault::KeyLength)
    );
    assert_eq!(
        in_merk(&|w| w.change(&Change {
            left_aggregate: Some(&[1; 256]),
            ..Change::of(identity(1), None)
        })),
        Err(Fault::Features)
    );
    assert_eq!(
        in_merk(&|w| w.change(&Change::of(identity(1), None))),
        Err(Fault::Empty)
    );
    // A flat record: a key of more than 65,535 bytes, a value that is
    // kept.
    let key = vec![1; 65_536];
    assert_eq!(refused(&|w| w.flat_put(&key, b"v")), Err(Fault::KeyLength));
    assert_eq!(refused(&|w| w.flat_remove(&key)), Err(Fault::KeyLength));
    let name = &key[..65_535];
    assert_eq!(refused(&|w| w.flat_put(name, b"v")), Ok(()));
    assert_eq!(refused(&|w| w.flat_remove(name)), Ok(()));
    let kept_flat = Entry::FlatPut {
        key: name,
        value: LogValue::Kept {
            len: 1,
            kind: ValueKind([0, 0]),
        },
    };
    assert_eq!(kept_flat.write(&mut Vec::new()), Err(Fault::ValueLength));
    // More than four Merks, and none, are no hosting.
    let merk = full_record();
    let OwnedHosting::Merks(merks) = &merk.hosting else {
        panic!("a host");
    };
    assert!(LogMerks::new(&[]).is_none());
    assert!(LogMerks::new(&[merks[0]; 5]).is_none());
    assert_eq!(LogMerks::new(&[merks[0]; 4]).map(|m| m.len()), Some(4));

    // A group of no commit, and a writer that is dropped.
    let mut out = vec![1, 2, 3];
    let mut writer = GroupWriter::new(CommitVersion::EMPTY, Counter::NONE, &mut out);
    writer
        .merk(MerkEntry::Base(generation(1)))
        .expect("an entry");
    assert_eq!(writer.finish(), Err(Error::Body(Fault::NoVersion)));
    assert_eq!(out, [1, 2, 3]);
    let mut writer = GroupWriter::new(version(1), Counter::NONE, &mut out);
    writer
        .merk(MerkEntry::Unhosted(generation(1), &[0; 32]))
        .expect("an entry");
    assert!(writer.encoded_len() > 40);
    drop(writer);
    assert_eq!(out, [1, 2, 3]);
}

#[test]
fn a_value_longer_than_a_part_goes_on_in_the_parts_behind() {
    let name = record_key(Column::Aux, &[8; 32], generation(4), b"key");
    let value: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
    let leaf = OwnedRecord::leaf(7, b"k", &value);
    // The entries of a group of one Merk, one record and one flat record
    // with `value`, written with parts of `limit` bytes.
    let group = |limit: usize| {
        let mut out = Vec::new();
        let mut writer = GroupWriter::with_limit(version(1), Counter::NONE, &mut out, limit);
        writer.merk(MerkEntry::Unhosted(generation(3), &[7; 32]))?;
        writer.record(&leaf.record())?;
        writer.flat_put(&name, &value)?;
        writer.removed(identity(9), None, b"nine")?;
        writer.finish()?;
        Ok::<_, Error>(out)
    };
    // The kind of the first entry of each part of a group.
    let parts = |out: &[u8]| -> Vec<u8> {
        let group = read_group(out, version(1)).expect("a group");
        assert_eq!(group.encoded_len(), out.len());
        let (ops, _) = ops_of(&group);
        assert_eq!(
            ops,
            [
                Op::Merk(OwnedMerk::Unhosted(generation(3), [7; 32])),
                Op::Record(leaf.clone()),
                Op::FlatPut(name.clone(), value.clone()),
                Op::Removed(identity(9), None, b"nine".to_vec()),
            ]
        );
        (parts_of(&group).iter())
            .map(|(_, _, entries)| entries[0])
            .collect()
    };
    // One part holds all: the counter, the Merk, the two entries with
    // their values, the removal.
    let whole = group(MAX_ENTRIES_LEN).expect("a group");
    assert_eq!(parts(&whole), [16]);
    let record_len = 1 + 5 + 5 + 1 + 2 + 2 + 1000;
    let put_len = 2 + 1 + 32 + 5 + 2 + 3 + 2 + 1000;
    let all = 6 + 38 + record_len + put_len + 16;
    assert_eq!(payload(&whole).len(), PART_FIELDS_LEN + all);
    assert_eq!(parts(&group(all).expect("a group")), [16]);
    // One byte less: the last entry is the first of a second part.
    assert_eq!(parts(&group(all - 1).expect("a group")), [16, 20]);
    // An entry that fits a part of its own begins one.
    assert_eq!(parts(&group(put_len).expect("a group")), [16, 18, 22, 20]);
    // An entry that fits no part holds what a part has room for beside its
    // other fields, and the rest follows, each piece the first of a part.
    let out = group(600).expect("a group");
    assert_eq!(parts(&out), [16, 18, 21, 22, 21]);
    let found = read_group(&out, version(1)).expect("a group");
    let pieces: Vec<(usize, u32)> = (found.entries())
        .filter_map(|entry| match entry {
            Entry::Record(LogRecord { value, .. }) | Entry::FlatPut { value, .. } => {
                let LogValue::Stated { here, .. } = value else {
                    panic!("a stated value");
                };
                Some((here.len(), value.missing()))
            }
            Entry::ValueBytes(bytes) => Some((bytes.len(), 0)),
            _ => None,
        })
        .collect();
    // 600 bytes less the record's 20 other bytes and less the flat record's
    // 51: the rest shares its part with what follows.
    assert_eq!(pieces, [(580, 420), (420, 0), (549, 451), (451, 0)]);
    for (_, _, entries) in parts_of(&found) {
        assert!(entries.len() <= 600);
    }
    // Parts of 100 bytes: pieces of 95 bytes behind the first.
    let out = group(100).expect("a group");
    let found = read_group(&out, version(1)).expect("a group");
    let lens: Vec<usize> = (parts_of(&found).iter())
        .map(|(_, _, entries)| entries.len())
        .collect();
    assert!(lens.iter().all(|len| *len <= 100));
    assert_eq!(lens.iter().filter(|len| **len == 100).count(), 21);
    parts(&out);
    // A part with no room for the fields of an entry, or for one byte of a
    // value behind them, is no part.
    assert_eq!(group(50).map(|_| ()), Err(Error::Body(Fault::TooMany)));
    assert_eq!(group(37).map(|_| ()), Err(Error::Body(Fault::TooMany)));
    assert_eq!(group(5).map(|_| ()), Err(Error::Body(Fault::TooMany)));
}

/// A group part under a right checksum.
fn part(flags: u8, of_version: u64, number: u32, entries: &[u8]) -> Vec<u8> {
    let mut payload = vec![4, flags];
    payload.extend(of_version.to_le_bytes());
    payload.extend(number.to_le_bytes());
    payload.extend((entries.len() as u32).to_le_bytes());
    payload.extend(entries);
    let mut out = Vec::new();
    write_record(&payload, &mut out).expect("a frame");
    out
}

fn entries(list: &[Entry<'_>]) -> Vec<u8> {
    list.iter().flat_map(written).collect()
}

#[test]
fn a_group_keeps_the_rules_of_its_parts_and_entries() {
    let fault = |bytes: &[u8]| match read_group(bytes, version(5)) {
        Ok(group) => {
            assert_eq!(group.encoded_len(), bytes.len());
            Ok(())
        }
        Err(Error::Body(fault)) => Err(fault),
        Err(other) => panic!("{other:?}"),
    };
    let counter = Entry::Counter(Counter::at(identity(77)));
    let merk = Entry::Merk(MerkEntry::Hosted(generation(3)));
    let removed = Entry::Removed {
        identity: identity(6),
        hint: None,
        key: b"gone",
    };
    let leaf = OwnedRecord::leaf(7, b"k", b"value");
    let empty = OwnedRecord::leaf(7, b"k", b"");
    let cut_value = |here: &'static [u8]| {
        Entry::Record(LogRecord {
            value: LogValue::Stated { len: 5, here },
            ..empty.record()
        })
    };
    let one = |list: &[Entry<'_>]| part(1, 5, 0, &entries(list));
    let two = |first: &[Entry<'_>], second: &[Entry<'_>]| {
        let mut bytes = part(0, 5, 0, &entries(first));
        bytes.extend(part(1, 5, 1, &entries(second)));
        bytes
    };

    assert_eq!(fault(&one(&[counter])), Ok(()));
    assert_eq!(fault(&one(&[counter, merk, removed])), Ok(()));
    assert_eq!(fault(&two(&[counter, merk], &[removed])), Ok(()));
    // The counter: first, and once.
    assert_eq!(fault(&one(&[merk, removed])), Err(Fault::EntryOrder));
    assert_eq!(fault(&one(&[merk, counter])), Err(Fault::EntryOrder));
    assert_eq!(fault(&one(&[counter, counter])), Err(Fault::EntryOrder));
    assert_eq!(fault(&two(&[counter], &[counter])), Err(Fault::EntryOrder));
    // The entry of a node before a Merk is named.
    assert_eq!(fault(&one(&[counter, removed])), Err(Fault::EntryOrder));
    assert_eq!(
        fault(&one(&[counter, Entry::Record(leaf.record()), merk])),
        Err(Fault::EntryOrder)
    );
    let hashes = Entry::Change(Change {
        feature: Some(&[1]),
        ..Change::of(identity(1), None)
    });
    assert_eq!(fault(&one(&[counter, hashes])), Err(Fault::EntryOrder));
    assert_eq!(fault(&one(&[counter, merk, hashes])), Ok(()));
    // Whichever of the three the Merk is.
    for merk in [
        MerkEntry::Base(generation(3)),
        MerkEntry::Unhosted(generation(3), &[7; 32]),
    ] {
        let named = [counter, Entry::Merk(merk), hashes, removed];
        assert_eq!(fault(&one(&named)), Ok(()));
    }
    // A flat record and an adopted page need no Merk.
    let name = record_key(Column::Aux, &[8; 32], generation(4), b"key");
    let adopted = Entry::Adopted(Adopted {
        page: number(1),
        place: place(1, 1),
    });
    let put = |len: u32, here: &'static [u8]| Entry::FlatPut {
        key: &name,
        value: LogValue::Stated { len, here },
    };
    assert_eq!(
        fault(&one(&[
            counter,
            put(1, b"v"),
            Entry::FlatRemove(&name),
            adopted
        ])),
        Ok(())
    );
    // Bytes of a value: behind the entry that states it, as many as are
    // missing, and nothing between.
    let bytes = |bytes: &'static [u8]| Entry::ValueBytes(bytes);
    assert_eq!(
        fault(&one(&[counter, merk, cut_value(b"va"), bytes(b"lue")])),
        Ok(())
    );
    assert_eq!(
        fault(&two(
            &[counter, merk, cut_value(b"")],
            &[bytes(b"va"), bytes(b"l"), bytes(b"ue"), removed]
        )),
        Ok(())
    );
    assert_eq!(
        fault(&one(&[
            counter,
            put(5, b"va"),
            bytes(b"lue"),
            put(2, b""),
            bytes(b"ab")
        ])),
        Ok(())
    );
    assert_eq!(
        fault(&one(&[counter, bytes(b"lue")])),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        fault(&one(&[counter, put(5, b"value"), bytes(b"x")])),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        fault(&one(&[counter, put(5, b"va"), bytes(b"lue!")])),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        fault(&one(&[counter, put(5, b"va"), adopted, bytes(b"lue")])),
        Err(Fault::EntryOrder)
    );
    assert_eq!(
        fault(&one(&[
            counter,
            merk,
            cut_value(b"va"),
            merk,
            bytes(b"lue")
        ])),
        Err(Fault::EntryOrder)
    );
    // A group that ends before the end of a value.
    assert_eq!(
        fault(&one(&[counter, put(5, b"va"), bytes(b"lu")])),
        Err(Fault::ValueLength)
    );
    assert_eq!(
        fault(&one(&[counter, put(5, b"")])),
        Err(Fault::ValueLength)
    );

    // The parts: numbered from zero without a gap, of one version, none
    // empty, and no bit of the flags but the one.
    let first = part(0, 5, 0, &entries(&[counter]));
    let join = |second: Vec<u8>| [first.clone(), second].concat();
    let rest = entries(&[adopted]);
    assert_eq!(fault(&join(part(1, 5, 1, &rest))), Ok(()));
    assert_eq!(fault(&join(part(1, 5, 2, &rest))), Err(Fault::Order));
    assert_eq!(fault(&join(part(1, 5, 0, &rest))), Err(Fault::Order));
    assert_eq!(
        fault(&part(1, 5, 1, &entries(&[counter]))),
        Err(Fault::Order)
    );
    assert_eq!(fault(&join(part(1, 6, 1, &rest))), Err(Fault::Version));
    assert_eq!(fault(&join(part(1, 4, 1, &rest))), Err(Fault::Version));
    assert_eq!(
        fault(&part(1, 0, 0, &entries(&[counter]))),
        Err(Fault::Version)
    );
    assert_eq!(
        fault(&part(1, u64::MAX, 0, &entries(&[counter]))),
        Err(Fault::NoVersion)
    );
    assert_eq!(fault(&join(part(1, 5, 1, &[]))), Err(Fault::Empty));
    assert_eq!(fault(&part(1, 5, 0, &[])), Err(Fault::Empty));
    assert_eq!(
        fault(&part(3, 5, 0, &entries(&[counter]))),
        Err(Fault::Reserved)
    );
    assert_eq!(
        fault(&part(0x81, 5, 0, &entries(&[counter]))),
        Err(Fault::Reserved)
    );
    // An entry does not go on from one part into the next.
    let whole = entries(&[counter, adopted]);
    let mut split = part(0, 5, 0, &whole[..10]);
    split.extend(part(1, 5, 1, &whole[10..]));
    assert_eq!(fault(&split), Err(Fault::Cut));
    // A record of the file that is no part, and a part whose length of
    // entries is not the one its frame has.
    let framed = |payload: &[u8]| {
        let mut out = Vec::new();
        write_record(payload, &mut out).expect("a frame");
        out
    };
    let good = payload(&one(&[counter])).to_vec();
    assert_eq!(fault(&framed(&good)), Ok(()));
    for kind in [0, 1, 2, 3, 5, 6, 16] {
        let mut other = good.clone();
        other[0] = kind;
        assert_eq!(fault(&framed(&other)), Err(Fault::RecordKind));
    }
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(fault(&framed(&longer)), Err(Fault::Trailing));
    assert_eq!(fault(&framed(&good[..good.len() - 1])), Err(Fault::Cut));
    assert_eq!(
        fault(&framed(&good[..PART_FIELDS_LEN - 1])),
        Err(Fault::Cut)
    );
    assert_eq!(fault(&framed(&[])), Err(Fault::Cut));
    // A group whose last part is missing is no group.
    assert!(matches!(
        read_group(&first, version(5)),
        Err(Error::Frame(FormatError::Truncated { .. }))
    ));
}

#[test]
fn a_log_is_its_groups_up_to_the_first_that_is_not_whole() {
    let mut rng = SplitMix64::new(0x5CA7);
    let start = LogStart {
        base: 1 << 33,
        after: version(40),
    };
    let commits: Vec<(Counter, Vec<Op>)> = (0..5)
        .map(|round| {
            let mut ops = any_ops(&mut rng, 700);
            ops.truncate(8);
            if round == 2 {
                ops.push(Op::FlatPut(any_row_key(&mut rng, false), rng.bytes(2000)));
            }
            (Counter::at(identity(100 + round)), ops)
        })
        .collect();
    let (file, written) = file_of(&start, 600, commits);
    assert_eq!(read(&file), (written.clone(), file.len() as u64, None));
    let ends: Vec<usize> = (written.iter().skip(1))
        .map(|group| group.0 as usize)
        .chain([file.len()])
        .collect();
    let first = FIRST_ITEM_OFFSET as usize;
    // The groups that lie whole before `at`, and where the last of them
    // ends.
    let before = |at: usize| {
        let whole = ends.iter().take_while(|end| **end <= at).count();
        (whole, ends[..whole].last().copied().unwrap_or(first))
    };
    // Cut anywhere, the log is the groups that are whole.
    for len in first..=file.len() {
        let (groups, valid, failure) = read(&file[..len]);
        let (whole, end) = before(len);
        assert_eq!(groups, written[..whole], "cut at {len}");
        assert_eq!(valid, end as u64);
        match failure {
            None => assert_eq!(len, end),
            Some(Error::Frame(FormatError::Truncated { .. })) => assert!(len > end),
            other => panic!("{other:?} at {len}"),
        }
    }
    // A flipped bit ends the log before the group it is in: a part of a
    // group that is damaged takes the parts before it along.
    for at in first..file.len() {
        let mut damaged = file.clone();
        damaged[at] ^= 1 << (at % 8);
        let (groups, valid, failure) = read(&damaged);
        let (whole, end) = before(at);
        assert_eq!(groups, written[..whole], "damaged at {at}");
        assert_eq!(valid, end as u64);
        assert!(failure.is_some());
    }
    // A group that is whole but has not the next version ends it too.
    let third = written[2].0 as usize;
    for other in [41, 42, 44, 0] {
        let mut out = file[..third].to_vec();
        let mut writer = GroupWriter::new(version(other), Counter::NONE, &mut out);
        writer
            .adopted(Adopted {
                page: number(1),
                place: place(1, 1),
            })
            .expect("an entry");
        let finished = writer.finish();
        if other == 0 {
            assert_eq!(finished, Err(Error::Body(Fault::NoVersion)));
            out.extend(part(1, 0, 0, &entries(&[Entry::Counter(Counter::NONE)])));
        }
        let (groups, valid, failure) = read(&out);
        assert_eq!((groups.len(), valid), (2, third as u64));
        assert_eq!(failure, Some(Error::Body(Fault::Version)));
    }
    // A record that is no group part, where a group begins.
    let mut other = file[..third].to_vec();
    write_record(&[6, 0, 0, 0, 0, 0, 0, 0, 0], &mut other).expect("a frame");
    let (groups, valid, failure) = read(&other);
    assert_eq!((groups.len(), valid), (2, third as u64));
    assert_eq!(failure, Some(Error::Body(Fault::RecordKind)));
    // A file with no group.
    assert_eq!(read(&file[..first]), (Vec::new(), first as u64, None));
}

/// The header of a log file of the store before.
fn old_header() -> crate::header::FileHeader {
    use crate::header::{FileHeader, FileKind, FormatVersion};
    FileHeader::new(FileKind::Wal, FormatVersion::V1, 7).expect("a header")
}

#[test]
fn the_start_of_a_log_file_is_the_start_record_of_the_store_before() {
    let start = LogStart {
        base: 0x0102_0304_0506_0708,
        after: version(0x1112_1314_1516_1718),
    };
    let mut file = Vec::new();
    write_file_start(&header(), &start, &mut file).expect("a log file");
    assert_eq!(file[..20], header().encode());
    assert_eq!(
        payload(&file[20..]),
        [1, 8, 7, 6, 5, 4, 3, 2, 1, 0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]
    );
    assert_eq!(file.len() as u64, FIRST_ITEM_OFFSET);
    let (found, found_start, scan) = scan(&file).expect("a log file");
    assert_eq!((found, found_start), (header(), start));
    assert_eq!((scan.valid_len(), scan.version()), (45, start.after));
    // The first file of a store.
    let mut first = Vec::new();
    write_file_start(&header(), &LogStart::FIRST, &mut first).expect("a log file");
    assert_eq!(payload(&first[20..]), [&[1][..], &[0; 16]].concat());

    // The frame and the fields are those of the store before: its reader
    // takes the record, and refuses the file by its version.
    let mut old_file = old_header().encode().to_vec();
    old_file.extend_from_slice(&file[20..]);
    let old_scan = crate::wal::scan(&old_file).expect("a log file of the store before");
    assert_eq!(old_scan.start().base(), start.base);
    assert_eq!(old_scan.start().after(), start.after);
    assert!(crate::wal::scan(&file).is_err());
}

#[test]
fn a_file_that_is_no_log_is_refused() {
    let start = LogStart::FIRST;
    let journal = FileHeader::new(FileKind::Journal, 3).expect("a header");
    let wrong = Error::WrongFileKind {
        found: FileKind::Journal,
        expected: FileKind::Log,
    };
    assert_eq!(scan(&journal.encode()).map(|_| ()), Err(wrong));
    assert_eq!(
        write_file_start(&journal, &start, &mut Vec::new()),
        Err(wrong)
    );
    // A start that lies behind the last address of the log.
    let far = LogStart {
        base: MAX_LOG_OFFSET + 1,
        after: version(1),
    };
    let mut out = vec![9];
    assert_eq!(
        write_file_start(&header(), &far, &mut out),
        Err(Error::Body(Fault::Position))
    );
    assert_eq!(out, [9]);
    let at_the_end = LogStart {
        base: MAX_LOG_OFFSET,
        ..far
    };
    assert_eq!(write_file_start(&header(), &at_the_end, &mut out), Ok(()));
    assert_eq!(scan(&out[1..]).map(|found| found.1), Ok(at_the_end));

    let mut file = Vec::new();
    write_file_start(&header(), &start, &mut file).expect("a log file");
    // Cut inside the header or the start record.
    for len in 0..file.len() {
        assert!(
            matches!(
                scan(&file[..len]).map(|_| ()),
                Err(Error::Frame(FormatError::Truncated { .. }))
            ),
            "cut at {len}"
        );
    }
    // A log file of the store before, by its version.
    let mut old_file = old_header().encode().to_vec();
    old_file.extend_from_slice(&file[20..]);
    assert_eq!(scan(&old_file).map(|_| ()), Err(Error::OldStore));
    // A start record that is none.
    let with_start = |payload: &[u8]| {
        let mut file = header().encode().to_vec();
        write_record(payload, &mut file).expect("a frame");
        scan(&file).map(|_| ())
    };
    let good = payload(&file[20..]).to_vec();
    assert_eq!(with_start(&good), Ok(()));
    let mut kind = good.clone();
    kind[0] = 4;
    assert_eq!(with_start(&kind), Err(Error::Body(Fault::RecordKind)));
    let mut base = good.clone();
    base[8] = 0x80;
    assert_eq!(with_start(&base), Err(Error::Body(Fault::Position)));
    let mut after = good.clone();
    after[9..].fill(0xFF);
    assert_eq!(with_start(&after), Err(Error::Body(Fault::NoVersion)));
    assert_eq!(with_start(&good[..16]), Err(Error::Body(Fault::Cut)));
    assert!(matches!(
        with_start(&[&good[..], &[0]].concat()),
        Err(Error::Frame(_))
    ));
}

#[test]
fn what_is_read_is_written_in_one_form() {
    // Every group that the reader takes is, entry for entry, what the
    // writer of the entries makes of them.
    let mut rng = SplitMix64::new(0x0F0);
    let mut taken = 0;
    for round in 0..3000 {
        let ops = any_ops(&mut rng, 600);
        let mut out = Vec::new();
        let mut writer = GroupWriter::with_limit(version(5), Counter::NONE, &mut out, 4000);
        for op in &ops {
            op.write(&mut writer).expect("an entry");
        }
        writer.finish().expect("a group");
        let group = read_group(&out, version(5)).expect("a group");
        // The entries of the first part, with a byte changed.
        let mut entries = parts_of(&group)[0].2.to_vec();
        if round % 4 != 0 {
            let at = below(&mut rng, entries.len() as u64) as usize;
            entries[at] = match round % 3 {
                0 => rng.next_u64() as u8,
                1 => entries[at] ^ (1 << below(&mut rng, 8)),
                _ => entries[at].wrapping_add(1),
            };
        }
        let framed = part(1, 5, 0, &entries);
        let Ok(group) = read_group(&framed, version(5)) else {
            continue;
        };
        taken += 1;
        let mut again = Vec::new();
        for entry in group.entries() {
            entry.write(&mut again).expect("an entry that was read");
        }
        assert_eq!(again, entries, "round {round}");
    }
    assert!(taken > 1000, "{taken}");
}

#[test]
fn no_bytes_make_the_reader_panic() {
    let mut rng = SplitMix64::new(0xBAD1);
    let (mut groups, mut read_entries) = (0, 0);
    for round in 0..6000 {
        let bytes = match round % 3 {
            // Entries of any bytes behind a counter, under a right frame.
            0 => {
                let mut list = entries(&[Entry::Counter(Counter::NONE)]);
                let len = below(&mut rng, 200) as usize;
                list.extend(rng.bytes(len));
                if let Some(kind) = list.get_mut(6) {
                    *kind = 16 + *kind % 10;
                }
                part(1, 5, 0, &list)
            }
            // A group with bytes changed, under the frames it had.
            1 => {
                let ops = any_ops(&mut rng, 300);
                let mut out = Vec::new();
                let mut writer = GroupWriter::with_limit(version(5), Counter::NONE, &mut out, 700);
                for op in &ops {
                    op.write(&mut writer).expect("an entry");
                }
                writer.finish().expect("a group");
                for _ in 0..below(&mut rng, 3) {
                    let at = below(&mut rng, out.len() as u64) as usize;
                    out[at] = rng.next_u64() as u8;
                }
                out
            }
            // Any bytes.
            _ => {
                let len = below(&mut rng, 100) as usize;
                rng.bytes(len)
            }
        };
        if let Ok(group) = read_group(&bytes, version(5)) {
            groups += 1;
            read_entries += group.entries().count();
        }
        let mut file = Vec::new();
        write_file_start(&header(), &LogStart::FIRST, &mut file).expect("a log file");
        file.extend_from_slice(&bytes);
        let found = scan(&file).expect("a log file");
        let _ = found.2.count();
        let _ = scan(&bytes).map(|found| found.2.count());
        let mut fields = Fields::new(&bytes);
        while Entry::read(&mut fields).is_ok() && !fields.is_empty() {}
    }
    assert!(
        groups > 500 && read_entries > 5000,
        "{groups} {read_entries}"
    );
}

#[test]
fn a_namespaces_entry_and_a_drop_record_name_the_root_by_its_identity() {
    let entry = LogNamespace {
        prefix: &[8; 32],
        generation: generation(4),
        tree_type: 9,
        columns: (Columns::NONE.with(Column::Data))
            .and_then(|columns| columns.with(Column::Aux))
            .expect("two columns"),
        unlinked: true,
        unhosted: Some(LogUnhosted {
            root: Some((identity(5), Some(node_place(0x0102, 6)))),
        }),
    };
    // The tree type, the flags (no host, a root, an unlinked record), the
    // columns, the prefix, the generation, the root and its place.
    let mut bytes = vec![25, 9, 0b0111, 0b0011];
    bytes.extend([8; 32]);
    bytes.extend([4, 0, 0, 0, 0]);
    bytes.extend([5, 0, 0, 0, 0]);
    bytes.extend([0x02, 0x01, 0, 0, 6]);
    assert_eq!(written(&Entry::Namespace(entry)), bytes);
    assert_eq!(entry_of(&bytes), Ok(Entry::Namespace(entry)));
    let mut dropped = bytes.clone();
    dropped[0] = 26;
    assert_eq!(written(&Entry::Dropped(entry)), dropped);
    assert_eq!(entry_of(&dropped), Ok(Entry::Dropped(entry)));

    // What the bytes may not say.
    let with = |at: usize, byte: u8| {
        let mut other = bytes.clone();
        other[at] = byte;
        entry_of(&other).map(|_| ())
    };
    // The flag for value pages of the Merk's own is of the image alone.
    assert_eq!(with(2, 0b1111), Err(Fault::Reserved));
    assert_eq!(with(3, 0b1_0011), Err(Fault::Reserved));
    // An unlinked record, and the data column not named.
    assert_eq!(with(3, 0b0010), Err(Fault::Column));
    // A root, of a Merk that an element hosts.
    assert_eq!(with(2, 0b0110), Err(Fault::HostedFlags));
    assert_eq!(with(36, 0), Err(Fault::NoGeneration));
    assert_eq!(with(41, 0), Err(Fault::NoIdentity));
    assert_eq!(with(50, 255), Err(Fault::NoSlot));
    for len in 1..bytes.len() {
        assert_eq!(entry_of(&bytes[..len]).map(|_| ()), Err(Fault::Cut));
    }

    // A namespace that an element hosts: 41 bytes. Of its flags it has
    // the one for an unlinked record, which its host's record has too.
    let hosted = LogNamespace {
        unhosted: None,
        ..entry
    };
    let bytes = written(&Entry::Namespace(hosted));
    assert_eq!(bytes.len(), 41);
    assert_eq!(bytes[..4], [25, 9, 0b0100, 0b0011]);
    assert_eq!(entry_of(&bytes), Ok(Entry::Namespace(hosted)));
    // That flag without the data column contradicts itself; with no flag
    // and no column the entry says nothing. Neither is written.
    let mut flag_alone = bytes.clone();
    flag_alone[3] = 0;
    assert_eq!(entry_of(&flag_alone), Err(Fault::Column));
    let contradicts = LogNamespace {
        columns: Columns::NONE.with(Column::Aux).expect("a column"),
        ..hosted
    };
    let mut out = vec![1, 2, 3];
    let refused = Entry::Namespace(contradicts).write(&mut out);
    assert_eq!((refused, &out[..]), (Err(Fault::Column), &[1, 2, 3][..]));
    let nothing = LogNamespace {
        columns: Columns::NONE,
        unlinked: false,
        ..hosted
    };
    let mut out = vec![1, 2, 3];
    assert_eq!(Entry::Namespace(nothing).write(&mut out), Err(Fault::Empty));
    assert_eq!(out, [1, 2, 3]);
    let mut none = bytes.clone();
    none[2..4].fill(0);
    assert_eq!(entry_of(&none), Err(Fault::Empty));
    // A drop record hosts what it holds.
    assert_eq!(
        Entry::Dropped(hosted).write(&mut out),
        Err(Fault::HostedFlags)
    );
    assert_eq!(out, [1, 2, 3]);
    let mut as_dropped = bytes.clone();
    as_dropped[0] = 26;
    assert_eq!(entry_of(&as_dropped), Err(Fault::HostedFlags));
    // A Merk with no host and no node.
    let empty = LogNamespace {
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(LogUnhosted::default()),
        ..entry
    };
    let bytes = written(&Entry::Dropped(empty));
    assert_eq!(bytes[..4], [26, 9, 0b0001, 0]);
    assert_eq!(entry_of(&bytes), Ok(Entry::Dropped(empty)));
}

#[test]
fn a_flat_put_names_no_row_that_has_an_entry_of_its_own() {
    let (prefix, generation) = (&[8; 32], generation(4));
    for row in [
        Row::Namespace { prefix, generation },
        Row::Drop { prefix, generation },
    ] {
        let key = row.key().expect("a key");
        let put = Entry::FlatPut {
            key: &key,
            value: LogValue::whole(&[1, 1, 0]),
        };
        let mut out = vec![1, 2, 3];
        assert_eq!(put.write(&mut out), Err(Fault::Column));
        assert_eq!(out, [1, 2, 3]);
        let mut bytes = vec![22, 0, 38, 0];
        bytes.extend(&key);
        bytes.extend([3, 1, 1, 0]);
        assert_eq!(entry_of(&bytes), Err(Fault::Column));
        // Its removal is a flat remove as any other.
        let removed = written(&Entry::FlatRemove(&key));
        assert_eq!(removed.len(), 1 + 2 + 38);
        assert_eq!(entry_of(&removed), Ok(Entry::FlatRemove(&key)));
    }
    // The other rows of the store's own are flat puts: a mark has no
    // value, a bound is a prefix.
    let line = Column::Data;
    let mark = Row::Mark { line, prefix }.key().expect("a key");
    let put = Entry::FlatPut {
        key: &mark,
        value: LogValue::whole(&[]),
    };
    let bytes = written(&put);
    assert_eq!(bytes.len(), 2 + 2 + 34 + 1);
    assert_eq!(entry_of(&bytes), Ok(put));
    let bound = Row::Bound {
        line,
        end: End::High,
    };
    let bound = bound.key().expect("a key");
    let put = Entry::FlatPut {
        key: &bound,
        value: LogValue::whole(&[7; 32]),
    };
    let mut bytes = vec![22, 0, 3, 0, 18, 1, 1, 32];
    bytes.extend([7; 32]);
    assert_eq!(written(&put), bytes);
    assert_eq!(entry_of(&bytes), Ok(put));
}

#[test]
fn no_group_follows_the_last_version() {
    // A file that comes after the last version but two holds one group.
    let start = LogStart {
        base: 0,
        after: version(u64::MAX - 2),
    };
    let (mut file, written) = file_of(&start, 600, vec![(Counter::NONE, Vec::new())]);
    let valid = file.len() as u64;
    assert_eq!(read(&file), (written.clone(), valid, None));
    assert_eq!(written[0].1, version(u64::MAX - 1));
    // Whatever stands behind the group of the last version is no group.
    let mut more = Vec::new();
    GroupWriter::new(version(u64::MAX - 1), Counter::NONE, &mut more)
        .finish()
        .expect("a group");
    file.extend_from_slice(&more);
    let failure = Some(Error::Body(Fault::Version));
    assert_eq!(read(&file), (written, valid, failure));
}

#[test]
fn a_value_says_how_long_it_is() {
    let kept = LogValue::Kept {
        len: 300,
        kind: ValueKind([4, 11]),
    };
    assert_eq!(
        (kept.len(), kept.is_empty(), kept.missing()),
        (300, false, 0)
    );
    let whole = LogValue::whole(b"abc");
    assert_eq!(
        (whole.len(), whole.is_empty(), whole.missing()),
        (3, false, 0)
    );
    let begun = LogValue::Stated {
        len: 10,
        here: b"abcd",
    };
    assert_eq!((begun.len(), begun.missing()), (10, 6));
    assert!(LogValue::whole(b"").is_empty());
}
