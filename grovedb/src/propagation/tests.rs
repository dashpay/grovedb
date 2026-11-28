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
