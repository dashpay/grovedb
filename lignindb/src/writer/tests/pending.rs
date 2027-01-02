//! The pending marks of a transaction (`transactions.md` SC9): no commit
//! while one stands (CM1), and a mark goes with what it was set in.

use super::{
    looks::{apply, merk, pages},
    put, X, Z,
};
use crate::{
    savepoint::SavepointError,
    txn::ValuePut,
    writer::{
        fault::{plant, Fault},
        Committed, Session, WriterError,
    },
};

/// A commit is refused while a mark stands, and the transaction is as
/// it was: once the mark is taken off, its commit publishes what it
/// wrote. With the rule taken out the commit is taken with the mark.
#[test]
fn no_commit_is_taken_while_a_pending_mark_stands() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let made = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    txn.set_pending(X, b"h", true);
    assert!(txn.is_pending(X, b"h"));
    assert!(!txn.is_pending(X, b"g"));
    assert_eq!(txn.commit(), Err(WriterError::NotFinalized));
    assert_eq!(txn.commit(), Err(WriterError::NotFinalized));
    assert!(!txn.is_empty(), "the refused commit took nothing back");
    // A mark that is set twice is one mark, and is taken off once.
    txn.set_pending(X, b"h", true);
    txn.set_pending(X, b"h", false);
    assert!(!txn.is_pending(X, b"h"));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    // A transaction that wrote nothing is refused as well.
    txn.set_pending(X, b"h", true);
    assert_eq!(txn.commit(), Err(WriterError::NotFinalized));
    plant(Some(Fault::MarkLeftAtCommit));
    let taken = txn.commit();
    plant(None);
    assert_eq!(taken, Ok(Committed::Empty));
    // A commit ends the transaction, and its marks with it.
    assert!(!txn.is_pending(X, b"h"));
}

/// A mark goes with the savepoint or the undo scope that it was set
/// in, and one that was taken off there stands again. The rollback of
/// the transaction takes every mark off. With the rule taken out a
/// rewind leaves the marks as they are.
#[test]
fn a_rewind_takes_back_what_was_done_to_the_marks_behind_it() {
    let session = Session::over(3).unwrap();
    let txn = session.begin();
    txn.set_pending(X, b"g", true);
    txn.set_savepoint().unwrap();
    txn.set_pending(X, b"h", true);
    txn.set_pending(X, b"g", false);
    assert!(txn.is_pending(X, b"h") && !txn.is_pending(X, b"g"));
    txn.rollback_to_savepoint().unwrap();
    assert!(!txn.is_pending(X, b"h") && txn.is_pending(X, b"g"));

    txn.begin_undo_scope().unwrap();
    txn.set_pending(X, b"g", false);
    txn.rollback_undo_scope().unwrap();
    assert!(txn.is_pending(X, b"g"));
    txn.begin_undo_scope().unwrap();
    txn.set_pending(X, b"g", false);
    txn.finish_undo_scope().unwrap();
    assert!(!txn.is_pending(X, b"g"));

    // A savepoint that is ended and not rolled back leaves the marks.
    txn.set_savepoint().unwrap();
    txn.set_pending(Z, b"k", true);
    txn.pop_savepoint().unwrap();
    assert!(txn.is_pending(Z, b"k"));
    assert_eq!(
        txn.rollback_to_savepoint(),
        Err(SavepointError::NoSavepoint)
    );
    assert_eq!(txn.commit(), Err(WriterError::NotFinalized));
    txn.rollback().expect("no scope is open");
    assert!(!txn.is_pending(Z, b"k"));
    assert_eq!(txn.commit(), Ok(Committed::Empty));

    txn.set_savepoint().unwrap();
    txn.set_pending(X, b"h", true);
    plant(Some(Fault::RewindKeepsMarks));
    txn.rollback_to_savepoint().unwrap();
    plant(None);
    assert!(txn.is_pending(X, b"h"));
}

/// A mark that is set through a write scope goes with the scope where
/// that is rolled back, and is the transaction's where it is merged: a
/// savepoint of before the scope then takes it back.
#[test]
fn a_mark_goes_with_its_write_scope() {
    let session = Session::over(3).unwrap();
    let txn = session.begin();
    let scope = txn.scope().unwrap();
    scope.txn().set_pending(X, b"h", true);
    scope.rollback();
    assert!(!txn.is_pending(X, b"h"));

    let scope = txn.scope().unwrap();
    scope.txn().set_pending(X, b"h", true);
    scope.merge();
    assert!(txn.is_pending(X, b"h"));
    assert_eq!(txn.commit(), Err(WriterError::NotFinalized));
    // Another scope takes it off: the write that names the roots again.
    let scope = txn.scope().unwrap();
    scope.txn().set_pending(X, b"h", false);
    scope.merge();
    assert_eq!(txn.commit(), Ok(Committed::Empty));

    txn.set_savepoint().unwrap();
    let scope = txn.scope().unwrap();
    scope.txn().set_pending(Z, b"k", true);
    scope.merge();
    assert!(txn.is_pending(Z, b"k"));
    txn.rollback_to_savepoint().unwrap();
    assert!(!txn.is_pending(Z, b"k"));
}
