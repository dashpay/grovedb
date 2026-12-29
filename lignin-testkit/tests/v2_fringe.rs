//! What lies beside a subtree, as the lower half on the pages of the new
//! store answers it (`grovedb_merk::store::lignin::reader::Spine::beyond`,
//! `v2-reader.md`, Q16), held to counts that are none of its own.
//!
//! A grove on RocksDB is fed to the bulk builder, into a store in
//! memory. The count of the records beyond every subtree of it, on each
//! side, on the data line and on the aux line, is then held to what
//! RocksDB's cursor of the column passes under the prefixes beyond: with
//! a fringe in memory that keeps every prefix, with one of four and of
//! one, so that the answer comes from inside the bound and a count past
//! the fringe counts the records, and with the rows of each of those
//! fringes in the flat tree.
//!
//! The marks of flat drops are held on rows that a test writes, against
//! a count by hand that names each record. No store that a writer made
//! is read here: the histories of drops against RocksDB belong to the
//! unit that makes a drop write its mark.

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
};

use grovedb::{engine::lignin::reader::hosts::GroveNames, Element};
use grovedb_merk::store::lignin::reader::{walked, Lower, Spine, SpineBase, Stop};
use grovedb_path::SubtreePath;
use grovedb_storage::prefix::build_prefix;
use lignin_format::v2::{
    rows::{Column, End, Row},
    PageKind, PageNumber,
};
use lignin_store::v2::Pages;
use lignin_testkit::maker::feed::ROOT;
use lignin_tree::{
    fringe::LINES,
    maker::{check, mem::MemStore, FlatBulk},
};

mod v2_grove;
use v2_grove::{empty, fed_whole, grove, item, latest, path, put, source, Asked};

/// A length of a fringe that keeps every prefix of the groves here.
const LENGTH: usize = 4096;

/// The limits that a count is asked up to.
const LIMITS: [usize; 9] = [0, 1, 2, 3, 7, 50, 400, 100_000, usize::MAX];

/// How many records lie beyond `prefix` on a line whose prefixes hold
/// `records`, counted up to `limit`: behind it, or with `back` before it.
fn by_hand(
    records: &BTreeMap<[u8; 32], u64>,
    prefix: &[u8; 32],
    back: bool,
    limit: usize,
) -> usize {
    let beyond: u64 = match back {
        true => records.range(..*prefix).map(|(_, records)| records).sum(),
        false => {
            let behind = (Bound::Excluded(*prefix), Bound::Unbounded);
            records.range(behind).map(|(_, records)| records).sum()
        }
    };
    usize::try_from(beyond).map_or(limit, |beyond| beyond.min(limit))
}

/// The prefixes that a count is asked of: every one of `with_records`,
/// one just beside each, the two ends of all prefixes, and those of some
/// paths that the grove has no subtree at.
fn asked(with_records: impl Iterator<Item = [u8; 32]>) -> Vec<[u8; 32]> {
    let mut asked = vec![[0; 32], [0xff; 32]];
    for prefix in with_records {
        let (mut up, mut down) = (prefix, prefix);
        up[31] = up[31].saturating_add(1);
        down[31] = down[31].saturating_sub(1);
        asked.extend([prefix, up, down]);
    }
    for other in 0..8 {
        let nowhere = [format!("nowhere {other}").into_bytes()];
        asked.push(build_prefix(SubtreePath::from(nowhere.as_slice())).value);
    }
    asked
}

/// The rows of the flat tree of `store` under `root`, with `more` among
/// them, as a flat tree of their own in the same store: its root.
fn with_rows(
    store: &mut MemStore,
    root: Option<PageNumber>,
    more: Vec<(Vec<u8>, Vec<u8>)>,
) -> Option<PageNumber> {
    let mut rows: BTreeMap<Vec<u8>, Vec<u8>> = more.into_iter().collect();
    if let Some(root) = root {
        let mut walk = check::Walk::new(&*store);
        let walked = walk.flat(root, &mut |key, value| {
            rows.entry(key.to_vec()).or_insert_with(|| value.to_vec());
        });
        walked.expect("the flat tree is walked");
    }
    let mut bulk = FlatBulk::new(90);
    for (key, value) in &rows {
        (bulk.push(store, key, value)).expect("rows in the order of their keys");
    }
    let (root, _) = bulk.finish(store).expect("a tree");
    root
}

/// Whether a page of `store` is a spine page.
fn is_spine(store: &MemStore, page: PageNumber) -> bool {
    store.page(page).expect("a page")[0] == PageKind::Spine.code()
}

#[test]
fn what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let read = source(&db, latest());
    // The grove has records on both lines, under more prefixes than the
    // short fringes keep.
    assert!(read.data.len() > 12 && read.aux.len() == 1, "{read:?}");
    assert_eq!(read.aux.get(&ROOT), Some(&1));
    let subtrees = read.subtrees.iter().map(|subtree| subtree.prefix);
    let asked = asked(subtrees.chain([ROOT]));
    let lines = [(Column::Data, &read.data), (Column::Aux, &read.aux)];
    let nothing = BTreeMap::new();

    for length in [LENGTH, 4, 1, 0] {
        // The fringe in memory, made by a walk at the first question.
        let base = SpineBase::with_a_fringe_of(length);
        let mut lower = Spine::on(&store, fed.flat_root, &base);
        // And its rows in the flat tree of a store of their own.
        let mut kept = store.clone();
        let fringe = walked::fringe(&mut lower, &mut GroveNames, length).expect("a fringe");
        // The fringe keeps the outermost prefixes of each line.
        for (line, records) in lines.iter().chain([&(Column::Meta, &nothing)]) {
            for end in [End::Low, End::High] {
                let side = fringe.side(*line, end).expect("a line with a fringe");
                let said: Vec<[u8; 32]> = side.kept().map(|(prefix, _)| *prefix).collect();
                let outermost: Vec<[u8; 32]> = match end {
                    End::Low => records.keys().take(length).copied().collect(),
                    End::High => {
                        let mut outermost: Vec<_> =
                            records.keys().rev().take(length).copied().collect();
                        outermost.reverse();
                        outermost
                    }
                };
                assert_eq!(said, outermost, "{line:?} {end:?}, a fringe of {length}");
            }
        }
        let rows = fringe.rows();
        assert_eq!(
            rows.iter().filter(|(key, _)| key.len() == 3).count(),
            2 * LINES.len()
        );
        let kept_root = with_rows(&mut kept, fed.flat_root, rows);
        let pages = Asked::of(&kept);
        let mut from_rows = Spine::new(&pages, kept_root);

        for prefix in &asked {
            for back in [false, true] {
                for limit in LIMITS {
                    for (line, records) in lines {
                        let expected = by_hand(records, prefix, back, limit);
                        let what =
                            format!("{line:?} back {back} limit {limit}, a fringe of {length}");
                        let said = lower.beyond(line, prefix, back, limit, &mut GroveNames);
                        assert_eq!(said.expect("a count"), expected, "in memory: {what}");
                        pages.asked.take();
                        let said = from_rows.beyond(line, prefix, back, limit, &mut GroveNames);
                        assert_eq!(said.expect("a count"), expected, "from the rows: {what}");
                        // One record beyond is answered from the rows of
                        // the flat tree, whatever a fringe keeps that
                        // keeps a prefix, and so is a side with no
                        // record: no page of the spine is asked for. A
                        // fringe of no length has no row to answer from.
                        let spine = pages.asked.take().into_iter();
                        let spine = spine.filter(|page| is_spine(&kept, *page)).count();
                        if length > 0 && (limit <= 1 || expected == 0) {
                            assert_eq!(spine, 0, "{what}");
                        }
                    }
                    // No record of the fed store is on the meta line.
                    let meta = lower.beyond(Column::Meta, prefix, back, limit, &mut GroveNames);
                    assert_eq!(meta.expect("a count"), 0);
                }
            }
        }
        // A count past a short fringe counted the records: pages of the
        // spine were asked for.
        if length < LENGTH {
            pages.asked.take();
            let said = from_rows.beyond(Column::Data, &ROOT, false, usize::MAX, &mut GroveNames);
            let all: u64 = read.data.values().sum();
            assert_eq!(said.expect("a count") as u64, all - read.data[&ROOT]);
            assert!(pages
                .asked
                .take()
                .into_iter()
                .any(|page| is_spine(&kept, page)));
        }
        // The roots column has no line that is asked.
        let roots = lower.beyond(Column::Roots, &ROOT, false, 1, &mut GroveNames);
        match roots {
            Err(Stop::Failed(error)) => {
                assert!(
                    error.to_string().contains("a line that has no fringe"),
                    "{error}"
                );
            }
            other => panic!("a count on the roots column: {other:?}"),
        }
    }
}

#[test]
fn a_cursor_of_the_reader_is_answered_by_the_prefix_that_it_makes_when_asked() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let read = source(&db, latest());
    let shared = SpineBase::with_a_fringe_of(4);
    let mut lower = Spine::on(&store, fed.flat_root, &shared);
    let base = lower.base().expect("the root Merk");
    for name in [&b"deep"[..], b"nil", b"sums", b"wide"] {
        let at = path(&[name]);
        let host = lower.find(&base, &[] as &[Vec<u8>], name);
        let host = host.expect("a read").expect("the host");
        let merk = lower.hosted(&host, 0, &at).expect("the Merk of a host");
        let mut keys = lower.keys(Some(&merk), &at).expect("a walk begins");
        let own = build_prefix(SubtreePath::from(at.as_slice())).value;
        for back in [false, true] {
            for limit in [1, 2, 30] {
                let mut made = 0;
                let mut maker = || {
                    made += 1;
                    Ok(own)
                };
                let said = lower.beside(&mut keys, back, limit, &mut maker, &mut GroveNames);
                assert_eq!(
                    said.expect("a count"),
                    by_hand(&read.data, &own, back, limit)
                );
                assert_eq!(made, 1);
            }
        }
    }
    // A maker that fails fails the question.
    let at = path(&[b"deep"]);
    let host = lower.find(&base, &[] as &[Vec<u8>], b"deep");
    let host = host.expect("a read").expect("the host");
    let merk = lower.hosted(&host, 0, &at).expect("the Merk of a host");
    let mut keys = lower.keys(Some(&merk), &at).expect("a walk begins");
    let mut maker = || Err(Stop::Passed(grovedb_merk::store::lignin::reader::NO_BASE));
    let said = lower.beside(&mut keys, false, 1, &mut maker, &mut GroveNames);
    assert!(matches!(said, Err(Stop::Passed(_))), "{said:?}");
}

#[test]
fn a_fringe_in_memory_is_made_once_for_the_lower_halves_that_share_a_state() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let read = source(&db, latest());
    let pages = Asked::of(&store);
    let spine = |pages: &Asked<'_>| {
        let asked = pages.asked.take().into_iter();
        asked.filter(|page| is_spine(&store, *page)).count()
    };
    let deep = build_prefix(SubtreePath::from(path(&[b"deep"]).as_slice())).value;
    let expected = by_hand(&read.data, &deep, false, 1);
    // With what the lower halves of a state share: the first question
    // walks, and a lower half that is made afterwards finds the fringe.
    let kept = SpineBase::with_a_fringe_of(LENGTH);
    let mut first = Spine::on(&pages, fed.flat_root, &kept);
    pages.asked.take();
    let said = first.beyond(Column::Data, &deep, false, 1, &mut GroveNames);
    assert_eq!(said.expect("a count"), expected);
    assert!(spine(&pages) > 0);
    let mut second = Spine::on(&pages, fed.flat_root, &kept);
    for back in [false, true] {
        let said = second.beyond(Column::Data, &deep, back, 1, &mut GroveNames);
        assert_eq!(said.expect("a count"), by_hand(&read.data, &deep, back, 1));
        let said = first.beyond(Column::Aux, &deep, back, 1, &mut GroveNames);
        assert_eq!(said.expect("a count"), by_hand(&read.aux, &deep, back, 1));
    }
    assert_eq!(spine(&pages), 0);
    // A lower half that shares nothing keeps no fringe: it counts the
    // records for each question.
    let mut alone = Spine::new(&pages, fed.flat_root);
    for round in 0..3 {
        let said = alone.beyond(Column::Data, &deep, false, 1, &mut GroveNames);
        assert_eq!(said.expect("a count"), expected);
        assert!(spine(&pages) > 0, "round {round}");
    }
}

/// The key of the mark on `line` at `prefix`.
fn mark(line: Column, prefix: &[u8; 32]) -> (Vec<u8>, Vec<u8>) {
    (
        (Row::Mark { line, prefix }).key().expect("a line"),
        Vec::new(),
    )
}

#[test]
fn the_marks_of_flat_drops_count_beside_a_subtree_each_as_one_record() {
    let (_dir, db) = empty();
    for (name, items) in [(&b"a"[..], 2), (b"b", 1), (b"c", 3)] {
        put(&db, &[], name, Element::empty_tree());
        for at in 0..items {
            put(
                &db,
                &path(&[name]),
                format!("item {at}").as_bytes(),
                item(at),
            );
        }
    }
    (db.put_aux(b"x", &[7; 30], None, None))
        .unwrap()
        .expect("an aux record");
    let (store, fed) = fed_whole(&db, latest());
    let prefix_of = |name: &[u8]| build_prefix(SubtreePath::from(path(&[name]).as_slice())).value;
    // The three subtrees in the order of their prefixes, which are
    // hashes: the first, the second and the third of the line behind the
    // root Merk, whose prefix is the lowest there is.
    let mut trees = [b"a", b"b", b"c"].map(|name| (prefix_of(name), name[0] as char));
    trees.sort_unstable();
    let [(first, _), (second, _), (third, _)] = trees;
    let items = |tree: usize| match trees[tree].1 {
        'a' => 2,
        'b' => 1,
        _ => 3,
    };
    // The marks that the test writes: on the data line one just behind
    // the root Merk's prefix, one just behind the first subtree's, one
    // at the second subtree's own prefix, and one at the highest prefix
    // there is; on the aux line one just behind the first subtree's.
    let just_behind = |prefix: &[u8; 32]| {
        let mut behind = *prefix;
        behind[31] = behind[31]
            .checked_add(1)
            .expect("a prefix that does not end in 0xff");
        behind
    };
    let (low, between, top) = (just_behind(&ROOT), just_behind(&first), [0xff; 32]);
    assert!(low < first && between < second);
    let marks = vec![
        mark(Column::Data, &low),
        mark(Column::Data, &between),
        mark(Column::Data, &second),
        mark(Column::Data, &top),
        mark(Column::Aux, &between),
    ];
    // Every record of the data line by its name, in the order of the
    // line: the prefix it lies under and what it is.
    let mut data: Vec<([u8; 32], String)> = Vec::new();
    for name in ["a", "b", "c"] {
        data.push((
            ROOT,
            format!("the node of the tree {name} in the root Merk"),
        ));
    }
    data.push((low, "the mark just behind the root Merk".into()));
    for at in 0..items(0) {
        data.push((first, format!("item {at} of the first subtree")));
    }
    data.push((between, "the mark just behind the first subtree".into()));
    for at in 0..items(1) {
        data.push((second, format!("item {at} of the second subtree")));
    }
    data.push((second, "the mark at the second subtree's own prefix".into()));
    for at in 0..items(2) {
        data.push((third, format!("item {at} of the third subtree")));
    }
    data.push((top, "the mark at the highest prefix".into()));
    assert_eq!(data.len(), 3 + 6 + 4);
    assert!(data.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let aux = vec![
        (ROOT, "the aux record of the root Merk".to_string()),
        (between, "the mark of the aux line".to_string()),
    ];
    // The count by those names.
    fn named<'l>(
        line: &'l [([u8; 32], String)],
        prefix: &[u8; 32],
        back: bool,
        limit: usize,
    ) -> (usize, Vec<&'l str>) {
        let beyond = line.iter().filter(|(of, _)| match back {
            true => of < prefix,
            false => of > prefix,
        });
        let names: Vec<&str> = beyond.map(|(_, name)| name.as_str()).collect();
        (names.len().min(limit), names)
    }
    let asked: BTreeSet<[u8; 32]> = [ROOT, low, first, between, second, third, top]
        .into_iter()
        .chain([just_behind(&second), just_behind(&third), just_behind(&low)])
        .collect();

    for length in [LENGTH, 2, 1] {
        // The marks beside the fringe in memory, and beside its rows.
        let mut marked = store.clone();
        let marked_root = with_rows(&mut marked, fed.flat_root, marks.clone());
        let base = SpineBase::with_a_fringe_of(length);
        let mut in_memory = Spine::on(&marked, marked_root, &base);
        let fringe = walked::fringe(&mut in_memory, &mut GroveNames, length).expect("a fringe");
        // A mark is in no fringe: the data line has the root Merk and the
        // three subtrees, and the aux line the root Merk.
        let high = fringe.side(Column::Data, End::High).expect("the data line");
        let kept: Vec<[u8; 32]> = high.kept().map(|(prefix, _)| *prefix).collect();
        let all = [ROOT, first, second, third];
        assert_eq!(kept, all[all.len().saturating_sub(length)..]);
        let mut with_fringe = marked.clone();
        let fringe_root = with_rows(&mut with_fringe, marked_root, fringe.rows());
        let mut from_rows = Spine::new(&with_fringe, fringe_root);
        for prefix in &asked {
            for back in [false, true] {
                for limit in 0..=14 {
                    for (line, records) in [(Column::Data, &data), (Column::Aux, &aux)] {
                        let (expected, names) = named(records, prefix, back, limit);
                        let what = format!(
                            "{line:?} back {back} limit {limit}, a fringe of {length}: {names:?}"
                        );
                        let said = in_memory.beyond(line, prefix, back, limit, &mut GroveNames);
                        assert_eq!(said.expect("a count"), expected, "in memory, {what}");
                        let said = from_rows.beyond(line, prefix, back, limit, &mut GroveNames);
                        assert_eq!(said.expect("a count"), expected, "from the rows, {what}");
                    }
                }
            }
        }
    }
}

/// A store of no page has a fringe that saw nothing, whose rows are the
/// bounds of its ends, and no record beside any prefix: by the fringe in
/// memory, by its rows, and by the records themselves, which a lower
/// half counts that shares nothing.
#[test]
fn a_store_of_no_page_has_a_fringe_that_saw_nothing_and_no_record_beside_a_prefix() {
    let store = MemStore::new();
    for length in [LENGTH, 1, 0] {
        let base = SpineBase::with_a_fringe_of(length);
        let mut in_memory = Spine::on(&store, None, &base);
        let fringe = walked::fringe(&mut in_memory, &mut GroveNames, length).expect("a fringe");
        for line in LINES {
            for end in [End::Low, End::High] {
                let side = fringe.side(line, end).expect("a line with a fringe");
                assert_eq!(side.kept().count(), 0);
            }
        }
        let rows = fringe.rows();
        assert_eq!(rows.len(), 2 * LINES.len());
        assert!(rows.iter().all(|(key, _)| key.len() == 3));
        let mut kept = store.clone();
        let kept_root = with_rows(&mut kept, None, rows);
        let mut from_rows = Spine::new(&kept, kept_root);
        let mut alone = Spine::new(&store, None);
        for prefix in [ROOT, [0x80; 32], [0xff; 32]] {
            for back in [false, true] {
                for line in LINES {
                    for limit in [1, usize::MAX] {
                        let said = [
                            in_memory.beyond(line, &prefix, back, limit, &mut GroveNames),
                            from_rows.beyond(line, &prefix, back, limit, &mut GroveNames),
                            alone.beyond(line, &prefix, back, limit, &mut GroveNames),
                        ];
                        for said in said {
                            assert_eq!(said.expect("a count"), 0, "{line:?} back {back}");
                        }
                    }
                }
            }
        }
    }
}

/// More namespaces have an entry than one pass over the entries of a
/// state reads. The walk that makes a fringe reads them in passes, and
/// so does the count of the records themselves, which answers where a
/// fringe keeps fewer prefixes than lie beyond and where a lower half
/// shares nothing.
#[test]
fn the_entries_of_more_namespaces_than_one_pass_reads_are_read_in_passes() {
    const MORE: usize = 5_000;
    let (_dir, db) = grove();
    let (mut store, fed) = fed_whole(&db, latest());
    let read = source(&db, latest());
    let (prefixes, rows) = v2_grove::namespaces_of_an_aux_record(MORE);
    let flat_root = with_rows(&mut store, fed.flat_root, rows);
    // The aux line: the one record of the grove, and one under each of
    // the namespaces.
    let mut aux = read.aux.clone();
    aux.extend(prefixes.iter().map(|prefix| (*prefix, 1)));
    assert_eq!(aux.len(), MORE + 1);
    let asked = [
        ROOT,
        prefixes[0],
        prefixes[MORE / 2],
        prefixes[MORE - 1],
        [0xff; 32],
    ];
    let mut alone = Spine::new(&store, flat_root);
    for length in [LENGTH, 2] {
        assert!(length < MORE);
        let base = SpineBase::with_a_fringe_of(length);
        let mut in_memory = Spine::on(&store, flat_root, &base);
        let fringe = walked::fringe(&mut in_memory, &mut GroveNames, length).expect("a fringe");
        for end in [End::Low, End::High] {
            let side = fringe.side(Column::Aux, end).expect("the aux line");
            let said: Vec<[u8; 32]> = side.kept().map(|(prefix, _)| *prefix).collect();
            let outermost: Vec<[u8; 32]> = match end {
                End::Low => aux.keys().take(length).copied().collect(),
                End::High => aux.keys().skip(aux.len() - length).copied().collect(),
            };
            assert_eq!(said, outermost, "{end:?}, a fringe of {length}");
        }
        let mut kept = store.clone();
        let kept_root = with_rows(&mut kept, flat_root, fringe.rows());
        let mut from_rows = Spine::new(&kept, kept_root);
        for prefix in &asked {
            for back in [false, true] {
                for limit in [1, length + 1, usize::MAX] {
                    let expected = by_hand(&aux, prefix, back, limit);
                    let said = [
                        alone.beyond(Column::Aux, prefix, back, limit, &mut GroveNames),
                        in_memory.beyond(Column::Aux, prefix, back, limit, &mut GroveNames),
                        from_rows.beyond(Column::Aux, prefix, back, limit, &mut GroveNames),
                    ];
                    for said in said {
                        assert_eq!(
                            said.expect("a count"),
                            expected,
                            "back {back} limit {limit}, a fringe of {length}"
                        );
                    }
                }
            }
        }
    }
}
