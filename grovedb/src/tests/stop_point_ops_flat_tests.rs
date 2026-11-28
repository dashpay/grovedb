//! Stop points and finalize on the five kinds of tree that keep their data
//! flat: a write stops at the tree itself, with its counts and its state
//! root in its boundary, and a finalize carries them into its element.

use grovedb_costs::{CostResult, OperationCost};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_ops_common::{put, Open, Twins, EMPTY};
use crate::{
    batch::{GroveOp, QualifiedGroveDbOp},
    operations::delete::DeleteOptions,
    tests::{make_empty_grovedb, SuiteBatch},
    BackwardsReferences, Element, Error, GroveDb, Transaction, TransactionArg,
};

type Tx<'db, 'a> = TransactionArg<'db, 'a>;

/// One kind of tree that keeps its data flat.
struct Kind {
    name: &'static str,
    empty: fn() -> Element,
    /// Appends the entry of `n`, and answers what the append gives, a root
    /// and a position, with what it was charged.
    append: for<'db, 'a> fn(
        &'db GroveDb,
        &[&[u8]],
        &[u8],
        u8,
        Tx<'db, 'a>,
        &GroveVersion,
    ) -> (Vec<u8>, OperationCost),
    /// What the typed reads give of the tree: its count, what else they
    /// say of its state, and the entry at a position.
    read: for<'db, 'a> fn(
        &'db GroveDb,
        &[&[u8]],
        &[u8],
        u64,
        Tx<'db, 'a>,
        &GroveVersion,
    ) -> (u64, Vec<u8>, Option<Vec<u8>>),
    /// The operation of a batch that appends the entry of `n`.
    append_op: fn(Vec<Vec<u8>>, u8) -> QualifiedGroveDbOp,
    /// What the batch makes of such operations before it applies them.
    preprocess: for<'db> fn(
        &'db GroveDb,
        Vec<QualifiedGroveDbOp>,
        &Transaction<'db>,
        &SuiteBatch,
        &GroveVersion,
    ) -> Vec<QualifiedGroveDbOp>,
}

fn answer<P: Into<u64>>(appended: CostResult<([u8; 32], P), Error>) -> (Vec<u8>, OperationCost) {
    let (root, position) = appended.value.expect("an append");
    let position: u64 = position.into();
    (
        [root.as_slice(), &position.to_be_bytes()].concat(),
        appended.cost,
    )
}

fn entry(n: u8) -> Vec<u8> {
    vec![n; 12]
}

/// The parts of a note of the commitment tree, from `n`: a commitment
/// that is a field element, a nullifier, a value commitment and a payload
/// of the length a note has.
fn note(n: u8) -> ([u8; 32], [u8; 32], [u8; 32], Vec<u8>) {
    let mut cmx = [0; 32];
    cmx[0] = n + 1;
    (cmx, [n; 32], [n ^ 0x55; 32], vec![n; 216])
}

const KINDS: [Kind; 5] = [
    Kind {
        name: "an MMR",
        empty: Element::empty_mmr_tree,
        append: |db, path, key, n, tx, v| answer(db.mmr_tree_append(path, key, entry(n), tx, v)),
        read: |db, path, key, position, tx, v| {
            let count = db.mmr_tree_leaf_count(path, key, tx, v).unwrap();
            let root = db.mmr_tree_root_hash(path, key, tx, v).unwrap();
            let value = db.mmr_tree_get_value(path, key, position, tx, v).unwrap();
            (
                count.expect("a count"),
                root.expect("a root").to_vec(),
                value.expect("a read"),
            )
        },
        append_op: |path, n| QualifiedGroveDbOp::mmr_tree_append_op(path, entry(n)),
        preprocess: |db, ops, tx, batch, v| {
            (db.preprocess_mmr_tree_ops(ops, tx, batch, v).unwrap()).expect("the appends")
        },
    },
    Kind {
        name: "a bulk append tree",
        empty: || Element::empty_bulk_append_tree(2).expect("a chunk power"),
        append: |db, path, key, n, tx, v| answer(db.bulk_append(path, key, entry(n), tx, v)),
        read: |db, path, key, position, tx, v| {
            let count = db.bulk_count(path, key, tx, v).unwrap();
            let chunks = db.bulk_chunk_count(path, key, tx, v).unwrap();
            let buffer = db.bulk_get_buffer(path, key, tx, v).unwrap();
            let page = db.bulk_get_range(path, key, 0, 100, tx, v).unwrap();
            let chunk = db.bulk_get_chunk(path, key, 0, tx, v).unwrap();
            let value = db.bulk_get_value(path, key, position, tx, v).unwrap();
            let state = format!(
                "{} {:?} {:?} {:?}",
                chunks.expect("a count"),
                buffer.expect("a buffer"),
                page.expect("a page"),
                chunk.expect("a chunk")
            );
            (
                count.expect("a count"),
                state.into_bytes(),
                value.expect("a read"),
            )
        },
        append_op: |path, n| QualifiedGroveDbOp::bulk_append_op(path, entry(n)),
        preprocess: |db, ops, tx, batch, v| {
            (db.preprocess_bulk_append_ops(ops, tx, batch, v).unwrap()).expect("the appends")
        },
    },
    Kind {
        name: "a dense tree",
        empty: || Element::empty_dense_tree(5),
        append: |db, path, key, n, tx, v| answer(db.dense_tree_insert(path, key, entry(n), tx, v)),
        read: |db, path, key, position, tx, v| {
            let count = db.dense_tree_count(path, key, tx, v).unwrap();
            let root = db.dense_tree_root_hash(path, key, tx, v).unwrap();
            let value = db
                .dense_tree_get(path, key, position as u16, tx, v)
                .unwrap();
            (
                count.expect("a count").into(),
                root.expect("a root").to_vec(),
                value.expect("a read"),
            )
        },
        append_op: |path, n| QualifiedGroveDbOp::dense_tree_insert_op(path, entry(n)),
        preprocess: |db, ops, tx, batch, v| {
            (db.preprocess_dense_tree_ops(ops, tx, batch, v).unwrap()).expect("the appends")
        },
    },
    Kind {
        name: "a commitment tree",
        empty: || Element::empty_commitment_tree(2).expect("a chunk power"),
        append: |db, path, key, n, tx, v| {
            let (cmx, rho, cv_net, payload) = note(n);
            answer(db.commitment_tree_insert_raw(path, key, cmx, rho, cv_net, payload, tx, v))
        },
        read: |db, path, key, position, tx, v| {
            let count = db.commitment_tree_count(path, key, tx, v).unwrap();
            let anchor = db.commitment_tree_anchor(path, key, tx, v).unwrap();
            let page = db
                .commitment_tree_get_range(path, key, 0, 100, tx, v)
                .unwrap();
            let value = db
                .commitment_tree_get_value(path, key, position, tx, v)
                .unwrap();
            let state = format!(
                "{:?} {:?}",
                anchor.expect("an anchor").to_bytes(),
                page.expect("a page")
            );
            (
                count.expect("a count"),
                state.into_bytes(),
                value.expect("a read"),
            )
        },
        append_op: |path, n| {
            let (cmx, rho, cv_net, payload) = note(n);
            QualifiedGroveDbOp::commitment_tree_insert_op(path, cmx, rho, cv_net, payload)
        },
        preprocess: |db, ops, tx, batch, v| {
            (db.preprocess_commitment_tree_ops(ops, tx, batch, v)
                .unwrap())
            .expect("the appends")
        },
    },
    Kind {
        name: "a private document store",
        empty: || Element::empty_private_document_store(12, 2).expect("a store"),
        append: |db, path, key, n, tx, v| {
            answer(db.private_document_store_insert(path, key, entry(n), tx, v))
        },
        read: |db, path, key, position, tx, v| {
            let count = db.private_document_store_count(path, key, tx, v).unwrap();
            let page = db
                .private_document_store_get_range(path, key, 0, 100, tx, v)
                .unwrap();
            let value = db
                .private_document_store_get_value(path, key, position, tx, v)
                .unwrap();
            (
                count.expect("a count"),
                format!("{:?}", page.expect("a page")).into_bytes(),
                value.expect("a read"),
            )
        },
        append_op: |path, n| QualifiedGroveDbOp::private_document_store_insert_op(path, entry(n)),
        preprocess: |db, ops, tx, batch, v| {
            (db.preprocess_private_document_store_ops(ops, tx, batch, v)
                .unwrap())
            .expect("the appends")
        },
    },
];

/// A tree of `kind` at the root, with two entries, and one with none in a
/// plain tree, in a count tree, in a tree with a count and a sum and in a
/// tree with a sum. Under each tree that keeps a count, one is in the
/// wrapper that keeps it out of the count: a tree with a sum alone takes
/// no element in that wrapper.
fn grove_of(kind: &Kind) -> impl Fn(&GroveDb) + '_ {
    move |db| {
        let v = &GROVE_V5;
        let uncounted = || (kind.empty)().into_non_counted().expect("a wrapper");
        put(db, EMPTY, b"top", (kind.empty)(), None, v);
        put(db, EMPTY, b"plain", Element::empty_tree(), None, v);
        put(db, EMPTY, b"counted", Element::empty_count_tree(), None, v);
        put(
            db,
            EMPTY,
            b"summed",
            Element::empty_count_sum_tree(),
            None,
            v,
        );
        put(db, &[b"plain"], b"f", (kind.empty)(), None, v);
        put(db, &[b"counted"], b"f", uncounted(), None, v);
        put(db, &[b"counted"], b"g", (kind.empty)(), None, v);
        put(db, &[b"summed"], b"f", uncounted(), None, v);
        put(db, &[b"summed"], b"s", Element::new_sum_item(9), None, v);
        put(db, EMPTY, b"sum", Element::empty_sum_tree(), None, v);
        put(db, &[b"sum"], b"f", (kind.empty)(), None, v);
        put(db, &[b"sum"], b"s", Element::new_sum_item(4), None, v);
        for n in [1, 2] {
            (kind.append)(db, EMPTY, b"top", n, None, v);
        }
    }
}

/// Appends the entry of `n` in both transactions: the two appends answer
/// alike.
fn append(open: &Open<'_>, kind: &Kind, path: &[&[u8]], key: &[u8], n: u8) {
    open.both_answer(|db, tx, v| (kind.append)(db, path, key, n, tx, v).0);
}

/// Reads the tree in both transactions, which answer alike, and gives its
/// count and the entry at `position`.
fn read(
    open: &Open<'_>,
    kind: &Kind,
    path: &[&[u8]],
    key: &[u8],
    position: u64,
) -> (u64, Option<Vec<u8>>) {
    let (count, _, value) =
        open.both_answer(|db, tx, v| (kind.read)(db, path, key, position, tx, v));
    (count, value)
}

#[test]
fn an_append_stops_at_the_tree_and_the_tree_is_read_as_the_append_left_it() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        // Several appends to one tree between two finalizes: the fourth
        // entry of a tree with chunks of four fills a chunk.
        for n in [3, 4, 5] {
            append(&open, kind, EMPTY, b"top", n);
        }
        append(&open, kind, &[b"plain"], b"f", 6);
        append(&open, kind, &[b"counted"], b"f", 7);
        append(&open, kind, &[b"counted"], b"g", 8);
        append(&open, kind, &[b"summed"], b"f", 9);
        append(&open, kind, &[b"sum"], b"f", 10);
        // Each tree is its own stop point, and the Merk above it is left
        // alone.
        open.marked(&[
            &[b"top"],
            &[b"plain", b"f"],
            &[b"counted", b"f"],
            &[b"counted", b"g"],
            &[b"summed", b"f"],
            &[b"sum", b"f"],
        ]);
        let (in_top, last) = read(&open, kind, EMPTY, b"top", 4);
        assert_eq!(in_top, 5, "{}", kind.name);
        assert!(last.is_some(), "{}", kind.name);
        for (path, key) in [
            (&[b"plain".as_slice()], b"f"),
            (&[b"counted".as_slice()], b"f"),
            (&[b"counted".as_slice()], b"g"),
            (&[b"summed".as_slice()], b"f"),
            (&[b"sum".as_slice()], b"f"),
        ] {
            let (count, value) = read(&open, kind, path, key, 0);
            assert_eq!(count, 1, "{}", kind.name);
            assert!(value.is_some(), "{}", kind.name);
            let empty = open.both_answer(|db, tx, v| {
                let tree = [path[0], key.as_slice()];
                (db.is_empty_tree(tree.as_ref(), tx, v).unwrap()).expect("the tree is asked")
            });
            assert!(!empty, "{}", kind.name);
        }
        open.is_not_finalized();
        open.finalize();
        open.marked(&[]);
        // An append after a finalize begins from what the finalize carried.
        append(&open, kind, EMPTY, b"top", 10);
        append(&open, kind, &[b"counted"], b"f", 11);
        open.marked(&[&[b"top"], &[b"counted", b"f"]]);
        let (in_top, last) = read(&open, kind, EMPTY, b"top", 5);
        assert_eq!(in_top, 6, "{}", kind.name);
        assert!(last.is_some(), "{}", kind.name);
        open.close();
    }
}

#[test]
fn a_batch_begins_its_appends_from_what_a_write_that_stopped_left() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        append(&open, kind, EMPTY, b"top", 3);
        append(&open, kind, &[b"counted"], b"f", 4);
        open.marked(&[&[b"top"], &[b"counted", b"f"]]);
        // What a batch makes of two appends to each tree names the root and
        // the counts they leave, which follow from where they began.
        let replacements = open.both_answer(|db, tx, v| {
            let ops = vec![
                (kind.append_op)(vec![b"top".to_vec()], 5),
                (kind.append_op)(vec![b"counted".to_vec(), b"f".to_vec()], 6),
                (kind.append_op)(vec![b"top".to_vec()], 7),
            ];
            let staged = SuiteBatch::default();
            (kind.preprocess)(db, ops, tx.expect("a transaction"), &staged, v)
        });
        assert_eq!(replacements.len(), 2, "{}", kind.name);
        for replacement in replacements {
            assert!(
                matches!(replacement.op, GroveOp::ReplaceNonMerkTreeRoot { .. }),
                "{}: {replacement:?}",
                kind.name
            );
        }
        open.close();
    }
}

#[test]
fn a_tree_that_was_appended_to_since_the_last_finalize_is_not_deleted_as_an_empty_one() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        // The tree had no entry at the last finalize, and its element says
        // so until the next.
        append(&open, kind, &[b"plain"], b"f", 3);
        let plain: &[&[u8]] = &[b"plain"];
        open.both(|db, tx, v| {
            let refused = db.delete(plain, b"f", None, tx, v).unwrap();
            assert!(
                matches!(refused, Err(Error::DeletingNonEmptyTree(_))),
                "{}: {refused:?}",
                kind.name
            );
            let kept = db.delete_if_empty_tree(plain, b"f", tx, v).unwrap();
            assert!(!kept.expect("the delete answers"), "{}", kind.name);
            let none: &[QualifiedGroveDbOp] = &[];
            let built = db
                .delete_operation_for_delete_internal(
                    plain.into(),
                    b"f",
                    &DeleteOptions::default(),
                    None,
                    none,
                    tx,
                    v,
                )
                .unwrap();
            assert!(
                matches!(built, Err(Error::DeletingNonEmptyTree(_))),
                "{}: {built:?}",
                kind.name
            );
        });
        open.marked(&[&[b"plain", b"f"]]);
        open.close();
    }
}

#[test]
fn a_clear_of_a_tree_that_keeps_its_data_flat_stops_at_the_tree() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        append(&open, kind, &[b"counted"], b"f", 3);
        open.both(|db, tx, v| {
            // One tree is cleared with the boundary of an append, and one
            // as the last finalize left it.
            for tree in [
                [b"counted".as_slice(), b"f"].as_ref(),
                [b"top".as_slice()].as_ref(),
            ] {
                let cleared = db.clear_subtree(tree, None, tx, v);
                assert!(cleared.expect("the clear"), "{}", kind.name);
                assert!(db
                    .is_empty_tree(tree, tx, v)
                    .unwrap()
                    .expect("the tree is asked"));
            }
        });
        open.marked(&[&[b"counted", b"f"], &[b"top"]]);
        let (count, value) = read(&open, kind, EMPTY, b"top", 0);
        assert_eq!((count, value), (0, None), "{}", kind.name);
        // An append to a cleared tree is its first.
        append(&open, kind, EMPTY, b"top", 4);
        append(&open, kind, &[b"counted"], b"f", 5);
        let (count, value) = read(&open, kind, &[b"counted"], b"f", 0);
        assert_eq!(count, 1, "{}", kind.name);
        assert!(value.is_some(), "{}", kind.name);
        open.close();
    }
}

#[test]
fn a_delete_and_a_drop_of_a_tree_that_keeps_its_data_flat_take_its_mark() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        append(&open, kind, &[b"plain"], b"f", 3);
        append(&open, kind, &[b"counted"], b"g", 4);
        append(&open, kind, EMPTY, b"top", 5);
        open.marked(&[&[b"plain", b"f"], &[b"counted", b"g"], &[b"top"]]);
        open.both(|db, tx, v| {
            let options = DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            };
            (db.delete([b"plain".as_slice()].as_ref(), b"f", Some(options), tx, v)
                .unwrap())
            .expect("the delete");
            db.drop_flat_subtree(
                [b"counted".as_slice()].as_ref(),
                b"g",
                BackwardsReferences::DontCheck,
                tx,
                v,
            )
            .unwrap()
            .expect("the drop");
        });
        // Each took the mark of its tree, and stopped at the Merk above.
        open.marked(&[&[b"plain"], &[b"counted"], &[b"top"]]);
        // A tree of the kind that is put where the deleted one was has no
        // entry, and its first append is at the first position.
        open.both(|db, tx, v| put(db, &[b"plain"], b"f", (kind.empty)(), tx, v));
        let (count, _) = read(&open, kind, &[b"plain"], b"f", 0);
        assert_eq!(count, 0, "{}", kind.name);
        append(&open, kind, &[b"plain"], b"f", 6);
        open.marked(&[&[b"plain"], &[b"plain", b"f"], &[b"counted"], &[b"top"]]);
        open.close();
    }
}

#[test]
fn an_append_under_an_indexed_tree_is_carried_to_the_primary_of_that_tree() {
    for kind in &KINDS {
        let twins = Twins::made_by(|db| {
            let v = &GROVE_V5;
            let indexed = Element::empty_provable_count_indexed_tree();
            put(db, EMPTY, b"idx", indexed, None, v);
            db.insert_into_count_indexed_tree(
                [b"idx".as_slice()].as_ref(),
                b"entry",
                Element::empty_count_tree(),
                None,
                v,
            )
            .unwrap()
            .expect("an entry of the indexed tree");
            put(db, &[b"idx", b"entry"], b"f", (kind.empty)(), None, v);
        });
        let open = twins.open();
        // The stop point of the tree is the primary above it: the append
        // writes the tree's element, and the row of the entry with it.
        for n in [1, 2] {
            append(&open, kind, &[b"idx", b"entry"], b"f", n);
        }
        open.marked(&[&[b"idx"]]);
        let (count, value) = read(&open, kind, &[b"idx", b"entry"], b"f", 1);
        assert_eq!(count, 2, "{}", kind.name);
        assert!(value.is_some(), "{}", kind.name);
        open.is_not_finalized();
        open.finalize();
        append(&open, kind, &[b"idx", b"entry"], b"f", 3);
        open.close();
    }
}

#[test]
fn a_rollback_to_a_savepoint_takes_back_the_counts_an_append_left() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        append(&open, kind, EMPTY, b"top", 3);
        open.both(|db, tx, _| {
            db.set_savepoint(tx.expect("a transaction"))
                .expect("a savepoint")
        });
        append(&open, kind, EMPTY, b"top", 4);
        append(&open, kind, &[b"plain"], b"f", 5);
        open.marked(&[&[b"top"], &[b"plain", b"f"]]);
        open.both(|db, tx, _| {
            db.rollback_to_savepoint(tx.expect("a transaction"))
                .expect("the rollback")
        });
        open.marked(&[&[b"top"]]);
        let (count, undone) = read(&open, kind, EMPTY, b"top", 3);
        assert_eq!((count, undone), (3, None), "{}", kind.name);
        // The next append is the fourth entry again.
        append(&open, kind, EMPTY, b"top", 6);
        open.close();
    }
}

#[test]
fn the_read_of_the_element_of_a_tree_at_its_open_is_charged_nothing() {
    for kind in &KINDS {
        let db = make_empty_grovedb();
        put(&db, EMPTY, b"p", Element::empty_tree(), None, &GROVE_V5);
        put(&db, &[b"p"], b"fa", (kind.empty)(), None, &GROVE_V5);
        put(&db, &[b"p"], b"fb", (kind.empty)(), None, &GROVE_V5);
        let tx = db.start_transaction();
        // A clear of `fb` leaves its boundary, with the counts of a tree
        // that holds nothing: an append to it reads no element. An append
        // to `fa` reads the element of `fa` for the same counts.
        let cleared = db.clear_subtree(
            [b"p".as_slice(), b"fb"].as_ref(),
            None,
            Some(&tx),
            &GROVE_V6,
        );
        assert!(cleared.expect("the clear"), "{}", kind.name);
        let (_, read_for_it) = (kind.append)(&db, &[b"p"], b"fa", 1, Some(&tx), &GROVE_V6);
        let (_, read_for_nothing) = (kind.append)(&db, &[b"p"], b"fb", 1, Some(&tx), &GROVE_V6);
        assert_eq!(read_for_it, read_for_nothing, "{}", kind.name);
    }
}

#[test]
fn an_append_that_stops_is_charged_for_no_level_above_the_tree() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        let open = twins.open();
        let plain: &[&[u8]] = &[b"plain"];
        let (_, carried) = (kind.append)(
            &twins.carried,
            plain,
            b"f",
            3,
            Some(&open.carried_tx),
            &GROVE_V5,
        );
        let (_, stopped) = (kind.append)(
            open.stopped(),
            plain,
            b"f",
            3,
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        // The bytes a write adds are the same on both, and the rest of the
        // carry is a finalize's.
        assert_eq!(
            stopped.storage_cost.added_bytes, carried.storage_cost.added_bytes,
            "{}",
            kind.name
        );
        assert!(stopped.seek_count < carried.seek_count, "{}", kind.name);
        assert!(
            stopped.storage_loaded_bytes < carried.storage_loaded_bytes,
            "{}",
            kind.name
        );
        assert!(
            stopped.hash_node_calls < carried.hash_node_calls,
            "{}",
            kind.name
        );
        assert!(
            stopped.storage_cost.replaced_bytes < carried.storage_cost.replaced_bytes,
            "{}",
            kind.name
        );
        open.close();
    }
}

#[test]
fn the_appends_finalize_themselves_with_no_transaction() {
    for kind in &KINDS {
        let twins = Twins::made_by(grove_of(kind));
        twins.agree_with_no_transaction(|db, tx, v| {
            for n in [3, 4, 5] {
                (kind.append)(db, EMPTY, b"top", n, tx, v);
            }
            (kind.append)(db, &[b"counted"], b"f", 6, tx, v);
            (kind.append)(db, &[b"summed"], b"f", 7, tx, v);
            let (count, _, value) = (kind.read)(db, EMPTY, b"top", 4, tx, v);
            assert_eq!(count, 5, "{}", kind.name);
            assert!(value.is_some(), "{}", kind.name);
            let cleared = db.clear_subtree([b"counted".as_slice(), b"f"].as_ref(), None, tx, v);
            assert!(cleared.expect("the clear"));
            (kind.append)(db, &[b"counted"], b"f", 8, tx, v);
        });
    }
}

/// A segment of a path, and a key, is 255 bytes at the most. A write of a
/// tree that keeps its data flat looks for the boundary of the tree before
/// it reads the tree's element: for a path that names no subtree it finds
/// none, and the write is refused as on grove version 5, by the same
/// error, under a segment that is too long and under a key that is.
#[test]
fn a_write_of_a_flat_tree_under_a_path_that_names_no_subtree_is_refused_as_before() {
    let too_long = vec![7u8; 256];
    let twins = Twins::made_by(|db| {
        put(db, EMPTY, b"host", Element::empty_tree(), None, &GROVE_V5);
        put(
            db,
            &[b"host"],
            b"m",
            Element::empty_mmr_tree(),
            None,
            &GROVE_V5,
        );
    });
    let open = twins.open();
    let places: [(&[&[u8]], &[u8]); 2] = [(&[b"host", &too_long], b"m"), (&[b"host"], &too_long)];
    for (path, key) in places {
        let refused = open.both_answer(|db, tx, v| {
            let appended = db.mmr_tree_append(path, key, vec![1; 8], tx, v).unwrap();
            format!("{:?}", appended.expect_err("no tree is there"))
        });
        let bulk = open.both_answer(|db, tx, v| {
            let appended = db.bulk_append(path, key, vec![1; 8], tx, v).unwrap();
            format!("{:?}", appended.expect_err("no tree is there"))
        });
        assert!(!refused.is_empty() && !bulk.is_empty());
    }
    open.marked(&[]);
    open.close_finalized_or_not();
}
