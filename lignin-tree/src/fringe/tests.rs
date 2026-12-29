//! The fringe in memory and in rows, each held to a count by hand over
//! the prefixes it was made of.

use std::collections::BTreeSet;

use lignin_format::v2::{
    flat,
    rows::{check_row, Column, Columns, End, Generations, NamespaceEntry, Prefix, Row},
    Generation, PageNumber,
};

use super::{
    beyond_in_rows, end_of, marks_beyond, Answer, Beyond, Fringe, OnLines, LINES, NO_BOUND, NO_LINE,
};
use crate::{
    flat_rows::{FlatRows, RowsError},
    maker::{mem::MemStore, FlatBulk},
};

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// Numbers that a seed gives, the same in every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn prefix(&mut self) -> Prefix {
        let mut prefix = [0; 32];
        prefix.fill_with(|| self.next() as u8);
        prefix
    }
}

fn generation(raw: u64) -> Generation {
    Generation::new(raw).expect("a generation")
}

/// The flat tree of `rows`, in a store in memory, and its root.
fn build(rows: &Rows) -> (MemStore, Option<PageNumber>) {
    let mut store = MemStore::new();
    let mut bulk = FlatBulk::new(90);
    for (key, value) in rows {
        (bulk.push(&mut store, key, value)).expect("rows in the order of their keys");
    }
    let (root, _) = bulk.finish(&mut store).expect("a tree");
    (store, root)
}

/// A prefix that is `prefix` with its last byte changed by one, where
/// that is another prefix: one just beside it.
fn beside(prefix: &Prefix, up: bool) -> Prefix {
    let mut beside = *prefix;
    beside[31] = match up {
        true => beside[31].saturating_add(1),
        false => beside[31].saturating_sub(1),
    };
    beside
}

/// What the fringe of an end says of `prefix`, counted by hand over
/// `all`, the prefixes of the line that have a record: the outermost
/// `length` are kept.
fn by_hand(
    all: &BTreeSet<Prefix>,
    length: usize,
    end: End,
    prefix: &Prefix,
    limit: usize,
) -> Beyond {
    let kept: Vec<&Prefix> = match end {
        End::Low => all.iter().take(length).collect(),
        End::High => all.iter().rev().take(length).collect(),
    };
    // The bound is the innermost that is kept where one is left out, and
    // the far end of the line otherwise. Where one is left out and none
    // is kept, it is the end itself.
    let bound = match (all.len() > length, kept.last(), end) {
        (true, Some(innermost), _) => **innermost,
        (true, None, End::Low) => [0; 32],
        (true, None, End::High) => [0xff; 32],
        (false, _, End::Low) => [0xff; 32],
        (false, _, End::High) => [0; 32],
    };
    let beyond = kept.iter().filter(|kept| match end {
        End::Low => **kept < prefix,
        End::High => **kept > prefix,
    });
    Beyond {
        rows: beyond.count().min(limit),
        at_bound: match end {
            End::Low => *prefix <= bound,
            End::High => *prefix >= bound,
        },
    }
}

/// The prefixes that questions are asked of: each of `all`, one just
/// beside each, the two ends of all prefixes, and some that no namespace
/// has.
fn asked(all: &BTreeSet<Prefix>, rng: &mut Rng) -> Vec<Prefix> {
    let mut asked = vec![[0; 32], [0xff; 32]];
    for prefix in all {
        asked.extend([*prefix, beside(prefix, true), beside(prefix, false)]);
    }
    asked.extend((0..20).map(|_| rng.prefix()));
    asked
}

#[test]
fn a_fringe_keeps_the_outermost_prefixes_of_each_end_and_says_what_lies_beyond_one() {
    let mut rng = Rng(0x5eed);
    for (namespaces, length) in [
        (0, 4),
        (1, 4),
        (3, 4),
        (4, 4),
        (5, 4),
        (40, 4),
        (40, 1),
        (300, 16),
        (0, 0),
        (1, 0),
        (40, 0),
    ] {
        // Each namespace has a record on some lines, and generations
        // above it.
        let mut all: [BTreeSet<Prefix>; 3] = Default::default();
        let mut fringe = Fringe::new(length);
        let mut above_of = std::collections::BTreeMap::new();
        for at in 0..namespaces {
            let prefix = rng.prefix();
            let on = OnLines([rng.below(4) > 0, rng.below(3) == 0, rng.below(5) == 0]);
            let above: Vec<Generation> = (0..rng.below(4))
                .map(|depth| generation(1 + at as u64 * 8 + depth))
                .collect();
            fringe.see(&prefix, &above, on);
            for (line, on) in all.iter_mut().zip(on.0) {
                if on {
                    line.insert(prefix);
                }
            }
            above_of.insert(prefix, above);
        }
        let rows = fringe.rows();
        // The rows are rows of the flat tree, in the order of their
        // keys, and each end has its bound.
        assert!(rows.windows(2).all(|pair| pair[0].0 < pair[1].0));
        let bounds = rows.iter().filter(|(key, value)| {
            matches!(check_row(key, value).expect("a row"), Row::Bound { .. })
        });
        assert_eq!(bounds.count(), 6, "{namespaces} namespaces");
        for (key, value) in &rows {
            if let Row::Fringe { prefix, .. } = check_row(key, value).expect("a row") {
                let above = Generations::read(value).expect("generations");
                assert_eq!(above.iter().collect::<Vec<_>>(), above_of[prefix]);
            }
        }
        let (store, root) = build(&rows);
        let mut cursor = FlatRows::new(&store, root);
        for (line, all) in LINES.iter().zip(&all) {
            for back in [false, true] {
                let end = end_of(back);
                let side = fringe.side(*line, end).expect("a line with a fringe");
                assert_eq!(side.kept().count(), all.len().min(length));
                for prefix in asked(all, &mut rng) {
                    for limit in [0, 1, 2, length, length + 1, usize::MAX] {
                        let expected = by_hand(all, length, end, &prefix, limit);
                        let said = fringe.beyond(*line, &prefix, back, limit);
                        assert_eq!(said, Some(expected), "{line:?} {end:?} limit {limit}");
                        let read = beyond_in_rows(&mut cursor, *line, &prefix, back, limit);
                        assert_eq!(read.expect("the rows read"), Some(expected));
                        // Whatever an end keeps, a count that it answers
                        // is the count where each prefix has one record,
                        // and it leaves a count to the records only
                        // where prefixes lie beyond, or where it keeps
                        // none.
                        let lie_beyond = all.iter().filter(|other| match end {
                            End::Low => **other < prefix,
                            End::High => **other > prefix,
                        });
                        let lie_beyond = lie_beyond.count();
                        match expected.answer(0, limit) {
                            Answer::Count(count) => assert_eq!(
                                count,
                                lie_beyond.min(limit),
                                "{line:?} {end:?} limit {limit}, a fringe of {length}"
                            ),
                            Answer::Records => assert!(lie_beyond > 0 || length == 0),
                        }
                        // Inside the bound every prefix of the fringe
                        // lies beyond.
                        if !expected.at_bound {
                            assert_eq!(expected.rows, length.min(limit));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_namespace_said_again_is_kept_once_and_as_it_was_said_last() {
    let mut fringe = Fringe::new(2);
    let prefixes: Vec<Prefix> = (1..=4_u8).map(|at| [at; 32]).collect();
    let data = OnLines([true, false, false]);
    for round in 1..=3_u64 {
        for prefix in &prefixes {
            fringe.see(prefix, &[generation(round)], data);
        }
    }
    for (end, kept) in [(End::Low, [0, 1]), (End::High, [2, 3])] {
        let side = fringe.side(Column::Data, end).expect("the data line");
        let said: Vec<(Prefix, Vec<Generation>)> = side
            .kept()
            .map(|(prefix, above)| (*prefix, above.to_vec()))
            .collect();
        let expected = kept.map(|at| (prefixes[at], vec![generation(3)]));
        assert_eq!(said, expected);
        // One prefix of the four is the innermost that is kept.
        assert_eq!(side.bound(), prefixes[[1, 2][end as usize]]);
    }
    // A line that no namespace was said for keeps none, and is whole.
    let aux = fringe.side(Column::Aux, End::High).expect("the aux line");
    assert_eq!((aux.kept().count(), aux.bound()), (0, [0; 32]));
    assert!(fringe.side(Column::Roots, End::Low).is_none());
    assert!(fringe
        .beyond(Column::Namespaces, &[0; 32], false, 1)
        .is_none());
}

#[test]
fn the_lines_of_a_namespace_are_those_of_its_columns_and_of_its_merk() {
    let columns = |columns: &[Column]| {
        let all = columns
            .iter()
            .try_fold(Columns::NONE, |all, column| all.with(*column));
        all.expect("columns of records")
    };
    assert_eq!(OnLines::of(Columns::NONE, false), OnLines([false; 3]));
    assert!(!OnLines::of(Columns::NONE, false).any());
    // A node of a Merk is a record of the data line.
    assert_eq!(
        OnLines::of(Columns::NONE, true),
        OnLines([true, false, false])
    );
    assert_eq!(
        OnLines::of(columns(&[Column::Data]), false),
        OnLines([true, false, false])
    );
    assert_eq!(
        OnLines::of(columns(&[Column::Aux, Column::Meta]), false),
        OnLines([false, true, true])
    );
    // The roots column is no line of a fringe.
    let roots = OnLines::of(columns(&[Column::Roots]), false);
    assert!(!roots.any());
    assert!(OnLines::of(columns(&[Column::Roots, Column::Meta]), false).any());
}

#[test]
fn a_count_is_answered_from_the_rows_or_left_to_the_records() {
    let beyond = |rows: usize, at_bound: bool| Beyond { rows, at_bound };
    for at_bound in [false, true] {
        // As many prefixes and marks as are asked for: answered.
        assert_eq!(beyond(1, at_bound).answer(0, 1), Answer::Count(1));
        assert_eq!(beyond(0, at_bound).answer(1, 1), Answer::Count(1));
        assert_eq!(beyond(2, at_bound).answer(1, 3), Answer::Count(3));
        assert_eq!(beyond(5, at_bound).answer(9, 3), Answer::Count(3));
        assert_eq!(beyond(0, at_bound).answer(0, 0), Answer::Count(0));
        // Prefixes there, and fewer of them and of marks than asked: the
        // rows do not count their records.
        assert_eq!(beyond(1, at_bound).answer(0, 2), Answer::Records);
        assert_eq!(beyond(2, at_bound).answer(1, 4), Answer::Records);
    }
    // No prefix beyond a subtree at the bound or further out: the marks
    // are all, and none is none.
    assert_eq!(beyond(0, true).answer(0, 1), Answer::Count(0));
    assert_eq!(beyond(0, true).answer(2, 5), Answer::Count(2));
    // Inside the bound a fringe has a prefix beyond: with none said, the
    // records are counted.
    assert_eq!(beyond(0, false).answer(0, 1), Answer::Records);
    assert_eq!(
        beyond(usize::MAX, false).answer(usize::MAX, 7),
        Answer::Count(7)
    );
}

/// The key of the mark on `line` at `prefix`.
fn mark(line: Column, prefix: &Prefix) -> Vec<u8> {
    (Row::Mark { line, prefix }).key().expect("a line")
}

#[test]
fn the_marks_of_a_line_are_counted_beyond_a_prefix_each_once() {
    let mut rng = Rng(0xa11);
    let mut marks: [BTreeSet<Prefix>; 2] = Default::default();
    for _ in 0..30 {
        marks[rng.below(2) as usize].insert(rng.prefix());
    }
    // The marks of two lines, and rows of other columns on both sides of
    // them.
    let lines = [Column::Data, Column::Meta];
    let mut rows = Rows::new();
    for (line, marks) in lines.iter().zip(&marks) {
        rows.extend(marks.iter().map(|prefix| (mark(*line, prefix), Vec::new())));
    }
    let entry = NamespaceEntry {
        tree_type: 0,
        columns: Columns::NONE
            .with(Column::Aux)
            .expect("a column of records"),
        unlinked: false,
        unhosted: None,
    };
    let mut value = Vec::new();
    entry.write(&mut value).expect("an entry");
    let name = flat::name_head(Column::Namespaces.code(), &[0xff; 32], generation(1));
    rows.push((name.to_vec(), value));
    rows.extend(Fringe::new(4).rows());
    rows.sort();
    let (store, root) = build(&rows);
    let mut cursor = FlatRows::new(&store, root);
    for (line, marks) in lines.iter().zip(&marks) {
        let mut rng = Rng(7);
        for prefix in asked(marks, &mut rng) {
            for limit in [0, 1, 3, 100] {
                let behind = marks.iter().filter(|mark| **mark > prefix).count();
                let before = marks.iter().filter(|mark| **mark < prefix).count();
                let said = |cursor: &mut FlatRows<'_, MemStore>, back: bool| {
                    marks_beyond(cursor, *line, &prefix, back, limit).expect("the rows read")
                };
                assert_eq!(said(&mut cursor, false), behind.min(limit));
                assert_eq!(said(&mut cursor, true), before.min(limit));
            }
        }
    }
    // A line with no mark, and a column that is no line.
    assert_eq!(
        marks_beyond(&mut cursor, Column::Aux, &[0; 32], false, 9).expect("the rows read"),
        0
    );
    let refused = marks_beyond(&mut cursor, Column::Marks, &[0; 32], false, 9);
    assert!(
        matches!(refused, Err(RowsError::Shape(NO_LINE))),
        "{refused:?}"
    );
}

#[test]
fn rows_with_no_bound_hold_no_fringe_and_a_bound_that_is_no_prefix_fails_the_read() {
    // No flat tree, and one with no row of a fringe.
    let store = MemStore::new();
    let mut cursor = FlatRows::new(&store, None);
    let none = beyond_in_rows(&mut cursor, Column::Data, &[1; 32], false, 1);
    assert_eq!(none.expect("no row is read"), None);
    let rows: Rows = vec![(mark(Column::Data, &[9; 32]), Vec::new())];
    let (store, root) = build(&rows);
    let mut cursor = FlatRows::new(&store, root);
    for line in LINES {
        for back in [false, true] {
            let none = beyond_in_rows(&mut cursor, line, &[1; 32], back, 1);
            assert_eq!(none.expect("the rows read"), None);
        }
    }
    // The fringe of one end alone: the other end holds none.
    let bound_of = |end: End| {
        (Row::Bound {
            line: Column::Aux,
            end,
        })
        .key()
        .expect("a line")
    };
    let rows: Rows = vec![(bound_of(End::High), vec![0; 32])];
    let (store, root) = build(&rows);
    let mut cursor = FlatRows::new(&store, root);
    let high = beyond_in_rows(&mut cursor, Column::Aux, &[1; 32], false, 1);
    assert_eq!(
        high.expect("the rows read"),
        Some(Beyond {
            rows: 0,
            at_bound: true
        })
    );
    let low = beyond_in_rows(&mut cursor, Column::Aux, &[1; 32], true, 1);
    assert_eq!(low.expect("the rows read"), None);
    // A bound of 31 bytes, and one that is longer than an entry holds.
    for value in [vec![0; 31], vec![0; 33], vec![7; 20_000]] {
        let rows: Rows = vec![(bound_of(End::High), value)];
        let (store, root) = build(&rows);
        let mut cursor = FlatRows::new(&store, root);
        let refused = beyond_in_rows(&mut cursor, Column::Aux, &[1; 32], false, 1);
        assert!(
            matches!(refused, Err(RowsError::Shape(NO_BOUND))),
            "{refused:?}"
        );
    }
    // A line that has no fringe is not asked of the rows.
    let refused = beyond_in_rows(&mut cursor, Column::Roots, &[1; 32], false, 1);
    assert!(
        matches!(refused, Err(RowsError::Shape(NO_LINE))),
        "{refused:?}"
    );
}
