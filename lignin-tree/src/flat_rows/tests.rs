//! The cursor of the flat rows, held to the rows that a tree was built
//! of.

use std::error::Error as _;

use lignin_format::v2::{
    flat, value::EntryValue, FlatBranchBuilder, FlatLeafBuilder, Generation, PageKind, PageNumber,
};
use lignin_store::v2::{Load, Pages, Places};

use super::{FlatRows, RowsError, NOT_BELOW, OTHER_KIND};
use crate::maker::{mem::MemStore, FlatBulk};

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

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// Rows of flat records: `namespaces` prefixes, each with up to `most`
/// records in one column, with values of up to `value_len` bytes.
fn rows(seed: u64, namespaces: usize, most: u64, value_len: u64) -> Rows {
    let mut rng = Rng(seed | 1);
    let mut rows = Rows::new();
    for _ in 0..namespaces {
        let prefix: [u8; 32] = rng.bytes(32).try_into().expect("32 bytes");
        let generation = Generation::new(1 + rng.below(1 << 30)).expect("a generation");
        let column = 1 + rng.below(4) as u8;
        let head = flat::name_head(column, &prefix, generation);
        for _ in 0..1 + rng.below(most) {
            let own = rng.below(25) as usize;
            let len = rng.below(value_len + 1) as usize;
            rows.push(([&head[..], &rng.bytes(own)].concat(), rng.bytes(len)));
        }
    }
    rows.sort();
    rows.dedup_by(|a, b| a.0 == b.0);
    rows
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

/// The key and the value of the row that `cursor` stands on, where its
/// value is whole in its entry.
fn row(cursor: &FlatRows<'_, MemStore>) -> (Vec<u8>, Vec<u8>) {
    let key = cursor.key().expect("a row").to_vec();
    match cursor.value().expect("a value that reads") {
        Some(EntryValue::Whole(value)) => (key, value.to_vec()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_cursor_passes_every_row_in_both_directions() {
    let mut branches = 0;
    for (seed, namespaces, most) in [(1, 0, 1), (2, 1, 1), (3, 3, 40), (4, 300, 60)] {
        let rows = rows(seed, namespaces, most, 300);
        let (store, root) = build(&rows);
        assert_eq!(root.is_none(), rows.is_empty());
        branches = store.count_of(PageKind::FlatBranch);
        let mut cursor = FlatRows::new(&store, root);

        // A cursor that was not sought stands nowhere, and from nowhere
        // a step does nothing.
        assert_eq!(cursor.key(), None);
        assert!(matches!(cursor.value(), Ok(None)));
        assert!(!cursor.step().expect("a step") && !cursor.back().expect("a step"));

        let mut seen = Rows::new();
        let mut on = cursor.seek(&[]).expect("a seek");
        while on {
            seen.push(row(&cursor));
            on = cursor.step().expect("a step");
        }
        assert_eq!(seen, rows);
        // Past the last row it stands nowhere again.
        assert_eq!(cursor.key(), None);
        assert!(!cursor.step().expect("a step") && !cursor.back().expect("a step"));

        let mut seen = Rows::new();
        let mut on = cursor.last().expect("the last row");
        while on {
            seen.push(row(&cursor));
            on = cursor.back().expect("a step");
        }
        seen.reverse();
        assert_eq!(seen, rows);
        assert_eq!(cursor.key(), None);
    }
    // The largest of them has branches above its leaves, and a branch
    // above those.
    assert!(branches > 2, "{branches}");
}

#[test]
fn a_seek_stands_on_the_first_row_that_is_not_below_its_key() {
    let rows = rows(5, 60, 30, 60);
    let (store, root) = build(&rows);
    assert!(store.count_of(PageKind::FlatBranch) > 0);
    let mut cursor = FlatRows::new(&store, root);
    let mut rng = Rng(77);
    let mut keys: Vec<Vec<u8>> = vec![Vec::new(), vec![0], vec![0xFF; 70]];
    for (key, _) in &rows {
        // The key itself, the keys just above it, and keys below it.
        keys.push(key.clone());
        keys.push([&key[..], &[0]].concat());
        keys.push(key[..key.len() - 1].to_vec());
        let mut above = key.clone();
        *above.last_mut().expect("a byte") = above[above.len() - 1].wrapping_add(1);
        keys.push(above);
        keys.push(key[..rng.below(key.len() as u64) as usize].to_vec());
    }
    for key in &keys {
        let at = rows.partition_point(|(row, _)| row < key);
        assert_eq!(
            cursor.seek(key).expect("a seek"),
            at < rows.len(),
            "{key:?}"
        );
        assert_eq!(
            cursor.key(),
            rows.get(at).map(|(row, _)| &row[..]),
            "{key:?}"
        );
        // And the last row below the key is the row before that one.
        assert_eq!(cursor.seek_before(key).expect("a seek"), at > 0, "{key:?}");
        let before = at.checked_sub(1).map(|at| &rows[at].0[..]);
        assert_eq!(cursor.key(), before, "{key:?}");
    }
}

#[test]
fn the_rows_under_a_head_are_counted_up_to_a_limit() {
    let rows = rows(6, 40, 50, 40);
    let (store, root) = build(&rows);
    let mut cursor = FlatRows::new(&store, root);
    let mut heads: Vec<Vec<u8>> = vec![Vec::new(), vec![1], vec![9], vec![0xFF; 33]];
    for (key, _) in &rows {
        // A column with its prefix, and those with the generation.
        heads.push(key[..33].to_vec());
        heads.push(key[..flat::NAME_HEAD].to_vec());
    }
    heads.dedup();
    let mut most = 0;
    for head in &heads {
        let all = rows.iter().filter(|(key, _)| key.starts_with(head)).count();
        most = most.max(all);
        for limit in [0, 1, 2, all, all + 1, usize::MAX] {
            let counted = cursor.count_under(head, limit).expect("a count");
            assert_eq!(counted, all.min(limit), "{head:?} up to {limit}");
        }
    }
    assert_eq!(most, rows.len());
    assert_eq!(cursor.count_under(&[9], 5).expect("a count"), 0);
}

#[test]
fn a_value_that_is_longer_than_an_entry_is_shown_as_its_pages() {
    let rows = rows(7, 12, 6, 9_000);
    let (store, root) = build(&rows);
    let mut cursor = FlatRows::new(&store, root);
    let (mut whole, mut long) = (0, 0);
    let mut on = cursor.seek(&[]).expect("a seek");
    for (key, value) in &rows {
        assert!(on);
        assert_eq!(cursor.key(), Some(&key[..]));
        match cursor.value().expect("a value that reads").expect("a row") {
            EntryValue::Whole(read) => {
                assert_eq!(read, value);
                whole += 1;
            }
            EntryValue::Long { len, .. } => {
                assert_eq!(len as usize, value.len());
                long += 1;
            }
        }
        on = cursor.step().expect("a step");
    }
    assert!(!on && whole > 0 && long > 0, "{whole} {long}");
}

#[test]
fn pages_that_are_no_flat_tree_are_told_by_name() {
    // A root that the store has no page for.
    let (store, _) = build(&rows(8, 3, 5, 20));
    let absent = PageNumber::new(9_999).expect("a page number");
    let error = (FlatRows::new(&store, Some(absent)).seek(&[])).expect_err("no such page");
    assert!(matches!(error, RowsError::Store(_)), "{error}");
    assert!(error
        .to_string()
        .starts_with("a page of the flat tree was not read: "));
    assert!(error.source().is_some());
    let error = (FlatRows::new(&store, Some(absent)).last()).expect_err("no such page");
    assert!(matches!(error, RowsError::Store(_)), "{error}");

    // A root that is a page of a long value.
    let (store, _) = build(&rows(7, 12, 6, 9_000));
    let long = (store.numbers())
        .find(|number| {
            let (_, image) = store.get(*number).expect("a page of the store");
            PageKind::from_code(image[0]).is_ok_and(|kind| kind == PageKind::Long)
        })
        .expect("a page of a long value");
    let error = (FlatRows::new(&store, Some(long)).seek(&[])).expect_err("no flat page");
    assert!(matches!(error, RowsError::Shape(OTHER_KIND)), "{error}");
    assert_eq!(error.to_string(), OTHER_KIND);
    assert!(error.source().is_none());

    // A branch that names a branch of its own level.
    let mut store = MemStore::new();
    let page = |store: &mut MemStore| {
        (
            store.number().expect("a number"),
            store.place().expect("a place"),
        )
    };
    let mut leaves = Vec::new();
    for key in [b"a", b"m"] {
        let (leaf, at) = page(&mut store);
        let mut builder = FlatLeafBuilder::new(leaf, &[]).expect("a leaf");
        (builder.push(key, &EntryValue::Whole(b"1"))).expect("a row");
        (store.write(leaf, at, &builder.finish(at).expect("a leaf"))).expect("a write");
        leaves.push(leaf);
    }
    let (low, low_at) = page(&mut store);
    let mut builder = FlatBranchBuilder::new(low, 1, &[], leaves[0]).expect("a branch");
    builder.push(b"m", leaves[1]).expect("a separator");
    (store.write(low, low_at, &builder.finish(low_at).expect("a branch"))).expect("a write");
    let (top, top_at) = page(&mut store);
    let mut builder = FlatBranchBuilder::new(top, 1, &[], low).expect("a branch");
    builder.push(b"z", leaves[1]).expect("a separator");
    (store.write(top, top_at, &builder.finish(top_at).expect("a branch"))).expect("a write");
    // From the lower branch the tree reads.
    let mut cursor = FlatRows::new(&store, Some(low));
    assert!(cursor.seek(&[]).expect("a seek"));
    assert_eq!(cursor.key(), Some(&b"a"[..]));
    assert!(format!("{cursor:?}").contains("on: true"));
    assert!(cursor.step().expect("a step"));
    assert_eq!(cursor.key(), Some(&b"m"[..]));
    assert!(!cursor.step().expect("a step"));
    // From the upper one it does not.
    let error = (FlatRows::new(&store, Some(top)).seek(&[])).expect_err("no tree");
    assert!(matches!(error, RowsError::Shape(NOT_BELOW)), "{error}");

    // A page that is not in its form is said with what the format says.
    let fault = PageKind::from_code(0).expect_err("no kind has the code 0");
    let error = RowsError::from(fault);
    assert!(error
        .to_string()
        .starts_with("a page of the flat tree is not in its form: "));
    assert!(error.source().is_some());
}
