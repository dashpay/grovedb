//! The flat tree, built from its rows.

use lignin_format::v2::{
    flat::{self, FlatBranch, FlatLeaf},
    long, FlatBranchBuilder, FlatLeafBuilder, Generation, Image, PageKind, PageNumber, Place,
};

use lignin_store::v2::{Error as StoreError, Load, Pages, Places};

use super::model::Rng;
use crate::maker::{
    check::{CheckError, Walk},
    mem::MemStore,
    FlatBulk, FlatCounts, MakeError,
};

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// Rows of flat records: `namespaces` prefixes, each with up to `most`
/// records in a column, with keys of up to `key_len` bytes.
fn rows(seed: u64, namespaces: usize, most: usize, key_len: usize, value_len: usize) -> Rows {
    let mut rng = Rng::new(seed);
    let mut rows = Rows::new();
    for _ in 0..namespaces {
        let prefix: [u8; 32] = rng.bytes(32).try_into().unwrap();
        let generation = Generation::new(1 + rng.below(1 << 30)).unwrap();
        let column = 1 + rng.below(4) as u8;
        let head = flat::name_head(column, &prefix, generation);
        for _ in 0..1 + rng.below(most as u64) {
            let own = rng.below(key_len as u64 + 1) as usize;
            let len = rng.below(value_len as u64 + 1) as usize;
            rows.push(([&head[..], &rng.bytes(own)].concat(), rng.bytes(len)));
        }
    }
    rows.sort();
    rows.dedup_by(|a, b| a.0 == b.0);
    rows
}

fn build(rows: &Rows, fill: u8) -> (MemStore, Option<PageNumber>, FlatCounts) {
    let mut store = MemStore::new();
    let mut bulk = FlatBulk::new(fill);
    for (key, value) in rows {
        bulk.push(&mut store, key, value)
            .expect("rows in the order of their keys");
    }
    let (root, counts) = bulk.finish(&mut store).expect("a tree");
    assert_eq!(store.unwritten(), (0, 0));
    (store, root, counts)
}

/// Walks the tree, holds every page to its form and to the order of the
/// tree, and returns its rows.
fn read(store: &MemStore, root: PageNumber) -> Rows {
    let mut walk = Walk::new(store);
    let mut rows = Rows::new();
    walk.flat(root, &mut |key, value| {
        rows.push((key.to_vec(), value.to_vec()))
    })
    .expect("a tree that a reader may rely on");
    assert_eq!(
        walk.lost(store.numbers()),
        Vec::new(),
        "no page that nothing names"
    );
    assert_eq!(walk.census().rows as usize, rows.len());
    rows
}

#[test]
fn a_tree_with_no_row_has_no_page_and_one_with_one_row_is_a_leaf() {
    let (store, root, counts) = build(&Rows::new(), 90);
    assert_eq!(
        (root, counts, store.len()),
        (None, FlatCounts::default(), 0)
    );
    let one = vec![(b"\x02key".to_vec(), b"value".to_vec())];
    let (store, root, counts) = build(&one, 90);
    assert_eq!((counts.rows, counts.leaves, counts.branches), (1, 1, 0));
    let leaf = FlatLeaf::from_opened(store.page(root.unwrap()).unwrap()).unwrap();
    // A leaf's prefix is what its keys share: of one key, all of it.
    assert_eq!((leaf.count(), leaf.prefix()), (1, &b"\x02key"[..]));
    assert_eq!(read(&store, root.unwrap()), one);
}

#[test]
fn rows_come_back_in_their_order_from_trees_of_one_to_three_levels() {
    for (seed, namespaces, most, fill) in [
        (1, 1, 8, 90),
        (2, 40, 60, 100),
        (3, 900, 150, 50),
        (4, 2_000, 90, 90),
    ] {
        let rows = rows(seed, namespaces, most, 40, 60);
        let (store, root, counts) = build(&rows, fill);
        let root = root.unwrap();
        assert_eq!(read(&store, root), rows, "seed {seed}");
        assert_eq!(counts.rows as usize, rows.len());
        assert_eq!(counts.leaves, store.count_of(PageKind::FlatLeaf));
        assert_eq!(counts.branches, store.count_of(PageKind::FlatBranch));
        // The pages are about as full as asked. A leaf ends where the
        // next key would cost its keys the prefix they share, so a leaf
        // at the end of a namespace is less full.
        let levels = match store.get(root).unwrap().1[0] == PageKind::FlatBranch.code() {
            true => u64::from(
                FlatBranch::from_opened(store.page(root).unwrap())
                    .unwrap()
                    .level(),
            ),
            false => 0,
        };
        let pages = counts.leaves + counts.branches;
        let room = flat::LEAF_ROOM as u64 * u64::from(fill) / 100;
        if pages > 10 {
            assert!(
                counts.bytes * 10 > pages * room * 8,
                "seed {seed}: {} bytes in {pages} pages",
                counts.bytes
            );
        }
        assert!(counts.bytes <= pages * room);
        match seed {
            1 => assert_eq!(levels, 0),
            2 => assert_eq!(levels, 1),
            _ => assert_eq!(levels, 2, "seed {seed}"),
        }
    }
}

#[test]
fn the_keys_of_a_page_share_its_prefix() {
    let rows = rows(11, 6, 1_500, 20, 30);
    let (store, root, _) = build(&rows, 90);
    read(&store, root.unwrap());
    let mut shared = 0;
    for page in store.numbers() {
        let image = store.page(page).unwrap();
        if image[0] != PageKind::FlatLeaf.code() {
            continue;
        }
        let leaf = FlatLeaf::from_opened(image).unwrap();
        let keys: Vec<Vec<u8>> = (leaf.entries())
            .map(|entry| [leaf.prefix(), entry.unwrap().suffix].concat())
            .collect();
        let common = flat::common_prefix_len(&keys[0], &keys[keys.len() - 1]);
        assert_eq!(
            leaf.prefix().len(),
            common,
            "the longest that the keys share"
        );
        shared += usize::from(common >= flat::NAME_HEAD);
    }
    // Most leaves hold records of one namespace, whose 38 bytes they
    // hold once.
    assert!(shared > 10, "{shared} leaves of one namespace");
}

#[test]
fn a_value_that_is_longer_than_a_leafs_entry_lies_in_pages_of_its_own() {
    let mut rng = Rng::new(21);
    let key = |last: u8| [&[2u8][..], &[7; 37], &[last]].concat();
    let whole = flat::MAX_ENTRY - 2 - 39;
    let listed = long::INDEX_ENTRIES;
    let lens = [
        whole,
        whole + 1,
        70_000,
        2 * long::LONG_ROOM,
        (listed + 3) * long::LONG_ROOM + 9,
        0,
    ];
    let rows: Rows = (lens.iter().enumerate())
        .map(|(at, &len)| (key(at as u8), rng.bytes(len)))
        .collect();
    let (store, root, counts) = build(&rows, 90);
    assert_eq!(read(&store, root.unwrap()), rows);
    assert_eq!(counts.long.long_values, 4);
    assert_eq!(counts.long.index_pages, 2);
    // 70,000 bytes are 17 pages and a tail of 555 bytes, as in the
    // format's example.
    let expected = 1 + 17 + 2 + (listed as u64 + 3);
    assert_eq!(counts.long.long_pages, expected);
    assert_eq!(store.count_of(PageKind::Long), expected);
}

#[test]
fn rows_out_of_their_order_are_refused_and_end_the_builder() {
    for second in [&b"\x02a"[..], b"\x02b"] {
        let mut store = MemStore::new();
        let mut bulk = FlatBulk::new(90);
        bulk.push(&mut store, b"\x02b", b"1").unwrap();
        let error = bulk.push(&mut store, second, b"2").unwrap_err();
        assert!(matches!(error, MakeError::RowOrder));
        assert_eq!(
            error.to_string(),
            "the rows were not given in the order of their keys"
        );
        assert!(matches!(
            bulk.push(&mut store, b"\x02c", b"3"),
            Err(MakeError::Stopped)
        ));
        assert!(matches!(bulk.finish(&mut store), Err(MakeError::Stopped)));
    }
}

#[test]
fn a_key_that_is_longer_than_a_branch_can_divide_is_refused() {
    let mut store = MemStore::new();
    let mut bulk = FlatBulk::new(90);
    let longest = vec![3u8; flat::MAX_KEY];
    bulk.push(&mut store, &longest, b"fits").unwrap();
    let too_long = vec![4u8; flat::MAX_KEY + 1];
    bulk.push(&mut store, &too_long, b"").unwrap();
    // The leaf that would hold it is refused when it is made.
    let error = bulk.finish(&mut store).unwrap_err();
    assert!(matches!(error, MakeError::Format(_)), "{error}");
}

#[test]
fn the_longest_keys_divide_branches_of_two_separators() {
    // Pairs of keys of the greatest length that differ in their last
    // byte, each pair with a first byte of its own: a leaf holds one row,
    // and every second separator is as long as a key.
    let mut rng = Rng::new(5);
    let rows: Rows = (0..40u8)
        .map(|at| {
            let key = [&vec![at / 2; flat::MAX_KEY - 1][..], &[at % 2]].concat();
            (key, rng.bytes(2_000))
        })
        .collect();
    let (store, root, counts) = build(&rows, 100);
    assert_eq!(read(&store, root.unwrap()), rows);
    assert_eq!(counts.leaves, 40);
    assert!(counts.branches > 3, "{} branches", counts.branches);
    let top = FlatBranch::from_opened(store.page(root.unwrap()).unwrap()).unwrap();
    assert!(top.level() >= 2, "a root at level {}", top.level());
}

/// A store that refuses its `after`-th call.
struct Refusing {
    store: MemStore,
    after: usize,
}

impl Refusing {
    fn call(&mut self) -> Result<(), StoreError> {
        match self.after.checked_sub(1) {
            Some(left) => {
                self.after = left;
                Ok(())
            }
            None => Err(StoreError::NoPlace),
        }
    }
}

impl Places for Refusing {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        self.call()?;
        self.store.number()
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        self.call()?;
        self.store.place()
    }
}

impl Load for Refusing {
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), StoreError> {
        self.call()?;
        self.store.write(page, place, image)
    }
}

#[test]
fn a_refusal_of_the_store_at_any_call_ends_the_builder() {
    let mut rows = rows(31, 60, 40, 30, 200);
    rows.push((vec![250; 20], Rng::new(1).bytes(9_000)));
    let give = |store: &mut Refusing| -> Result<Option<PageNumber>, MakeError> {
        let mut bulk = FlatBulk::new(90);
        for (key, value) in &rows {
            if let Err(error) = bulk.push(store, key, value) {
                assert!(matches!(
                    bulk.push(store, key, value),
                    Err(MakeError::Stopped)
                ));
                return Err(error);
            }
        }
        Ok(bulk.finish(store)?.0)
    };
    let mut counting = Refusing {
        store: MemStore::new(),
        after: usize::MAX,
    };
    let root = give(&mut counting).unwrap().unwrap();
    assert_eq!(read(&counting.store, root), rows);
    let calls = usize::MAX - counting.after;
    assert_eq!(calls, 3 * counting.store.len());
    for after in 0..calls {
        let mut store = Refusing {
            store: MemStore::new(),
            after,
        };
        let error = give(&mut store).unwrap_err();
        assert!(
            matches!(error, MakeError::Store(StoreError::NoPlace)),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .starts_with("the page store: no place is left"),
            "{error}"
        );
    }
}

/// Gives `number` up and writes the image that `made` makes for its new
/// place under it.
fn put_again(store: &mut MemStore, number: PageNumber, made: impl FnOnce(Place) -> Image) {
    store.give_up(number).unwrap();
    let (again, place) = (store.number().unwrap(), store.place().unwrap());
    assert_eq!(again, number);
    store.write(number, place, &made(place)).unwrap();
}

/// Makes the page `number` of `store` again as the leaf `image`.
fn leaf_under(store: &mut MemStore, number: PageNumber, image: &Image) {
    let leaf = FlatLeaf::from_opened(image).unwrap();
    let mut builder = FlatLeafBuilder::new(number, leaf.prefix()).unwrap();
    for entry in leaf.entries() {
        let entry = entry.unwrap();
        builder.push_suffix(entry.suffix, &entry.value).unwrap();
    }
    put_again(store, number, |place| builder.finish(place).unwrap());
}

/// Makes the page `number` of `store` again as the branch `image`.
fn branch_under(store: &mut MemStore, number: PageNumber, image: &Image) {
    let branch = FlatBranch::from_opened(image).unwrap();
    let first = branch.child(0).unwrap().unwrap();
    let mut builder =
        FlatBranchBuilder::new(number, branch.level(), branch.prefix(), first).unwrap();
    for position in 0..branch.count() {
        let (suffix, child) = branch.separator(position).unwrap().unwrap();
        let separator = [branch.prefix(), suffix].concat();
        builder.push(&separator, child).unwrap();
    }
    put_again(store, number, |place| builder.finish(place).unwrap());
}

#[test]
fn a_walk_refuses_a_tree_whose_pages_are_not_in_their_order_or_at_their_level() {
    let rows = rows(41, 2_000, 90, 40, 60);
    let (store, root, _) = build(&rows, 90);
    let root = root.unwrap();
    let image = |number: PageNumber| *store.page(number).unwrap();
    let top_image = image(root);
    let top = FlatBranch::from_opened(&top_image).unwrap();
    assert_eq!(top.level(), 2, "a tree of three levels");
    let (b0, b1) = (
        top.child(0).unwrap().unwrap(),
        top.child(1).unwrap().unwrap(),
    );
    let (b0_image, b1_image) = (image(b0), image(b1));
    let lower = FlatBranch::from_opened(&b0_image).unwrap();
    assert_eq!(lower.level(), 1);
    let (l0, l1) = (
        lower.child(0).unwrap().unwrap(),
        lower.child(1).unwrap().unwrap(),
    );
    let (l0_image, l1_image) = (image(l0), image(l1));
    let refused = |store: &MemStore| Walk::new(store).flat(root, &mut |_, _| {}).unwrap_err();

    // Two leaves of one branch, each under the other's keys.
    let mut swapped = store.clone();
    leaf_under(&mut swapped, l0, &l1_image);
    leaf_under(&mut swapped, l1, &l0_image);
    let error = refused(&swapped);
    assert!(
        matches!(error, CheckError::FlatOrder(page) if page == l0),
        "{error}"
    );
    assert!(error.to_string().contains("out of order"));

    // Two branches of the root, each under the other's keys.
    let mut swapped = store.clone();
    branch_under(&mut swapped, b0, &b1_image);
    branch_under(&mut swapped, b1, &b0_image);
    let error = refused(&swapped);
    assert!(
        matches!(error, CheckError::FlatOrder(page) if page == b0),
        "{error}"
    );

    // A leaf where the root names a branch.
    let mut shallow = store.clone();
    leaf_under(&mut shallow, b0, &l0_image);
    let error = refused(&shallow);
    assert!(
        matches!(error, CheckError::FlatLevel(page) if page == b0),
        "{error}"
    );
    assert!(error
        .to_string()
        .contains("is not one level under its branch"));

    // A branch where a branch above the leaves names a leaf.
    let mut deep = store.clone();
    branch_under(&mut deep, l0, &b1_image);
    let error = refused(&deep);
    assert!(
        matches!(error, CheckError::FlatLevel(page) if page == l0),
        "{error}"
    );

    // A page that a walk comes to a second time.
    let mut walk = Walk::new(&store);
    walk.flat(l0, &mut |_, _| {}).unwrap();
    let error = walk.flat(l0, &mut |_, _| {}).unwrap_err();
    assert!(
        matches!(error, CheckError::Twice(page) if page == l0),
        "{error}"
    );
    assert_eq!(error.to_string(), format!("page {l0} is reached twice"));
}
