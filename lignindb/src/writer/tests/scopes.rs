//! The write scopes of a transaction (`transactions.md` section 9):
//! what each claims, what it reads, and how it ends.
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use super::{
    apply as put_in_x, cell,
    looks::{apply, entered, host, merk, pages},
    put, Asked, X, Y, Z,
};
use crate::{
    savepoint::SavepointError,
    txn::{Column, HostNode, HostPut, NodePut, RecordWrite, Subtree, SubtreeWrite, Unit, ValuePut},
    writer::{
        fault::{plant, Fault},
        Committed, Flat, Session, Txn, WriterError,
    },
};

/// A put of a node under `key`.
fn node(key: &'static [u8]) -> [NodePut<'static>; 1] {
    [put(key, &[1; 32], ValuePut::Value(b"v"), None)]
}

/// Whether the handle reads a node that the layer has under `key` of
/// `X`.
fn wrote(through: &Txn<'_>, key: &[u8]) -> bool {
    matches!(through.noted(X, key), Ok(Some(Some(_))))
}

fn overlap<T>(unit: Unit) -> Result<T, WriterError> {
    Err(WriterError::ScopeOverlap(unit))
}

/// Any number of scopes read a unit, and one writes it: a write of a
/// unit that another open scope read or wrote, and a read of one that
/// another wrote, is refused at once, with nothing written and the
/// scope open as before. A read claim becomes a write claim once no
/// other scope holds the unit. The transaction itself reads and writes
/// as a scope that ends with the call.
#[test]
fn a_unit_is_read_by_any_number_of_scopes_and_written_by_one() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let (a, b) = (txn.scope().unwrap(), txn.scope().unwrap());
    let (data, aux) = (Unit::data(X), Unit::new(Column::Aux, X));
    let read = |through: &Txn<'_>| through.noted(X, b"g").map(drop);
    assert_eq!(read(a.txn()), Ok(()));
    assert_eq!(read(b.txn()), Ok(()));
    let write = |through: &Txn<'_>| put_in_x(through, &pages, &node(b"k"), &[]).map(drop);
    assert_eq!(write(a.txn()), overlap(data));
    assert_eq!(write(b.txn()), overlap(data));
    assert_eq!(write(&txn), overlap(data));
    assert!(!wrote(a.txn(), b"k"));
    // A scope that was refused writes another unit, which is its own
    // from there.
    let record = [RecordWrite::put(Column::Aux, X, b"f", b"1")];
    assert_eq!(apply(a.txn(), &pages, &[], &[], &record), Ok(()));
    assert_eq!(apply(b.txn(), &pages, &[], &[], &record), overlap(aux));
    assert_eq!(apply(&txn, &pages, &[], &[], &record), overlap(aux));
    let flat = |through: &Txn<'_>| through.flat(&Asked(&pages), aux, b"f");
    assert!(matches!(flat(a.txn()), Ok(Flat::Held(Some(_)))));
    assert!(matches!(flat(b.txn()), Err(WriterError::ScopeOverlap(unit)) if unit == aux));
    assert!(matches!(flat(&txn), Err(WriterError::ScopeOverlap(unit)) if unit == aux));
    // A unit that scopes only read is read from outside them.
    assert_eq!(read(&txn), Ok(()));
    // The other scope ends: the one that is left writes what both read.
    b.merge();
    assert_eq!(write(a.txn()), Ok(()));
    assert!(wrote(a.txn(), b"k"));
    assert_eq!(read(&txn), overlap(data));
    a.merge();
    assert!(!txn.scopes_open());
    assert!(wrote(&txn, b"k"));
    assert!(matches!(flat(&txn), Ok(Flat::Held(Some(_)))));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}

/// A scope reads what it wrote. Merged, its writes are the
/// transaction's; rolled back, they are gone and the stamp is another;
/// and a scope that is dropped is rolled back. A write of the
/// transaction itself beside an open scope holds nothing afterwards.
#[test]
fn a_scope_ends_by_its_merge_or_its_rollback_and_a_dropped_one_is_rolled_back() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let scope = txn.scope().unwrap();
    put_in_x(scope.txn(), &pages, &node(b"k"), &[]).expect("a put");
    assert!(wrote(scope.txn(), b"k"));
    // The transaction writes another unit beside the scope, and the
    // scope writes that unit after it.
    let record = [RecordWrite::put(Column::Aux, X, b"f", b"1")];
    assert_eq!(apply(&txn, &pages, &[], &[], &record), Ok(()));
    assert_eq!(apply(scope.txn(), &pages, &[], &[], &record), Ok(()));
    scope.merge();
    assert!(wrote(&txn, b"k"));

    let scope = txn.scope().unwrap();
    put_in_x(scope.txn(), &pages, &node(b"j"), &[]).expect("a put");
    put_in_x(scope.txn(), &pages, &[], &[&b"k"[..]]).expect("a removal");
    assert!(wrote(scope.txn(), b"j") && !wrote(scope.txn(), b"k"));
    let stamp = txn.stamp();
    scope.rollback();
    assert!(wrote(&txn, b"k") && !wrote(&txn, b"j"));
    assert_ne!(txn.stamp(), stamp);

    {
        let scope = txn.scope().unwrap();
        put_in_x(scope.txn(), &pages, &node(b"i"), &[]).expect("a put");
        assert!(txn.scopes_open());
    }
    assert!(!txn.scopes_open());
    assert!(!wrote(&txn, b"i"));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let after = session.begin();
    assert!(wrote(&after, b"k") && !wrote(&after, b"j") && !wrote(&after, b"i"));
}

/// The savepoints of a transaction, its undo scopes, its commit and its
/// rollback need every write scope closed: each is refused while one
/// is open, with nothing changed and nothing poisoned, and through a
/// scope. What a scope wrote that merged inside an undo scope goes with
/// that undo scope.
#[test]
fn the_marks_the_commit_and_the_rollback_need_every_scope_closed() {
    use SavepointError::ScopesOpen;
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    txn.begin_undo_scope().unwrap();
    let scope = txn.scope().unwrap();
    for through in [&txn, scope.txn()] {
        // A savepoint inside the undo scope would poison.
        assert_eq!(through.set_savepoint(), Err(ScopesOpen));
        assert_eq!(through.rollback_to_savepoint(), Err(ScopesOpen));
        assert_eq!(through.pop_savepoint(), Err(ScopesOpen));
        assert_eq!(through.begin_undo_scope(), Err(ScopesOpen));
        assert_eq!(through.finish_undo_scope(), Err(ScopesOpen));
        assert_eq!(through.rollback_undo_scope(), Err(ScopesOpen));
        assert_eq!(through.commit(), Err(WriterError::ScopesOpen));
        assert_eq!(through.rollback(), Err(WriterError::ScopesOpen));
    }
    assert!(matches!(scope.txn().scope(), Err(WriterError::ScopesOpen)));
    assert!(!txn.is_poisoned());
    assert_eq!(txn.undo_scope_depth(), 1);
    put_in_x(scope.txn(), &pages, &node(b"k"), &[]).expect("a put");
    scope.merge();
    assert!(wrote(&txn, b"k"));
    assert_eq!(txn.rollback_undo_scope(), Ok(()));
    assert!(!wrote(&txn, b"k"));
    // A poisoned transaction opens no scope.
    txn.begin_undo_scope().unwrap();
    assert_eq!(txn.set_savepoint(), Err(SavepointError::Poisoned));
    assert!(matches!(txn.scope(), Err(WriterError::Poisoned)));
}

/// What a merged scope wrote is on the transaction's undo list: a
/// rollback to a savepoint that was set before the scope takes it back.
/// With the rule taken out it stays.
#[test]
fn what_a_merged_scope_wrote_goes_with_a_savepoint_that_was_set_before_it() {
    let left = |fault: Option<Fault>| {
        plant(fault);
        let session = Session::over(3).unwrap();
        let pages = pages();
        let txn = session.begin();
        txn.set_savepoint().unwrap();
        let scope = txn.scope().unwrap();
        put_in_x(scope.txn(), &pages, &node(b"k"), &[]).expect("a put");
        let record = [RecordWrite::put(Column::Aux, X, b"f", b"1")];
        apply(scope.txn(), &pages, &[], &[], &record).expect("a record");
        scope.merge();
        txn.rollback_to_savepoint().unwrap();
        let aux = Unit::new(Column::Aux, X);
        let left = (wrote(&txn, b"k"), pages.flat_in(&txn, aux, b"f").is_some());
        plant(None);
        left
    };
    assert_eq!(left(None), (false, false));
    assert_eq!(left(Some(Fault::MergeForgetsItsWrites)), (true, true));
}

/// Two scopes write in turn, each takes something out as a whole, and
/// one is rolled back: its own writes go, among them what it took out,
/// and those of the other stay, whichever of the two wrote last. What
/// stays is the transaction's: a commit beside it that writes under
/// what it took out meets it, and one that writes under what the other
/// scope had taken out does not.
#[test]
fn a_scope_that_is_rolled_back_takes_back_its_own_writes_among_those_of_another() {
    for (drop_goes, under_the_drop) in [(true, true), (true, false), (false, true), (false, false)]
    {
        let session = Session::over(3).unwrap();
        let mut pages = pages();
        let aux = Unit::new(Column::Aux, X);
        pages
            .flat
            .insert((aux, b"b".to_vec()), b"of the pages".to_vec());
        let txn = session.begin();
        let (a, b) = (txn.scope().unwrap(), txn.scope().unwrap());
        let put = |key, value| [RecordWrite::put(Column::Aux, X, key, value)];
        let range = [RecordWrite::DeleteRange {
            unit: aux,
            start: b"b",
            end: None,
        }];
        // The first scope writes nodes of `X` and drops `Z`; the second
        // writes flat records of `X` and removes a range of them.
        put_in_x(a.txn(), &pages, &node(b"k"), &[]).expect("a put");
        apply(b.txn(), &pages, &[], &[], &put(b"a", b"1")).expect("a record");
        apply(
            a.txn(),
            &pages,
            &[SubtreeWrite::Drop { subtree: Z }],
            &[],
            &[],
        )
        .expect("a drop");
        apply(b.txn(), &pages, &[], &[], &range).expect("a range");
        put_in_x(a.txn(), &pages, &node(b"j"), &[]).expect("a put");
        assert!(!entered(a.txn(), &pages, Z));
        assert_eq!(pages.flat_in(b.txn(), aux, b"b"), Some(None));
        match drop_goes {
            true => (a.rollback(), b.merge()),
            false => (b.rollback(), a.merge()),
        };
        assert_eq!(entered(&txn, &pages, Z), drop_goes);
        assert_eq!(wrote(&txn, b"k") && wrote(&txn, b"j"), !drop_goes);
        assert_eq!(pages.flat_in(&txn, aux, b"a").is_some(), drop_goes);
        assert_eq!(pages.flat_in(&txn, aux, b"b") == Some(None), drop_goes);
        // A commit beside it: a flat record under `Z`, or one in the
        // range.
        let other = session.begin();
        let beside = match under_the_drop {
            true => [RecordWrite::put(Column::Aux, Z, b"c", b"2")],
            false => put(b"c", b"2"),
        };
        apply(&other, &pages, &[], &[], &beside).expect("a record");
        assert_eq!(other.commit(), Ok(Committed::Published(1)));
        let met = drop_goes != under_the_drop;
        let wanted = match met {
            true => Err(WriterError::Conflict),
            false => Ok(Committed::Published(2)),
        };
        assert_eq!(txn.commit(), wanted, "{drop_goes} {under_the_drop}");
    }
}

/// A scope that drops a subtree holds everything below it. What is
/// below is refused to every other scope, and to the transaction
/// itself, and is not read as nothing: a read, a write, and an enter
/// under a node there. And a scope that holds a unit below a subtree
/// keeps every other scope from dropping that subtree.
#[test]
fn what_is_below_a_subtree_that_an_open_scope_took_out_is_refused_and_not_read_as_nothing() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    // `Y` under the node `q` of `Z`, entered before any scope.
    let under = |subtree, key| {
        Some(HostPut {
            subtree,
            key,
            position: 0,
        })
    };
    let host = [put(b"q", &[2; 32], ValuePut::Value(b"tree"), None)];
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: under(Z, b"q"),
    }];
    apply(&txn, &pages, &enter, &[merk(Z, &host, &[])], &[]).expect("entered");
    let drop_z = [SubtreeWrite::Drop { subtree: Z }];
    let (a, b) = (txn.scope().unwrap(), txn.scope().unwrap());
    apply(a.txn(), &pages, &drop_z, &[], &[]).expect("a drop");
    let above = Unit::data(Z);
    let read = |through: &Txn<'_>| through.noted(Y, b"n").map(drop);
    assert_eq!(read(b.txn()), overlap(above));
    assert_eq!(read(&txn), overlap(above));
    assert!(matches!(
        txn.entry(&Asked(&pages), Y),
        Err(WriterError::ScopeOverlap(unit)) if unit == above
    ));
    let record = [RecordWrite::put(Column::Aux, Y, b"f", b"1")];
    assert_eq!(apply(b.txn(), &pages, &[], &[], &record), overlap(above));
    let lower = Subtree::new([10; 32]);
    let enter = [SubtreeWrite::Enter {
        subtree: lower,
        tree_type: &[0],
        host: under(Y, b"n"),
    }];
    assert_eq!(apply(b.txn(), &pages, &enter, &[], &[]), overlap(above));
    // `X` is not below `Z`.
    put_in_x(b.txn(), &pages, &node(b"k"), &[]).expect("a put");
    a.rollback();
    assert_eq!(read(b.txn()), Ok(()));
    let c = txn.scope().unwrap();
    assert_eq!(
        apply(c.txn(), &pages, &drop_z, &[], &[]),
        overlap(Unit::data(Y))
    );
    b.merge();
    assert_eq!(apply(c.txn(), &pages, &drop_z, &[], &[]), Ok(()));
    c.merge();
    assert!(!entered(&txn, &pages, Y) && !entered(&txn, &pages, Z));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}

/// A batch that says a subtree is not under a node reads the entry of
/// the subtree. A scope that says so while another open scope of the
/// transaction has entered the subtree is refused by the claim (SC2):
/// what it says is not judged on an enter that the other scope can
/// still take back. Once that scope has taken it back, the statement
/// is taken.
#[test]
fn a_subtree_that_is_stated_as_not_under_a_node_is_claimed_as_read() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let (stating, entering) = (txn.scope().unwrap(), txn.scope().unwrap());
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: host(b"g", 0),
    }];
    let record = [RecordWrite::put(Column::Aux, Y, b"k", b"v")];
    apply(entering.txn(), &pages, &enter, &[], &record).expect("the subtree is entered");
    let stated = [SubtreeWrite::NotUnder {
        subtree: Y,
        host: HostNode {
            subtree: X,
            key: b"g",
        },
    }];
    let refused = apply(stating.txn(), &pages, &stated, &[], &[]);
    assert_eq!(refused, overlap(Unit::data(Y)));
    entering.rollback();
    assert_eq!(apply(stating.txn(), &pages, &stated, &[], &[]), Ok(()));
    stating.merge();
    assert!(!entered(&txn, &pages, Y));
}

/// A dated drop reads the node it names. A scope that states one while
/// another open scope of the transaction has written the Merk of that
/// node is refused by the claim (SC2): the date is not taken from a
/// write that the other scope can still take back. A drop under the
/// node that names no read claims none, and is taken.
#[test]
fn a_dated_drop_claims_a_read_of_the_merk_that_its_node_is_in() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let writer = txn.scope().unwrap();
    let again = [put(
        b"h",
        &[5; 32],
        ValuePut::Value(b"written again"),
        Some(cell(1)),
    )];
    apply(writer.txn(), &pages, &[], &[merk(X, &again, &[])], &[])
        .expect("the node is written through a scope");
    let beside = txn.scope().unwrap();
    let drop_under = |read| {
        [SubtreeWrite::DropUnder {
            subtree: Z,
            host: HostNode {
                subtree: X,
                key: b"h",
            },
            read,
        }]
    };
    let refused = apply(
        beside.txn(),
        &pages,
        &drop_under(Some(cell(1).carried())),
        &[],
        &[],
    );
    assert_eq!(refused, overlap(Unit::data(X)));
    assert_eq!(
        apply(beside.txn(), &pages, &drop_under(None), &[], &[]),
        Ok(())
    );
    assert!(!entered(beside.txn(), &pages, Z));
    beside.rollback();
    writer.rollback();
    assert!(entered(&txn, &pages, Z));
}
