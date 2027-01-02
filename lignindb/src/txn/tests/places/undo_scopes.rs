//! The table of places across an undo scope that is rolled back
//! (`crate::savepoint`, "Undo scopes"). A caller of GroveDB rewinds a
//! transaction several times a block and reads the same nodes by their
//! keys before, inside and after each rewind, so the table is asked
//! again and again for keys whose nodes a scope took away or put there.
//! In this build every answer the table gives is held to the search by
//! the key, and every read here is compared with the model.

use super::*;

fn aux() -> Unit {
    model::unit(Column::Aux, 9)
}

/// A transaction takes the places of the commit before it, reads, opens a
/// scope, takes the node of a key it read away, puts a node under a key
/// that had none and one beside them, reads all three, and rolls the
/// scope back. The nodes are then read as before the scope, by key and
/// by cursor, with nothing answered from what the scope showed. It
/// writes the node again outside a scope, commits, and the transaction
/// after it takes its places in turn.
#[test]
fn what_a_rolled_back_scope_showed_answers_no_read_after_it() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(97);
    fill(&mut world, &mut rng, 1, 60);
    fill(&mut world, &mut rng, 2, 60);
    let tx = world.begin();
    let there = below_the_root(&world, &tx, 1, b"");
    let none = below_no_node(&world, &tx, 1);
    world.write(&tx, vec![put(aux(), b"k", b"v")]);
    assert_eq!(read_checked(&world, &tx, 1, &there), (1, false));
    assert_eq!(read_checked(&world, &tx, 1, &none), (1, false));
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));

    let tx = world.begin();
    held::compared();
    assert_eq!(read_checked(&world, &tx, 1, &there), (0, true));
    assert_eq!(read_checked(&world, &tx, 1, &none), (0, false));
    let compared = held::compared();
    assert_eq!((compared.kept, compared.absent), (1, 1));

    for round in 0..4 {
        tx.txn.begin_undo_scope().expect("a scope is opened");
        let writes = tx.model.borrow().writes.len();
        let beside = key(700 + round);
        world.edit(&tx, 1, |items| {
            items.remove(&there);
            items.insert(none.clone(), b"inside the scope".to_vec());
            items.insert(beside.clone(), b"beside them".to_vec());
        });
        // Inside the scope: by key, twice, so that the second read can
        // be answered from what the first kept.
        for _ in 0..2 {
            read_checked(&world, &tx, 1, &there);
            read_checked(&world, &tx, 1, &none);
            read_checked(&world, &tx, 1, &beside);
        }
        assert!(read(&tx, 1, &there).is_none());
        assert!(read(&tx, 1, &none).is_some());
        world.check(&tx);

        tx.txn.rollback_undo_scope().expect("a scope is open");
        tx.model.borrow_mut().writes.truncate(writes);
        // After it: the node is back and the two keys have none. The
        // lease of the frames ended with the rollback, so no place from
        // inside the scope is followed: the two keys that only the scope
        // gave a node are searched for.
        read_checked(&world, &tx, 1, &there);
        assert!(!read_checked(&world, &tx, 1, &none).1);
        assert!(!read_checked(&world, &tx, 1, &beside).1);
        for _ in 0..2 {
            read_checked(&world, &tx, 1, &there);
            read_checked(&world, &tx, 1, &none);
            read_checked(&world, &tx, 1, &beside);
        }
        assert!(read(&tx, 1, &there).is_some());
        assert!(read(&tx, 1, &none).is_none());
        assert!(read(&tx, 1, &beside).is_none());
        world.check(&tx);

        // A write of the same node that stays.
        let kept = there.clone();
        world.edit(&tx, 1, move |items| {
            items.get_mut(&kept).expect("the node").push(round as u8);
        });
        read_checked(&world, &tx, 1, &there);
        read_checked(&world, &tx, 1, &none);
    }
    world.check(&tx);
    let compared = held::compared();
    assert!(
        compared.kept > 0 && compared.absent > 0,
        "the table answered, and was held to the search: {compared:?}"
    );
    assert!(matches!(world.commit(tx, &[]), Outcome::Committed(_)));
    world.check_committed();

    // The places that this commit handed over are of the tree as the
    // scopes left it: the node is there with its four writes, and the
    // key beside it has none.
    let tx = world.begin();
    held::compared();
    read_checked(&world, &tx, 1, &there);
    read_checked(&world, &tx, 1, &none);
    let value = read(&tx, 1, &there).expect("the node").0;
    assert_eq!(value[value.len() - 4..], [0, 1, 2, 3]);
    assert!(read(&tx, 1, &none).is_none());
    world.check(&tx);
    assert_eq!(world.commit(tx, &[]), Outcome::Empty);
    assert_eq!(db.private_ids(), 0);
}
