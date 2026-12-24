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
//! A last test proves where a proof ends before it has a layer to show:
//! below more layers than a proof may have, and in a grove whose root
//! tree was emptied.

use std::collections::BTreeMap;

use grovedb_merk::proofs::Query;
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
