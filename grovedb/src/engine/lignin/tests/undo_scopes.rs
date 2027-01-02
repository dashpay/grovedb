//! Undo scopes on every engine (`engine.md`, "Undo scopes"): histories that
//! are written once for any engine and run on RocksDB, on LigninDB and on
//! the engine that is one of the two holding each, on every grove version.
//! What a history takes in is compared call for call between the four: the
//! answer and the `OperationCost` of each read and each write, the root
//! hash after a write, the depth and the poison after each call on a
//! scope. Each database is then closed and opened again, and what is read
//! of it is compared too. The store of LigninDB is read by the physical
//! checker.
//!
//! - [`rules`]: the rules of the scopes, one after the other.
//! - [`rewound_and_read`]: a transaction that reads, opens a scope,
//!   writes the keys it read and their neighbours, rewinds, reads by key
//!   and by cursor, writes again and commits, round after round. The
//!   LigninDB engine keeps where it saw the nodes it was asked for by
//!   their keys, also over a commit (`lignindb::txn`, the table of
//!   places), and a rewind is what that table has to forget.
//! - [`over_drops`]: a scope open over a flat drop, a clear and a delete
//!   of a tree with what it holds, and the pending-drop records after its
//!   rewind.
//!
//! The scopes are opened and closed through the seam, which is how code
//! that is generic over the engine reaches them. The methods of the same
//! names on the transactions of LigninDB and of the engine that is one
//! of two are held to the seam's in [`the_transactions_own_methods`].

use grovedb_costs::OperationCost;
use grovedb_storage::Error as StorageError;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignindb::Options;

use super::{
    append_only::{check, verified, Answer, History},
    Lignin, LigninEngine,
};
use crate::{
    batch::QualifiedGroveDbOp,
    engine::{
        either::{EitherEngine, EitherTransaction, EngineChoice},
        lignin::LigninTransaction,
        Engine,
    },
    operations::delete::{ClearOptions, DeleteOptions},
    query_result_type::QueryResultType,
    BackwardsReferences, Element, GroveDb, PathQuery, Query, RocksDbEngine, Transaction,
    TransactionArg,
};

const ROOT: &[&[u8]] = &[];
const TREE: &[u8] = b"tree";
const IN_TREE: &[&[u8]] = &[TREE];

fn item(n: u8) -> Element {
    Element::new_item(vec![n; 24])
}

fn key(n: u8) -> [u8; 2] {
    [b'k', b'a' + n]
}

/// What a refusal of the seam says: the storage error as it is, with the
/// name of LigninDB taken out of its words. The two engines refuse in the
/// same words, and LigninDB's errors name their engine first.
pub(super) fn words(answer: Result<(), StorageError>) -> String {
    match answer {
        Ok(()) => "Ok(())".to_owned(),
        Err(error) => format!("Err({error:?})").replace("lignindb: ", ""),
    }
}

/// The words of the two rules that a commit and a write are refused by.
const OPEN_RULE: &str = "undo scope still open";
const POISON_RULE: &str = "transaction poisoned";

pub(super) fn took<E: Engine>(h: &mut History<'_, E>, name: &str, said: String) {
    h.answers
        .push((name.to_owned(), OperationCost::default(), said));
}

/// Takes in how deep the scopes of `tx` are and whether it is poisoned.
pub(super) fn state<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let engine = h.db.engine();
    let said = format!(
        "depth {} poisoned {}",
        engine.undo_scope_depth(tx),
        engine.is_poisoned(tx)
    );
    took(h, "state", said);
}

pub(super) fn begin<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let said = words(h.db.engine().begin_undo_scope(tx));
    took(h, "begin", said);
    state(h, tx);
}

pub(super) fn finish<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let said = words(h.db.engine().finish_undo_scope(tx));
    took(h, "finish", said);
    state(h, tx);
}

pub(super) fn rewind<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let said = words(h.db.engine().rollback_undo_scope(tx));
    took(h, "rewind", said);
    state(h, tx);
}

fn savepoint<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let said = words(h.db.engine().set_savepoint(tx));
    took(h, "savepoint", said);
    state(h, tx);
}

fn to_savepoint<E: Engine>(h: &mut History<'_, E>, tx: &Transaction<'_, E>) {
    let said = words(h.db.engine().rollback_to_savepoint(tx));
    took(h, "to the savepoint", said);
    state(h, tx);
}

/// Takes in whether a call was refused, and holds that a refusal names
/// `rule`. The class it comes up in is not compared: where a write is
/// refused is the engine's own, and so is what the refusal is wrapped in
/// on its way up.
fn refused<T, X: std::fmt::Debug>(
    h: &mut History<'_, impl Engine>,
    name: &str,
    rule: &str,
    answer: Result<T, X>,
) {
    if let Err(error) = &answer {
        let said = format!("{error:?}");
        assert!(said.contains(rule), "{name}: {said}");
    }
    took(h, name, format!("refused {}", answer.is_err()));
}

/// What `t` shows of the grove: the root hash, each key of the tree and
/// two beside them by key, the tree by a cursor, and the aux records.
fn look<'db, E: Engine>(h: &mut History<'db, E>, t: TransactionArg<'db, '_, E>) {
    let (db, v) = (h.db, h.v);
    h.read("root", db.root_hash(t, v));
    for n in 0..8 {
        h.read("by key", db.get_raw_optional(IN_TREE.into(), &key(n), t, v));
    }
    for beside in [b"kb1".as_slice(), b"kz"] {
        h.read("by key", db.get_raw_optional(IN_TREE.into(), beside, t, v));
    }
    let mut all = Query::new();
    all.insert_all();
    let all = PathQuery::new_unsized(vec![TREE.to_vec()], all);
    let pairs = QueryResultType::QueryKeyElementPairResultType;
    h.elements(
        "by cursor",
        db.query_raw(&all, true, true, true, pairs, t, v),
    );
    h.read("aux", db.get_aux_by_key_prefix(b"", t));
}

/// The proof of the whole tree in the committed state, and what it
/// verifies to.
fn proved<E: Engine>(h: &mut History<'_, E>) {
    let (db, v) = (h.db, h.v);
    let mut all = Query::new();
    all.insert_all();
    let all = PathQuery::new_unsized(vec![TREE.to_vec()], all);
    if let Some(proof) = h.read("prove", db.prove_query(&all, None, v)) {
        let verified = GroveDb::verify_query(&proof, &all, v);
        took(h, "proved", format!("{verified:?}"));
    }
}

fn put<'db, E: Engine>(h: &mut History<'db, E>, at: &[u8], n: u8, t: TransactionArg<'db, '_, E>) {
    let (db, v) = (h.db, h.v);
    h.write_in("put", db.insert(IN_TREE, at, item(n), None, t, v), t);
}

fn take_out<'db, E: Engine>(h: &mut History<'db, E>, at: &[u8], t: TransactionArg<'db, '_, E>) {
    let (db, v) = (h.db, h.v);
    h.write_in("delete", db.delete(IN_TREE, at, None, t, v), t);
}

/// A tree with eight items, committed.
fn planted<E: Engine>(h: &mut History<'_, E>) {
    let (db, v) = (h.db, h.v);
    h.write(
        "tree",
        db.insert(ROOT, TREE, Element::empty_tree(), None, None, v),
    );
    for n in 0..8 {
        h.write("item", db.insert(IN_TREE, &key(n), item(n), None, None, v));
    }
}

/// The rules, in the order `engine.md` gives them.
fn rules<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
    let mut h = History::new(db, v);
    planted(&mut h);

    // A close with no scope is refused and does not poison.
    let tx = db.start_transaction();
    let t = Some(&tx);
    state(&mut h, &tx);
    finish(&mut h, &tx);
    rewind(&mut h, &tx);

    // A savepoint before a scope, and a scope inside a scope. While one
    // is open the savepoint is not rolled back to, and stays.
    savepoint(&mut h, &tx);
    put(&mut h, b"p", 20, t);
    look(&mut h, t);
    begin(&mut h, &tx);
    put(&mut h, b"o", 21, t);
    h.write_in("aux", db.put_aux(b"outer", b"written", None, t), t);
    to_savepoint(&mut h, &tx);
    // A close acts on the innermost scope.
    begin(&mut h, &tx);
    take_out(&mut h, b"o", t);
    put(&mut h, b"c", 22, t);
    put(&mut h, &key(3), 23, t);
    look(&mut h, t);
    rewind(&mut h, &tx);
    look(&mut h, t);
    // A scope that is finished leaves its writes to the scope around it.
    begin(&mut h, &tx);
    put(&mut h, b"c2", 24, t);
    take_out(&mut h, &key(5), t);
    finish(&mut h, &tx);
    look(&mut h, t);
    rewind(&mut h, &tx);
    look(&mut h, t);
    // Every scope is closed: the savepoint from before them is rolled
    // back to.
    to_savepoint(&mut h, &tx);
    look(&mut h, t);
    begin(&mut h, &tx);
    put(&mut h, b"kept", 25, t);
    finish(&mut h, &tx);
    h.write("commit", db.commit_transaction(tx));
    look(&mut h, None);

    // A snapshot read transaction opens no scope.
    let snapshot = db.start_snapshot_read_transaction();
    begin(&mut h, &snapshot);
    finish(&mut h, &snapshot);
    rewind(&mut h, &snapshot);
    drop(snapshot);

    // A commit with a scope open is refused, and the transaction is over
    // with what it wrote.
    let tx = db.start_transaction();
    let t = Some(&tx);
    begin(&mut h, &tx);
    put(&mut h, b"lost", 26, t);
    begin(&mut h, &tx);
    finish(&mut h, &tx);
    let commit = db.commit_transaction(tx).unwrap();
    refused(&mut h, "commit with a scope open", OPEN_RULE, commit);
    look(&mut h, None);

    // A savepoint that is asked for inside a scope answers `Ok`, sets
    // none and poisons: the transaction is read and no more.
    let tx = db.start_transaction();
    let t = Some(&tx);
    put(&mut h, b"a", 27, t);
    begin(&mut h, &tx);
    put(&mut h, b"b", 28, t);
    savepoint(&mut h, &tx);
    savepoint(&mut h, &tx);
    to_savepoint(&mut h, &tx);
    begin(&mut h, &tx);
    finish(&mut h, &tx);
    rewind(&mut h, &tx);
    let write = db.insert(IN_TREE, b"x", item(29), None, t, v).unwrap();
    refused(
        &mut h,
        "a write of a poisoned transaction",
        POISON_RULE,
        write,
    );
    let write = db.put_aux(b"x", b"x", None, t).unwrap();
    refused(
        &mut h,
        "an aux write of a poisoned transaction",
        POISON_RULE,
        write,
    );
    let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
        vec![TREE.to_vec()],
        b"y".to_vec(),
        item(30),
    )];
    let write = db.apply_batch(ops, None, t, v).unwrap();
    refused(
        &mut h,
        "a batch of a poisoned transaction",
        POISON_RULE,
        write,
    );
    look(&mut h, t);
    // Only a rollback of the transaction clears it, with every scope.
    took(
        &mut h,
        "roll back",
        format!("{:?}", db.rollback_transaction(&tx)),
    );
    state(&mut h, &tx);
    look(&mut h, t);
    put(&mut h, b"z", 31, t);
    h.write("commit", db.commit_transaction(tx));

    // A poisoned transaction is not committed.
    let tx = db.start_transaction();
    let t = Some(&tx);
    begin(&mut h, &tx);
    put(&mut h, b"never", 32, t);
    savepoint(&mut h, &tx);
    let commit = db.commit_transaction(tx).unwrap();
    refused(
        &mut h,
        "commit of a poisoned transaction",
        POISON_RULE,
        commit,
    );
    look(&mut h, None);
    proved(&mut h);
    verified(&mut h);
    h.answers
}

/// Rounds of one block's transaction: it reads the keys of the tree and
/// their neighbours, opens a scope, replaces one key it read, takes one
/// out, puts one between two it read and one after the last, reads them
/// all, and rewinds or finishes. After each close it reads by key and by
/// cursor, and writes a key the scope wrote again. Then it commits, the
/// tree is proved, and the next transaction does the same over what that
/// commit left.
fn rewound_and_read<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
    let mut h = History::new(db, v);
    planted(&mut h);
    for block in 0..3u8 {
        let tx = db.start_transaction();
        let t = Some(&tx);
        look(&mut h, t);
        for round in 0..4u8 {
            let n = 40 + block * 10 + round;
            begin(&mut h, &tx);
            put(&mut h, &key(round), n, t);
            take_out(&mut h, &key(round + 4), t);
            put(&mut h, b"kb1", n, t);
            put(&mut h, b"kz", n, t);
            look(&mut h, t);
            if round == 1 {
                // A scope inside, rewound by itself.
                begin(&mut h, &tx);
                put(&mut h, &key(round), n + 100, t);
                take_out(&mut h, b"kb1", t);
                look(&mut h, t);
                rewind(&mut h, &tx);
                look(&mut h, t);
            }
            match round {
                2 => finish(&mut h, &tx),
                _ => rewind(&mut h, &tx),
            }
            look(&mut h, t);
            // Written again, outside every scope.
            put(&mut h, &key(round), n + 50, t);
            look(&mut h, t);
        }
        h.write("commit", db.commit_transaction(tx));
        look(&mut h, None);
        proved(&mut h);
    }
    verified(&mut h);
    h.answers
}

fn with_what_it_holds() -> Option<DeleteOptions> {
    Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    })
}

/// The trees of [`over_drops`]: one to drop flat, one to clear and one to
/// delete with what it holds.
const DROPPED: [&[u8]; 3] = [b"flat", b"cleared", b"going"];

/// What `t` shows of the three trees, and the root hash.
fn seen<'db, E: Engine>(h: &mut History<'db, E>, t: TransactionArg<'db, '_, E>) {
    let (db, v) = (h.db, h.v);
    for name in DROPPED {
        h.element("the tree", db.get(ROOT, name, t, v));
        let held = db.get_raw_optional([name].as_slice().into(), &key(2), t, v);
        h.read("held", held);
        h.read("empty", db.is_empty_tree(&[name], t, v));
    }
    h.read("root", db.root_hash(t, v));
}

/// How many pending-drop records the committed state holds.
fn pending<E: Engine>(h: &mut History<'_, E>) {
    let records = h.db.engine().pending_prefix_drop_records();
    let said = match records {
        Ok(records) => format!("{} records", records.len()),
        Err(error) => format!("Err({error:?})"),
    };
    took(h, "pending drops", said);
}

/// Trees to drop flat, to clear and to delete with what they hold, each
/// with a tree inside it. A scope is opened over all three and rewound:
/// the trees are as before, the commit leaves no pending-drop record, and
/// the drain finds nothing. Then the same under a scope that is
/// finished: the records of the drops are there after the commit, and
/// the drain takes them.
fn over_drops<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
    let mut h = History::new(db, v);
    planted(&mut h);
    for name in DROPPED {
        h.write(
            "a tree",
            db.insert(ROOT, name, Element::empty_tree(), None, None, v),
        );
        for n in 0..6 {
            h.write("in it", db.insert(&[name], &key(n), item(n), None, None, v));
        }
    }
    let inner = Element::empty_tree;
    h.write(
        "a tree in it",
        db.insert(&[b"going"], b"in", inner(), None, None, v),
    );
    h.write(
        "below",
        db.insert(&[b"going".as_slice(), b"in"], b"i", item(9), None, None, v),
    );
    for keep in [false, true] {
        let tx = db.start_transaction();
        let t = Some(&tx);
        seen(&mut h, t);
        begin(&mut h, &tx);
        let dropped = db.drop_flat_subtree(ROOT, b"flat", BackwardsReferences::DontCheck, t, v);
        h.write_in("a flat drop", dropped, t);
        let cleared = db.clear_subtree(&[b"cleared"], None::<ClearOptions>, t, v);
        took(&mut h, "a clear", format!("{cleared:?}"));
        let deleted = db.delete(ROOT, b"going", with_what_it_holds(), t, v);
        h.write_in("a delete with what it holds", deleted, t);
        put(&mut h, b"beside", 60, t);
        seen(&mut h, t);
        match keep {
            true => finish(&mut h, &tx),
            false => rewind(&mut h, &tx),
        }
        seen(&mut h, t);
        look(&mut h, t);
        h.write("commit", db.commit_transaction(tx));
        pending(&mut h);
        seen(&mut h, None);
        let drained = db.flush_pending_prefix_drops(v);
        took(&mut h, "the drain", format!("{drained:?}"));
        pending(&mut h);
        seen(&mut h, None);
        verified(&mut h);
    }
    h.answers
}

fn alike(told: &str, number: usize, one: &[Answer], other: &[Answer]) {
    assert_eq!(one.len(), other.len(), "{told} on grove version {number}");
    for (step, pair) in one.iter().zip(other).enumerate() {
        assert_eq!(
            pair.0, pair.1,
            "call {step}, {told}, on grove version {number}"
        );
    }
}

/// Runs `$history` on the four engines on every grove version, reads each
/// database again after it was closed and opened, and holds the four to
/// the same answers. `$held` is handed the answers of LigninDB with the
/// number of the grove version.
macro_rules! on_every_engine {
    ($history:path, $held:expr) => {{
        let held = $held;
        for (number, v) in GROVE_VERSIONS.iter().enumerate() {
            let number = number + 1;
            // What is read of a database that was closed and opened again.
            fn again<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
                let mut h = History::new(db, v);
                look(&mut h, None);
                proved(&mut h);
                verified(&mut h);
                h.answers
            }
            let dir = tempfile::tempdir().expect("a directory");
            let on_lignin = {
                let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
                let mut answers = $history(&db, v);
                db.flush().expect("a flush");
                drop(db);
                let db = Lignin::open_with_engine(dir.path()).expect("it opens again");
                answers.extend(again(&db, v));
                db.flush().expect("a flush");
                answers
            };
            check(dir.path(), v);
            held(&on_lignin, number);

            let dir = tempfile::tempdir().expect("a directory");
            let on_rocksdb = {
                let open = || {
                    GroveDb::<RocksDbEngine>::open_with_engine(dir.path())
                        .expect("a database on RocksDB")
                };
                let db = open();
                let mut answers = $history(&db, v);
                drop(db);
                answers.extend(again(&open(), v));
                answers
            };
            alike("LigninDB and RocksDB", number, &on_lignin, &on_rocksdb);

            for (told, choice) in [
                ("holding RocksDB", EngineChoice::RocksDb),
                ("holding LigninDB", EngineChoice::Lignin(Options::default())),
            ] {
                let dir = tempfile::tempdir().expect("a directory");
                let open = || {
                    let engine = EitherEngine::open_with(dir.path(), &choice);
                    GroveDb::from_engine(engine.expect("a database of the choice"))
                };
                let db = open();
                let mut answers = $history(&db, v);
                db.flush().expect("a flush");
                drop(db);
                answers.extend(again(&open(), v));
                alike(told, number, &on_lignin, &answers);
            }
        }
    }};
}

/// What the calls named `call` answered, in their order.
pub(super) fn said<'a>(answers: &'a [Answer], call: &str) -> Vec<&'a str> {
    let named = answers.iter().filter(|(named, ..)| named == call);
    named.map(|(.., answer)| answer.as_str()).collect()
}

const NO_SCOPE: &str = "Err(StorageError(\"no undo scope\"))";
const OPEN: &str = "Err(StorageError(\"undo scope still open\"))";
const POISONED: &str = "Err(StorageError(\"transaction poisoned, roll back the entire \
                        transaction or discard it\"))";

#[test]
fn the_rules_of_undo_scopes_are_the_same_on_every_engine() {
    on_every_engine!(rules, |answers: &[Answer], number: usize| {
        let told = format!("grove version {number}");
        // The closes with no scope, on a transaction and on a snapshot,
        // and the closes of a poisoned one.
        assert_eq!(
            said(answers, "finish"),
            [NO_SCOPE, "Ok(())", "Ok(())", NO_SCOPE, "Ok(())", POISONED],
            "{told}"
        );
        assert_eq!(
            said(answers, "rewind"),
            [NO_SCOPE, "Ok(())", "Ok(())", NO_SCOPE, POISONED],
            "{told}"
        );
        // A rollback to a savepoint: refused with a scope open, taken with
        // every scope closed, refused on a poisoned transaction.
        assert_eq!(
            said(answers, "to the savepoint"),
            [OPEN, "Ok(())", POISONED],
            "{told}"
        );
        // A savepoint is answered `Ok` wherever it is asked for.
        assert!(
            said(answers, "savepoint")
                .iter()
                .all(|said| *said == "Ok(())"),
            "{told}"
        );
        let begun = said(answers, "begin");
        assert_eq!(
            begun.iter().filter(|said| **said == POISONED).count(),
            1,
            "{told}"
        );
        assert_eq!(
            begun
                .iter()
                .filter(|said| **said == "Err(SnapshotReadOnlyTransaction(\"begin undo\"))")
                .count(),
            1,
            "{told}"
        );
        for call in [
            "commit with a scope open",
            "a write of a poisoned transaction",
            "an aux write of a poisoned transaction",
            "a batch of a poisoned transaction",
            "commit of a poisoned transaction",
        ] {
            assert_eq!(said(answers, call), ["refused true"], "{call}, {told}");
        }
        assert!(
            said(answers, "state").contains(&"depth 1 poisoned true"),
            "{told}"
        );
        assert_eq!(said(answers, "verified"), ["Ok([])", "Ok([])"], "{told}");
    });
}

#[test]
fn a_rewound_scope_leaves_what_is_read_by_key_by_cursor_and_proved_alike() {
    on_every_engine!(rewound_and_read, |answers: &[Answer], number: usize| {
        let told = format!("grove version {number}");
        assert!(
            said(answers, "rewind").iter().all(|said| *said == "Ok(())"),
            "{told}"
        );
        assert_eq!(said(answers, "rewind").len(), 12, "{told}");
        assert_eq!(said(answers, "finish"), ["Ok(())"; 3], "{told}");
        assert_eq!(said(answers, "commit"), ["Ok(())"; 3], "{told}");
        assert_eq!(said(answers, "verified"), ["Ok([])", "Ok([])"], "{told}");
    });
}

#[test]
fn a_scope_over_a_flat_drop_a_clear_and_a_delete_is_rewound_alike() {
    on_every_engine!(over_drops, |answers: &[Answer], number: usize| {
        let told = format!("grove version {number}");
        assert_eq!(said(answers, "rewind"), ["Ok(())"], "{told}");
        assert_eq!(said(answers, "finish"), ["Ok(())"], "{told}");
        // After the scope that was rewound nothing is pending, before the
        // drain and after it.
        let pending = said(answers, "pending drops");
        assert_eq!(pending.len(), 4, "{told}");
        assert_eq!(pending[..2], ["0 records", "0 records"], "{told}");
        assert_eq!(pending[3], "0 records", "{told}");
        // What the first transaction read of the three trees before its
        // scope is what is read after the rewind, and after its commit.
        let (trees, held) = (said(answers, "the tree"), said(answers, "held"));
        for at in 0..3 {
            for later in [2, 3, 4] {
                assert_eq!(trees[at], trees[later * 3 + at], "{told}");
                assert_eq!(held[at], held[later * 3 + at], "{told}");
            }
        }
    });
}

/// The undo scopes of a transaction by the methods of its own type, which
/// a caller that names its engine calls.
trait Own {
    fn begin(&self) -> Result<(), StorageError>;
    fn finish(&self) -> Result<(), StorageError>;
    fn rewind(&self) -> Result<(), StorageError>;
    fn depth(&self) -> usize;
    fn poisoned(&self) -> bool;
}

macro_rules! own {
    ($($transaction:ty),* $(,)?) => {$(
        impl Own for $transaction {
            fn begin(&self) -> Result<(), StorageError> {
                Self::begin_undo_scope(self)
            }

            fn finish(&self) -> Result<(), StorageError> {
                Self::finish_undo_scope(self)
            }

            fn rewind(&self) -> Result<(), StorageError> {
                Self::rollback_undo_scope(self)
            }

            fn depth(&self) -> usize {
                Self::undo_scope_depth(self)
            }

            fn poisoned(&self) -> bool {
                Self::is_poisoned(self)
            }
        }
    )*};
}

own!(
    grovedb_storage::rocksdb_storage::Tx<'_>,
    LigninTransaction<'_>,
    EitherTransaction<'_>,
);

/// One history by the methods of the transaction: each answer, and the
/// depth and the poison after it.
fn by_its_own<E: Engine>(db: &GroveDb<E>) -> Vec<String>
where
    for<'db> E::Transaction<'db>: Own,
{
    let v = GroveVersion::latest();
    let mut answers = Vec::new();
    let mut took = |tx: &E::Transaction<'_>, answer: Result<(), StorageError>| {
        answers.push(words(answer));
        answers.push(format!("{} {}", tx.depth(), tx.poisoned()));
    };
    (db.insert(ROOT, TREE, Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    let tx = db.start_transaction();
    let t = Some(&tx);
    let write = |key: &[u8]| {
        (db.insert(IN_TREE, key, item(1), None, t, v).unwrap()).expect("a write");
    };
    took(&tx, tx.finish());
    took(&tx, tx.rewind());
    took(&tx, tx.begin());
    write(b"a");
    took(&tx, tx.begin());
    write(b"b");
    took(&tx, tx.rewind());
    let (a, b) = (
        db.get_raw_optional(IN_TREE.into(), b"a", t, v).unwrap(),
        db.get_raw_optional(IN_TREE.into(), b"b", t, v).unwrap(),
    );
    assert!(a.expect("a read").is_some() && b.expect("a read").is_none());
    took(&tx, tx.finish());
    took(&tx, tx.begin());
    took(&tx, db.engine().set_savepoint(&tx));
    took(&tx, tx.finish());
    took(&tx, tx.rewind());
    took(&tx, tx.begin());
    db.rollback_transaction(&tx).expect("a rollback");
    took(&tx, tx.begin());
    write(b"c");
    took(&tx, tx.finish());
    db.commit_transaction(tx).unwrap().expect("a commit");
    let snapshot = db.start_snapshot_read_transaction();
    took(&snapshot, snapshot.begin());
    took(&snapshot, snapshot.finish());
    took(&snapshot, snapshot.rewind());
    drop(snapshot);
    let root = db.root_hash(None, v).unwrap().expect("a root hash");
    answers.push(format!("{root:?}"));
    answers
}

/// The methods of the transactions themselves are the seam's: the same
/// answers in the same order on the transaction of RocksDB, on LigninDB's
/// and on that of the engine that is one of two, holding each.
#[test]
fn the_transactions_own_methods() {
    let dirs: [_; 4] = std::array::from_fn(|_| tempfile::tempdir().expect("a directory"));
    let rocksdb = GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path());
    let on_rocksdb = by_its_own(&rocksdb.expect("a database on RocksDB"));
    assert_eq!(on_rocksdb[0], NO_SCOPE);
    assert!(on_rocksdb.contains(&POISONED.to_owned()));
    assert!(on_rocksdb.contains(&"1 true".to_owned()));
    assert!(on_rocksdb.contains(&"Err(SnapshotReadOnlyTransaction(\"begin undo\"))".to_owned()));
    let lignin = Lignin::open_with_engine(dirs[1].path()).expect("a database is made");
    assert_eq!(by_its_own(&lignin), on_rocksdb, "LigninDB's transaction");
    for (dir, choice) in [
        (&dirs[2], EngineChoice::RocksDb),
        (&dirs[3], EngineChoice::Lignin(Options::default())),
    ] {
        let engine = EitherEngine::open_with(dir.path(), &choice).expect("a database");
        let held = engine.kind();
        let db = GroveDb::from_engine(engine);
        assert_eq!(by_its_own(&db), on_rocksdb, "holding {held}");
    }
}

/// A write scope and an undo scope on LigninDB (`engine.md`, "Undo
/// scopes"): while a write scope is open no undo scope is opened or
/// closed, through the transaction or through the view of the scope, and
/// the refusal poisons nothing. The view says the depth of its
/// transaction. A write scope inside an undo scope is inside it.
#[test]
fn an_undo_scope_and_a_write_scope_of_lignindb() {
    use grovedb_storage::error::WriteScopeError;
    let v = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let db = Lignin::open_with_engine(dir.path()).expect("a database is made");
    (db.insert(ROOT, TREE, Element::empty_tree(), None, None, v)
        .unwrap())
    .expect("a tree");
    let engine = db.engine();
    let tx = db.start_transaction();
    tx.begin_undo_scope().expect("a scope is opened");
    (db.insert(IN_TREE, b"a", item(1), None, Some(&tx), v)
        .unwrap())
    .expect("a write");
    let before = db.root_hash(Some(&tx), v).unwrap().expect("a root hash");

    let scope = engine.open_write_scope(&tx).expect("a write scope");
    let view = LigninEngine::scope_transaction(&scope);
    let open = |answer: Result<(), StorageError>| {
        assert!(
            matches!(
                answer,
                Err(StorageError::WriteScope(WriteScopeError::ScopesOpen))
            ),
            "{answer:?}"
        );
    };
    for of in [&tx, view] {
        open(of.begin_undo_scope());
        open(of.finish_undo_scope());
        open(of.rollback_undo_scope());
        open(engine.begin_undo_scope(of));
        open(engine.set_savepoint(of));
        assert_eq!((of.undo_scope_depth(), of.is_poisoned()), (1, false));
    }
    (db.insert(IN_TREE, b"scoped", item(2), None, Some(view), v)
        .unwrap())
    .expect("a write");
    engine.merge_write_scope(scope).expect("a merge");
    assert_ne!(
        db.root_hash(Some(&tx), v).unwrap().expect("a root hash"),
        before
    );

    let scope = engine.open_write_scope(&tx).expect("a write scope");
    let view = LigninEngine::scope_transaction(&scope);
    (db.insert(IN_TREE, b"gone", item(3), None, Some(view), v)
        .unwrap())
    .expect("a write");
    engine.rollback_write_scope(scope).expect("a rollback");
    let has = |key: &[u8]| {
        let read = db.get_raw_optional(IN_TREE.into(), key, Some(&tx), v);
        read.unwrap().expect("a read").is_some()
    };
    assert!(has(b"a") && has(b"scoped") && !has(b"gone"));
    tx.rollback_undo_scope().expect("the undo scope is open");
    assert!(!has(b"a") && !has(b"scoped"));
    assert_eq!((tx.undo_scope_depth(), tx.is_poisoned()), (0, false));
    db.commit_transaction(tx).unwrap().expect("a commit");
    db.flush().expect("a flush");
    drop(db);
    check(dir.path(), v);
}

/// A transaction writes an aux record behind a savepoint or inside an
/// undo scope, a writer with no transaction writes the same key, and the
/// transaction rolls back and writes another key. What it reads under the
/// first key then, how its commit ends, and what is committed.
fn met<E: Engine>(db: &GroveDb<E>, by_a_scope: bool) -> (Option<Vec<u8>>, &'static str, Vec<u8>) {
    let engine = db.engine();
    let tx = db.start_transaction();
    let t = Some(&tx);
    match by_a_scope {
        true => engine.begin_undo_scope(&tx),
        false => engine.set_savepoint(&tx),
    }
    .expect("a mark");
    (db.put_aux(b"k", b"in the transaction", None, t).unwrap()).expect("a write");
    (db.put_aux(b"k", b"beside", None, None).unwrap()).expect("a write with no transaction");
    match by_a_scope {
        true => engine.rollback_undo_scope(&tx),
        false => engine.rollback_to_savepoint(&tx),
    }
    .expect("a rollback");
    let read = db.get_aux(b"k", t).unwrap().expect("a read");
    (db.put_aux(b"other", b"x", None, t).unwrap()).expect("a write");
    let ended = match db.commit_transaction(tx).unwrap() {
        Ok(()) => "committed",
        Err(error) if error.is_commit_conflict() => "conflict",
        Err(error) => panic!("the commit: {error:?}"),
    };
    let committed = db.get_aux(b"k", None).unwrap().expect("a read");
    (
        read,
        ended,
        committed.expect("the record of the other writer"),
    )
}

/// The difference by design (`transactions.md` 14.5, D15). RocksDB undoes
/// a scope by writing the old values back, so a key that only a
/// rolled-back scope wrote stays among the writes of its transaction: the
/// transaction reads the value the scope found, here none, and its commit
/// meets the writer beside it. LigninDB takes the writes out, as both
/// engines do for a rollback to a savepoint (case A4): the transaction
/// reads the committed record, and commits. The engine that is one of two
/// answers as the engine it holds.
#[test]
fn a_key_that_only_a_rolled_back_scope_wrote_is_met_on_rocksdb_and_not_on_lignindb() {
    let beside = || b"beside".to_vec();
    let taken_out = (Some(beside()), "committed", beside());
    let written_back = (None, "conflict", beside());
    for by_a_scope in [false, true] {
        let dirs: [_; 4] = std::array::from_fn(|_| tempfile::tempdir().expect("a directory"));
        let rocksdb = GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path());
        let on_rocksdb = met(&rocksdb.expect("a database on RocksDB"), by_a_scope);
        let lignin = Lignin::open_with_engine(dirs[1].path()).expect("a database is made");
        assert_eq!(met(&lignin, by_a_scope), taken_out, "LigninDB");
        match by_a_scope {
            true => assert_eq!(on_rocksdb, written_back, "RocksDB, by a scope"),
            false => assert_eq!(on_rocksdb, taken_out, "RocksDB, by a savepoint"),
        }
        let through = |dir: &tempfile::TempDir, choice| {
            let engine = EitherEngine::open_with(dir.path(), &choice).expect("a database");
            met(&GroveDb::from_engine(engine), by_a_scope)
        };
        assert_eq!(through(&dirs[2], EngineChoice::RocksDb), on_rocksdb);
        let on_lignin = EngineChoice::Lignin(Options::default());
        assert_eq!(through(&dirs[3], on_lignin), taken_out);
    }
}
