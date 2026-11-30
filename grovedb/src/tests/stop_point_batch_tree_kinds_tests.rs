//! A batch of grove version 6 stops in trees of every kind: those with an
//! aggregate, those that keep their data flat, and indexed trees, each held
//! to the same batch of grove version 5.

use std::collections::BTreeSet;

use grovedb_commitment_tree::{DashMemo, NoteBytesData, TransmittedNoteCiphertext};
use grovedb_costs::CostResult;
use grovedb_element::indexed::IndexAxis;
use grovedb_merk::{element::tree_type::ElementTreeTypeExtensions, TreeType};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_batch_support::{insert, path, refused, Groves, Path, ROOT};
use crate::{
    batch::{QualifiedGroveDbOp, SubelementsDeletionBehavior},
    Element, Error, GroveDb, Transaction,
};

fn as_set(paths: Vec<Path>) -> BTreeSet<Path> {
    paths.into_iter().collect()
}

fn put(db: &GroveDb, at: &[&[u8]], key: &[u8], element: Element, grove_version: &GroveVersion) {
    db.insert(at, key, element, None, None, grove_version)
        .unwrap()
        .expect("the grove is built");
}

/// A tree of each kind that keeps its elements in one Merk, by its key, and
/// whether its elements may have a sum.
fn merk_trees() -> Vec<(&'static [u8], Element, bool)> {
    vec![
        (b"tree", Element::empty_tree(), false),
        (b"sum", Element::empty_sum_tree(), true),
        (b"big sum", Element::empty_big_sum_tree(), true),
        (b"count", Element::empty_count_tree(), false),
        (b"count sum", Element::empty_count_sum_tree(), true),
        (b"count big sum", Element::empty_count_big_sum_tree(), true),
        (
            b"provable count",
            Element::empty_provable_count_tree(),
            false,
        ),
        (
            b"provable count sum",
            Element::empty_provable_count_sum_tree(),
            true,
        ),
        (b"provable sum", Element::empty_provable_sum_tree(), true),
        (
            b"provable big sum",
            Element::empty_provable_big_sum_tree(),
            true,
        ),
        (
            b"provable count provable sum",
            Element::empty_provable_count_provable_sum_tree(),
            true,
        ),
        (
            b"provable count provable big sum",
            Element::empty_provable_count_provable_big_sum_tree(),
            true,
        ),
    ]
}

/// Under a tree `g`, a tree of each kind with one element, and in it a
/// tree `inner` of the same kind with one element.
fn build_aggregates(db: &GroveDb, grove_version: &GroveVersion) {
    put(db, ROOT, b"g", Element::empty_tree(), grove_version);
    for (key, tree, has_sum) in merk_trees() {
        let first = match has_sum {
            true => Element::new_sum_item(10),
            false => Element::new_item(b"first".to_vec()),
        };
        put(db, &[b"g"], key, tree.clone(), grove_version);
        put(db, &[b"g", key], b"first", first.clone(), grove_version);
        put(db, &[b"g", key], b"inner", tree, grove_version);
        put(db, &[b"g", key, b"inner"], b"first", first, grove_version);
    }
}

#[test]
fn the_aggregate_of_a_tree_of_every_kind_is_right_after_a_finalize() {
    let groves = Groves::built_by(build_aggregates);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        let mut ops = Vec::new();
        for (key, _, has_sum) in merk_trees() {
            let (second, third) = match has_sum {
                true => (Element::new_sum_item(5), Element::new_sum_item(-3)),
                false => (
                    Element::new_item(b"second".to_vec()),
                    Element::new_item(b"third".to_vec()),
                ),
            };
            // Into the tree and into the tree inside it, whose aggregate
            // the outer one has.
            ops.push(insert(&[b"g", key], b"second", second.clone()));
            ops.push(insert(&[b"g", key, b"inner"], b"second", second));
            ops.push(insert(&[b"g", key, b"inner"], b"third", third));
            ops.push(QualifiedGroveDbOp::delete_op(
                path(&[b"g", key]),
                b"first".to_vec(),
            ));
        }
        ops
    });
    let mut expected = BTreeSet::new();
    for (key, ..) in merk_trees() {
        expected.insert(path(&[b"g", key]));
        expected.insert(path(&[b"g", key, b"inner"]));
    }
    assert_eq!(as_set(groves.marks(&stopped_tx)), expected);

    let mut hosts: Vec<(Path, Vec<u8>)> = vec![(path(&[]), b"g".to_vec())];
    for (key, ..) in merk_trees() {
        hosts.push((path(&[b"g"]), key.to_vec()));
        hosts.push((path(&[b"g", key]), b"inner".to_vec()));
    }
    groves.finalize(&carried_tx, &stopped_tx);
    for (at, key) in &hosts {
        let segments: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
        let read = |db: &GroveDb, tx: &Transaction, grove_version: &GroveVersion| {
            db.get(segments.as_slice(), key, Some(tx), grove_version)
                .unwrap()
                .expect("the tree is read")
        };
        assert_eq!(
            read(&groves.stopped, &stopped_tx, &GROVE_V6),
            read(&groves.carried, &carried_tx, &GROVE_V5),
            "the tree under {key:?} of {at:?}"
        );
    }
    // The numbers themselves, for two of them: the element that left, the
    // one that came, and the two that came into the tree inside.
    let read = |key: &[u8]| {
        groves
            .stopped
            .get(&[b"g".as_slice()], key, Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("the tree is read")
    };
    assert!(matches!(read(b"sum"), Element::SumTree(Some(_), 17, _)));
    assert!(matches!(
        read(b"count sum"),
        Element::CountSumTree(Some(_), 4, 17, _)
    ));
    groves.commit_alike(carried_tx, stopped_tx, &[(&[], b"g")]);
}

const CHUNK_POWER: u8 = 4;
const ENTRY_SIZE: u32 = 48;

/// A ciphertext for an insert into a commitment tree.
fn ciphertext(index: u8) -> TransmittedNoteCiphertext<DashMemo> {
    let mut epk_bytes = [0u8; 32];
    epk_bytes[0] = index;
    let mut enc_data = [0u8; 104];
    enc_data[0] = index;
    let mut out_ciphertext = [0u8; 80];
    out_ciphertext[0] = index;
    TransmittedNoteCiphertext::from_parts(epk_bytes, NoteBytesData(enc_data), out_ciphertext)
}

/// A note commitment: the top bit is clear, so the bytes are a field
/// element.
fn commitment(index: u8) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = index;
    bytes
}

/// The five kinds of tree that keep their data flat, each by its key.
pub(crate) fn flat_trees() -> Vec<(&'static [u8], Element)> {
    vec![
        (b"mmr", Element::empty_mmr_tree()),
        (
            b"bulk",
            Element::empty_bulk_append_tree(CHUNK_POWER).expect("a chunk power"),
        ),
        (b"dense", Element::empty_dense_tree(3)),
        (
            b"commitments",
            Element::empty_commitment_tree(CHUNK_POWER).expect("a chunk power"),
        ),
        (
            b"documents",
            Element::empty_private_document_store(ENTRY_SIZE, CHUNK_POWER)
                .expect("an entry size and a chunk power"),
        ),
    ]
}

/// The append of each kind, to the tree under `key` of the Merk at `at`.
pub(crate) fn append(at: &[&[u8]], key: &[u8], index: u8) -> QualifiedGroveDbOp {
    let mut tree = path(at);
    tree.push(key.to_vec());
    match key {
        b"mmr" => QualifiedGroveDbOp::mmr_tree_append_op(tree, vec![index; 9]),
        b"bulk" => QualifiedGroveDbOp::bulk_append_op(tree, vec![index; 7]),
        b"dense" => QualifiedGroveDbOp::dense_tree_insert_op(tree, vec![index; 5]),
        b"commitments" => QualifiedGroveDbOp::commitment_tree_insert_op_typed(
            tree,
            commitment(index),
            [index; 32],
            [index.wrapping_add(1); 32],
            &ciphertext(index),
        ),
        b"documents" => QualifiedGroveDbOp::private_document_store_insert_op(
            tree,
            vec![index; ENTRY_SIZE as usize],
        ),
        _ => unreachable!("one of the five kinds"),
    }
}

/// Under a tree `f` and in the root Merk, a tree of each kind that keeps
/// its data flat.
pub(crate) fn build_flat(db: &GroveDb, grove_version: &GroveVersion) {
    put(db, ROOT, b"f", Element::empty_tree(), grove_version);
    put(
        db,
        &[b"f"],
        b"i",
        Element::new_item(b"beside".to_vec()),
        grove_version,
    );
    for (key, tree) in flat_trees() {
        put(db, &[b"f"], key, tree.clone(), grove_version);
        put(db, ROOT, key, tree, grove_version);
    }
}

#[test]
fn an_append_to_a_tree_that_keeps_its_data_flat_stops_at_the_tree() {
    let groves = Groves::built_by(build_flat);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        let mut ops = Vec::new();
        for (key, _) in flat_trees() {
            // Two appends to one tree, and one to its like in the root
            // Merk.
            ops.push(append(&[b"f"], key, 1));
            ops.push(append(&[b"f"], key, 2));
            ops.push(append(&[], key, 3));
        }
        ops
    });
    // The Merks that hold the elements of the trees were not written: not
    // the one under `f`, and not the root Merk.
    let mut expected = BTreeSet::new();
    for (key, _) in flat_trees() {
        expected.insert(path(&[b"f", key]));
        expected.insert(path(&[key]));
    }
    assert_eq!(as_set(groves.marks(&stopped_tx)), expected);
    // Before the finalize the elements name the counts the trees had.
    for (key, tree) in flat_trees() {
        assert_eq!(
            groves
                .stopped
                .get(&[b"f".as_slice()], key, Some(&stopped_tx), &GROVE_V6)
                .unwrap()
                .expect("the element of the tree"),
            tree
        );
    }
    groves.finalize(&carried_tx, &stopped_tx);
    for (key, _) in flat_trees() {
        for at in [&[b"f".as_slice()][..], &[]] {
            let appended = groves
                .stopped
                .get(at, key, Some(&stopped_tx), &GROVE_V6)
                .unwrap()
                .expect("the element of the tree");
            assert_eq!(
                appended,
                groves
                    .carried
                    .get(at, key, Some(&carried_tx), &GROVE_V5)
                    .unwrap()
                    .expect("the element of the tree"),
                "the tree under {key:?} of {at:?}"
            );
            assert!(appended
                .non_merk_entry_count()
                .is_some_and(|count| count > 0));
        }
    }
    groves.commit_alike(carried_tx, stopped_tx, &[(&[], b"f")]);
}

#[test]
fn a_tree_that_keeps_its_data_flat_is_empty_by_the_counts_it_was_left_with() {
    let groves = Groves::built_by(build_flat);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        flat_trees()
            .iter()
            .map(|(key, _)| append(&[b"f"], key, 1))
            .collect()
    });
    // The element of each tree still names no entry. A removal that is
    // refused for a tree that is not empty goes by the counts the append
    // left the tree with.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        for (key, tree) in flat_trees() {
            let tree_type = tree.tree_type().expect("a tree");
            let refusal = refused(
                db,
                vec![QualifiedGroveDbOp::delete_tree_op(
                    path(&[b"f"]),
                    key.to_vec(),
                    tree_type,
                    SubelementsDeletionBehavior::Error,
                )],
                None,
                tx,
                grove_version,
            );
            assert!(
                matches!(refusal, Error::DeletingNonEmptyTree(_)),
                "{key:?}: {refusal:?}"
            );
        }
    });
    groves.end_alike(carried_tx, stopped_tx, &[(&[], b"f")]);
}

#[test]
fn an_append_under_a_tree_the_batch_removes_is_refused_as_before() {
    let groves = Groves::built_by(build_flat);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // The batch has an operation at the tree that holds the element of
    // the appended tree, so it carries the append into that element
    // itself, and the tree that is removed is found not to be empty.
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        for (key, _) in flat_trees() {
            let refusal = refused(
                db,
                vec![
                    append(&[b"f"], key, 1),
                    QualifiedGroveDbOp::delete_tree_op(
                        path(&[]),
                        b"f".to_vec(),
                        TreeType::NormalTree,
                        SubelementsDeletionBehavior::DeleteChildren,
                    ),
                ],
                None,
                tx,
                grove_version,
            );
            assert!(
                matches!(&refusal, Error::InvalidBatchOperation(why) if why.contains("deleted")),
                "{key:?}: {refusal:?}"
            );
        }
    });
    assert!(groves.marks(&stopped_tx).is_empty());
}

#[test]
fn a_batch_that_carries_into_a_tree_takes_no_mark_under_it() {
    let primary: &[&[u8]] = &[b"x", Indexed::Count.key()];
    let entry: &[&[u8]] = &[b"x", Indexed::Count.key(), b"tree"];
    let groves = Groves::built_by(|db, grove_version| {
        build_indexed(db, grove_version);
        put(
            db,
            entry,
            b"first",
            Indexed::Count.tree_entry().1,
            grove_version,
        );
    });
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    // A boundary that is given to a subtree under an indexed tree has a
    // mark of its own, which is not that of a stop point.
    groves
        .stopped
        .give_boundary(&path(entry), &stopped_tx, &GROVE_V6)
        .expect("the boundary is given");
    assert_eq!(groves.marks(&stopped_tx), vec![path(entry)]);
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![insert(entry, b"k", Indexed::Count.tree_entry().1)]
    });
    // The batch wrote the element of the entry to carry into it. The tree
    // it hosts is the one that was there, and keeps its mark.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(primary), path(entry)])
    );
    groves.end_alike(carried_tx, stopped_tx, &[(primary, b"tree")]);
}

/// The five kinds of indexed tree.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Indexed {
    Count,
    Sum,
    BigSum,
    CountSum,
    CountBigSum,
}

/// The path of the Merk that holds the indexed trees.
const UNDER_X: &[&[u8]] = &[b"x"];

pub(crate) const INDEXED: [Indexed; 5] = [
    Indexed::Count,
    Indexed::Sum,
    Indexed::BigSum,
    Indexed::CountSum,
    Indexed::CountBigSum,
];

fn axes(of: &[IndexAxis]) -> Vec<(u8, Option<Vec<u8>>)> {
    let mut tags: Vec<u8> = of.iter().map(|axis| axis.tag()).collect();
    tags.sort_unstable();
    tags.into_iter().map(|tag| (tag, None)).collect()
}

impl Indexed {
    pub(crate) fn key(self) -> &'static [u8] {
        match self {
            Indexed::Count => b"by count",
            Indexed::Sum => b"by sum",
            Indexed::BigSum => b"by big sum",
            Indexed::CountSum => b"by count and sum",
            Indexed::CountBigSum => b"by count and big sum",
        }
    }

    pub(crate) fn empty(self) -> Element {
        match self {
            Indexed::Count => Element::empty_provable_count_indexed_tree(),
            Indexed::Sum => Element::empty_provable_sum_indexed_tree(),
            Indexed::BigSum => Element::empty_provable_big_sum_indexed_tree(),
            Indexed::CountSum => Element::empty_provable_count_provable_sum_indexed_tree(axes(&[
                IndexAxis::Count,
                IndexAxis::Sum,
                IndexAxis::Avg,
            ]))
            .expect("the axes of a tree"),
            Indexed::CountBigSum => {
                Element::empty_provable_count_provable_big_sum_indexed_tree(axes(&[
                    IndexAxis::Count,
                    IndexAxis::BigSum,
                ]))
                .expect("the axes of a tree")
            }
        }
    }

    /// An entry that is no tree.
    pub(crate) fn entry(self, number: i64) -> Element {
        match self {
            Indexed::Count => Element::new_item(number.to_be_bytes().to_vec()),
            _ => Element::new_sum_item(number),
        }
    }

    /// An entry that is a tree, and an element of it.
    pub(crate) fn tree_entry(self) -> (Element, Element) {
        match self {
            Indexed::Count => (Element::empty_tree(), Element::new_item(b"under".to_vec())),
            Indexed::Sum => (Element::empty_sum_tree(), Element::new_sum_item(40)),
            Indexed::BigSum => (Element::empty_big_sum_tree(), Element::new_sum_item(40)),
            Indexed::CountSum | Indexed::CountBigSum => {
                (Element::empty_count_sum_tree(), Element::new_sum_item(40))
            }
        }
    }

    pub(crate) fn insert_entry<'db>(
        self,
        db: &'db GroveDb,
        key: &[u8],
        entry: Element,
        tx: Option<&Transaction<'db>>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        self.insert_entry_at(db, &[b"x", self.key()], key, entry, tx, grove_version)
    }

    /// [`Self::insert_entry`], into the indexed tree of this kind at `at`.
    pub(crate) fn insert_entry_at<'db>(
        self,
        db: &'db GroveDb,
        at: &[&[u8]],
        key: &[u8],
        entry: Element,
        tx: Option<&Transaction<'db>>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match self {
            Indexed::Count => db.insert_into_count_indexed_tree(at, key, entry, tx, grove_version),
            Indexed::Sum => {
                db.insert_into_provable_sum_indexed_tree(at, key, entry, tx, grove_version)
            }
            Indexed::BigSum => {
                db.insert_into_provable_big_sum_indexed_tree(at, key, entry, tx, grove_version)
            }
            Indexed::CountSum => db.insert_into_provable_count_provable_sum_indexed_tree(
                at,
                key,
                entry,
                tx,
                grove_version,
            ),
            Indexed::CountBigSum => db.insert_into_provable_count_provable_big_sum_indexed_tree(
                at,
                key,
                entry,
                tx,
                grove_version,
            ),
        }
    }

    pub(crate) fn delete_entry<'db>(
        self,
        db: &'db GroveDb,
        key: &[u8],
        tx: Option<&Transaction<'db>>,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        self.delete_entry_at(db, &[b"x", self.key()], key, tx, grove_version)
    }

    /// [`Self::delete_entry`], from the indexed tree of this kind at `at`.
    fn delete_entry_at<'db>(
        self,
        db: &'db GroveDb,
        at: &[&[u8]],
        key: &[u8],
        tx: Option<&Transaction<'db>>,
        grove_version: &GroveVersion,
    ) -> CostResult<bool, Error> {
        match self {
            Indexed::Count => db.delete_from_count_indexed_tree(at, key, tx, grove_version),
            Indexed::Sum => db.delete_from_provable_sum_indexed_tree(at, key, tx, grove_version),
            Indexed::BigSum => {
                db.delete_from_provable_big_sum_indexed_tree(at, key, tx, grove_version)
            }
            Indexed::CountSum => {
                db.delete_from_provable_count_provable_sum_indexed_tree(at, key, tx, grove_version)
            }
            Indexed::CountBigSum => db.delete_from_provable_count_provable_big_sum_indexed_tree(
                at,
                key,
                tx,
                grove_version,
            ),
        }
    }
}

/// Under a tree `x`, an indexed tree of each kind with two entries and an
/// entry `tree` that is a tree.
pub(crate) fn build_indexed(db: &GroveDb, grove_version: &GroveVersion) {
    put(db, ROOT, b"x", Element::empty_tree(), grove_version);
    for kind in INDEXED {
        put(db, &[b"x"], kind.key(), kind.empty(), grove_version);
        for (key, number) in [(b"e1", 30), (b"e2", 10)] {
            kind.insert_entry(db, key, kind.entry(number), None, grove_version)
                .unwrap()
                .expect("an entry of the indexed tree");
        }
        kind.insert_entry(db, b"tree", kind.tree_entry().0, None, grove_version)
            .unwrap()
            .expect("an entry that is a tree");
    }
}

fn primaries() -> BTreeSet<Path> {
    INDEXED
        .iter()
        .map(|kind| path(&[b"x", kind.key()]))
        .collect()
}

#[test]
fn an_insert_into_an_indexed_tree_and_a_delete_from_it_stop_at_its_primary() {
    let groves = Groves::built_by(build_indexed);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        for kind in INDEXED {
            // A new entry, an entry whose row moves, and one that leaves:
            // each write finds the secondaries as the one before left
            // them, while the element of the tree is behind.
            kind.insert_entry(db, b"e3", kind.entry(20), Some(tx), grove_version)
                .unwrap()
                .expect("a new entry");
            kind.insert_entry(db, b"e2", kind.entry(50), Some(tx), grove_version)
                .unwrap()
                .expect("an entry that changes");
            assert!(kind
                .delete_entry(db, b"e1", Some(tx), grove_version)
                .unwrap()
                .expect("an entry is removed"));
        }
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), primaries());
    let hosts: Vec<(&[&[u8]], &[u8])> = INDEXED.iter().map(|kind| (UNDER_X, kind.key())).collect();
    groves.end_alike(carried_tx, stopped_tx, &hosts);
}

#[test]
fn an_indexed_tree_that_a_batch_puts_and_fills_is_carried_into_by_the_batch() {
    let new_keys: Vec<Vec<u8>> = INDEXED
        .iter()
        .map(|kind| [kind.key(), b", new".as_slice()].concat())
        .collect();
    let groves = Groves::built_by(build_indexed);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        let mut ops = Vec::new();
        for (kind, new_key) in INDEXED.iter().zip(&new_keys) {
            ops.push(insert(UNDER_X, new_key, kind.empty()));
            ops.push(insert(&[b"x", new_key], b"e1", kind.entry(30)));
            ops.push(insert(&[b"x", new_key], b"e2", kind.entry(10)));
        }
        ops
    });
    // The new primaries and their secondaries are in the elements the
    // batch put. The Merk those are in is changed like any other.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(UNDER_X)])
    );
    let hosts: Vec<(&[&[u8]], &[u8])> = new_keys
        .iter()
        .map(|new_key| (UNDER_X, new_key.as_slice()))
        .collect();
    groves.end_alike(carried_tx, stopped_tx, &hosts);
}

#[test]
fn a_batch_under_an_entry_of_an_indexed_tree_is_carried_to_its_primary() {
    let groves = Groves::built_by(build_indexed);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        let mut ops = Vec::new();
        for kind in INDEXED {
            let (tree, under) = kind.tree_entry();
            // Into the entry that is a tree, and into a tree the batch
            // puts in it: the rows of the entry follow both.
            ops.push(insert(&[b"x", kind.key(), b"tree"], b"k", under.clone()));
            ops.push(insert(&[b"x", kind.key(), b"tree"], b"deeper", tree));
            ops.push(insert(&[b"x", kind.key(), b"tree", b"deeper"], b"k", under));
            // An entry of the primary itself, in the same batch.
            ops.push(insert(&[b"x", kind.key()], b"e4", kind.entry(70)));
        }
        ops
    });
    // No mark under an indexed tree: the batch carried up to the primary.
    assert_eq!(as_set(groves.marks(&stopped_tx)), primaries());
    // A second batch, into a Merk under an entry that the first left with
    // another root.
    groves.apply(&carried_tx, &stopped_tx, || {
        INDEXED
            .iter()
            .map(|kind| {
                insert(
                    &[b"x", kind.key(), b"tree", b"deeper"],
                    b"k2",
                    kind.tree_entry().1,
                )
            })
            .collect()
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), primaries());
    let hosts: Vec<(&[&[u8]], &[u8])> = INDEXED.iter().map(|kind| (UNDER_X, kind.key())).collect();
    groves.end_alike(carried_tx, stopped_tx, &hosts);
}

#[test]
fn a_batch_into_an_indexed_tree_inside_an_entry_stops_at_the_outermost_primary() {
    let nested = || {
        Element::empty_provable_count_provable_sum_indexed_tree(axes(&[
            IndexAxis::Count,
            IndexAxis::Sum,
        ]))
        .expect("the axes of a tree")
    };
    let outer: &[&[u8]] = &[b"x", Indexed::CountSum.key()];
    let groves = Groves::built_by(|db, grove_version| {
        build_indexed(db, grove_version);
        db.apply_batch(
            vec![insert(outer, b"nested", nested())],
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("an indexed tree as an entry of another");
    });
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let inner: &[&[u8]] = &[b"x", Indexed::CountSum.key(), b"nested"];
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(inner, b"n1", Element::new_sum_item(4)),
            insert(inner, b"n2", Element::new_sum_item(9)),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(outer)])
    );
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![
            insert(inner, b"n3", Element::new_sum_item(1)),
            QualifiedGroveDbOp::delete_op(path(inner), b"n1".to_vec()),
        ]
    });
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(outer)])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[b"x"], Indexed::CountSum.key()), (outer, b"nested")],
    );
}

/// The same by the calls that are no batches, for an indexed tree of each
/// kind inside an entry of one of its own kind: an entry is put into the
/// tree inside, one is changed, so that its rows move, and one is removed.
/// Then an element is put under an entry of the tree inside that is a
/// tree: the walk of that write carries the tree into its entry, the
/// primary inside into its element, which is an entry of the primary
/// outside, with the rows of both, and stops there.
#[test]
fn a_write_into_an_indexed_tree_inside_an_entry_stops_at_the_outermost_primary() {
    let groves = Groves::built_by(|db, grove_version| {
        build_indexed(db, grove_version);
        let inside = (INDEXED.iter())
            .map(|kind| insert(&[b"x", kind.key()], b"nested", kind.empty()))
            .collect();
        db.apply_batch(inside, None, None, grove_version)
            .unwrap()
            .expect("an indexed tree as an entry of another, for each kind");
    });
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.write(&carried_tx, &stopped_tx, |db, tx, grove_version| {
        for kind in INDEXED {
            let inner: &[&[u8]] = &[b"x", kind.key(), b"nested"];
            for (key, number) in [(b"n1", 4), (b"n2", 9), (b"n2", 1)] {
                kind.insert_entry_at(db, inner, key, kind.entry(number), Some(tx), grove_version)
                    .unwrap()
                    .expect("an entry of the tree inside");
            }
            assert!(kind
                .delete_entry_at(db, inner, b"n1", Some(tx), grove_version)
                .unwrap()
                .expect("an entry of the tree inside is removed"));
            let (tree, under) = kind.tree_entry();
            kind.insert_entry_at(db, inner, b"tree", tree, Some(tx), grove_version)
                .unwrap()
                .expect("an entry of the tree inside that is a tree");
            let below: &[&[u8]] = &[b"x", kind.key(), b"nested", b"tree"];
            db.insert(below, b"k", under, None, Some(tx), grove_version)
                .unwrap()
                .expect("an element under that entry");
        }
    });
    assert_eq!(as_set(groves.marks(&stopped_tx)), primaries());
    // The element of each tree outside, and in it the element of the tree
    // inside.
    let outside: Vec<[&[u8]; 2]> = (INDEXED.iter())
        .map(|kind| [b"x".as_slice(), kind.key()])
        .collect();
    let hosts: Vec<(&[&[u8]], &[u8])> = (INDEXED.iter().map(|kind| (UNDER_X, kind.key())))
        .chain((outside.iter()).map(|outer| (outer.as_slice(), b"nested".as_slice())))
        .collect();
    groves.end_alike(carried_tx, stopped_tx, &hosts);
}

#[test]
fn an_append_under_an_indexed_tree_is_carried_to_its_primary() {
    let primary: &[&[u8]] = &[b"x", Indexed::Count.key()];
    let groves = Groves::built_by(|db, grove_version| {
        build_indexed(db, grove_version);
        Indexed::Count
            .insert_entry(db, b"mmr", Element::empty_mmr_tree(), None, grove_version)
            .unwrap()
            .expect("an entry that keeps its data flat");
    });
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    groves.apply(&carried_tx, &stopped_tx, || {
        vec![append(primary, b"mmr", 1), append(primary, b"mmr", 2)]
    });
    // The tree's own stop point is the primary: its element is an entry,
    // and the rows of the entry are written by the batch.
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        BTreeSet::from([path(primary)])
    );
    groves.end_alike(
        carried_tx,
        stopped_tx,
        &[(&[b"x"], Indexed::Count.key()), (primary, b"mmr")],
    );
}
