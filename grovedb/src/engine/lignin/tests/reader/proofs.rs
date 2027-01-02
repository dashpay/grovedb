//! Proofs of path queries through the reader, held to Merk's path.
//!
//! On the groves that the comparison of point reads draws, on every grove
//! version, the path queries of the comparison of queries are drawn again,
//! mostly without an offset, and each is proved with the reader off and
//! with it on, with each setting of the options of a proof. The proof as
//! it is encoded, or the error, and the cost are held equal. Some of the
//! proofs are made after more was written to the grove, and some beside a
//! write transaction with writes of its own, which no proof shows.
//!
//! The test says how many proofs were made, how many of them the reader
//! made, and what it passed on by which rule.
//!
//! Two more tests are of a grove that is written for them
//! ([`layered`]). One proves a query that goes down two layers of
//! subqueries under every limit from none to 12, with and without a
//! limit of the first layer's own, with each setting of the options and
//! in both orders: what each layer takes of the limits shows in how much
//! the layers after it prove. The other proves queries over rows that the
//! reader leaves to Merk's path, and holds that it left them.
//!
//! A test proves where a proof ends before it has a layer to show: below
//! more layers than a proof may have, and in a grove whose root tree was
//! emptied.
//!
//! A last test proves aggregates over a range, in a grove that is
//! written for it ([`summed`]): a count, a sum and both, in a tree of
//! each type whose hashes hold an aggregate and of three types whose
//! hashes hold none, with elements and with none, as the query's own
//! tree and below a layer of keys.

use std::collections::BTreeMap;

use grovedb_merk::proofs::{query::QueryItem, Query};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{add, queries::path_query, Grove, Lignin, Random};
use crate::{
    batch::QualifiedGroveDbOp, bidirectional_references::BidirectionalReference,
    engine::lignin::reader::ReaderCounts, operations::proof::ProveOptions,
    reference_path::ReferencePathType, Element, PathQuery, SizedQuery,
};

/// What the proofs of a run had: how many were asked for, how many were
/// made, and how many ended with each error, by how it begins as it
/// prints.
#[derive(Default)]
struct Had {
    asked: usize,
    made: usize,
    errors: BTreeMap<String, usize>,
}

/// The proof of `asked`, or its error, as it prints: made with the reader
/// off and with it on, and held equal with its cost.
fn proved_both_ways(
    db: &Lignin,
    asked: &PathQuery,
    options: Option<ProveOptions>,
    v: &GroveVersion,
) -> String {
    let engine = db.engine();
    let prove = || {
        let proved = db.prove_query(asked, options, v);
        (format!("{:?}", proved.value), proved.cost)
    };
    engine.read_with_the_reader(false);
    let through_merk = prove();
    engine.read_with_the_reader(true);
    let through_the_reader = prove();
    engine.read_with_the_reader(false);
    assert_eq!(
        through_the_reader, through_merk,
        "with {options:?}:\n{asked}"
    );
    through_merk.0
}

fn one_grove(seed: u64, v: &GroveVersion, had: &mut Had) -> ReaderCounts {
    let grove = Grove::new(seed, v);
    let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
    let db = &grove.db;
    let engine = db.engine();
    let before = engine.reader_counts();
    let transaction = db.start_transaction();
    for round in 0..160 {
        if round == 110 {
            for _ in 0..40 {
                grove.write(&mut random, None, 0, v);
            }
        }
        if round == 130 {
            for _ in 0..20 {
                grove.write(&mut random, Some(&transaction), 1, v);
            }
        }
        let mut asked = path_query(&grove, &mut random, v);
        if !random.one_in(10) {
            asked.query.offset = None;
        }
        let options = match random.below(3) {
            0 => None,
            1 => Some(ProveOptions {
                decrease_limit_on_empty_sub_query_result: false,
            }),
            _ => Some(ProveOptions::default()),
        };
        let proved = proved_both_ways(db, &asked, options, v);
        had.asked += 1;
        match proved.strip_prefix("Err(") {
            Some(error) => {
                let name = error.split(['(', ' ']).next().unwrap_or_default();
                *had.errors.entry(name.to_owned()).or_default() += 1;
            }
            None => had.made += 1,
        }
    }
    db.rollback_transaction(&transaction).expect("a rollback");
    drop(transaction);
    let mut counts = engine.reader_counts();
    counts.served -= before.served;
    counts.proofs -= before.proofs;
    counts
}

#[test]
fn the_reader_proves_a_path_query_as_merk_does_on_every_grove_version() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let mut counts = ReaderCounts::default();
        let mut had = Had::default();
        for seed in 1..=4 {
            add(
                &mut counts,
                one_grove(seed * 104_729 + number as u64, v, &mut had),
            );
        }
        println!(
            "grove version {}: {} proofs asked for, {} made, errors {:?}; the reader answered {} \
             of them, and of all reads passed on {}: {:?}",
            number + 1,
            had.asked,
            had.made,
            had.errors,
            counts.proofs,
            counts.passed_on(),
            counts.passed,
        );
        assert!(
            had.made * 3 > had.asked,
            "grove version {}: {} of {} proofs were made",
            number + 1,
            had.made,
            had.asked
        );
        assert!(
            counts.proofs * 8 > had.asked as u64,
            "grove version {}: the reader answered {} of {} proofs",
            number + 1,
            counts.proofs,
            had.asked
        );
    }
}

/// A grove written for the proofs of the two tests below.
///
/// Under `a`: `b0`, a tree with no node; `b1` to `b4`, each a tree of
/// trees of items, of which `b2` also holds a tree with no node and `b3`
/// holds one item that the queries do not ask for; and two references to
/// items. Under `s`: a tree of three items, an item, and where the grove
/// version takes them an item that takes references both ways and such a
/// reference to it, under the key next after the tree's. Under `t`: an
/// item, and where the grove version takes them an indexed tree with an
/// element and one with none.
///
/// It answers the grove, and whether it holds the reference both ways and
/// the indexed tree.
fn layered(v: &GroveVersion) -> (Lignin, tempfile::TempDir, [bool; 2]) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let bytes = |path: &[&str]| -> Vec<Vec<u8>> {
        (path.iter().map(|segment| segment.as_bytes().to_vec())).collect()
    };
    let taken = |path: &[&str], key: &str, element: Element| {
        let path: Vec<&[u8]> = path.iter().map(|segment| segment.as_bytes()).collect();
        let inserted = db.insert(path.as_slice(), key.as_bytes(), element, None, None, v);
        inserted.unwrap().is_ok()
    };
    let insert = |path: &[&str], key: &str, element: Element| {
        assert!(taken(path, key, element), "an insert of {key} at {path:?}");
    };
    let item = |value: &str| Element::new_item(value.as_bytes().to_vec());
    let to = |path: &[&str]| {
        Element::new_reference(ReferencePathType::AbsolutePathReference(bytes(path)))
    };

    insert(&[], "a", Element::empty_tree());
    insert(&["a"], "b0", Element::empty_tree());
    let trees: [(&str, &str, &[&str]); 6] = [
        ("b1", "c1", &["i1", "i2"]),
        ("b1", "c2", &["i1", "i2"]),
        ("b2", "c0", &[]),
        ("b2", "c1", &["i1", "i2"]),
        ("b3", "c1", &["z"]),
        ("b4", "c1", &["i1", "i2"]),
    ];
    for (n, (b, c, items)) in trees.into_iter().enumerate() {
        if n == 0 || trees[n - 1].0 != b {
            insert(&["a"], b, Element::empty_tree());
        }
        insert(&["a", b], c, Element::empty_tree());
        for key in items {
            insert(&["a", b, c], key, item(key));
        }
    }
    insert(&["a"], "r1", to(&["a", "b1", "c1", "i1"]));
    insert(&["a"], "r2", to(&["a", "b4", "c1", "i2"]));

    insert(&[], "s", Element::empty_tree());
    insert(&["s"], "m", Element::empty_tree());
    for key in ["i1", "i2", "i3"] {
        insert(&["s", "m"], key, item(key));
    }
    insert(&["s"], "plain", item("plain"));
    let batch = |key: &str, element: Element| {
        let op = QualifiedGroveDbOp::insert_or_replace_op(
            bytes(&["s"]),
            key.as_bytes().to_vec(),
            element,
        );
        db.apply_batch(vec![op], None, None, v).unwrap().is_ok()
    };
    let target = Element::new_item_allowing_bidirectional_references(b"target".to_vec());
    let both_ways = BidirectionalReference {
        forward_reference_path: ReferencePathType::SiblingReference(b"target".to_vec()),
        backward_references: Vec::new(),
        cascade_on_update: true,
        max_hop: None,
    };
    let referred =
        batch("target", target) && batch("n", Element::BidirectionalReference(both_ways, None));

    insert(&[], "t", Element::empty_tree());
    insert(&["t"], "plain", item("plain"));
    let within: &[&[u8]] = &[b"t", b"x"];
    let indexed = taken(&["t"], "x", Element::empty_provable_count_indexed_tree())
        && (db.insert_into_count_indexed_tree(within, b"k", item("k"), None, v))
            .unwrap()
            .is_ok()
        && taken(&["t"], "y", Element::empty_provable_count_indexed_tree());
    (db, dir, [referred, indexed])
}

/// What each layer of a proof takes of the limits is what it takes on
/// Merk's path: the proofs of a query that goes down two layers of
/// subqueries are equal under every limit, with and without a limit of
/// the first layer's own, with each setting of the options and in both
/// orders. The reader passes none of them on.
#[test]
fn the_limits_of_a_proof_are_spent_across_its_layers_as_on_merks_path() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (db, _dir, _) = layered(v);
        let engine = db.engine();
        let before = engine.reader_counts();
        let (mut asked, mut made) = (0, 0);
        for of_the_layer in [None, Some(1), Some(2), Some(3)] {
            for limit in (0..=12).map(|limit| (limit > 0).then_some(limit)) {
                for decrease in [false, true] {
                    for left_to_right in [true, false] {
                        let mut items = Query::new_with_direction(left_to_right);
                        items.insert_range(b"i".to_vec()..b"j".to_vec());
                        let mut trees = Query::new_with_direction(left_to_right);
                        trees.insert_all();
                        trees.set_subquery(items);
                        let mut first = Query::new_with_direction(left_to_right);
                        first.insert_all();
                        first.set_subquery(trees);
                        first.limit = of_the_layer;
                        let sized = SizedQuery::new(first, limit, None);
                        let path_query = PathQuery::new(vec![b"a".to_vec()], sized);
                        let options = ProveOptions {
                            decrease_limit_on_empty_sub_query_result: decrease,
                        };
                        let proved = proved_both_ways(&db, &path_query, Some(options), v);
                        asked += 1;
                        made += usize::from(!proved.starts_with("Err("));
                    }
                }
            }
        }
        let counts = engine.reader_counts();
        let answered = counts.proofs - before.proofs;
        println!(
            "grove version {}: {asked} proofs asked for, {made} made, the reader answered \
             {answered}; passed on: {:?}",
            number + 1,
            counts.passed
        );
        assert_eq!(counts.passed, before.passed, "grove version {}", number + 1);
        // A quarter of the proofs have no limit of the first layer's own,
        // which every grove version serves.
        assert!(
            made * 4 >= asked && answered as usize >= made,
            "grove version {}: {made} of {asked} proofs were made, {answered} by the reader",
            number + 1
        );
    }
}

/// A proof with a row that the reader does not show is Merk's: a
/// reference both ways, and an indexed tree with an element. Each is
/// asked for by its key, among the keys of its tree, and with a subquery,
/// under limits that end before the row and after it; under a limit of 2
/// the tree before the reference takes the limit whole, and the reference
/// is a row past it. The proofs are equal, and the reader passed proofs
/// on by the rule of each row, on every grove version that takes the row
/// in. An indexed tree with no element is a row that the reader shows:
/// the proof of its key is equal too, and the reader makes it.
#[test]
fn a_proof_over_a_row_that_the_reader_does_not_show_is_merks() {
    let backward = "an element with backward references in a proof";
    let an_indexed_tree = "an indexed tree in a proof";
    let mut took = [0; 2];
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (db, _dir, holds) = layered(v);
        let engine = db.engine();
        let rows = [("s", "n", backward), ("t", "x", an_indexed_tree)];
        for (n, (tree, key, rule)) in rows.into_iter().enumerate() {
            if !holds[n] {
                continue;
            }
            took[n] += 1;
            let before = engine.reader_counts();
            let by_key = Query::new_single_key(key.as_bytes().to_vec());
            let mut all = Query::new();
            all.insert_all();
            let mut below = Query::new();
            below.insert_all();
            let mut with_a_subquery = all.clone();
            with_a_subquery.set_subquery(below);
            for query in [by_key, all, with_a_subquery] {
                for limit in [None, Some(1), Some(2), Some(3), Some(6)] {
                    let sized = SizedQuery::new(query.clone(), limit, None);
                    let path_query = PathQuery::new(vec![tree.as_bytes().to_vec()], sized);
                    proved_both_ways(&db, &path_query, None, v);
                }
            }
            let counts = engine.reader_counts();
            let passed = |counts: &ReaderCounts| counts.passed.get(rule).copied().unwrap_or(0);
            println!(
                "grove version {}, {key}: passed on {:?}",
                number + 1,
                counts.passed
            );
            assert!(
                passed(&counts) > passed(&before),
                "grove version {}: no proof over {key} was passed on as {rule}",
                number + 1
            );
        }
        if holds[1] {
            let before = engine.reader_counts();
            let empty = Query::new_single_key(b"y".to_vec());
            let path_query =
                PathQuery::new(vec![b"t".to_vec()], SizedQuery::new(empty, None, None));
            let proved = proved_both_ways(&db, &path_query, None, v);
            assert!(!proved.starts_with("Err("), "{proved}");
            let counts = engine.reader_counts();
            assert_eq!(
                (counts.proofs - before.proofs, &counts.passed),
                (1, &before.passed),
                "grove version {}",
                number + 1
            );
        }
    }
    assert!(took.iter().all(|took| *took > 0), "{took:?}");
}

/// A proof that goes down more layers than a proof may have ends in the
/// error of Merk's path, with its cost; and a proof in a grove whose root
/// tree holds no element any more is Merk's, which the reader passes on.
///
/// A prover calls itself for each layer, on either path, so the test runs
/// on a thread with the stack for it.
#[test]
fn a_proof_that_ends_before_its_layers_is_as_through_merk() {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(512 << 20);
        let proved = thread.spawn_scoped(scope, proofs_that_end_before_their_layers);
        proved.expect("a thread").join().expect("the proofs");
    });
}

fn proofs_that_end_before_their_layers() {
    let no_node = "a layer of a proof in a Merk with no node";
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let engine = db.engine();
        // A tree in a tree, 130 deep, with an item in the last.
        let mut path: Vec<Vec<u8>> = Vec::new();
        for depth in 0..130u8 {
            let at: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
            let key = [b't', depth];
            let inserted = db.insert(at.as_slice(), &key, Element::empty_tree(), None, None, v);
            inserted.unwrap().expect("a tree");
            path.push(key.to_vec());
        }
        let at: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let item = Element::new_item(b"deep".to_vec());
        (db.insert(at.as_slice(), b"item", item, None, None, v)
            .unwrap())
        .expect("an item");

        let before = engine.reader_counts();
        let mut all = Query::new();
        all.insert_all();
        let deep = PathQuery::new(path.clone(), SizedQuery::new(all.clone(), None, None));
        let proved = proved_both_ways(&db, &deep, None, v);
        assert!(
            proved.starts_with("Err("),
            "grove version {}: {proved}",
            number + 1
        );
        let shallow = PathQuery::new(
            path[..100].to_vec(),
            SizedQuery::new(all.clone(), None, None),
        );
        let proved = proved_both_ways(&db, &shallow, None, v);
        assert!(
            !proved.starts_with("Err("),
            "grove version {}: {proved}",
            number + 1
        );
        let counts = engine.reader_counts();
        assert_eq!(
            (counts.proofs - before.proofs, &counts.passed),
            (2, &before.passed),
            "grove version {}",
            number + 1
        );

        // The root tree emptied: its Merk has no node.
        let dir = tempfile::tempdir().expect("a directory");
        let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
        let engine = db.engine();
        let root: &[&[u8]] = &[];
        let item = Element::new_item(b"gone".to_vec());
        (db.insert(root, b"item", item, None, None, v).unwrap()).expect("an item");
        (db.delete(root, b"item", None, None, v).unwrap()).expect("a delete");
        let emptied = PathQuery::new(Vec::new(), SizedQuery::new(all, None, None));
        proved_both_ways(&db, &emptied, None, v);
        let counts = engine.reader_counts();
        let rules: Vec<(&str, u64)> = counts.passed.into_iter().collect();
        assert_eq!(rules, [(no_node, 1)], "grove version {}", number + 1);
    }
}

/// The trees of [`summed`], by the name each is under: of each type
/// whose hashes hold an aggregate, and of three types whose hashes hold
/// none. With each, whether its elements are sums.
fn summed_trees() -> [(&'static str, Element, bool); 9] {
    [
        ("pc", Element::empty_provable_count_tree(), false),
        ("pcs", Element::empty_provable_count_sum_tree(), true),
        ("ps", Element::empty_provable_sum_tree(), true),
        ("pbs", Element::empty_provable_big_sum_tree(), true),
        (
            "pcps",
            Element::empty_provable_count_provable_sum_tree(),
            true,
        ),
        (
            "pcpbs",
            Element::empty_provable_count_provable_big_sum_tree(),
            true,
        ),
        ("n", Element::empty_tree(), false),
        ("c", Element::empty_count_tree(), false),
        ("s", Element::empty_sum_tree(), true),
    ]
}

/// A grove for proofs of aggregates. Under `g` it has, for each tree
/// `t` of [`summed_trees`] that the grove version takes: `t` with the
/// nine elements `k1` to `k9`, `t0` with none, the plain tree `wt`
/// whose three trees of that type have five elements (`x`), none (`y`)
/// and two (`z`), and the plain tree `vt` whose plain trees `p` and `q`
/// each hold a tree of that type under `m`, with three elements and with
/// none. The elements of a tree that sums are sums, some below nothing,
/// but every fourth, which is an item.
///
/// It answers the grove and the names of the trees it holds.
fn summed(v: &GroveVersion) -> (Lignin, tempfile::TempDir, Vec<&'static str>) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    let taken = |path: &[&str], key: &str, element: Element| {
        let path: Vec<&[u8]> = path.iter().map(|segment| segment.as_bytes()).collect();
        let inserted = db.insert(path.as_slice(), key.as_bytes(), element, None, None, v);
        inserted.unwrap().is_ok()
    };
    let insert = |path: &[&str], key: &str, element: Element| {
        assert!(taken(path, key, element), "an insert of {key} at {path:?}");
    };
    let fill = |path: &[&str], elements: i64, sums: bool| {
        for n in 1..=elements {
            let element = match sums && n % 4 != 0 {
                true => Element::new_sum_item(n * 37 - 150),
                false => Element::new_item(vec![n as u8; 3]),
            };
            insert(path, &format!("k{n}"), element);
        }
    };
    insert(&[], "g", Element::empty_tree());
    let mut held = Vec::new();
    for (name, tree, sums) in summed_trees() {
        if !taken(&["g"], name, tree.clone()) {
            continue;
        }
        held.push(name);
        fill(&["g", name], 9, sums);
        insert(&["g"], &format!("{name}0"), tree.clone());
        let hosts = format!("w{name}");
        insert(&["g"], &hosts, Element::empty_tree());
        for (key, elements) in [("x", 5), ("y", 0), ("z", 2)] {
            insert(&["g", &hosts], key, tree.clone());
            fill(&["g", &hosts, key], elements, sums);
        }
        let hosts = format!("v{name}");
        insert(&["g"], &hosts, Element::empty_tree());
        for (key, elements) in [("p", 3), ("q", 0)] {
            insert(&["g", &hosts], key, Element::empty_tree());
            insert(&["g", &hosts, key], "m", tree.clone());
            fill(&["g", &hosts, key, "m"], elements, sums);
        }
    }
    (db, dir, held)
}

/// The proof of an aggregate over a range is the proof of Merk's path,
/// at its cost: of a count, of a sum and of both, over ranges that hold
/// some keys of the tree, all and none, in each tree of [`summed`], as
/// the query's own tree with elements and with none, and below a layer
/// that asks for a range of all its keys or for two of them, in both
/// orders and under a limit, with a path between that layer and the
/// aggregate's and with none. Where Merk's path ends in an error the
/// error and its cost are equal: a tree that does not bear the
/// aggregate, a range that an aggregate does not take, and every such
/// query on a grove version whose proofs are of version 0.
///
/// The reader makes every proof that is made, and passes on by one rule
/// alone: an aggregate that Merk makes no proof of.
#[test]
fn the_reader_proves_an_aggregate_over_a_range_as_merk_does() {
    let key = |name: &str| name.as_bytes().to_vec();
    let ranges = [
        QueryItem::Range(key("k3")..key("k7")),
        QueryItem::RangeInclusive(key("k2")..=key("k2")),
        QueryItem::RangeFrom(key("k5")..),
        QueryItem::RangeTo(..key("k4")),
        QueryItem::RangeToInclusive(..=key("k1")),
        QueryItem::RangeAfter(key("k9")..),
        QueryItem::RangeAfterTo(key("k1")..key("k8")),
        QueryItem::RangeAfterToInclusive(key("k0")..=key("k99")),
        QueryItem::Range(key("k55")..key("k66")),
        QueryItem::RangeFull(..),
        QueryItem::Key(key("k4")),
    ];
    let allowed = ["an aggregate over a range that Merk makes no proof of"];
    // How many proofs of a count, of a sum and of both were made on the
    // last grove version, as the query's own tree and below a layer.
    let mut made_last = [[0usize; 2]; 3];
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let (db, _dir, held) = summed(v);
        let engine = db.engine();
        let before = engine.reader_counts();
        let (mut asked, mut made) = (0, [[0usize; 2]; 3]);
        let mut round = 0usize;
        let mut prove = |path_query: &PathQuery, aggregate: usize, below: usize| {
            round += 1;
            let options = match round % 3 {
                0 => None,
                1 => Some(ProveOptions {
                    decrease_limit_on_empty_sub_query_result: false,
                }),
                _ => Some(ProveOptions::default()),
            };
            let proved = proved_both_ways(&db, path_query, options, v);
            asked += 1;
            made[aggregate][below] += usize::from(!proved.starts_with("Err("));
        };
        for name in &held {
            for range in &ranges {
                for aggregate in 0..3 {
                    for tree in [name.to_string(), format!("{name}0")] {
                        let path = vec![key("g"), key(&tree)];
                        let range = range.clone();
                        let path_query = match aggregate {
                            0 => PathQuery::new_aggregate_count_on_range(path, range),
                            1 => PathQuery::new_aggregate_sum_on_range(path, range),
                            _ => PathQuery::new_aggregate_count_and_sum_on_range(path, range),
                        };
                        prove(&path_query, aggregate, 0);
                    }
                    for (two, left_to_right, limit, by_a_path) in [
                        (false, true, None, false),
                        (false, false, None, false),
                        (true, true, None, false),
                        (false, true, Some(2), false),
                        (false, true, None, true),
                        (false, false, Some(1), true),
                    ] {
                        let range = range.clone();
                        let below = match aggregate {
                            0 => Query::new_aggregate_count_on_range(range),
                            1 => Query::new_aggregate_sum_on_range(range),
                            _ => Query::new_aggregate_count_and_sum_on_range(range),
                        };
                        let mut keys = Query::new_with_direction(left_to_right);
                        match two {
                            true => {
                                keys.insert_key(key("y"));
                                keys.insert_key(key("z"));
                            }
                            // Every key of the layer: a layer above an
                            // aggregate takes no range that is not
                            // bounded.
                            false => keys.insert_range_from(key("a")..),
                        }
                        keys.set_subquery(below);
                        let hosts = match by_a_path {
                            true => {
                                keys.set_subquery_path(vec![key("m")]);
                                format!("v{name}")
                            }
                            false => format!("w{name}"),
                        };
                        let path = vec![key("g"), key(&hosts)];
                        let path_query = PathQuery::new(path, SizedQuery::new(keys, limit, None));
                        prove(&path_query, aggregate, 1);
                    }
                }
            }
        }
        let counts = engine.reader_counts();
        let answered = (counts.proofs - before.proofs) as usize;
        let all_made: usize = made.iter().flatten().sum();
        println!(
            "grove version {}: trees {held:?}; {asked} proofs of an aggregate asked for, made \
             (of the query's own tree, below a layer) of a count {:?}, of a sum {:?}, of both \
             {:?}; the reader answered {answered}; passed on: {:?}",
            number + 1,
            made[0],
            made[1],
            made[2],
            counts.passed
        );
        assert!(
            answered >= all_made,
            "grove version {}: {all_made} proofs were made, {answered} by the reader",
            number + 1
        );
        for rule in counts.passed.keys() {
            assert!(
                allowed.contains(rule),
                "grove version {}: a proof was passed on as {rule}",
                number + 1
            );
        }
        made_last = made;
    }
    assert!(
        made_last.iter().flatten().all(|made| *made > 50),
        "the last grove version made {made_last:?}"
    );
}
