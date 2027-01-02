//! A load inside an undo scope (`engine.md`, "Undo scopes"): it is a
//! write of the transaction, in steps, and leaves with the scope it was
//! made in. The subtree is empty again as the transaction reads it, which
//! a second load of the same dump holds: a load is refused over a subtree
//! that holds a record.

use super::*;

fn a_load_leaves_with_its_scope<E: Hatched>() {
    let v = version();
    let dump = small_dump::<E>(&[b"a", b"b", b"c"]);
    let target = Grove::<E>::new();
    (target.db)
        .insert(ROOT, COUNTED, Element::empty_count_tree(), None, None, v)
        .unwrap()
        .expect("a count tree");
    let engine = target.db.engine();
    let tx = target.db.start_transaction();
    let kept = Element::new_item(b"from before the scope".to_vec());
    (target.db)
        .insert(ROOT, b"before", kept.clone(), None, Some(&tx), v)
        .unwrap()
        .expect("a write before the scope");
    let root = |through| {
        let root = target.db.root_hash(through, v).unwrap();
        root.expect("a root hash")
    };
    let records = |tx| {
        (
            records_of(&target.db, Some(tx)),
            records_of(&target.db, None),
        )
    };
    let before = root(Some(&tx));

    let load = || {
        let loaded = (target.db)
            .load_subtree(ROOT, COUNTED, &dump[..], Some(&tx), v)
            .expect("a load");
        (target.db)
            .replace_subtree_root(ROOT, COUNTED, loaded.element, loaded.root, Some(&tx), v)
            .unwrap()
            .expect("the element");
    };
    engine.begin_undo_scope(&tx).expect("a scope is opened");
    load();
    assert_eq!(records(&tx), (3, 0), "{}", E::NAME);
    let loaded = root(Some(&tx));
    assert_ne!(loaded, before);
    engine.rollback_undo_scope(&tx).expect("a scope is open");
    assert_eq!(records(&tx), (0, 0), "{}", E::NAME);
    assert_eq!(root(Some(&tx)), before, "{}", E::NAME);
    assert_eq!(
        (engine.undo_scope_depth(&tx), engine.is_poisoned(&tx)),
        (0, false)
    );

    // The subtree holds nothing again, so the load is taken again: in a
    // scope that is finished, inside one that is rolled back, and then
    // in one that stays.
    engine.begin_undo_scope(&tx).expect("a scope is opened");
    engine.begin_undo_scope(&tx).expect("a scope is opened");
    load();
    engine.finish_undo_scope(&tx).expect("a scope is open");
    assert_eq!(root(Some(&tx)), loaded, "{}", E::NAME);
    engine.rollback_undo_scope(&tx).expect("a scope is open");
    assert_eq!(records(&tx), (0, 0), "{}", E::NAME);
    assert_eq!(root(Some(&tx)), before, "{}", E::NAME);
    engine.begin_undo_scope(&tx).expect("a scope is opened");
    load();
    engine.finish_undo_scope(&tx).expect("a scope is open");
    assert_eq!(root(Some(&tx)), loaded, "{}", E::NAME);

    let through = root(Some(&tx));
    target.db.commit_transaction(tx).unwrap().expect("a commit");
    assert_eq!(records_of(&target.db, None), 3, "{}", E::NAME);
    let committed = target.db.root_hash(None, v).unwrap();
    assert_eq!(committed.expect("a root hash"), through, "{}", E::NAME);
    assert_eq!(through, loaded, "{}", E::NAME);
    let read = target.db.get(ROOT, b"before", None, v).unwrap();
    assert_eq!(read.expect("the write before the scope"), kept);
    let issues = target.db.verify_grovedb(None, true, false, v);
    assert!(issues.expect("a verification").is_empty());
    target.close();
}

#[test]
fn a_load_leaves_with_the_undo_scope_it_was_made_in_on_lignindb() {
    a_load_leaves_with_its_scope::<crate::engine::lignin::LigninEngine>();
}

#[cfg(feature = "rocksdb_storage")]
#[test]
fn a_load_leaves_with_the_undo_scope_it_was_made_in_on_rocksdb() {
    a_load_leaves_with_its_scope::<crate::RocksDbEngine>();
}
