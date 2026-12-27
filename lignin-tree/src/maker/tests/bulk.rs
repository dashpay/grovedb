//! The bulk builder: what it lays out, and what it refuses.

use std::collections::{BTreeSet, HashMap, VecDeque};

use lignin_format::v2::{
    spine::{self, Heights},
    Generation, Image, NodePlace, PageKind, PageNumber, Place, SpinePage,
};

use lignin_store::v2::{Error as StoreError, Load, Pages, Places};

use super::model::{
    give, grove, hash_of, hold, identity, keys, kind_of, tree, walk, Ids, Rng, Shape, TestMerk,
    TestNode, Under,
};
use crate::maker::{
    check::top, mem::MemStore, Bulk, BulkParams, BulkReport, HostedIn, HostingIn, LinkIn,
    MakeError, MerkIn, NodeIn, Placed, ShapeError,
};

/// Builds `merk` into a new store and places its root.
pub fn build(merk: &TestMerk, params: BulkParams) -> (MemStore, Placed, BulkReport) {
    let mut store = MemStore::new();
    let mut bulk = Bulk::new(params);
    let built = give(&mut bulk, &mut store, merk).expect("a Merk that is given whole");
    let placed = bulk.place(&mut store, built).expect("a place for the root");
    let report = bulk.finish(&mut store).expect("nothing is left");
    assert_eq!(
        store.unwritten(),
        (0, 0),
        "every number and place that was taken is written"
    );
    (store, placed, report)
}

/// A Merk of `count` nodes with keys of `key_len` bytes and values of
/// `value_len`.
fn plain(seed: u64, count: usize, key_len: usize, value_len: usize, shape: Shape) -> TestMerk {
    let mut rng = Rng::new(seed);
    let mut ids = Ids::default();
    let keys = keys(&mut rng, count, key_len);
    let root = tree(&mut rng, &mut ids, &keys, shape, &mut |rng, _| {
        rng.bytes(value_len)
    });
    TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root,
    }
}

/// Holds the pages of `store` to the model and to the format, and says
/// how many pages a walk reached.
fn held_to(store: &MemStore, placed: Placed, merk: &TestMerk, pressed: bool) -> usize {
    let root = placed.root.expect("a root");
    let (all, walk) = walk(store, root, placed.own_value_pages);
    assert_eq!(hold(&all, merk, None, pressed), merk.count());
    assert_eq!(all.len(), merk.count(), "no record that was not given");
    assert_eq!(
        walk.lost(store.numbers()),
        Vec::new(),
        "no page that nothing names"
    );
    assert_eq!(walk.unnamed_values(), 0, "no value that no record names");
    walk.reached().len()
}

#[test]
fn a_small_merk_is_one_page_that_reads_back() {
    let merk = plain(1, 10, 8, 20, Shape::Even);
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    assert_eq!(store.len(), 1);
    assert_eq!(held_to(&store, placed, &merk, false), 1);
    assert_eq!(
        (report.nodes, report.spine_pages, report.stretches),
        (10, 1, 0)
    );
    assert!(!placed.own_value_pages);
    // The root is the first record of its page.
    assert_eq!(placed.root.map(|root| root.slot().index()), Some(0));
}

#[test]
fn a_merk_with_no_node_has_no_root_and_no_page() {
    let mut store = MemStore::new();
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let merk = bulk.begin();
    let built = bulk.end(&mut store, merk).unwrap();
    let placed = bulk.place(&mut store, built).unwrap();
    assert_eq!(
        placed,
        Placed {
            root: None,
            own_value_pages: false
        }
    );
    assert_eq!(bulk.finish(&mut store).unwrap(), BulkReport::default());
    assert!(store.is_empty());
}

#[test]
fn groves_of_every_shape_read_back_as_they_were_given() {
    for seed in 0..60 {
        let mut rng = Rng::new(seed);
        let mut ids = Ids::default();
        let merk = grove(&mut rng, &mut ids, 3, 400);
        let fill = [50, 75, 90, 100][(seed % 4) as usize];
        let (store, placed, report) = build(
            &merk,
            BulkParams {
                fill,
                ..BulkParams::DEFAULT
            },
        );
        if merk.root.is_none() {
            assert!(store.is_empty());
            continue;
        }
        let reached = held_to(&store, placed, &merk, false);
        assert_eq!(reached, store.len(), "seed {seed}");
        assert_eq!(report.nodes as usize, merk.count());
        assert_eq!(report.spine_pages, store.count_of(PageKind::Spine));
        assert_eq!(report.values.own_pages, store.count_of(PageKind::ValueOwn));
        assert_eq!(
            report.values.shared_pages,
            store.count_of(PageKind::ValueShared)
        );
        assert_eq!(report.values.long_pages, store.count_of(PageKind::Long));
        assert_eq!(report.stretches, 0);
        assert_eq!(
            placed.own_value_pages,
            merk.own_value_pages().1,
            "seed {seed}"
        );
    }
}

#[test]
fn the_same_nodes_give_the_same_pages() {
    for seed in [3, 17, 40] {
        let mut ids = Ids::default();
        let merk = grove(&mut Rng::new(seed), &mut ids, 3, 600);
        let params = BulkParams {
            fill: 90,
            budget: 1 << 16,
        };
        let (first, at, report) = build(&merk, params);
        let (second, again, same) = build(&merk, params);
        assert_eq!((at, report), (again, same));
        assert_eq!(first.writes(), second.writes());
        for page in first.numbers() {
            assert_eq!(first.get(page), second.get(page));
        }
    }
}

/// The nodes of `merk` from the top, level by level: a node, then its
/// children, then the roots it hosts.
fn from_the_top(merk: &TestMerk) -> Vec<u64> {
    let mut order = Vec::new();
    let mut waiting: VecDeque<&TestNode> = merk.root.as_deref().into_iter().collect();
    while let Some(node) = waiting.pop_front() {
        order.push(node.identity);
        waiting.extend(node.left.as_deref());
        waiting.extend(node.right.as_deref());
        if let Under::Merks(merks) = &node.under {
            waiting.extend(merks.iter().filter_map(|merk| merk.root.as_deref()));
        }
    }
    order
}

#[test]
fn a_page_holds_the_top_of_a_tree_level_by_level_as_far_as_it_has_room() {
    // Records of one length: 9 bytes, a key of 16, the value hash, a value
    // of 30 and two links at most.
    let merk = plain(7, 3_000, 16, 30, Shape::Even);
    let (store, placed, report) = build(
        &merk,
        BulkParams {
            fill: 100,
            ..BulkParams::DEFAULT
        },
    );
    let root = placed.root.unwrap();
    let (all, _) = walk(&store, root, false);
    held_to(&store, placed, &merk, false);
    // The root's page holds the first nodes from the top, and no other.
    let order = from_the_top(&merk);
    let in_root_page = all
        .values()
        .filter(|found| found.place.page() == root.page())
        .count();
    assert!(
        in_root_page >= 20,
        "{in_root_page} records in the root's page"
    );
    for (position, identity) in order.iter().enumerate() {
        let is_there = all[identity].place.page() == root.page();
        assert_eq!(
            is_there,
            position < in_root_page,
            "node {position} from the top"
        );
    }
    // No page has a free slot.
    let mut by_page: HashMap<PageNumber, Vec<usize>> = HashMap::new();
    for found in all.values() {
        by_page
            .entry(found.place.page())
            .or_default()
            .push(found.place.slot().index());
    }
    for slots in by_page.values_mut() {
        slots.sort_unstable();
        assert!(slots.iter().copied().eq(0..slots.len()));
    }
    // Every page but the last is full: no record of this length fits
    // behind its records.
    let record = 9 + 16 + 32 + 30 + 2 * 39 + 2;
    let pages = report.spine_pages as usize;
    assert!(report.spine_bytes as usize > (pages - 1) * (spine::ROOM - record));
    assert!(pages <= merk.count() * record / (spine::ROOM - record) + 1);
}

/// How many spine pages the path from the root to each node passes, as a
/// sum and as the longest.
fn paths(store: &MemStore, root: NodePlace) -> (u64, u64, u64) {
    fn down(
        store: &MemStore,
        at: NodePlace,
        pages: u64,
        from: PageNumber,
        out: &mut (u64, u64, u64),
    ) {
        let pages = pages + u64::from(at.page() != from);
        let image = store.page(at.page()).unwrap();
        let node = SpinePage::from_opened(image)
            .unwrap()
            .node(at.slot())
            .unwrap()
            .unwrap();
        out.0 += pages;
        out.1 += 1;
        out.2 = out.2.max(pages);
        for link in [node.left, node.right].into_iter().flatten() {
            down(store, link.child, pages, at.page(), out);
        }
    }
    let mut out = (0, 0, 0);
    down(store, root, 1, root.page(), &mut out);
    out
}

#[test]
fn a_path_passes_about_a_page_for_each_five_levels() {
    // 30,000 nodes in a tree of 15 levels, about 25 records a page: a
    // page holds four levels and most of a fifth.
    let merk = plain(11, 30_000, 16, 30, Shape::Even);
    let height = merk.root.as_ref().unwrap().height();
    assert_eq!(height, 15);
    let (store, placed, _) = build(&merk, BulkParams::DEFAULT);
    let (sum, nodes, longest) = paths(&store, placed.root.unwrap());
    assert_eq!(nodes, 30_000);
    // Where a page ends inside a small subtree at the bottom, the paths
    // through the rest of it pass one page more.
    let mean = sum as f64 / nodes as f64;
    assert!(longest <= 8, "a path of {longest} pages");
    assert!(
        (3.0..3.9).contains(&mean),
        "a path of {mean} pages in the mean"
    );
}

#[test]
fn a_small_merk_lies_in_the_page_of_its_host() {
    let mut rng = Rng::new(5);
    let mut ids = Ids::default();
    let host_keys = keys(&mut rng, 6, 8);
    let mut root = tree(
        &mut rng,
        &mut ids,
        &host_keys,
        Shape::Even,
        &mut |rng, _| rng.bytes(10),
    )
    .unwrap();
    let below_keys = keys(&mut rng, 5, 8);
    let below = TestMerk {
        tree_type: 2,
        generation: ids.take(),
        unlinked: true,
        root: tree(
            &mut rng,
            &mut ids,
            &below_keys,
            Shape::Even,
            &mut |rng, _| rng.bytes(10),
        ),
    };
    let below_root = below.root.as_ref().unwrap().identity;
    root.under = Under::Merks(vec![below]);
    let merk = TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root: Some(root),
    };
    let (store, placed, _) = build(&merk, BulkParams::DEFAULT);
    assert_eq!(store.len(), 1);
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    held_to(&store, placed, &merk, false);
    assert_eq!(all[&below_root].place.page(), placed.root.unwrap().page());
    assert_eq!(
        all[&below_root].host,
        Some((merk.root.as_ref().unwrap().identity, 0))
    );
}

#[test]
fn a_merk_that_was_placed_is_hosted_by_its_place() {
    let below = plain(21, 40, 8, 60, Shape::Leaning);
    let mut store = MemStore::new();
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let built = give(&mut bulk, &mut store, &below).unwrap();
    let at = bulk.place(&mut store, built).unwrap();
    // The host comes later, in a Merk of its own, and names the root by
    // its place.
    let host = bulk.begin();
    let hash = hash_of(9_000, 1);
    let hosted = [HostedIn {
        tree_type: 4,
        generation: Generation::new(77).unwrap(),
        unlinked: false,
        merk: MerkIn::At {
            root: at.root.unwrap(),
            own_value_pages: at.own_value_pages,
        },
    }];
    bulk.push(
        &mut store,
        host,
        &NodeIn {
            identity: identity(9_000),
            key: b"host",
            feature: &[0],
            value: b"tree",
            kind: kind_of(b"tree"),
            value_hash: &hash,
            value_hash_made: false,
            left: None,
            right: None,
            hosting: HostingIn::Merks(&hosted),
        },
    )
    .unwrap();
    let built = bulk.end(&mut store, host).unwrap();
    let top = bulk.place(&mut store, built).unwrap();
    bulk.finish(&mut store).unwrap();
    let (all, walk) = walk(&store, top.root.unwrap(), false);
    assert_eq!(all.len(), 41);
    assert_eq!(hold(&all, &below, Some((9_000, 0)), false), 40);
    assert_eq!(walk.lost(store.numbers()), Vec::new());
    let hosting = all[&9_000].hosting.as_ref().unwrap();
    assert_eq!(hosting[0], (4, 77, at.root, false, false));
}

#[test]
fn above_its_budget_the_builder_lays_out_what_waits_and_holds_little() {
    // A Merk of 60,000 nodes with records of one length, balanced: 21 MiB
    // of held records in one piece.
    let merk = plain(31, 60_000, 16, 30, Shape::Even);
    let (whole, at, all_held) = build(&merk, BulkParams::DEFAULT);
    assert_eq!(all_held.stretches, 0);
    let (whole_sum, nodes, whole_longest) = paths(&whole, at.root.unwrap());
    assert_eq!(nodes, 60_000);
    for budget in [8 << 20, 4 << 20, 2 << 20] {
        let (store, placed, report) = build(&merk, BulkParams { fill: 90, budget });
        assert!(
            all_held.held_peak > 2 * budget,
            "held {} bytes",
            all_held.held_peak
        );
        assert!(report.stretches >= 2, "{} stretches", report.stretches);
        // Its account, sampled after each node, stays within the
        // budget on this Merk.
        assert!(
            report.held_peak <= budget,
            "held {} bytes of {budget}",
            report.held_peak
        );
        assert_eq!(held_to(&store, placed, &merk, true), store.len());
        // A stretch can leave one page that is not full.
        let more = report.spine_pages.saturating_sub(all_held.spine_pages);
        assert!(
            more <= report.stretches + 1,
            "{more} pages more for {} stretches",
            report.stretches
        );
        // The top that stays held ends where the pages of a stretch
        // begin, and not where a page of one piece would: a way passes
        // up to a page more, and in the mean about half a page.
        let (sum, same, longest) = paths(&store, placed.root.unwrap());
        assert_eq!(same, nodes);
        let (mean, whole_mean) = (sum as f64 / nodes as f64, whole_sum as f64 / nodes as f64);
        assert!(
            mean < whole_mean + 0.6 && mean > whole_mean - 0.1,
            "budget {budget}: a way of {mean} pages for {whole_mean} in one piece, {} stretches",
            report.stretches
        );
        assert!(
            longest <= whole_longest + 1,
            "a way of {longest} pages for {whole_longest}"
        );
    }
}

#[test]
fn a_grove_of_many_merks_under_a_small_budget_reads_back() {
    let mut ids = Ids::default();
    let mut rng = Rng::new(31);
    let mut merk = grove(&mut rng, &mut ids, 2, 20_000);
    while merk.count() < 20_000 {
        merk = grove(&mut rng, &mut ids, 2, 20_000);
    }
    let (_, _, all_held) = build(&merk, BulkParams::DEFAULT);
    for budget in [256 << 10, 1 << 20] {
        let (store, placed, report) = build(&merk, BulkParams { fill: 90, budget });
        assert!(report.stretches > 3, "{} stretches", report.stretches);
        assert!(
            all_held.held_peak > 4 * budget,
            "held {} bytes",
            all_held.held_peak
        );
        assert!(
            report.held_peak <= budget + (budget >> 2),
            "held {} bytes of {budget}",
            report.held_peak
        );
        assert_eq!(held_to(&store, placed, &merk, true), store.len());
        let more = report.spine_pages.saturating_sub(all_held.spine_pages);
        assert!(
            more <= report.stretches + 2,
            "{more} pages more for {} stretches",
            report.stretches
        );
    }
}

#[test]
fn a_large_merk_under_a_small_budget_keeps_its_chains_and_its_fill() {
    let mut rng = Rng::new(8);
    let mut ids = Ids::default();
    let all_keys = keys(&mut rng, 5_000, 12);
    // A value in six is outside its record: far less than half a page of
    // them before the builder first lays out.
    let root = tree(
        &mut rng,
        &mut ids,
        &all_keys,
        Shape::Leaning,
        &mut |rng, _| match rng.one_in(6) {
            true => rng.bytes(140),
            false => rng.bytes(12),
        },
    );
    let merk = TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root,
    };
    let (store, placed, report) = build(
        &merk,
        BulkParams {
            fill: 90,
            budget: 256 << 10,
        },
    );
    assert!(report.stretches > 0);
    held_to(&store, placed, &merk, true);
    assert!(!placed.own_value_pages, "some values lie in their records");
    assert!(report.values.own_pages > 20);
    assert_eq!(report.values.shared_pages, 0);
    // Each time it lays out early, the last page it makes is as full as
    // what was left over.
    let fill = report.spine_bytes as f64 / (report.spine_pages as usize * spine::ROOM) as f64;
    assert!(fill > 0.80, "a fill of {fill}");
}

#[test]
fn the_top_of_the_spine_is_the_pages_from_the_root_level_by_level() {
    let merk = plain(13, 20_000, 16, 30, Shape::Even);
    let (store, placed, report) = build(&merk, BulkParams::DEFAULT);
    let root = placed.root.unwrap();
    let levels = top(&store, root, 3).unwrap();
    assert_eq!(levels[0], (root.page(), 1));
    let count = |level: u8| levels.iter().filter(|page| page.1 == level).count();
    assert_eq!(count(1), 1);
    // The root's page holds about 24 records, of which the lowest name
    // pages below; each of those names as many again.
    assert!(
        (8..40).contains(&count(2)),
        "{} pages in the second level",
        count(2)
    );
    assert!(
        count(3) > 4 * count(2),
        "{} pages in the third level",
        count(3)
    );
    let mut pages: Vec<PageNumber> = levels.iter().map(|page| page.0).collect();
    pages.sort_unstable_by_key(|page| page.get());
    pages.dedup();
    assert_eq!(pages.len(), levels.len(), "a page is named once");
    // Four levels reach nearly every page of this spine, and nine reach
    // all of them and name no more.
    assert!(top(&store, root, 4).unwrap().len() as u64 * 100 >= report.spine_pages * 98);
    assert_eq!(
        top(&store, root, 9).unwrap().len() as u64,
        report.spine_pages
    );
    assert_eq!(top(&store, root, 1).unwrap(), vec![(root.page(), 1)]);
    assert_eq!(top(&store, root, 0).unwrap(), Vec::new());
}

#[test]
fn a_merk_with_no_node_that_is_open_at_an_early_layout_has_no_flag() {
    let params = BulkParams {
        fill: 90,
        budget: 64 << 10,
    };
    let big = plain(31, 3_000, 16, 300, Shape::Even);
    // Placed: the Merk with no node is begun before the large one and
    // ended after it, so every early layout finds it open.
    let mut store = MemStore::new();
    let mut bulk = Bulk::new(params);
    let empty = bulk.begin();
    let built = give(&mut bulk, &mut store, &big).unwrap();
    let ended = bulk.end(&mut store, empty).unwrap();
    let placed = bulk.place(&mut store, ended).unwrap();
    assert_eq!((placed.root, placed.own_value_pages), (None, false));
    bulk.place(&mut store, built).unwrap();
    assert!(bulk.finish(&mut store).unwrap().stretches > 0);

    // Hosted: its host's record says nothing of value pages either.
    let mut store = MemStore::new();
    let mut bulk = Bulk::new(params);
    let host = bulk.begin();
    let empty = bulk.begin();
    let built = give(&mut bulk, &mut store, &big).unwrap();
    let ended = bulk.end(&mut store, empty).unwrap();
    let hash = [7; 32];
    let hosted = [HostedIn {
        tree_type: 1,
        generation: Generation::new(9).unwrap(),
        unlinked: false,
        merk: MerkIn::Built(ended),
    }];
    let node = NodeIn {
        hosting: HostingIn::Merks(&hosted),
        ..leaf(900_000, b"h", &hash)
    };
    bulk.push(&mut store, host, &node).unwrap();
    let host = bulk.end(&mut store, host).unwrap();
    let placed = bulk.place(&mut store, host).unwrap();
    bulk.place(&mut store, built).unwrap();
    assert!(bulk.finish(&mut store).unwrap().stretches > 0);
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    assert_eq!(
        all[&900_000].hosting,
        Some(vec![(1, 9, None, false, false)])
    );
}

/// Calls `with` for every node of the tree under `node`.
fn each_node(node: &mut TestNode, with: &mut dyn FnMut(&mut TestNode)) {
    with(node);
    for child in [&mut node.left, &mut node.right].into_iter().flatten() {
        each_node(child, with);
    }
}

#[test]
fn the_top_names_the_pages_of_the_roots_that_records_host() {
    // A Merk of 120 nodes, each of which hosts a Merk of 30: the root's
    // page holds few of the hosted roots.
    let mut rng = Rng::new(21);
    let mut ids = Ids::default();
    let host_keys = keys(&mut rng, 120, 8);
    let mut root = tree(
        &mut rng,
        &mut ids,
        &host_keys,
        Shape::Even,
        &mut |rng, _| rng.bytes(10),
    )
    .unwrap();
    each_node(&mut root, &mut |node| {
        let below_keys = keys(&mut rng, 30, 8);
        let below = tree(
            &mut rng,
            &mut ids,
            &below_keys,
            Shape::Even,
            &mut |rng, _| rng.bytes(10),
        );
        node.under = Under::Merks(vec![TestMerk {
            tree_type: 1,
            generation: ids.take(),
            unlinked: false,
            root: below,
        }]);
    });
    let merk = TestMerk {
        tree_type: 1,
        generation: ids.take(),
        unlinked: false,
        root: Some(root),
    };
    let (store, placed, _) = build(&merk, BulkParams::DEFAULT);
    let root = placed.root.unwrap();
    let (all, _) = walk(&store, root, false);
    // What the records of the root's page name in other pages: by their
    // links, and as the roots of the Merks they host.
    let (mut by_links, mut by_roots) = (BTreeSet::new(), BTreeSet::new());
    for found in all
        .values()
        .filter(|found| found.place.page() == root.page())
    {
        for link in found.links.iter().flatten() {
            by_links.insert(link.0.page());
        }
        for hosted in found.hosting.iter().flatten() {
            by_roots.extend(hosted.2.map(|place| place.page()));
        }
    }
    by_links.remove(&root.page());
    by_roots.remove(&root.page());
    assert!(
        by_roots.difference(&by_links).next().is_some(),
        "a page that the root's page names by a hosted root alone"
    );
    let second: BTreeSet<PageNumber> = top(&store, root, 2)
        .unwrap()
        .into_iter()
        .filter(|page| page.1 == 2)
        .map(|page| page.0)
        .collect();
    let named: BTreeSet<PageNumber> = by_links.union(&by_roots).copied().collect();
    assert_eq!(second, named);
}

fn leaf<'a>(raw: u64, key: &'a [u8], hash: &'a [u8; 32]) -> NodeIn<'a> {
    NodeIn {
        identity: identity(raw),
        key,
        feature: &[0],
        value: b"v",
        kind: [0, 0],
        value_hash: hash,
        value_hash_made: true,
        left: None,
        right: None,
        hosting: HostingIn::Nothing,
    }
}

fn link(hash: &[u8; 32], left: u8, right: u8) -> Option<LinkIn<'_>> {
    Some(LinkIn {
        key_len: 1,
        heights: Heights { left, right },
        hash,
        aggregate: &[0],
    })
}

#[test]
fn nodes_that_form_no_tree_are_refused_by_name() {
    let hash = [5; 32];
    type Case = fn(&mut Bulk, &mut MemStore, &[u8; 32]) -> MakeError;
    let cases: [(&str, Case); 7] = [
        ("a left child that is not there", |bulk, store, hash| {
            let merk = bulk.begin();
            let node = NodeIn {
                left: link(hash, 0, 0),
                ..leaf(1, b"a", hash)
            };
            bulk.push(store, merk, &node).unwrap_err()
        }),
        ("a subtree with no parent", |bulk, store, hash| {
            let merk = bulk.begin();
            bulk.push(store, merk, &leaf(1, b"a", hash)).unwrap();
            bulk.push(store, merk, &leaf(2, b"b", hash)).unwrap_err()
        }),
        ("a left child of other heights", |bulk, store, hash| {
            let merk = bulk.begin();
            bulk.push(store, merk, &leaf(1, b"a", hash)).unwrap();
            let node = NodeIn {
                left: link(hash, 1, 0),
                ..leaf(2, b"b", hash)
            };
            bulk.push(store, merk, &node).unwrap_err()
        }),
        ("no right child at the end", |bulk, store, hash| {
            let merk = bulk.begin();
            let node = NodeIn {
                right: link(hash, 0, 0),
                ..leaf(1, b"a", hash)
            };
            bulk.push(store, merk, &node).unwrap();
            bulk.end(store, merk).unwrap_err()
        }),
        ("a right child of other heights", |bulk, store, hash| {
            let merk = bulk.begin();
            let node = NodeIn {
                right: link(hash, 1, 1),
                ..leaf(1, b"a", hash)
            };
            bulk.push(store, merk, &node).unwrap();
            bulk.push(store, merk, &leaf(2, b"b", hash)).unwrap();
            bulk.end(store, merk).unwrap_err()
        }),
        ("a left child whose key is longer", |bulk, store, hash| {
            let merk = bulk.begin();
            bulk.push(store, merk, &leaf(1, b"ab", hash)).unwrap();
            let node = NodeIn {
                left: link(hash, 0, 0),
                ..leaf(2, b"b", hash)
            };
            bulk.push(store, merk, &node).unwrap_err()
        }),
        ("a right child whose key is shorter", |bulk, store, hash| {
            let merk = bulk.begin();
            let stated = LinkIn {
                key_len: 2,
                ..link(hash, 0, 0).unwrap()
            };
            let node = NodeIn {
                right: Some(stated),
                ..leaf(1, b"a", hash)
            };
            bulk.push(store, merk, &node).unwrap();
            bulk.push(store, merk, &leaf(2, b"b", hash)).unwrap_err()
        }),
    ];
    let expected = [
        ShapeError::NoLeft,
        ShapeError::NoParent,
        ShapeError::LeftHeights {
            stated: (1, 0),
            found: (0, 0),
        },
        ShapeError::NoRight { waiting: 1 },
        ShapeError::NoRight { waiting: 1 },
        ShapeError::LeftKey {
            stated: 1,
            found: 2,
        },
        ShapeError::RightKey {
            stated: 2,
            found: 1,
        },
    ];
    for ((name, case), expected) in cases.into_iter().zip(expected) {
        let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
        let error = case(&mut bulk, &mut store, &hash);
        assert!(
            matches!(&error, MakeError::Shape(shape) if *shape == expected),
            "{name}: {error}"
        );
        assert!(error.to_string().starts_with("no Merk: "), "{error}");
        // The builder takes nothing after it.
        let merk = bulk.begin();
        assert!(matches!(
            bulk.push(&mut store, merk, &leaf(9, b"z", &hash)),
            Err(MakeError::Stopped)
        ));
        assert!(matches!(
            bulk.end(&mut store, merk),
            Err(MakeError::Stopped)
        ));
        assert!(matches!(bulk.finish(&mut store), Err(MakeError::Stopped)));
    }
}

#[test]
fn nodes_out_of_the_order_of_their_keys_are_refused_by_name() {
    let hash = [5; 32];
    // A key that is below the one before it, and the same key again:
    // each where the heights alone would make a tree.
    for second in [&b"a"[..], b"m"] {
        let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
        let merk = bulk.begin();
        bulk.push(&mut store, merk, &leaf(1, b"m", &hash)).unwrap();
        let above = NodeIn {
            left: link(&hash, 0, 0),
            ..leaf(2, second, &hash)
        };
        let error = bulk.push(&mut store, merk, &above).unwrap_err();
        assert!(matches!(error, MakeError::KeyOrder), "{error}");
        assert_eq!(
            error.to_string(),
            "the nodes of a Merk were not given in the order of their keys"
        );
        assert!(matches!(
            bulk.end(&mut store, merk),
            Err(MakeError::Stopped)
        ));
    }
    // Each Merk has an order of its own: a Merk that is given inside
    // another begins below the key its host's Merk stands at.
    let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
    let outer = bulk.begin();
    bulk.push(&mut store, outer, &leaf(1, b"m", &hash)).unwrap();
    let inner = bulk.begin();
    bulk.push(&mut store, inner, &leaf(2, b"a", &hash)).unwrap();
    bulk.end(&mut store, inner).unwrap();
}

#[test]
fn a_merk_is_ended_hosted_and_placed_once() {
    let hash = [5; 32];
    // Ended twice.
    let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
    let merk = bulk.begin();
    let built = bulk.end(&mut store, merk).unwrap();
    assert!(matches!(
        bulk.end(&mut store, merk),
        Err(MakeError::NoSuchMerk)
    ));
    // Given a node after its end.
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let merk = bulk.begin();
    bulk.end(&mut store, merk).unwrap();
    assert!(matches!(
        bulk.push(&mut store, merk, &leaf(1, b"a", &hash)),
        Err(MakeError::NoSuchMerk)
    ));
    // Placed twice, and one of another builder.
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let merk = bulk.begin();
    let own = bulk.end(&mut store, merk).unwrap();
    bulk.place(&mut store, own).unwrap();
    assert!(matches!(
        bulk.place(&mut store, own),
        Err(MakeError::NoSuchMerk)
    ));
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let _ = (bulk.begin(), bulk.begin());
    assert!(matches!(
        bulk.place(&mut store, built),
        Err(MakeError::NoSuchMerk)
    ));
    // Hosted twice.
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let below = bulk.begin();
    bulk.push(&mut store, below, &leaf(1, b"a", &hash)).unwrap();
    let below = bulk.end(&mut store, below).unwrap();
    let hosted = [HostedIn {
        tree_type: 1,
        generation: Generation::new(3).unwrap(),
        unlinked: false,
        merk: MerkIn::Built(below),
    }];
    let host = bulk.begin();
    let node = NodeIn {
        hosting: HostingIn::Merks(&hosted),
        ..leaf(2, b"h", &hash)
    };
    bulk.push(&mut store, host, &node).unwrap();
    let again = NodeIn {
        identity: identity(3),
        key: b"i",
        left: link(&hash, 0, 0),
        ..node
    };
    let error = bulk.push(&mut store, host, &again).unwrap_err();
    assert!(matches!(error, MakeError::NoSuchMerk), "{error}");
    assert_eq!(error.to_string(), "no Merk that this builder holds");
}

#[test]
fn a_node_hosts_one_to_four_merks() {
    let hash = [5; 32];
    let one = HostedIn {
        tree_type: 1,
        generation: Generation::new(3).unwrap(),
        unlinked: false,
        merk: MerkIn::Empty,
    };
    for given in [0, 5] {
        let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
        let merk = bulk.begin();
        let hosted = vec![one; given];
        let node = NodeIn {
            hosting: HostingIn::Merks(&hosted),
            ..leaf(1, b"a", &hash)
        };
        let error = bulk.push(&mut store, merk, &node).unwrap_err();
        assert!(matches!(error, MakeError::TooManyHosted { given: count } if count == given));
        assert!(error.to_string().contains(&format!("hosts {given} Merks")));
    }
    // Four are held, each with its flags, and one that was entered under
    // an element that is no tree.
    let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
    let merk = bulk.begin();
    let hosted: Vec<HostedIn> = (0..4)
        .map(|position| HostedIn {
            tree_type: position,
            generation: Generation::new(10 + u64::from(position)).unwrap(),
            unlinked: position % 2 == 1,
            merk: MerkIn::Empty,
        })
        .collect();
    let node = NodeIn {
        hosting: HostingIn::Merks(&hosted),
        ..leaf(1, b"a", &hash)
    };
    bulk.push(&mut store, merk, &node).unwrap();
    let entered = NodeIn {
        hosting: HostingIn::Under,
        right: None,
        left: link(&hash, 0, 0),
        ..leaf(2, b"b", &hash)
    };
    bulk.push(&mut store, merk, &entered).unwrap();
    let built = bulk.end(&mut store, merk).unwrap();
    let placed = bulk.place(&mut store, built).unwrap();
    bulk.finish(&mut store).unwrap();
    let (all, _) = walk(&store, placed.root.unwrap(), false);
    let found = all[&1].hosting.as_ref().unwrap();
    assert_eq!(
        *found,
        vec![
            (0, 10, None, false, false),
            (1, 11, None, true, false),
            (2, 12, None, false, false),
            (3, 13, None, true, false)
        ]
    );
    assert_eq!(all[&2].hosting, Some(Vec::new()));
}

#[test]
fn a_builder_that_holds_a_merk_does_not_finish() {
    let hash = [5; 32];
    let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
    let _open = bulk.begin();
    let ended = bulk.begin();
    bulk.push(&mut store, ended, &leaf(1, b"a", &hash)).unwrap();
    bulk.end(&mut store, ended).unwrap();
    assert!(bulk.held() > 0);
    let error = bulk.finish(&mut store).unwrap_err();
    assert!(matches!(error, MakeError::Unfinished { open: 1, loose: 1 }));
    assert_eq!(
        error.to_string(),
        "the builder holds 1 Merks that were not ended and 1 that nothing took"
    );
}

#[test]
fn a_node_that_is_no_record_is_refused_by_the_formats_name() {
    let hash = [5; 32];
    let long = [7u8; 256];
    let cases: [(&str, NodeIn<'_>); 3] = [
        (
            "key",
            NodeIn {
                key: &long,
                ..leaf(1, b"", &hash)
            },
        ),
        (
            "feature",
            NodeIn {
                feature: &long,
                ..leaf(1, b"a", &hash)
            },
        ),
        (
            "aggregate",
            NodeIn {
                right: Some(LinkIn {
                    key_len: 1,
                    heights: Heights { left: 0, right: 0 },
                    hash: &hash,
                    aggregate: &long,
                }),
                ..leaf(1, b"a", &hash)
            },
        ),
    ];
    for (name, node) in cases {
        let (mut bulk, mut store) = (Bulk::new(BulkParams::DEFAULT), MemStore::new());
        let merk = bulk.begin();
        let error = bulk.push(&mut store, merk, &node).unwrap_err();
        assert!(matches!(error, MakeError::Format(_)), "{name}: {error}");
        assert!(
            error.to_string().starts_with("no page of the format: "),
            "{error}"
        );
    }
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
            None => Err(StoreError::Io {
                doing: "a call that the test fails",
                error: std::io::Error::other("the store was told to"),
            }),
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
    let mut ids = Ids::default();
    let merk = grove(&mut Rng::new(44), &mut ids, 1, 400);
    let params = BulkParams {
        fill: 90,
        budget: 64 << 10,
    };
    // How many calls a build makes of the store: three a page, its
    // number, its place and its write.
    let mut counting = Refusing {
        store: MemStore::new(),
        after: usize::MAX,
    };
    let mut bulk = Bulk::new(params);
    let built = give(&mut bulk, &mut counting, &merk).unwrap();
    bulk.place(&mut counting, built).unwrap();
    let report = bulk.finish(&mut counting).unwrap();
    assert!(report.stretches > 0);
    let calls = usize::MAX - counting.after;
    assert_eq!(calls, 3 * counting.store.len());
    assert!(calls > 30);
    let mut refused = 0;
    for after in 0..calls + 2 {
        let mut store = Refusing {
            store: MemStore::new(),
            after,
        };
        let mut bulk = Bulk::new(params);
        let result = give(&mut bulk, &mut store, &merk)
            .and_then(|built| bulk.place(&mut store, built))
            .and_then(|_| bulk.finish(&mut store));
        match result {
            Ok(_) => assert!(after >= calls, "{after} calls were enough"),
            Err(error) => {
                refused += 1;
                assert!(
                    matches!(error, MakeError::Store(StoreError::Io { .. })),
                    "{error}"
                );
                assert_eq!(
                    error.to_string(),
                    "the page store: a call that the test fails: the store was told to"
                );
            }
        }
    }
    assert_eq!(refused, calls);
}
