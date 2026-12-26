//! A write and a finalize from inside a callback.
//!
//! A batch and a delete call their caller while they hold changes that are
//! not applied: for the flags of a value, for how the bytes of a removal
//! are split, and a batch in two segments for its second segment. From
//! inside such a callback the transaction of the call is read and no more:
//! a write of it and a finalize of it are refused, for nothing. The call
//! goes on, and what it wrote is carried by a finalize after it: the grove
//! then is the one grove version 5 leaves after the same writes.

use std::{cell::Cell, collections::BTreeSet};

use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes, StorageCost},
    CostResult, OperationCost,
};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_batch_support::{insert, path, Groves, Path, ROOT};
use crate::{
    batch::QualifiedGroveDbOp, engine::Engine, operations::delete::DeleteUpTreeOptions,
    BackwardsReferences, Element, ElementFlags, Error, GroveDb, Transaction,
};

fn item(value: &[u8]) -> Element {
    Element::new_item(value.to_vec())
}

fn flagged(value: &[u8]) -> Element {
    Element::new_item_with_flags(value.to_vec(), Some(vec![0]))
}

fn set_of(paths: &[&[&[u8]]]) -> BTreeSet<Path> {
    paths.iter().map(|segments| path(segments)).collect()
}

fn as_set(paths: Vec<Path>) -> BTreeSet<Path> {
    paths.into_iter().collect()
}

/// A tree `a` that holds a tree `b`, beside `a` a tree `d`, an item in
/// each of the three, and in the root Merk two items with flags, `f` and
/// `g`.
fn build(db: &GroveDb, grove_version: &GroveVersion) {
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, grove_version)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"a", Element::empty_tree());
    put(ROOT, b"d", Element::empty_tree());
    put(ROOT, b"f", flagged(b"first"));
    put(ROOT, b"g", flagged(b"gone"));
    put(&[b"a"], b"b", Element::empty_tree());
    put(&[b"a"], b"i", item(b"in a"));
    put(&[b"a", b"b"], b"i", item(b"in b"));
    put(&[b"d"], b"i", item(b"in d"));
}

/// The elements that every test here reads from both groves at its end.
const HOSTS: &[(&[&[u8]], &[u8])] = &[(&[b"a"], b"b"), (&[], b"a"), (&[], b"d")];

fn is_the_refusal<T: std::fmt::Debug>(asked: &str, result: &Result<T, Error>) {
    assert!(
        matches!(
            result,
            Err(Error::NotSupported(said)) if said.contains("from inside a callback")
        ),
        "{asked}: {result:?}"
    );
}

fn is_the_engines_refusal<T>(asked: &str, result: Result<T, grovedb_storage::Error>) {
    let result = result.map(drop);
    assert!(
        matches!(
            &result,
            Err(grovedb_storage::Error::NotSupported(said))
                if said.contains("from inside a callback")
        ),
        "{asked}: {result:?}"
    );
}

/// Asks for a finalize of `tx`, for a write of it, of its trees and of a
/// record beside them, on grove version 6 and on grove version 5, for its
/// rollbacks and for a write scope on it, of `GroveDb` and of the engine,
/// as a callback of a call on it does. Each is refused, a call of
/// `GroveDb` and the engine's application of a batch for nothing, and the
/// marks stand as they stood.
pub(super) fn refused_inside(db: &GroveDb, tx: &Transaction, asked: &Cell<usize>) {
    use grovedb_path::SubtreePath;
    use grovedb_storage::FlatStore;

    #[allow(unused_imports)]
    use crate::engine::SubtreeHandle;

    let marks = super::stop_point_batch_support::marks(db, tx);
    let beside = db.put_aux(b"beside", b"1", None, Some(tx));
    is_the_refusal("a record beside the trees", &beside.value);
    assert_eq!(beside.cost, OperationCost::default());
    let beside = db.delete_aux(b"beside", None, Some(tx));
    is_the_refusal("the removal of a record beside the trees", &beside.value);
    assert_eq!(beside.cost, OperationCost::default());
    // The engine applies nothing to the transaction: no batch, and no
    // group that is settled.
    let engine = db.engine();
    // The batch removes a record with no cost said, which an engine
    // reads for where it settles the batch: a batch that is refused is
    // not settled.
    let staged = || {
        let batch = Default::default();
        let root = (engine.subtree(SubtreePath::empty(), Some(&batch), tx)).unwrap();
        (root.aux().put(b"by the engine", b"1", None).unwrap()).expect("a record is staged");
        (root.aux().delete(b"not there", None).unwrap()).expect("a removal is staged");
        drop(root);
        batch
    };
    let applied = engine.apply_batch(staged(), tx);
    assert_eq!(applied.cost, OperationCost::default());
    is_the_engines_refusal("the engine's application of a batch", applied.value);
    is_the_engines_refusal(
        "the engine's adoption of restored subtrees",
        engine.adopt_restored_subtrees(SubtreePath::empty(), tx),
    );
    let mut group = Default::default();
    (engine.settle_batch(&mut group, staged()).unwrap()).expect("the batch is settled");
    is_the_engines_refusal(
        "the engine's application of a group",
        engine.apply_write_group(group, tx).unwrap(),
    );
    for key in [b"beside".as_slice(), b"by the engine"] {
        let read = db.get_aux(key, Some(tx)).unwrap().expect("a read");
        assert_eq!(read, None, "nothing was written beside the trees");
    }
    let finalize = db.finalize(tx, &GROVE_V6);
    is_the_refusal("a finalize", &finalize.value);
    assert_eq!(finalize.cost, OperationCost::default());
    let write = db.insert(
        &[b"d" as &[u8]],
        b"w",
        item(b"w"),
        None,
        Some(tx),
        &GROVE_V6,
    );
    is_the_refusal("an insert", &write.value);
    assert_eq!(write.cost, OperationCost::default());
    // A write of a grove version that carries to the root is a write of
    // the transaction all the same.
    let write = db.insert(
        &[b"d" as &[u8]],
        b"w",
        item(b"w"),
        None,
        Some(tx),
        &GROVE_V5,
    );
    is_the_refusal("an insert of grove version 5", &write.value);
    assert_eq!(write.cost, OperationCost::default());
    is_the_refusal("a rollback to a savepoint", &db.rollback_to_savepoint(tx));
    is_the_refusal("a rollback", &db.rollback_transaction(tx));
    match db.engine().open_write_scope(tx) {
        Err(grovedb_storage::Error::NotSupported(said)) => {
            assert!(said.contains("from inside a callback"), "{said}")
        }
        Err(other) => panic!("a write scope from inside a callback: {other:?}"),
        Ok(_) => panic!("a write scope was opened from inside a callback"),
    }
    // The engine's own rollbacks are refused as those of `GroveDb` are.
    is_the_engines_refusal(
        "the engine's rollback to a savepoint",
        engine.rollback_to_savepoint(tx),
    );
    is_the_engines_refusal(
        "the engine's rollback of the transaction",
        engine.rollback_transaction(tx),
    );
    // The rollback of an undo scope is a rollback, with a scope open or
    // with none: it is refused before a scope is looked for.
    is_the_engines_refusal(
        "the engine's rollback of an undo scope",
        engine.rollback_undo_scope(tx),
    );
    assert_eq!(super::stop_point_batch_support::marks(db, tx), marks);
    asked.set(asked.get() + 1);
}

/// What `asked` answered, which it was charged nothing for.
fn free<T>(asked: &'static str, answer: CostResult<T, Error>) -> (&'static str, Result<(), Error>) {
    assert_eq!(answer.cost, OperationCost::default(), "{asked}");
    (asked, answer.value.map(drop))
}

/// The write that is built with the dump and the load alone, asked as
/// those of [`writes_refused_inside`] are.
fn with_the_dump_alone(
    db: &GroveDb,
    tx: Option<&Transaction>,
    v: &GroveVersion,
) -> Vec<(&'static str, Result<(), Error>)> {
    #[cfg(feature = "unsafe-dump-load")]
    let asked = {
        let a: &[&[u8]] = &[b"a"];
        let replaced = db.replace_subtree_root(a, b"b", Element::empty_tree(), [0; 32], tx, v);
        vec![free("replace_subtree_root", replaced)]
    };
    #[cfg(not(feature = "unsafe-dump-load"))]
    let asked = {
        let _ = (db, tx, v);
        Vec::new()
    };
    asked
}

/// Every write of GroveDB that takes a transaction of its caller's, asked
/// through `tx` as a callback of a call on a transaction does: each is
/// refused, and charged nothing where it returns a cost. Gives how many
/// were asked.
fn writes_refused_inside(db: &GroveDb, tx: &Transaction) -> usize {
    let given = db.give_boundary(&path(&[b"d"]), tx, &GROVE_V6);
    let asked: Vec<_> = (writes_of_the_trees(db, tx, &GROVE_V6).into_iter())
        .chain([("give_boundary", given)])
        .collect();
    for (asked, result) in &asked {
        is_the_refusal(asked, result);
    }
    asked.len()
}

/// Every write of the trees that GroveDB has and that takes a transaction
/// of its caller's, asked of `tx` on the grove version `v`, each with
/// what it answered. One that returns a cost was charged nothing.
fn writes_of_the_trees(
    db: &GroveDb,
    tx: &Transaction,
    v: &GroveVersion,
) -> Vec<(&'static str, Result<(), Error>)> {
    let a: &[&[u8]] = &[b"a"];
    let tx = Some(tx);
    let new = || item(b"new");
    let ops = || vec![insert(a, b"n", new())];
    let b: &[&[u8]] = &[b"a", b"b"];
    let to_a = DeleteUpTreeOptions {
        stop_path_height: Some(1),
        ..Default::default()
    };
    let dont_check = BackwardsReferences::DontCheck;
    let asked: Vec<(&str, Result<(), Error>)> = vec![
        free("insert", db.insert(a, b"n", new(), None, tx, v)),
        // On a key that is there and on one that is not: neither is
        // looked for.
        free(
            "insert_if_not_exists",
            db.insert_if_not_exists(a, b"n", new(), tx, v),
        ),
        free(
            "insert_if_not_exists, of a key that is there",
            db.insert_if_not_exists(a, b"i", new(), tx, v),
        ),
        free(
            "insert_if_not_exists_return_existing_element",
            db.insert_if_not_exists_return_existing_element(a, b"i", new(), tx, v),
        ),
        free(
            "insert_if_changed_value",
            db.insert_if_changed_value(a, b"i", new(), tx, v),
        ),
        free("delete", db.delete(a, b"i", None, tx, v)),
        free(
            "delete_if_empty_tree",
            db.delete_if_empty_tree(a, b"b", tx, v),
        ),
        free(
            "delete_up_tree_while_empty",
            db.delete_up_tree_while_empty(b, b"i", &to_a, tx, v),
        ),
        free(
            "delete_with_sectional_storage_function",
            db.delete_with_sectional_storage_function(
                a.into(),
                b"i",
                None,
                tx,
                &mut not_sectioned,
                v,
            ),
        ),
        ("clear_subtree", db.clear_subtree(a, None, tx, v).map(drop)),
        free("apply_batch", db.apply_batch(ops(), None, tx, v)),
        free(
            "apply_partial_batch",
            db.apply_partial_batch(ops(), None, |_, _| Ok(vec![]), tx, v),
        ),
        free(
            "apply_operations_without_batching",
            db.apply_operations_without_batching(ops(), None, tx, v),
        ),
        free(
            "mmr_tree_append",
            db.mmr_tree_append(a, b"m", vec![1], tx, v),
        ),
        free("bulk_append", db.bulk_append(a, b"m", vec![1], tx, v)),
        free(
            "dense_tree_insert",
            db.dense_tree_insert(a, b"m", vec![1], tx, v),
        ),
        free(
            "commitment_tree_insert",
            db.commitment_tree_insert_raw(a, b"m", [1; 32], [2; 32], [3; 32], vec![4], tx, v),
        ),
        free(
            "private_document_store_insert",
            db.private_document_store_insert(a, b"m", vec![1], tx, v),
        ),
        free(
            "insert_into_count_indexed_tree",
            db.insert_into_count_indexed_tree(a, b"n", new(), tx, v),
        ),
        free(
            "delete_from_count_indexed_tree",
            db.delete_from_count_indexed_tree(a, b"n", tx, v),
        ),
        free(
            "reconcile_indexed_tree_secondaries",
            db.reconcile_indexed_tree_secondaries(a, tx, v),
        ),
        free(
            "convert_to_big_sum_tree",
            db.convert_to_big_sum_tree(a, b"b", tx, v),
        ),
        free(
            "drop_flat_subtree",
            db.drop_flat_subtree(a, b"b", dont_check, tx, v),
        ),
    ];
    (asked.into_iter())
        .chain(with_the_dump_alone(db, tx, v))
        .collect()
}

fn not_sectioned(
    _: &mut ElementFlags,
    key_bytes: u32,
    value_bytes: u32,
) -> Result<(StorageRemovedBytes, StorageRemovedBytes), Error> {
    Ok((
        StorageRemovedBytes::BasicStorageRemoval(key_bytes),
        StorageRemovedBytes::BasicStorageRemoval(value_bytes),
    ))
}

fn flags_as_they_are(
    _: &StorageCost,
    _: Option<ElementFlags>,
    _: &mut ElementFlags,
) -> Result<bool, Error> {
    Ok(false)
}

/// Two groves with a write that stopped at `a/b` in the transaction of
/// the one that stops.
fn with_a_write_that_stopped<'db>(groves: &'db Groves) -> (Transaction<'db>, Transaction<'db>) {
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let before = || vec![insert(&[b"a", b"b"], b"k", item(b"first"))];
    groves.apply(&carried_tx, &stopped_tx, before);
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    (carried_tx, stopped_tx)
}

/// The caller of a partial batch is called between its two segments, with
/// the first not applied yet. A finalize there would carry the write
/// before the batch through the Merks above it as the transaction has
/// them, and the batch would put the nodes it changed in those Merks over
/// what the finalize wrote.
///
/// The first segment writes the Merk that the write before it stopped at,
/// the Merk that hosts that one, and one beside both.
#[test]
fn a_finalize_from_inside_the_caller_of_a_partial_batch_is_refused() {
    let written: [&[&[u8]]; 3] = [&[b"a", b"b"], &[b"a"], &[b"d"]];
    for at in written {
        let groves = Groves::built_by(build);
        let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
        let ops = || vec![insert(at, b"k2", item(b"second"))];
        (groves.carried)
            .apply_partial_batch(ops(), None, |_, _| Ok(vec![]), Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .expect("the partial batch of grove version 5");
        let asked = Cell::new(0);
        let stopped = &groves.stopped;
        stopped
            .apply_partial_batch(
                ops(),
                None,
                |_, _| {
                    refused_inside(stopped, &stopped_tx, &asked);
                    Ok(vec![])
                },
                Some(&stopped_tx),
                &GROVE_V6,
            )
            .unwrap()
            .expect("the partial batch is applied");
        assert_eq!(asked.get(), 1);
        assert_eq!(
            as_set(groves.marks(&stopped_tx)),
            set_of(&[&[b"a", b"b"], at])
        );
        groves.end_alike(carried_tx, stopped_tx, HOSTS);
    }
}

/// From inside a callback a transaction is read and no more: every write
/// that takes a transaction of its caller's is refused there, and the
/// batch it was asked from is applied as if it had not been asked.
#[test]
fn a_write_from_inside_a_callback_is_refused() {
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    let ops = || vec![insert(&[b"a"], b"k2", item(b"second"))];
    (groves.carried)
        .apply_partial_batch(ops(), None, |_, _| Ok(vec![]), Some(&carried_tx), &GROVE_V5)
        .unwrap()
        .expect("the partial batch of grove version 5");
    let asked = Cell::new(0);
    let stopped = &groves.stopped;
    stopped
        .apply_partial_batch(
            ops(),
            None,
            |_, _| {
                asked.set(writes_refused_inside(stopped, &stopped_tx));
                // What is read from inside the callback is read.
                (stopped.get(&[b"a" as &[u8], b"b"], b"k", Some(&stopped_tx), &GROVE_V6))
                    .unwrap()
                    .expect("a read from inside the callback");
                Ok(vec![])
            },
            Some(&stopped_tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the partial batch is applied");
    assert_eq!(
        asked.get(),
        24 + usize::from(cfg!(feature = "unsafe-dump-load"))
    );
    assert_eq!(
        as_set(groves.marks(&stopped_tx)),
        set_of(&[&[b"a"], &[b"a", b"b"]])
    );
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// A transaction is written on one grove version from a write that stops
/// to the finalize after it. A write of grove version 5 there would open a
/// subtree by its host, which is behind, and carry a root of its own over
/// the one the boundary keeps. Every write of the trees that takes a
/// transaction of its caller's is refused on grove version 5 while a mark
/// stands in the transaction, for nothing, and says that the transaction
/// is not finalized. The marks stand as they stood, the finalize carries
/// what stopped, and the grove is the one grove version 5 leaves after
/// that write alone.
#[test]
fn a_write_of_grove_version_5_is_refused_while_a_mark_stands() {
    let not_finalized = |result: &Result<(), Error>| {
        matches!(
            result,
            Err(Error::NotFinalized(asked))
                if *asked == crate::propagation::A_WRITE_THAT_CARRIES_TO_THE_ROOT
        )
    };
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    let marks = groves.marks(&stopped_tx);
    let asked = writes_of_the_trees(&groves.stopped, &stopped_tx, &GROVE_V5);
    assert_eq!(
        asked.len(),
        23 + usize::from(cfg!(feature = "unsafe-dump-load"))
    );
    for (asked, result) in &asked {
        assert!(not_finalized(result), "{asked}: {result:?}");
    }
    assert_eq!(groves.marks(&stopped_tx), marks);
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// A call of grove version 5 has its callbacks noted nowhere, and its
/// caller may write the transaction from inside one. A write of grove
/// version 6 there stops and puts a mark that was not there when the call
/// began. The call would then put what it holds over that write and carry
/// a root of its own to the root of the grove, while the boundary keeps
/// the root of the write that stopped: where the call puts back what the
/// subtree held, the host is as it was, and a finalize would name the
/// stopped write's root over what the call stored. So a call that runs
/// code of its caller asks for marks once more when that code has run:
/// it is refused, with nothing of it applied, and says that the
/// transaction is not finalized. The grove is the one grove version 5
/// leaves after the write of the callback alone.
#[test]
fn a_call_of_grove_version_5_is_refused_where_its_callback_stopped_a_write() {
    let not_finalized = |result: &Result<(), Error>| {
        matches!(
            result,
            Err(Error::NotFinalized(asked))
                if *asked == crate::propagation::A_WRITE_THAT_CARRIES_TO_THE_ROOT
        )
    };
    let callbacks = [
        "for the flags of a batch",
        "for a removal of a batch",
        "between the segments of a partial batch",
        "for a removal of a delete",
    ];
    for callback in callbacks {
        let groves = Groves::built_by(build);
        let carried_tx = groves.carried.start_transaction();
        let stopped_tx = groves.stopped.start_transaction();
        let stopped = &groves.stopped;
        let b: &[&[u8]] = &[b"a", b"b"];
        let called = Cell::new(0);
        let stop = || {
            if called.replace(called.get() + 1) == 0 {
                (stopped.insert(
                    b,
                    b"i",
                    item(b"another"),
                    None,
                    Some(&stopped_tx),
                    &GROVE_V6,
                ))
                .unwrap()
                .expect("a write of grove version 6 from inside the callback");
            }
        };
        let refused = match callback {
            "for the flags of a batch" => stopped
                .apply_batch_with_element_flags_update(
                    vec![insert(ROOT, b"f", flagged(b"a longer value"))],
                    None,
                    |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
                        stop();
                        Ok(false)
                    },
                    not_sectioned,
                    Some(&stopped_tx),
                    &GROVE_V5,
                )
                .unwrap(),
            "for a removal of a batch" => stopped
                .apply_batch_with_element_flags_update(
                    vec![QualifiedGroveDbOp::delete_op(vec![], b"f".to_vec())],
                    None,
                    flags_as_they_are,
                    |flags: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
                        stop();
                        not_sectioned(flags, key_bytes, value_bytes)
                    },
                    Some(&stopped_tx),
                    &GROVE_V5,
                )
                .unwrap(),
            // The first segment puts back what the subtree holds, which
            // leaves the host of the subtree as it was.
            "between the segments of a partial batch" => stopped
                .apply_partial_batch(
                    vec![insert(b, b"i", item(b"in b"))],
                    None,
                    |_, _| {
                        stop();
                        Ok(vec![])
                    },
                    Some(&stopped_tx),
                    &GROVE_V5,
                )
                .unwrap(),
            _ => stopped
                .delete_with_sectional_storage_function(
                    ROOT.into(),
                    b"f",
                    None,
                    Some(&stopped_tx),
                    &mut |flags: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
                        stop();
                        not_sectioned(flags, key_bytes, value_bytes)
                    },
                    &GROVE_V5,
                )
                .unwrap(),
        };
        assert!(called.get() > 0, "the caller was called {callback}");
        assert!(not_finalized(&refused), "{callback}: {refused:?}");
        assert_eq!(
            as_set(groves.marks(&stopped_tx)),
            set_of(&[b]),
            "{callback}"
        );
        let held = (stopped.get(b, b"i", Some(&stopped_tx), &GROVE_V6).unwrap())
            .expect("what the callback wrote");
        assert_eq!(held, item(b"another"), "{callback}");
        let flagged_one = (stopped
            .get(ROOT, b"f", Some(&stopped_tx), &GROVE_V6)
            .unwrap())
        .expect("what the call would have written over");
        assert_eq!(flagged_one, flagged(b"first"), "{callback}");
        (groves.carried)
            .insert(
                b,
                b"i",
                item(b"another"),
                None,
                Some(&carried_tx),
                &GROVE_V5,
            )
            .unwrap()
            .expect("the write of the callback, on grove version 5");
        groves.end_alike(carried_tx, stopped_tx, HOSTS);
    }
}

/// A batch asks its caller for the flags of a value it replaces while the
/// nodes it changed are not applied: here the root Merk, which holds the
/// host of the Merk above the write that stopped.
#[test]
fn a_finalize_from_inside_the_callback_for_flags_of_a_batch_is_refused() {
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    let ops = || vec![insert(ROOT, b"f", flagged(b"a longer value"))];
    (groves.carried)
        .apply_batch_with_element_flags_update(
            ops(),
            None,
            flags_as_they_are,
            not_sectioned,
            Some(&carried_tx),
            &GROVE_V5,
        )
        .unwrap()
        .expect("the batch of grove version 5");
    let asked = Cell::new(0);
    let stopped = &groves.stopped;
    stopped
        .apply_batch_with_element_flags_update(
            ops(),
            None,
            |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
                refused_inside(stopped, &stopped_tx, &asked);
                Ok(false)
            },
            not_sectioned,
            Some(&stopped_tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the batch is applied");
    assert!(asked.get() > 0, "the caller was asked for flags");
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// A batch asks its caller how the bytes of a removal are split, with the
/// nodes it changed not applied.
#[test]
fn a_finalize_from_inside_the_callback_for_a_removal_of_a_batch_is_refused() {
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    let ops = || vec![QualifiedGroveDbOp::delete_op(vec![], b"f".to_vec())];
    (groves.carried)
        .apply_batch_with_element_flags_update(
            ops(),
            None,
            flags_as_they_are,
            not_sectioned,
            Some(&carried_tx),
            &GROVE_V5,
        )
        .unwrap()
        .expect("the batch of grove version 5");
    let asked = Cell::new(0);
    let stopped = &groves.stopped;
    stopped
        .apply_batch_with_element_flags_update(
            ops(),
            None,
            flags_as_they_are,
            |flags: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
                refused_inside(stopped, &stopped_tx, &asked);
                not_sectioned(flags, key_bytes, value_bytes)
            },
            Some(&stopped_tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the batch is applied");
    assert!(asked.get() > 0, "the caller was asked to split a removal");
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// The callbacks of a batch in two segments for flags and for a removal
/// are its caller's as those of any batch, and so is the one between its
/// segments.
#[test]
fn a_finalize_from_inside_each_callback_of_a_partial_batch_is_refused() {
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    let ops = || {
        vec![
            insert(ROOT, b"f", flagged(b"a longer value")),
            QualifiedGroveDbOp::delete_op(vec![], b"g".to_vec()),
        ]
    };
    (groves.carried)
        .apply_partial_batch_with_element_flags_update(
            ops(),
            None,
            flags_as_they_are,
            not_sectioned,
            |_, _| Ok(vec![]),
            Some(&carried_tx),
            &GROVE_V5,
        )
        .unwrap()
        .expect("the partial batch of grove version 5");
    let (for_flags, for_a_removal, between) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let stopped = &groves.stopped;
    stopped
        .apply_partial_batch_with_element_flags_update(
            ops(),
            None,
            |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
                refused_inside(stopped, &stopped_tx, &for_flags);
                Ok(false)
            },
            |flags: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
                refused_inside(stopped, &stopped_tx, &for_a_removal);
                not_sectioned(flags, key_bytes, value_bytes)
            },
            |_, _| {
                refused_inside(stopped, &stopped_tx, &between);
                Ok(vec![])
            },
            Some(&stopped_tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the partial batch is applied");
    assert!(for_flags.get() > 0, "the caller was asked for flags");
    assert!(for_a_removal.get() > 0, "the caller was asked to split");
    assert_eq!(between.get(), 1);
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// A delete asks its caller how the bytes of the removal are split, with
/// the nodes it changed not applied.
#[test]
fn a_finalize_from_inside_the_callback_for_a_removal_of_a_delete_is_refused() {
    let groves = Groves::built_by(build);
    let (carried_tx, stopped_tx) = with_a_write_that_stopped(&groves);
    (groves.carried)
        .delete_with_sectional_storage_function(
            ROOT.into(),
            b"f",
            None,
            Some(&carried_tx),
            &mut not_sectioned,
            &GROVE_V5,
        )
        .unwrap()
        .expect("the delete of grove version 5");
    let asked = Cell::new(0);
    let stopped = &groves.stopped;
    stopped
        .delete_with_sectional_storage_function(
            ROOT.into(),
            b"f",
            None,
            Some(&stopped_tx),
            &mut |flags: &mut ElementFlags, key_bytes: u32, value_bytes: u32| {
                refused_inside(stopped, &stopped_tx, &asked);
                not_sectioned(flags, key_bytes, value_bytes)
            },
            &GROVE_V6,
        )
        .unwrap()
        .expect("the delete is applied");
    assert!(asked.get() > 0, "the caller was asked to split a removal");
    assert_eq!(as_set(groves.marks(&stopped_tx)), set_of(&[&[b"a", b"b"]]));
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
}

/// A transaction is noted while a callback of a call on it runs, and no
/// longer: on a grove version whose writes stop, and for a transaction of
/// the caller's. A call of a grove version that carries to the root has
/// its callbacks noted nowhere, and a callback is noted on no other
/// transaction than its own.
#[test]
fn a_callback_is_noted_while_it_runs_where_writes_stop() {
    use crate::propagation::callback_runs_on;

    let groves = Groves::built_by(build);
    let db = &groves.stopped;
    let tx = db.start_transaction();
    let other = db.start_transaction();
    let noted = Cell::new(Vec::new());
    let mut number = 0u8;
    let mut replaced = |transaction: Option<&Transaction>, grove_version: &GroveVersion| {
        number += 1;
        let ops = vec![insert(ROOT, b"f", flagged(&[number; 9]))];
        db.apply_batch_with_element_flags_update(
            ops,
            None,
            |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
                let mut seen = noted.take();
                seen.push((callback_runs_on(&tx), callback_runs_on(&other)));
                noted.set(seen);
                Ok(false)
            },
            not_sectioned,
            transaction,
            grove_version,
        )
        .unwrap()
        .expect("the batch is applied");
        assert!(!callback_runs_on(&tx) && !callback_runs_on(&other));
        let seen = noted.take();
        assert!(!seen.is_empty(), "the caller was asked for flags");
        assert!(seen.windows(2).all(|pair| pair[0] == pair[1]));
        seen[0]
    };
    assert_eq!(replaced(Some(&tx), &GROVE_V6), (true, false));
    assert_eq!(replaced(Some(&tx), &GROVE_V5), (false, false));
    assert_eq!(replaced(Some(&other), &GROVE_V6), (false, true));
    assert_eq!(replaced(None, &GROVE_V6), (false, false));
}

/// A write scope that was open before the call is of the same
/// transaction. A write through its view from inside a callback of a call
/// on the transaction is refused before it reads anything, so that the
/// scope claims nothing by it: here the view is asked for every write
/// there is, of the tree that the batch itself writes among others, and
/// the batch is applied. A merge of such a scope is refused too, and the
/// scope ends as one that is dropped. Outside the callback the view writes
/// and the scope merges. A view is said to be of its transaction from the
/// open of its scope to the end of it, however it ends.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_through_a_scope_of_the_transaction_from_inside_a_callback_is_refused() {
    let groves = Groves::built_by(build);
    let db = &groves.stopped;
    let tx = db.start_transaction();
    let views = || {
        let place = crate::propagation::in_flight::place(&tx);
        crate::propagation::in_flight::views_of(place)
    };
    assert_eq!(views(), 0);
    let scope = db.engine().open_write_scope(&tx).expect("a write scope");
    let beside = Cell::new(Some(
        (db.engine().open_write_scope(&tx)).expect("a write scope beside it"),
    ));
    assert_eq!(views(), 2);
    let view = crate::LigninEngine::scope_transaction(&scope);
    let through_the_view =
        |at: &[&[u8]], key: &[u8]| db.insert(at, key, item(b"w"), None, Some(view), &GROVE_V6);
    let asked = Cell::new(0);
    db.apply_partial_batch(
        vec![insert(&[b"a"], b"k2", item(b"second"))],
        None,
        |_, _| {
            let refused = through_the_view(&[b"a"], b"w1");
            is_the_refusal("an insert through the view", &refused.value);
            assert_eq!(refused.cost, OperationCost::default());
            let writes = writes_refused_inside(db, view);
            assert_eq!(writes, 24 + usize::from(cfg!(feature = "unsafe-dump-load")));
            is_the_refusal(
                "a finalize through the view",
                &db.finalize(view, &GROVE_V6).value,
            );
            let beside = beside.take().expect("the scope beside");
            let merged = db.engine().merge_write_scope(beside);
            assert!(
                matches!(
                    &merged,
                    Err(grovedb_storage::Error::NotSupported(said))
                        if said.contains("from inside a callback")
                ),
                "{merged:?}"
            );
            asked.set(asked.get() + 1);
            Ok(vec![])
        },
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the partial batch is applied");
    assert_eq!(asked.get(), 1);
    assert_eq!(views(), 1, "the scope whose merge was refused has ended");
    (through_the_view(&[b"d"], b"w2").unwrap()).expect("the view writes outside a callback");
    (db.engine().merge_write_scope(scope)).expect("the scope is merged");
    assert_eq!(views(), 0);
    let rolled_back = db.engine().open_write_scope(&tx).expect("a write scope");
    let dropped = db.engine().open_write_scope(&tx).expect("a write scope");
    assert_eq!(views(), 2);
    (db.engine().rollback_write_scope(rolled_back)).expect("a rollback of the scope");
    drop(dropped);
    assert_eq!(views(), 0);
    assert_eq!(as_set(groves.marks(&tx)), set_of(&[&[b"a"], &[b"d"]]));
    let absent = db
        .get(&[b"a" as &[u8]], b"w1", Some(&tx), &GROVE_V6)
        .unwrap();
    assert!(
        matches!(absent, Err(Error::PathKeyNotFound(_))),
        "{absent:?}"
    );
    db.finalize(&tx, &GROVE_V6).unwrap().expect("a finalize");
    let issues = db
        .verify_grovedb(Some(&tx), true, false, &GROVE_V6)
        .expect("the grove is verified");
    assert!(issues.is_empty(), "{issues:?}");
}

/// A call that is made through the view of a scope notes the view. From
/// inside its callback the view is not written, by `GroveDb` or by the
/// engine: each asks about the transaction it is handed, which is the
/// view. The scope then merges, and the grove is the one of the same
/// write on the transaction.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_call_through_the_view_of_a_scope_is_not_written_from_inside_its_callback() {
    let groves = Groves::built_by(build);
    let ops = || vec![insert(ROOT, b"f", flagged(b"a longer value"))];
    let carried_tx = groves.carried.start_transaction();
    (groves.carried)
        .apply_batch_with_element_flags_update(
            ops(),
            None,
            flags_as_they_are,
            not_sectioned,
            Some(&carried_tx),
            &GROVE_V5,
        )
        .unwrap()
        .expect("the batch of grove version 5");
    let db = &groves.stopped;
    let tx = db.start_transaction();
    let scope = db.engine().open_write_scope(&tx).expect("a write scope");
    let view = crate::LigninEngine::scope_transaction(&scope);
    let asked = Cell::new(0);
    db.apply_batch_with_element_flags_update(
        ops(),
        None,
        |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
            refused_inside(db, view, &asked);
            Ok(false)
        },
        not_sectioned,
        Some(view),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the batch is applied through the view");
    assert!(asked.get() > 0, "the caller was asked for flags");
    (db.engine().merge_write_scope(scope)).expect("the scope is merged");
    for key in [b"beside".as_slice(), b"by the engine"] {
        let read = db.get_aux(key, Some(&tx)).unwrap().expect("a read");
        assert_eq!(read, None, "nothing was written beside the trees");
    }
    db.finalize(&tx, &GROVE_V6).unwrap().expect("a finalize");
    assert_eq!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
        (groves.carried)
            .root_hash(Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap()
    );
}

/// `GroveDb` refuses by itself. On an engine around another, whose
/// transaction is at another place than the one it hands the engine
/// inside, the engine inside finds no callback on what it is handed and
/// refuses nothing, and the engine around asks nothing: what is refused
/// from inside a callback here is refused by the call of `GroveDb`, which
/// has the transaction that was noted.
#[test]
fn grovedb_refuses_by_itself_where_its_engine_hands_on_a_transaction_that_is_elsewhere() {
    use crate::tests::{elsewhere_engine::Elsewhere, SuiteEngine};

    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<Elsewhere<SuiteEngine>>::open_with_engine(dir.path()).expect("a database");
    let a: &[&[u8]] = &[b"a"];
    for (at, key, element) in [
        (ROOT, b"a", Element::empty_tree()),
        (ROOT, b"f", flagged(b"first")),
        (a, b"i", item(b"in a")),
    ] {
        (db.insert(at, key, element, None, None, &GROVE_V5).unwrap()).expect("the grove is built");
    }
    let tx = db.start_transaction();
    (db.insert(a, b"k", item(b"k"), None, Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("a write that stops");
    db.set_savepoint(&tx).expect("a savepoint");
    let asked = Cell::new(0);
    db.apply_batch_with_element_flags_update(
        vec![insert(ROOT, b"f", flagged(b"a longer value"))],
        None,
        |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
            let new = || item(b"new");
            let ops = || vec![insert(a, b"n", new())];
            is_the_refusal("a rollback to a savepoint", &db.rollback_to_savepoint(&tx));
            is_the_refusal("a rollback", &db.rollback_transaction(&tx));
            is_the_refusal("a finalize", &db.finalize(&tx, &GROVE_V6).value);
            let given = db.give_boundary(&path(&[b"a"]), &tx, &GROVE_V6);
            is_the_refusal("a boundary", &given);
            for grove_version in [&GROVE_V6, &GROVE_V5] {
                let put = db.insert(a, b"n", new(), None, Some(&tx), grove_version);
                is_the_refusal("an insert", &put.value);
                let batch = db.apply_batch(ops(), None, Some(&tx), grove_version);
                is_the_refusal("a batch", &batch.value);
                let removed = db.delete(a, b"i", None, Some(&tx), grove_version);
                is_the_refusal("a delete", &removed.value);
            }
            let beside = db.put_aux(b"beside", b"1", None, Some(&tx));
            is_the_refusal("a record beside the trees", &beside.value);
            asked.set(asked.get() + 1);
            Ok(false)
        },
        not_sectioned,
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the batch is applied");
    assert!(asked.get() > 0, "the caller was asked for flags");
    assert!(!db.is_finalized(Some(&tx)).unwrap());
    db.finalize(&tx, &GROVE_V6).unwrap().expect("a finalize");
    (db.get(a, b"k", Some(&tx), &GROVE_V6).unwrap()).expect("the write before the savepoint");
    let absent = db.get(a, b"n", Some(&tx), &GROVE_V6).unwrap();
    assert!(
        matches!(absent, Err(Error::PathKeyNotFound(_))),
        "{absent:?}"
    );
    (db.commit_transaction(tx).unwrap()).expect("a finalized transaction commits");
    let issues = db
        .verify_grovedb(None, true, false, &GROVE_V6)
        .expect("the grove is verified");
    assert!(issues.is_empty(), "{issues:?}");
}

/// An undo scope that is open over a call that calls back is not rolled
/// back from inside the callback. The engine refuses it on every engine,
/// and on LigninDB and on the engine that is one of two so does the method
/// of the transaction itself, which is what a caller that names its engine
/// calls. The scope stays open with its writes. After the call it is
/// rolled back, and the write that stopped inside it leaves with its mark.
#[test]
fn an_undo_scope_is_not_rolled_back_from_inside_a_callback() {
    let dir = tempfile::tempdir().expect("a directory");
    let db: GroveDb = GroveDb::open_with_engine(dir.path()).expect("a database");
    let a: &[&[u8]] = &[b"a"];
    for (at, key, element) in [
        (ROOT, b"a", Element::empty_tree()),
        (ROOT, b"f", flagged(b"first")),
        (a, b"i", item(b"in a")),
    ] {
        (db.insert(at, key, element, None, None, &GROVE_V5).unwrap()).expect("the grove is built");
    }
    let tx = db.start_transaction();
    let engine = db.engine();
    engine.begin_undo_scope(&tx).expect("a scope is opened");
    (db.insert(a, b"k", item(b"k"), None, Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("a write that stops");
    assert!(!db.is_finalized(Some(&tx)).unwrap());
    let asked = Cell::new(0);
    db.apply_batch_with_element_flags_update(
        vec![insert(ROOT, b"f", flagged(b"a longer value"))],
        None,
        |_: &StorageCost, _: Option<ElementFlags>, _: &mut ElementFlags| {
            is_the_engines_refusal(
                "the engine's rollback of an undo scope",
                engine.rollback_undo_scope(&tx),
            );
            #[cfg(any(
                grovedb_test_engine = "lignin",
                grovedb_test_engine = "either-rocksdb",
                grovedb_test_engine = "either-lignin"
            ))]
            is_the_engines_refusal(
                "the transaction's rollback of an undo scope",
                tx.rollback_undo_scope(),
            );
            assert_eq!(engine.undo_scope_depth(&tx), 1);
            asked.set(asked.get() + 1);
            Ok(false)
        },
        not_sectioned,
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the batch is applied");
    assert!(asked.get() > 0, "the caller was asked for flags");
    (db.get(a, b"k", Some(&tx), &GROVE_V6).unwrap()).expect("the write of the scope");

    engine.rollback_undo_scope(&tx).expect("the scope is open");
    assert_eq!(
        (engine.undo_scope_depth(&tx), engine.is_poisoned(&tx)),
        (0, false)
    );
    assert!(
        db.is_finalized(Some(&tx)).unwrap(),
        "the mark of the write that stopped left with the write"
    );
    let absent = db.get(a, b"k", Some(&tx), &GROVE_V6).unwrap();
    assert!(
        matches!(absent, Err(Error::PathKeyNotFound(_))),
        "{absent:?}"
    );
    (db.commit_transaction(tx).unwrap()).expect("a commit");
    let issues = db
        .verify_grovedb(None, true, false, &GROVE_V6)
        .expect("the grove is verified");
    assert!(issues.is_empty(), "{issues:?}");
}

/// The engine's own refusal of a write through the view of a scope of a
/// transaction that a callback runs on, where it would apply a group of
/// batches and where it would adopt restored subtrees: for a caller that
/// writes through the engine and not through `GroveDb`.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn the_engine_applies_no_group_through_a_scope_from_inside_a_callback() {
    use grovedb_path::SubtreePath;
    use grovedb_storage::FlatStore;

    #[allow(unused_imports)]
    use crate::engine::SubtreeHandle;

    let groves = Groves::built_by(build);
    let db = &groves.stopped;
    let engine = db.engine();
    let tx = db.start_transaction();
    let scope = engine.open_write_scope(&tx).expect("a write scope");
    let view = crate::LigninEngine::scope_transaction(&scope);
    let put_by_the_engine = || {
        let batch = Default::default();
        let d: &[&[u8]] = &[b"d"];
        let handle = (engine.subtree(SubtreePath::from(d), Some(&batch), view)).unwrap();
        (handle.meta().put(b"beside", b"1", None).unwrap()).expect("a record is staged");
        drop(handle);
        engine.apply_batch(batch, view).unwrap()
    };
    let asked = Cell::new(0);
    db.apply_partial_batch(
        vec![insert(&[b"a"], b"k2", item(b"second"))],
        None,
        |_, _| {
            is_the_engines_refusal("a group through the view", put_by_the_engine());
            // The adoption of restored subtrees is a write of the engine
            // too, through the view and on the transaction.
            let d: &[&[u8]] = &[b"d"];
            for (asked, through) in [("the view", view), ("the transaction", &tx)] {
                is_the_engines_refusal(
                    asked,
                    engine.adopt_restored_subtrees(SubtreePath::from(d), through),
                );
            }
            asked.set(asked.get() + 1);
            Ok(vec![])
        },
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the partial batch is applied");
    assert_eq!(asked.get(), 1);
    put_by_the_engine().expect("the engine applies it outside a callback");
    engine
        .merge_write_scope(scope)
        .expect("the scope is merged");
}

/// The `.rs` files under `directory`, but for the tests.
fn sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("a directory of the source") {
        let path = entry.expect("an entry of the source").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && !name.ends_with("_tests") {
                sources(&path, found);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            found.push(path);
        }
    }
}

/// A write that takes a transaction of its caller's takes it up with
/// `TxRef::new`, which starts one where it was given none. The check is of
/// the source: wherever an operation takes a transaction up so, it has
/// asked whether a callback runs on it, or noted its own callbacks, which
/// asks the same, in the lines of its function before that one. An
/// operation that is added the same way without it fails here. An
/// operation that is given its transaction by reference takes none up, and
/// is not found by this reading: those there are, are asked by the tests
/// of the callbacks.
#[test]
fn every_write_that_takes_up_a_transaction_asks_whether_a_callback_runs_on_it() {
    // Taken up with nothing asked in the function: a clear, whose
    // dispatcher asks before either version, and a read.
    let asked_elsewhere = [
        "operations/delete/clear_subtree/v0.rs",
        "operations/delete/clear_subtree/v1.rs",
        "element/local_offset_read.rs",
    ];
    let begins_a_function = |line: &str| {
        let line = line.trim_start();
        let line = line.strip_prefix("pub(crate) ").unwrap_or(line);
        let line = line.strip_prefix("pub(super) ").unwrap_or(line);
        let line = line.strip_prefix("pub ").unwrap_or(line);
        line.starts_with("fn ")
    };
    // A write of the trees asks by `refuse_a_write`, which asks for the
    // callback and for a mark that a write of this grove version may not
    // pass. A write of a record beside the trees carries nothing, and
    // asks for the callback alone.
    let beside_the_trees = "operations/auxiliary.rs";
    let asks = |name: &str, line: &str| {
        let asked = match name == beside_the_trees {
            true => "refuse_inside_a_callback(",
            false => "refuse_a_write(",
        };
        !line.trim_start().starts_with("//") && line.contains(asked)
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let (mut asking, mut elsewhere) = (0, 0);
    for file in files {
        let name = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).expect("a file of the source");
        let lines: Vec<&str> = text.lines().collect();
        for (number, line) in lines.iter().enumerate() {
            if !line.contains("TxRef::new(") || line.trim_start().starts_with("//") {
                continue;
            }
            if asked_elsewhere.contains(&name.as_str()) {
                elsewhere += 1;
                continue;
            }
            let begins = (lines[..number].iter())
                .rposition(|before| begins_a_function(before))
                .unwrap_or_else(|| panic!("{name}:{}: in no function", number + 1));
            assert!(
                (lines[begins..number].iter()).any(|before| asks(&name, before)),
                "{name}:{}: a transaction is taken up for a write with nothing asked before it",
                number + 1
            );
            asking += 1;
        }
    }
    assert_eq!(
        (asking, elsewhere),
        (20, 3),
        "the places the source was read at"
    );
    let dispatcher = std::fs::read_to_string(root.join("operations/delete/clear_subtree/mod.rs"))
        .expect("the dispatcher of a clear");
    assert!(dispatcher.lines().any(|line| asks("", line)));
}
