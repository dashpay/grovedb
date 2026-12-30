//! The writer that keeps nothing over the pages that are made of its
//! commits (`lignindb::writer::MemPages`), beside today's engine: the
//! same writes go to a grove on each. The answers of both to every
//! write are compared, after every commit the two root hashes, every
//! proof byte for byte and every query, and at the end the read of
//! every key that the run wrote and that no clear or delete of a tree
//! took, before and after a last hand-over.
//!
//! The writes are drawn from a seed: items of 1 to 90 bytes and of 300
//! to 4,300, trees and sum trees to depth three, a tree that keeps flat
//! records with appends, deletes, deletes of whole trees, batches,
//! moves, clears and transactions. Each run is made at four sizes of
//! what the commits leave outstanding before they are handed over to
//! the pages: one byte, which hands every commit over, 300 bytes, 4,096
//! bytes, and never before the end. A step is drawn whatever the grove
//! holds: where it has nothing for the step (a move of a tree that is
//! gone, an item over a key that holds no tree), both engines answer
//! with one error, and that is what is compared.
//!
//! Most seeds with their lengths end a little past a step that needs
//! a rule of the hand-over: without that rule the run differs there.
//! Half of the runs write over what is under a key, and draw four kinds
//! of step more: an item over a tree, a tree over a tree, alone and in
//! a batch with an item under it, an item over a tree that keeps flat
//! records, and a tree over an item.
//!
//! Grove versions 1 to 3 take a keyed child under a tree that keeps
//! flat records. The Merk of such children is opened with no root, so
//! each put leaves the node that was the root as a record that no node
//! links. Runs on these versions draw four kinds of step more: such a
//! child, two of them in one batch, the delete of one, and the clear or
//! the delete of the tree itself; after each of them the records under
//! the tree are read on both engines and compared. The tests after the
//! runs take such a record its ways back, one by one, and put a tree as
//! such a child, with an element under it, and keyed children beside
//! it: a put that would leave that tree as a record which no node links
//! is refused by both engines, with one text.
//!
//! Runs on the later grove versions can draw six kinds of step of
//! their own: an item that takes backward references, a reference to
//! it, which changes the value of that item and none of its hashes, so
//! that its commit states the one node and nothing over it; a node
//! that is written at the seam with no root, which no node links; a
//! tree whose element hosts two Merks, with children; and an element
//! written over that tree, after which one of its Merks or both are
//! hosted no more while the commits before have said their roots.

use grovedb_merk::store::{NodeCursor, NodeStore};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignindb::Options;

use super::super::LigninEngine;
use crate::{
    batch::QualifiedGroveDbOp,
    bidirectional_references::BidirectionalReference,
    engine::Engine,
    operations::{
        delete::{ClearOptions, DeleteOptions},
        insert::InsertOptions,
    },
    reference_path::ReferencePathType,
    BackwardsReferences, Element, GroveDb, PathQuery, Query, SizedQuery,
};

struct Seeded(u64);

impl Seeded {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

type Grove = GroveDb<LigninEngine>;

/// The sizes at which the commits are handed over.
const SIZES: [usize; 4] = [1, 300, 4096, usize::MAX];

fn at_every_size(steps: u64, seed: u64, over: bool) {
    for at in SIZES {
        run(at, steps, seed, over, (GROVE_VERSIONS.len(), false));
    }
}

/// [`at_every_size`] on the grove version `number`, the fourth or a
/// later one, with the referrers and the writes at the seam among its
/// steps.
fn at_every_size_with_more(number: usize, steps: u64, seed: u64) {
    for at in SIZES {
        run(at, steps, seed, seed % 2 == 0, (number, true));
    }
}

/// [`at_every_size`] on the grove version `number`, one of the first
/// three: with keyed children under the trees that keep flat records.
fn at_every_size_on(number: usize, steps: u64, seed: u64) {
    for at in SIZES {
        run(at, steps, seed, seed % 2 == 0, (number, false));
    }
}

/// The keys and the bytes of the records that the engine holds under
/// `path`, in the order of its cursor: the nodes of the Merk there and
/// its records that no node links.
fn records(db: &Grove, path: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
    records_around(db, path, false, || {})
}

/// [`records`] by a cursor that is opened and set on its first record
/// before `meanwhile` runs, and goes through the records after it: a
/// cursor shows the records of the view it was opened on, whatever is
/// committed and handed over while it is held.
///
/// With `moves_on` the cursor is one of a transaction that writes, and
/// after `meanwhile` that transaction opens the subtree again and sets
/// a second cursor on it: the transaction then reads the newest view,
/// over the pages of the hand-over, and the first cursor still shows
/// the view it was opened on.
fn records_around(
    db: &Grove,
    path: &[&[u8]],
    moves_on: bool,
    meanwhile: impl FnOnce(),
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let engine = db.engine();
    let transaction = match moves_on {
        true => engine.start_transaction(),
        false => engine.start_read_transaction(),
    };
    let handle = engine.subtree(path.into(), None, &transaction).unwrap();
    let mut cursor = NodeStore::cursor(&handle);
    cursor.seek_to_first().unwrap();
    let _ = cursor.valid().unwrap();
    meanwhile();
    let again = engine.subtree(path.into(), None, &transaction).unwrap();
    if moves_on {
        let mut second = NodeStore::cursor(&again);
        second.seek_to_first().unwrap();
        let _ = second.valid().unwrap();
    }
    cursor.seek_to_first().unwrap();
    let mut held = Vec::new();
    while cursor.valid().unwrap() {
        let key = cursor.key().unwrap().expect("a key").to_vec();
        let value = cursor.value().unwrap();
        let value = value.expect("the record under a key that the cursor is on");
        held.push((key, value.to_vec()));
        cursor.next().unwrap();
    }
    held
}

/// Puts, at the seam, one node under `key` into the Merk of the tree at
/// `path` that the tree of the Merk does not reach: a change set with
/// the put and no root, as a storage batch that keeps a put over a
/// later delete of the same key hands a store one. Gives what the
/// engine answered.
fn written_at_the_seam(
    db: &Grove,
    path: &[&[u8]],
    key: &[u8],
    version: &GroveVersion,
) -> Result<(), String> {
    use grovedb_merk::{
        store::{NodeChange, NodeChangeSet},
        tree::TreeNode,
        TreeFeatureType,
    };

    let engine = db.engine();
    let transaction = engine.start_transaction();
    let batch = <LigninEngine as Engine>::Batch::default();
    let handle = engine
        .subtree(path.into(), Some(&batch), &transaction)
        .unwrap();
    let value = Element::new_item(vec![6; 30]).serialize(version);
    let value = value.expect("the bytes of an element");
    let node = TreeNode::new(key.to_vec(), value, None, TreeFeatureType::BasicMerkNode).unwrap();
    let mut change_set = handle.change_set();
    let prepared = change_set.prepare_node(&node, NodeChange::ValueWritten);
    let put = change_set.put_node(key, prepared, None);
    put.map_err(|error| error.to_string())?;
    let staged = handle.commit(change_set).unwrap();
    staged.map_err(|error| error.to_string())?;
    drop(handle);
    engine
        .apply_batch(batch, &transaction)
        .unwrap()
        .map_err(|error| error.to_string())?;
    engine
        .commit_transaction(transaction)
        .unwrap()
        .map_err(|error| error.to_string())
}

/// The answer of a clear as one of a step: an error where it answered
/// that it cleared nothing, so that the two engines are held to one
/// answer there too.
fn answered_true(cleared: bool) -> Result<(), String> {
    match cleared {
        true => Ok(()),
        false => Err("the clear answered that it cleared nothing".to_owned()),
    }
}

/// One run: `steps` writes from `seed` on both groves, on the grove
/// version `number`, the commits of the writer handed over at `at`
/// bytes. With `over` the steps also write over what is under a key,
/// and with `more` they draw the referrers and the writes at the seam.
fn run(at: usize, steps: u64, seed: u64, over: bool, (number, more): (usize, bool)) {
    let version = &GROVE_VERSIONS[number - 1];
    let keyed = number <= 3;
    let last = match (keyed, more) {
        (true, _) => 4,
        (false, true) => 6,
        (false, false) => 0,
    };
    let kinds = 20 + 4 * u64::from(over) + last;
    let overriding = InsertOptions {
        validate_insertion_does_not_override: false,
        validate_insertion_does_not_override_tree: false,
        ..InsertOptions::default()
    };
    let dir = tempfile::tempdir().expect("a directory");
    let (kept_at, unkept_at) = (dir.path().join("kept"), dir.path().join("unkept"));
    std::fs::create_dir_all(&kept_at).expect("a directory");
    let kept: Grove = GroveDb::open_with_engine(&kept_at).expect("a database");
    let unkept = LigninEngine::open_keeping_nothing(&unkept_at, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the writer over no pages"));
    unkept.engine().unkept_hand_over_at(at);
    let (pages_at_first, _) = unkept.engine().unkept_pages().expect("the writer");
    let groves = [&kept, &unkept];
    let mut random = Seeded(seed.max(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    // The trees that stand, by their paths, and the keys under each.
    let mut trees: Vec<Vec<Vec<u8>>> = vec![Vec::new()];
    let mut keys: Vec<(Vec<Vec<u8>>, Vec<u8>)> = Vec::new();
    let same = |what: &str, step: u64| {
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(
            hashes[0], hashes[1],
            "the root hashes after step {step}: {what}"
        );
    };
    for step in 0..steps {
        let at = random.below(trees.len() as u64) as usize;
        let path = trees[at].clone();
        let path_of: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let key = format!("k{}", random.below(24)).into_bytes();
        let kind = random.below(kinds);
        // The four kinds of step of the first grove versions, and the
        // six of a run with more, are the last ones.
        let kind = match (kind >= kinds - last, keyed, more) {
            (true, true, _) => 24 + (kind - (kinds - last)),
            (true, false, true) => 28 + (kind - (kinds - last)),
            _ => kind,
        };
        let what = match kind {
            0..=5 => {
                let len = match random.below(8) {
                    0 => 300 + random.below(4_000) as usize,
                    _ => 1 + random.below(90) as usize,
                };
                let value: Vec<u8> = (0..len).map(|at| at as u8 ^ step as u8).collect();
                let taken = groves.map(|db| {
                    let element = Element::new_item(value.clone());
                    let put = db.insert(path_of.as_slice(), &key, element, None, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "an item at step {step}");
                let taken = taken.map(|taken| taken.is_ok());
                if taken[0] && !keys.contains(&(path.clone(), key.clone())) {
                    keys.push((path.clone(), key.clone()));
                }
                "an item"
            }
            6 | 7 if path.len() < 3 => {
                let key = format!("t{}", random.below(5)).into_bytes();
                let sum = random.below(3) == 0;
                let taken = groves.map(|db| {
                    let element = match sum {
                        true => Element::empty_sum_tree(),
                        false => Element::empty_tree(),
                    };
                    let put = db.insert(path_of.as_slice(), &key, element, None, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a tree at step {step} under {path:?}");
                let taken = taken.map(|taken| taken.is_ok());
                let mut below = path.clone();
                below.push(key.clone());
                if taken[0] && !trees.contains(&below) {
                    trees.push(below);
                    keys.push((path.clone(), key.clone()));
                }
                "a tree"
            }
            8 | 9 => {
                let options = DeleteOptions {
                    allow_deleting_non_empty_trees: true,
                    deleting_non_empty_trees_returns_error: false,
                    ..DeleteOptions::default()
                };
                let taken = groves.map(|db| {
                    let options = Some(options.clone());
                    let gone = db.delete(path_of.as_slice(), &key, options, None, version);
                    gone.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a delete at step {step}");
                "a delete"
            }
            10 if path.len() >= 2 && random.below(4) == 0 => {
                // The tree itself, with what is in it.
                let (host, name) = (&path_of[..path.len() - 1], path_of[path.len() - 1]);
                let options = DeleteOptions {
                    allow_deleting_non_empty_trees: true,
                    deleting_non_empty_trees_returns_error: false,
                    ..DeleteOptions::default()
                };
                let taken = groves.map(|db| {
                    let gone = db.delete(host, name, Some(options.clone()), None, version);
                    gone.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a delete of a tree at step {step}");
                let taken = taken.map(|taken| taken.is_ok());
                if taken[0] {
                    trees.retain(|tree| !tree.starts_with(&path));
                    keys.retain(|(under, _)| !under.starts_with(&path));
                }
                "a delete of a tree"
            }
            12 | 13 => {
                // A proof of everything in the tree, and its items.
                let mut query = Query::new_with_direction(random.below(2) == 0);
                query.insert_all();
                let limit = (random.below(3) == 0).then(|| 1 + random.below(9) as u16);
                let asked = PathQuery::new(path.clone(), SizedQuery::new(query, limit, None));
                let proofs = groves.map(|db| {
                    let proof = db.prove_query(&asked, None, version).unwrap();
                    proof.map_err(|error| error.to_string())
                });
                assert_eq!(
                    proofs[0], proofs[1],
                    "a proof at step {step} under {path:?}"
                );
                let items = groves.map(|db| {
                    let items = db.query_item_value(&asked, true, true, true, None, version);
                    items.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(items[0], items[1], "a query at step {step}");
                "a proof and a query"
            }
            14 => {
                // A batch: three items and a delete.
                let named = |at: u8| [key.as_slice(), &[b'b', at]].concat();
                let mut ops: Vec<QualifiedGroveDbOp> = (0..3u8)
                    .map(|at| {
                        let element = Element::new_item(vec![at ^ step as u8; 10 + at as usize]);
                        QualifiedGroveDbOp::insert_or_replace_op(path.clone(), named(at), element)
                    })
                    .collect();
                if keys.contains(&(path.clone(), key.clone()))
                    && !trees.iter().any(|tree| {
                        tree.len() == path.len() + 1
                            && tree.starts_with(&path)
                            && tree.last() == Some(&key)
                    })
                {
                    ops.push(QualifiedGroveDbOp::delete_op(path.clone(), key.clone()));
                }
                let taken = groves.map(|db| {
                    let applied = db.apply_batch(ops.clone(), None, None, version);
                    applied.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a batch at step {step}");
                if taken[0].is_ok() {
                    for at in 0..3u8 {
                        if !keys.contains(&(path.clone(), named(at))) {
                            keys.push((path.clone(), named(at)));
                        }
                    }
                }
                "a batch"
            }
            15 => {
                // A tree that keeps flat records, and a record appended.
                let made = groves.map(|db| {
                    let element = Element::empty_bulk_append_tree(2).expect("a tree");
                    let put = db.insert(path_of.as_slice(), b"bulk", element, None, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(made[0], made[1], "a tree of flat records at step {step}");
                same("a tree of flat records", step);
                for round in 0..1 + random.below(5) {
                    let value = vec![round as u8 ^ step as u8; 30];
                    let appended = groves.map(|db| {
                        let appended = db.bulk_append(
                            path_of.as_slice(),
                            b"bulk",
                            value.clone(),
                            None,
                            version,
                        );
                        appended.unwrap().map_err(|error| error.to_string())
                    });
                    assert_eq!(appended[0], appended[1], "an append at step {step}");
                    same("an append", step);
                }
                "appends"
            }
            16 | 17 if path.len() >= 2 => {
                // The tree moves to another key, with what is in it.
                let (host, name) = (
                    path[..path.len() - 1].to_vec(),
                    path[path.len() - 1].clone(),
                );
                let to = format!("m{}", random.below(4)).into_bytes();
                let op = QualifiedGroveDbOp::move_op(host.clone(), name.clone(), to.clone());
                let taken = groves.map(|db| {
                    let applied = db.apply_batch(vec![op.clone()], None, None, version);
                    applied.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a move at step {step}");
                if taken[0].is_ok() {
                    let mut there = host.clone();
                    there.push(to.clone());
                    for tree in trees.iter_mut().filter(|tree| tree.starts_with(&path)) {
                        tree.splice(..path.len(), there.iter().cloned());
                    }
                    for (under, _) in keys
                        .iter_mut()
                        .filter(|(under, _)| under.starts_with(&path))
                    {
                        under.splice(..path.len(), there.iter().cloned());
                    }
                    for (under, key) in keys.iter_mut() {
                        if *under == host && *key == name {
                            *key = to.clone();
                        }
                    }
                }
                "a move"
            }
            18 if !path.is_empty() => {
                // Everything in the tree goes; the tree stays.
                let options = ClearOptions {
                    check_for_subtrees: true,
                    allow_deleting_subtrees: true,
                    trying_to_clear_with_subtrees_returns_error: false,
                    ..Default::default()
                };
                let cleared = groves.map(|db| {
                    let cleared =
                        db.clear_subtree(path_of.as_slice(), Some(options.clone()), None, version);
                    cleared.map_err(|error| error.to_string())
                });
                assert_eq!(cleared[0], cleared[1], "a clear at step {step}");
                if cleared[0] == Ok(true) {
                    trees.retain(|tree| !(tree.len() > path.len() && tree.starts_with(&path)));
                    keys.retain(|(under, _)| !under.starts_with(&path));
                }
                "a clear"
            }
            20 | 21 => {
                // An item, or a tree, over a tree: the tree that was
                // under the key goes with what is in it. The tree is
                // written alone, or in a batch with an item under it.
                let children: Vec<Vec<u8>> = (trees.iter())
                    .filter(|tree| tree.len() == path.len() + 1 && tree.starts_with(&path))
                    .filter_map(|tree| tree.last().cloned())
                    .collect();
                let name = match children.is_empty() {
                    true => b"t0".to_vec(),
                    false => children[random.below(children.len() as u64) as usize].clone(),
                };
                let mut under = path.clone();
                under.push(name.clone());
                let (item, in_batch) = (kind == 20, random.below(2) == 0);
                let taken = groves.map(|db| match (item, in_batch) {
                    (true, _) | (false, false) => {
                        let element = match item {
                            true => Element::new_item(vec![step as u8; 20]),
                            false => Element::empty_tree(),
                        };
                        let options = Some(overriding.clone());
                        let put =
                            db.insert(path_of.as_slice(), &name, element, options, None, version);
                        put.unwrap().map_err(|error| error.to_string())
                    }
                    (false, true) => {
                        let tree = Element::empty_tree();
                        let below = Element::new_item(vec![step as u8; 12]);
                        let ops = vec![
                            QualifiedGroveDbOp::insert_or_replace_op(
                                path.clone(),
                                name.clone(),
                                tree,
                            ),
                            QualifiedGroveDbOp::insert_or_replace_op(
                                under.clone(),
                                b"kb".to_vec(),
                                below,
                            ),
                        ];
                        let applied = db.apply_batch(ops, None, None, version);
                        applied.unwrap().map_err(|error| error.to_string())
                    }
                });
                assert_eq!(taken[0], taken[1], "over a tree at step {step}");
                if taken[0].is_ok() {
                    trees.retain(|tree| !(tree.len() > under.len() && tree.starts_with(&under)));
                    keys.retain(|(below, _)| !below.starts_with(&under));
                    match item {
                        true => {
                            trees.retain(|tree| *tree != under);
                            if !keys.contains(&(path.clone(), name.clone())) {
                                keys.push((path.clone(), name.clone()));
                            }
                        }
                        false => {
                            if !trees.contains(&under) && under.len() <= 3 {
                                trees.push(under.clone());
                            }
                            if in_batch {
                                keys.push((under.clone(), b"kb".to_vec()));
                            }
                        }
                    }
                }
                match item {
                    true => "an item over a tree",
                    false => "a tree over a tree",
                }
            }
            22 => {
                let taken = groves.map(|db| {
                    let element = Element::new_item(vec![step as u8; 16]);
                    let options = Some(overriding.clone());
                    let put =
                        db.insert(path_of.as_slice(), b"bulk", element, options, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(
                    taken[0], taken[1],
                    "an item over a tree of flat records at step {step}"
                );
                if taken[0].is_ok() && !keys.contains(&(path.clone(), b"bulk".to_vec())) {
                    keys.push((path.clone(), b"bulk".to_vec()));
                }
                "an item over a tree of flat records"
            }
            23 if path.len() < 3 => {
                let taken = groves.map(|db| {
                    let options = Some(overriding.clone());
                    let tree = Element::empty_tree();
                    let put = db.insert(path_of.as_slice(), &key, tree, options, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a tree over an item at step {step}");
                if taken[0].is_ok() {
                    keys.retain(|(under, name)| !(*under == path && *name == key));
                    let mut made = path.clone();
                    made.push(key.clone());
                    if !trees.contains(&made) {
                        trees.push(made);
                    }
                }
                "a tree over an item"
            }
            24..=27 => {
                // Under the tree that keeps flat records: a keyed
                // child, two in one batch, the delete of one, and the
                // clear or the delete of the tree.
                let mut under = path.clone();
                under.push(b"bulk".to_vec());
                let under_of: Vec<&[u8]> = under.iter().map(Vec::as_slice).collect();
                let name = |random: &mut Seeded| format!("c{}", random.below(5)).into_bytes();
                let child = |name: &[u8], step: u64| {
                    let element = Element::new_item(vec![step as u8; 10 + step as usize % 40]);
                    QualifiedGroveDbOp::insert_or_replace_op(under.clone(), name.to_vec(), element)
                };
                let options = DeleteOptions {
                    allow_deleting_non_empty_trees: true,
                    deleting_non_empty_trees_returns_error: false,
                    ..DeleteOptions::default()
                };
                let (first, second) = (name(&mut random), name(&mut random));
                let which = random.below(4);
                let taken = groves.map(|db| match (kind, which) {
                    (24 | 25, _) => {
                        let ops = vec![child(&first, step)];
                        let applied = db.apply_batch(ops, None, None, version);
                        applied.unwrap().map_err(|error| error.to_string())
                    }
                    (26, _) => {
                        let ops = vec![child(&first, step), child(&second, step + 1)];
                        let applied = db.apply_batch(ops, None, None, version);
                        applied.unwrap().map_err(|error| error.to_string())
                    }
                    (_, 0) => {
                        let options = ClearOptions {
                            check_for_subtrees: true,
                            allow_deleting_subtrees: true,
                            trying_to_clear_with_subtrees_returns_error: false,
                            ..Default::default()
                        };
                        let cleared =
                            db.clear_subtree(under_of.as_slice(), Some(options), None, version);
                        let cleared = cleared.map_err(|error| error.to_string());
                        cleared.and_then(answered_true)
                    }
                    (_, 1) => {
                        let options = Some(options.clone());
                        let gone = db.delete(path_of.as_slice(), b"bulk", options, None, version);
                        gone.unwrap().map_err(|error| error.to_string())
                    }
                    _ => {
                        let options = Some(options.clone());
                        let gone = db.delete(under_of.as_slice(), &first, options, None, version);
                        gone.unwrap().map_err(|error| error.to_string())
                    }
                });
                assert_eq!(taken[0], taken[1], "under flat records at step {step}");
                let held = groves.map(|db| records(db, under_of.as_slice()));
                assert_eq!(
                    held[0], held[1],
                    "the records under {under:?} after step {step} (kind {kind}, {which})"
                );
                for name in [first, second] {
                    if !keys.contains(&(under.clone(), name.clone())) {
                        keys.push((under.clone(), name));
                    }
                }
                "under flat records"
            }
            28 => {
                // An item that takes backward references.
                let element =
                    Element::new_item_allowing_bidirectional_references(vec![step as u8; 12]);
                let taken = groves.map(|db| {
                    let options = Some(overriding.clone());
                    let put = db.insert(
                        path_of.as_slice(),
                        b"target",
                        element.clone(),
                        options,
                        None,
                        version,
                    );
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a target at step {step}");
                if taken[0].is_ok() && !keys.contains(&(path.clone(), b"target".to_vec())) {
                    keys.push((path.clone(), b"target".to_vec()));
                }
                "a target"
            }
            29 | 30 => {
                // A reference to it: the item is told who refers to it,
                // and its hashes stay.
                let mut to = path.clone();
                to.push(b"target".to_vec());
                let name = format!("r{}", random.below(4)).into_bytes();
                let reference = BidirectionalReference {
                    forward_reference_path: ReferencePathType::AbsolutePathReference(to),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: None,
                };
                let element = Element::BidirectionalReference(reference, None);
                let taken = groves.map(|db| {
                    let put = db.insert(
                        path_of.as_slice(),
                        &name,
                        element.clone(),
                        None,
                        None,
                        version,
                    );
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(taken[0], taken[1], "a referrer at step {step}");
                if taken[0].is_ok() && !keys.contains(&(path.clone(), name.clone())) {
                    keys.push((path.clone(), name));
                }
                "a referrer"
            }
            31 => {
                // A node that is written at the seam with no root: no
                // node links it.
                let name = format!("loose{}", random.below(3)).into_bytes();
                let taken =
                    groves.map(|db| written_at_the_seam(db, path_of.as_slice(), &name, version));
                assert_eq!(taken[0], taken[1], "a write at the seam at step {step}");
                let held = groves.map(|db| records(db, path_of.as_slice()));
                assert_eq!(
                    held[0], held[1],
                    "the records under {path:?} after step {step}"
                );
                "a write at the seam"
            }
            32 => {
                // A tree whose element hosts two Merks, and children
                // in it: each child is a node of both.
                let made = groves.map(|db| {
                    let element = Element::empty_provable_count_indexed_tree();
                    let put = db.insert(path_of.as_slice(), b"two", element, None, None, version);
                    put.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(made[0], made[1], "a tree of two Merks at step {step}");
                same("a tree of two Merks", step);
                let mut under = path_of.clone();
                under.push(b"two");
                for round in 0..1 + random.below(4) as u8 {
                    let child = Element::new_item(vec![round ^ step as u8; 5]);
                    let put = groves.map(|db| {
                        let put = db.insert_into_count_indexed_tree(
                            under.as_slice(),
                            &[round * 53],
                            child.clone(),
                            None,
                            version,
                        );
                        put.unwrap().map_err(|error| error.to_string())
                    });
                    assert_eq!(put[0], put[1], "a child in two Merks at step {step}");
                    same("a child in two Merks", step);
                }
                if made[0].is_ok() && !keys.contains(&(path.clone(), b"two".to_vec())) {
                    keys.push((path.clone(), b"two".to_vec()));
                }
                "a tree of two Merks"
            }
            33 => {
                // An element over it by a batch, whole or in parts.
                // These grove versions take out what the old tree
                // held; where the new element hosts one Merk or none,
                // a Merk of the old one is hosted no more.
                let element = match random.below(4) {
                    0 => Element::new_item(vec![step as u8; 9]),
                    1 => Element::empty_sum_tree(),
                    2 => Element::empty_bulk_append_tree(2).expect("a tree"),
                    _ => Element::empty_provable_count_indexed_tree(),
                };
                let in_parts = random.below(2) == 0;
                let op = QualifiedGroveDbOp::insert_or_replace_op(
                    path.clone(),
                    b"two".to_vec(),
                    element,
                );
                let taken = groves.map(|db| {
                    let ops = vec![op.clone()];
                    let applied = match in_parts {
                        true => {
                            let none = |_cost: &_, _left: &_| Ok(vec![]);
                            db.apply_partial_batch(ops, None, none, None, version)
                        }
                        false => db.apply_batch(ops, None, None, version),
                    };
                    applied.unwrap().map_err(|error| error.to_string())
                });
                assert_eq!(
                    taken[0], taken[1],
                    "an element over a tree of two Merks at step {step}"
                );
                if taken[0].is_ok() && !keys.contains(&(path.clone(), b"two".to_vec())) {
                    keys.push((path.clone(), b"two".to_vec()));
                }
                "an element over a tree of two Merks"
            }
            _ => {
                // Three items in one transaction.
                let taken = groves.map(|db| {
                    let transaction = db.start_transaction();
                    let mut said = Vec::new();
                    for at in 0..3u8 {
                        let key = [key.as_slice(), &[b'x', at]].concat();
                        let element = Element::new_item(vec![at; 20 + step as usize % 50]);
                        let put = db.insert(
                            path_of.as_slice(),
                            &key,
                            element,
                            None,
                            Some(&transaction),
                            version,
                        );
                        said.push(put.unwrap().map_err(|error| error.to_string()));
                    }
                    let committed = db.commit_transaction(transaction).unwrap();
                    said.push(committed.map_err(|error| error.to_string()));
                    said
                });
                assert_eq!(
                    taken[0], taken[1],
                    "a transaction at step {step} under {path:?}"
                );
                if taken[0].iter().all(Result::is_ok) {
                    for at in 0..3u8 {
                        let key = [key.as_slice(), &[b'x', at]].concat();
                        if !keys.contains(&(path.clone(), key.clone())) {
                            keys.push((path.clone(), key));
                        }
                    }
                }
                "a transaction"
            }
        };
        same(what, step);
    }
    let read = |when: &str| {
        for (path, key) in &keys {
            let path_of: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
            let got = groves.map(|db| {
                let got = db.get(path_of.as_slice(), key, None, version).unwrap();
                got.map_err(|error| error.to_string())
            });
            assert_eq!(got[0], got[1], "{when}: the read of {key:?} under {path:?}");
        }
    };
    read("at the end");
    // The commits were handed over by their size while the run went:
    // every one of them at one byte, and none where no size is set.
    let (pages, _) = unkept.engine().unkept_pages().expect("the writer");
    match at {
        usize::MAX => assert_eq!(pages, pages_at_first, "a hand-over before the end"),
        _ => assert!(pages > pages_at_first, "no hand-over at {at} bytes"),
    }
    let handed = unkept.engine().unkept_hand_over().expect("the writer");
    let handed = handed.expect("a last hand-over");
    match at {
        usize::MAX => assert!(handed, "the commits of the run were handed over before"),
        1 => assert!(!handed, "a commit was not handed over at one byte"),
        _ => {}
    }
    same("after the last hand-over", steps);
    read("after the last hand-over");
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(
        refused,
        [0, 0, 0],
        "refused over two hand-overs, and for a host"
    );
    // Where the writer says the root of the Merk under an element, it
    // is the root that the element names, and it names no Merk under
    // an element that is no tree: for every element that a walk of the
    // grove from its root comes to, but for a tree that keeps flat
    // records and what is under it.
    super::stale_looks::hosts_name_what_their_elements_have(&unkept, version, &[]);
    if more {
        let line = unkept.engine().unkept_line().unwrap_or_default();
        println!("seed {seed}, handed over at {at}: {line}");
    }
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_1() {
    at_every_size(600, 1, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_2() {
    at_every_size(600, 2, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_3() {
    at_every_size(600, 3, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_4() {
    at_every_size(600, 4, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_5() {
    at_every_size(600, 5, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_6() {
    at_every_size(250, 6, true);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_writes_over_trees_seed_9() {
    at_every_size(150, 9, true);
}
#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_1() {
    at_every_size(600, 1, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_2() {
    at_every_size(600, 2, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_3() {
    at_every_size(600, 3, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_4() {
    at_every_size(800, 4, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_5() {
    at_every_size(850, 5, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_8() {
    at_every_size(1000, 8, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_seed_18() {
    at_every_size(1320, 18, false);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_1_seed_1() {
    at_every_size_on(1, 400, 1);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_1_seed_2() {
    at_every_size_on(1, 400, 2);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_2_seed_3() {
    at_every_size_on(2, 400, 3);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_2_seed_4() {
    at_every_size_on(2, 400, 4);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_3_seed_5() {
    at_every_size_on(3, 400, 5);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_on_grove_version_3_seed_6() {
    at_every_size_on(3, 400, 6);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_referrers_and_the_seam_seed_1() {
    at_every_size_with_more(GROVE_VERSIONS.len(), 500, 1);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_referrers_and_the_seam_seed_2() {
    at_every_size_with_more(GROVE_VERSIONS.len(), 500, 2);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_referrers_and_the_seam_seed_3() {
    at_every_size_with_more(GROVE_VERSIONS.len(), 500, 3);
}

#[test]
fn the_writer_over_its_pages_answers_as_the_engine_does_with_referrers_and_the_seam_seed_4() {
    at_every_size_with_more(4, 500, 4);
}

/// The ways back of a record that no node links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Back {
    /// Its key is put anew.
    Anew,
    /// A batch of two children whose root links it, from each side,
    /// and one of three.
    Linked(&'static [&'static [u8]]),
    /// The tree is cleared.
    Cleared,
    /// The tree is deleted, and made again with a child.
    Dropped,
    /// The tree over it is moved.
    Moved,
    /// The children are deleted, one by one.
    Deleted,
}

/// A tree that keeps flat records under a tree, with three records and
/// three keyed children put one by one: the first two are records that
/// no node links. Then `back`, a child more, and at every step a
/// hand-over of the writer and the same answers, records, reads and
/// root hash on both engines.
fn way_back(number: usize, at: usize, bulk: bool, back: Back) {
    let version = &GROVE_VERSIONS[number - 1];
    let dir = tempfile::tempdir().expect("a directory");
    let (kept_at, unkept_at) = (dir.path().join("kept"), dir.path().join("unkept"));
    std::fs::create_dir_all(&kept_at).expect("a directory");
    let kept: Grove = GroveDb::open_with_engine(&kept_at).expect("a database");
    let unkept = LigninEngine::open_keeping_nothing(&unkept_at, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the writer over no pages"));
    unkept.engine().unkept_hand_over_at(at);
    let groves = [&kept, &unkept];
    let said = format!("grove version {number}, handed over at {at}, bulk {bulk}, {back:?}");
    let (parent, tree): (&[u8], &[u8]) = (b"p", b"t");
    let names: [&[u8]; 6] = [b"m", b"b", b"x", b"a", b"n", b"z"];
    let alike = |what: &str, under: &[&[u8]]| {
        let mut path = under.to_vec();
        path.push(tree);
        let held = groves.map(|db| records(db, &path));
        assert_eq!(held[0], held[1], "{said}: the records {what}");
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
        for name in names {
            let got = groves.map(|db| {
                let got = db.get(path.as_slice(), name, None, version).unwrap();
                got.map_err(|error| error.to_string())
            });
            assert_eq!(got[0], got[1], "{said}: the read of {name:?} {what}");
        }
    };
    let both = |what: &str, step: &dyn Fn(&Grove) -> Result<(), String>| {
        let ended = groves.map(step);
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
    };
    let flat = || match bulk {
        true => Element::empty_bulk_append_tree(2).expect("a tree"),
        false => Element::empty_mmr_tree(),
    };
    let child = |under: &[&[u8]], named: &[&[u8]], value: &[u8]| {
        let mut path: Vec<Vec<u8>> = under.iter().map(|part| part.to_vec()).collect();
        path.push(tree.to_vec());
        let ops: Vec<QualifiedGroveDbOp> = (named.iter())
            .map(|name| {
                let element = Element::new_item(value.to_vec());
                QualifiedGroveDbOp::insert_or_replace_op(path.clone(), name.to_vec(), element)
            })
            .collect();
        move |db: &Grove| {
            let made = db.apply_batch(ops.clone(), None, None, version).unwrap();
            made.map_err(|error| error.to_string())
        }
    };
    let root: [&[u8]; 0] = [];
    let under: &[&[u8]] = &[parent];
    both("the tree over it", &|db| {
        let put = db.insert(&root, parent, Element::empty_tree(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    both("the tree", &|db| {
        let put = db.insert(under, tree, flat(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    for value in 1..=3u8 {
        both("a record", &|db| match bulk {
            true => {
                let appended = db.bulk_append(under, tree, vec![value; 24], None, version);
                appended
                    .unwrap()
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }
            false => {
                let appended = db.mmr_tree_append(under, tree, vec![value; 24], None, version);
                appended
                    .unwrap()
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }
        });
    }
    // Each child after the first leaves the one before as a record
    // that no node links, which the hand-over states as a flat record.
    // A cursor of the writer's grove that was opened before shows what
    // it showed before: the records of its own view.
    // The cursor of the second child is one of a transaction that
    // writes and reads the newest view before the cursor goes on.
    for (at, name) in [&b"m"[..], b"b", b"x"].into_iter().enumerate() {
        let path = [parent, tree];
        let before = records(&unkept, &path);
        let held = records_around(&unkept, &path, at == 1, || {
            both("a keyed child", &child(under, &[name], b"a keyed child"));
        });
        assert_eq!(
            held, before,
            "{said}: a cursor that was opened before the child {name:?}"
        );
    }
    alike("after the children", under);
    let delete = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..DeleteOptions::default()
    };
    let moved: &[&[u8]] = &[b"q"];
    let mut now = under;
    match back {
        Back::Anew => both(
            "its key put anew",
            &child(under, &[b"m"], b"put anew, and longer"),
        ),
        Back::Linked(named) => both(
            "a batch that links it",
            &child(under, named, b"in one batch"),
        ),
        Back::Cleared => {
            let options = ClearOptions {
                check_for_subtrees: true,
                allow_deleting_subtrees: true,
                trying_to_clear_with_subtrees_returns_error: false,
                ..Default::default()
            };
            both("the tree cleared", &|db| {
                let path = [parent, tree];
                let cleared = db.clear_subtree(&path, Some(options.clone()), None, version);
                let cleared = cleared.map_err(|error| error.to_string());
                cleared.and_then(answered_true)
            });
        }
        Back::Dropped => {
            both("the tree deleted", &|db| {
                let gone = db.delete(under, tree, Some(delete.clone()), None, version);
                gone.unwrap().map_err(|error| error.to_string())
            });
            alike("after the delete of the tree", under);
            both("the tree again", &|db| {
                let put = db.insert(under, tree, flat(), None, None, version);
                put.unwrap().map_err(|error| error.to_string())
            });
            both(
                "a child of the tree made again",
                &child(under, &[b"n"], b"of the new tree"),
            );
        }
        Back::Moved => {
            let op = QualifiedGroveDbOp::move_op(Vec::new(), parent.to_vec(), b"q".to_vec());
            let mut went = false;
            both("the tree over it moved", &|db| {
                let applied = db
                    .apply_batch(vec![op.clone()], None, None, version)
                    .unwrap();
                applied.map_err(|error| error.to_string())
            });
            // The first grove versions take no move: the tree stays.
            for db in groves {
                went |= db.get(&root, b"q", None, version).unwrap().is_ok();
            }
            if went {
                now = moved;
            }
            alike("after the move", now);
            both(
                "a child after the move",
                &child(now, &[b"n"], b"after the move"),
            );
        }
        Back::Deleted => {
            for name in [&b"m"[..], b"x", b"b"] {
                both("a keyed child deleted", &|db| {
                    let path = [parent, tree];
                    let gone = db.delete(&path, name, Some(delete.clone()), None, version);
                    gone.unwrap().map_err(|error| error.to_string())
                });
                alike("after a delete", under);
            }
        }
    }
    alike("after its way back", now);
    both("a child at the end", &child(now, &[b"a"], b"at the end"));
    alike("at the end", now);
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

/// Every way back, at every size, under both kinds of tree that keep
/// flat records and take a keyed child.
fn ways_back_on(number: usize) {
    let backs = [
        Back::Anew,
        Back::Linked(&[b"a", b"m"]),
        Back::Linked(&[b"m", b"z"]),
        Back::Linked(&[b"a", b"m", b"z"]),
        Back::Cleared,
        Back::Dropped,
        Back::Moved,
        Back::Deleted,
    ];
    for at in SIZES {
        for bulk in [false, true] {
            for back in backs {
                way_back(number, at, bulk, back);
            }
        }
    }
}

#[test]
fn a_record_that_no_node_links_goes_its_ways_back_as_on_the_engine_on_grove_version_1() {
    ways_back_on(1);
}

#[test]
fn a_record_that_no_node_links_goes_its_ways_back_as_on_the_engine_on_grove_version_2() {
    ways_back_on(2);
}

#[test]
fn a_record_that_no_node_links_goes_its_ways_back_as_on_the_engine_on_grove_version_3() {
    ways_back_on(3);
}

/// A tree that keeps flat records under a tree, and in it a tree as a
/// keyed child, with `with_an_item` put with an item under it by one
/// batch. Then keyed children beside it, one by one and two in a
/// batch, the delete of the child tree, and a keyed child again: at
/// every step a hand-over of the writer, and the same answers, records,
/// reads and root hash on both engines.
///
/// The Merk of the children is opened with no root, so a keyed child
/// that is put beside the tree would leave the tree as a record that no
/// node links, and such a record hosts nothing: where the tree holds an
/// item, both engines refuse the put, with one text.
fn child_tree(number: usize, at: usize, bulk: bool, with_an_item: bool) {
    let version = &GROVE_VERSIONS[number - 1];
    let dir = tempfile::tempdir().expect("a directory");
    let (kept_at, unkept_at) = (dir.path().join("kept"), dir.path().join("unkept"));
    std::fs::create_dir_all(&kept_at).expect("a directory");
    let kept: Grove = GroveDb::open_with_engine(&kept_at).expect("a database");
    let unkept = LigninEngine::open_keeping_nothing(&unkept_at, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the writer over no pages"));
    unkept.engine().unkept_hand_over_at(at);
    let groves = [&kept, &unkept];
    let said = format!(
        "grove version {number}, handed over at {at}, bulk {bulk}, with an item {with_an_item}"
    );
    let (parent, tree, inner): (&[u8], &[u8], &[u8]) = (b"p", b"t", b"m");
    let names: [&[u8]; 5] = [b"a", b"b", b"m", b"x", b"z"];
    let alike = |what: &str| {
        let path = [parent, tree];
        let held = groves.map(|db| records(db, &path));
        assert_eq!(held[0], held[1], "{said}: the records {what}");
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
        for name in names {
            let got = groves.map(|db| {
                let got = db.get(&path, name, None, version).unwrap();
                got.map_err(|error| error.to_string())
            });
            assert_eq!(got[0], got[1], "{said}: the read of {name:?} {what}");
        }
        let below = [parent, tree, inner];
        let got = groves.map(|db| {
            let got = db.get(&below, b"y", None, version).unwrap();
            got.map_err(|error| error.to_string())
        });
        assert_eq!(
            got[0], got[1],
            "{said}: the read under the child tree {what}"
        );
    };
    let both = |what: &str, step: &dyn Fn(&Grove) -> Result<(), String>| {
        let ended = groves.map(step);
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        alike(&format!("after {what}"));
        let [ended, _] = ended;
        ended
    };
    let flat = || match bulk {
        true => Element::empty_bulk_append_tree(2).expect("a tree"),
        false => Element::empty_mmr_tree(),
    };
    let path = || vec![parent.to_vec(), tree.to_vec()];
    let children = |named: &[&[u8]]| {
        let ops: Vec<QualifiedGroveDbOp> = (named.iter())
            .map(|name| {
                let element = Element::new_item(b"a keyed child".to_vec());
                QualifiedGroveDbOp::insert_or_replace_op(path(), name.to_vec(), element)
            })
            .collect();
        move |db: &Grove| {
            let made = db.apply_batch(ops.clone(), None, None, version).unwrap();
            made.map_err(|error| error.to_string())
        }
    };
    let root: [&[u8]; 0] = [];
    let under: &[&[u8]] = &[parent];
    let taken = |ended: Result<(), String>, what: &str| {
        ended.unwrap_or_else(|error| panic!("{said}: {what} is refused: {error}"));
    };
    let put = both("the tree over it", &|db| {
        let put = db.insert(&root, parent, Element::empty_tree(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    taken(put, "the tree over it");
    let put = both("the tree", &|db| {
        let put = db.insert(under, tree, flat(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    taken(put, "the tree");
    let put = both("the child tree", &|db| {
        let mut ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
            path(),
            inner.to_vec(),
            Element::empty_tree(),
        )];
        if with_an_item {
            let mut below = path();
            below.push(inner.to_vec());
            let item = Element::new_item(b"under the child tree".to_vec());
            ops.push(QualifiedGroveDbOp::insert_or_replace_op(
                below,
                b"y".to_vec(),
                item,
            ));
        }
        let made = db.apply_batch(ops, None, None, version).unwrap();
        made.map_err(|error| error.to_string())
    });
    taken(put, "the child tree");
    let mut refused = 0;
    for named in [&[&b"a"[..]][..], &[b"z"], &[b"b", b"x"], &[b"a"]] {
        let what = format!("the keyed children {named:?} beside the child tree");
        match both(&what, &children(named)) {
            Ok(()) => {}
            Err(error) => {
                assert!(error.contains("hosts a Merk"), "{said}: {what}: {error}");
                refused += 1;
            }
        }
    }
    if with_an_item {
        assert_eq!(
            refused, 4,
            "{said}: the puts beside a tree that holds an item"
        );
    }
    let delete = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..DeleteOptions::default()
    };
    let _ = both("the child tree deleted", &|db| {
        let path = [parent, tree];
        let gone = db.delete(&path, inner, Some(delete.clone()), None, version);
        gone.unwrap().map_err(|error| error.to_string())
    });
    for named in [&[&b"a"[..]][..], &[b"x", b"z"]] {
        let _ = both("keyed children at the end", &children(named));
    }
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

fn child_trees_on(number: usize) {
    for at in SIZES {
        for bulk in [false, true] {
            for with_an_item in [true, false] {
                child_tree(number, at, bulk, with_an_item);
            }
        }
    }
}

#[test]
fn a_put_that_would_leave_a_child_tree_unlinked_is_answered_as_on_the_engine_on_grove_version_1() {
    child_trees_on(1);
}

#[test]
fn a_put_that_would_leave_a_child_tree_unlinked_is_answered_as_on_the_engine_on_grove_version_2() {
    child_trees_on(2);
}

#[test]
fn a_put_that_would_leave_a_child_tree_unlinked_is_answered_as_on_the_engine_on_grove_version_3() {
    child_trees_on(3);
}

/// The two groves of a directed test: one on the engine, and one on the
/// writer that keeps nothing, which hands over at `at` bytes of groups.
fn two_groves(at: usize) -> (tempfile::TempDir, Grove, Grove) {
    let dir = tempfile::tempdir().expect("a directory");
    let (kept_at, unkept_at) = (dir.path().join("kept"), dir.path().join("unkept"));
    std::fs::create_dir_all(&kept_at).expect("a directory");
    let kept: Grove = GroveDb::open_with_engine(&kept_at).expect("a database");
    let unkept = LigninEngine::open_keeping_nothing(&unkept_at, &Options::default());
    let unkept: Grove = GroveDb::from_engine(unkept.expect("the writer over no pages"));
    unkept.engine().unkept_hand_over_at(at);
    (dir, kept, unkept)
}

/// Two trees under one tree are swapped by two moves in one batch: one
/// that holds an item, whose Merk the pages have, and one that holds
/// nothing. The node under each key stays a node, and the Merk of the
/// first is hosted by the node of the second from then on: the node
/// that hosted it hosts nothing. With `back` they are swapped back by
/// a second batch before a hand-over is asked for. Then an item goes
/// under each key. At every step the same answers, reads and root hash
/// on both engines.
fn swapped(number: usize, at: usize, back: bool) {
    let version = &GROVE_VERSIONS[number - 1];
    let (_dir, kept, unkept) = two_groves(at);
    let groves = [&kept, &unkept];
    let said = format!("grove version {number}, handed over at {at}, swapped back {back}");
    let (parent, full, empty): (&[u8], &[u8], &[u8]) = (b"p", b"full", b"empty");
    let alike = |what: &str| {
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
        for tree in [full, empty] {
            for name in [&b"r"[..], b"s"] {
                let path = [parent, tree];
                let got = groves.map(|db| {
                    let got = db.get(&path, name, None, version).unwrap();
                    got.map_err(|error| error.to_string())
                });
                assert_eq!(
                    got[0], got[1],
                    "{said}: the read of {name:?} under {tree:?} {what}"
                );
            }
        }
    };
    let both = |what: &str, hand: bool, step: &dyn Fn(&Grove) -> Result<(), String>| {
        let ended = groves.map(step);
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        if hand {
            let handed = unkept.engine().unkept_hand_over().expect("the writer");
            handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        }
        alike(&format!("after {what}"));
        let [ended, _] = ended;
        ended
    };
    let taken = |ended: Result<(), String>, what: &str| {
        ended.unwrap_or_else(|error| panic!("{said}: {what} is refused: {error}"));
    };
    let root: [&[u8]; 0] = [];
    let under: &[&[u8]] = &[parent];
    let put = both("the tree over them", true, &|db| {
        let put = db.insert(&root, parent, Element::empty_tree(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    taken(put, "the tree over them");
    for tree in [full, empty] {
        let put = both("a tree", true, &|db| {
            let put = db.insert(under, tree, Element::empty_tree(), None, None, version);
            put.unwrap().map_err(|error| error.to_string())
        });
        taken(put, "a tree");
    }
    let item = |tree: &'static [u8], name: &'static [u8]| {
        move |db: &Grove| {
            let path = [parent, tree];
            let element = Element::new_item(name.repeat(9));
            let put = db.insert(&path, name, element, None, None, version);
            put.unwrap().map_err(|error| error.to_string())
        }
    };
    let put = both("an item in the first tree", true, &item(b"full", b"r"));
    taken(put, "an item in the first tree");
    let swap = |db: &Grove| {
        let host = vec![parent.to_vec()];
        let ops = vec![
            QualifiedGroveDbOp::move_op(host.clone(), full.to_vec(), empty.to_vec()),
            QualifiedGroveDbOp::move_op(host, empty.to_vec(), full.to_vec()),
        ];
        let applied = db.apply_batch(ops, None, None, version).unwrap();
        applied.map_err(|error| error.to_string())
    };
    let went = both("the two trees swapped", !back, &swap);
    // The test is of a swap that the engine takes.
    taken(went, "the swap");
    if back {
        let went = both("the two trees swapped back", true, &swap);
        taken(went, "the swap back");
    }
    let put = both("an item under the first key", true, &item(b"full", b"s"));
    taken(put, "an item under the first key");
    let put = both("an item under the second key", true, &item(b"empty", b"s"));
    taken(put, "an item under the second key");
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

#[test]
fn two_trees_swapped_by_two_moves_in_one_batch_are_handed_over_as_on_the_engine() {
    for number in [GROVE_VERSIONS.len() - 1, GROVE_VERSIONS.len()] {
        for at in SIZES {
            for back in [false, true] {
                swapped(number, at, back);
            }
        }
    }
}

/// A tree `in` under the tree `full`, with one record that no node
/// links, written at the seam with no root, and an item beside it in
/// `full`. `full` is moved to another key: `in` has no root, the move
/// names nothing of it, and it is let go with its record. Nothing
/// drains the pages. Then a tree is made again under the old key, and
/// a tree `in` in it. Under the old path nothing of the old record is
/// read: not by a get of its key, not by a query of the tree, not by
/// the cursor of the engine, which also shows the records that no node
/// links, and an item put under the same key is the one that is read
/// from then on. Under the path that the move brought `full` to, the
/// record is not read either. At every step the same answers, reads
/// and root hash on both engines, and no refusal.
fn made_again_where_a_move_let_a_tree_go(number: usize, at: usize) {
    let version = &GROVE_VERSIONS[number - 1];
    let (_dir, kept, unkept) = two_groves(at);
    let groves = [&kept, &unkept];
    let said = format!("grove version {number}, handed over at {at}");
    let (parent, full, moved, inner): (&[u8], &[u8], &[u8], &[u8]) =
        (b"p", b"full", b"moved", b"in");
    let (loose, beside): (&[u8], &[u8]) = (b"loose", b"r");
    let old: [&[u8]; 3] = [parent, full, inner];
    let new: [&[u8]; 3] = [parent, moved, inner];
    let alike = |what: &str| {
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
        for path in [&old, &new] {
            let got = groves.map(|db| {
                let got = db.get(path.as_slice(), loose, None, version).unwrap();
                got.map_err(|error| error.to_string())
            });
            assert_eq!(got[0], got[1], "{said}: the read under {path:?} {what}");
        }
    };
    let both = |what: &str, step: &dyn Fn(&Grove) -> Result<(), String>| {
        let ended = groves.map(step);
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        alike(&format!("after {what}"));
        let [ended, _] = ended;
        ended.unwrap_or_else(|error| panic!("{said}: {what} is refused: {error}"));
    };
    let tree = |under: &'static [&'static [u8]], name: &'static [u8]| {
        move |db: &Grove| {
            let put = db.insert(under, name, Element::empty_tree(), None, None, version);
            put.unwrap().map_err(|error| error.to_string())
        }
    };
    let item = |under: &'static [&'static [u8]], name: &'static [u8], value: u8| {
        move |db: &Grove| {
            let element = Element::new_item(vec![value; 9]);
            let put = db.insert(under, name, element, None, None, version);
            put.unwrap().map_err(|error| error.to_string())
        }
    };
    both("the tree over them", &tree(&[], b"p"));
    both("the tree that moves", &tree(&[b"p"], b"full"));
    both("an item in it", &item(&[b"p", b"full"], b"r", 1));
    both("the tree in it", &tree(&[b"p", b"full"], b"in"));
    both("a record that no node links", &|db| {
        written_at_the_seam(db, old.as_slice(), loose, version)
    });
    let held = groves.map(|db| records(db, old.as_slice()));
    assert_eq!(held[0], held[1], "{said}: the records before the move");
    assert_eq!(held[0].len(), 1, "{said}: the record is there");
    both("the move", &|db| {
        let op = QualifiedGroveDbOp::move_op(vec![parent.to_vec()], full.to_vec(), moved.to_vec());
        let applied = db.apply_batch(vec![op], None, None, version).unwrap();
        applied.map_err(|error| error.to_string())
    });
    both("the tree under the old key again", &tree(&[b"p"], b"full"));
    both("the tree in it again", &tree(&[b"p", b"full"], b"in"));
    // Nothing of the old record under the old path, nor under the new.
    for path in [&old, &new] {
        let held = groves.map(|db| records(db, path.as_slice()));
        assert_eq!(held[0], held[1], "{said}: the records under {path:?}");
        assert!(
            held[1].is_empty(),
            "{said}: a record under {path:?}: {held:?}"
        );
        let got = unkept.get(path.as_slice(), loose, None, version).unwrap();
        assert!(
            got.is_err(),
            "{said}: the old record is read under {path:?}"
        );
    }
    let mut query = Query::new();
    query.insert_all();
    let asked = PathQuery::new(
        old.iter().map(|name| name.to_vec()).collect(),
        SizedQuery::new(query, None, None),
    );
    let items = groves.map(|db| {
        let items = db.query_item_value(&asked, true, true, true, None, version);
        items.unwrap().map_err(|error| error.to_string())
    });
    assert_eq!(
        items[0], items[1],
        "{said}: the query of the tree that was made again"
    );
    let proofs = groves.map(|db| {
        let proof = db.prove_query(&asked, None, version).unwrap();
        proof.map_err(|error| error.to_string())
    });
    assert_eq!(
        proofs[0], proofs[1],
        "{said}: the proof of the tree that was made again"
    );
    // An item under the key of the old record is what is read there.
    both(
        "an item under the key of the record",
        &item(&[b"p", b"full", b"in"], b"loose", 7),
    );
    let got = unkept.get(old.as_slice(), loose, None, version).unwrap();
    assert_eq!(got.ok(), Some(Element::new_item(vec![7; 9])), "{said}");
    let held = groves.map(|db| records(db, old.as_slice()));
    assert_eq!(held[0], held[1], "{said}: the records at the end");
    assert_eq!(held[1].len(), 1, "{said}: one record, the item");
    let _ = beside;
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

#[test]
fn a_tree_made_again_where_a_move_let_one_go_reads_nothing_of_its_record_as_on_the_engine() {
    for number in [GROVE_VERSIONS.len() - 1, GROVE_VERSIONS.len()] {
        for at in SIZES {
            made_again_where_a_move_let_a_tree_go(number, at);
        }
    }
}

/// One transaction under a tree, on a grove version that takes a keyed
/// child under a tree that keeps flat records: such a tree; by a batch
/// a tree as its keyed child, with an item below it; the delete of the
/// tree by a batch, which leaves what is entered below the child; the
/// tree again; an item under the key that the child tree had; a record;
/// the commit. The Merk of the child is below a tree that left, and
/// nothing hosts it: the item under its host's key does not. Then a
/// keyed child more. The same answers, records, reads and root hash on
/// both engines, and a hand-over after the commit and at the end.
///
/// With `apart` the child tree and the item below it are committed by
/// a transaction of their own before the delete: the Merk of the child
/// is then of an earlier commit of the group, or of the pages, when
/// the tree over it leaves.
fn left_child(number: usize, at: usize, bulk: bool, apart: bool) {
    let version = &GROVE_VERSIONS[number - 1];
    let (_dir, kept, unkept) = two_groves(at);
    let groves = [&kept, &unkept];
    let said = format!("grove version {number}, handed over at {at}, bulk {bulk}, apart {apart}");
    let (parent, tree, inner): (&[u8], &[u8], &[u8]) = (b"p", b"t", b"m");
    let root: [&[u8]; 0] = [];
    let under: &[&[u8]] = &[parent];
    let alike = |what: &str| {
        let path = [parent, tree];
        let held = groves.map(|db| records(db, &path));
        assert_eq!(held[0], held[1], "{said}: the records {what}");
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
        for name in [inner, b"n"] {
            let got = groves.map(|db| {
                let got = db.get(&path, name, None, version).unwrap();
                got.map_err(|error| error.to_string())
            });
            assert_eq!(got[0], got[1], "{said}: the read of {name:?} {what}");
        }
        let below = [parent, tree, inner];
        let got = groves.map(|db| {
            let got = db.get(&below, b"below", None, version).unwrap();
            got.map_err(|error| error.to_string())
        });
        assert_eq!(got[0], got[1], "{said}: the read below the child {what}");
    };
    let hand_over = |what: &str| {
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        alike(&format!("after {what}"));
    };
    let flat = || match bulk {
        true => Element::empty_bulk_append_tree(2).expect("a tree"),
        false => Element::empty_mmr_tree(),
    };
    let path = || vec![parent.to_vec(), tree.to_vec()];
    let put = groves.map(|db| {
        let put = db.insert(&root, parent, Element::empty_tree(), None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    assert_eq!(put[0], put[1], "{said}: the tree over it");
    hand_over("the tree over it");
    let answers = groves.map(|db| {
        let transaction = db.start_transaction();
        let said = |ended: Result<(), crate::Error>| ended.map_err(|error| error.to_string());
        let mut answers = Vec::new();
        let put = db.insert(under, tree, flat(), None, Some(&transaction), version);
        answers.push(said(put.unwrap()));
        let mut below = path();
        below.push(inner.to_vec());
        let ops = vec![
            QualifiedGroveDbOp::insert_or_replace_op(path(), inner.to_vec(), Element::empty_tree()),
            QualifiedGroveDbOp::insert_or_replace_op(
                below,
                b"below".to_vec(),
                Element::new_item(b"below the child tree".to_vec()),
            ),
        ];
        let made = db.apply_batch(ops, None, Some(&transaction), version);
        answers.push(said(made.unwrap()));
        let transaction = match apart {
            true => {
                answers.push(said(db.commit_transaction(transaction).unwrap()));
                db.start_transaction()
            }
            false => transaction,
        };
        let ops = vec![QualifiedGroveDbOp::delete_op(
            vec![parent.to_vec()],
            tree.to_vec(),
        )];
        let gone = db.apply_batch(ops, None, Some(&transaction), version);
        answers.push(said(gone.unwrap()));
        let put = db.insert(under, tree, flat(), None, Some(&transaction), version);
        answers.push(said(put.unwrap()));
        let path = [parent, tree];
        let element = Element::new_item(b"where the child tree was".to_vec());
        let put = db.insert(&path, inner, element, None, Some(&transaction), version);
        answers.push(said(put.unwrap()));
        let value = vec![7; 24];
        let appended = match bulk {
            true => {
                let appended = db.bulk_append(under, tree, value, Some(&transaction), version);
                appended.unwrap().map(|_| ())
            }
            false => {
                let appended = db.mmr_tree_append(under, tree, value, Some(&transaction), version);
                appended.unwrap().map(|_| ())
            }
        };
        answers.push(said(appended));
        answers.push(said(db.commit_transaction(transaction).unwrap()));
        answers
    });
    assert_eq!(answers[0], answers[1], "{said}: the transaction");
    // The test is of a transaction that the engine takes whole.
    for (at, answer) in answers[0].iter().enumerate() {
        assert!(
            answer.is_ok(),
            "{said}: step {at} of the transaction: {answer:?}"
        );
    }
    hand_over("the transaction");
    let put = groves.map(|db| {
        let path = [parent, tree];
        let element = Element::new_item(b"a keyed child more".to_vec());
        let put = db.insert(&path, b"n", element, None, None, version);
        put.unwrap().map_err(|error| error.to_string())
    });
    assert_eq!(put[0], put[1], "{said}: a keyed child more");
    hand_over("a keyed child more");
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

#[test]
fn a_tree_deleted_with_a_child_tree_below_it_and_made_again_is_handed_over_as_on_the_engine() {
    for number in 1..=3 {
        for at in SIZES {
            for (bulk, apart) in [(false, false), (true, false), (false, true), (true, true)] {
                left_child(number, at, bulk, apart);
            }
        }
    }
}

/// A transaction makes the first append to a tree that keeps flat
/// records, which enters the subtree of that tree. Beside it a record
/// of the auxiliary column is put, a commit of its own, and that commit
/// is handed over. Then the transaction commits: over other pages than
/// it read, of which it never asked what they hold under the prefix it
/// entered. The same answers, records and root hash on both engines,
/// and a hand-over after the commit and at the end.
///
/// With `two` a pending flat drop is drained beside the transaction as
/// well, before the record is put: two commits. A writer that hands
/// each of them over by itself then makes two hand-overs beside the
/// transaction, and refuses its commit by name where the transaction
/// holds nodes that it read before them. That refusal is counted, the
/// engine takes the commit, and the two groves are compared no
/// further: the answer says whether it came.
fn appended_behind_a_hand_over(number: usize, at: usize, bulk: bool, two: bool) -> bool {
    let version = &GROVE_VERSIONS[number - 1];
    let (_dir, kept, unkept) = two_groves(at);
    let groves = [&kept, &unkept];
    let said = format!(
        "grove version {number}, handed over at {at}, bulk {bulk}, two commits beside {two}"
    );
    let (parent, dropped, tree): (&[u8], &[u8], &[u8]) = (b"p", b"d", b"t");
    let root: [&[u8]; 0] = [];
    let under: &[&[u8]] = &[parent];
    let text = |ended: Result<(), crate::Error>| ended.map_err(|error| error.to_string());
    let alike = |what: &str| {
        let path = [parent, tree];
        let held = groves.map(|db| records(db, &path));
        assert_eq!(held[0], held[1], "{said}: the records {what}");
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes {what}");
    };
    let hand_over = |what: &str| {
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        alike(&format!("after {what}"));
    };
    let both = |what: &str, step: &dyn Fn(&Grove) -> Result<(), crate::Error>| {
        let ended = groves.map(|db| text(step(db)));
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        let [ended, _] = ended;
        ended
    };
    let flat = || match bulk {
        true => Element::empty_bulk_append_tree(2).expect("a tree"),
        false => Element::empty_mmr_tree(),
    };
    let append = |db: &Grove, transaction: Option<&crate::Transaction<'_, LigninEngine>>| {
        let value = vec![7; 24];
        match bulk {
            true => {
                let appended = db.bulk_append(under, tree, value, transaction, version);
                appended.unwrap().map(|_| ())
            }
            false => {
                let appended = db.mmr_tree_append(under, tree, value, transaction, version);
                appended.unwrap().map(|_| ())
            }
        }
    };
    let made = both("the tree over them", &|db| {
        let put = db.insert(&root, parent, Element::empty_tree(), None, None, version);
        put.unwrap()
    });
    made.unwrap_or_else(|error| panic!("{said}: the tree over them: {error}"));
    for (key, element) in [(dropped, Element::empty_tree()), (tree, flat())] {
        let made = both("a tree", &|db| {
            let put = db.insert(under, key, element.clone(), None, None, version);
            put.unwrap()
        });
        made.unwrap_or_else(|error| panic!("{said}: a tree: {error}"));
    }
    hand_over("the trees");
    if two {
        // A flat drop in a transaction leaves its record pending.
        let _ = both("a flat drop", &|db| {
            let transaction = db.start_transaction();
            let unchecked = BackwardsReferences::DontCheck;
            let drop = db.drop_flat_subtree(under, dropped, unchecked, Some(&transaction), version);
            drop.unwrap()?;
            db.commit_transaction(transaction).unwrap()
        });
        alike("after a flat drop");
    }
    let transactions = groves.map(|db| db.start_transaction());
    let appended = [0, 1].map(|at| text(append(groves[at], Some(&transactions[at]))));
    assert_eq!(appended[0], appended[1], "{said}: the append");
    // The test is of an append that the engine takes.
    let [appended, _] = appended;
    appended.unwrap_or_else(|error| panic!("{said}: the append: {error}"));
    if two {
        let drained = groves.map(|db| {
            let report = db.flush_pending_prefix_drops(version);
            report.map_err(|error| error.to_string())
        });
        assert_eq!(drained[0], drained[1], "{said}: the drain beside");
    }
    let put = both("a record beside", &|db| {
        db.put_aux(b"beside", b"a record", None, None).unwrap()
    });
    put.unwrap_or_else(|error| panic!("{said}: a record beside: {error}"));
    let handed = unkept.engine().unkept_hand_over().expect("the writer");
    handed.unwrap_or_else(|error| panic!("{said}: the hand-over beside: {error:?}"));
    let [of_kept, of_unkept] = transactions;
    let committed = [
        text(kept.commit_transaction(of_kept).unwrap()),
        text(unkept.commit_transaction(of_unkept).unwrap()),
    ];
    let over_two = "the transaction holds nodes that it read before the last two hand-overs";
    if let [Ok(()), Err(refusal)] = &committed
        && two
        && refusal.contains(over_two)
    {
        let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
        assert_eq!(refused, [1, 0, 0], "{said}: refused");
        return true;
    }
    assert_eq!(committed[0], committed[1], "{said}: the commit");
    // The test is of a commit that the engine takes.
    let [committed, _] = committed;
    committed.unwrap_or_else(|error| panic!("{said}: the commit: {error}"));
    hand_over("the commit");
    let more = both("an append more", &|db| append(db, None));
    more.unwrap_or_else(|error| panic!("{said}: an append more: {error}"));
    hand_over("an append more");
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
    false
}

#[test]
fn a_first_append_is_committed_behind_a_hand_over_of_a_commit_beside_it_as_on_the_engine() {
    for number in 1..=GROVE_VERSIONS.len() {
        for at in SIZES {
            for bulk in [false, true] {
                let refused = appended_behind_a_hand_over(number, at, bulk, false);
                assert!(!refused, "grove version {number}, at {at}, bulk {bulk}");
            }
        }
    }
}

/// Two commits beside the transaction of a first append
/// ([`appended_behind_a_hand_over`]): where the writer hands over at
/// one byte of groups or at 300, each of them is handed over by
/// itself. On the fourth and the fifth grove version the writer then
/// refuses the commit of the transaction, which holds nodes that it
/// read before the two hand-overs: by name and counted, where the
/// engine takes it. On the first three grove versions, and at the
/// larger sizes, where the two are handed over as one, the commit is
/// taken as on the engine.
#[test]
fn a_first_append_behind_two_hand_overs_beside_it_is_refused_by_name_where_it_holds_nodes() {
    let mut refused = Vec::new();
    for number in 1..=GROVE_VERSIONS.len() {
        for at in SIZES {
            for bulk in [false, true] {
                if appended_behind_a_hand_over(number, at, bulk, true) {
                    refused.push((number, at, bulk));
                }
            }
        }
    }
    let expected: Vec<(usize, usize, bool)> = [4, 5]
        .into_iter()
        .flat_map(|number| [1, 300].map(|at| [(number, at, false), (number, at, true)]))
        .flatten()
        .collect();
    assert_eq!(refused, expected);
}

/// An indexed tree with two children, whose element hosts three Merks,
/// is dropped flat, and its drop is drained. The drain deletes what is
/// under each prefix of the tree by a commit of its own, the first of
/// them while the Merks behind it are entered still. The node that
/// hosted them left with the drop: no record names a Merk behind a
/// place that holds none, and the writer refuses none of those
/// commits. With `in_a_transaction` the drop is a transaction's, and
/// the drain a call behind its commit. Then an indexed tree under the
/// key again, with a child. The same answers and root hash on both
/// engines at every step, and a hand-over of the writer after each.
fn drained_indexed_tree(at: usize, in_a_transaction: bool) {
    use super::indexed::{Indexed, SumAndAverage};
    let version = GroveVersion::latest();
    let (_dir, kept, unkept) = two_groves(at);
    let groves = [&kept, &unkept];
    let said = format!("handed over at {at}, the drop in a transaction {in_a_transaction}");
    let root: [&[u8]; 0] = [];
    let (name, top): (&[u8], &[&[u8]]) = (b"top", &[b"top"]);
    let text = |ended: Result<(), crate::Error>| ended.map_err(|error| error.to_string());
    let hand_over = |what: &str| {
        let handed = unkept.engine().unkept_hand_over().expect("the writer");
        handed.unwrap_or_else(|error| panic!("{said}: the hand-over after {what}: {error:?}"));
        let hashes = groves.map(|db| db.root_hash(None, version).unwrap().expect("a root hash"));
        assert_eq!(hashes[0], hashes[1], "{said}: the root hashes after {what}");
    };
    // Every step is one that both engines take.
    let both = |what: &str, step: &dyn Fn(&Grove) -> Result<(), crate::Error>| {
        let ended = groves.map(|db| text(step(db)));
        assert_eq!(ended[0], ended[1], "{said}: {what}");
        let [ended, _] = ended;
        ended.unwrap_or_else(|error| panic!("{said}: {what}: {error}"));
    };
    let made = |what: &str, children: &[(&[u8], usize)]| {
        both(what, &|db| {
            let put = db.insert(&root, name, SumAndAverage::empty(), None, None, version);
            put.unwrap()
        });
        for (child, sum) in children {
            both("a child", &|db| {
                let leaf = SumAndAverage::leaf(*sum);
                SumAndAverage::insert(db, top, child, leaf, None, version).unwrap()
            });
        }
    };
    made("an indexed tree", &[(b"one", 1), (b"two", 2)]);
    hand_over("the tree and its children");
    both("the flat drop", &|db| {
        let unchecked = BackwardsReferences::DontCheck;
        match in_a_transaction {
            true => {
                let transaction = db.start_transaction();
                let drop =
                    db.drop_flat_subtree(&root, name, unchecked, Some(&transaction), version);
                drop.unwrap()?;
                db.commit_transaction(transaction).unwrap()
            }
            false => {
                let drop = db.drop_flat_subtree(&root, name, unchecked, None, version);
                drop.unwrap()
            }
        }
    });
    hand_over("the flat drop");
    let drained = groves.map(|db| {
        let report = db.flush_pending_prefix_drops(version);
        report.map_err(|error| error.to_string())
    });
    assert_eq!(drained[0], drained[1], "{said}: the drain");
    let [drained, _] = drained;
    drained.unwrap_or_else(|error| panic!("{said}: the drain: {error}"));
    hand_over("the drain");
    made("an indexed tree under the key again", &[(b"one", 3)]);
    hand_over("the tree made again");
    let (_, refused) = unkept.engine().unkept_pages().expect("the writer");
    assert_eq!(refused, [0, 0, 0], "{said}: refused");
}

#[test]
fn the_drain_of_an_indexed_tree_that_was_dropped_flat_is_handed_over_as_on_the_engine() {
    for at in SIZES {
        for in_a_transaction in [false, true] {
            drained_indexed_tree(at, in_a_transaction);
        }
    }
}
