use super::*;
use crate::{
    test_util::SplitMix64,
    v2::{
        flat::{FlatLeaf, FlatLeafBuilder},
        spine::tests::{number, place, slot},
        value::EntryValue,
    },
};

fn generation(raw: u64) -> Generation {
    Generation::new(raw).expect("a generation")
}

fn below(rng: &mut SplitMix64, bound: u64) -> u64 {
    rng.next_u64() % bound
}

fn any_bytes(rng: &mut SplitMix64, bound: u64) -> Vec<u8> {
    let len = below(rng, bound) as usize;
    rng.bytes(len)
}

fn columns(of: &[Column]) -> Columns {
    of.iter().fold(Columns::NONE, |columns, column| {
        columns.with(*column).expect("a column of records")
    })
}

fn key_of(row: &Row<'_>) -> Vec<u8> {
    let key = row.key().expect("a key");
    assert_eq!(Row::of(&key), Ok(*row));
    key
}

fn entry_bytes(entry: &NamespaceEntry) -> Vec<u8> {
    let mut out = Vec::new();
    entry.write(&mut out).expect("an entry");
    assert!(out.len() <= NamespaceEntry::MAX_LEN);
    assert_eq!(NamespaceEntry::read(&out), Ok(*entry));
    out
}

#[test]
fn the_columns_have_their_codes() {
    let all = [
        (Column::Data, 1, true),
        (Column::Aux, 2, true),
        (Column::Roots, 3, true),
        (Column::Meta, 4, true),
        (Column::Namespaces, 16, false),
        (Column::Marks, 17, false),
        (Column::Fringe, 18, false),
        (Column::Drops, 19, false),
    ];
    for (column, code, records) in all {
        assert_eq!(column.code(), code);
        assert_eq!(Column::from_code(code), Some(column));
        assert_eq!(column.holds_records(), records);
        assert_eq!(Column::RECORDS.contains(&column), records);
    }
    let known = (0..=255u8).filter(|code| Column::from_code(*code).is_some());
    assert_eq!(known.count(), all.len());
}

#[test]
fn the_columns_of_a_namespace_are_one_bit_each() {
    assert!(Columns::NONE.is_empty());
    assert_eq!(Columns::default(), Columns::NONE);
    for (bit, column) in Column::RECORDS.into_iter().enumerate() {
        let one = columns(&[column]);
        assert_eq!(one.code(), 1 << bit);
        assert!(!one.is_empty());
        for other in Column::RECORDS {
            assert_eq!(one.has(other), other == column);
        }
        assert_eq!(one.with(column), Some(one));
    }
    let all = columns(&Column::RECORDS);
    assert_eq!(all.code(), 0b1111);
    for column in [
        Column::Namespaces,
        Column::Marks,
        Column::Fringe,
        Column::Drops,
    ] {
        assert_eq!(all.with(column), None);
        assert!(!all.has(column));
    }
    for code in 0..=255u8 {
        match code {
            0..=15 => assert_eq!(Columns::from_code(code).map(Columns::code), Ok(code)),
            _ => assert_eq!(Columns::from_code(code), Err(Fault::Reserved)),
        }
    }
}

#[test]
fn a_key_is_its_rows_fields_byte_by_byte() {
    let prefix = &[8; 32];
    let named = |code: u8| {
        let mut key = vec![code];
        key.extend([8; 32]);
        // The generation, its highest byte first.
        key.extend([0x05, 0x04, 0x03, 0x02, 0x01]);
        key
    };
    let generation = generation(0x0005_0403_0201);

    let record = Row::Record {
        column: Column::Aux,
        prefix,
        generation,
        key: b"key",
    };
    let mut key = named(2);
    key.extend(b"key");
    assert_eq!(key_of(&record), key);
    // A record's own key may be empty.
    let bare = Row::Record {
        column: Column::Roots,
        prefix,
        generation,
        key: b"",
    };
    assert_eq!(key_of(&bare), named(3));

    assert_eq!(key_of(&Row::Namespace { prefix, generation }), named(16));
    assert_eq!(key_of(&Row::Drop { prefix, generation }), named(19));

    let mark = Row::Mark {
        line: Column::Meta,
        prefix,
    };
    let mut key = vec![17, 4];
    key.extend([8; 32]);
    assert_eq!(key_of(&mark), key);

    let bound = Row::Bound {
        line: Column::Data,
        end: End::High,
    };
    assert_eq!(key_of(&bound), [18, 1, 1]);
    let fringe = Row::Fringe {
        line: Column::Data,
        end: End::Low,
        prefix,
    };
    let mut key = vec![18, 1, 0];
    key.extend([8; 32]);
    assert_eq!(key_of(&fringe), key);

    assert!(Row::Namespace { prefix, generation }.has_own_entry());
    assert!(Row::Drop { prefix, generation }.has_own_entry());
    for row in [record, bare, mark, bound, fringe] {
        assert!(!row.has_own_entry());
    }
}

/// A row of any kind, with what its key is made of.
fn any_row<'a>(rng: &mut SplitMix64, prefix: &'a Prefix, key: &'a [u8]) -> Row<'a> {
    let generation = generation(1 + below(rng, (1 << 40) - 1));
    let line = Column::RECORDS[below(rng, 4) as usize];
    let end = [End::Low, End::High][below(rng, 2) as usize];
    match below(rng, 6) {
        0 => Row::Record {
            column: line,
            prefix,
            generation,
            key,
        },
        1 => Row::Namespace { prefix, generation },
        2 => Row::Mark { line, prefix },
        3 => Row::Bound { line, end },
        4 => Row::Fringe { line, end, prefix },
        _ => Row::Drop { prefix, generation },
    }
}

#[test]
fn keys_are_in_the_order_of_their_fields() {
    let mut rng = SplitMix64::new(0x0112);
    // A prefix of few values and a short key, so that fields are often
    // equal and the next one decides.
    let any = |rng: &mut SplitMix64| -> (u8, Prefix, u64, Vec<u8>) {
        (
            Column::RECORDS[below(rng, 4) as usize].code(),
            [below(rng, 3) as u8; 32],
            1 + below(rng, 3) * 255,
            any_bytes(rng, 3),
        )
    };
    for _ in 0..4000 {
        let (a, b) = (any(&mut rng), any(&mut rng));
        let key = |(column, prefix, raw, key): &(u8, Prefix, u64, Vec<u8>)| {
            let row = Row::Record {
                column: Column::from_code(*column).expect("a column"),
                prefix,
                generation: generation(*raw),
                key,
            };
            row.key().expect("a key")
        };
        assert_eq!(key(&a).cmp(&key(&b)), a.cmp(&b), "{a:?} {b:?}");
    }
    // The rows that are no records come behind every record, by column.
    let prefix = &[0xFF; 32];
    let last_record = Row::Record {
        column: Column::Meta,
        prefix,
        generation: Generation::MAX,
        key: &[0xFF; 40],
    };
    let namespace = Row::Namespace {
        prefix: &[0; 32],
        generation: Generation::MIN,
    };
    assert!(key_of(&last_record) < key_of(&namespace));
    // A bound stands before the prefixes of its line and end.
    let bound = Row::Bound {
        line: Column::Aux,
        end: End::Low,
    };
    let first = Row::Fringe {
        line: Column::Aux,
        end: End::Low,
        prefix: &[0; 32],
    };
    let other_end = Row::Bound {
        line: Column::Aux,
        end: End::High,
    };
    assert!(key_of(&bound) < key_of(&first));
    assert!(key_of(&first) < key_of(&other_end));
}

#[test]
fn a_key_that_is_no_rows_is_refused() {
    let prefix = &[8; 32];
    let generation = generation(7);
    assert_eq!(Row::of(&[]), Err(Fault::Cut));
    for code in [0, 5, 15, 20, 255] {
        let mut key = key_of(&Row::Namespace { prefix, generation });
        key[0] = code;
        assert_eq!(Row::of(&key), Err(Fault::Column));
        assert_eq!(Row::of(&[code]), Err(Fault::Column));
    }
    // A name: cut, with no generation, and with bytes behind it where the
    // row is nothing but its name.
    for column in [1, 2, 3, 4, 16, 19] {
        let mut key = key_of(&Row::Namespace { prefix, generation });
        key[0] = column;
        for len in 1..key.len() {
            assert_eq!(Row::of(&key[..len]), Err(Fault::Cut), "{column} {len}");
        }
        let mut none = key.clone();
        none[33..].fill(0);
        assert_eq!(Row::of(&none), Err(Fault::NoGeneration));
        key.push(0);
        match column {
            16 | 19 => assert_eq!(Row::of(&key), Err(Fault::Trailing)),
            _ => assert!(matches!(Row::of(&key), Ok(Row::Record { key: [0], .. }))),
        }
    }
    // A mark: its line, its prefix.
    let mark = key_of(&Row::Mark {
        line: Column::Data,
        prefix,
    });
    for line in [0, 5, 16, 17, 18, 19, 255] {
        let mut key = mark.clone();
        key[1] = line;
        assert_eq!(Row::of(&key), Err(Fault::Column));
    }
    for len in 1..mark.len() {
        assert_eq!(Row::of(&mark[..len]), Err(Fault::Cut));
    }
    let mut long = mark.clone();
    long.push(0);
    assert_eq!(Row::of(&long), Err(Fault::Trailing));
    // The fringe: its line, its end, a prefix or none.
    let fringe = key_of(&Row::Fringe {
        line: Column::Data,
        end: End::High,
        prefix,
    });
    for line in [0, 5, 16, 18, 255] {
        let mut key = fringe.clone();
        key[1] = line;
        assert_eq!(Row::of(&key), Err(Fault::Column));
        assert_eq!(Row::of(&key[..3]), Err(Fault::Column));
    }
    for end in [2, 255] {
        let mut key = fringe.clone();
        key[2] = end;
        assert_eq!(Row::of(&key), Err(Fault::Reserved));
        assert_eq!(Row::of(&key[..3]), Err(Fault::Reserved));
    }
    assert_eq!(Row::of(&fringe[..1]), Err(Fault::Cut));
    assert_eq!(Row::of(&fringe[..2]), Err(Fault::Cut));
    assert!(matches!(Row::of(&fringe[..3]), Ok(Row::Bound { .. })));
    for len in 4..fringe.len() {
        assert_eq!(Row::of(&fringe[..len]), Err(Fault::Cut));
    }
    let mut long = fringe.clone();
    long.push(0);
    assert_eq!(Row::of(&long), Err(Fault::Trailing));
}

#[test]
fn a_row_of_a_column_without_records_where_one_with_records_is_asked_for_has_no_key() {
    let prefix = &[8; 32];
    for line in [
        Column::Namespaces,
        Column::Marks,
        Column::Fringe,
        Column::Drops,
    ] {
        let rows = [
            Row::Record {
                column: line,
                prefix,
                generation: generation(1),
                key: b"k",
            },
            Row::Mark { line, prefix },
            Row::Bound {
                line,
                end: End::Low,
            },
            Row::Fringe {
                line,
                end: End::High,
                prefix,
            },
        ];
        for row in rows {
            let mut out = vec![1, 2, 3];
            assert_eq!(row.write(&mut out), Err(Fault::Column));
            assert_eq!(out, [1, 2, 3]);
            assert_eq!(row.key(), Err(Fault::Column));
        }
    }
}

#[test]
fn a_namespaces_entry_is_its_fields_byte_by_byte() {
    // A namespace that an element hosts and that holds aux records.
    let hosted = NamespaceEntry {
        tree_type: 5,
        columns: columns(&[Column::Aux]),
        unlinked: false,
        unhosted: None,
    };
    assert_eq!(entry_bytes(&hosted), [5, 0, 0b0010]);
    // Its Merk holds a record that no node links: the entry says what the
    // host's record says, and names the data column, where such a record
    // lies.
    let unlinked = true;
    let with_unlinked = NamespaceEntry {
        columns: columns(&[Column::Data, Column::Aux]),
        unlinked,
        ..hosted
    };
    assert_eq!(entry_bytes(&with_unlinked), [5, 0b0100, 0b0011]);
    // A Merk that no element hosts: no node, and nothing else to say.
    let empty = NamespaceEntry {
        tree_type: 0,
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(Unhosted::default()),
    };
    assert_eq!(entry_bytes(&empty), [0, 0b0001, 0]);
    // One with a root in page 0x0102, slot 6, and every flag.
    let full = NamespaceEntry {
        tree_type: 9,
        columns: columns(&[Column::Data, Column::Meta]),
        unlinked: true,
        unhosted: Some(Unhosted {
            root: Some(NodePlace::new(number(0x0102), slot(6))),
            own_value_pages: true,
        }),
    };
    assert_eq!(entry_bytes(&full), [9, 0b1111, 0b1001, 0x02, 0x01, 0, 0, 6]);
    // Each flag alone.
    let flag = |merk: Unhosted| {
        entry_bytes(&NamespaceEntry {
            unhosted: Some(merk),
            ..empty
        })[1]
    };
    let none = Unhosted::default();
    let root = Some(NodePlace::new(number(1), slot(0)));
    assert_eq!(flag(Unhosted { root, ..none }), 0b0011);
    assert_eq!(
        entry_bytes(&NamespaceEntry {
            columns: columns(&[Column::Data]),
            unlinked,
            ..empty
        })[1],
        0b0101
    );
    let own_value_pages = true;
    let own = Unhosted {
        own_value_pages,
        ..none
    };
    assert_eq!(flag(own), 0b1001);
}

#[test]
fn an_entry_that_is_none_is_refused() {
    let read = NamespaceEntry::read;
    for len in 0..3 {
        assert_eq!(read(&[5, 1, 1][..len]), Err(Fault::Cut));
    }
    // A flag or a column that is none.
    for bit in 4..8 {
        assert_eq!(read(&[5, 1 | (1 << bit), 1]), Err(Fault::Reserved));
        assert_eq!(read(&[5, 1, 1 | (1 << bit)]), Err(Fault::Reserved));
    }
    // What only a host says, of a Merk that an element hosts.
    for flags in [0b0010, 0b0110, 0b1000, 0b1100, 0b1110] {
        assert_eq!(read(&[5, flags, 1, 1, 0, 0, 0, 0]), Err(Fault::HostedFlags));
    }
    // A hosted namespace that holds no record has no entry.
    assert_eq!(read(&[5, 0, 0]), Err(Fault::Empty));
    // A record that no node links is a record of the data column: an
    // entry with the flag and without that column contradicts itself,
    // whoever hosts the Merk.
    for (flags, columns) in [(0b0100, 0), (0b0100, 0b1110), (0b0101, 0), (0b1111, 0b0010)] {
        let bytes = [5, flags, columns, 1, 0, 0, 0, 6];
        let len = if flags & 0b0010 != 0 { 8 } else { 3 };
        assert_eq!(read(&bytes[..len]), Err(Fault::Column), "{flags:#b}");
        // A drop record hosts, and is refused for that before.
        let dropped = match flags & 1 {
            0 => Fault::HostedFlags,
            _ => Fault::Column,
        };
        assert_eq!(Dropped::read(&bytes[..len]).err(), Some(dropped));
    }
    assert!(read(&[5, 0b0100, 0b0001]).is_ok());
    let contradicts = NamespaceEntry {
        tree_type: 5,
        columns: columns(&[Column::Aux, Column::Meta]),
        unlinked: true,
        unhosted: Some(Unhosted::default()),
    };
    let mut out = vec![7];
    assert_eq!(contradicts.write(&mut out), Err(Fault::Column));
    assert_eq!(out, [7]);
    let nothing = NamespaceEntry {
        tree_type: 5,
        columns: Columns::NONE,
        unlinked: false,
        unhosted: None,
    };
    let mut out = vec![7];
    assert_eq!(nothing.write(&mut out), Err(Fault::Empty));
    assert_eq!(out, [7]);
    // A root: cut, with no page, with no slot, and bytes behind it.
    let rooted = [5, 0b0011, 0, 1, 0, 0, 0, 6];
    assert!(read(&rooted).is_ok());
    for len in 3..rooted.len() {
        assert_eq!(read(&rooted[..len]), Err(Fault::Cut));
    }
    assert_eq!(read(&[5, 0b0011, 0, 0, 0, 0, 0, 6]), Err(Fault::NoPage));
    assert_eq!(read(&[5, 0b0011, 0, 1, 0, 0, 0, 255]), Err(Fault::NoSlot));
    assert_eq!(
        read(&[5, 0b0011, 0, 1, 0, 0, 0, 6, 0]),
        Err(Fault::Trailing)
    );
    assert_eq!(read(&[5, 0b0001, 0, 1]), Err(Fault::Trailing));
    assert_eq!(read(&[5, 0, 1, 0]), Err(Fault::Trailing));
}

#[test]
fn every_entry_has_one_form() {
    // Whatever reads is written again as the bytes it was read from, as a
    // namespace's entry and as a drop record.
    let mut read = 0;
    for flags in 0..=255u8 {
        for columns in 0..=255u8 {
            let tails: [&[u8]; 3] = [&[], &[1, 0, 0, 0, 6], &[1, 0, 0, 0, 6, 0]];
            for tail in tails {
                let mut bytes = vec![0x44, flags, columns];
                bytes.extend(tail);
                let entry = NamespaceEntry::read(&bytes);
                if let Ok(entry) = entry {
                    assert_eq!(entry_bytes(&entry), bytes);
                    read += 1;
                }
                let dropped = Dropped::read(&bytes);
                assert_eq!(dropped.is_ok(), entry.is_ok() && flags & 1 != 0);
                if let Ok(dropped) = dropped {
                    let mut out = Vec::new();
                    dropped.write(&mut out).expect("what was read");
                    assert_eq!(out, bytes);
                }
            }
        }
    }
    // Hosted: the 15 sets of columns, and with an unlinked record the 8
    // that name the data column. Unhosted: with a root and without, with
    // values of its own and without, the 16 sets, and with an unlinked
    // record the 8.
    assert_eq!(read, 15 + 8 + 4 * 16 + 4 * 8);
}

#[test]
fn a_drop_record_hosts_what_it_holds() {
    let dropped = Dropped {
        tree_type: 3,
        columns: columns(&[Column::Data, Column::Aux]),
        unlinked: true,
        merk: Unhosted {
            root: Some(NodePlace::new(number(0x0A0B), slot(2))),
            own_value_pages: false,
        },
    };
    let mut bytes = Vec::new();
    dropped.write(&mut bytes).expect("a drop record");
    assert_eq!(bytes, [3, 0b0111, 0b0011, 0x0B, 0x0A, 0, 0, 2]);
    // With a record that no node links it names the data column.
    let contradicts = Dropped {
        columns: columns(&[Column::Aux]),
        ..dropped
    };
    let mut out = vec![7];
    assert_eq!(contradicts.write(&mut out), Err(Fault::Column));
    assert_eq!(out, [7]);
    assert!(bytes.len() <= Dropped::MAX_LEN);
    assert_eq!(Dropped::read(&bytes), Ok(dropped));
    // The bytes are those of a namespace's entry.
    let entry = NamespaceEntry::read(&bytes).expect("an entry");
    assert_eq!(
        (entry.tree_type, entry.columns, entry.unhosted),
        (dropped.tree_type, dropped.columns, Some(dropped.merk))
    );
    assert_eq!(entry.unlinked, dropped.unlinked);
    assert_eq!(
        (entry.tree_type, entry.columns),
        (dropped.tree_type, dropped.columns)
    );
    // A subtree with no node and no flat record.
    let empty = Dropped {
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
        merk: Unhosted::default(),
    };
    let mut bytes = Vec::new();
    empty.write(&mut bytes).expect("a drop record");
    assert_eq!(bytes, [3, 1, 0]);
    assert_eq!(Dropped::read(&bytes), Ok(empty));
    // A drop record that an element is said to host.
    assert_eq!(Dropped::read(&[3, 0, 1]), Err(Fault::HostedFlags));
    assert_eq!(Dropped::read(&[3, 0, 0]), Err(Fault::HostedFlags));
    assert_eq!(Dropped::read(&[3, 1]), Err(Fault::Cut));
    assert_eq!(Dropped::read(&[3, 1, 16]), Err(Fault::Reserved));
}

#[test]
fn the_generations_above_a_prefix_are_five_bytes_each() {
    let above = [generation(1), generation(0x0001_0203_0405), Generation::MAX];
    let mut bytes = Vec::new();
    Generations::write(&above, &mut bytes);
    assert_eq!(
        bytes,
        [1, 0, 0, 0, 0, 5, 4, 3, 2, 1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
    );
    let read = Generations::read(&bytes).expect("generations");
    assert_eq!((read.len(), read.is_empty()), (3, false));
    assert_eq!(read.iter().collect::<Vec<_>>(), above);
    // A namespace at the top has none above it.
    let none = Generations::read(&[]).expect("generations");
    assert_eq!((none.len(), none.is_empty()), (0, true));
    assert_eq!(none.iter().count(), 0);
    // Bytes that are no whole generations, and a field that holds none.
    for len in [1, 4, 6, 14] {
        assert_eq!(Generations::read(&bytes[..len]), Err(Fault::Cut));
    }
    bytes[5..10].fill(0);
    assert_eq!(Generations::read(&bytes), Err(Fault::NoGeneration));
}

#[test]
fn a_bound_is_a_prefix() {
    assert_eq!(read_bound(&[9; 32]), Ok(&[9; 32]));
    for len in 0..32 {
        assert_eq!(read_bound(&[9; 32][..len]), Err(Fault::Cut));
    }
    assert_eq!(read_bound(&[9; 33]), Err(Fault::Trailing));
}

/// One row of each kind with a value it may have, in the order of their
/// keys.
fn one_of_each() -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = &[8; 32];
    let generation = generation(7);
    let entry = entry_bytes(&NamespaceEntry {
        tree_type: 1,
        columns: columns(&[Column::Aux]),
        unlinked: false,
        unhosted: Some(Unhosted::default()),
    });
    let mut above = Vec::new();
    Generations::write(&[generation, Generation::MAX], &mut above);
    let (line, end) = (Column::Aux, End::High);
    vec![
        (
            key_of(&Row::Record {
                column: Column::Aux,
                prefix,
                generation,
                key: b"key",
            }),
            b"any bytes".to_vec(),
        ),
        (
            key_of(&Row::Namespace { prefix, generation }),
            entry.clone(),
        ),
        (key_of(&Row::Mark { line, prefix }), Vec::new()),
        (key_of(&Row::Bound { line, end }), vec![3; 32]),
        (key_of(&Row::Fringe { line, end, prefix }), above),
        (key_of(&Row::Drop { prefix, generation }), entry),
    ]
}

#[test]
fn a_rows_value_is_checked_by_what_the_row_is() {
    let rows = one_of_each();
    for (key, value) in &rows {
        assert_eq!(check_row(key, value), Row::of(key));
        assert!(check_row(key, value).is_ok());
    }
    let [record, namespace, mark, bound, fringe, dropped] = &rows[..] else {
        panic!("six rows");
    };
    // A record's value is its own.
    assert!(check_row(&record.0, &[]).is_ok());
    assert!(check_row(&record.0, &[0xFF; 100]).is_ok());
    assert_eq!(check_row(&namespace.0, &[1, 0, 0]), Err(Fault::Empty));
    assert_eq!(check_row(&namespace.0, &[1, 0, 2]).map(|_| ()), Ok(()));
    assert_eq!(check_row(&dropped.0, &[1, 0, 2]), Err(Fault::HostedFlags));
    assert_eq!(check_row(&mark.0, &[0]), Err(Fault::Trailing));
    assert_eq!(check_row(&bound.0, &[]), Err(Fault::Cut));
    assert_eq!(check_row(&bound.0, &[0; 33]), Err(Fault::Trailing));
    assert_eq!(check_row(&fringe.0, &[1, 0, 0]), Err(Fault::Cut));
    assert_eq!(check_row(&fringe.0, &[0; 5]), Err(Fault::NoGeneration));
    assert!(check_row(&fringe.0, &[]).is_ok());
    // A key that is no row's.
    assert_eq!(check_row(&[0], &[]), Err(Fault::Column));
}

#[test]
fn the_rows_lie_in_a_leaf_in_the_order_of_their_keys() {
    let rows = one_of_each();
    let mut builder = FlatLeafBuilder::new(number(9), &[]).expect("a builder");
    for (key, value) in &rows {
        builder.push(key, &EntryValue::Whole(value)).expect("room");
    }
    let image = builder.finish(place(1, 4)).expect("a leaf");
    let leaf = FlatLeaf::open(&image, number(9), place(1, 4)).expect("a leaf");
    leaf.check().expect("a leaf");
    assert_eq!(leaf.count(), rows.len());
    for (key, value) in &rows {
        assert_eq!(leaf.get(key), Ok(Some(EntryValue::Whole(value))));
    }
    let kinds: Vec<u8> = (leaf.entries())
        .map(|entry| {
            let entry = entry.expect("an entry");
            let EntryValue::Whole(value) = entry.value else {
                panic!("a long value");
            };
            check_row(entry.suffix, value).expect("a row");
            entry.suffix[0]
        })
        .collect();
    assert_eq!(kinds, [2, 16, 17, 18, 18, 19]);
}

#[test]
fn random_rows_round_trip_and_random_bytes_never_panic() {
    let mut rng = SplitMix64::new(0x0113);
    for _ in 0..20_000 {
        let prefix: Prefix = rng.bytes(32).try_into().expect("32 bytes");
        let own = any_bytes(&mut rng, 80);
        let row = any_row(&mut rng, &prefix, &own);
        let key = key_of(&row);
        // Any byte changed, any cut and any byte more: a row with that
        // very key, or a fault.
        let mut other = key.clone();
        match below(&mut rng, 3) {
            0 => other.truncate(below(&mut rng, key.len() as u64) as usize),
            1 => other.push(rng.next_u64() as u8),
            _ => {
                let at = below(&mut rng, key.len() as u64) as usize;
                other[at] ^= 1 << below(&mut rng, 8);
            }
        }
        if let Ok(row) = Row::of(&other) {
            assert_eq!(row.key().as_deref(), Ok(&other[..]));
        }
    }
    for _ in 0..20_000 {
        let mut bytes = any_bytes(&mut rng, 48);
        if let Some(first) = bytes.first_mut() {
            // Half of them begin as a row does.
            if *first & 1 == 0 {
                *first = [1, 2, 3, 4, 16, 17, 18, 19][usize::from(*first >> 5)];
            }
        }
        if let Ok(row) = Row::of(&bytes) {
            assert_eq!(row.key().as_deref(), Ok(&bytes[..]));
        }
        let value = any_bytes(&mut rng, 12);
        let _ = check_row(&bytes, &value);
        if let Ok(entry) = NamespaceEntry::read(&value) {
            assert_eq!(entry_bytes(&entry), value);
        }
        if let Ok(dropped) = Dropped::read(&value) {
            let mut out = Vec::new();
            dropped.write(&mut out).expect("what was read");
            assert_eq!(out, value);
        }
        if let Ok(read) = Generations::read(&value) {
            let mut out = Vec::new();
            Generations::write(&read.iter().collect::<Vec<_>>(), &mut out);
            assert_eq!(out, value);
        }
        let _ = read_bound(&bytes);
    }
}
