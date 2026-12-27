//! Values outside their records: a Merk's own pages and their chain,
//! shared pages, and values that are longer than a page.

use lignin_format::v2::{
    long::{self, LongIndexPage, LongPage},
    spine::Value,
    value::{self, EntryValue, ValuePage},
    Identity, NodePlace, PageKind, PageNumber, SpinePage,
};

use lignin_store::v2::Pages;

use super::{
    bulk::build,
    model::{entry_len, hold, keys, tree, walk, Ids, Rng, Shape, TestMerk, Under},
};
use crate::maker::{
    check::{CheckError, Walk},
    mem::MemStore,
    values::{long_plan, write_long, Body, ValueCounts},
    BulkParams,
};

/// A Merk whose `count` values have the lengths `len` gives.
fn merk(
    seed: u64,
    count: usize,
    key_len: usize,
    mut len: impl FnMut(&mut Rng) -> usize,
) -> TestMerk {
    let mut rng = Rng::new(seed);
    let mut ids = Ids::default();
    let keys = keys(&mut rng, count, key_len);
    let root = tree(&mut rng, &mut ids, &keys, Shape::Leaning, &mut |rng, _| {
        let len = len(rng);
        rng.bytes(len)
    });
    TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root,
    }
}

/// The value pages of a Merk's own in `store`, from the one that no page
/// names as its next, along the chain.
fn chain(store: &MemStore) -> Vec<PageNumber> {
    let own: Vec<PageNumber> = (store.numbers())
        .filter(|&page| store.get(page).unwrap().1[0] == PageKind::ValueOwn.code())
        .collect();
    let page = |number| ValuePage::from_opened(store.page(number).unwrap()).unwrap();
    let named: Vec<PageNumber> = own
        .iter()
        .filter_map(|&number| page(number).next())
        .collect();
    let mut heads = own.iter().copied().filter(|number| !named.contains(number));
    let mut at = heads.next();
    assert_eq!(heads.next(), None, "one chain");
    let mut chain = Vec::new();
    while let Some(number) = at {
        chain.push(number);
        at = page(number).next();
    }
    assert_eq!(chain.len(), own.len());
    chain
}

#[test]
fn a_merk_with_half_a_page_of_values_has_pages_of_its_own_in_a_chain() {
    let merk = merk(3, 500, 20, |rng| 300 + rng.below(300) as usize);
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    assert!(
        placed.own_value_pages,
        "every value lies in the Merk's own pages"
    );
    let (all, walk) = walk(&store, placed.root.unwrap(), true);
    assert_eq!(hold(&all, &merk, None, false), merk.count());
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(report.values.shared_pages, 0);
    assert_eq!(report.values.own_pages, store.count_of(PageKind::ValueOwn));
    // The pages follow each other in the order of the keys, each names
    // the one before it, and each but the last is full: the next entry
    // did not fit.
    let chain = chain(&store);
    assert_eq!(chain.len() as u64, report.values.own_pages);
    let nodes = merk.nodes();
    let (mut at, mut bytes) = (0, 0);
    for (position, &number) in chain.iter().enumerate() {
        let page = ValuePage::from_opened(store.page(number).unwrap()).unwrap();
        assert!(page.is_own());
        match position {
            0 => assert_eq!(page.before(), None),
            _ => {
                assert_eq!(page.before(), Some(chain[position - 1]));
                let before =
                    ValuePage::from_opened(store.page(chain[position - 1]).unwrap()).unwrap();
                assert!(before.is_before(number));
            }
        }
        let mut used = 0;
        for entry in page.entries() {
            let entry = entry.unwrap();
            assert_eq!(entry.key, nodes[at].key);
            assert_eq!(all[&nodes[at].identity].value_page, Some(number));
            used += entry_len(nodes[at]);
            at += 1;
        }
        bytes += used;
        if let Some(next) = nodes.get(at) {
            assert!(
                used + entry_len(next) > value::OWN_ROOM,
                "page {position} has room for the next"
            );
        }
    }
    assert_eq!(at, nodes.len());
    assert_eq!(bytes as u64, report.values.own_bytes);
}

#[test]
fn half_a_page_of_values_is_where_a_merk_gets_pages_of_its_own() {
    // Three values of 660 bytes under keys of 8 are 2,034 bytes of
    // entries; half a page is 2,039.
    for (extra, own) in [(0, false), (4, false), (5, true), (400, true)] {
        let mut lens = [660, 660, 660 + extra].into_iter();
        let merk = merk(5, 3, 8, |_| lens.next().unwrap());
        let bytes: usize = merk.nodes().iter().map(|node| entry_len(node)).sum();
        assert_eq!(bytes, 2_034 + extra);
        assert_eq!(bytes >= value::OWN_ROOM / 2, own);
        let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
        assert_eq!(placed.own_value_pages, own, "{bytes} bytes of entries");
        assert_eq!(report.values.own_pages, u64::from(own));
        assert_eq!(report.values.shared_pages, u64::from(!own));
        let (all, _) = walk(&store, placed.root.unwrap(), own);
        assert_eq!(hold(&all, &merk, None, false), 3);
    }
}

#[test]
fn the_flag_is_set_only_where_every_value_lies_in_the_merks_own_pages() {
    // One value in its record among many in pages of the Merk's own.
    let mut short = Some(100);
    let merk = merk(7, 60, 12, |_| short.take().unwrap_or(500));
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    assert!(!placed.own_value_pages);
    assert!(report.values.own_pages > 5);
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    assert_eq!(hold(&all, &merk, None, false), 60);
    // A Merk with no value outside its record has no value page.
    let merk = self::merk(8, 60, 12, |_| 100);
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    assert!(!placed.own_value_pages);
    assert_eq!(report.values, ValueCounts::default());
    assert_eq!(store.len() as u64, report.spine_pages);
}

/// The records of a Merk whose keys lie from `lower` to `upper`, read as a
/// reader of the store reads a range: down from the root by the keys of
/// the records, each value from its record or from the value page that
/// the record names.
fn range(
    store: &MemStore,
    at: NodePlace,
    (lower, upper): (&[u8], &[u8]),
    out: &mut Vec<(Vec<u8>, Vec<u8>)>,
) {
    let spine = SpinePage::from_opened(store.page(at.page()).unwrap()).unwrap();
    let node = spine.node(at.slot()).unwrap().expect("a record");
    if let (Some(link), true) = (&node.left, lower < node.key) {
        range(store, link.child, (lower, upper), out);
    }
    if lower <= node.key && node.key <= upper {
        let value = match node.value {
            Value::Inline(bytes) => bytes.to_vec(),
            Value::Outside { page, .. } => {
                let page = ValuePage::from_opened(store.page(page).unwrap()).unwrap();
                let (_, entry) = page.find(node.identity).unwrap().expect("its entry");
                match entry.value {
                    EntryValue::Whole(bytes) => bytes.to_vec(),
                    EntryValue::Long { .. } => panic!("no value here is longer than a page"),
                }
            }
        };
        out.push((node.key.to_vec(), value));
    }
    if let (Some(link), true) = (&node.right, node.key < upper) {
        range(store, link.child, (lower, upper), out);
    }
}

#[test]
fn one_short_value_in_a_large_merk_is_read_by_a_range_of_its_records() {
    // Three thousand values of 300 to 500 bytes, which lie in pages of
    // the Merk's own, and one of 40 bytes, which stays in its record.
    let mut given = 0;
    let merk = merk(11, 3_000, 16, |rng| {
        given += 1;
        match given {
            1_717 => 40,
            _ => 300 + rng.below(200) as usize,
        }
    });
    let nodes = merk.nodes();
    let short: Vec<usize> = (0..nodes.len())
        .filter(|&at| nodes[at].value.len() == 40)
        .collect();
    assert_eq!(short.len(), 1);
    let short = short[0];
    assert!(short > 50 && short + 50 < nodes.len(), "at {short}");

    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    // The Merk has pages of its own, and the flag is clear: one value is
    // not in them.
    assert!(!placed.own_value_pages);
    assert!(report.values.own_pages > 250);
    assert_eq!(report.values.shared_pages, 0);
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    assert_eq!(hold(&all, &merk, None, false), 3_000);
    assert_eq!(all[&nodes[short].identity].value_page, None);

    // A range of a hundred and one keys with the short value in its
    // middle, read by the records: every value, each in its place.
    let asked = &nodes[short - 50..=short + 50];
    let bounds = (&asked[0].key[..], &asked[100].key[..]);
    let mut read = Vec::new();
    range(&store, placed.root.unwrap(), bounds, &mut read);
    assert_eq!(read.len(), 101);
    for (read, node) in read.iter().zip(asked) {
        assert_eq!((&read.0, &read.1), (&node.key, &node.value));
    }
    assert_eq!(read[50].1.len(), 40);

    // The chain of the Merk's own pages has every value but that one, in
    // the order of the keys. A range that is read from the chain alone
    // is one value short, and that is what the clear flag says.
    let mut chained = Vec::new();
    for number in chain(&store) {
        let page = ValuePage::from_opened(store.page(number).unwrap()).unwrap();
        for entry in page.entries() {
            chained.push(entry.unwrap().key.to_vec());
        }
    }
    let outside: Vec<Vec<u8>> = (nodes.iter())
        .filter(|node| node.value.len() != 40)
        .map(|node| node.key.clone())
        .collect();
    assert_eq!(chained, outside);
    let of_the_range = (chained.iter())
        .filter(|key| bounds.0 <= &key[..] && &key[..] <= bounds.1)
        .count();
    assert_eq!(of_the_range, 100);

    // A walk that is told that the flag is set refuses at that record.
    let error = Walk::new(&store)
        .merk(placed.root.unwrap(), true, &mut |_| {})
        .expect_err("a value that is in no page of the Merk's own");
    let place = all[&nodes[short].identity].place;
    assert!(
        matches!(error, CheckError::NotOwn(at) if at == place),
        "{error}"
    );
}

#[test]
fn small_merks_whose_roots_are_neighbours_share_a_value_page() {
    // A Merk of 400 nodes, each of which hosts a Merk of one to three
    // nodes with values of 150 to 400 bytes.
    let mut rng = Rng::new(9);
    let mut ids = Ids::default();
    let host_keys = keys(&mut rng, 400, 10);
    let mut root = tree(
        &mut rng,
        &mut ids,
        &host_keys,
        Shape::Even,
        &mut |rng, _| rng.bytes(8),
    )
    .unwrap();
    fn each(node: &mut super::model::TestNode, with: &mut dyn FnMut(&mut super::model::TestNode)) {
        with(node);
        for child in [&mut node.left, &mut node.right].into_iter().flatten() {
            each(child, with);
        }
    }
    let mut small = Vec::new();
    each(&mut root, &mut |node| {
        let count = 1 + rng.below(3) as usize;
        let below_keys = keys(&mut rng, count, 6);
        let below = TestMerk {
            tree_type: 3,
            generation: ids.take(),
            unlinked: false,
            root: tree(
                &mut rng,
                &mut ids,
                &below_keys,
                Shape::Even,
                &mut |rng, _| {
                    let len = 150 + rng.below(250) as usize;
                    rng.bytes(len)
                },
            ),
        };
        small.push(
            below
                .nodes()
                .iter()
                .map(|node| node.identity)
                .collect::<Vec<_>>(),
        );
        node.under = Under::Merks(vec![below]);
    });
    let merk = TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root: Some(root),
    };
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    let (all, walk) = walk(&store, placed.root.unwrap(), false);
    assert_eq!(hold(&all, &merk, None, false), merk.count());
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    assert_eq!(report.values.own_pages, 0);
    // The values of one Merk are in one page.
    for merk in &small {
        let page = all[&merk[0]].value_page;
        assert!(merk.iter().all(|node| all[node].value_page == page));
    }
    // The pages are shared: far fewer than the Merks, and well filled.
    let pages = report.values.shared_pages;
    assert_eq!(pages, store.count_of(PageKind::ValueShared));
    assert!(
        pages * 4 < small.len() as u64,
        "{pages} pages for {} Merks",
        small.len()
    );
    let fill = report.values.shared_bytes as f64 / (pages as usize * value::SHARED_ROOM) as f64;
    assert!(fill > 0.85, "shared pages {fill} full");
    // A Merk shares with Merks whose roots lie near its own: the roots of
    // the Merks of one value page are in few spine pages.
    let mut spine_pages_of: std::collections::HashMap<PageNumber, Vec<PageNumber>> =
        Default::default();
    for merk in &small {
        let found = &all[&merk[0]];
        let root_page = all
            .values()
            .find(|other| other.host == found.host)
            .map(|_| ());
        assert!(root_page.is_some());
        spine_pages_of.entry(found.value_page.unwrap()).or_default();
    }
    for (identity, found) in &all {
        if let Some((_, 0)) = found.host
            && let Some(hosting) = &all[&found.host.unwrap().0].hosting
            && hosting[0].2 == Some(found.place)
            && let Some(first) = small.iter().find(|merk| all[&merk[0]].host == found.host)
        {
            let _ = identity;
            let page = all[&first[0]].value_page.unwrap();
            spine_pages_of
                .get_mut(&page)
                .unwrap()
                .push(found.place.page());
        }
    }
    for roots in spine_pages_of.values_mut() {
        roots.sort_unstable_by_key(|page| page.get());
        roots.dedup();
        assert!(
            (1..=3).contains(&roots.len()),
            "roots in {} spine pages share a value page",
            roots.len()
        );
    }
}

#[test]
fn a_value_longer_than_a_page_is_whole_pages_and_a_tail() {
    let key_len = 16;
    let whole = value::MAX_ENTRY - value::ENTRY_HEAD - key_len;
    let room = long::LONG_ROOM;
    // The longest value that lies whole, the first that does not, values
    // that end with a page, one whose tail does not fit its entry, and
    // one whose long pages are listed by index pages.
    let most_listed = (value::MAX_ENTRY - value::ENTRY_HEAD - key_len - 6) / 4;
    assert!(most_listed < long::INDEX_ENTRIES);
    let lens = [
        whole,
        whole + 1,
        room,
        room + 1,
        2 * room,
        3 * room + 4_000,
        10 * room - 1,
        (long::INDEX_ENTRIES + 5) * room + 77,
    ];
    let mut given = lens.into_iter();
    let merk = merk(17, lens.len(), key_len, |_| given.next().unwrap());
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    let (all, walk) = walk(&store, placed.root.unwrap(), true);
    assert_eq!(hold(&all, &merk, None, false), lens.len());
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    // What each length takes: long pages, and whether it has a tail.
    let expected = |len: usize| -> (u64, usize) {
        if len <= whole {
            return (0, 0);
        }
        let level = value::list_level(key_len, len as u32);
        let (tail, shape) = long_plan(
            key_len,
            len as u32,
            value::MAX_ENTRY - value::ENTRY_HEAD,
            level,
        );
        (u64::from(shape.pages), tail)
    };
    assert_eq!(expected(whole), (0, 0));
    assert_eq!(expected(whole + 1), (1, whole + 1 - room.min(whole + 1)));
    assert_eq!(expected(room), (1, 0));
    assert_eq!(expected(room + 1), (1, 1));
    assert_eq!(expected(2 * room), (2, 0));
    assert_eq!(expected(3 * room + 4_000), (3, 4_000));
    assert_eq!(
        expected(10 * room - 1),
        (10, 0),
        "a tail of a page less one byte fits no entry"
    );
    let long_pages: u64 = lens.iter().map(|&len| expected(len).0).sum();
    assert_eq!(report.values.long_pages, long_pages);
    assert_eq!(report.values.long_values, lens.len() as u64 - 1);
    assert_eq!(
        report.values.index_pages, 2,
        "two index pages list the pages of the longest"
    );
    assert_eq!(store.count_of(PageKind::Long), long_pages);
    assert_eq!(store.count_of(PageKind::LongIndex), 2);
    assert!(placed.own_value_pages);
}

#[test]
fn a_tail_that_does_not_fit_its_entry_goes_into_a_last_page() {
    // Under a key of 250 bytes an entry has room for a tail of under
    // 3,800 bytes beside one page number.
    let key_len = 250;
    let len = long::LONG_ROOM + 3_900;
    let level = value::list_level(key_len, len as u32);
    let (tail, shape) = long_plan(
        key_len,
        len as u32,
        value::MAX_ENTRY - value::ENTRY_HEAD,
        level,
    );
    assert_eq!((tail, shape.pages, shape.last), (0, 2, 3_900));
    let merk = merk(19, 1, key_len, |_| len);
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    assert_eq!(report.values.long_pages, 2);
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    assert_eq!(hold(&all, &merk, None, false), 1);
}

#[test]
fn index_pages_of_two_levels_list_what_one_level_cannot() {
    // No value that fits a test is long enough for index pages of level
    // 2, so its pages are written as for one that is.
    let mut store = MemStore::new();
    let mut rng = Rng::new(23);
    let value = rng.bytes(3 * long::LONG_ROOM + 50);
    let mut counts = ValueCounts::default();
    let body = write_long(&mut store, &value, 2, 50, &mut counts).unwrap();
    assert_eq!(
        (counts.long_values, counts.long_pages, counts.index_pages),
        (1, 3, 2)
    );
    let Body::Long {
        len,
        level,
        list,
        tail,
    } = body
    else {
        panic!("a long value");
    };
    assert_eq!(
        (len as usize, level, &*tail),
        (value.len(), 2, &value[value.len() - 50..])
    );
    assert_eq!(list.len(), 4);
    let top = PageNumber::decode(list[..4].try_into().unwrap()).unwrap();
    let top_page = LongIndexPage::from_opened(store.page(top).unwrap()).unwrap();
    assert_eq!((top_page.level(), top_page.pages().len()), (2, 1));
    let index = top_page.pages().get(0).unwrap().unwrap();
    let index_page = LongIndexPage::from_opened(store.page(index).unwrap()).unwrap();
    assert_eq!((index_page.level(), index_page.pages().len()), (1, 3));
    let mut bytes = Vec::new();
    for number in index_page.pages().iter() {
        bytes.extend_from_slice(
            LongPage::from_opened(store.page(number.unwrap()).unwrap())
                .unwrap()
                .bytes(),
        );
    }
    assert_eq!(bytes, value[..value.len() - 50]);
    assert_eq!(store.unwritten(), (0, 0));
    let _ = Identity::MIN;
}
