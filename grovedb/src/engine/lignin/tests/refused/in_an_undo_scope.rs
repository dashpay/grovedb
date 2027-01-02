//! A call that is refused after a part of it was applied, inside an undo
//! scope that is then rolled back (`engine.md`, "Undo scopes").
//!
//! What such a call leaves in the transaction differs between the
//! engines: the removal of the dedicated insert stays on RocksDB and is
//! taken back by GroveDB's own write scope on LigninDB (the module above).
//! A caller that made the call inside an undo scope and rolls the scope
//! back has the state from before the scope on both, and neither
//! transaction is poisoned by the refusal: the histories read nothing
//! between the refusal and the rollback, and every other answer is the
//! same on the two engines.

use super::{
    super::undo_scopes::{begin, rewind, state},
    *,
};

/// The name of the root hash that a history reads before its scope, after
/// the rollback of the scope and after the commit. A write of a history
/// takes in the root hash after it under a name of its own.
const THE_ROOT: &str = "root at the scope";

/// The sum trees of [`sum_trees`], and in a scope a write beside them and
/// the dedicated insert over the negative one, which is refused by the
/// overflow after its removal was applied. The scope is rolled back and
/// the transaction committed.
fn an_insert_refused_in_a_scope<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let tx = db.start_transaction();
    let t = Some(&tx);
    sum_trees(&mut h, t);
    child(&mut h, t);
    h.read(THE_ROOT, db.root_hash(t, v));
    begin(&mut h, &tx);
    let beside = Element::new_item(vec![7; 8]);
    h.write_in(
        "beside",
        db.insert(&[TOP], b"beside", beside, None, t, v),
        t,
    );
    h.read(AGAIN, over_the_negative_one(db, t, v));
    state(&mut h, &tx);
    rewind(&mut h, &tx);
    child(&mut h, t);
    h.read(THE_ROOT, db.root_hash(t, v));
    h.element("beside, after", db.get(&[TOP], b"beside", t, v));
    h.write("commit", db.commit_transaction(tx));
    child(&mut h, None);
    h.read(THE_ROOT, db.root_hash(None, v));
    verified(&mut h);
    h.answers
}

/// The history of [`appended`] with the append that is made again inside
/// a scope that is rolled back: the records it wrote before it was
/// refused leave with the scope, and so does an append that was taken.
fn an_append_in_a_scope<T: Appended, E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<Answer> {
    let mut h = History::new(db, v);
    let tx = db.start_transaction();
    let t = Some(&tx);
    h.write_in(
        "tree",
        db.insert(ROOT, TOP, Element::empty_tree(), None, t, v),
        t,
    );
    h.write_in(
        "kind",
        db.insert(&[TOP], CHILD, T::empty(None), None, t, v),
        t,
    );
    h.write_in("append", T::append(db, &[TOP], CHILD, 0, t, v), t);
    delete_at_the_root(&mut h, t);
    h.element("element", db.get(&[TOP], CHILD, t, v));
    h.plain("records", Ok(flat_records(db, &[TOP, CHILD], &tx)));
    h.read(THE_ROOT, db.root_hash(t, v));
    begin(&mut h, &tx);
    h.read(AGAIN, T::append(db, &[TOP], CHILD, 1, t, v));
    state(&mut h, &tx);
    rewind(&mut h, &tx);
    h.element("element", db.get(&[TOP], CHILD, t, v));
    h.plain("records", Ok(flat_records(db, &[TOP, CHILD], &tx)));
    h.read(THE_ROOT, db.root_hash(t, v));
    h.write("commit", db.commit_transaction(tx));
    h.element("element", db.get(&[TOP], CHILD, None, v));
    let committed = db.start_transaction();
    h.plain("records", Ok(flat_records(db, &[TOP, CHILD], &committed)));
    drop(committed);
    h.read(THE_ROOT, db.root_hash(None, v));
    verified(&mut h);
    h.answers
}

/// The two engines answered alike, the scope was open and nothing was
/// poisoned after the call, and what `calls` read before the scope is
/// what they read after its rollback and after the commit.
fn as_before_the_scope(calls: &'static [&'static str]) -> impl Fn(usize, &[Answer], &[Answer]) {
    move |number, lignin, rocksdb| {
        assert_eq!(lignin.len(), rocksdb.len(), "grove version {number}");
        for (step, pair) in lignin.iter().zip(rocksdb).enumerate() {
            assert_eq!(pair.0, pair.1, "call {step} on grove version {number}");
        }
        assert_eq!(
            said(lignin, "state"),
            [
                "depth 1 poisoned false",
                "depth 1 poisoned false",
                "depth 0 poisoned false"
            ],
            "grove version {number}"
        );
        assert_eq!(said(lignin, "rewind"), ["Ok(())"], "grove version {number}");
        for call in calls {
            let read = said(lignin, call);
            assert_eq!(read.len(), 3, "{call}: before the scope and twice after");
            for later in &read[1..] {
                assert_eq!(read[0], *later, "{call} on grove version {number}");
            }
        }
        assert_eq!(
            said(lignin, "verified"),
            ["Ok([])"],
            "grove version {number}"
        );
    }
}

#[test]
fn an_insert_refused_after_its_removal_leaves_with_the_scope_it_was_made_in() {
    let held = as_before_the_scope(&["element", "held", "empty", THE_ROOT]);
    on_both!(
        an_insert_refused_in_a_scope,
        |number, lignin: &[Answer], rocksdb: &[Answer]| {
            assert_eq!(said(lignin, AGAIN), [OVERFLOW], "grove version {number}");
            assert_eq!(said(lignin, "beside"), ["Ok(())"], "grove version {number}");
            let after = said(lignin, "beside, after");
            assert_eq!(after.len(), 1, "grove version {number}");
            assert!(after[0].starts_with("Err(PathKeyNotFound("), "{after:?}");
            held(number, lignin, rocksdb);
        }
    );
}

#[test]
fn an_append_refused_after_its_records_leaves_with_the_scope_it_was_made_in() {
    fn of<T: Appended>() {
        let held = as_before_the_scope(&["element", "records", THE_ROOT]);
        on_both!(
            an_append_in_a_scope::<T, _>,
            |number, lignin: &[Answer], rocksdb: &[Answer]| {
                // The append is refused on the grove versions that leave the
                // root-key record behind, and taken on the others.
                assert_eq!(refused(lignin), number <= 3, "grove version {number}");
                held(number, lignin, rocksdb);
            }
        );
    }
    of::<Mmr>();
    of::<Bulk>();
    of::<Dense>();
    of::<Commitment>();
}
