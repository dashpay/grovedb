//! A cursor over the nodes of a Merk (`transactions.md` RD6): the keys
//! it comes to ([`Txn::step`]), from the view of its open
//! ([`Txn::pin`]). A cursor over the flat records of a unit
//! ([`Txn::flat_step`]), and what lies beside a subtree
//! ([`Txn::beside`]).
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use std::{ops::Bound, sync::Arc};

use super::{
    cell,
    looks::{apply, merk, pages},
    put, Asked, Pages, X, Y, Z,
};
use crate::{
    txn::{
        Batch, BatchError, Column, HostPut, Hosted, NodePut, RecordWrite, StandIns, Subtree,
        SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Committed, Flat, Session, Staged, Txn, View, WriterError,
    },
};

/// The keys that a cursor of `txn` over `subtree`, opened at `at`,
/// steps over: from the first on, or with `back` from the last back.
fn keys(
    txn: &Txn<'_>,
    pages: &Pages,
    at: &Arc<View>,
    subtree: Subtree,
    back: bool,
) -> Vec<Vec<u8>> {
    let mut keys = Vec::new();
    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
    loop {
        let bound = match &from {
            Bound::Included(key) => Bound::Included(key.as_slice()),
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let Some(next) = (txn.step(&Asked(pages), at, subtree, bound, back)).expect("a step")
        else {
            return keys;
        };
        keys.push(next.clone());
        from = Bound::Excluded(next);
    }
}

fn named(keys: &[&[u8]]) -> Vec<Vec<u8>> {
    keys.iter().map(|key| key.to_vec()).collect()
}

/// A cursor steps over the nodes of the pages in the order of their
/// keys, both ways, and a seek comes to the nearest key on its side.
/// Under a prefix with no subtree it comes to no key.
#[test]
fn a_cursor_steps_over_the_nodes_of_the_pages_in_the_order_of_their_keys() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &at, X, true), named(&[b"h", b"g"]));
    let seek = |from, back| txn.step(&Asked(&pages), &at, X, from, back).unwrap();
    assert_eq!(seek(Bound::Included(&b"g"[..]), false), Some(b"g".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"g"[..]), false), Some(b"h".to_vec()));
    assert_eq!(
        seek(Bound::Included(&b"gg"[..]), false),
        Some(b"h".to_vec())
    );
    assert_eq!(seek(Bound::Included(&b"gg"[..]), true), Some(b"g".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"h"[..]), false), None);
    assert_eq!(seek(Bound::Excluded(&b"g"[..]), true), None);
    assert!(keys(&txn, &pages, &at, Y, false).is_empty());
    assert!(keys(&txn, &pages, &at, Z, true).is_empty());
    assert!(txn.is_empty(), "a cursor writes nothing");
}

/// The transaction's own writes are as they are at each step: a node
/// that it makes after the cursor was opened is come to, and a key that
/// it removes has no node, whatever the pages have there. A subtree
/// that it drops has no node for the cursor, and one that it enters has
/// those it puts there.
#[test]
fn a_cursor_shows_the_writes_of_its_transaction_as_they_are_at_each_step() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    let made = [put(b"gg", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    assert_eq!(
        keys(&txn, &pages, &at, X, false),
        named(&[b"g", b"gg", b"h"])
    );
    apply(&txn, &pages, &[], &[merk(X, &[], &[b"g"])], &[]).expect("a removal");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"gg", b"h"]));
    assert_eq!(keys(&txn, &pages, &at, X, true), named(&[b"h", b"gg"]));
    // A node of the pages that it writes again is come to once.
    let again = [put(b"h", &[2; 32], ValuePut::Value(b"tree"), Some(cell(1)))];
    apply(&txn, &pages, &[], &[merk(X, &again, &[])], &[]).expect("a put");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"gg", b"h"]));

    // A subtree that it enters, and writes into.
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    let under = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &enter, &[merk(Y, &under, &[])], &[]).expect("entered and written");
    assert_eq!(keys(&txn, &pages, &at, Y, false), named(&[b"n"]));
    let dropped = [SubtreeWrite::Drop { subtree: Y }];
    apply(&txn, &pages, &dropped, &[], &[]).expect("a drop");
    assert!(keys(&txn, &pages, &at, Y, false).is_empty());
    // A rewind of what it wrote is seen as any other change of it.
    txn.rollback().expect("no scope is open");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"g", b"h"]));
}

/// The committed side of a cursor is that of its open: a commit that is
/// published afterwards is not seen by it, and is seen by a cursor
/// that is opened then. With the rule taken out, the cursor of before
/// shows the commit.
#[test]
fn a_cursor_reads_the_committed_side_as_it_was_at_its_open() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let before = txn.pin();
    let other = session.begin();
    let made = [put(b"a", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(X, &made, &[b"g"])], &[]).expect("a put and a removal");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    assert_eq!(keys(&txn, &pages, &before, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &before, X, true), named(&[b"h", b"g"]));
    let after = txn.pin();
    assert_eq!(keys(&txn, &pages, &after, X, false), named(&[b"a", b"h"]));
    assert_eq!(keys(&txn, &pages, &after, X, true), named(&[b"h", b"a"]));
    // A second commit: each cursor is of its own open.
    let made = [put(b"b", &[2; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));
    assert_eq!(keys(&txn, &pages, &before, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &after, X, false), named(&[b"a", b"h"]));
    assert_eq!(
        keys(&txn, &pages, &txn.pin(), X, false),
        named(&[b"a", b"b", b"h"])
    );

    plant(Some(Fault::CursorReadsTheNewestView));
    let shown = keys(&txn, &pages, &before, X, false);
    plant(None);
    assert_eq!(shown, named(&[b"a", b"b", b"h"]));
}

/// A step of a cursor is a read of the nodes of its Merk for the claims
/// of the write scopes: through a scope it is refused while another
/// open scope has written the Merk, and taken once that scope ended.
#[test]
fn a_step_of_a_cursor_claims_a_read_of_the_nodes_of_its_merk() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let (writer, reader) = (txn.scope().unwrap(), txn.scope().unwrap());
    let made = [put(b"k", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(writer.txn(), &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    let at = txn.pin();
    let step = |through: &Txn<'_>| through.step(&Asked(&pages), &at, X, Bound::Unbounded, false);
    assert_eq!(
        step(reader.txn()),
        Err(WriterError::ScopeOverlap(Unit::data(X)))
    );
    assert_eq!(step(writer.txn()), Ok(Some(b"g".to_vec())));
    writer.merge();
    assert_eq!(step(reader.txn()), Ok(Some(b"g".to_vec())));
    assert_eq!(
        keys(reader.txn(), &pages, &at, X, false),
        named(&[b"g", b"h", b"k"])
    );
    reader.merge();
    assert_eq!(step(&txn), Ok(Some(b"g".to_vec())));
}

/// The keys that a cursor of `txn` over the flat records of `unit`,
/// opened at `at`, steps over.
fn flat_keys(txn: &Txn<'_>, pages: &Pages, at: &Arc<View>, unit: Unit, back: bool) -> Vec<Vec<u8>> {
    let mut keys = Vec::new();
    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
    loop {
        let bound = match &from {
            Bound::Included(key) => Bound::Included(key.as_slice()),
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let next = txn.flat_step(&Asked(pages), at, unit, bound, back);
        let Some(next) = next.expect("a step") else {
            return keys;
        };
        keys.push(next.clone());
        from = Bound::Excluded(next);
    }
}

/// A cursor over the flat records of a unit merges the pages' records,
/// what the commits of its open wrote, and its transaction's own
/// writes as they are, both ways. A commit after its open is not seen,
/// and a record is read under the cursor as the cursor has it.
#[test]
fn a_cursor_over_flat_records_merges_its_writes_with_the_committed_side_of_its_open() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let unit = Unit::new(Column::Meta, X);
    pages.flat.insert((unit, b"b".to_vec()), b"1".to_vec());
    pages.flat.insert((unit, b"d".to_vec()), b"2".to_vec());
    pages
        .flat
        .insert((Unit::new(Column::Aux, X), b"c".to_vec()), b"9".to_vec());
    let txn = session.begin();
    let at = txn.pin();
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"b", b"d"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, true),
        named(&[b"d", b"b"])
    );
    let seek = |from, back| {
        txn.flat_step(&Asked(&pages), &at, unit, from, back)
            .unwrap()
    };
    assert_eq!(seek(Bound::Included(&b"c"[..]), false), Some(b"d".to_vec()));
    assert_eq!(seek(Bound::Included(&b"c"[..]), true), Some(b"b".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"d"[..]), false), None);

    let wrote = [
        RecordWrite::Put {
            unit,
            key: b"c",
            value: b"3",
        },
        RecordWrite::Delete { unit, key: b"b" },
    ];
    apply(&txn, &pages, &[], &[], &wrote).expect("two flat writes");
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"c", b"d"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, true),
        named(&[b"d", b"c"])
    );

    let other = session.begin();
    let theirs = [
        RecordWrite::Put {
            unit,
            key: b"a",
            value: b"4",
        },
        RecordWrite::Delete { unit, key: b"d" },
    ];
    apply(&other, &pages, &[], &[], &theirs).expect("two flat writes");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"c", b"d"])
    );
    let after = txn.pin();
    assert_eq!(
        flat_keys(&txn, &pages, &after, unit, false),
        named(&[b"a", b"c"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &after, unit, true),
        named(&[b"c", b"a"])
    );

    let value = |at: &Arc<View>, key: &[u8]| {
        let read = txn.flat_at(&Asked(&pages), at, unit, key);
        match read.expect("a read under a cursor") {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            Flat::Pages(prefix) => {
                let under = Unit::new(unit.column, prefix);
                pages.flat.get(&(under, key.to_vec())).cloned()
            }
        }
    };
    assert_eq!(value(&at, b"d"), Some(b"2".to_vec()));
    assert_eq!(value(&after, b"d"), None);
    assert_eq!(value(&at, b"a"), None);
    assert_eq!(value(&after, b"a"), Some(b"4".to_vec()));
    assert_eq!(value(&at, b"c"), Some(b"3".to_vec()));
    assert_eq!(value(&at, b"b"), None);

    // Another column of the subtree is another unit.
    let aux = Unit::new(Column::Aux, X);
    assert_eq!(flat_keys(&txn, &pages, &at, aux, false), named(&[b"c"]));
    assert!(flat_keys(&txn, &pages, &at, Unit::new(Column::Aux, Z), false).is_empty());
}

/// What lies beside a subtree is counted as the transaction has it:
/// the nodes of the Merks under the prefixes on that side, up to the
/// limit, with its own writes as they are and the commits of the
/// cursor's open. A Merk that the pages have no node of is counted by
/// what was written into it: with that rule taken out it is passed.
#[test]
fn what_lies_beside_a_subtree_is_counted_as_the_transaction_has_it() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    let beside = |at: &Arc<View>, subtree, back, limit| {
        let unit = Unit::data(subtree);
        txn.beside(&Asked(&pages), at, unit, back, limit, None)
            .expect("a count")
    };
    // The pages: two nodes under X, none under Z, and nothing else.
    assert_eq!(beside(&at, X, false, 5), 0);
    assert_eq!(beside(&at, X, true, 5), 0);
    assert_eq!(beside(&at, Z, true, 5), 2);
    assert_eq!(beside(&at, Z, true, 1), 1);
    assert_eq!(beside(&at, Y, true, 5), 2);
    assert_eq!(beside(&at, Z, false, 5), 0);

    // Its own writes: a node into the Merk under Z, which the pages
    // have none of, and a removal under X.
    let made = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(beside(&at, X, false, 5), 1);
    assert_eq!(beside(&at, Y, false, 5), 1);
    apply(&txn, &pages, &[], &[merk(X, &[], &[b"g"])], &[]).expect("a removal");
    assert_eq!(beside(&at, Z, true, 5), 1);
    plant(Some(Fault::BesideAsksThePagesAlone));
    let passed = beside(&at, X, false, 5);
    plant(None);
    assert_eq!(passed, 0);

    // A commit after the open of the cursor is not counted by it.
    let other = session.begin();
    let more = [
        put(b"p", &[4; 32], ValuePut::Value(b"v"), None),
        put(b"q", &[5; 32], ValuePut::Value(b"v"), None),
    ];
    apply(&other, &pages, &[], &[merk(Z, &more, &[])], &[]).expect("two puts");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(beside(&at, X, false, 5), 1);
    let after = txn.pin();
    assert_eq!(beside(&after, X, false, 5), 3);
    assert_eq!(beside(&after, X, false, 2), 2);
}

/// Keys of one unit can stand for records beside a subtree: they are
/// counted after the records of the subtrees, within their range, and
/// the subtree of their unit is passed where the unit is of the
/// cursor's column.
#[test]
fn keys_that_stand_for_records_are_counted_beside_a_subtree() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let marks = Unit::new(Column::Aux, X);
    for key in [&b"da"[..], b"db", b"e"] {
        pages.flat.insert((marks, key.to_vec()), Vec::new());
    }
    let txn = session.begin();
    let at = txn.pin();
    let stand_ins = StandIns {
        unit: marks,
        low: b"d",
        high: b"e",
    };
    let count = |unit, back, limit, stand_ins| {
        txn.beside(&Asked(&pages), &at, unit, back, limit, stand_ins)
            .expect("a count")
    };
    // A cursor over the nodes under Z: two nodes under X before it,
    // and the two keys that stand for records, whichever way.
    assert_eq!(count(Unit::data(Z), true, 5, Some(stand_ins)), 4);
    assert_eq!(count(Unit::data(Z), true, 3, Some(stand_ins)), 3);
    assert_eq!(count(Unit::data(Z), false, 5, Some(stand_ins)), 2);
    // A cursor of the column that holds them: the records of their
    // unit are not counted as records of its subtree.
    let aux = Unit::new(Column::Aux, Z);
    assert_eq!(count(aux, true, 5, None), 3);
    assert_eq!(count(aux, true, 5, Some(stand_ins)), 2);
    // The transaction's own writes of the unit are counted as they are.
    let wrote = [
        RecordWrite::Delete {
            unit: marks,
            key: b"da",
        },
        RecordWrite::Put {
            unit: marks,
            key: b"dz",
            value: b"",
        },
        RecordWrite::Put {
            unit: marks,
            key: b"dy",
            value: b"",
        },
    ];
    apply(&txn, &pages, &[], &[], &wrote).expect("three flat writes");
    assert_eq!(count(aux, true, 5, Some(stand_ins)), 3);
    assert_eq!(count(aux, true, 5, None), 4);
}

/// Moves, through `txn`, the subtree under `Z`, which the node `h` of
/// `X` hosts, to `Y` under a new node `k` of `X`.
fn moved(txn: &Txn<'_>, pages: &Pages) -> Result<(), WriterError> {
    let hosted = [Y];
    let host = NodePut {
        hosted: Hosted::Set(&hosted),
        ..put(b"k", &[3; 32], ValuePut::Value(b"tree"), None)
    };
    let moves = [SubtreeWrite::Move {
        from: Z,
        to: Y,
        host: HostPut {
            subtree: X,
            key: b"k",
            position: 0,
        },
        read: Some(cell(1)),
        below: &[],
    }];
    let nodes = [host];
    let merks = [merk(X, &nodes, &[])];
    let batch = Batch {
        records: &[],
        merks: &merks,
        subtrees: &moves,
    };
    txn.apply(&batch, &Staged::at(txn.stamp()), pages).map(drop)
}

fn beside_the_move(subtree: Subtree) -> WriterError {
    WriterError::Batch(BatchError::MoveBeside { subtree })
}

/// A cursor reads the committed side of the view it was opened on, and
/// the moves of a transaction are those of the newest view. So a cursor
/// from before a commit reads on until the transaction moves a subtree,
/// and is refused from then on where the move decides what is under its
/// subtree (MV7): by a step, a seek and the read under it, over the
/// nodes and over the flat records. The refusal is no conflict, and is
/// of that cursor alone: a cursor over a subtree that no move decides
/// reads on, of its view, and a cursor that is opened after the commit
/// reads what the transaction reads, until the next commit is
/// published, whichever it is.
#[test]
fn a_cursor_from_before_a_commit_is_refused_where_a_move_decides() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let before = txn.pin();
    // A commit beside puts a node into the Merk under `Z`.
    let other = session.begin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    // Before the move, the cursor reads its view.
    assert!(keys(&txn, &pages, &before, Z, false).is_empty());
    assert!(keys(&txn, &pages, &before, Y, false).is_empty());

    moved(&txn, &pages).expect("the subtree is moved");
    let step =
        |at: &Arc<View>, subtree| txn.step(&Asked(&pages), at, subtree, Bound::Unbounded, false);
    let aux = |subtree| Unit::new(Column::Aux, subtree);
    for subtree in [Z, Y] {
        let refused = Some(beside_the_move(subtree));
        assert_eq!(step(&before, subtree).err(), refused);
        let seek = txn.step(
            &Asked(&pages),
            &before,
            subtree,
            Bound::Included(b"n"),
            true,
        );
        assert_eq!(seek.err(), refused);
        let read = txn.read_at(&Asked(&pages), &before, subtree, b"n", false);
        assert_eq!(read.err(), refused);
        let flat = txn.flat_step(
            &Asked(&pages),
            &before,
            aux(subtree),
            Bound::Unbounded,
            false,
        );
        assert_eq!(flat.err(), refused);
        let record = txn.flat_at(&Asked(&pages), &before, aux(subtree), b"a");
        assert_eq!(record.err(), refused);
    }
    // What lies beside a subtree is counted by cursors of the others:
    // one of them is refused.
    let counted = txn.beside(&Asked(&pages), &before, Unit::data(X), false, 1, None);
    assert_eq!(counted.err(), Some(beside_the_move(Y)));
    // The Merk that hosts the subtree is decided by no move: its cursor
    // reads on, with the node that the move put.
    assert_eq!(
        keys(&txn, &pages, &before, X, false),
        named(&[b"g", b"h", b"k"])
    );

    // A cursor that is opened now reads the Merk under its new prefix,
    // with the node that the commit put, and nothing under the old.
    let now = txn.pin();
    assert_eq!(keys(&txn, &pages, &now, Y, false), named(&[b"n"]));
    assert!(keys(&txn, &pages, &now, Z, false).is_empty());
    assert_eq!(
        txn.beside(&Asked(&pages), &now, Unit::data(X), false, 5, None),
        Ok(1)
    );

    // The next commit does the same to that cursor.
    let third = session.begin();
    let record = [RecordWrite::Put {
        unit: Unit::new(Column::Meta, X),
        key: b"u",
        value: b"beside",
    }];
    apply(&third, &pages, &[], &[], &record).expect("a flat put");
    assert_eq!(third.commit(), Ok(Committed::Published(2)));
    assert_eq!(step(&now, Y).err(), Some(beside_the_move(Y)));
    assert_eq!(
        keys(&txn, &pages, &now, X, false),
        named(&[b"g", b"h", b"k"])
    );
    let newer = txn.pin();
    assert_eq!(keys(&txn, &pages, &newer, Y, false), named(&[b"n"]));
    assert_eq!(txn.commit(), Ok(Committed::Published(3)));
}

/// Whose commit it is makes no difference. A cursor is kept across the
/// commit of its own transaction, and the transaction, used again,
/// moves a subtree to the cursor's prefix: the cursor is refused, and
/// one that is opened then reads the subtree there.
#[test]
fn a_cursor_kept_across_the_commit_of_its_own_transaction_is_refused_where_a_move_decides() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let kept = txn.pin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(keys(&txn, &pages, &kept, Y, false).is_empty());
    assert!(keys(&txn, &pages, &kept, Z, false).is_empty());

    moved(&txn, &pages).expect("the subtree is moved");
    let step = |at: &Arc<View>| txn.step(&Asked(&pages), at, Y, Bound::Unbounded, false);
    assert_eq!(step(&kept).err(), Some(beside_the_move(Y)));
    let now = txn.pin();
    assert_eq!(step(&now), Ok(Some(b"n".to_vec())));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
}

/// A cursor is the first call of the mover after a commit met its
/// move. The transaction then serves its records by key and answers
/// for no move: the cursor is refused where the move decides, as a read
/// by key is, and that refusal is the conflict its commit ends in.
#[test]
fn a_cursor_that_is_opened_after_a_commit_met_the_move_is_refused() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let mover = session.begin();
    moved(&mover, &pages).expect("the subtree is moved");
    // A commit beside writes under the prefix that the move took the
    // subtree from.
    let other = session.begin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    let now = mover.pin();
    let by_key = |subtree| Some(WriterError::Batch(BatchError::MovedByKey { subtree }));
    let step = mover.step(&Asked(&pages), &now, Y, Bound::Unbounded, false);
    assert_eq!(step.err(), by_key(Y));
    let flat = mover.flat_step(
        &Asked(&pages),
        &now,
        Unit::new(Column::Aux, Y),
        Bound::Unbounded,
        false,
    );
    assert_eq!(flat.err(), by_key(Y));
    // A subtree that no move decides is read on.
    assert_eq!(
        keys(&mover, &pages, &now, X, false),
        named(&[b"g", b"h", b"k"])
    );
    assert_eq!(mover.commit(), Err(WriterError::Conflict));
}
