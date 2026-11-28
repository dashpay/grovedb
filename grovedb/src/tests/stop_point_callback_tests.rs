//! A finalize from inside a call that calls its caller back.
//!
//! A batch and a delete call their caller while they hold changes that are
//! not applied: for the flags of a value, for how the bytes of a removal
//! are split, and a batch in two segments for its second segment. A
//! finalize of the same transaction from inside such a callback is
//! refused, for nothing. The call goes on, and what it wrote is carried by
//! a finalize after it: the grove then is the one grove version 5 leaves
//! after the same writes.

use std::{cell::Cell, collections::BTreeSet};

use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes, StorageCost},
    OperationCost,
};
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_batch_support::{insert, path, Groves, Path, ROOT};
use crate::{batch::QualifiedGroveDbOp, Element, ElementFlags, Error, GroveDb, Transaction};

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
/// each of the three, and in the root Merk an item `f` with flags.
fn build(db: &GroveDb, grove_version: &GroveVersion) {
    let put = |at: &[&[u8]], key: &[u8], element: Element| {
        db.insert(at, key, element, None, None, grove_version)
            .unwrap()
            .expect("the grove is built");
    };
    put(ROOT, b"a", Element::empty_tree());
    put(ROOT, b"d", Element::empty_tree());
    put(ROOT, b"f", flagged(b"first"));
    put(&[b"a"], b"b", Element::empty_tree());
    put(&[b"a"], b"i", item(b"in a"));
    put(&[b"a", b"b"], b"i", item(b"in b"));
    put(&[b"d"], b"i", item(b"in d"));
}

/// The elements that every test here reads from both groves at its end.
const HOSTS: &[(&[&[u8]], &[u8])] = &[(&[b"a"], b"b"), (&[], b"a"), (&[], b"d")];

/// Asks for a finalize of `tx` as a callback of a call on it does. It is
/// refused for nothing, and the marks stand as they stood.
fn refused_inside(db: &GroveDb, tx: &Transaction, asked: &Cell<usize>) {
    let marks = super::stop_point_batch_support::marks(db, tx);
    let finalize = db.finalize(tx, &GROVE_V6);
    assert!(
        matches!(
            &finalize.value,
            Err(Error::NotSupported(said)) if said.contains("calls its caller back")
        ),
        "{:?}",
        finalize.value
    );
    assert_eq!(finalize.cost, OperationCost::default());
    assert_eq!(super::stop_point_batch_support::marks(db, tx), marks);
    asked.set(asked.get() + 1);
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

/// The same after a write that the caller makes in the callback, into a
/// Merk under the one the first segment changed: that write stops at its
/// own Merk, and the finalize after it is refused all the same.
#[test]
fn a_finalize_from_inside_the_caller_of_a_partial_batch_is_refused_after_a_write_of_the_caller() {
    let groves = Groves::built_by(build);
    let carried_tx = groves.carried.start_transaction();
    let stopped_tx = groves.stopped.start_transaction();
    let ops = || vec![insert(&[b"a"], b"k", item(b"first"))];
    let below = |db: &GroveDb, tx: &Transaction, grove_version: &GroveVersion| {
        (db.insert(
            &[b"a" as &[u8], b"b"],
            b"m",
            item(b"second"),
            None,
            Some(tx),
            grove_version,
        ))
        .unwrap()
        .expect("the write of the caller");
    };
    let carried = &groves.carried;
    carried
        .apply_partial_batch(ops(), None, |_, _| Ok(vec![]), Some(&carried_tx), &GROVE_V5)
        .unwrap()
        .expect("the partial batch of grove version 5");
    below(carried, &carried_tx, &GROVE_V5);

    let asked = Cell::new(0);
    let stopped = &groves.stopped;
    stopped
        .apply_partial_batch(
            ops(),
            None,
            |_, _| {
                below(stopped, &stopped_tx, &GROVE_V6);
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
        set_of(&[&[b"a"], &[b"a", b"b"]])
    );
    groves.end_alike(carried_tx, stopped_tx, HOSTS);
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

/// A call is noted while it runs and no longer: on a grove version whose
/// writes stop, and through a transaction of its caller's. A call of a
/// grove version that carries to the root is noted nowhere, and neither is
/// one that has a transaction of its own.
#[test]
fn a_call_that_calls_back_is_noted_while_it_runs_where_writes_stop() {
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
                seen.push((db.calls.has_one_on(&tx), db.calls.how_many()));
                noted.set(seen);
                Ok(false)
            },
            not_sectioned,
            transaction,
            grove_version,
        )
        .unwrap()
        .expect("the batch is applied");
        assert_eq!(db.calls.how_many(), 0, "no call is open after it");
        let seen = noted.take();
        assert!(!seen.is_empty(), "the caller was asked for flags");
        assert!(seen.windows(2).all(|pair| pair[0] == pair[1]));
        seen[0]
    };
    assert_eq!(replaced(Some(&tx), &GROVE_V6), (true, 1));
    assert_eq!(replaced(Some(&tx), &GROVE_V5), (false, 0));
    assert_eq!(replaced(Some(&other), &GROVE_V6), (false, 1));
    assert_eq!(replaced(None, &GROVE_V6), (false, 0));
}
