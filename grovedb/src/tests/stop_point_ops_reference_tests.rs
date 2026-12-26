//! Stop points and finalize on the writes that keep the referrers of an
//! element, which go through the Merk cache, and on references to elements
//! in Merks whose host is behind.

use grovedb_path::SubtreePathBuilder;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use super::stop_point_ops_common::{put, Twins, EMPTY};
use crate::{
    batch::QualifiedGroveDbOp,
    merk_cache::MerkCache,
    operations::{delete::DeleteOptions, insert::InsertOptions},
    reference_path::ReferencePathType,
    tests::make_empty_grovedb,
    BidirectionalReference, Element, Error, GroveDb, TransactionArg,
};

fn target(value: &[u8]) -> Element {
    Element::new_item_allowing_bidirectional_references(value.to_vec())
}

/// A reference that keeps itself in the list of its target, and leaves with
/// its target.
fn referrer(to: &[&[u8]]) -> Element {
    Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: ReferencePathType::AbsolutePathReference(
                to.iter().map(|segment| segment.to_vec()).collect(),
            ),
            backward_references: Vec::new(),
            cascade_on_update: true,
            max_hop: None,
        },
        None,
    )
}

/// A tree `t` with an element `v` that keeps its referrers and a tree `x`
/// with nothing in it; a tree `r` for referrers; and a tree `p` with an
/// item.
fn grove(db: &GroveDb) {
    let v = &GROVE_V5;
    put(db, EMPTY, b"t", Element::empty_tree(), None, v);
    put(db, EMPTY, b"r", Element::empty_tree(), None, v);
    put(db, EMPTY, b"p", Element::empty_tree(), None, v);
    put(db, &[b"t"], b"x", Element::empty_tree(), None, v);
    put(db, &[b"t"], b"v", target(b"old"), None, v);
    put(db, &[b"p"], b"i", Element::new_item(vec![1]), None, v);
}

fn delete<'db>(
    db: &'db GroveDb,
    path: &[&[u8]],
    key: &[u8],
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) -> Result<(), Error> {
    let options = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    };
    db.delete(path, key, Some(options), transaction, grove_version)
        .unwrap()
}

/// What a get of the reference under `key` gives, or why it gives nothing.
fn followed<'db>(
    db: &'db GroveDb,
    path: &[&[u8]],
    key: &[u8],
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) -> Result<Element, String> {
    db.get(path, key, transaction, grove_version)
        .unwrap()
        .map_err(|error| error.to_string())
}

#[test]
fn a_write_that_keeps_referrers_stops_at_every_merk_it_changed() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    // The reference is put in `r`, and its target in `t` takes it into its
    // list: two Merks change, and each is its own stop point.
    open.both(|db, tx, v| put(db, &[b"r"], b"b", referrer(&[b"t", b"v"]), tx, v));
    open.marked(&[&[b"r"], &[b"t"]]);
    let read = open.both_answer(|db, tx, v| followed(db, &[b"r"], b"b", tx, v));
    assert_eq!(read.expect("the reference is followed"), target(b"old"));
    open.is_not_finalized();
    open.finalize();
    open.marked(&[]);
    // The target is put again with another value: the reference in `r`
    // commits to it, so `r` changes with `t`.
    open.both(|db, tx, v| put(db, &[b"t"], b"v", target(b"new"), tx, v));
    open.marked(&[&[b"r"], &[b"t"]]);
    let read = open.both_answer(|db, tx, v| followed(db, &[b"r"], b"b", tx, v));
    assert_eq!(read.expect("the reference is followed"), target(b"new"));
    open.is_not_finalized();
    open.finalize();
    // The target leaves, and its referrer in the other Merk with it.
    open.both(|db, tx, v| delete(db, &[b"t"], b"v", tx, v).expect("the delete"));
    open.marked(&[&[b"r"], &[b"t"]]);
    let left = open.both_answer(|db, tx, v| {
        (db.has_raw([b"r".as_slice()].as_ref(), b"b", tx, v).unwrap()).expect("the key is asked")
    });
    assert!(!left);
    open.close();
}

#[test]
fn a_write_that_changes_nothing_through_the_cache_leaves_no_mark() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    // The element that is there is put again as it is.
    open.both(|db, tx, v| put(db, &[b"t"], b"v", target(b"old"), tx, v));
    open.marked(&[]);
    open.close_finalized_or_not();
}

#[test]
fn a_merk_is_opened_through_a_cached_parent_by_what_its_boundary_names() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    // `x` had nothing at the last finalize, and its host in `t` names no
    // root until the next.
    open.both(|db, tx, v| put(db, &[b"t", b"x"], b"w", target(b"deep"), tx, v));
    open.marked(&[&[b"t", b"x"]]);
    // The reference is put in `t`, which the cache holds when it opens `x`
    // for the target.
    open.both(|db, tx, v| put(db, &[b"t"], b"b", referrer(&[b"t", b"x", b"w"]), tx, v));
    open.marked(&[&[b"t"], &[b"t", b"x"]]);
    let read = open.both_answer(|db, tx, v| followed(db, &[b"t"], b"b", tx, v));
    assert_eq!(read.expect("the reference is followed"), target(b"deep"));
    open.close();
}

#[test]
fn a_reference_to_an_element_in_a_merk_whose_host_is_behind_is_put_and_followed() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"t", b"x"], b"w", Element::new_item(vec![7]), tx, v);
        let to = ReferencePathType::AbsolutePathReference(vec![
            b"t".to_vec(),
            b"x".to_vec(),
            b"w".to_vec(),
        ]);
        put(db, &[b"p"], b"ref", Element::new_reference(to), tx, v);
    });
    open.marked(&[&[b"p"], &[b"t", b"x"]]);
    let read = open.both_answer(|db, tx, v| followed(db, &[b"p"], b"ref", tx, v));
    assert_eq!(
        read.expect("the reference is followed"),
        Element::new_item(vec![7])
    );
    open.close();
}

#[test]
fn a_delete_of_a_tree_takes_the_referrers_of_what_was_put_in_it_since_the_last_finalize() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"t", b"x"], b"w", target(b"deep"), tx, v);
        put(db, &[b"r"], b"b", referrer(&[b"t", b"x", b"w"]), tx, v);
    });
    open.marked(&[&[b"r"], &[b"t", b"x"]]);
    // `x` is populated, which its host does not say yet: the delete finds
    // the element that keeps referrers in it all the same, and the
    // referrer leaves with it.
    open.both(|db, tx, v| delete(db, &[b"t"], b"x", tx, v).expect("the delete"));
    let left = open.both_answer(|db, tx, v| {
        (db.has_raw([b"r".as_slice()].as_ref(), b"b", tx, v).unwrap()).expect("the key is asked")
    });
    assert!(!left);
    open.marked(&[&[b"r"], &[b"t"]]);
    open.close();
}

#[test]
fn an_insert_over_a_tree_is_refused_for_what_was_put_in_it_since_the_last_finalize() {
    let twins = Twins::made_by(grove);
    let open = twins.open();
    open.both(|db, tx, v| {
        put(db, &[b"t", b"x"], b"w", target(b"deep"), tx, v);
        put(db, &[b"r"], b"b", referrer(&[b"t", b"x", b"w"]), tx, v);
    });
    let refused = open.both_answer(|db, tx, v| {
        let over_a_tree = InsertOptions {
            validate_insertion_does_not_override_tree: false,
            ..Default::default()
        };
        let put_over = db.insert(
            [b"t".as_slice()].as_ref(),
            b"x",
            Element::new_item(vec![9]),
            Some(over_a_tree),
            tx,
            v,
        );
        format!("{:?}", put_over.unwrap())
    });
    assert!(refused.contains("NotSupported"), "{refused}");
    open.marked(&[&[b"r"], &[b"t", b"x"]]);
    open.close();
}

#[test]
fn the_cache_refuses_a_merk_at_or_under_an_indexed_tree_as_it_does_on_grove_version_5() {
    let twins = Twins::made_by(|db| {
        grove(db);
        let v = &GROVE_V5;
        put(
            db,
            EMPTY,
            b"idx",
            Element::empty_provable_count_indexed_tree(),
            None,
            v,
        );
        db.insert_into_count_indexed_tree(
            [b"idx".as_slice()].as_ref(),
            b"c",
            Element::empty_count_tree(),
            None,
            v,
        )
        .unwrap()
        .expect("an entry of the indexed tree");
        let under = QualifiedGroveDbOp::insert_or_replace_op(
            vec![b"idx".to_vec(), b"c".to_vec()],
            b"w".to_vec(),
            target(b"indexed"),
        );
        (db.apply_batch(vec![under], None, None, v).unwrap())
            .expect("an element that keeps referrers, under the entry");
        db.insert_into_count_indexed_tree(
            [b"idx".as_slice()].as_ref(),
            b"e",
            target(b"entry"),
            None,
            v,
        )
        .unwrap()
        .expect("an element that keeps referrers, as an entry");
    });
    let open = twins.open();
    let refused = |to: &'static [&'static [u8]]| {
        open.both_answer(|db, tx, v| {
            let r: &[&[u8]] = &[b"r"];
            let put_in = db.insert(r, b"b", referrer(to), None, tx, v);
            format!("{:?}", put_in.unwrap())
        })
    };
    // A target under an entry: the Merk it is in would be carried into the
    // primary, whose rows the cache does not write.
    let under_an_entry = refused(&[b"idx", b"c", b"w"]);
    assert!(under_an_entry.contains("NotSupported"), "{under_an_entry}");
    // A target that is an entry: the primary itself would be written.
    let an_entry = refused(&[b"idx", b"e"]);
    assert!(
        an_entry.contains("can only propagate on tree items"),
        "{an_entry}"
    );
    open.marked(&[]);
    open.close_finalized_or_not();
}

#[test]
fn a_merk_opened_through_a_cached_parent_is_charged_as_one_opened_by_its_own_path_and_root() {
    let db = make_empty_grovedb();
    let v = &GROVE_V5;
    put(&db, EMPTY, b"t", Element::empty_tree(), None, v);
    // Three trees in `t`, each with an item: the one in the middle is the
    // root of the Merk of `t`, and the last is a node under it.
    for name in [b"a", b"b", b"c"] {
        put(&db, &[b"t"], name, Element::empty_tree(), None, v);
        put(
            &db,
            &[b"t", name],
            b"i",
            Element::new_item(vec![1]),
            None,
            v,
        );
    }
    let above = || SubtreePathBuilder::owned_from_iter([b"t".as_slice()]);
    let below = || SubtreePathBuilder::owned_from_iter([b"t".as_slice(), b"c"]);
    let through_the_cache = |version| {
        let tx = db.start_transaction();
        let cache = MerkCache::<[u8; 0], _>::new(&db, &tx, version);
        (cache.get_merk(above()).unwrap()).expect("the Merk above");
        let opened = cache.get_merk(below());
        assert!(opened.value.is_ok());
        opened.cost
    };
    let by_its_own_path_and_root = {
        let tx = db.start_transaction();
        let path: &[&[u8]] = &[b"t", b"c"];
        db.open_transactional_merk_at_path(path.into(), &tx, None, &GROVE_V6)
            .cost
    };
    // From grove version 6 the read of the host is charged nothing, whether
    // the host is read in a Merk the cache holds or in storage.
    let stopped = through_the_cache(&GROVE_V6);
    assert_eq!(stopped, by_its_own_path_and_root);
    // On grove version 5 it is charged as it is made: the fetch of a node
    // of the Merk above.
    let carried = through_the_cache(&GROVE_V5);
    assert_eq!(carried.seek_count, stopped.seek_count + 1);
    assert!(carried.storage_loaded_bytes > stopped.storage_loaded_bytes);
}

#[test]
fn the_writes_that_keep_referrers_finalize_themselves_with_no_transaction() {
    let twins = Twins::made_by(grove);
    twins.agree_with_no_transaction(|db, tx, v| {
        put(db, &[b"r"], b"b", referrer(&[b"t", b"v"]), tx, v);
        put(db, &[b"t"], b"v", target(b"new"), tx, v);
        put(db, &[b"t", b"x"], b"w", target(b"deep"), tx, v);
        put(db, &[b"t"], b"b2", referrer(&[b"t", b"x", b"w"]), tx, v);
        delete(db, &[b"t"], b"v", tx, v).expect("the delete");
        delete(db, &[b"t"], b"x", tx, v).expect("the delete");
    });
}

/// A Merk that has a boundary is opened by it through a cached parent too,
/// and the element that hosts it is not read: here a read of that element
/// fails, and the Merk is opened all the same. On grove version 5, and
/// for a Merk with no boundary, the element is read and the open fails
/// with the read.
#[test]
fn a_merk_that_has_a_boundary_is_opened_through_a_cached_parent_with_no_read_of_its_host() {
    use crate::tests::{
        faultable_reads::{with_one_failed_parent_read, RefusedReads},
        SuiteEngine,
    };

    let opened = |version: &'static GroveVersion, written: bool| {
        let dir = tempfile::TempDir::new().expect("a directory");
        let db =
            GroveDb::<RefusedReads<SuiteEngine>>::open_with_engine(dir.path()).expect("a database");
        let insert = |path: &[&[u8]], key: &[u8], element: Element, tx| {
            (db.insert(path, key, element, None, tx, version).unwrap()).expect("an element");
        };
        // Three trees in `t`: the one in the middle is the root of the Merk
        // of `t`, and the last is a node under it.
        insert(EMPTY, b"t", Element::empty_tree(), None);
        for name in [b"a", b"b", b"c"] {
            insert(&[b"t"], name, Element::empty_tree(), None);
            insert(&[b"t", name], b"i", Element::new_item(vec![1]), None);
        }
        let tx = db.start_transaction();
        if written {
            insert(&[b"t", b"c"], b"k", Element::new_item(vec![2]), Some(&tx));
        }
        let cache = MerkCache::<[u8; 0], _>::new(&db, &tx, version);
        let above = SubtreePathBuilder::owned_from_iter([b"t".as_slice()]);
        let below = SubtreePathBuilder::owned_from_iter([b"t".as_slice(), b"c"]);
        (cache.get_merk(above).unwrap()).expect("the Merk above");
        let (opened, read) =
            with_one_failed_parent_read(b"c", 0, || cache.get_merk(below).unwrap());
        (opened.is_ok(), read)
    };
    // (the Merk is opened, the element that hosts it was read)
    assert_eq!(opened(&GROVE_V6, true), (true, false));
    assert_eq!(opened(&GROVE_V6, false), (false, true));
    assert_eq!(opened(&GROVE_V5, true), (false, true));
}
