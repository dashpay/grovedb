//! Undo scopes (`crate::savepoint`, "Undo scopes"): the rules of the undo
//! scopes of the RocksDB engine on the marks of this one. Each test of
//! those rules in `storage/src/rocksdb_storage/storage/undo/tests.rs` that
//! is not of RocksDB's own journal has its counterpart here, on the grove
//! of the savepoint tests, and a scope is held to the savepoint it is
//! built as: the same writes behind a savepoint and behind a scope leave
//! the same transaction.

use super::*;

/// The undo scopes a test opened on one transaction, as the model has
/// them: the number of the transaction's writes at each.
#[derive(Default)]
struct Open(Vec<usize>);

impl Open {
    fn begin(&mut self, tx: &Tx<'_>) {
        tx.txn.begin_undo_scope().expect("a scope is opened");
        self.0.push(tx.model.borrow().writes.len());
        assert_eq!(tx.txn.undo_scope_depth(), self.0.len());
    }

    fn finish(&mut self, tx: &Tx<'_>) {
        tx.txn.finish_undo_scope().expect("a scope is open");
        self.0.pop().expect("the model has the scope");
        assert_eq!(tx.txn.undo_scope_depth(), self.0.len());
    }

    /// Rolls the innermost scope of `tx` back, and checks that it reads
    /// nothing in the units that only the rolled-back writes named.
    /// Returns how many those were.
    fn roll_back<'s>(&mut self, world: &World<'s>, tx: &Tx<'s>) -> usize {
        let before = world.units(tx);
        tx.txn.rollback_undo_scope().expect("a scope is open");
        let writes = self.0.pop().expect("the model has the scope");
        tx.model.borrow_mut().writes.truncate(writes);
        assert_eq!(tx.txn.undo_scope_depth(), self.0.len());
        let now = world.units(tx);
        let gone = before.difference(&now);
        gone.map(|unit| assert_empty(tx, *unit)).count()
    }
}

/// What a test compares of a transaction: the root hash of the grove,
/// proved against every node, and how many writes it holds.
fn state(world: &World<'_>, tx: &Tx<'_>) -> (Hash, usize) {
    (grove_hash(world, tx), tx.txn.stats().writes)
}

/// A scope takes back what a savepoint takes back. Between the open and the
/// rollback the transaction changes values in their cells and out of line,
/// gives Merks other roots, empties one, drops a subtree with the Merk
/// below it and the flat records beside that, enters a new one, clears a
/// third and writes flat records. The rollback gives the exact root hash
/// of the open back, the commit publishes it, and no page id stays taken.
#[test]
fn rolling_back_an_undo_scope_restores_the_exact_root_hash_it_had() {
    let (db, versions) = Db::new(256);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(511);
    planted(&mut world, &mut rng);
    let (tx, mut open) = (world.begin(), Open::default());
    round(&world, &tx, &mut rng, 0);
    world.check(&tx);
    let opened = state(&world, &tx);

    open.begin(&tx);
    for level in 1..4 {
        round(&world, &tx, &mut rng, level);
    }
    drop_outer(&world, &tx);
    enter(&world, &tx, NEW, |items| {
        items.insert(key(1), b"entered inside the scope".to_vec());
    });
    clear(&world, &tx, 3);
    world.write(
        &tx,
        vec![
            put(aux(), b"scoped", b"an aux record"),
            delete(meta(), &key(2)),
        ],
    );
    world.check(&tx);
    assert_ne!(state(&world, &tx), opened);

    let gone = open.roll_back(&world, &tx);
    assert!(gone > 0, "the tree that was entered inside the scope");
    assert_eq!(state(&world, &tx), opened);
    assert_not_entered(&world, &tx, tree(NEW));
    assert_eq!(get(&tx, aux(), b"scoped"), None);
    world.check(&tx);

    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    assert_eq!(grove_hash(&world, &world.begin()), opened.0);
    assert_eq!(db.private_ids(), 0);
}

/// Scopes nest, and a close acts on the innermost one
/// (`nested_success_and_failure_preserve_outer_before_images`): a scope
/// that is finished leaves its writes to the scope around it, whose
/// rollback takes them out with its own, and a scope that is rolled back
/// leaves the writes of the scopes around it.
#[test]
fn nested_undo_scopes_work() {
    let (db, versions) = Db::new(256);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(512);
    planted(&mut world, &mut rng);
    let (tx, mut open) = (world.begin(), Open::default());

    // Five scopes, each inside the one before.
    let mut saved = Vec::new();
    for level in 0..5 {
        saved.push(state(&world, &tx));
        open.begin(&tx);
        round(&world, &tx, &mut rng, level);
        assert_ne!(grove_hash(&world, &tx), saved[level].0);
    }
    assert_eq!(tx.txn.undo_scope_depth(), 5);
    world.check(&tx);

    // The two innermost are rolled back, one after the other.
    for level in [4, 3] {
        open.roll_back(&world, &tx);
        assert_eq!(state(&world, &tx), saved[level], "the open of {level}");
        world.check(&tx);
    }

    // New scopes inside the third: one is finished, and its writes are
    // the third's from then on.
    let third = saved[2];
    open.begin(&tx);
    round(&world, &tx, &mut rng, 5);
    let before_child = state(&world, &tx);
    open.begin(&tx);
    round(&world, &tx, &mut rng, 6);
    let with_child = state(&world, &tx);
    open.finish(&tx);
    assert_eq!(state(&world, &tx), with_child, "a finish undoes nothing");
    assert_ne!(with_child, before_child);
    world.check(&tx);
    // The rollback of the scope around it takes out both rounds.
    open.roll_back(&world, &tx);
    assert_eq!(tx.txn.undo_scope_depth(), 3);
    world.check(&tx);

    // A scope with no write: its rollback takes nothing out, and the
    // frames are not made again for it.
    let now = (state(&world, &tx), tx.txn.stats().rebuilds);
    open.begin(&tx);
    assert_eq!(open.roll_back(&world, &tx), 0);
    assert_eq!((state(&world, &tx), tx.txn.stats().rebuilds), now);

    // The third is rolled back, and the second finished: what the second
    // wrote is the first's, and goes with it.
    open.roll_back(&world, &tx);
    assert_eq!(state(&world, &tx), third);
    open.finish(&tx);
    assert_ne!(state(&world, &tx), saved[0]);
    open.roll_back(&world, &tx);
    assert_eq!(state(&world, &tx), saved[0]);
    assert_eq!(
        (tx.txn.undo_scope_depth(), tx.txn.stats().writes),
        (0, saved[0].1)
    );
    world.check(&tx);

    // Platform's use: a scope around each item of a batch, rolled back
    // where the item fails and finished where it goes through.
    let mut kept = saved[0].0;
    for item in 0..12 {
        open.begin(&tx);
        round(&world, &tx, &mut rng, 7 + item);
        match item % 3 {
            0 => {
                open.roll_back(&world, &tx);
                assert_eq!(grove_hash(&world, &tx), kept);
            }
            _ => {
                open.finish(&tx);
                kept = grove_hash(&world, &tx);
            }
        }
    }
    assert_eq!(tx.txn.undo_scope_depth(), 0);
    world.check(&tx);
    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    assert_eq!(grove_hash(&world, &world.begin()), kept);
    assert_eq!(db.private_ids(), 0);
}

/// `mixed_traces_match_native_savepoints`: the same seeded writes go into
/// two stores, behind savepoints in one and behind undo scopes in the
/// other. A scope that is finished is a savepoint that is popped, which
/// this engine has, so every scope has its twin. The two transactions hold
/// the same root hash and the same number of writes after every step, and
/// commit the same grove.
#[test]
fn undo_scopes_leave_what_savepoints_leave_on_seeded_traces() {
    for seed in [7, 23, 0xcafe, 0xdead_beef] {
        let stores = [Db::new(256), Db::new(256)];
        let mut worlds = stores.each_ref().map(|(db, versions)| {
            let mut world = World::new(db, versions);
            planted(&mut world, &mut Rng::new(513));
            world
        });
        let txs = worlds.each_ref().map(World::begin);
        let (mut set, mut open) = (Set::default(), Open::default());
        let mut rngs = [Rng::new(seed), Rng::new(seed)];
        let mut steps = Rng::new(seed ^ 0x5c0e);
        let mut level = 0;
        for step in 0..60 {
            match steps.below(8) {
                0 | 1 if open.0.len() < 6 => {
                    set.set(&txs[0]);
                    open.begin(&txs[1]);
                }
                2 if !open.0.is_empty() => {
                    set.pop(&txs[0]);
                    open.finish(&txs[1]);
                }
                3 if !open.0.is_empty() => {
                    let gone = set.roll_back(&worlds[0], &txs[0]);
                    assert_eq!(open.roll_back(&worlds[1], &txs[1]), gone);
                }
                _ => {
                    for at in 0..2 {
                        round(&worlds[at], &txs[at], &mut rngs[at], level);
                    }
                    level += 1;
                }
            }
            assert_eq!(
                state(&worlds[0], &txs[0]),
                state(&worlds[1], &txs[1]),
                "seed {seed}, step {step}"
            );
            assert_eq!(set.0, open.0, "seed {seed}, step {step}");
        }
        while !open.0.is_empty() {
            match steps.below(2) {
                0 => {
                    set.pop(&txs[0]);
                    open.finish(&txs[1]);
                }
                _ => {
                    set.roll_back(&worlds[0], &txs[0]);
                    open.roll_back(&worlds[1], &txs[1]);
                }
            }
        }
        worlds[1].check(&txs[1]);
        let last = state(&worlds[0], &txs[0]);
        assert_eq!(state(&worlds[1], &txs[1]), last, "seed {seed}");
        // A trace whose every write was rolled back commits nothing, on
        // both.
        let [by_savepoints, by_scopes] = txs;
        let ended = worlds[0].commit(by_savepoints, &[]);
        assert!(
            matches!(ended, Outcome::Committed(_) | Outcome::Empty),
            "seed {seed}: {ended:?}"
        );
        let by_scopes = worlds[1].commit(by_scopes, &[]);
        assert_eq!(committed(by_scopes), committed(ended), "seed {seed}");
        for (world, (db, _)) in worlds.iter_mut().zip(&stores) {
            world.check_committed();
            assert_eq!(grove_hash(world, &world.begin()), last.0, "seed {seed}");
            assert_eq!(db.private_ids(), 0);
        }
    }
}

/// A savepoint that was set before a scope is rolled back to once the
/// scope is closed, and not before
/// (`nested_success_and_failure_preserve_outer_before_images`).
#[test]
fn a_savepoint_from_before_a_scope_is_rolled_back_to_once_the_scope_is_closed() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(514);
    planted(&mut world, &mut rng);
    let (tx, mut set, mut open) = (world.begin(), Set::default(), Open::default());
    let began = state(&world, &tx);
    set.set(&tx);
    world.write(&tx, vec![put(aux(), b"k", b"prefix")]);
    let prefix = state(&world, &tx);
    open.begin(&tx);
    world.write(&tx, vec![put(aux(), b"k", b"outer")]);

    // With the scope open, the savepoint is not rolled back to and not
    // popped, and it stays on its stack.
    let before = (tx.txn.stats(), tx.txn.savepoints());
    let refused = Err(SavepointError::UndoScopeOpen);
    assert_eq!(tx.txn.rollback_to_savepoint(), refused);
    assert_eq!(tx.txn.pop_savepoint(), refused);
    assert_eq!((tx.txn.stats(), tx.txn.savepoints()), before);
    assert!(!tx.txn.is_poisoned());

    for keep in [false, true] {
        open.begin(&tx);
        world.write(
            &tx,
            vec![delete(aux(), b"k"), put(aux(), b"child", b"created")],
        );
        match keep {
            true => open.finish(&tx),
            false => {
                open.roll_back(&world, &tx);
                assert_eq!(get(&tx, aux(), b"k"), Some(b"outer".to_vec()));
                assert_eq!(get(&tx, aux(), b"child"), None);
            }
        }
    }
    assert_eq!(get(&tx, aux(), b"k"), None);
    assert_eq!(get(&tx, aux(), b"child"), Some(b"created".to_vec()));
    open.roll_back(&world, &tx);
    assert_eq!(get(&tx, aux(), b"k"), Some(b"prefix".to_vec()));
    assert_eq!(get(&tx, aux(), b"child"), None);
    assert_eq!(state(&world, &tx), prefix);

    // Every scope is closed: the savepoint from before them is a place of
    // the write set still.
    set.roll_back(&world, &tx);
    assert_eq!(state(&world, &tx), began);
    assert_eq!(tx.txn.stats().writes, 0);

    open.begin(&tx);
    world.write(&tx, vec![put(aux(), b"ok", b"kept")]);
    open.finish(&tx);
    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    assert_eq!(get(&world.begin(), aux(), b"ok"), Some(b"kept".to_vec()));
}

/// `unresolved_scopes_cannot_leak_through_commit_or_reuse`: a close with no
/// scope is refused and does not poison; a scope that is left open is
/// refused by the commit, with the transaction as it was; a savepoint that
/// is asked for inside a scope poisons, and a poisoned transaction is read
/// and no more; a rollback of the transaction clears all of it.
#[test]
fn a_scope_left_open_and_a_poisoned_transaction_are_not_committed() {
    let (db, versions) = Db::new(96);
    let world = World::new(&db, &versions);
    let committed_keys = || world.keys(&world.begin(), aux());
    for mode in 0..4 {
        let tx = world.begin();
        assert!(!tx.txn.is_poisoned());
        let none = Err(SavepointError::NoUndoScope);
        assert_eq!(tx.txn.rollback_undo_scope(), none);
        assert_eq!(tx.txn.finish_undo_scope(), none);
        assert!(!tx.txn.is_poisoned());
        tx.txn.begin_undo_scope().expect("a scope is opened");
        world.write(&tx, vec![put(aux(), b"refused", b"value")]);
        assert_eq!(
            tx.txn.rollback_to_savepoint(),
            Err(SavepointError::UndoScopeOpen)
        );
        assert!(!tx.txn.is_poisoned());
        let held = tx.txn.stats();
        match mode {
            // Dropped with its scope open: a rollback.
            0 => {}
            // The commit refuses the open scope, and the transaction is as
            // it was: its writes, its scope and its depth.
            1 => {
                let error = db.commit(&versions, &tx.txn).expect_err("a scope is open");
                assert!(
                    matches!(error, TxnError::Undo(SavepointError::UndoScopeOpen)),
                    "{error}"
                );
                assert_eq!((tx.txn.stats(), tx.txn.undo_scope_depth()), (held, 1));
                assert_eq!(get(&tx, aux(), b"refused"), Some(b"value".to_vec()));
            }
            // A savepoint inside the scope: poison.
            2 => {
                let poisoned = Err(SavepointError::Poisoned);
                assert_eq!(tx.txn.set_savepoint(), poisoned);
                assert!(tx.txn.is_poisoned());
                assert_eq!(tx.txn.savepoints(), 0, "none was set");
                assert_eq!(tx.txn.set_savepoint(), poisoned);
                assert_eq!(tx.txn.rollback_to_savepoint(), poisoned);
                assert_eq!(tx.txn.pop_savepoint(), poisoned);
                assert_eq!(tx.txn.begin_undo_scope(), poisoned);
                assert_eq!(tx.txn.rollback_undo_scope(), poisoned);
                assert_eq!(tx.txn.finish_undo_scope(), poisoned);
                assert_eq!(tx.txn.undo_scope_depth(), 1);
                // No write: none opens a scope to go through.
                let batch = records(vec![put(aux(), b"x", b"v")]);
                let error = world.apply(&tx, &batch).expect_err("it is poisoned");
                assert!(
                    matches!(error, TxnError::Undo(SavepointError::Poisoned)),
                    "{error}"
                );
                let error = tx.txn.scope().expect_err("it is poisoned");
                assert_eq!(
                    error.to_string(),
                    "transaction poisoned, roll back the entire transaction or discard it"
                );
                assert!(std::error::Error::source(&error).is_some());
                // It is read as it was.
                assert_eq!(get(&tx, aux(), b"refused"), Some(b"value".to_vec()));
                assert_eq!(tx.txn.stats(), held);
                let error = db.commit(&versions, &tx.txn).expect_err("it is poisoned");
                assert!(
                    matches!(error, TxnError::Undo(SavepointError::Poisoned)),
                    "{error}"
                );
                assert!(tx.txn.is_poisoned());
                assert_eq!(tx.txn.stats(), held);
            }
            // A rollback of the transaction closes every scope, and the
            // transaction commits what it writes afterwards.
            _ => {
                tx.txn.begin_undo_scope().expect("a second scope");
                assert_eq!(tx.txn.set_savepoint(), Err(SavepointError::Poisoned));
                tx.txn.rollback().expect("no write scope is open");
                tx.forget();
                assert!(!tx.txn.is_poisoned());
                assert_eq!(tx.txn.undo_scope_depth(), 0);
                assert_eq!(tx.txn.finish_undo_scope(), Err(SavepointError::NoUndoScope));
                tx.txn.set_savepoint().expect("it is poisoned no more");
                world.write(&tx, vec![put(aux(), b"x", b"v")]);
                tx.txn.rollback_to_savepoint().expect("a savepoint is set");
                tx.forget();
                let outcome = db.commit(&versions, &tx.txn).expect("a commit");
                assert_eq!(outcome, Outcome::Empty);
            }
        }
        drop(tx);
        assert!(committed_keys().is_empty(), "mode {mode}");
        assert_eq!(db.private_ids(), 0, "mode {mode}");
    }
}

/// A commit of nothing is a commit: with a scope open, or poisoned, the
/// transaction that holds no write is refused as one that holds some.
#[test]
fn a_commit_of_nothing_is_refused_with_a_scope_open() {
    let (db, versions) = Db::new(48);
    let world = World::new(&db, &versions);
    let tx = world.begin();
    tx.txn.begin_undo_scope().expect("a scope is opened");
    let error = db.commit(&versions, &tx.txn).expect_err("a scope is open");
    assert!(
        matches!(error, TxnError::Undo(SavepointError::UndoScopeOpen)),
        "{error}"
    );
    assert_eq!(error.to_string(), "undo scope still open");
    assert_eq!(tx.txn.undo_scope_depth(), 1);
    assert_eq!(tx.txn.set_savepoint(), Err(SavepointError::Poisoned));
    let error = db.commit(&versions, &tx.txn).expect_err("it is poisoned");
    assert!(
        matches!(error, TxnError::Undo(SavepointError::Poisoned)),
        "{error}"
    );
    tx.txn.rollback().expect("no write scope is open");
    let outcome = db.commit(&versions, &tx.txn).expect("a commit");
    assert_eq!(outcome, Outcome::Empty);
}

/// `depth_reveals_missing_and_extra_closes`.
#[test]
fn the_depth_shows_a_missing_and_an_extra_close() {
    let (db, versions) = Db::new(48);
    let world = World::new(&db, &versions);
    let tx = world.begin();
    assert_eq!(tx.txn.undo_scope_depth(), 0);
    tx.txn.begin_undo_scope().expect("a scope is opened");
    world.write(&tx, vec![put(aux(), b"outer", b"value")]);
    let entry = tx.txn.undo_scope_depth();
    assert_eq!(entry, 1);

    // A missing close. Balanced scopes inside neither hide nor repair it.
    tx.txn.begin_undo_scope().expect("a scope is opened");
    tx.txn.begin_undo_scope().expect("a scope is opened");
    tx.txn.finish_undo_scope().expect("a scope is open");
    assert!(!tx.txn.is_poisoned());
    assert_eq!(tx.txn.undo_scope_depth(), entry + 1);
    tx.txn.rollback_undo_scope().expect("a scope is open");
    assert_eq!(tx.txn.undo_scope_depth(), entry);

    // An extra close succeeds on the scope around. Only the depth shows it.
    tx.txn.rollback_undo_scope().expect("a scope is open");
    tx.forget();
    assert!(!tx.txn.is_poisoned());
    assert_eq!(tx.txn.undo_scope_depth(), entry - 1);
    assert_eq!(get(&tx, aux(), b"outer"), None);

    // A refused close does not count, and a rollback of the transaction
    // closes every scope.
    assert_eq!(tx.txn.finish_undo_scope(), Err(SavepointError::NoUndoScope));
    assert_eq!(tx.txn.undo_scope_depth(), 0);
    tx.txn.begin_undo_scope().expect("a scope is opened");
    tx.txn.begin_undo_scope().expect("a scope is opened");
    tx.txn.rollback().expect("no write scope is open");
    assert_eq!(tx.txn.undo_scope_depth(), 0);
    let outcome = db.commit(&versions, &tx.txn).expect("a commit");
    assert_eq!(outcome, Outcome::Empty);
}

/// A rule of this engine alone: an undo scope is opened and closed only
/// while no write scope is open, as a savepoint is set and taken (SC8).
/// The refusal changes nothing and poisons nothing. A write scope that is
/// opened and ended inside an undo scope is inside it: what it merged
/// goes with the rollback of the undo scope.
#[test]
fn an_undo_scope_is_opened_and_closed_only_while_no_write_scope_is_open() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(515);
    planted(&mut world, &mut rng);
    let (tx, mut open) = (world.begin(), Open::default());
    open.begin(&tx);
    world.write(&tx, vec![put(aux(), b"k", b"in the undo scope")]);
    let opened = state(&world, &tx);

    let scope = tx.txn.scope().expect("it is not poisoned");
    let before = (tx.txn.stats(), tx.txn.undo_scope_depth());
    let refused = Err(SavepointError::ScopesOpen);
    assert_eq!(tx.txn.begin_undo_scope(), refused);
    assert_eq!(tx.txn.finish_undo_scope(), refused);
    assert_eq!(tx.txn.rollback_undo_scope(), refused);
    // A savepoint is refused for the write scope first, and so poisons
    // nothing.
    assert_eq!(tx.txn.set_savepoint(), refused);
    assert!(!tx.txn.is_poisoned());
    assert_eq!((tx.txn.stats(), tx.txn.undo_scope_depth()), before);
    let batch = records(vec![put(aux(), b"scoped", b"rolled back")]);
    batch
        .with(|batch| scope.apply(batch))
        .expect("the scope writes");
    scope.rollback();
    assert_eq!(state(&world, &tx), opened);

    // A write scope that merges inside the undo scope.
    world.write(&tx, vec![put(aux(), b"scoped", b"merged")]);
    open.begin(&tx);
    change(&world, &tx, 2, |items| {
        items.insert(key(950), b"inside both".to_vec());
    });
    open.finish(&tx);
    assert_eq!(get(&tx, aux(), b"scoped"), Some(b"merged".to_vec()));
    open.roll_back(&world, &tx);
    assert_eq!(get(&tx, aux(), b"scoped"), None);
    assert_eq!(get(&tx, aux(), b"k"), None);
    world.check(&tx);
    assert_eq!(world.commit(tx, &[]), Outcome::Empty);
    world.check_committed();
}

/// Case B6 of 16.4 with a scope for the savepoint: the writes that a
/// commit outside the transaction met leave the overlap set with the
/// scope that is rolled back, and the transaction commits (CF4, GM6). A
/// met write from before the scope stays, and the commit fails (B7).
#[test]
fn the_conflict_rule_sees_what_a_rolled_back_scope_left() {
    let (db, versions) = Db::new(96);
    let mut world = World::new(&db, &versions);
    two_empty_trees(&mut world);

    let (tx, mut open) = (world.begin(), Open::default());
    open.begin(&tx);
    insert(&world, &tx, A, b"a1");
    outside(&mut world, B, b"b1", &[&tx]);
    world.check(&tx);
    assert!(tx.txn.stats().overlapped > 0);
    open.roll_back(&world, &tx);
    assert_eq!(tx.txn.stats().overlapped, 0);
    assert_eq!(
        grove_hash(&world, &tx),
        grove_hash(&world, &world.begin()),
        "it reads the grove as the commit outside left it"
    );
    insert(&world, &tx, A, b"a2");
    let last = grove_hash(&world, &tx);
    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    assert_eq!(grove_hash(&world, &world.begin()), last);

    let (tx, mut open) = (world.begin(), Open::default());
    insert(&world, &tx, A, b"a3");
    open.begin(&tx);
    insert(&world, &tx, A, b"a4");
    outside(&mut world, B, b"b2", &[&tx]);
    open.roll_back(&world, &tx);
    world.check(&tx);
    assert!(
        tx.txn.stats().overlapped > 0,
        "the write from before the scope is met"
    );
    assert_eq!(world.commit(tx, &[]), Outcome::Conflict);
    world.check_committed();
    assert_eq!(db.private_ids(), 0);
}

/// ID1: the page ids that the writes of a scope took go back to the
/// allocator with its rollback, at once.
#[test]
fn the_page_ids_of_a_rolled_back_scope_go_back_at_once() {
    let (db, versions) = Db::new(256);
    let mut world = World::new(&db, &versions);
    let mut rng = Rng::new(516);
    planted(&mut world, &mut rng);
    let ids = || db.id_states().values().sum::<usize>();

    let tx = world.begin();
    change(&world, &tx, 5, |items| {
        for node in 0..30 {
            items.insert(key(700 + node), value(&mut rng, 100));
        }
    });
    world.check(&tx);
    let held = (db.private_ids(), tx.txn.stats());
    let mut most = 0;
    for round in 0..4 {
        tx.txn.begin_undo_scope().expect("a scope is opened");
        let writes = tx.model.borrow().writes.len();
        change(&world, &tx, 6, |items| {
            for node in 0..300 {
                let len = 40 + rng.below(160);
                items.insert(key(3_000 + round * 300 + node), value(&mut rng, len));
            }
        });
        assert!(db.private_ids() > held.0 + 6);
        tx.txn.rollback_undo_scope().expect("a scope is open");
        tx.model.borrow_mut().writes.truncate(writes);
        assert_eq!(db.private_ids(), 0, "round {round}");
        assert_eq!(db.pool.census().private, 0);
        world.check(&tx);
        let stats = tx.txn.stats();
        assert_eq!(db.private_ids(), held.0, "round {round}");
        assert_eq!(
            (stats.writes, stats.tree_pages, stats.flat_pages),
            (held.1.writes, held.1.tree_pages, held.1.flat_pages)
        );
        match round {
            0 => most = ids(),
            _ => assert_eq!(ids(), most, "round {round}"),
        }
    }
    assert!(committed(world.commit(tx, &[])));
    world.check_committed();
    assert_eq!(db.private_ids(), 0);
}

/// The words of the refusals, which the engine of GroveDB hands on.
#[test]
fn the_refusals_say_what_they_are() {
    let said = |error: SavepointError| error.to_string();
    assert_eq!(said(SavepointError::UndoScopeOpen), "undo scope still open");
    assert_eq!(said(SavepointError::NoUndoScope), "no undo scope");
    assert_eq!(
        said(SavepointError::Poisoned),
        "transaction poisoned, roll back the entire transaction or discard it"
    );
    assert_eq!(
        said(SavepointError::NoSavepoint),
        "the transaction has no savepoint"
    );
}
