//! Stop points and finalize on the operations that write the element of a
//! tree from what the element names, and on the reads that take the root
//! of a secondary of an indexed tree from its element.

use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_ops_common::{put, Twins, EMPTY};
use crate::{operations::insert::InsertOptions, Element, Error, GroveDb, TransactionArg};

fn item(value: u8) -> Element {
    Element::new_item(vec![value])
}

fn refused_until_a_finalize<T: std::fmt::Debug>(result: Result<T, Error>) {
    match result {
        Err(Error::NotSupported(why)) => assert!(why.contains("a finalize is needed"), "{why}"),
        other => panic!("refused until a finalize: {other:?}"),
    }
}

/// Two trees with a sum, `s` and `o`: `s` holds a sum item and a tree with
/// a sum that holds one, and `o` a sum item.
fn sums(db: &GroveDb) {
    let v = &GROVE_V5;
    put(db, EMPTY, b"s", Element::empty_sum_tree(), None, v);
    put(db, EMPTY, b"o", Element::empty_sum_tree(), None, v);
    put(db, &[b"s"], b"a", Element::new_sum_item(5), None, v);
    put(db, &[b"s"], b"n", Element::empty_sum_tree(), None, v);
    put(db, &[b"s", b"n"], b"b", Element::new_sum_item(1), None, v);
    put(db, &[b"o"], b"a", Element::new_sum_item(3), None, v);
}

/// `insert_if_changed_value` holds the element it is given to the one that
/// is stored. The element of a tree that a write stopped at or under is
/// behind: here the tree was empty at the last finalize, and its element
/// still says so. A tree is held to it once a finalize has carried it,
/// and until then the call is refused: before it reads the element, since
/// a mark at or under the key says that a tree is there, and for nothing.
/// An item is held to the item that is there, mark or none.
#[test]
fn an_insert_of_a_tree_if_its_element_changed_is_refused_while_a_mark_stands_at_or_under_the_tree()
{
    let made = |db: &GroveDb| {
        let v = &GROVE_V5;
        put(db, EMPTY, b"a", Element::empty_tree(), None, v);
        put(db, &[b"a"], b"b", Element::empty_tree(), None, v);
        put(db, &[b"a"], b"i", item(1), None, v);
    };
    let twins = Twins::made_by(made);
    let open = twins.open();
    open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k", item(3), tx, v));
    open.marked(&[&[b"a", b"b"]]);
    let a: &[&[u8]] = &[b"a"];
    fn if_changed<'db>(
        db: &'db GroveDb,
        key: &[u8],
        element: Element,
        tx: TransactionArg<'db, '_>,
        v: &GroveVersion,
    ) -> Result<(bool, Option<Element>), Error> {
        let a: &[&[u8]] = &[b"a"];
        db.insert_if_changed_value(a, key, element, tx, v).unwrap()
    }
    // Grove version 5 finds a tree that names a root where an empty one is
    // given, and does not write over a tree.
    let carried = if_changed(
        open.carried(),
        b"b",
        Element::empty_tree(),
        Some(&open.carried_tx),
        &GROVE_V5,
    );
    assert!(
        matches!(carried, Err(Error::OverrideNotAllowed(_))),
        "{carried:?}"
    );
    for tree in [b"b".as_slice(), b"a"] {
        let (at, key): (&[&[u8]], &[u8]) = match tree {
            b"b" => (a, b"b"),
            _ => (EMPTY, b"a"),
        };
        let refused = (open.stopped()).insert_if_changed_value(
            at,
            key,
            Element::empty_tree(),
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        assert_eq!(
            refused.cost,
            grovedb_costs::OperationCost::default(),
            "the refusal reads no element"
        );
        refused_until_a_finalize(refused.value);
    }
    let same = open.both_answer(|db, tx, v| if_changed(db, b"i", item(1), tx, v).expect("an item"));
    assert_eq!(same, (false, None));
    open.marked(&[&[b"a", b"b"]]);
    open.is_not_finalized();
    open.finalize();
    let stopped = if_changed(
        open.stopped(),
        b"b",
        Element::empty_tree(),
        Some(&open.stopped_tx),
        &GROVE_V6,
    );
    assert!(
        matches!(stopped, Err(Error::OverrideNotAllowed(_))),
        "{stopped:?}"
    );
    open.close_finalized_or_not();
}

/// A tree with a sum, `p`, that holds a tree with a sum, `c`, with one sum
/// item `m` of `in_c`.
fn sum_under_a_sum(in_c: i64) -> impl Fn(&GroveDb) {
    move |db: &GroveDb| {
        let v = &GROVE_V5;
        put(db, EMPTY, b"p", Element::empty_sum_tree(), None, v);
        put(db, &[b"p"], b"c", Element::empty_sum_tree(), None, v);
        put(
            db,
            &[b"p", b"c"],
            b"m",
            Element::new_sum_item(in_c),
            None,
            v,
        );
    }
}

/// A Merk adds up its sum from its elements as they are stored, and the
/// element of a tree that a write stopped at is as the last finalize left
/// it. Here the tree under `p` held the most a sum can be and was written
/// down to nothing: on grove version 5 its element says so at once and a
/// sum item beside it is taken, and on grove version 6 the element still
/// says the most, and the sum item is refused as a sum too large. After a
/// finalize it is taken.
#[test]
fn a_sum_is_added_up_from_the_hosts_as_the_last_finalize_left_them_and_can_be_refused_as_too_large()
{
    let twins = Twins::made_by(sum_under_a_sum(i64::MAX));
    let open = twins.open();
    let (p, c): (&[&[u8]], &[&[u8]]) = (&[b"p"], &[b"p", b"c"]);
    open.both(|db, tx, v| put(db, c, b"m", Element::new_sum_item(0), tx, v));
    let one = |db: &GroveDb, tx, v| {
        db.insert(p, b"one", Element::new_sum_item(1), None, tx, v)
            .unwrap()
    };
    one(open.carried(), Some(&open.carried_tx), &GROVE_V5).expect("the sum is one");
    let refused = one(open.stopped(), Some(&open.stopped_tx), &GROVE_V6);
    assert!(
        refused.is_err(),
        "the sum is added up with the most a sum is"
    );
    open.marked(&[c]);
    (open.stopped())
        .finalize(&open.stopped_tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    one(open.stopped(), Some(&open.stopped_tx), &GROVE_V6).expect("the sum is one");
    open.close();
}

/// The other way about: the tree under `p` is written up to the most a sum
/// can be, and a sum item is put beside it. Grove version 5 refuses the
/// sum item. Grove version 6 takes it, since the element of the tree still
/// says nothing, and the finalize that carries the tree is the one that
/// finds the sum too large: it fails, the marks stand, and once the sum
/// item is removed a finalize ends in the grove of grove version 5.
#[test]
fn a_sum_that_is_too_large_once_it_is_carried_is_found_by_the_finalize() {
    let twins = Twins::made_by(sum_under_a_sum(0));
    let open = twins.open();
    let (p, c): (&[&[u8]], &[&[u8]]) = (&[b"p"], &[b"p", b"c"]);
    open.both(|db, tx, v| put(db, c, b"m", Element::new_sum_item(i64::MAX), tx, v));
    let one = |db: &GroveDb, tx, v| {
        db.insert(p, b"one", Element::new_sum_item(1), None, tx, v)
            .unwrap()
    };
    let refused = one(open.carried(), Some(&open.carried_tx), &GROVE_V5);
    assert!(refused.is_err(), "grove version 5 adds the two up at once");
    one(open.stopped(), Some(&open.stopped_tx), &GROVE_V6).expect("the element is behind");
    open.marked(&[c, p]);
    let stopped = open.stopped();
    let failed = stopped.finalize(&open.stopped_tx, &GROVE_V6).unwrap();
    assert!(failed.is_err(), "the finalize adds the two up");
    open.marked(&[c, p]);
    open.is_not_finalized();
    (stopped.delete(p, b"one", None, Some(&open.stopped_tx), &GROVE_V6))
        .unwrap()
        .expect("the sum item is removed");
    open.close();
}

#[test]
fn a_conversion_to_a_big_sum_tree_is_refused_while_a_mark_stands_at_or_under_the_tree() {
    for written in [[b"s".as_slice()].as_ref(), [b"s".as_slice(), b"n"].as_ref()] {
        let twins = Twins::made_by(sums);
        let open = twins.open();
        open.both(|db, tx, v| put(db, written, b"k", Element::new_sum_item(7), tx, v));
        open.marked(&[written]);
        let refused = (open.stopped())
            .convert_to_big_sum_tree(EMPTY, b"s", Some(&open.stopped_tx), &GROVE_V6)
            .unwrap();
        refused_until_a_finalize(refused);
        open.marked(&[written]);
        open.is_not_finalized();
        open.finalize();
        // After the finalize the element names what the tree has, and the
        // conversion is the one of grove version 5.
        open.both(|db, tx, v| {
            (db.convert_to_big_sum_tree(EMPTY, b"s", tx, v).unwrap()).expect("the conversion");
            put(db, &[b"s"], b"big", Element::new_sum_item(i64::MAX), tx, v);
            put(
                db,
                &[b"s"],
                b"bigger",
                Element::new_sum_item(i64::MAX),
                tx,
                v,
            );
        });
        open.marked(&[&[b"s"]]);
        open.close();
    }
}

#[test]
fn a_conversion_to_a_big_sum_tree_of_a_tree_with_no_mark_is_carried_by_a_finalize() {
    let twins = Twins::made_by(sums);
    let open = twins.open();
    // A mark beside the tree is none of its own.
    open.both(|db, tx, v| {
        put(db, &[b"s", b"n"], b"k", Element::new_sum_item(7), tx, v);
        (db.convert_to_big_sum_tree(EMPTY, b"o", tx, v).unwrap()).expect("the conversion");
        put(db, &[b"o"], b"big", Element::new_sum_item(i64::MAX), tx, v);
        put(
            db,
            &[b"o"],
            b"bigger",
            Element::new_sum_item(i64::MAX),
            tx,
            v,
        );
    });
    open.marked(&[&[b"s", b"n"], &[b"o"]]);
    open.close();
}

/// An indexed tree `idx` that ranks its entries by their count: `t1` with
/// one item and `t2` with two.
fn ranked(db: &GroveDb) {
    let v = &GROVE_V5;
    put(
        db,
        EMPTY,
        b"idx",
        Element::empty_provable_count_indexed_tree(),
        None,
        v,
    );
    for entry in [b"t1", b"t2"] {
        db.insert_into_count_indexed_tree(
            [b"idx".as_slice()].as_ref(),
            entry,
            Element::empty_count_tree(),
            None,
            v,
        )
        .unwrap()
        .expect("an entry of the indexed tree");
    }
    put(db, &[b"idx", b"t1"], b"x", item(1), None, v);
    put(db, &[b"idx", b"t2"], b"x", item(2), None, v);
    put(db, &[b"idx", b"t2"], b"y", item(3), None, v);
}

#[test]
fn the_ranking_of_an_indexed_tree_is_read_as_a_write_that_stopped_left_it() {
    let twins = Twins::made_by(ranked);
    let open = twins.open();
    // Both entries get another count, `t1` four and `t2` three: each row
    // leaves the place it had in the secondary and takes another, so the
    // row that was the root of the secondary is there no more. The write
    // stops at the primary, whose element still names that row as the
    // root.
    open.both(|db, tx, v| {
        put(db, &[b"idx", b"t1"], b"y", item(4), tx, v);
        put(db, &[b"idx", b"t1"], b"z", item(5), tx, v);
        put(db, &[b"idx", b"t1"], b"w", item(6), tx, v);
        put(db, &[b"idx", b"t2"], b"z", item(7), tx, v);
    });
    open.marked(&[&[b"idx"]]);
    let idx: &[&[u8]] = &[b"idx"];
    let ranking = open.both_answer(|db, tx, v| {
        (db.indexed_count_top_k(idx, 5, true, tx, v).unwrap()).expect("the ranking")
    });
    let ranked: Vec<_> = ranking.iter().map(|entry| format!("{entry:?}")).collect();
    assert_eq!(ranked.len(), 2, "{ranked:?}");
    assert!(
        ranked[0].contains("4"),
        "the entry with four items first: {ranked:?}"
    );
    // The number of entries in a band of counts, and the total of their
    // counts, are folded from the aggregates of the nodes of the
    // secondary, from its root down.
    let (in_the_band, total) = open.both_answer(|db, tx, v| {
        let in_the_band = db.indexed_count_aggregate_over_value_range(idx, 3, 4, tx, v);
        let total = db.indexed_count_total_over_value_range(idx, 0, u64::MAX, tx, v);
        (
            in_the_band.unwrap().expect("the entries in the band"),
            total.unwrap().expect("the total of the counts"),
        )
    });
    assert_eq!((in_the_band, total), (2, 7));
    // The page after an offset is read through one view of the secondary,
    // which is entered at its root as well.
    let page = open.both_answer(|db, tx, v| {
        (db.indexed_count_top_k_paginated(idx, 1, 1, true, tx, v)
            .unwrap())
        .expect("a page")
    });
    assert_eq!((page.entries.len(), page.skipped), (1, 1));
    open.close();
}

#[test]
fn an_insert_of_an_indexed_tree_that_names_its_roots_is_refused_while_a_mark_stands_at_the_tree() {
    let twins = Twins::made_by(ranked);
    let open = twins.open();
    // An item of an entry is put again with another value: the entry keeps
    // its count and every Merk its root, so the element of the indexed
    // tree names the roots and the count the tree has, and only the hashes
    // it is committed with are behind.
    open.both(|db, tx, v| put(db, &[b"idx", b"t1"], b"x", item(9), tx, v));
    open.marked(&[&[b"idx"]]);
    let over_a_tree = || InsertOptions {
        validate_insertion_does_not_override_tree: false,
        ..Default::default()
    };
    let stopped = open.stopped();
    let tx = Some(&open.stopped_tx);
    let behind = (stopped
        .get_raw(EMPTY.into(), b"idx", tx, &GROVE_V6)
        .unwrap())
    .expect("the tree");
    // Put again as it is, the element would take the place of its host
    // with the hashes the last finalize left, and the mark with it.
    let refused = stopped
        .insert(EMPTY, b"idx", behind, Some(over_a_tree()), tx, &GROVE_V6)
        .unwrap();
    refused_until_a_finalize(refused);
    open.marked(&[&[b"idx"]]);
    open.is_not_finalized();
    open.finalize();
    open.both(|db, tx, v| {
        let named = (db.get_raw(EMPTY.into(), b"idx", tx, v).unwrap()).expect("the tree");
        (db.insert(EMPTY, b"idx", named, Some(over_a_tree()), tx, v)
            .unwrap())
        .expect("the element is put again as it is");
    });
    open.marked(&[]);
    open.close_finalized_or_not();
}

#[test]
fn a_repair_of_the_secondaries_is_refused_while_a_mark_stands_at_the_indexed_tree() {
    let twins = Twins::made_by(ranked);
    let open = twins.open();
    open.both(|db, tx, v| put(db, &[b"idx", b"t1"], b"y", item(4), tx, v));
    open.marked(&[&[b"idx"]]);
    let idx: &[&[u8]] = &[b"idx"];
    let refused = (open.stopped())
        .reconcile_indexed_tree_secondaries(idx, Some(&open.stopped_tx), &GROVE_V6)
        .unwrap();
    refused_until_a_finalize(refused);
    open.is_not_finalized();
    open.finalize();
    open.both(|db, tx, v| {
        (db.reconcile_indexed_tree_secondaries(idx, tx, v).unwrap()).expect("the repair");
    });
    // The repair writes the element of the tree in the root Merk, which
    // has no host and no mark.
    open.marked(&[]);
    open.close_finalized_or_not();
}

#[test]
fn the_operations_that_write_a_host_finalize_themselves_with_no_transaction() {
    let twins = Twins::made_by(|db| {
        sums(db);
        ranked(db);
    });
    twins.agree_with_no_transaction(|db, tx, v| {
        put(db, &[b"s", b"n"], b"k", Element::new_sum_item(7), tx, v);
        (db.convert_to_big_sum_tree(EMPTY, b"s", tx, v).unwrap()).expect("the conversion");
        put(db, &[b"s"], b"big", Element::new_sum_item(i64::MAX), tx, v);
        put(
            db,
            &[b"s"],
            b"bigger",
            Element::new_sum_item(i64::MAX),
            tx,
            v,
        );
        put(db, &[b"idx", b"t1"], b"y", item(4), tx, v);
        put(db, &[b"idx", b"t1"], b"z", item(5), tx, v);
        let idx: &[&[u8]] = &[b"idx"];
        (db.reconcile_indexed_tree_secondaries(idx, tx, v).unwrap()).expect("the repair");
        let ranking = (db.indexed_count_top_k(idx, 5, true, tx, v).unwrap()).expect("the ranking");
        assert_eq!(ranking.len(), 2);
    });
}

#[cfg(feature = "unsafe-dump-load")]
mod dump_and_load {
    use super::*;
    use crate::{
        operations::dump_load::{DumpLoadError, DumpedSubtree},
        tests::stop_point_ops_common::{stops, Open},
    };

    /// A tree `a` that holds a tree `b` with two items and a tree `e` with
    /// none.
    fn grove(db: &GroveDb) {
        let v = &GROVE_V5;
        put(db, EMPTY, b"a", Element::empty_tree(), None, v);
        put(db, &[b"a"], b"b", Element::empty_tree(), None, v);
        put(db, &[b"a"], b"e", Element::empty_tree(), None, v);
        put(db, &[b"a", b"b"], b"i", item(1), None, v);
        put(db, &[b"a", b"b"], b"j", item(2), None, v);
    }

    /// The source of a load, which is its caller's: it runs `before` at its
    /// first read.
    struct Source<'a, F: FnMut()> {
        dump: &'a [u8],
        before: F,
        reads: usize,
    }

    impl<F: FnMut()> std::io::Read for Source<'_, F> {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            if self.reads == 0 {
                (self.before)();
            }
            self.reads += 1;
            self.dump.read(into)
        }
    }

    fn refused_dump_or_load<T: std::fmt::Debug>(result: Result<T, DumpLoadError>) {
        match result {
            Err(DumpLoadError::Grove(error)) => refused_until_a_finalize::<()>(Err(error)),
            other => panic!("refused until a finalize: {other:?}"),
        }
    }

    /// The dump of `a/b` as the last finalize of both transactions left it,
    /// which is the same stream on both.
    fn dump_of_b(open: &Open<'_>) -> Vec<u8> {
        open.both_answer(|db, tx, v| {
            let mut stream = Vec::new();
            db.dump_subtree([b"a".as_slice()].as_ref(), b"b", &mut stream, tx, v)
                .expect("the dump");
            stream
        })
    }

    #[test]
    fn a_replacement_of_the_root_of_a_subtree_is_refused_while_a_mark_stands_at_or_under_it() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k", item(3), tx, v));
        open.marked(&[&[b"a", b"b"]]);
        let a: &[&[u8]] = &[b"a"];
        let stopped = open.stopped();
        let refused = stopped
            .replace_subtree_root(
                a,
                b"b",
                Element::empty_tree(),
                [0; 32],
                Some(&open.stopped_tx),
                &GROVE_V6,
            )
            .unwrap();
        refused_until_a_finalize(refused);
        open.is_not_finalized();
        open.finalize();
        // With no mark the element is written as the caller names it, here
        // as the finalize left it, and the write stops at the Merk above.
        open.both(|db, tx, v| {
            let named = db
                .get_raw(a.into(), b"b", tx, v)
                .unwrap()
                .expect("the element");
            let root = (db.subtree_root_as(a, b"b", &named, tx, v)).expect("its root");
            (db.replace_subtree_root(a, b"b", named, root, tx, v)
                .unwrap())
            .expect("the replacement");
        });
        open.marked(&[&[b"a"]]);
        open.close();
    }

    fn refused_inside_a_callback<T: std::fmt::Debug>(asked: &str, result: &Result<T, Error>) {
        assert!(
            matches!(
                result,
                Err(Error::NotSupported(said)) if said.contains("from inside a callback")
            ),
            "{asked}: {result:?}"
        );
    }

    /// The source of a load that is refused before it reads.
    struct IsNotRead;

    impl std::io::Read for IsNotRead {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("the source of a load that is refused was read")
        }
    }

    /// A sink that keeps what it is given, and that asks, at the first
    /// bytes and when it is flushed, for what a callback is refused: a
    /// rollback to the savepoint that was set while `a/b` was marked, a
    /// write into `a/b`, a finalize, a dump and a load, each through the
    /// transaction of the dump.
    struct AsksForWrites<'a, 't> {
        open: &'a Open<'t>,
        given: Vec<u8>,
        asked_at_a_write: bool,
        asked_at_a_flush: bool,
    }

    impl AsksForWrites<'_, '_> {
        fn asks(&self) {
            let (db, tx, v) = (self.open.stopped(), &self.open.stopped_tx, &GROVE_V6);
            let a: &[&[u8]] = &[b"a"];
            refused_inside_a_callback("a rollback", &db.rollback_to_savepoint(tx));
            let of_the_engine = crate::engine::Engine::rollback_to_savepoint(db.engine(), tx);
            assert!(
                matches!(
                    &of_the_engine,
                    Err(grovedb_storage::Error::NotSupported(said))
                        if said.contains("from inside a callback")
                ),
                "the engine's rollback: {of_the_engine:?}"
            );
            let write = db.insert(&[b"a" as &[u8], b"b"], b"n", item(4), None, Some(tx), v);
            refused_inside_a_callback("an insert", &write.unwrap());
            refused_inside_a_callback("a finalize", &db.finalize(tx, v).unwrap());
            match db.dump_subtree(a, b"b", Vec::new(), Some(tx), v) {
                Err(DumpLoadError::Grove(error)) => {
                    refused_inside_a_callback::<()>("a dump", &Err(error))
                }
                other => panic!("a dump from inside a sink: {other:?}"),
            }
            // The source of a load is its caller's: it is not read before
            // the load is refused. A load of a grove version that carries
            // to the root writes the transaction as any other does.
            for grove_version in [v, &GROVE_V5] {
                match db.load_subtree(a, b"e", IsNotRead, Some(tx), grove_version) {
                    Err(DumpLoadError::Grove(error)) => {
                        refused_inside_a_callback::<()>("a load", &Err(error))
                    }
                    other => panic!("a load from inside a sink: {other:?}"),
                }
            }
            // And what every callback is refused.
            let asked = std::cell::Cell::new(0);
            crate::tests::stop_point_callback_tests::refused_inside(db, tx, &asked);
            assert_eq!(asked.get(), 1);
        }
    }

    impl std::io::Write for AsksForWrites<'_, '_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if !self.asked_at_a_write {
                self.asks();
                self.asked_at_a_write = true;
            }
            self.given.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.asks();
            self.asked_at_a_flush = true;
            Ok(())
        }
    }

    /// The sink of a dump is the caller's, and is written while the dump
    /// reads. The transaction of the dump is not written from inside it,
    /// and not rolled back: a savepoint that was set while the subtree was
    /// marked would bring the boundary of that write back under the dump,
    /// which looked for marks before it read. So what the sink is given is
    /// the dump of the finalized subtree, with no boundary in it, and a
    /// load takes it.
    #[test]
    fn the_transaction_of_a_dump_is_not_written_from_inside_its_sink() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        open.both(|db, tx, v| {
            put(db, &[b"a", b"b"], b"k", item(3), tx, v);
            db.set_savepoint(tx.expect("a transaction"))
                .expect("a savepoint, set while the subtree is marked");
        });
        open.marked(&[&[b"a", b"b"]]);
        open.finalize();
        let a_dump = dump_of_b(&open);
        let mut sink = AsksForWrites {
            open: &open,
            given: Vec::new(),
            asked_at_a_write: false,
            asked_at_a_flush: false,
        };
        let a: &[&[u8]] = &[b"a"];
        (open.stopped())
            .dump_subtree(a, b"b", &mut sink, Some(&open.stopped_tx), &GROVE_V6)
            .expect("the dump");
        assert!(sink.asked_at_a_write && sink.asked_at_a_flush);
        open.marked(&[]);
        let given = sink.given;
        assert_eq!(given, a_dump, "what the sink was given");
        (open.stopped())
            .load_subtree(a, b"e", given.as_slice(), Some(&open.stopped_tx), &GROVE_V6)
            .expect("a load takes what the sink was given");
        (open.carried())
            .load_subtree(a, b"e", given.as_slice(), Some(&open.carried_tx), &GROVE_V5)
            .expect("a load takes it on grove version 5");
    }

    /// A sink that calls its caller back at the first bytes it is given.
    #[cfg(grovedb_test_engine = "lignin")]
    struct CallsAtTheFirstBytes<F: FnMut()>(F, bool);

    #[cfg(grovedb_test_engine = "lignin")]
    impl<F: FnMut()> std::io::Write for CallsAtTheFirstBytes<F> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if !self.1 {
                self.1 = true;
                (self.0)();
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A load writes the nodes of its Merk through an immediate handle,
    /// before anything of it is applied as a group. Through the view of a
    /// scope that was open before a dump of the transaction, from inside
    /// the sink of that dump, it is refused before it writes anything: the
    /// same load through the same view, after the dump, finds the subtree
    /// as empty as it was and is taken.
    #[cfg(grovedb_test_engine = "lignin")]
    #[test]
    fn a_load_through_a_scope_from_inside_the_sink_of_a_dump_writes_nothing() {
        use std::cell::Cell;

        use crate::engine::Engine;

        let twins = Twins::made_by(grove);
        let open = twins.open();
        let a_dump = dump_of_b(&open);
        let (db, tx) = (open.stopped(), &open.stopped_tx);
        let scope = db.engine().open_write_scope(tx).expect("a write scope");
        let view = crate::LigninEngine::scope_transaction(&scope);
        let a: &[&[u8]] = &[b"a"];
        let loads = || db.load_subtree(a, b"e", a_dump.as_slice(), Some(view), &GROVE_V6);
        let asked = Cell::new(false);
        let sink = CallsAtTheFirstBytes(
            || {
                match loads() {
                    Err(DumpLoadError::Grove(error)) => {
                        refused_inside_a_callback::<()>("a load through a scope", &Err(error))
                    }
                    other => panic!("a load from inside a sink: {other:?}"),
                }
                asked.set(true);
            },
            false,
        );
        db.dump_subtree(a, b"b", sink, Some(tx), &GROVE_V6)
            .expect("the dump");
        assert!(asked.get());
        loads().expect("the load through the scope, after the dump");
        (db.engine().merge_write_scope(scope)).expect("the scope is merged");
    }

    /// A sink whose `write_all` is its own, and counts beside its `write`.
    #[derive(Default)]
    struct WritesAllItself {
        given: Vec<u8>,
        whole: usize,
        in_part: usize,
    }

    impl std::io::Write for WritesAllItself {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.in_part += 1;
            self.given.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            self.whole += 1;
            self.given.extend_from_slice(bytes);
            Ok(())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A dump writes its sink by the sink's own `write_all`, on every
    /// grove version, through a transaction and with none: what notes the
    /// transaction while the sink runs is around the sink and changes
    /// nothing of how it is written.
    #[test]
    fn a_dump_writes_its_sink_by_the_sinks_own_write_all() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        let a_dump = dump_of_b(&open);
        let a: &[&[u8]] = &[b"a"];
        let through_a_transaction = open.both_answer(|db, tx, v| {
            let mut sink = WritesAllItself::default();
            db.dump_subtree(a, b"b", &mut sink, tx, v)
                .expect("the dump");
            assert!(sink.whole > 0 && sink.in_part == 0, "{v:?}");
            let with_none = {
                let mut sink = WritesAllItself::default();
                (db.dump_subtree(a, b"b", &mut sink, None, v)).expect("the dump");
                assert!(sink.whole > 0 && sink.in_part == 0);
                sink.given
            };
            assert_eq!(with_none, sink.given);
            sink.given
        });
        assert_eq!(through_a_transaction, a_dump);
    }

    #[test]
    fn a_dump_is_refused_while_a_mark_stands_at_or_under_the_subtree() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k", item(3), tx, v));
        let a: &[&[u8]] = &[b"a"];
        let refused =
            (open.stopped()).dump_subtree(a, b"b", Vec::new(), Some(&open.stopped_tx), &GROVE_V6);
        refused_dump_or_load(refused);
        open.is_not_finalized();
        open.finalize();
        // After the finalize the dump is the one of grove version 5, to
        // the byte: no record of a stop point is in it.
        dump_of_b(&open);
        open.close_finalized_or_not();
    }

    #[test]
    fn a_load_is_refused_while_a_mark_stands_at_the_subtree_and_follows_a_finalize() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        let stream = dump_of_b(&open);
        // `e` is written and emptied again: it holds no element, and it has
        // the mark of a write.
        open.both(|db, tx, v| {
            put(db, &[b"a", b"e"], b"k", item(3), tx, v);
            (db.delete([b"a".as_slice(), b"e"].as_ref(), b"k", None, tx, v)
                .unwrap())
            .expect("the delete");
        });
        open.marked(&[&[b"a", b"e"]]);
        let a: &[&[u8]] = &[b"a"];
        let refused = (open.stopped()).load_subtree(
            a,
            b"e",
            stream.as_slice(),
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        refused_dump_or_load(refused);
        // A load of grove version 5 is a write of that grove version, and
        // is refused for the mark alone, wherever the mark stands, before
        // it reads anything of its source.
        let read = std::cell::Cell::new(false);
        let source = Source {
            dump: stream.as_slice(),
            before: || read.set(true),
            reads: 0,
        };
        let of_grove_version_5 =
            (open.stopped()).load_subtree(a, b"b", source, Some(&open.stopped_tx), &GROVE_V5);
        assert!(
            matches!(
                of_grove_version_5,
                Err(DumpLoadError::Grove(Error::NotFinalized(asked)))
                    if asked == crate::propagation::A_WRITE_THAT_CARRIES_TO_THE_ROOT
            ),
            "{of_grove_version_5:?}"
        );
        assert!(!read.get(), "the source of the load is not read");
        open.is_not_finalized();
        open.finalize();
        // The three calls of an apply, after the finalize: the subtree is
        // loaded, and the replacement of its element stops at the Merk
        // above it.
        open.both(|db, tx, v| {
            let loaded = (db.load_subtree(a, b"e", stream.as_slice(), tx, v)).expect("the load");
            let root = (db.subtree_root_as(a, b"e", &loaded.element, tx, v)).expect("its root");
            assert_eq!(root, loaded.root);
            (db.replace_subtree_root(a, b"e", loaded.element, root, tx, v)
                .unwrap())
            .expect("the replacement");
            let read = db.get([b"a".as_slice(), b"e"].as_ref(), b"j", tx, v);
            assert_eq!(read.unwrap().expect("a loaded item"), item(2));
        });
        open.marked(&[&[b"a"]]);
        open.close();
    }

    /// The source of a load is its caller's. Where a read of it writes the
    /// transaction on grove version 6 and that write stops, a load of
    /// grove version 5 has a mark in its transaction that was not there
    /// when it began: it asks once more when the source is read, and is
    /// refused with nothing written.
    #[test]
    fn a_load_of_grove_version_5_is_refused_where_its_source_stopped_a_write() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        let stream = dump_of_b(&open);
        let a: &[&[u8]] = &[b"a"];
        let stopped = open.stopped();
        let source = Source {
            dump: stream.as_slice(),
            before: || {
                put(
                    stopped,
                    &[b"a", b"b"],
                    b"k",
                    item(3),
                    Some(&open.stopped_tx),
                    &GROVE_V6,
                )
            },
            reads: 0,
        };
        let refused = stopped.load_subtree(a, b"e", source, Some(&open.stopped_tx), &GROVE_V5);
        assert!(
            matches!(
                refused,
                Err(DumpLoadError::Grove(Error::NotFinalized(asked)))
                    if asked == crate::propagation::A_WRITE_THAT_CARRIES_TO_THE_ROOT
            ),
            "{refused:?}"
        );
        open.marked(&[&[b"a", b"b"]]);
        let loaded = stopped.get(
            [b"a".as_slice(), b"e"].as_ref(),
            b"j",
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        assert!(loaded.unwrap().is_err(), "nothing of the load is written");
        put(
            open.carried(),
            &[b"a", b"b"],
            b"k",
            item(3),
            Some(&open.carried_tx),
            &GROVE_V5,
        );
        open.close();
    }

    /// On grove version 6 the source of a load is no callback of the load:
    /// the load reads the whole of its source before it reads anything of
    /// its transaction, and holds nothing that is not applied while the
    /// source runs. So a write of the transaction from inside a read of
    /// the source is taken, as a write before the load is. Where it stopped
    /// elsewhere, the load is taken after it. Where it stopped at the
    /// subtree that is loaded into, the load finds the mark and is refused
    /// until a finalize; after one it is refused as on grove version 5, for
    /// a subtree that holds a record.
    #[test]
    fn the_source_of_a_load_writes_its_transaction_as_a_write_before_the_load_does() {
        let a: &[&[u8]] = &[b"a"];

        // The source stops a write elsewhere: the load is taken, and so
        // are the other two calls of an apply.
        let twins = Twins::made_by(grove);
        let open = twins.open();
        let stream = dump_of_b(&open);
        open.both(|db, tx, v| {
            let source = Source {
                dump: stream.as_slice(),
                before: || put(db, &[b"a", b"b"], b"k", item(3), tx, v),
                reads: 0,
            };
            let loaded = (db.load_subtree(a, b"e", source, tx, v)).expect("the load is taken");
            let root = (db.subtree_root_as(a, b"e", &loaded.element, tx, v)).expect("its root");
            (db.replace_subtree_root(a, b"e", loaded.element, root, tx, v)
                .unwrap())
            .expect("the replacement");
            let read = db.get([b"a".as_slice(), b"e"].as_ref(), b"j", tx, v);
            assert_eq!(read.unwrap().expect("a loaded item"), item(2));
        });
        open.marked(&[&[b"a"], &[b"a", b"b"]]);
        open.close();

        // The source stops a write at the subtree that is loaded into.
        let twins = Twins::made_by(grove);
        let open = twins.open();
        let stream = dump_of_b(&open);
        let holds_a_record = |refused: &Result<DumpedSubtree, DumpLoadError>| matches!(refused, Err(DumpLoadError::Refused(why)) if why.contains("holds a record"));
        open.both(|db, tx, v| {
            let source = Source {
                dump: stream.as_slice(),
                before: || put(db, &[b"a", b"e"], b"k", item(3), tx, v),
                reads: 0,
            };
            let refused = db.load_subtree(a, b"e", source, tx, v);
            match stops(v) {
                true => refused_dump_or_load(refused),
                false => assert!(holds_a_record(&refused), "{refused:?}"),
            }
        });
        open.marked(&[&[b"a", b"e"]]);
        open.finalize();
        let after = (open.stopped()).load_subtree(
            a,
            b"e",
            stream.as_slice(),
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        assert!(holds_a_record(&after), "{after:?}");
        open.close_finalized_or_not();
    }

    #[test]
    fn a_load_refuses_a_dump_that_holds_the_boundary_of_a_stop_point() {
        let twins = Twins::made_by(grove);
        let open = twins.open();
        open.both(|db, tx, v| put(db, &[b"a", b"b"], b"k", item(3), tx, v));
        // Read as grove version 5 reads it, the subtree of the transaction
        // that grove version 6 wrote is dumped with the record of its stop
        // point, and with an element that is behind.
        let a: &[&[u8]] = &[b"a"];
        let stopped = open.stopped();
        let mut stream = Vec::new();
        let dumped = stopped
            .dump_subtree(a, b"b", &mut stream, Some(&open.stopped_tx), &GROVE_V5)
            .expect("the dump, as grove version 5 makes it");
        assert_eq!(dumped.meta_records, 1);
        open.is_not_finalized();
        open.finalize();
        let refused = stopped.load_subtree(
            a,
            b"e",
            stream.as_slice(),
            Some(&open.stopped_tx),
            &GROVE_V6,
        );
        assert!(
            matches!(refused, Err(DumpLoadError::Malformed(why)) if why.contains("boundary")),
            "{refused:?}"
        );
        // The key is kept for boundaries on every grove version: a record
        // under it would be read as one by a grove version that stops, and
        // by an engine that looks for one in what it applies.
        let refused = stopped.load_subtree(
            a,
            b"e",
            stream.as_slice(),
            Some(&open.stopped_tx),
            &GROVE_V5,
        );
        assert!(
            matches!(refused, Err(DumpLoadError::Malformed(why)) if why.contains("boundary")),
            "{refused:?}"
        );
        open.close_finalized_or_not();
    }
}
