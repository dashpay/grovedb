//! What a commit from outside a transaction meets of it and what it
//! leaves: a range of flat records that the commit removed
//! (`transactions.md` CF5), what a transaction reads of its own writes
//! once a commit has met it, and the date of a move across a commit
//! that did not write the node which hosts the moved tree (MV2, CF2a).

use super::{
    cell,
    looks::{apply, merk, pages},
    put,
    refused::{element, make, moving, P, TO_P, TO_T},
    X,
};
use crate::{
    txn::{Batch, BatchError, Column, RecordWrite, Unit, ValuePut},
    writer::{Committed, Session, Staged, Txn, WriterError},
};

/// A commit that removed a range of flat records meets every entry
/// that a transaction made before it under a key in the range, also
/// where nothing was committed under that key, so that the range's
/// remover wrote no entry of the key itself. It meets no entry under a
/// key before the range or at the key that the range ends before, none
/// of another column, and none that was made after it.
#[test]
fn a_range_removed_by_a_commit_meets_a_key_that_nothing_was_committed_under() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let unit = Unit::new(Column::Aux, X);
    let put = |key| RecordWrite::put(Column::Aux, X, key, b"v");
    let range = |start, end| RecordWrite::DeleteRange { unit, start, end };
    let write = |txn: &Txn<'_>, record| apply(txn, &pages, &[], &[], &[record]).expect("applied");

    let begin = || session.begin();
    let (inside, before, at_the_end, elsewhere, late) =
        (begin(), begin(), begin(), begin(), begin());
    write(&inside, put(b"c"));
    write(&before, put(b"a"));
    write(&at_the_end, put(b"d"));
    write(&elsewhere, RecordWrite::put(Column::Meta, X, b"c", b"v"));
    let over = session.begin();
    write(&over, range(b"b", Some(b"d")));
    assert_eq!(over.commit(), Ok(Committed::Published(1)));
    write(&late, put(b"c"));
    assert_eq!(inside.commit(), Err(WriterError::Conflict));
    assert_eq!(before.commit(), Ok(Committed::Published(2)));
    assert_eq!(at_the_end.commit(), Ok(Committed::Published(3)));
    assert_eq!(elsewhere.commit(), Ok(Committed::Published(4)));
    assert_eq!(late.commit(), Ok(Committed::Published(5)));

    // A range to the end of the unit.
    let (inside, before) = (begin(), begin());
    write(&inside, put(b"zz"));
    write(&before, put(b"w"));
    let over = session.begin();
    write(&over, range(b"x", None));
    assert_eq!(over.commit(), Ok(Committed::Published(6)));
    assert_eq!(inside.commit(), Err(WriterError::Conflict));
    assert_eq!(before.commit(), Ok(Committed::Published(7)));
}

/// A transaction that a commit has met reads its own writes by prefix
/// and key: under a key that both wrote the node that it put itself,
/// under a key that it removed no node, and under a key that it did
/// not write the node that is committed. Its commit is refused.
#[test]
fn a_transaction_that_a_commit_met_reads_its_own_writes_by_prefix_and_key() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let mine = [put(b"k", &[1; 32], ValuePut::Value(b"mine"), None)];
    let gone: [&[u8]; 1] = [b"g"];
    apply(&txn, &pages, &[], &[merk(X, &mine, &gone)], &[]).expect("a put and a removal");
    let own = txn.noted(X, b"k");
    assert!(matches!(own, Ok(Some(Some(_)))), "{own:?}");
    assert_eq!(txn.noted(X, b"g"), Ok(Some(None)));

    let other = session.begin();
    let theirs = [
        put(b"k", &[2; 32], ValuePut::Value(b"theirs"), None),
        put(b"l", &[2; 32], ValuePut::Value(b"theirs"), None),
    ];
    apply(&other, &pages, &[], &[merk(X, &theirs, &[])], &[]).expect("puts beside it");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    let committed = session.begin();
    assert_eq!(txn.noted(X, b"k"), own);
    assert_ne!(txn.noted(X, b"k"), committed.noted(X, b"k"));
    assert_eq!(txn.noted(X, b"g"), Ok(Some(None)));
    let beside = txn.noted(X, b"l");
    assert!(matches!(beside, Ok(Some(Some(_)))), "{beside:?}");
    assert_eq!(beside, committed.noted(X, b"l"));
    assert_eq!(txn.commit(), Err(WriterError::Conflict));
}

/// A move names the read of the node that hosts its tree, and is dated
/// at it. A batch whose handles read before a commit from outside is
/// applied after that commit: the move is made where the commit did
/// not write the node, and the batch is refused by name, with nothing
/// taken, where it did.
#[test]
fn a_move_is_dated_at_the_read_of_its_host_across_a_commit_from_outside() {
    let ended = |writes_the_host: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let first = session.begin();
        make(&first, &pages, 1, false);
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        let read = txn.stamp();

        let other = session.begin();
        let again = [element(b"e", &TO_P)];
        let record = [RecordWrite::put(Column::Aux, X, b"a", b"v")];
        let beside = match writes_the_host {
            true => apply(&other, &pages, &[], &[merk(X, &again, &[])], &[]),
            false => apply(&other, &pages, &[], &[], &record),
        };
        beside.expect("a write beside the transaction");
        assert_eq!(other.commit(), Ok(Committed::Published(2)));

        let host = [element(b"k", &TO_T)];
        let gone: [&[u8]; 1] = [b"e"];
        let batch = Batch {
            subtrees: &[moving(P, Some(cell(1)), &[])],
            merks: &[merk(X, &host, &gone)],
            records: &[],
        };
        let applied = txn.apply(&batch, &Staged::at(read), &pages);
        (applied.map(drop), txn.is_empty(), txn.commit())
    };
    assert_eq!(ended(false), (Ok(()), false, Ok(Committed::Published(3))));
    let taken = BatchError::ValueTaken { subtree: X };
    let refused = Err(WriterError::Batch(taken));
    assert_eq!(ended(true), (refused, true, Ok(Committed::Empty)));
}
