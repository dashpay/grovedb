//! Stop points and finalize, on the operations of GroveDB.

use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6};

use crate::{
    tests::{make_empty_grovedb, TempGroveDb},
    Element, Error,
};

const EMPTY: &[&[u8]] = &[];

/// A grove with a tree `a` that holds a tree `b`, an item `i` in each of
/// the three Merks, and beside `a` a tree `c` with an item.
fn grove() -> TempGroveDb {
    let db = make_empty_grovedb();
    let insert = |path: &[&[u8]], key: &[u8], element: Element| {
        db.insert(path, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("the grove is made");
    };
    insert(EMPTY, b"a", Element::empty_tree());
    insert(EMPTY, b"c", Element::empty_tree());
    insert(EMPTY, b"i", Element::new_item(vec![1]));
    insert(&[b"a"], b"b", Element::empty_tree());
    insert(&[b"a"], b"i", Element::new_item(vec![2]));
    insert(&[b"a", b"b"], b"i", Element::new_item(vec![3]));
    insert(&[b"c"], b"i", Element::new_item(vec![4]));
    db
}

#[test]
fn a_write_stops_and_a_finalize_gives_the_root_hash_of_the_writes_carried_one_by_one() {
    let writes: [(&[&[u8]], &[u8]); 5] = [
        (&[b"a", b"b"], b"k1"),
        (&[b"a", b"b"], b"k2"),
        (&[b"a"], b"k3"),
        (&[b"c"], b"k4"),
        (EMPTY, b"k5"),
    ];
    let carried = grove();
    let carried_tx = carried.start_transaction();
    let stopped = grove();
    let stopped_tx = stopped.start_transaction();
    for (path, key) in writes {
        let element = Element::new_item(key.to_vec());
        carried
            .insert(
                path,
                key,
                element.clone(),
                None,
                Some(&carried_tx),
                &GROVE_V5,
            )
            .unwrap()
            .expect("grove version 5 inserts");
        stopped
            .insert(path, key, element, None, Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("grove version 6 inserts");
    }
    assert!(!stopped.is_finalized(Some(&stopped_tx)).unwrap());
    assert!(matches!(
        stopped.root_hash(Some(&stopped_tx), &GROVE_V6).unwrap(),
        Err(Error::NotFinalized("a root hash"))
    ));
    // What a write put is read back before the finalize.
    for (path, key) in writes {
        let read = stopped
            .get(path, key, Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("the element is read");
        assert_eq!(read, Element::new_item(key.to_vec()));
    }
    let finalize = stopped.finalize(&stopped_tx, &GROVE_V6);
    finalize.value.expect("the finalize");
    assert_eq!(finalize.cost.storage_cost.added_bytes, 0);
    assert!(stopped.is_finalized(Some(&stopped_tx)).unwrap());
    let root = |db: &TempGroveDb, tx, version| db.root_hash(Some(tx), version).unwrap().unwrap();
    assert_eq!(
        root(&stopped, &stopped_tx, &GROVE_V6),
        root(&carried, &carried_tx, &GROVE_V5)
    );
    stopped
        .commit_transaction(stopped_tx)
        .unwrap()
        .expect("a finalized transaction commits");
    carried.commit_transaction(carried_tx).unwrap().unwrap();
    assert_eq!(
        stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
}

#[test]
fn a_commit_of_a_transaction_that_is_not_finalized_is_refused() {
    let db = grove();
    let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
    let tx = db.start_transaction();
    db.insert(
        &[b"a"],
        b"k",
        Element::new_item(vec![9]),
        None,
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the insert");
    assert!(matches!(
        db.commit_transaction(tx).unwrap(),
        Err(Error::NotFinalized("a commit"))
    ));
    assert_eq!(db.root_hash(None, &GROVE_V6).unwrap().unwrap(), before);
}

/// The engine a `GroveDb` was opened on commits a transaction by its own
/// call, which a caller reaches through `GroveDb::engine`, past the commit
/// of GroveDB. It refuses a transaction that is not finalized as that one
/// does, for a write that stopped at a Merk, at a tree that keeps its data
/// flat, and for a boundary that was given and never written: the database
/// is as it was. After a finalize the engine's commit is taken, and the
/// grove is the one grove version 5 leaves.
#[test]
fn a_commit_through_the_engine_of_a_transaction_that_is_not_finalized_is_refused() {
    use crate::engine::Engine;

    let grove_with_a_flat_tree = || {
        let db = grove();
        let tree = Element::empty_mmr_tree();
        (db.insert(EMPTY, b"m", tree, None, None, &GROVE_V5).unwrap()).expect("a flat tree");
        db
    };
    type Marks = fn(&TempGroveDb, &crate::Transaction<'_>);
    let stops: [(&str, Marks); 3] = [
        ("a write that stopped at a Merk", |db, tx| {
            let item = Element::new_item(vec![9]);
            (db.insert(&[b"a"], b"k", item, None, Some(tx), &GROVE_V6)
                .unwrap())
            .expect("the insert");
        }),
        ("a write that stopped at a flat tree", |db, tx| {
            (db.mmr_tree_append(EMPTY, b"m", vec![1; 8], Some(tx), &GROVE_V6)
                .unwrap())
            .expect("the append");
        }),
        ("a boundary that was given", |db, tx| {
            db.give_boundary(&path(&[b"c"]), tx, &GROVE_V6)
                .expect("a boundary");
        }),
    ];
    for (stop, marks) in stops {
        let db = grove_with_a_flat_tree();
        let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
        let tx = db.start_transaction();
        marks(&db, &tx);
        assert!(!db.is_finalized(Some(&tx)).expect("the marks are read"));
        let refused = (db.engine().commit_transaction(tx).unwrap())
            .expect_err("the engine commits no transaction that is not finalized");
        assert!(
            refused.to_string().contains("not finalized"),
            "{stop}: {refused:?}"
        );
        assert_eq!(
            db.root_hash(None, &GROVE_V6).unwrap().unwrap(),
            before,
            "{stop}"
        );
        let issues = db
            .verify_grovedb(None, true, false, &GROVE_V6)
            .expect("the grove is verified");
        assert!(issues.is_empty(), "{stop}: {issues:?}");
    }

    let ended = [&GROVE_V5, &GROVE_V6].map(|version| {
        let db = grove_with_a_flat_tree();
        let tx = db.start_transaction();
        let item = Element::new_item(vec![9]);
        (db.insert(&[b"a"], b"k", item, None, Some(&tx), version)
            .unwrap())
        .expect("the insert");
        (db.mmr_tree_append(EMPTY, b"m", vec![1; 8], Some(&tx), version)
            .unwrap())
        .expect("the append");
        (db.finalize(&tx, version).unwrap()).expect("the finalize");
        (db.engine().commit_transaction(tx).unwrap())
            .expect("the engine commits a finalized transaction");
        db.root_hash(None, version).unwrap().unwrap()
    });
    assert_eq!(ended[0], ended[1]);
}

/// A snapshot is read-only, and the commit of one says so. The engine
/// says it before it looks for marks, also in a process that put one: the
/// answer of that commit is the storage's, whatever a look for marks
/// would have met.
#[test]
fn the_commit_of_a_snapshot_by_the_engine_says_read_only_and_looks_for_no_mark() {
    use super::seam::looks_for_marks;
    use crate::engine::Engine;

    let db = grove();
    let tx = db.start_transaction();
    let item = Element::new_item(vec![9]);
    (db.insert(&[b"a"], b"k", item, None, Some(&tx), &GROVE_V6))
        .unwrap()
        .expect("a write that stops, which puts a mark in this process");
    drop(tx);
    let snapshot = db.engine().start_snapshot_read_transaction();
    let (refused, looks) = looks_for_marks(|| db.engine().commit_transaction(snapshot).unwrap());
    assert!(
        matches!(
            refused,
            Err(grovedb_storage::Error::SnapshotReadOnlyTransaction(_))
        ),
        "{refused:?}"
    );
    assert_eq!(looks, 0, "the engine looked for marks first");
}

/// Through `GroveDb` the commit of a snapshot is looked at once, by
/// `GroveDb`, in a process that put a mark: the engine's own commit, which
/// looks again for a write transaction, says that a snapshot is read-only
/// before it looks.
#[test]
fn the_commit_of_a_snapshot_through_grovedb_looks_for_marks_once() {
    use super::seam::looks_for_marks;

    let db = grove();
    let tx = db.start_transaction();
    let item = Element::new_item(vec![9]);
    (db.insert(&[b"a"], b"k", item, None, Some(&tx), &GROVE_V6))
        .unwrap()
        .expect("a write that stops, which puts a mark in this process");
    drop(tx);
    let snapshot = db.start_snapshot_read_transaction();
    let (refused, looks) = looks_for_marks(|| db.commit_transaction(snapshot).unwrap());
    assert!(
        matches!(
            refused,
            Err(Error::StorageError(
                grovedb_storage::Error::SnapshotReadOnlyTransaction(_)
            ))
        ),
        "{refused:?}"
    );
    assert_eq!(looks, 1);
}

/// A commit is given no grove version, and a write of grove version 5 is
/// of one that has no stop points. Each asks the flag of the process
/// whether a mark was ever put in it, and looks for the marks of its
/// transaction only where one was, the commit in GroveDB and again in the
/// engine's own commit: in a process that put none, the write and the
/// commit after it read nothing for stop points, and leave the grove they
/// leave elsewhere.
///
/// The tests of this binary share the flag, and this one puts a mark
/// itself first. So the half before a mark is asked through the seam of
/// the flag (`propagation::seam`), and a look is counted where the marks
/// are read.
#[test]
fn a_write_and_a_commit_look_for_no_mark_in_a_process_that_put_none() {
    use super::seam::{as_before_any_mark, looks_for_marks};

    let stopped = grove();
    let tx = stopped.start_transaction();
    let item = Element::new_item(vec![9]);
    (stopped.insert(&[b"a"], b"k", item, None, Some(&tx), &GROVE_V6))
        .unwrap()
        .expect("a write that stops, which puts a mark in this process");
    assert!(matches!(
        stopped.commit_transaction(tx).unwrap(),
        Err(Error::NotFinalized("a commit"))
    ));

    let written_and_committed = |db: &TempGroveDb| {
        let tx = db.start_transaction();
        let item = Element::new_item(vec![9]);
        let (written, for_the_write) =
            looks_for_marks(|| db.insert(&[b"a"], b"k", item, None, Some(&tx), &GROVE_V5));
        written.unwrap().expect("the write of grove version 5");
        let (committed, for_the_commit) = looks_for_marks(|| db.commit_transaction(tx));
        committed.unwrap().expect("the commit");
        let root = db.root_hash(None, &GROVE_V5).unwrap().unwrap();
        (for_the_write, for_the_commit, root)
    };
    let (for_the_write, for_the_commit, after_a_mark) = written_and_committed(&grove());
    assert_eq!(
        (for_the_write, for_the_commit),
        (1, 2),
        "where a mark was put, the write looks once, and the commit twice: GroveDB's and the \
         engine's own"
    );
    let (for_the_write, for_the_commit, before_any) =
        as_before_any_mark(|| written_and_committed(&grove()));
    assert_eq!(
        (for_the_write, for_the_commit),
        (0, 0),
        "where no mark was put, neither looks"
    );
    assert_eq!(before_any, after_a_mark);
}

/// A mark is in no committed state that the commit of GroveDB left, or the
/// commit of one of its engines. One comes there below them: by the commit
/// of the storage transaction itself, or by records ingested past the
/// transactions. Here a transaction in which an append stopped at a tree
/// that keeps its data flat is committed as such a commit leaves it: by
/// the engine with the flag of the process held unset, so that neither
/// commit looks. A later process does not know of the mark. Its flag is unset: a write of grove
/// version 5 and a commit look for no mark, and are taken over this one,
/// while `is_finalized` of a transaction says that it is not. A finalize
/// of grove version 6 reads the marks whatever the flag says: it carries
/// what stopped and takes the mark away, and the grove is that of grove
/// version 5 with the same writes.
#[test]
fn a_mark_that_was_committed_past_grovedb_is_carried_by_a_finalize_in_a_later_process() {
    use super::seam::as_before_any_mark;
    use crate::engine::Engine;

    let with_a_flat_tree = || {
        let db = grove();
        let tree = Element::empty_mmr_tree();
        (db.insert(EMPTY, b"m", tree, None, None, &GROVE_V5).unwrap()).expect("a flat tree");
        db
    };
    let item = || Element::new_item(vec![9]);

    let stopped = with_a_flat_tree();
    let tx = stopped.start_transaction();
    (stopped.mmr_tree_append(EMPTY, b"m", vec![1; 8], Some(&tx), &GROVE_V6))
        .unwrap()
        .expect("an append that stops");
    as_before_any_mark(|| stopped.engine().commit_transaction(tx).unwrap())
        .expect("a commit that looks for no mark, as one below the engine");

    as_before_any_mark(|| {
        let tx = stopped.start_transaction();
        assert!(!stopped.is_finalized(Some(&tx)).expect("the marks are read"));
        (stopped.insert(&[b"c"], b"k", item(), None, Some(&tx), &GROVE_V5))
            .unwrap()
            .expect("a write of grove version 5 over the mark");
        (stopped.commit_transaction(tx).unwrap()).expect("a commit over the mark");

        let tx = stopped.start_transaction();
        assert!(!stopped.is_finalized(Some(&tx)).expect("the marks are read"));
        (stopped.finalize(&tx, &GROVE_V6).unwrap()).expect("the finalize of the later process");
        assert!(stopped.is_finalized(Some(&tx)).expect("the marks are read"));
        (stopped.commit_transaction(tx).unwrap()).expect("the commit after it");
    });

    let carried = with_a_flat_tree();
    (carried.mmr_tree_append(EMPTY, b"m", vec![1; 8], None, &GROVE_V5))
        .unwrap()
        .expect("the append, carried");
    (carried.insert(&[b"c"], b"k", item(), None, None, &GROVE_V5))
        .unwrap()
        .expect("the write, carried");
    assert_eq!(
        stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
    let issues = stopped
        .verify_grovedb(None, true, false, &GROVE_V6)
        .expect("the grove is verified");
    assert!(issues.is_empty(), "{issues:?}");
}

/// A boundary that a commit below GroveDB left in a committed state, under
/// a host that a later write changed. The record still names the host it
/// was made under, so a write of grove version 6 to that tree, in a later
/// process, begins from the stale record, and its finalize finds a host
/// that is not the one the record names: a conflict, with the mark still
/// standing. No call of `GroveDb` takes the record away: the finalize is a
/// conflict as often as it is asked, and the commit is refused.
///
/// The tree keeps its data flat. LigninDB refuses the commit of a
/// transaction in which the element of a Merk is marked pending by itself
/// (`transactions.md`, CM1), below the engine's look for marks, and a stop
/// at a tree that keeps its data flat does not make it: so this is the stop
/// that reaches a committed state on both engines.
#[test]
fn a_boundary_that_was_committed_past_grovedb_under_a_host_that_changed_is_a_conflict_at_the_finalize(
) {
    use super::seam::as_before_any_mark;
    use crate::engine::Engine;

    let db = grove();
    (db.insert(
        EMPTY,
        b"m",
        Element::empty_mmr_tree(),
        None,
        None,
        &GROVE_V5,
    )
    .unwrap())
    .expect("a flat tree");

    // An append that stops at the tree, committed below GroveDB: its
    // boundary and its mark are in the committed state, and the element of
    // the tree is behind.
    let tx = db.start_transaction();
    (db.mmr_tree_append(EMPTY, b"m", vec![1; 8], Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("an append that stops");
    as_before_any_mark(|| db.engine().commit_transaction(tx).unwrap())
        .expect("a commit that looks for no mark, as one below the engine");

    // A later process, which put no mark, changes the host: an append of
    // grove version 5 begins from the element and carries into it.
    as_before_any_mark(|| {
        let tx = db.start_transaction();
        (db.mmr_tree_append(EMPTY, b"m", vec![2; 8], Some(&tx), &GROVE_V5)
            .unwrap())
        .expect("an append of grove version 5 over the mark");
        (db.commit_transaction(tx).unwrap()).expect("a commit over the mark");
    });

    // An append of grove version 6 under the boundary, and its finalize.
    let tx = db.start_transaction();
    assert!(!db.is_finalized(Some(&tx)).expect("the marks are read"));
    (db.mmr_tree_append(EMPTY, b"m", vec![3; 8], Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("an append of grove version 6 under the boundary");
    for asked in ["first", "again"] {
        let refused = (db.finalize(&tx, &GROVE_V6).unwrap()).expect_err("the finalize is refused");
        assert!(refused.is_commit_conflict(), "{asked}: {refused:?}");
        assert_eq!(marked(&db, &tx), vec![path(&[b"m"])], "{asked}");
        assert!(!db.is_finalized(Some(&tx)).expect("the marks are read"));
    }
    assert!(matches!(
        db.commit_transaction(tx).unwrap(),
        Err(Error::NotFinalized(_))
    ));
}

#[test]
fn a_write_with_no_transaction_finalizes_itself() {
    let carried = grove();
    let stopped = grove();
    for version in [&GROVE_V5, &GROVE_V6] {
        let db = if version.protocol_version == 6 {
            &stopped
        } else {
            &carried
        };
        db.insert(
            &[b"a", b"b"],
            b"k",
            Element::new_item(vec![9]),
            None,
            None,
            version,
        )
        .unwrap()
        .expect("the insert");
    }
    assert_eq!(
        stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
    let tx = stopped.start_transaction();
    assert!(stopped.is_finalized(Some(&tx)).unwrap());
}

/// The same writes on grove version 5, carried one by one, and on grove
/// version 6 with one finalize after them: the root hash of both.
fn roots_of(
    writes: &dyn Fn(
        &TempGroveDb,
        &crate::Transaction<'_>,
        &'static grovedb_version::version::GroveVersion,
    ),
) -> ([u8; 32], [u8; 32]) {
    let carried = grove();
    let carried_tx = carried.start_transaction();
    writes(&carried, &carried_tx, &GROVE_V5);
    let stopped = grove();
    let stopped_tx = stopped.start_transaction();
    writes(&stopped, &stopped_tx, &GROVE_V6);
    stopped
        .finalize(&stopped_tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    let roots = (
        carried
            .root_hash(Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap(),
        stopped
            .root_hash(Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .unwrap(),
    );
    carried.commit_transaction(carried_tx).unwrap().unwrap();
    stopped.commit_transaction(stopped_tx).unwrap().unwrap();
    roots
}

#[test]
fn a_merk_that_holds_a_host_is_written_after_the_merk_under_the_host_was_emptied() {
    let (carried, stopped) = roots_of(&|db, tx, version| {
        db.delete(&[b"a", b"b"], b"i", None, Some(tx), version)
            .unwrap()
            .expect("the one item of the Merk is removed");
        for key in [b"k1", b"k2", b"k3"] {
            db.insert(
                &[b"a"],
                key,
                Element::new_item(vec![7]),
                None,
                Some(tx),
                version,
            )
            .unwrap()
            .expect("the Merk that holds the host is written");
        }
        db.insert(
            &[b"a", b"b"],
            b"again",
            Element::new_item(vec![8]),
            None,
            Some(tx),
            version,
        )
        .unwrap()
        .expect("the emptied Merk is written again");
    });
    assert_eq!(carried, stopped);
}

/// A tree `hh` that holds three trees with two items each, and four items
/// beside them.
fn hosts_beside_items() -> TempGroveDb {
    let db = make_empty_grovedb();
    let insert = |path: &[&[u8]], key: &[u8], element: Element| {
        db.insert(path, key, element, None, None, &GROVE_V5)
            .unwrap()
            .expect("the grove is made");
    };
    insert(EMPTY, b"hh", Element::empty_tree());
    for leaf in [b"l1", b"l2", b"l3"] {
        insert(&[b"hh"], leaf, Element::empty_tree());
        for item in [b"x", b"y"] {
            insert(&[b"hh", leaf], item, Element::new_item(vec![1; 40]));
        }
    }
    for item in [b"k0", b"k1", b"k2", b"k3"] {
        insert(&[b"hh"], item, Element::new_item(vec![2; 40]));
    }
    db
}

/// Empties the three trees of [`hosts_beside_items`], removes the items
/// beside their hosts, which rewrites the Merk that holds the hosts, and
/// writes one of the emptied trees again.
fn empty_the_hosts_and_remove_beside_them(
    db: &TempGroveDb,
    tx: &crate::Transaction<'_>,
    version: &'static grovedb_version::version::GroveVersion,
) {
    for leaf in [b"l1", b"l2", b"l3"] {
        for item in [b"x", b"y"] {
            db.delete(&[b"hh", leaf], item, None, Some(tx), version)
                .unwrap()
                .expect("an item of a leaf is removed");
        }
    }
    for item in [b"k0", b"k1", b"k2", b"k3"] {
        db.delete(&[b"hh"], item, None, Some(tx), version)
            .unwrap()
            .expect("an item beside the hosts is removed");
    }
    db.insert(
        &[b"hh", b"l2"],
        b"z",
        Element::new_item(vec![3]),
        None,
        Some(tx),
        version,
    )
    .unwrap()
    .expect("an emptied leaf is written again");
}

#[test]
fn a_host_is_rewritten_by_a_removal_beside_it_after_the_merks_under_it_were_emptied() {
    let (build, writes) = (hosts_beside_items, empty_the_hosts_and_remove_beside_them);
    let carried = build();
    let carried_tx = carried.start_transaction();
    writes(&carried, &carried_tx, &GROVE_V5);
    let stopped = build();
    let stopped_tx = stopped.start_transaction();
    writes(&stopped, &stopped_tx, &GROVE_V6);
    stopped
        .finalize(&stopped_tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    assert_eq!(
        stopped
            .root_hash(Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .unwrap(),
        carried
            .root_hash(Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap()
    );
    stopped.commit_transaction(stopped_tx).unwrap().unwrap();
}

/// The writes that [`side_by_side`] makes of each of the two Merks before
/// a scope is open, where it is asked to.
#[cfg(grovedb_test_engine = "lignin")]
const WRITTEN_BEFORE: [(&[&[u8]], &[u8], u8); 2] = [(&[b"a"], b"p1", 5), (&[b"a", b"b"], b"p2", 6)];

/// Two write scopes of one transaction, open together: the first writes
/// the Merk `a`, and the second then writes the Merk `a/b`, whose host is
/// in `a`. With `written_before`, a write with no scope stopped at each of
/// the two before. Each is given `given`, in the order of the writes,
/// before a scope is open. What the second write answers, and with both
/// merged and a finalize, the root hash.
#[cfg(grovedb_test_engine = "lignin")]
fn side_by_side(given: &[&[&[u8]]], written_before: bool) -> (Result<(), Error>, Option<[u8; 32]>) {
    use crate::engine::Engine;

    let db = grove();
    let tx = db.start_transaction();
    for (path, key, value) in WRITTEN_BEFORE.iter().filter(|_| written_before) {
        let item = Element::new_item(vec![*value]);
        (db.insert(*path, key, item, None, Some(&tx), &GROVE_V6)
            .unwrap())
        .expect("a write that stops, before a scope is open");
    }
    for path in given {
        let path: Vec<Vec<u8>> = path.iter().map(|segment| segment.to_vec()).collect();
        db.give_boundary(&path, &tx, &GROVE_V6)
            .expect("a boundary is given before a scope is open");
    }
    let engine = db.engine();
    let ancestor = engine.open_write_scope(&tx).expect("a scope");
    let child = engine.open_write_scope(&tx).expect("a scope beside it");
    db.insert(
        &[b"a"],
        b"k1",
        Element::new_item(vec![1]),
        None,
        Some(crate::LigninEngine::scope_transaction(&ancestor)),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the ancestor is written");
    let written = db
        .insert(
            &[b"a", b"b"],
            b"k2",
            Element::new_item(vec![2]),
            None,
            Some(crate::LigninEngine::scope_transaction(&child)),
            &GROVE_V6,
        )
        .unwrap();
    if written.is_err() {
        return (written, None);
    }
    engine
        .merge_write_scope(child)
        .expect("the child's scope merges");
    engine
        .merge_write_scope(ancestor)
        .expect("the ancestor's scope merges");
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    let root = db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap();
    (written, Some(root))
}

#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_of_a_child_and_a_write_of_an_ancestor_end_side_by_side() {
    for written_before in [false, true] {
        side_by_side_as_carried_one_by_one(written_before);
    }
}

/// A subtree that a write stopped at before the scopes were opened has its
/// boundary and its mark from that write: a write of it through a scope
/// finds the boundary, reads no host and leaves the marks, which are one
/// unit, alone. So the two scopes end side by side as they do where the
/// boundaries were given.
#[cfg(grovedb_test_engine = "lignin")]
fn side_by_side_as_carried_one_by_one(written_before: bool) {
    let (written, root) = side_by_side(&[&[b"a"], &[b"a", b"b"]], written_before);
    written.expect("the child is written beside a writer of its ancestor");
    let carried = grove();
    let carried_tx = carried.start_transaction();
    let before = WRITTEN_BEFORE.iter().filter(|_| written_before).copied();
    let writes: [(&[&[u8]], &[u8], u8); 2] = [(&[b"a"], b"k1", 1), (&[b"a", b"b"], b"k2", 2)];
    for (path, key, value) in before.chain(writes) {
        carried
            .insert(
                path,
                key,
                Element::new_item(vec![value]),
                None,
                Some(&carried_tx),
                &GROVE_V5,
            )
            .unwrap()
            .expect("grove version 5 inserts");
    }
    assert_eq!(
        root,
        Some(
            carried
                .root_hash(Some(&carried_tx), &GROVE_V5)
                .unwrap()
                .unwrap()
        )
    );
}

/// Without its boundary the child reads its host to open its Merk, which
/// is a claim on the Merk the other scope writes.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_that_was_given_no_boundary_reads_its_host_and_is_refused_beside_a_writer_of_it() {
    let (written, _) = side_by_side(&[&[b"a"]], false);
    let refused = written.expect_err("the child reads the Merk that another scope writes");
    assert!(
        format!("{refused:?}").contains("Overlap"),
        "refused otherwise: {refused:?}"
    );
}

/// A call of grove version 5 looks for marks where a mark was ever put in
/// the process. Through the view of a write scope that is a read of the
/// unit of the marks, and a claim on it. Beside a scope that wrote that
/// unit, by a write of grove version 6 that stopped with no boundary
/// given, the call is refused as an overlap, also one that has nothing to
/// write, which grove version 5 took before there were stop points. With
/// no such scope beside it the call is taken, and charged nothing for the
/// look.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_call_of_grove_version_5_through_a_scope_claims_the_unit_of_the_marks() {
    use crate::engine::Engine;

    let db = grove();
    let tx = db.start_transaction();
    let engine = db.engine();
    let stops = engine.open_write_scope(&tx).expect("a scope");
    let beside = engine.open_write_scope(&tx).expect("a scope beside it");
    let item = Element::new_item(vec![1]);
    let through = crate::LigninEngine::scope_transaction(&stops);
    (db.insert(&[b"c"], b"k", item, None, Some(through), &GROVE_V6)
        .unwrap())
    .expect("a write that stops, with no boundary given");
    let through = crate::LigninEngine::scope_transaction(&beside);
    let refused = (db
        .apply_batch(vec![], None, Some(through), &GROVE_V5)
        .unwrap())
    .expect_err("the batch of no operation reads the unit that the other scope wrote");
    assert!(
        format!("{refused:?}").contains("Overlap"),
        "refused otherwise: {refused:?}"
    );

    let alone = grove();
    let tx = alone.start_transaction();
    let scope = alone.engine().open_write_scope(&tx).expect("a scope");
    let through = crate::LigninEngine::scope_transaction(&scope);
    let nothing = alone.apply_batch(vec![], None, Some(through), &GROVE_V5);
    assert_eq!(nothing.cost, Default::default());
    nothing.value.expect("a batch of no operation, alone");
    let item = Element::new_item(vec![1]);
    (alone
        .insert(&[b"c"], b"k", item, None, Some(through), &GROVE_V5)
        .unwrap())
    .expect("a write of grove version 5 through a scope that is alone");
}

/// `transactions.md`, 18.8: two transactions that each create the root of
/// one empty Merk write no node of that Merk in common, and from grove
/// version 6 they do not rewrite its host before a finalize either. The
/// boundary of the Merk is what both write: the second commit is a
/// conflict, as it is on grove version 5.
#[test]
fn two_transactions_that_each_create_the_root_of_one_empty_merk_conflict() {
    for version in [&GROVE_V5, &GROVE_V6] {
        let db = make_empty_grovedb();
        db.insert(EMPTY, b"e", Element::empty_tree(), None, None, &GROVE_V5)
            .unwrap()
            .expect("an empty tree");
        let first = db.start_transaction();
        let second = db.start_transaction();
        for (tx, key) in [(&first, b"x"), (&second, b"y")] {
            db.insert(
                &[b"e"],
                key,
                Element::new_item(vec![1]),
                None,
                Some(tx),
                version,
            )
            .unwrap()
            .expect("the root of the Merk is created");
        }
        for tx in [&first, &second] {
            db.finalize(tx, version).unwrap().expect("the finalize");
        }
        db.commit_transaction(first)
            .unwrap()
            .expect("the first commit");
        let refused = db
            .commit_transaction(second)
            .unwrap()
            .expect_err("the second commit");
        assert!(
            refused.is_commit_conflict(),
            "grove version {}: {refused:?}",
            version.protocol_version
        );
        let held = |key: &[u8]| db.get(&[b"e"], key, None, version).unwrap().is_ok();
        assert!(held(b"x") && !held(b"y"));
    }
}

/// The same with the second finalize made after the first commit: the
/// second transaction then rewrites the host as the first committed it,
/// and its boundary is the one key that both wrote.
#[test]
fn a_finalize_after_a_commit_beside_it_does_not_hide_the_conflict_of_two_roots() {
    let db = make_empty_grovedb();
    db.insert(EMPTY, b"e", Element::empty_tree(), None, None, &GROVE_V5)
        .unwrap()
        .expect("an empty tree");
    let first = db.start_transaction();
    let second = db.start_transaction();
    for (tx, key) in [(&first, b"x"), (&second, b"y")] {
        db.insert(
            &[b"e"],
            key,
            Element::new_item(vec![1]),
            None,
            Some(tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the root of the Merk is created");
    }
    db.finalize(&first, &GROVE_V6)
        .unwrap()
        .expect("the finalize");
    db.commit_transaction(first)
        .unwrap()
        .expect("the first commit");
    // The second transaction is finalized, if the engine lets it, and is
    // not committed either way.
    let finalized = db.finalize(&second, &GROVE_V6).unwrap();
    let committed = finalized.and_then(|()| db.commit_transaction(second).unwrap());
    let refused = committed.expect_err("the second transaction does not commit");
    assert!(refused.is_commit_conflict(), "{refused:?}");
    let held = |key: &[u8]| db.get(&[b"e"], key, None, &GROVE_V6).unwrap().is_ok();
    assert!(held(b"x") && !held(b"y"));
}

/// A Merk whose boundary was given is opened by its record, at the root
/// its host named when the boundary was given, by a write and by a
/// finalize alike. Where no write stopped at it and a finalize carries it
/// because a host in it was rewritten, its own host is held to what the
/// Merk above had of it when the boundary was given, as the host of a
/// stopped subtree is. Here another transaction commits two items into
/// the Merk, which gives it another root. The finalize would open the Merk
/// at the root it had, carry that part of it, and leave the other's items
/// reached from no root: it is refused as a conflict, the transaction does
/// not commit, and the grove is the one the other commit left.
///
/// On grove version 5 there is no boundary to give: the write of the
/// transaction comes after the other commit, reads what it left, and both
/// are in the grove.
#[test]
fn a_commit_beside_that_gives_another_root_to_a_merk_whose_boundary_was_given_is_a_conflict() {
    let made = || {
        let db = make_empty_grovedb();
        for (above, key) in [(EMPTY, b"m"), (&[b"m" as &[u8]] as &[&[u8]], b"c")] {
            let tree = Element::empty_tree();
            (db.insert(above, key, tree, None, None, &GROVE_V5).unwrap()).expect("a tree");
        }
        db
    };
    let item = || Element::new_item(vec![1]);
    for version in [&GROVE_V5, &GROVE_V6] {
        let db = made();
        let given = db.start_transaction();
        db.give_boundary(&path(&[b"m"]), &given, version)
            .expect("a boundary, where the grove version has one to give");
        let other = db.start_transaction();
        for key in [b"d", b"e"] {
            (db.insert(&[b"m"], key, item(), None, Some(&other), &GROVE_V5)
                .unwrap())
            .expect("an item of the other transaction");
        }
        (db.commit_transaction(other).unwrap()).expect("the commit beside");
        let beside_left = db.root_hash(None, version).unwrap().unwrap();

        (db.insert(&[b"m", b"c"], b"k", item(), None, Some(&given), version)
            .unwrap())
        .expect("a write under the Merk that was given its boundary");
        let finalized = db.finalize(&given, version).unwrap();
        let reached = |key: &[u8]| db.get(&[b"m"], key, None, version).unwrap().is_ok();
        if stops(version) {
            let refused = finalized.expect_err("the finalize is refused");
            assert!(refused.is_commit_conflict(), "{refused:?}");
            assert_eq!(
                marked(&db, &given),
                [path(&[b"m"]), path(&[b"m", b"c"])],
                "the marks stand"
            );
            let commit = db.commit_transaction(given).unwrap();
            assert!(matches!(commit, Err(Error::NotFinalized(_))), "{commit:?}");
            let left = db.root_hash(None, version).unwrap().unwrap();
            assert_eq!(left, beside_left, "the grove is the other commit's");
        } else {
            finalized.expect("grove version 5 has nothing to finalize");
            (db.commit_transaction(given).unwrap()).expect("the commit after the other");
            let under = db.get(&[b"m", b"c"], b"k", None, version).unwrap();
            under.expect("the write of the transaction");
        }
        assert!(
            reached(b"d") && reached(b"e"),
            "the other's items are reached"
        );
        let issues = db
            .verify_grovedb(None, true, false, version)
            .expect("the grove is verified");
        assert!(issues.is_empty(), "{issues:?}");
    }
}

/// A commit beside the transaction that writes the element which hosts a
/// subtree the transaction stopped at. What the transaction left at the
/// stop was made from the subtree as that element named it, so a finalize
/// does not carry it into another element: it is refused as a conflict,
/// before it writes anything, and the transaction does not commit. On
/// grove version 5 both transactions rewrote the host, and the second
/// commit is the conflict. Either way the grove is the one the first
/// commit left.
///
/// The host is taken away and put again as a tree of another kind, with
/// other flags, or with another shape of what it keeps flat; or, with the
/// transaction beside on grove version 5, it is rewritten for a root of
/// the subtree, which was empty, so that the two wrote no node in common.
#[test]
fn a_commit_beside_that_writes_the_host_of_a_stopped_subtree_is_a_conflict() {
    use crate::operations::delete::DeleteOptions;

    type Host = fn() -> Element;
    #[derive(Clone, Copy)]
    enum Beside {
        PutsAnother(Host),
        WritesIntoItOnGroveVersion5,
    }
    let bulk = |power| Element::empty_bulk_append_tree(power).expect("a bulk tree");
    let with_flags = || Element::empty_tree_with_flags(Some(vec![7]));
    let mmr_with_flags = || Element::empty_mmr_tree_with_flags(Some(vec![7]));
    let cases: [(&str, Element, Beside); 6] = [
        // The transaction also stops at a tree inside the one whose host
        // is written beside. Its finalize carries that tree into the
        // subtree first, and the subtree, as it then is, into the host its
        // boundary named.
        (
            "a tree of another kind, over a tree that holds one",
            Element::empty_tree(),
            Beside::PutsAnother(Element::empty_sum_tree),
        ),
        (
            "a tree of another kind",
            Element::empty_tree(),
            Beside::PutsAnother(Element::empty_sum_tree),
        ),
        (
            "the same tree with other flags",
            Element::empty_tree(),
            Beside::PutsAnother(with_flags),
        ),
        (
            "a flat tree of another shape",
            bulk(2),
            Beside::PutsAnother(|| Element::empty_bulk_append_tree(3).expect("a bulk tree")),
        ),
        (
            "a flat tree with other flags",
            Element::empty_mmr_tree(),
            Beside::PutsAnother(mmr_with_flags),
        ),
        (
            "a root of the subtree, on grove version 5",
            Element::empty_tree(),
            Beside::WritesIntoItOnGroveVersion5,
        ),
    ];
    for (case, host, beside) in cases {
        let ended = [&GROVE_V5, &GROVE_V6].map(|version| {
            let db = make_empty_grovedb();
            (db.insert(EMPTY, b"t", host.clone(), None, None, &GROVE_V5)
                .unwrap())
            .expect("the host");
            let holds_a_tree = case.ends_with("holds one");
            if holds_a_tree {
                let inside = Element::empty_tree();
                (db.insert(&[b"t"], b"u", inside, None, None, &GROVE_V5)
                    .unwrap())
                .expect("a tree inside");
            }
            let stopped = db.start_transaction();
            let other = db.start_transaction();
            if holds_a_tree {
                let item = Element::new_item(vec![3]);
                (db.insert(&[b"t", b"u"], b"z", item, None, Some(&stopped), version)
                    .unwrap())
                .expect("the write of the transaction into the tree inside");
            }
            let value = vec![1; 8];
            match &host {
                Element::BulkAppendTree(..) => (db
                    .bulk_append(EMPTY, b"t", value, Some(&stopped), version)
                    .unwrap())
                .map(drop),
                Element::MmrTree(..) => (db
                    .mmr_tree_append(EMPTY, b"t", value, Some(&stopped), version)
                    .unwrap())
                .map(drop),
                _ => {
                    let item = Element::new_item(value);
                    db.insert(&[b"t"], b"x", item, None, Some(&stopped), version)
                        .unwrap()
                }
            }
            .expect("the write of the transaction");
            match beside {
                Beside::PutsAnother(another) => {
                    let options = Some(DeleteOptions {
                        allow_deleting_non_empty_trees: true,
                        deleting_non_empty_trees_returns_error: false,
                        ..Default::default()
                    });
                    (db.delete(EMPTY, b"t", options, Some(&other), version)
                        .unwrap())
                    .expect("the host is taken away beside");
                    (db.insert(EMPTY, b"t", another(), None, Some(&other), version)
                        .unwrap())
                    .expect("another host is put beside");
                    (db.finalize(&other, version).unwrap()).expect("the finalize beside");
                }
                Beside::WritesIntoItOnGroveVersion5 => {
                    let item = Element::new_item(vec![2]);
                    (db.insert(&[b"t"], b"y", item, None, Some(&other), &GROVE_V5)
                        .unwrap())
                    .expect("a root of the subtree is written beside");
                }
            }
            (db.commit_transaction(other).unwrap()).expect("the commit beside");
            let beside_left = db.root_hash(None, version).unwrap().unwrap();

            let finalized = db.finalize(&stopped, version).unwrap();
            if stops(version) {
                let refused = finalized.expect_err("the finalize is refused");
                assert!(refused.is_commit_conflict(), "{case}: {refused:?}");
                let marks = marked(&db, &stopped);
                assert!(marks.contains(&path(&[b"t"])), "{case}: {marks:?}");
                assert_eq!(marks.len(), 1 + usize::from(holds_a_tree), "{case}");
                let commit = db.commit_transaction(stopped).unwrap();
                assert!(matches!(commit, Err(Error::NotFinalized(_))), "{case}");
            } else {
                finalized.expect("grove version 5 has nothing to finalize");
                let refused = (db.commit_transaction(stopped).unwrap())
                    .expect_err("the second commit is refused");
                assert!(refused.is_commit_conflict(), "{case}: {refused:?}");
            }
            let left = db.root_hash(None, version).unwrap().unwrap();
            assert_eq!(left, beside_left, "{case}: the grove is the first commit's");
            let issues = db
                .verify_grovedb(None, true, false, version)
                .expect("the grove is verified");
            assert!(issues.is_empty(), "{case}: {issues:?}");
            left
        });
        assert_eq!(ended[0], ended[1], "{case}: on both grove versions");
    }
}

/// What the Merk at `above` has of the element under `key`, as `tx` holds
/// it.
fn commitment_of(
    db: &TempGroveDb,
    above: &[&[u8]],
    key: &[u8],
    tx: &crate::Transaction<'_>,
) -> [u8; 32] {
    use grovedb_path::SubtreePath;

    use crate::engine::Engine;

    let storage = (db.engine().subtree(SubtreePath::from(above), None, tx)).unwrap();
    super::host_commitment(&storage, key, &GROVE_V6)
        .expect("the read of a host")
        .expect("the host")
}

/// A transaction is written on one grove version from a stop to the
/// finalize after it. A write of grove version 5 into a subtree that a
/// write of grove version 6 stopped at would open the subtree by its host,
/// which is behind, and rewrite the host for its own root, while the
/// boundary keeps the root of the write that stopped. It is refused where
/// it is made, for nothing, and writes nothing: the finalize carries the
/// write that stopped, and the grove is the one that write leaves alone.
///
/// The write of grove version 5 puts a key that is not there, puts another
/// value under the one key the subtree has, or puts back the value that
/// key had before the write that stopped. The last would leave the Merk
/// above with what it had of the host at the stop, over a subtree that the
/// boundary's root is not of: no finalize could tell it from no write.
#[test]
fn a_write_of_grove_version_5_after_a_stop_is_refused_where_it_is_made() {
    let (carried, _) = roots_of(&|db, tx, version| {
        let item = Element::new_item(vec![7]);
        (db.insert(&[b"a", b"b"], b"i", item, None, Some(tx), version)
            .unwrap())
        .expect("a write under a host");
    });
    let at: &[&[u8]] = &[b"a", b"b"];
    let seconds: [(&[u8], fn(&[u8]) -> Vec<u8>); 3] = [
        (b"k2", |_| vec![8]),
        (b"i", |_| vec![8]),
        (b"i", |before| before.to_vec()),
    ];
    for (second, value) in seconds {
        let db = grove();
        let tx = db.start_transaction();
        let before = match db.get(at, b"i", None, &GROVE_V6).unwrap() {
            Ok(Element::Item(before, _)) => before,
            other => panic!("the grove has an item under the key: {other:?}"),
        };
        (db.insert(
            at,
            b"i",
            Element::new_item(vec![7]),
            None,
            Some(&tx),
            &GROVE_V6,
        ))
        .unwrap()
        .expect("the write that stops");
        let refused = db.insert(
            at,
            second,
            Element::new_item(value(&before)),
            None,
            Some(&tx),
            &GROVE_V5,
        );
        assert_eq!(refused.cost, Default::default());
        assert!(
            matches!(
                refused.value,
                Err(Error::NotFinalized(asked)) if asked == super::A_WRITE_THAT_CARRIES_TO_THE_ROOT
            ),
            "{:?}",
            refused.value
        );
        assert_eq!(marked(&db, &tx), [path(at)]);
        (db.finalize(&tx, &GROVE_V6).unwrap()).expect("the finalize");
        assert_eq!(
            db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
            carried
        );
        // With no mark the write of grove version 5 is taken.
        (db.insert(
            at,
            second,
            Element::new_item(value(&before)),
            None,
            Some(&tx),
            &GROVE_V5,
        ))
        .unwrap()
        .expect("the write of grove version 5 after the finalize");
        (db.commit_transaction(tx).unwrap()).expect("the commit");
        let issues = db
            .verify_grovedb(None, true, false, &GROVE_V6)
            .expect("the grove is verified");
        assert!(issues.is_empty(), "{issues:?}");
    }
}

/// So it is where the mark is of a boundary that was given and that no
/// write has stopped at yet.
#[test]
fn a_write_of_grove_version_5_is_refused_while_a_boundary_that_was_given_stands() {
    let db = grove();
    let tx = db.start_transaction();
    db.give_boundary(&path(&[b"a", b"b"]), &tx, &GROVE_V6)
        .expect("a boundary is given");
    let write = |tx| {
        let item = Element::new_item(vec![8]);
        db.insert(&[b"a", b"b"], b"k", item, None, tx, &GROVE_V5)
            .unwrap()
    };
    let refused = write(Some(&tx));
    assert!(
        matches!(refused, Err(Error::NotFinalized(_))),
        "{refused:?}"
    );
    (db.finalize(&tx, &GROVE_V6).unwrap()).expect("the finalize");
    write(Some(&tx)).expect("the write of grove version 5 after the finalize");
    (db.commit_transaction(tx).unwrap()).expect("the commit");
}

/// A commit beside the transaction that takes away the Merk which holds
/// the host of a subtree the transaction stopped at, or a Merk above that
/// one, with all that is under it, and leaves nothing in its place, or an
/// item, or a tree that keeps its data flat. The finalize opens the Merk of
/// the host by its own host, which is no longer there or hosts no Merk: it
/// is refused as the conflict it is, as where the host alone was taken
/// away, and as no failure of a path. On grove version 5 the transaction
/// rewrote the Merks that the other removed, and its commit is the
/// conflict. Either way the grove is the one the first commit left.
#[test]
fn a_commit_beside_that_removes_a_merk_above_a_stopped_subtree_is_a_conflict() {
    use crate::operations::delete::DeleteOptions;

    // The path of the stopped subtree, the segment of it that the other
    // transaction takes away, and what it puts there.
    type Case = (
        &'static str,
        &'static [&'static [u8]],
        usize,
        Option<fn() -> Element>,
    );
    let an_item: fn() -> Element = || Element::new_item(vec![7]);
    let cases: [Case; 6] = [
        ("the Merk that holds the host", &[b"s", b"t"], 0, None),
        ("the Merk above that one", &[b"r", b"s", b"t"], 0, None),
        (
            "an item for the Merk that holds the host",
            &[b"s", b"t"],
            0,
            Some(an_item),
        ),
        (
            "an item for the Merk above that one",
            &[b"r", b"s", b"t"],
            0,
            Some(an_item),
        ),
        (
            "an item for the Merk that holds the host, under a Merk that stays",
            &[b"r", b"s", b"t"],
            1,
            Some(an_item),
        ),
        (
            "a tree that keeps its data flat for the Merk that holds the host",
            &[b"s", b"t"],
            0,
            Some(Element::empty_mmr_tree),
        ),
    ];
    for (case, at, taken, in_its_place) in cases {
        let ended = [&GROVE_V5, &GROVE_V6].map(|version| {
            let db = make_empty_grovedb();
            for depth in 0..at.len() {
                let tree = Element::empty_tree();
                (db.insert(&at[..depth], at[depth], tree, None, None, &GROVE_V5)
                    .unwrap())
                .expect("a tree");
            }
            (db.insert(
                EMPTY,
                b"beside",
                Element::new_item(vec![5]),
                None,
                None,
                &GROVE_V5,
            )
            .unwrap())
            .expect("an item beside the trees");
            let stopped = db.start_transaction();
            let other = db.start_transaction();
            let item = Element::new_item(vec![1]);
            (db.insert(at, b"x", item, None, Some(&stopped), version)
                .unwrap())
            .expect("the write of the transaction");
            let options = Some(DeleteOptions {
                allow_deleting_non_empty_trees: true,
                deleting_non_empty_trees_returns_error: false,
                ..Default::default()
            });
            (db.delete(&at[..taken], at[taken], options, Some(&other), version)
                .unwrap())
            .expect("the trees are taken away beside");
            if let Some(element) = in_its_place {
                let (above, key) = (&at[..taken], at[taken]);
                (db.insert(above, key, element(), None, Some(&other), version)
                    .unwrap())
                .expect("an element where the tree was");
            }
            (db.finalize(&other, version).unwrap()).expect("the finalize beside");
            (db.commit_transaction(other).unwrap()).expect("the commit beside");
            let beside_left = db.root_hash(None, version).unwrap().unwrap();

            let finalized = db.finalize(&stopped, version).unwrap();
            if stops(version) {
                let refused = finalized.expect_err("the finalize is refused");
                assert!(refused.is_commit_conflict(), "{case}: {refused:?}");
                assert_eq!(marked(&db, &stopped), [path(at)], "{case}");
                let commit = db.commit_transaction(stopped).unwrap();
                assert!(matches!(commit, Err(Error::NotFinalized(_))), "{case}");
            } else {
                finalized.expect("grove version 5 has nothing to finalize");
                let refused = (db.commit_transaction(stopped).unwrap())
                    .expect_err("the second commit is refused");
                assert!(refused.is_commit_conflict(), "{case}: {refused:?}");
            }
            let left = db.root_hash(None, version).unwrap().unwrap();
            assert_eq!(left, beside_left, "{case}: the grove is the first commit's");
            let issues = db
                .verify_grovedb(None, true, false, version)
                .expect("the grove is verified");
            assert!(issues.is_empty(), "{case}: {issues:?}");
            left
        });
        assert_eq!(ended[0], ended[1], "{case}: on both grove versions");
    }
}

/// What the host of a stopped subtree is held to is read in the call that
/// stops, as everything that call reads is. A commit beside that lands
/// while a call of the transaction runs, between what the call reads and
/// what it applies, is no more looked for than on grove version 5: the
/// engine finds it or nothing does. Here a delete calls its caller for the
/// split of a removal, with the node above the removed one read and
/// nothing applied, and the caller commits another transaction that wrote
/// the item of that node. Whether the commit of the first is then taken,
/// what the item is and the root hash of the grove are the same on both
/// grove versions, and the grove verifies.
///
/// The Merk is the tree `t` with the items `a`, `c` and `i` and then `f`,
/// which is a leaf under `i`: the delete of `f` writes `i` again as it
/// read it.
#[test]
fn a_commit_beside_that_lands_inside_a_call_ends_as_on_grove_version_5() {
    use grovedb_costs::storage_cost::removal::StorageRemovedBytes;

    let ended = [&GROVE_V5, &GROVE_V6].map(|version| {
        let db = grove();
        let a: &[&[u8]] = &[b"t"];
        let tree = Element::empty_tree();
        (db.insert(EMPTY, b"t", tree, None, None, &GROVE_V5).unwrap()).expect("a tree");
        for key in [b"a", b"c", b"i"] {
            let item = Element::new_item(vec![2]);
            (db.insert(a, key, item, None, None, &GROVE_V5).unwrap()).expect("an item");
        }
        let flagged = Element::new_item_with_flags(vec![1], Some(vec![0]));
        (db.insert(a, b"f", flagged, None, None, &GROVE_V5).unwrap()).expect("an item with flags");
        let tx = db.start_transaction();
        let called = std::cell::Cell::new(0);
        db.delete_with_sectional_storage_function(
            a.into(),
            b"f",
            None,
            Some(&tx),
            &mut |_: &mut crate::ElementFlags, key_bytes: u32, value_bytes: u32| {
                if called.replace(called.get() + 1) == 0 {
                    let other = db.start_transaction();
                    let item = Element::new_item(vec![9]);
                    (db.insert(a, b"i", item, None, Some(&other), version)
                        .unwrap())
                    .expect("the write beside");
                    (db.finalize(&other, version).unwrap()).expect("the finalize beside");
                    (db.commit_transaction(other).unwrap()).expect("the commit beside");
                }
                Ok((
                    StorageRemovedBytes::BasicStorageRemoval(key_bytes),
                    StorageRemovedBytes::BasicStorageRemoval(value_bytes),
                ))
            },
            version,
        )
        .unwrap()
        .expect("the delete");
        assert_eq!(called.get(), 1, "the caller was called for the removal");
        (db.finalize(&tx, version).unwrap()).expect("the finalize");
        let taken = db.commit_transaction(tx).unwrap().is_ok();
        let item = db.get(a, b"i", None, version).unwrap().expect("the item");
        let issues = db
            .verify_grovedb(None, true, false, version)
            .expect("the grove is verified");
        assert!(issues.is_empty(), "{issues:?}");
        (taken, item, db.root_hash(None, version).unwrap().unwrap())
    });
    assert_eq!(ended[0], ended[1], "on both grove versions");
    // What the engine does with it. RocksDB holds a transaction to a key
    // from its first write of it: the commit is taken, and the write of
    // the other transaction is gone. LigninDB holds a transaction to what
    // it read: its commit is a conflict, and the grove is the other's.
    #[cfg(grovedb_test_engine = "rocksdb")]
    assert_eq!(
        (ended[0].0, &ended[0].1),
        (true, &Element::new_item(vec![2]))
    );
    #[cfg(grovedb_test_engine = "lignin")]
    assert_eq!(
        (ended[0].0, &ended[0].1),
        (false, &Element::new_item(vec![9]))
    );
}

/// A commit beside the transaction that writes what a tree which keeps
/// its data flat holds, and leaves the element of the tree as it is
/// stored: it clears a tree of one record and appends one, so that the
/// element counts one record before and after. The transaction appended
/// to the tree as it was, and wrote no record the other wrote. Its
/// finalize would carry a root made from the first record over the
/// second. The Merk above has another hash of the element, for the root
/// under it, and the finalize is refused as a conflict; on grove version
/// 5 the second commit is.
#[test]
fn a_commit_beside_that_writes_a_flat_tree_under_an_element_it_leaves_as_it_is_is_a_conflict() {
    let ended = [&GROVE_V5, &GROVE_V6].map(|version| {
        let db = make_empty_grovedb();
        (db.insert(
            EMPTY,
            b"t",
            Element::empty_mmr_tree(),
            None,
            None,
            &GROVE_V5,
        )
        .unwrap())
        .expect("a tree");
        (db.mmr_tree_append(EMPTY, b"t", vec![1; 8], None, &GROVE_V5)
            .unwrap())
        .expect("its one record");
        let host = db
            .get_raw(EMPTY.into(), b"t", None, version)
            .unwrap()
            .expect("the host");
        let stopped = db.start_transaction();
        let other = db.start_transaction();
        (db.mmr_tree_append(EMPTY, b"t", vec![2; 8], Some(&stopped), version)
            .unwrap())
        .expect("the append of the transaction");
        db.clear_subtree(&[b"t"], None, Some(&other), &GROVE_V5)
            .expect("the tree is cleared beside");
        (db.mmr_tree_append(EMPTY, b"t", vec![3; 8], Some(&other), &GROVE_V5)
            .unwrap())
        .expect("another record is appended beside");
        (db.commit_transaction(other).unwrap()).expect("the commit beside");
        let beside_left = db.root_hash(None, version).unwrap().unwrap();
        let after = db
            .get_raw(EMPTY.into(), b"t", None, version)
            .unwrap()
            .expect("the host");
        assert_eq!(after, host, "the element is stored as it was");

        let finalized = db.finalize(&stopped, version).unwrap();
        if stops(version) {
            let refused = finalized.expect_err("the finalize is refused");
            assert!(refused.is_commit_conflict(), "{refused:?}");
        } else {
            finalized.expect("grove version 5 has nothing to finalize");
            let refused = (db.commit_transaction(stopped).unwrap())
                .expect_err("the second commit is refused");
            assert!(refused.is_commit_conflict(), "{refused:?}");
        }
        let left = db.root_hash(None, version).unwrap().unwrap();
        assert_eq!(left, beside_left, "the grove is the first commit's");
        left
    });
    assert_eq!(ended[0], ended[1], "on both grove versions");
}

/// A read that fails where a finalize holds a host to what it was is the
/// failure of the read, and no conflict: nobody wrote beside the
/// transaction. The marks stand, and the finalize made again carries.
///
/// The key of the host is read twice before anything is written: where
/// the Merk that holds it is opened, which has the host for its root, and
/// where the host is held to what it was. Each read is failed in turn.
#[test]
fn a_read_of_the_host_that_fails_in_a_finalize_is_no_conflict() {
    use crate::tests::{
        faultable_reads::{with_one_failed_parent_read, RefusedReads, INJECTED_READ_FAILURE},
        SuiteEngine,
    };

    let mut failures = Vec::new();
    for passes in [0, 1] {
        let dir = tempfile::TempDir::new().expect("a directory");
        let db = crate::GroveDb::<RefusedReads<SuiteEngine>>::open_with_engine(dir.path())
            .expect("a database");
        let insert = |at: &[&[u8]], key: &[u8], element: Element, tx, version| {
            (db.insert(at, key, element, None, tx, version).unwrap()).expect("an element");
        };
        insert(EMPTY, b"a", Element::empty_tree(), None, &GROVE_V5);
        insert(&[b"a"], b"b", Element::empty_tree(), None, &GROVE_V5);
        let tx = db.start_transaction();
        insert(
            &[b"a", b"b"],
            b"k",
            Element::new_item(vec![1]),
            Some(&tx),
            &GROVE_V6,
        );
        let (failed, read) =
            with_one_failed_parent_read(b"b", passes, || db.finalize(&tx, &GROVE_V6).unwrap());
        assert!(read, "the host was read {passes} times and once more");
        let failed = failed.expect_err("the read failed");
        assert!(!failed.is_commit_conflict(), "{failed:?}");
        failures.push(failed);
        assert!(!db.is_finalized(Some(&tx)).unwrap());
        db.finalize(&tx, &GROVE_V6)
            .unwrap()
            .expect("the finalize, made again");
        (db.commit_transaction(tx).unwrap()).expect("the commit");
        (db.get(&[b"a" as &[u8], b"b"], b"k", None, &GROVE_V6)
            .unwrap())
        .expect("what was written");
    }
    // The second is the read that holds the host: its failure is the
    // Merk's, as the read returned it. The open before it says what it
    // said of a failed open before there were stop points.
    assert!(
        matches!(&failures[1], Error::MerkError(of_the_read)
            if of_the_read.to_string().contains(INJECTED_READ_FAILURE)),
        "{:?}",
        failures[1]
    );
}

fn stops(grove_version: &grovedb_version::version::GroveVersion) -> bool {
    super::writes_stop(grove_version).expect("the rules of the grove version")
}

/// `transactions.md`, 14.4: a write that stops rewrites nothing above its
/// stop point, so a commit beside the transaction that changes another
/// Merk writes no key the transaction wrote. The finalize that follows
/// reads the hosts as that commit left them, and the transaction commits
/// with both changes. On grove version 5 every write rewrites the root
/// Merk, and the same transaction is refused as a conflict.
#[test]
fn a_commit_to_another_merk_does_not_disturb_a_transaction_that_stopped() {
    let both = grove();
    let changes: [(&[&[u8]], &[u8]); 2] = [(&[b"a", b"b"], b"k"), (&[b"c"], b"m")];
    for (path, key) in changes {
        both.insert(path, key, Element::new_item(vec![5]), None, None, &GROVE_V5)
            .unwrap()
            .expect("both changes, one after the other");
    }
    let expected = both.root_hash(None, &GROVE_V5).unwrap().unwrap();

    let carried = grove();
    let stopped = grove();
    for (db, version) in [(&carried, &GROVE_V5), (&stopped, &GROVE_V6)] {
        let tx = db.start_transaction();
        db.insert(
            &[b"a", b"b"],
            b"k",
            Element::new_item(vec![5]),
            None,
            Some(&tx),
            version,
        )
        .unwrap()
        .expect("the transaction writes a Merk");
        db.insert(
            &[b"c"],
            b"m",
            Element::new_item(vec![5]),
            None,
            None,
            version,
        )
        .unwrap()
        .expect("a commit beside it writes another");
        db.finalize(&tx, version).unwrap().expect("the finalize");
        let committed = db.commit_transaction(tx).unwrap();
        match version.protocol_version {
            6 => {
                committed.expect("no key of the transaction was written beside it");
                assert_eq!(db.root_hash(None, version).unwrap().unwrap(), expected);
            }
            _ => assert!(committed
                .expect_err("both rewrote the root Merk")
                .is_commit_conflict()),
        }
    }
}

/// How often a node is handed to the engine under each key, by `writes`
/// and then by a finalize, in a grove with a host that holds eight trees
/// and, on `version`, one write into each of them.
fn puts_of_a_host_of_many(
    version: &'static grovedb_version::version::GroveVersion,
) -> (
    std::collections::BTreeMap<Vec<u8>, usize>,
    std::collections::BTreeMap<Vec<u8>, usize>,
) {
    use crate::tests::{
        faultable_reads::{with_counted_puts, RefusedReads},
        SuiteEngine,
    };

    const HOST: &[u8] = b"the-host-of-many";
    let dir = tempfile::TempDir::new().expect("a directory");
    let db = crate::GroveDb::<RefusedReads<SuiteEngine>>::open_with_engine(dir.path())
        .expect("a database");
    let leaf = |number: u8| vec![b'l', number];
    db.insert(EMPTY, HOST, Element::empty_tree(), None, None, &GROVE_V5)
        .unwrap()
        .expect("the host");
    for number in 0..8 {
        db.insert(
            &[HOST],
            &leaf(number),
            Element::empty_tree(),
            None,
            None,
            &GROVE_V5,
        )
        .unwrap()
        .expect("a tree under the host");
    }
    let tx = db.start_transaction();
    let ((), written) = with_counted_puts(|| {
        for number in 0..8 {
            let leaf = leaf(number);
            db.insert(
                &[HOST, leaf.as_slice()],
                b"an-item",
                Element::new_item(vec![number]),
                None,
                Some(&tx),
                version,
            )
            .unwrap()
            .expect("a write under the host");
        }
    });
    let ((), finalized) = with_counted_puts(|| {
        db.finalize(&tx, version).unwrap().expect("the finalize");
    });
    db.commit_transaction(tx).unwrap().expect("the commit");
    (written, finalized)
}

/// A finalize whose batch the engine refuses returns what it was charged
/// up to there, with what the engine charged the refused application, and
/// the marks stand: the call is made again and ends in the grove of grove
/// version 5.
#[test]
fn a_finalize_that_fails_returns_what_it_was_charged_and_is_made_again() {
    use grovedb_costs::OperationCost;

    use crate::tests::{
        faultable_reads::{with_one_failed_application, RefusedReads},
        SuiteEngine,
    };

    let roots = [&GROVE_V5, &GROVE_V6].map(|version| {
        let dir = tempfile::TempDir::new().expect("a directory");
        let db = crate::GroveDb::<RefusedReads<SuiteEngine>>::open_with_engine(dir.path())
            .expect("a database");
        let insert = |path: &[&[u8]], key: &[u8], element: Element, tx| {
            (db.insert(path, key, element, None, tx, version).unwrap()).expect("an element");
        };
        insert(EMPTY, b"a", Element::empty_tree(), None);
        insert(&[b"a"], b"b", Element::empty_tree(), None);
        let tx = db.start_transaction();
        insert(&[b"a", b"b"], b"i", Element::new_item(vec![1]), Some(&tx));
        if version.protocol_version == GROVE_V6.protocol_version {
            let refused = OperationCost::with_seek_count(1_000);
            let (failed, fired) =
                with_one_failed_application(0, refused, || db.finalize(&tx, version));
            assert!(fired, "the finalize applies a batch");
            assert!(failed.value.is_err());
            assert!(
                (1_000..1_100).contains(&failed.cost.seek_count),
                "{:?}",
                failed.cost
            );
            assert!(!db.is_finalized(Some(&tx)).expect("the marks are read"));
            let again = db.finalize(&tx, version);
            again.value.expect("the finalize, made again");
            assert!(again.cost.seek_count < 100, "{:?}", again.cost);
        }
        let root = db.root_hash(Some(&tx), version).unwrap().expect("a root");
        db.commit_transaction(tx).unwrap().expect("the commit");
        root
    });
    assert_eq!(roots[1], roots[0]);
}

/// The marks a write takes with a host it removes are taken in a step
/// after the write (`cost-model.md`, SP6). Where the engine refuses that
/// step, the removal is applied and the marks stand: the write returns
/// the refusal with what the engine charged it, and a rollback to the
/// savepoint before the write leaves the transaction as it was.
#[test]
fn a_removal_whose_marks_are_not_taken_returns_what_the_engine_charged_and_is_rolled_back() {
    use grovedb_costs::OperationCost;

    use crate::{
        operations::delete::DeleteOptions,
        tests::{
            faultable_reads::{with_one_failed_application, RefusedReads},
            SuiteEngine,
        },
    };

    let tree_and_all = Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    });
    // The application that fails is the last one the removal makes: the
    // one before it removed the host.
    let mut after_the_removal = false;
    for passes in 0..6 {
        let dir = tempfile::TempDir::new().expect("a directory");
        let db = crate::GroveDb::<RefusedReads<SuiteEngine>>::open_with_engine(dir.path())
            .expect("a database");
        let insert = |path: &[&[u8]], key: &[u8], element: Element, tx| {
            (db.insert(path, key, element, None, tx, &GROVE_V6).unwrap()).expect("an element");
        };
        insert(EMPTY, b"a", Element::empty_tree(), None);
        insert(&[b"a"], b"b", Element::empty_tree(), None);
        let tx = db.start_transaction();
        insert(&[b"a", b"b"], b"i", Element::new_item(vec![1]), Some(&tx));
        let marks = || super::marked_under(db.engine(), &[], &tx).expect("the marks are read");
        assert_eq!(marks(), [path(&[b"a", b"b"])]);
        db.set_savepoint(&tx).expect("a savepoint");
        let refused = OperationCost::with_seek_count(1_000);
        let (removed, fired) = with_one_failed_application(passes, refused, || {
            db.delete(&[b"a"], b"b", tree_and_all.clone(), Some(&tx), &GROVE_V6)
        });
        if !fired {
            removed.value.expect("the removal");
            break;
        }
        assert!(removed.value.is_err());
        assert!(removed.cost.seek_count >= 1_000, "{:?}", removed.cost);
        let gone = (db.get(&[b"a"], b"b", Some(&tx), &GROVE_V6).unwrap()).is_err();
        if gone {
            // The removal stopped at the Merk it removed the host from,
            // and the mark of the subtree that went with the host stands.
            after_the_removal = true;
            assert_eq!(marks(), [path(&[b"a"]), path(&[b"a", b"b"])]);
        }
        db.rollback_to_savepoint(&tx).expect("the rollback");
        assert_eq!(marks(), [path(&[b"a", b"b"])]);
        (db.get(&[b"a", b"b"], b"i", Some(&tx), &GROVE_V6).unwrap())
            .expect("the tree and its item are there again");
        db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
        db.commit_transaction(tx).unwrap().expect("the commit");
    }
    assert!(after_the_removal, "no application failed after the removal");
}

/// An ancestor that eight writes share is handed to the engine eight
/// times where every write carries to the root, and once, by the
/// finalize, where the writes stop.
#[test]
fn an_ancestor_that_many_writes_share_is_written_once_by_the_finalize() {
    let host: &[u8] = b"the-host-of-many";
    let puts = |counted: &std::collections::BTreeMap<Vec<u8>, usize>, key: &[u8]| {
        counted.get(key).copied().unwrap_or(0)
    };

    let (written, finalized) = puts_of_a_host_of_many(&GROVE_V5);
    assert_eq!(puts(&written, host), 8);
    assert!(
        finalized.is_empty(),
        "grove version 5 has nothing to finalize"
    );

    let (written, finalized) = puts_of_a_host_of_many(&GROVE_V6);
    // A write puts the item it adds, and no node above its own Merk.
    assert_eq!(written.len(), 1);
    assert_eq!(puts(&written, b"an-item"), 8);
    // The finalize puts the host once, and each tree under it once: the
    // eight are rewritten in one application of the Merk that holds them.
    assert_eq!(puts(&finalized, host), 1);
    for number in 0..8 {
        assert_eq!(puts(&finalized, &[b'l', number]), 1, "the tree {number}");
    }
    assert_eq!(finalized.len(), 9);
}

fn marked(db: &TempGroveDb, tx: &crate::Transaction<'_>) -> Vec<Vec<Vec<u8>>> {
    super::marked_under(db.engine(), &[], tx).expect("the marks are read")
}

fn path(segments: &[&[u8]]) -> Vec<Vec<u8>> {
    segments.iter().map(|segment| segment.to_vec()).collect()
}

/// A write stops at the Merk it changed: one mark, on that Merk, and none
/// on a Merk above it. The root Merk has no host and no mark.
#[test]
fn a_write_leaves_one_mark_at_the_merk_it_changed() {
    let db = grove();
    let tx = db.start_transaction();
    let insert = |path: &[&[u8]], key: &[u8]| {
        db.insert(
            path,
            key,
            Element::new_item(vec![9]),
            None,
            Some(&tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the insert");
    };
    insert(EMPTY, b"k");
    assert!(marked(&db, &tx).is_empty());
    assert!(db.is_finalized(Some(&tx)).unwrap());
    insert(&[b"a", b"b"], b"k");
    assert_eq!(marked(&db, &tx), [path(&[b"a", b"b"])]);
    insert(&[b"a", b"b"], b"l");
    insert(&[b"c"], b"k");
    assert_eq!(marked(&db, &tx), [path(&[b"a", b"b"]), path(&[b"c"])]);
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    assert!(marked(&db, &tx).is_empty());
    // A second finalize finds no mark, does nothing and costs nothing.
    let again = db.finalize(&tx, &GROVE_V6);
    again.value.expect("a finalize with no mark");
    assert_eq!(again.cost, Default::default());
}

/// A write that stops stages the mark with the boundary, where a mark
/// stands and where none does: the two are applied together, and a
/// subtree that has the boundary of a write is never without its mark for
/// what became of the marks before the write was applied. Here the mark is
/// taken away by hand, and the boundary left.
#[test]
fn a_write_that_stops_stages_its_mark_where_a_boundary_is_and_no_mark() {
    use grovedb_path::SubtreePath;
    use grovedb_storage::FlatStore;

    use super::record::mark_key;
    use crate::engine::Engine;
    #[allow(unused_imports)]
    use crate::engine::SubtreeHandle;

    let carried = grove();
    let carried_tx = carried.start_transaction();
    let db = grove();
    let tx = db.start_transaction();
    let at: &[&[u8]] = &[b"a", b"b"];
    let insert = |key: &[u8]| {
        let element = Element::new_item(key.to_vec());
        (carried.insert(at, key, element.clone(), None, Some(&carried_tx), &GROVE_V5))
            .unwrap()
            .expect("grove version 5 inserts");
        (db.insert(at, key, element, None, Some(&tx), &GROVE_V6))
            .unwrap()
            .expect("grove version 6 inserts");
    };
    insert(b"k1");
    assert_eq!(marked(&db, &tx), [path(at)]);
    let root = (db.engine())
        .immediate_subtree(SubtreePath::empty(), &tx)
        .unwrap();
    (root.meta().delete(mark_key(&path(at)), None))
        .unwrap()
        .expect("the mark is taken away");
    assert!(marked(&db, &tx).is_empty());

    insert(b"k2");
    assert_eq!(marked(&db, &tx), [path(at)]);
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    assert_eq!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
        (carried.root_hash(Some(&carried_tx), &GROVE_V5).unwrap()).unwrap()
    );
}

/// The marks and the boundaries are records of the transaction: a
/// rollback to a savepoint takes those of the writes it undoes, and
/// leaves those of the writes before it.
#[test]
fn a_rollback_to_a_savepoint_takes_the_marks_of_the_writes_it_undoes() {
    let carried = grove();
    let carried_tx = carried.start_transaction();
    let stopped = grove();
    let stopped_tx = stopped.start_transaction();
    for (db, tx, version) in [
        (&carried, &carried_tx, &GROVE_V5),
        (&stopped, &stopped_tx, &GROVE_V6),
    ] {
        let insert = |path: &[&[u8]], key: &[u8]| {
            db.insert(
                path,
                key,
                Element::new_item(vec![9]),
                None,
                Some(tx),
                version,
            )
            .unwrap()
            .expect("the insert");
        };
        insert(&[b"a"], b"kept");
        db.set_savepoint(tx).expect("a savepoint");
        insert(&[b"a", b"b"], b"undone");
        insert(&[b"c"], b"undone");
        insert(&[b"a"], b"undone");
        if version.protocol_version == 6 {
            assert_eq!(marked(db, tx).len(), 3);
        }
        db.rollback_to_savepoint(tx).expect("the rollback");
        if version.protocol_version == 6 {
            assert_eq!(marked(db, tx), [path(&[b"a"])]);
        }
        insert(&[b"c"], b"after");
        db.finalize(tx, version).unwrap().expect("the finalize");
    }
    assert_eq!(
        stopped
            .root_hash(Some(&stopped_tx), &GROVE_V6)
            .unwrap()
            .unwrap(),
        carried
            .root_hash(Some(&carried_tx), &GROVE_V5)
            .unwrap()
            .unwrap()
    );
    stopped.commit_transaction(stopped_tx).unwrap().unwrap();
    carried.commit_transaction(carried_tx).unwrap().unwrap();
    assert_eq!(
        stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
        carried.root_hash(None, &GROVE_V5).unwrap().unwrap()
    );
}

/// A boundary that was given and that no write stopped at is a mark like
/// any other until a finalize, which removes it and carries nothing.
#[test]
fn a_boundary_that_was_given_and_not_written_is_removed_by_a_finalize() {
    let db = grove();
    let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
    let tx = db.start_transaction();
    db.give_boundary(&path(&[b"a", b"b"]), &tx, &GROVE_V6)
        .expect("a boundary is given");
    assert_eq!(marked(&db, &tx), [path(&[b"a", b"b"])]);
    assert!(!db.is_finalized(Some(&tx)).unwrap());
    // It holds what the Merk above has of the element that hosts the
    // subtree, for the finalize after a write to hold the host to.
    let given = super::boundary_at(db.engine(), &path(&[b"a", b"b"]), &tx)
        .expect("a read")
        .expect("the boundary");
    assert_eq!(given.under, Some(commitment_of(&db, &[b"a"], b"b", &tx)));
    let finalize = db.finalize(&tx, &GROVE_V6);
    finalize.value.expect("the finalize");
    assert_eq!(finalize.cost, Default::default());
    assert!(db.is_finalized(Some(&tx)).unwrap());
    assert_eq!(db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(), before);
    db.commit_transaction(tx).unwrap().expect("the commit");
    assert_eq!(db.root_hash(None, &GROVE_V6).unwrap().unwrap(), before);
}

/// No write stops on a grove version whose writes carry to the root, and a
/// boundary that was given there would stand with its mark and no
/// finalize to take them away. None is given: the transaction stays
/// finalized, and is committed.
#[test]
fn no_boundary_is_given_on_a_grove_version_whose_writes_carry_to_the_root() {
    let db = grove();
    let tx = db.start_transaction();
    db.give_boundary(&path(&[b"a", b"b"]), &tx, &GROVE_V5)
        .expect("nothing is given");
    assert!(marked(&db, &tx).is_empty());
    assert!(super::boundary_at(db.engine(), &path(&[b"a", b"b"]), &tx)
        .expect("a read")
        .is_none());
    let finalize = db.finalize(&tx, &GROVE_V5);
    finalize.value.expect("nothing to finalize");
    assert_eq!(finalize.cost, Default::default());
    (db.commit_transaction(tx).unwrap()).expect("the transaction commits");
}

/// A grove version whose writes carry to the root has no finalize: with no
/// mark the call does nothing, and with a mark of another grove version's
/// write it is refused and leaves the mark.
#[test]
fn a_grove_version_whose_writes_carry_to_the_root_finalizes_nothing() {
    let db = grove();
    let tx = db.start_transaction();
    let nothing = db.finalize(&tx, &GROVE_V5);
    nothing.value.expect("no mark, nothing to do");
    assert_eq!(nothing.cost, Default::default());
    db.insert(
        &[b"a"],
        b"k",
        Element::new_item(vec![9]),
        None,
        Some(&tx),
        &GROVE_V6,
    )
    .unwrap()
    .expect("a write that stops");
    assert!(matches!(
        db.finalize(&tx, &GROVE_V5).unwrap(),
        Err(Error::NotSupported(_))
    ));
    assert_eq!(marked(&db, &tx), [path(&[b"a"])]);
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
}

/// A root hash, a proof and a verification are given a grove version, and
/// on one whose writes carry to the root they look for no mark: each
/// answers as it did before there were stop points, also in a transaction
/// that a write of grove version 6 stopped in, which is no transaction to
/// ask them of. A commit is given no grove version and refuses that
/// transaction.
#[test]
fn the_calls_of_a_grove_version_that_carries_to_the_root_look_for_no_mark() {
    use grovedb_query::Query;

    use crate::PathQuery;

    let db = grove();
    let tx = db.start_transaction();
    let item = Element::new_item(vec![9]);
    (db.insert(&[b"a"], b"k", item, None, Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("a write that stops");
    let mut all = Query::new();
    all.insert_all();
    let query = PathQuery::new_unsized(vec![b"a".to_vec()], all);
    let proof = |version| db.get_proved_path_query(&query, None, Some(&tx), version);
    assert!(matches!(
        proof(&GROVE_V6).unwrap(),
        Err(Error::NotFinalized(_))
    ));
    assert!(matches!(
        proof(&GROVE_V5).unwrap(),
        Err(Error::NotSupported(_))
    ));
    assert!(matches!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap(),
        Err(Error::NotFinalized(_))
    ));
    (db.root_hash(Some(&tx), &GROVE_V5).unwrap()).expect("a root hash, of hosts that are behind");
    assert!(matches!(
        db.verify_grovedb(Some(&tx), false, false, &GROVE_V6),
        Err(Error::NotFinalized(_))
    ));
    // The verification of grove version 5 is made: what it answers of
    // hosts that are behind is its own, and no refusal for a mark.
    let carried = db.verify_grovedb(Some(&tx), false, false, &GROVE_V5);
    assert!(
        !matches!(carried, Err(Error::NotFinalized(_))),
        "{carried:?}"
    );
    assert!(matches!(
        db.commit_transaction(tx).unwrap(),
        Err(Error::NotFinalized(_))
    ));
}

/// A proof is of a finalized tree. Asked through a transaction with a
/// write that stopped, it is refused as not finalized. After the finalize
/// and the commit, the proofs of the grove are, byte for byte, those of
/// the grove that grove version 5 leaves after the same writes, and they
/// verify to its root hash.
#[test]
fn a_proof_is_refused_before_the_finalize_and_is_that_of_grove_version_5_after_it() {
    use grovedb_query::Query;

    use crate::{GroveDb, PathQuery};

    let mut all = Query::new();
    all.insert_all();
    let queries = [
        PathQuery::new_unsized(vec![b"a".to_vec(), b"b".to_vec()], all.clone()),
        PathQuery::new_unsized(vec![b"a".to_vec()], all.clone()),
        PathQuery::new_unsized(vec![b"c".to_vec()], all.clone()),
        PathQuery::new_unsized(vec![], all),
    ];
    let writes: [(&[&[u8]], &[u8]); 4] = [
        (&[b"a", b"b"], b"k1"),
        (&[b"a"], b"k2"),
        (&[b"c"], b"k3"),
        (EMPTY, b"k4"),
    ];
    let carried = grove();
    let stopped = grove();
    for (db, version) in [(&carried, &GROVE_V5), (&stopped, &GROVE_V6)] {
        let tx = db.start_transaction();
        for (path, key) in writes {
            db.insert(
                path,
                key,
                Element::new_item(key.to_vec()),
                None,
                Some(&tx),
                version,
            )
            .unwrap()
            .expect("the insert");
        }
        if version.protocol_version == 6 {
            assert!(matches!(
                db.get_proved_path_query(&queries[0], None, Some(&tx), version)
                    .unwrap(),
                Err(Error::NotFinalized("a proof"))
            ));
            assert!(matches!(
                db.verify_grovedb(Some(&tx), true, true, version),
                Err(Error::NotFinalized("a verification of the grove"))
            ));
        }
        db.finalize(&tx, version).unwrap().expect("the finalize");
        db.commit_transaction(tx).unwrap().expect("the commit");
        assert!(db
            .verify_grovedb(None, true, true, version)
            .expect("the grove is verified")
            .is_empty());
    }
    let root = carried.root_hash(None, &GROVE_V5).unwrap().unwrap();
    for query in &queries {
        let of_carried = carried
            .prove_query(query, None, &GROVE_V5)
            .unwrap()
            .expect("grove version 5 proves");
        let of_stopped = stopped
            .prove_query(query, None, &GROVE_V6)
            .unwrap()
            .expect("grove version 6 proves");
        assert_eq!(of_stopped, of_carried);
        let (proved, rows) =
            GroveDb::verify_query(&of_stopped, query, &GROVE_V6).expect("the proof verifies");
        assert_eq!(proved, root);
        assert!(!rows.is_empty());
    }
}

/// A transaction that is rolled back has no mark left, of GroveDB's or of
/// the engine's: it is finalized, writes again and commits.
#[test]
fn a_rollback_of_the_transaction_takes_every_mark() {
    let db = grove();
    let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
    let tx = db.start_transaction();
    let insert = |path: &[&[u8]], key: &[u8]| {
        db.insert(
            path,
            key,
            Element::new_item(vec![9]),
            None,
            Some(&tx),
            &GROVE_V6,
        )
        .unwrap()
        .expect("the insert");
    };
    db.delete(&[b"a", b"b"], b"i", None, Some(&tx), &GROVE_V6)
        .unwrap()
        .expect("a Merk is emptied");
    insert(&[b"c"], b"k");
    assert_eq!(marked(&db, &tx).len(), 2);
    db.rollback_transaction(&tx).expect("the rollback");
    assert!(marked(&db, &tx).is_empty());
    assert_eq!(db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(), before);
    insert(&[b"a"], b"k");
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    db.commit_transaction(tx).unwrap().expect("the commit");
    assert_ne!(db.root_hash(None, &GROVE_V6).unwrap().unwrap(), before);
}

/// A boundary that says it was carried is of a finalize that rewrote its
/// host and did not come to take the record away. The finalize after it
/// carries nothing for it, costs nothing and removes it.
#[test]
fn a_boundary_that_says_it_was_carried_is_removed_and_not_carried_again() {
    use grovedb_path::SubtreePath;
    use grovedb_storage::FlatStore;

    use super::record::{mark_key, Boundary, BOUNDARY_KEY};
    // The handles of one engine have `meta` of their own, and those of
    // another have it from the trait.
    use crate::engine::Engine;
    #[allow(unused_imports)]
    use crate::engine::SubtreeHandle;

    let db = grove();
    let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
    let tx = db.start_transaction();
    let at = path(&[b"a", b"b"]);
    let host = db
        .get_raw((&[b"a" as &[u8]]).into(), b"b", Some(&tx), &GROVE_V6)
        .unwrap()
        .expect("the host");
    let mut left = super::left_of_host(&host).expect("a tree");
    // What a carry of this record would put into the host.
    left.root_hash = [7; 32];
    let boundary = Boundary {
        stop_depth: 2,
        given: false,
        stopped: true,
        carried: true,
        under: None,
        left: Some(left),
    };
    let engine = db.engine();
    let refs: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
    let subtree = engine
        .immediate_subtree(SubtreePath::from(refs.as_slice()), &tx)
        .unwrap();
    (subtree.meta().put(BOUNDARY_KEY, &boundary.encode(), None))
        .unwrap()
        .expect("the boundary");
    let root = engine.immediate_subtree(SubtreePath::empty(), &tx).unwrap();
    (root.meta().put(mark_key(&at), &[], None))
        .unwrap()
        .expect("the mark");
    assert_eq!(marked(&db, &tx), [at]);

    let finalize = db.finalize(&tx, &GROVE_V6);
    finalize.value.expect("the finalize");
    assert_eq!(finalize.cost, Default::default());
    assert!(marked(&db, &tx).is_empty());
    assert_eq!(db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(), before);
}

/// A write scope that is rolled back takes what its write left with it:
/// the boundary it put as stopped, and on an engine that keeps a mark of
/// its own for a host that is behind, that mark. The boundary that was
/// given before the scope stays, and a finalize removes it.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_scope_that_is_rolled_back_leaves_no_write_that_stopped() {
    use crate::engine::Engine;

    let db = grove();
    let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
    let tx = db.start_transaction();
    let at = path(&[b"a", b"b"]);
    db.give_boundary(&at, &tx, &GROVE_V6)
        .expect("a boundary is given before a scope is open");
    let engine = db.engine();
    let scope = engine.open_write_scope(&tx).expect("a scope");
    db.delete(
        &[b"a", b"b"],
        b"i",
        None,
        Some(crate::LigninEngine::scope_transaction(&scope)),
        &GROVE_V6,
    )
    .unwrap()
    .expect("the Merk is emptied through the scope");
    engine
        .rollback_write_scope(scope)
        .expect("the scope is rolled back");
    let given = super::boundary_at(engine, &at, &tx)
        .expect("the boundary is read")
        .expect("the boundary that was given stays");
    assert!(given.given && !given.stopped);
    assert_eq!(marked(&db, &tx), [at]);
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    assert_eq!(db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(), before);
    // The Merk that holds the host is written, which follows the host's
    // cell: it is not behind.
    db.delete(&[b"a"], b"i", None, Some(&tx), &GROVE_V6)
        .unwrap()
        .expect("an item beside the host is removed");
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    db.commit_transaction(tx).unwrap().expect("the commit");
}

/// A page after a local offset enters a tree at its root and counts its
/// way from there. While the host of the tree is behind, the root is the
/// one the tree's boundary names: the page of a tree that got more items
/// in the transaction is that of grove version 5.
#[test]
fn a_page_after_a_local_offset_is_read_from_the_root_a_write_that_stopped_left() {
    use grovedb_query::Query;

    use crate::{query_result_type::QueryResultType, PathQuery, SizedQuery};

    let page_of = |version: &'static grovedb_version::version::GroveVersion| {
        let db = make_empty_grovedb();
        let put = |path: &[&[u8]], key: &[u8], element: Element, tx| {
            db.insert(path, key, element, None, tx, version)
                .unwrap()
                .expect("the element is put");
        };
        put(EMPTY, b"p", Element::empty_provable_count_tree(), None);
        for key in [b"a", b"b", b"c"] {
            put(&[b"p"], key, Element::new_item(key.to_vec()), None);
        }
        let tx = db.start_transaction();
        for key in [b"d", b"e", b"f", b"g", b"h", b"i", b"j"] {
            put(&[b"p"], key, Element::new_item(key.to_vec()), Some(&tx));
        }
        let mut page = Query::new_range_full();
        page.offset = Some(2);
        page.limit = Some(20);
        let query = PathQuery::new(vec![b"p".to_vec()], SizedQuery::new(page, None, None));
        let (found, skipped) = db
            .query_raw(
                &query,
                true,
                true,
                true,
                QueryResultType::QueryKeyElementPairResultType,
                Some(&tx),
                version,
            )
            .unwrap()
            .expect("the page is read");
        let keys: Vec<u8> = (found.to_key_elements().into_iter())
            .flat_map(|(key, _)| key)
            .collect();
        (
            String::from_utf8(keys).expect("the keys are letters"),
            skipped,
        )
    };
    let carried = page_of(&GROVE_V5);
    assert_eq!(carried.0, "cdefghij");
    assert_eq!(page_of(&GROVE_V6), carried);
}

/// A page after a local offset refuses a row that is a tree with something
/// in it: the reader of the Merk does, by the bytes that are stored, and
/// GroveDB after it. While the element of the tree is behind, GroveDB
/// judges the row by the tree's boundary, so a tree that got its first
/// element in the transaction is refused, as it is on grove version 5. A
/// tree that lost its last element in the transaction is still refused by
/// the reader of the Merk, where grove version 5 returns the tree, and is
/// returned after a finalize.
#[test]
fn a_page_after_a_local_offset_judges_a_row_that_is_a_tree_by_what_the_tree_holds() {
    use grovedb_query::Query;

    use crate::{query_result_type::QueryResultType, PathQuery, SizedQuery};

    type Version = &'static grovedb_version::version::GroveVersion;
    let page_of = |version: Version, fills: bool, finalized: bool| {
        let db = make_empty_grovedb();
        let put = |path: &[&[u8]], key: &[u8], element: Element, tx| {
            db.insert(path, key, element, None, tx, version)
                .unwrap()
                .expect("the element is put");
        };
        put(EMPTY, b"p", Element::empty_provable_count_tree(), None);
        put(&[b"p"], b"a", Element::new_item(vec![1]), None);
        put(&[b"p"], b"b", Element::empty_tree(), None);
        if !fills {
            put(&[b"p", b"b"], b"i", Element::new_item(vec![2]), None);
        }
        let tx = db.start_transaction();
        match fills {
            true => put(&[b"p", b"b"], b"i", Element::new_item(vec![2]), Some(&tx)),
            false => (db
                .delete(&[b"p", b"b"], b"i", None, Some(&tx), version)
                .unwrap())
            .expect("the one element of the tree is removed"),
        }
        if finalized {
            db.finalize(&tx, version).unwrap().expect("the finalize");
        }
        let mut page = Query::new_range_full();
        page.offset = Some(1);
        page.limit = Some(5);
        let query = PathQuery::new(vec![b"p".to_vec()], SizedQuery::new(page, None, None));
        let rows = QueryResultType::QueryKeyElementPairResultType;
        let read = db.query_raw(&query, true, true, true, rows, Some(&tx), version);
        read.unwrap().map(|(found, _)| {
            let keys = found.to_key_elements().into_iter();
            keys.map(|(key, _)| key).collect::<Vec<_>>()
        })
    };
    let the_tree = [b"b".to_vec()];
    for version in [&GROVE_V5, &GROVE_V6] {
        for finalized in [false, true] {
            let filled = page_of(version, true, finalized);
            assert!(filled.is_err(), "{filled:?}");
        }
        let emptied = page_of(version, false, true).expect("a tree that holds nothing");
        assert_eq!(emptied, the_tree);
    }
    let emptied = page_of(&GROVE_V5, false, false).expect("a tree that holds nothing");
    assert_eq!(emptied, the_tree);
    let behind = page_of(&GROVE_V6, false, false);
    assert!(matches!(behind, Err(Error::MerkError(_))), "{behind:?}");
}

/// On an engine that keeps a mark of its own for a host that is behind: a
/// finalize whose batch is applied and that then fails where the engine
/// takes its mark off has rewritten the hosts and put their boundaries as
/// carried. Made again, it carries nothing for them and puts each record
/// again, through a handle that names the host, so that the engine takes
/// its mark off: the commit is then taken, and the grove is that of grove
/// version 5.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_finalize_that_is_made_again_has_the_engine_take_the_marks_off_that_it_kept() {
    let (carried, _) = roots_of(&|db, tx, version| {
        let item = Element::new_item(vec![9]);
        (db.insert(&[b"a", b"b"], b"k", item, None, Some(tx), version)
            .unwrap())
        .expect("a write under a host");
    });
    let db = grove();
    let tx = db.start_transaction();
    let item = Element::new_item(vec![9]);
    (db.insert(&[b"a", b"b"], b"k", item, None, Some(&tx), &GROVE_V6)
        .unwrap())
    .expect("a write that stops");
    let failed =
        crate::engine::lignin::failing_to_take_a_mark_off(|| db.finalize(&tx, &GROVE_V6).unwrap());
    failed.expect_err("the engine does not take its mark off");
    assert!(!db.is_finalized(Some(&tx)).expect("the marks are read"));
    db.finalize(&tx, &GROVE_V6)
        .unwrap()
        .expect("the finalize, made again");
    assert_eq!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
        carried
    );
    db.commit_transaction(tx)
        .unwrap()
        .expect("no mark of the engine stands");
}

/// After such a finalize a write to the subtree again stops under a host
/// that the finalize rewrote. What the Merk above has of the host is read
/// anew at that stop, and not kept from before the carry: the finalize
/// after the write holds the host to what it now is, carries, and the
/// grove is that of grove version 5 with both writes. So it is for a
/// subtree whose boundary was given.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_after_a_finalize_that_did_not_take_its_record_away_is_carried() {
    let (carried, _) = roots_of(&|db, tx, version| {
        for key in [b"k1", b"k2"] {
            let item = Element::new_item(vec![9]);
            (db.insert(&[b"a", b"b"], key, item, None, Some(tx), version)
                .unwrap())
            .expect("a write under a host");
        }
    });
    for given in [false, true] {
        let db = grove();
        let tx = db.start_transaction();
        let at = path(&[b"a", b"b"]);
        let give = || match given {
            true => db.give_boundary(&at, &tx, &GROVE_V6).expect("a boundary"),
            false => (),
        };
        let insert = |key: &[u8]| {
            let item = Element::new_item(vec![9]);
            (db.insert(&[b"a", b"b"], key, item, None, Some(&tx), &GROVE_V6)
                .unwrap())
            .expect("a write that stops");
        };
        let under = || {
            let boundary = super::boundary_at(db.engine(), &at, &tx)
                .expect("a read")
                .expect("the boundary");
            assert_eq!(boundary.given, given);
            boundary.under
        };
        give();
        let before = commitment_of(&db, &[b"a"], b"b", &tx);
        insert(b"k1");
        assert_eq!(under(), Some(before));
        let failed = crate::engine::lignin::failing_to_take_a_mark_off(|| {
            db.finalize(&tx, &GROVE_V6).unwrap()
        });
        failed.expect_err("the engine does not take its mark off");
        let rewritten = commitment_of(&db, &[b"a"], b"b", &tx);
        assert_ne!(rewritten, before);
        assert_eq!(under(), Some(before));
        give();
        insert(b"k2");
        assert_eq!(under(), Some(rewritten), "given: {given}");
        db.finalize(&tx, &GROVE_V6)
            .unwrap()
            .expect("the finalize after the second write");
        assert_eq!(
            db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
            carried
        );
        db.commit_transaction(tx)
            .unwrap()
            .expect("no mark of the engine stands");
    }
}

/// After such a finalize a Merk whose boundary was given, that no write
/// stopped at, and that the finalize carried a subtree into: its host was
/// rewritten with it, and its record, which holds what the Merk above had
/// of that host when the boundary was given, was not taken away. A write
/// of the Merk then reads the host anew, as where a write had stopped at
/// it, and the finalize after it is no conflict: the grove is that of
/// grove version 5 with both writes.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_of_a_given_merk_after_a_finalize_that_carried_into_it_and_kept_its_record_is_carried() {
    let write = |db: &TempGroveDb, tx: &crate::Transaction<'_>, path: &[&[u8]], version| {
        let item = Element::new_item(vec![9]);
        (db.insert(path, b"k", item, None, Some(tx), version)
            .unwrap())
        .expect("a write");
    };
    let (carried, _) = roots_of(&|db, tx, version| {
        write(db, tx, &[b"a", b"b"], version);
        write(db, tx, &[b"a"], version);
    });
    let db = grove();
    let tx = db.start_transaction();
    let above = path(&[b"a"]);
    let record = || {
        super::boundary_at(db.engine(), &above, &tx)
            .expect("a read")
            .expect("the boundary of the Merk that was given one")
    };
    db.give_boundary(&above, &tx, &GROVE_V6)
        .expect("a boundary");
    let before = commitment_of(&db, EMPTY, b"a", &tx);
    assert_eq!(record().under, Some(before));
    write(&db, &tx, &[b"a", b"b"], &GROVE_V6);
    assert!(!record().stopped, "no write stopped at the Merk above");
    let failed =
        crate::engine::lignin::failing_to_take_a_mark_off(|| db.finalize(&tx, &GROVE_V6).unwrap());
    failed.expect_err("the engine does not take its mark off");
    let rewritten = commitment_of(&db, EMPTY, b"a", &tx);
    assert_ne!(rewritten, before, "the finalize rewrote the host");
    let kept = record();
    assert!(kept.given && !kept.stopped && kept.carried, "{kept:?}");
    write(&db, &tx, &[b"a"], &GROVE_V6);
    assert_eq!(record().under, Some(rewritten));
    (db.finalize(&tx, &GROVE_V6).unwrap()).expect("the finalize after the second write");
    assert_eq!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
        carried
    );
    (db.commit_transaction(tx).unwrap()).expect("no mark of the engine stands");
}

/// On such an engine: a group that stops below two hosts has both marked
/// before it is applied. Where the engine fails after it marked them, the
/// group is not applied and the marks are taken back: the transaction has
/// no write that stopped, and its commit is taken.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_group_that_is_not_applied_leaves_no_mark_of_the_engine() {
    use crate::batch::QualifiedGroveDbOp;

    for after in [0, 1] {
        let db = grove();
        let before = db.root_hash(None, &GROVE_V6).unwrap().unwrap();
        let tx = db.start_transaction();
        let put = |path: &[&[u8]]| {
            let path = path.iter().map(|segment| segment.to_vec()).collect();
            QualifiedGroveDbOp::insert_or_replace_op(
                path,
                b"k".to_vec(),
                Element::new_item(vec![9]),
            )
        };
        let ops = vec![put(&[b"a", b"b"]), put(&[b"c"])];
        let refused = crate::engine::lignin::failing_to_mark_after(after, || {
            db.apply_batch(ops, None, Some(&tx), &GROVE_V6).unwrap()
        });
        refused.expect_err("the engine fails where it marks the hosts");
        assert!(marked(&db, &tx).is_empty());
        assert!(db.is_finalized(Some(&tx)).expect("the marks are read"));
        (db.commit_transaction(tx).unwrap()).expect("no mark of the engine stands");
        assert_eq!(db.root_hash(None, &GROVE_V6).unwrap().unwrap(), before);
    }
}

/// On such an engine: a boundary that says it was carried is of a host
/// whose mark was taken off. A write that stops at the subtree after it
/// leaves the host behind again, and the engine marks it again. Here each
/// of three trees has such a record, the writes empty the trees, and the
/// Merk that holds their hosts is then rewritten by removals beside them,
/// which follows no pointer to a root that is gone.
#[cfg(grovedb_test_engine = "lignin")]
#[test]
fn a_write_after_a_record_that_says_it_was_carried_has_its_host_marked_again() {
    use grovedb_path::SubtreePath;
    use grovedb_storage::FlatStore;

    use super::record::{mark_key, Boundary, BOUNDARY_KEY};
    use crate::engine::Engine;

    let carried = hosts_beside_items();
    let carried_tx = carried.start_transaction();
    empty_the_hosts_and_remove_beside_them(&carried, &carried_tx, &GROVE_V5);
    let carried = carried
        .root_hash(Some(&carried_tx), &GROVE_V5)
        .unwrap()
        .unwrap();

    let db = hosts_beside_items();
    let tx = db.start_transaction();
    let engine = db.engine();
    let root = engine.immediate_subtree(SubtreePath::empty(), &tx).unwrap();
    for leaf in [b"l1", b"l2", b"l3"] {
        let at = path(&[b"hh", leaf]);
        let host = db
            .get_raw((&[b"hh" as &[u8]]).into(), leaf, Some(&tx), &GROVE_V6)
            .unwrap()
            .expect("the host");
        let boundary = Boundary {
            stop_depth: 2,
            given: false,
            stopped: true,
            carried: true,
            under: None,
            left: Some(super::left_of_host(&host).expect("a tree")),
        };
        let refs: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
        let subtree = engine
            .immediate_subtree(SubtreePath::from(refs.as_slice()), &tx)
            .unwrap();
        (subtree.meta().put(BOUNDARY_KEY, &boundary.encode(), None))
            .unwrap()
            .expect("the boundary");
        (root.meta().put(mark_key(&at), &[], None))
            .unwrap()
            .expect("the mark");
    }
    empty_the_hosts_and_remove_beside_them(&db, &tx, &GROVE_V6);
    db.finalize(&tx, &GROVE_V6).unwrap().expect("the finalize");
    assert_eq!(
        db.root_hash(Some(&tx), &GROVE_V6).unwrap().unwrap(),
        carried
    );
    db.commit_transaction(tx).unwrap().expect("the commit");
}
