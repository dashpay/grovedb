//! The relayout: a pass beside the groups leaves what the pages hold,
//! puts the records into pages nine tenths full from the top, and
//! relies on nothing of what it was told.

use std::collections::{HashMap, HashSet};

use lignin_format::v2::{
    spine::{self, SpinePage},
    PageKind, PageNumber,
};
use lignin_store::v2::Pages;

use super::forest::{Bench, Way};
use crate::maker::{group::Group, lay_out_relaying, mem::MemStore, Made, MakeReport, Pass};

/// The bytes that the records of the spine page `page` take with their
/// slots, and how many they are.
fn used(store: &MemStore, page: PageNumber) -> (usize, usize) {
    let image = store.page(page).unwrap();
    let page = SpinePage::from_opened(image).unwrap();
    let (mut bytes, mut slots, mut records) = (0, 0, 0);
    for found in page.nodes() {
        let (slot, node) = found.unwrap();
        bytes += node.encoded_len(page.number()).unwrap();
        slots = slots.max(slot.index() + 1);
        records += 1;
    }
    (bytes + 2 * slots, records)
}

fn mean(ways: &[Way]) -> f64 {
    ways.iter().map(|way| f64::from(way.pages)).sum::<f64>() / ways.len() as f64
}

/// What a write-back names, to hold two of them to one another.
fn named(made: &Made) -> impl PartialEq + std::fmt::Debug {
    let back = made.back();
    let images: Vec<_> = (back.images())
        .map(|((page, place), image)| (page, place, image[..].to_vec()))
        .collect();
    let moved: Vec<_> = (back.moved_nodes().iter())
        .map(|moved| (moved.identity, moved.place))
        .collect();
    (
        images,
        moved,
        back.given_up().to_vec(),
        back.top_pages().to_vec(),
        back.flat_root(),
        made.roots().to_vec(),
        made.report(),
    )
}

#[test]
fn a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again() {
    let mut all = MakeReport::default();
    for seed in 0..5u64 {
        let mut bench = Bench::new(seed + 70, (40, 6));
        let mut pass = Pass::new();
        let mut relaid = 0;
        for group in 1..=70u64 {
            for _ in 0..1 + bench.rng.below(40) {
                bench.change();
            }
            let count = [0, 1, 1, 2, 3, 6][bench.rng.below(6) as usize];
            // The same pages, group, pass and count, with the same
            // numbers and places to take, give the same write-back,
            // byte for byte, and the same pass after it.
            let (twin, twin_pass) = {
                let mut store = bench.store.clone();
                let mut twin_pass = pass.clone();
                let covers = lignin_format::CommitVersion::new(bench.groups + 1).unwrap();
                let group = bench.forest.group(covers);
                let layout =
                    lay_out_relaying(&store, store.flat_root(), &group, &twin_pass, count).unwrap();
                let made = layout.write(&mut store).unwrap().name_top(&store).unwrap();
                twin_pass.taken(&made);
                (made, twin_pass)
            };
            // The pages that hold a record of an entry.
            let at_hand: HashSet<PageNumber> = {
                let covers = lignin_format::CommitVersion::new(bench.groups + 1).unwrap();
                let group = bench.forest.group(covers);
                (group.entries())
                    .filter_map(|entry| entry.at.map(|place| place.page()))
                    .collect()
            };
            let began = pass.begun();
            let made = bench.write_back(Some((&mut pass, count)));
            let what = format!("seed {seed}, group {group}, {count} pages");
            assert!(named(&made) == named(&twin), "{what}");
            assert_eq!(pass, twin_pass, "{what}");
            bench.holds(&made, &what);
            let report = made.report();
            // No more pages than the layout was given, and at most one
            // pass begins in it.
            assert!(report.relaid <= u64::from(count), "{what}: {report:?}");
            assert!(pass.begun() <= began + 1, "{what}");
            // The pages of the pass are spine pages that are there.
            assert!(pass.held() >= pass.waiting(), "{what}");
            let spine = bench.store.count_of(PageKind::Spine);
            assert!(pass.held() as u64 <= spine, "{what}");
            // No page is made for nothing but a subtree that moved from
            // under a record of it, other than for a record that the pass
            // took: the spine pages that are made are no more than the
            // pages that held a record of an entry, the subtrees shared,
            // the pages joined, the new pages, the pages made for a
            // value that went to another page alone, the pages that
            // lost a record to the pass, and the pages of the records
            // that name what the pass took.
            assert_eq!(report.parents_outside, 0, "{what}: {report:?}");
            let most = at_hand.len() as u64
                + report.shared
                + report.joined
                + report.new
                + report.spine_for_values
                + report.relay_moved
                + report.relay_parents;
            assert!(report.made <= most, "{what}: {report:?} over {most}");
            relaid += report.relaid;
            all.add(&report);
        }
        // The pass came to its end and another began.
        assert!(pass.begun() >= 2, "seed {seed}: {pass:?}");
        assert_eq!(pass.pages(), relaid);
    }
    assert!(
        all.relay_moved > 0 && all.relay_parents > 0 && all.relay_joined > 0,
        "{all:?}"
    );
}

/// A forest that many groups made, with no pass beside them.
fn grown(seed: u64) -> (Bench, Made) {
    let mut bench = Bench::new(seed, (250, 16));
    let mut last = None;
    for _ in 0..100 {
        for _ in 0..60 + bench.rng.below(60) {
            bench.change();
        }
        last = Some(bench.write_back(None));
    }
    (bench, last.unwrap())
}

fn longest(ways: &[Way]) -> u32 {
    ways.iter().map(|way| way.pages).max().unwrap()
}

#[test]
fn a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given() {
    // What the rules of the pages that lose records come to on each
    // forest: the pages that went whole into another, the records that
    // the pass moved, and the subtrees that stayed because the record
    // that names them was not at hand. Which records are at hand, and
    // how many pages stay open for those after them, is in these counts
    // and in nothing else that the tests see: a change of the layout
    // that is meant changes them, and they are counted anew.
    for (seed, counts) in [(5u64, (15, 2_569, 370)), (6, (14, 2_507, 367))] {
        let (mut bench, made) = grown(seed);
        let before = bench.holds(&made, "before the pass");
        let pages_before = bench.store.count_of(PageKind::Spine);
        assert!(pages_before > 60, "seed {seed}: {pages_before}");
        let room = spine::ROOM * 9 / 10;
        // A pass, four pages with each group and no change beside it,
        // until the next begins.
        let mut pass = Pass::new();
        let mut sum = MakeReport::default();
        let mut made = made;
        let mut seen: HashSet<PageNumber> = HashSet::new();
        let (mut full, mut over) = (0, 0);
        for group in 1.. {
            // What each spine page holds before the layout.
            let held: HashMap<PageNumber, (usize, usize)> = (bench.store.numbers())
                .filter(|&page| bench.store.page(page).unwrap()[0] == PageKind::Spine as u8)
                .map(|page| (page, used(&bench.store, page)))
                .collect();
            made = bench.write_back(Some((&mut pass, 4)));
            let report = made.report();
            sum.add(&report);
            let what = format!("seed {seed}, group {group}: {report:?}");
            assert!(group < 400, "{what}");
            // A page that was there and took records, a page that lost
            // records to the pass before it, is then no more than nine
            // tenths full; one that took a page under half by the rule
            // of every layout, no more than nineteen twentieths.
            for ((page, _), _) in made.back().images() {
                let Some(&(_, before)) = held.get(&page) else {
                    continue;
                };
                if bench.store.page(page).unwrap()[0] != PageKind::Spine as u8 {
                    continue;
                }
                let (bytes, records) = used(&bench.store, page);
                let most = match report.joined {
                    0 => room,
                    _ => spine::ROOM * 19 / 20,
                };
                assert!(records <= before || bytes <= most, "{what}: {bytes}");
            }
            // Only the records that name what the pass took are
            // written for it in pages of their own.
            assert!(report.relay_parents <= report.relay_moved, "{what}");
            assert!(report.relaid <= 4, "{what}");
            if pass.begun() == 2 {
                break;
            }
            // Each page that the pass made is no more than nine tenths
            // full, and all but the last of a pass more than four fifths.
            // A page that lost records to the pass and is under half may
            // have gone into it after that, by the rule of every layout:
            // to nineteen twentieths.
            let mut new = 0;
            for ((page, _), _) in made.back().images() {
                if pass.holds(page) && seen.insert(page) {
                    let (bytes, records) = used(&bench.store, page);
                    let joined = report.joined > 0 && bytes <= spine::ROOM * 19 / 20;
                    assert!(
                        bytes <= room || records == 1 || joined,
                        "{what}: {bytes} of {room}"
                    );
                    over += u64::from(bytes > room);
                    full += u64::from(bytes * 5 > spine::ROOM * 4);
                    new += 1;
                }
            }
            assert_eq!(new, report.relaid, "{what}");
            // As many pages as the layout was given, while records wait.
            assert!(report.relaid == 4 || pass.waiting() == 0, "{what}");
        }
        assert!(
            full + 4 >= seen.len() as u64,
            "seed {seed}: {full} of {}",
            seen.len()
        );
        assert!(
            over <= sum.joined,
            "seed {seed}: {over} pages over, {sum:?}"
        );
        let after = bench.holds(&made, "after the pass");
        // The pages that lost records went into one another, and every
        // page that was there before the pass is given up. Each record
        // moved once into its page of the pass, and those of a page
        // that went into another once more with it.
        assert_eq!(
            (sum.relay_joined, sum.relay_moved, sum.held_back),
            counts,
            "seed {seed}: {sum:?}"
        );
        assert!(sum.given_up >= pages_before, "{sum:?}");
        assert!(sum.relay_moved > after.len() as u64, "{sum:?}");
        assert_eq!(sum.parents_outside, 0);
        // The pages are fewer and the ways shorter.
        let pages_after = bench.store.count_of(PageKind::Spine);
        // A record went into a page of the pass once: the pass made
        // about as many pages as there are after it, the first of the
        // next pass with them.
        assert!(pass.pages() <= pages_after + 4, "seed {seed}: {pass:?}");
        assert!(
            pages_after < pages_before,
            "seed {seed}: {pages_before} to {pages_after}"
        );
        let (was, is) = (mean(&before), mean(&after));
        assert!(is < was * 0.9, "seed {seed}: {was:.2} to {is:.2}");
        assert!(longest(&after) <= longest(&before), "seed {seed}");
    }
}

#[test]
fn a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once() {
    let (mut bench, made) = grown(9);
    let before = bench.holds(&made, "before the pass");
    let pages_before = bench.store.count_of(PageKind::Spine);
    let mut pass = Pass::new();
    // The whole pass in one layout: it begins, and ends when nothing
    // waits.
    let made = bench.write_back(Some((&mut pass, 100_000)));
    let after = bench.holds(&made, "one pass");
    let report = made.report();
    let pages = report.relaid;
    assert_eq!((pass.begun(), pass.waiting(), pass.pages()), (1, 0, pages));
    // The layout read every spine page once: the page of the root for
    // the group, and every other for the pass.
    assert_eq!(
        (report.read, report.relay_read),
        (pages_before, pages_before - 1)
    );
    // Every record of the root Merk and of the Merks that its nodes host
    // lies in a page of the pass, each moved once, and no other spine
    // page is left.
    assert!(after.iter().all(|way| pass.holds(way.page)));
    assert_eq!(report.relay_moved, after.len() as u64);
    assert_eq!(bench.store.count_of(PageKind::Spine), pages);
    assert_eq!((pass.held() as u64, report.given_up), (pages, pages_before));
    assert!(pages < pages_before, "{pages_before} to {pages}");
    // Level by level: the first page holds the top of the tree, as many
    // records as a page takes, and a page the records under the page
    // before it, so a way passes fewer pages than it did.
    let top = after.iter().filter(|way| way.pages == 1).count();
    assert!(top >= 12, "{top}");
    let (was, is) = (mean(&before), mean(&after));
    assert!(is < was * 0.8, "{was:.2} to {is:.2}");
    assert!(longest(&after) < longest(&before));
    // The next layout begins the next pass, once: every record goes
    // into a new page again, the same pages over, and nothing waits
    // after it.
    let made = bench.write_back(Some((&mut pass, 100_000)));
    let again = bench.holds(&made, "the pass after it");
    assert_eq!(
        (pass.begun(), pass.waiting(), pass.pages()),
        (2, 0, 2 * pages)
    );
    assert_eq!(made.report().relaid, pages);
    assert_eq!(made.report().relay_moved, after.len() as u64);
    assert!(again.iter().all(|way| pass.holds(way.page)));
    assert_eq!(mean(&again), mean(&after));
}

#[test]
fn a_page_under_which_nothing_waits_any_more_is_done_with() {
    let (mut bench, made) = grown(7);
    bench.holds(&made, "before the pass");
    // A pass, one page with each group and no change beside it, until
    // every record lies in a page of it.
    let mut pass = Pass::new();
    for group in 1.. {
        let made = bench.write_back(Some((&mut pass, 1)));
        let report = made.report();
        let what = format!("group {group}: {report:?}");
        assert!(group < 2_000, "{what}");
        assert_eq!((pass.begun(), report.relaid), (1, 1), "{what}");
        // The pass reads the page at the front of those that wait, the
        // pages of the records it takes, and the page of the one record
        // that did not fit: a page that is done with is not read again.
        assert!(report.relay_read <= report.relay_moved + 2, "{what}");
        let ways = bench.holds(&made, &what);
        if ways.iter().all(|way| pass.holds(way.page)) {
            break;
        }
        assert!(pass.waiting() > 0, "{what}");
    }
    // Nothing waits: every page that waited is done with.
    assert_eq!(pass.waiting(), 0);
    assert_eq!(pass.held() as u64, bench.store.count_of(PageKind::Spine));
}

#[test]
fn a_forest_with_no_node_begins_no_pass_and_one_node_makes_one_page() {
    let mut bench = Bench::new(3, (40, 6));
    let mut pass = Pass::new();
    let made = bench.write_back(Some((&mut pass, 3)));
    bench.holds(&made, "no node");
    assert_eq!((pass.begun(), pass.pages(), pass.held()), (0, 0, 0));
    assert_eq!(made.report().relaid, 0);
    // The first node: the pass begins with it, in a page of the pass,
    // and since nothing waits the next layout begins the next.
    while bench.forest.is_empty() {
        bench.change();
    }
    let made = bench.write_back(Some((&mut pass, 3)));
    let ways = bench.holds(&made, "one node");
    assert_eq!((pass.begun(), pass.pages(), pass.held()), (1, 1, 1));
    assert!(ways.iter().all(|way| pass.holds(way.page)));
    assert_eq!(bench.store.count_of(PageKind::Spine), 1);
    // A layout that is given no page of the pass makes none.
    let made = bench.write_back(Some((&mut pass, 0)));
    bench.holds(&made, "no page");
    assert_eq!(
        (pass.begun(), pass.pages(), made.report().relaid),
        (1, 1, 0)
    );
}

#[test]
fn a_pass_that_was_told_nothing_or_is_of_another_store_makes_pages_as_good() {
    // A pass over one store, some groups long.
    let (mut one, _) = grown(11);
    let mut pass = Pass::new();
    for _ in 0..6 {
        one.write_back(Some((&mut pass, 5)));
    }
    assert!(pass.waiting() > 2 && pass.held() > 20, "{pass:?}");
    // The same pass over other stores: one with few pages, so that the
    // pass names pages that are not there, and one with many, so that it
    // names pages that are no spine pages or hold other records.
    for (seed, groups) in [(21u64, 2), (22, 40), (23, 40)] {
        let mut other = Bench::new(seed, (250, 8));
        for _ in 0..groups {
            for _ in 0..40 + other.rng.below(40) {
                other.change();
            }
            other.write_back(None);
        }
        let mut pass = pass.clone();
        for round in 0..30 {
            for _ in 0..other.rng.below(30) {
                other.change();
            }
            let made = other.write_back(Some((&mut pass, 3)));
            other.holds(&made, &format!("another store, seed {seed}, round {round}"));
        }
    }
    // The pass over its own store again, told of nothing that was
    // written meanwhile: neither of what groups without it made, nor of
    // what layouts with it made.
    for round in 0..40 {
        for _ in 0..one.rng.below(60) {
            one.change();
        }
        let made = match round % 4 {
            0 => one.write_back(None),
            1 => {
                let mut stale = pass.clone();
                one.write_back(Some((&mut stale, 4)))
            }
            _ => one.write_back(Some((&mut pass, 4))),
        };
        one.holds(&made, &format!("told nothing, round {round}"));
    }
}

#[test]
fn a_layout_without_the_pass_tells_it_the_pages_that_are_given_up() {
    let (mut bench, _) = grown(13);
    let mut pass = Pass::new();
    for _ in 0..8 {
        bench.write_back(Some((&mut pass, 5)));
    }
    let held = pass.held();
    // Groups without the pass that take nodes away: pages of the pass
    // lose records and go into others, and the pass is told of each
    // that is given up.
    let mut gone = 0;
    for _ in 0..30 {
        for _ in 0..60 {
            bench.take_away();
        }
        let made = bench.write_back(None);
        let given_up: Vec<PageNumber> = (made.back().given_up().iter().copied())
            .filter(|&page| pass.holds(page))
            .collect();
        pass.taken(&made);
        gone += given_up.len();
        assert!(given_up.iter().all(|&page| !pass.holds(page)));
        bench.holds(&made, "a group without the pass");
    }
    assert!(gone > 0, "no page of the pass was given up");
    assert_eq!(pass.held(), held - gone);
    assert_eq!((pass.begun(), pass.pages()), (1, 40));
    // The pass goes on from there.
    for _ in 0..10 {
        let made = bench.write_back(Some((&mut pass, 5)));
        bench.holds(&made, "the pass goes on");
    }
}
