//! What a batch says its writer found of a subtree, held where the
//! batch is applied and at the commit (`transactions.md` CV9a): the
//! cases of the engine's own tests of them
//! (`crate::txn::tests::looks`), as far as this writer reaches.
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use lignin_tree::node::NodeHandle;

use super::{cell, put, Asked, Pages, X, Y, Z};
use crate::txn::Unit;
use crate::{
    txn::{
        Batch, BatchError, Column, Differs, HostName, HostNode, HostPut, Hosted, MerkWrite,
        NodePut, RecordWrite, RootPut, Subtree, SubtreeWrite, ValuePut,
    },
    writer::{Committed, Entered, Session, Staged, Txn, WriterError},
};

pub(super) fn pages() -> Pages {
    let mut pages = Pages::default();
    pages.cell(1, b"h", b"tree", None);
    pages.cell(2, b"g", b"item", None);
    pages
}

fn node(subtree: Subtree, key: &'static [u8]) -> HostNode<'static> {
    HostNode { subtree, key }
}

pub(super) fn host(key: &'static [u8], position: u8) -> Option<HostPut<'static>> {
    Some(HostPut {
        subtree: X,
        key,
        position,
    })
}

pub(super) fn merk<'a>(
    subtree: Subtree,
    nodes: &'a [NodePut<'a>],
    removed: &'a [&'a [u8]],
) -> MerkWrite<'a> {
    MerkWrite {
        subtree,
        nodes,
        removed,
        root: RootPut::Keep,
        anchored: false,
        whole: false,
    }
}

/// Applies the subtree writes, the change sets and the records as one
/// batch whose handles saw the transaction as it is.
pub(super) fn apply(
    txn: &Txn<'_>,
    pages: &Pages,
    subtrees: &[SubtreeWrite<'_>],
    merks: &[MerkWrite<'_>],
    records: &[RecordWrite<'_>],
) -> Result<(), WriterError> {
    let batch = Batch {
        records,
        merks,
        subtrees,
    };
    let staged = Staged::at(txn.stamp());
    txn.apply(&batch, &staged, pages).map(drop)
}

fn refusal(refused: Result<impl std::fmt::Debug, WriterError>) -> BatchError {
    match refused {
        Err(WriterError::Batch(refused)) => refused,
        other => panic!("a batch error: {other:?}"),
    }
}

/// Whether the transaction has a subtree entered under `subtree`.
pub(super) fn entered(txn: &Txn<'_>, pages: &Pages, subtree: Subtree) -> bool {
    match txn.entry(&Asked(pages), subtree).unwrap() {
        Entered::Pages => pages.entered(subtree).is_some(),
        Entered::Nothing => false,
        Entered::This { .. } => true,
    }
}

/// A drop of a subtree if it is entered takes the subtree where it
/// hangs under the node the drop names, and is nothing elsewhere: no
/// refusal, and no write. A transaction whose drops took nothing commits
/// nothing.
#[test]
fn a_drop_if_entered_takes_what_hangs_under_the_node_it_names_and_refuses_nothing() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let drop_if = |subtree, host| SubtreeWrite::DropIfEntered { subtree, host };
    for nothing in [
        drop_if(Z, node(X, b"g")),
        drop_if(Z, node(Y, b"h")),
        drop_if(Y, node(X, b"h")),
        // A subtree that is entered with no host hangs under no node.
        drop_if(X, node(X, b"h")),
    ] {
        apply(&txn, &pages, &[nothing], &[], &[]).expect("nothing is refused");
        assert!(entered(&txn, &pages, Z));
        assert!(entered(&txn, &pages, X));
    }
    assert!(txn.is_empty());
    assert_eq!(txn.commit(), Ok(Committed::Empty));

    // The drop with the removal of its node.
    let taken = [drop_if(Z, node(X, b"h"))];
    apply(&txn, &pages, &taken, &[merk(X, &[], &[b"h"])], &[]).expect("the subtree leaves");
    assert!(!entered(&txn, &pages, Z));
    let written = [put(b"k", &[1; 32], ValuePut::Value(b"v"), None)];
    let refused = apply(&txn, &pages, &[], &[merk(Z, &written, &[])], &[]);
    assert_eq!(refusal(refused), BatchError::NotEntered { subtree: Z });
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let reader = session.begin();
    assert!(!entered(&reader, &pages, Z));
}

/// A transaction removes a node and drops, if it is entered, the subtree
/// that would hang under it: nothing does. A commit beside it enters
/// that subtree under the node, with no key in common. The commit of
/// the remover is refused, as a conflict, and leaves it as it was; once
/// the subtree has left again, it commits.
#[test]
fn a_subtree_that_a_commit_enters_under_a_removed_node_is_a_conflict_for_the_remover() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let remover = session.begin();
    let drop_if = [SubtreeWrite::DropIfEntered {
        subtree: Y,
        host: node(X, b"g"),
    }];
    apply(&remover, &pages, &drop_if, &[merk(X, &[], &[b"g"])], &[])
        .expect("nothing hangs under the node");

    let enterer = session.begin();
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: host(b"g", 0),
    }];
    let record = [RecordWrite::put(Column::Aux, Y, b"k", b"v")];
    apply(&enterer, &pages, &enter, &[], &record).expect("the subtree is entered");
    assert_eq!(enterer.commit(), Ok(Committed::Published(1)));

    // No write of the remover was met: it reads what the commit left.
    assert!(entered(&remover, &pages, Y));
    let refused = remover.commit();
    assert!(
        matches!(&refused, Err(error) if error.is_conflict()),
        "{refused:?}"
    );
    assert_eq!(refusal(refused), BatchError::EnteredSince { subtree: Y });
    assert!(!remover.is_empty(), "the transaction is as it was");

    // The subtree leaves again.
    let other = session.begin();
    apply(
        &other,
        &pages,
        &[SubtreeWrite::Drop { subtree: Y }],
        &[],
        &[],
    )
    .expect("a drop");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));
    assert_eq!(remover.commit(), Ok(Committed::Published(3)));
}

/// A transaction drops the subtree that is committed under a node,
/// finds nothing under that node and under another, and then enters a
/// subtree under each itself. Its commit is taken: what it entered
/// after it looked is no subtree that was entered since, and neither is
/// the committed one that it had taken before it looked. Where its
/// writes are laid out in their order, the batch that looked finds
/// nothing under either node.
#[test]
fn a_subtree_that_the_transaction_enters_after_it_looked_is_not_entered_since() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let dropped = [SubtreeWrite::Drop { subtree: Z }];
    apply(&txn, &pages, &dropped, &[], &[]).expect("a drop");
    let drop_if = |subtree, key| SubtreeWrite::DropIfEntered {
        subtree,
        host: node(X, key),
    };
    let looks = [drop_if(Z, b"h"), drop_if(Y, b"g")];
    apply(&txn, &pages, &looks, &[], &[]).expect("nothing hangs under either node");
    assert!(!entered(&txn, &pages, Z) && !entered(&txn, &pages, Y));

    let enter = |subtree, key| SubtreeWrite::EnterIfAbsent {
        subtree,
        tree_type: &[0],
        host: host(key, 0),
    };
    let records = [
        RecordWrite::put(Column::Aux, Y, b"k", b"v"),
        RecordWrite::put(Column::Aux, Z, b"k", b"v"),
    ];
    let enters = [enter(Y, b"g"), enter(Z, b"h")];
    apply(&txn, &pages, &enters, &[], &records).expect("both are entered");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let reader = session.begin();
    assert!(entered(&reader, &pages, Y) && entered(&reader, &pages, Z));
}

/// A batch that says a subtree is not entered under a node is refused
/// where it is, before anything of it is taken, and so is the commit
/// where a commit beside the transaction entered it there since.
#[test]
fn a_subtree_that_a_batch_states_as_not_under_a_node_refuses_the_batch_where_it_is() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let not_under = |subtree, key| SubtreeWrite::NotUnder {
        subtree,
        host: node(X, key),
    };
    let record = [RecordWrite::put(Column::Aux, X, b"k", b"v")];
    let refused = apply(&txn, &pages, &[not_under(Z, b"h")], &[], &record);
    assert!(matches!(&refused, Err(error) if error.is_conflict()));
    assert_eq!(refusal(refused), BatchError::EnteredSince { subtree: Z });
    assert!(txn.is_empty(), "nothing of the batch is taken");

    // Under another node, and of a subtree that is not entered, it is
    // so: the batch is taken.
    apply(&txn, &pages, &[not_under(Z, b"g")], &[], &record).expect("it hangs elsewhere");
    apply(&txn, &pages, &[not_under(Y, b"g")], &[], &[]).expect("nothing is entered");

    // A commit beside it enters the subtree under that node.
    let enterer = session.begin();
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: host(b"g", 0),
    }];
    apply(&enterer, &pages, &enter, &[], &[]).expect("the subtree is entered");
    assert_eq!(enterer.commit(), Ok(Committed::Published(1)));
    let refused = txn.commit();
    assert_eq!(refusal(refused), BatchError::EnteredSince { subtree: Y });
    assert!(!txn.is_empty(), "the transaction is as it was");
}

/// A drop under a node is the drop where the subtree hangs under that
/// node, and is refused where it hangs under another, under none, or is
/// not entered. One that names the read of its node is dated at it: a
/// commit that wrote the node since is a conflict for the drop.
#[test]
fn a_drop_under_a_node_is_held_to_the_node_and_dated_at_its_read() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let drop_under = |subtree, host, read: Option<NodeHandle>| SubtreeWrite::DropUnder {
        subtree,
        host,
        read,
    };
    let refused = apply(
        &txn,
        &pages,
        &[drop_under(Y, node(X, b"h"), None)],
        &[],
        &[],
    );
    assert_eq!(refusal(refused), BatchError::NotEntered { subtree: Y });
    for (subtree, under) in [(Z, node(X, b"g")), (Z, node(Y, b"h")), (X, node(X, b"h"))] {
        let refused = apply(&txn, &pages, &[drop_under(subtree, under, None)], &[], &[]);
        assert_eq!(refusal(refused), BatchError::HungOtherwise { subtree });
    }
    assert!(txn.is_empty());

    // The handles of a batch read the node; a commit writes it; the
    // batch is applied.
    let stamp = txn.stamp();
    let other = session.begin();
    let written = [put(
        b"h",
        &[5; 32],
        ValuePut::Value(b"other"),
        Some(cell(1)),
    )];
    apply(&other, &pages, &[], &[merk(X, &written, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    let dated = [drop_under(Z, node(X, b"h"), Some(cell(1)))];
    let batch = Batch {
        subtrees: &dated,
        ..Batch::default()
    };
    let refused = txn.apply(&batch, &Staged::at(stamp), &pages);
    assert!(matches!(&refused, Err(error) if error.is_conflict()));
    assert_eq!(refusal(refused), BatchError::ValueTaken { subtree: Z });
    assert!(entered(&txn, &pages, Z));

    // Read again, it is the drop; and so is one that names no read.
    apply(&txn, &pages, &dated, &[], &[]).expect("the subtree leaves");
    assert!(!entered(&txn, &pages, Z));
    txn.rollback().expect("no scope is open");
    let undated = [drop_under(Z, node(X, b"h"), None)];
    let batch = Batch {
        subtrees: &undated,
        ..Batch::default()
    };
    (txn.apply(&batch, &Staged::at(stamp), &pages)).expect("a drop that is not dated");
    assert!(!entered(&txn, &pages, Z));
}

/// What a batch removes under a subtree if it is entered is a write of
/// its keys where the subtree is not entered, and nothing else: no
/// refusal, and a commit that writes one of the keys afterwards meets
/// it. A batch that puts under such a subtree is refused.
#[test]
fn what_is_removed_if_entered_is_a_write_of_its_keys_where_the_subtree_is_not_entered() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let removing = [SubtreeWrite::RemoveIfEntered { subtree: Y }];
    let record = [RecordWrite::delete(Column::Aux, Y, b"k")];
    apply(&txn, &pages, &removing, &[merk(Y, &[], &[b"n"])], &record).expect("no refusal");
    assert!(!txn.is_empty());
    assert!(!entered(&txn, &pages, Y));

    let written = [put(b"n", &[1; 32], ValuePut::Value(b"v"), None)];
    let refused = apply(&txn, &pages, &removing, &[merk(Y, &written, &[])], &[]);
    assert_eq!(refusal(refused), BatchError::IfEntered { subtree: Y });
    let puts = [RecordWrite::put(Column::Aux, Y, b"k", b"v")];
    let refused = apply(&txn, &pages, &removing, &[], &puts);
    assert_eq!(refusal(refused), BatchError::IfEntered { subtree: Y });

    // A commit enters the subtree and puts the node.
    let other = session.begin();
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    apply(&other, &pages, &enter, &[merk(Y, &written, &[])], &[]).expect("the node is put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(txn.commit(), Err(WriterError::Conflict));

    // Where the subtree is entered, the removals are removals.
    let record = [RecordWrite::delete(Column::Aux, Y, b"k")];
    apply(&txn, &pages, &removing, &[merk(Y, &[], &[b"n"])], &record).expect("removed");
    assert_eq!(txn.noted(Y, b"n").unwrap(), Some(None));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    assert_eq!(session.begin().noted(Y, b"n").unwrap(), Some(None));
}

/// A subtree that a transaction entered if it was absent is held to its
/// host at the commit: where the Merk of the host has no node under the
/// host's key, the commit is refused, as a conflict, and the
/// transaction is as it was. It commits once the node is there.
#[test]
fn the_host_of_a_subtree_entered_if_absent_is_asked_for_at_the_commit() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let enter = |key| {
        [SubtreeWrite::EnterIfAbsent {
            subtree: Y,
            tree_type: &[0],
            host: host(key, 0),
        }]
    };
    // Under a key that never held a node.
    let txn = session.begin();
    apply(&txn, &pages, &enter(b"q"), &[], &[]).expect("the subtree is entered");
    assert!(entered(&txn, &pages, Y));
    let refused = txn.commit();
    assert!(matches!(&refused, Err(error) if error.is_conflict()));
    assert_eq!(refusal(refused), BatchError::HostAbsent { subtree: Y });
    assert!(entered(&txn, &pages, Y), "the transaction is as it was");
    let node = [put(b"q", &[1; 32], ValuePut::Value(b"tree"), None)];
    apply(&txn, &pages, &[], &[merk(X, &node, &[])], &[]).expect("the host is put");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    // Under a node of the pages that a commit beside it removes.
    let txn = session.begin();
    apply(&txn, &pages, &[SubtreeWrite::Drop { subtree: Y }], &[], &[]).expect("a drop");
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    let txn = session.begin();
    apply(&txn, &pages, &enter(b"g"), &[], &[]).expect("the subtree is entered");
    let other = session.begin();
    apply(&other, &pages, &[], &[merk(X, &[], &[b"g"])], &[]).expect("the node is removed");
    assert_eq!(other.commit(), Ok(Committed::Published(3)));
    assert_eq!(refusal(txn.commit()), BatchError::HostAbsent { subtree: Y });
    // And under one that stays.
    txn.rollback().expect("no scope is open");
    apply(&txn, &pages, &enter(b"h"), &[], &[]).expect("the subtree is entered");
    assert_eq!(txn.commit(), Ok(Committed::Published(4)));
}

/// An enter of a subtree if it is absent leaves a subtree that is
/// entered as it is, where it has the tree type and the host that the
/// enter states, and is refused where it has another.
#[test]
fn an_enter_if_absent_of_a_subtree_that_is_entered_otherwise_is_refused() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let enter = |tree_type, host| {
        [SubtreeWrite::EnterIfAbsent {
            subtree: Z,
            tree_type,
            host,
        }]
    };
    apply(&txn, &pages, &enter(&[0], host(b"h", 0)), &[], &[]).expect("as it is entered");
    assert!(txn.is_empty());
    let named = |key: &[u8], position| HostName {
        subtree: X,
        key: key.into(),
        position,
    };
    let refused = apply(&txn, &pages, &enter(&[9], host(b"h", 0)), &[], &[]);
    let differs = Box::new(Differs::TreeType {
        entered: [0][..].into(),
        stated: [9][..].into(),
    });
    let subtree = Z;
    assert_eq!(
        refusal(refused),
        BatchError::EnteredOtherwise { subtree, differs }
    );
    for stated in [Some((&b"g"[..], 0)), Some((&b"h"[..], 1)), None] {
        let stated_host = stated.and_then(|(key, position)| match key {
            b"g" => host(b"g", position),
            _ => host(b"h", position),
        });
        let refused = apply(&txn, &pages, &enter(&[0], stated_host), &[], &[]);
        let differs = Box::new(Differs::Host {
            entered: Some(named(b"h", 0)),
            stated: stated.map(|(key, position)| named(key, position)),
        });
        assert_eq!(
            refusal(refused),
            BatchError::EnteredOtherwise { subtree, differs }
        );
    }
    // An enter of it as new is refused.
    let new = [SubtreeWrite::Enter {
        subtree: Z,
        tree_type: &[0],
        host: host(b"h", 0),
    }];
    let refused = apply(&txn, &pages, &new, &[], &[]);
    assert_eq!(refusal(refused), BatchError::Entered { subtree: Z });
    assert!(txn.is_empty());
}

/// The tree type and the host's position of the subtree that the
/// transaction has entered under `subtree`.
fn stated(txn: &Txn<'_>, pages: &Pages, subtree: Subtree) -> Option<(Vec<u8>, Option<u8>)> {
    match txn.entry(&Asked(pages), subtree).unwrap() {
        Entered::Pages => {
            let entry = pages.entered(subtree)?;
            Some((entry.tree_type, entry.host.map(|host| host.position)))
        }
        Entered::Nothing => None,
        Entered::This {
            tree_type, host, ..
        } => Some((tree_type, host.map(|host| host.position))),
    }
}

/// A subtree that is stated anew stays entered, with its Merk, its host
/// and what is below it, and has the tree type and the position that
/// the statement gives it: for the transaction from the statement on,
/// and for everybody from its commit on. One that is not entered is
/// refused, at the batch and at the commit.
#[test]
fn a_subtree_that_is_stated_anew_has_its_new_tree_type_and_keeps_what_it_holds() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let anew = |subtree, tree_type, position| SubtreeWrite::Convert {
        subtree,
        tree_type,
        position,
    };
    let refused = apply(&txn, &pages, &[anew(Y, &[7], None)], &[], &[]);
    assert_eq!(refusal(refused), BatchError::NotEntered { subtree: Y });
    assert_eq!(stated(&txn, &pages, Z), Some((vec![0], Some(0))));
    apply(&txn, &pages, &[anew(Z, &[7], None)], &[], &[]).expect("stated anew");
    assert_eq!(stated(&txn, &pages, Z), Some((vec![7], Some(0))));
    apply(&txn, &pages, &[anew(Z, &[8], Some(3))], &[], &[]).expect("stated anew");
    assert_eq!(stated(&txn, &pages, Z), Some((vec![8], Some(3))));
    // A transaction beside it reads what is committed.
    let other = session.begin();
    assert_eq!(stated(&other, &pages, Z), Some((vec![0], Some(0))));
    // What it writes into the subtree it writes into the same Merk.
    let node = [put(b"k", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &node, &[])], &[]).expect("a put");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert_eq!(stated(&other, &pages, Z), Some((vec![8], Some(3))));
    assert!(matches!(other.noted(Z, b"k"), Ok(Some(Some(_)))));

    // A commit beside it drops the subtree: the statement has nothing to
    // say it of, and its commit is refused.
    apply(&txn, &pages, &[anew(Z, &[9], None)], &[], &[]).expect("stated anew");
    apply(
        &other,
        &pages,
        &[SubtreeWrite::Drop { subtree: Z }],
        &[],
        &[],
    )
    .expect("a drop");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));
    assert_eq!(refusal(txn.commit()), BatchError::NotEntered { subtree: Z });
    txn.rollback().expect("no scope is open");

    // A subtree that the transaction states anew and then drops is
    // dropped; one that it enters afterwards is as it is entered.
    let enter = [SubtreeWrite::Enter {
        subtree: Z,
        tree_type: &[1],
        host: host(b"h", 0),
    }];
    apply(&txn, &pages, &enter, &[], &[]).expect("entered again");
    apply(&txn, &pages, &[anew(Z, &[5], None)], &[], &[]).expect("stated anew");
    apply(&txn, &pages, &[SubtreeWrite::Drop { subtree: Z }], &[], &[]).expect("a drop");
    assert_eq!(stated(&txn, &pages, Z), None);
    apply(&txn, &pages, &enter, &[], &[]).expect("entered again");
    assert_eq!(stated(&txn, &pages, Z), Some((vec![1], Some(0))));
    assert_eq!(txn.commit(), Ok(Committed::Published(3)));
    assert_eq!(stated(&other, &pages, Z), Some((vec![1], Some(0))));
}

/// The flat record under `key` of `unit` as `txn` reads it.
fn flat(txn: &Txn<'_>, pages: &Pages, unit: Unit, key: &[u8]) -> Option<Vec<u8>> {
    match pages.flat_in(txn, unit, key) {
        Some(held) => held.map(|value| value.to_vec()),
        None => pages.flat.get(&(unit, key.to_vec())).cloned(),
    }
}

/// The removal of a range of flat records removes what the pages have
/// in the range, what a commit wrote there, and what the transaction
/// wrote there itself, a put of the same batch that stands before it
/// among them. A put that stands after it stays. Nothing outside the
/// range, and nothing of another column, is touched.
#[test]
fn the_removal_of_a_range_removes_what_is_committed_and_what_was_written_in_it() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let unit = Unit::new(Column::Aux, X);
    let meta = Unit::new(Column::Meta, X);
    for key in [&b"a"[..], b"b", b"c", b"d"] {
        pages
            .flat
            .insert((unit, key.to_vec()), b"of the pages".to_vec());
    }
    pages
        .flat
        .insert((meta, b"c".to_vec()), b"another column".to_vec());
    let put = |key, value| RecordWrite::put(Column::Aux, X, key, value);
    let range = |start, end| RecordWrite::DeleteRange { unit, start, end };

    // A commit writes a record in the range.
    let first = session.begin();
    apply(&first, &pages, &[], &[], &[put(b"bb", b"committed")]).expect("a put");
    assert_eq!(first.commit(), Ok(Committed::Published(1)));

    let txn = session.begin();
    apply(&txn, &pages, &[], &[], &[put(b"c1", b"own")]).expect("a put");
    let batch = [
        put(b"b9", b"before the range"),
        range(b"b", Some(b"d")),
        put(b"c", b"after the range"),
    ];
    apply(&txn, &pages, &[], &[], &batch).expect("the range is removed");
    let read = |txn: &Txn<'_>| {
        let keys = [&b"a"[..], b"b", b"b9", b"bb", b"c", b"c1", b"d"];
        keys.map(|key| flat(txn, &pages, unit, key).is_some())
    };
    assert_eq!(read(&txn), [true, false, false, false, true, false, true]);
    assert_eq!(
        flat(&txn, &pages, unit, b"c"),
        Some(b"after the range".to_vec())
    );
    assert!(flat(&txn, &pages, meta, b"c").is_some());
    // Nothing of it is committed yet.
    let other = session.begin();
    assert_eq!(read(&other), [true, true, false, true, true, false, true]);
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    assert_eq!(read(&other), [true, false, false, false, true, false, true]);

    // To the end of the unit.
    apply(&txn, &pages, &[], &[], &[range(b"c", None)]).expect("the range is removed");
    assert_eq!(read(&txn), [true, false, false, false, false, false, false]);
    assert!(flat(&txn, &pages, meta, b"c").is_some());
}

/// The removal of a range is one entry of the write set: a commit that
/// writes a key in the range afterwards meets it, and a commit that
/// removed a range meets every entry that a transaction made before
/// under a key in it. Outside the range neither meets the other.
#[test]
fn the_removal_of_a_range_and_a_write_in_it_meet() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let unit = Unit::new(Column::Aux, X);
    let put = |key, value| RecordWrite::put(Column::Aux, X, key, value);
    let range = |start, end| RecordWrite::DeleteRange { unit, start, end };
    let write = |txn: &Txn<'_>, record| apply(txn, &pages, &[], &[], &[record]).expect("applied");

    // The range first, then a commit that puts a key in it, and one that
    // puts a key outside it.
    let (ranged, inside, outside) = (session.begin(), session.begin(), session.begin());
    write(&ranged, range(b"b", Some(b"d")));
    write(&outside, put(b"d", b"v"));
    assert_eq!(outside.commit(), Ok(Committed::Published(1)));
    write(&inside, put(b"c", b"v"));
    assert_eq!(inside.commit(), Ok(Committed::Published(2)));
    assert_eq!(ranged.commit(), Err(WriterError::Conflict));

    // A put first, then a commit that removes a range with its key, and
    // one that removes a range beside it.
    let (wrote, beside, over) = (session.begin(), session.begin(), session.begin());
    write(&wrote, put(b"c", b"w"));
    write(&beside, range(b"d", None));
    assert_eq!(beside.commit(), Ok(Committed::Published(3)));
    write(&over, range(b"a", Some(b"cc")));
    assert_eq!(over.commit(), Ok(Committed::Published(4)));
    assert_eq!(wrote.commit(), Err(WriterError::Conflict));

    // Two ranges that share a key meet, and two that share none do not.
    let (one, two, three) = (session.begin(), session.begin(), session.begin());
    write(&one, range(b"a", Some(b"c")));
    write(&two, range(b"b", Some(b"d")));
    write(&three, range(b"x", None));
    assert_eq!(two.commit(), Ok(Committed::Published(5)));
    assert_eq!(three.commit(), Ok(Committed::Published(6)));
    assert_eq!(one.commit(), Err(WriterError::Conflict));
}

/// A move is dated at the read of the node that hosted its subtree, as
/// a kept value is dated at its read: a commit beside the transaction
/// that wrote that node since the read refuses the batch as a conflict,
/// and so does a read that the transaction cannot date. A move that
/// names no read of a node which the transaction did not write is
/// refused, and one of a node that it wrote with a value of its own is
/// taken.
#[test]
fn a_move_is_dated_at_the_read_of_the_node_that_hosted_the_subtree() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let hosted = [Y];
    // The subtree under `Z`, which the node `h` of `X` hosts, goes to
    // `Y` under a new node `k` of `X`.
    let moved = |txn: &Txn<'_>, read: Option<NodeHandle>, stamp: (u64, u64)| {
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
            read,
            below: &[],
        }];
        let nodes = [host];
        let merks = [merk(X, &nodes, &[])];
        let batch = Batch {
            records: &[],
            merks: &merks,
            subtrees: &moves,
        };
        txn.apply(&batch, &Staged::at(stamp), &pages).map(drop)
    };
    let read = Some(cell(1));
    let value_taken = BatchError::ValueTaken { subtree: X };

    // A commit beside writes the node that hosts the subtree, after the
    // mover's read and before its batch.
    let txn = session.begin();
    let stale = txn.stamp();
    let other = session.begin();
    let host = [put(
        b"h",
        &[4; 32],
        ValuePut::Value(b"written"),
        Some(cell(1)),
    )];
    apply(&other, &pages, &[], &[merk(X, &host, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(refusal(moved(&txn, read, stale)), value_taken);
    assert!(entered(&txn, &pages, Z) && !entered(&txn, &pages, Y));
    // From a new read the move is taken.
    moved(&txn, read, txn.stamp()).expect("the subtree is moved");
    assert!(!entered(&txn, &pages, Z) && entered(&txn, &pages, Y));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));

    // No read is named: of a node that the transaction did not write,
    // and of one that it wrote with a value of its own.
    let back = |txn: &Txn<'_>, read: Option<NodeHandle>, stamp: (u64, u64)| {
        let host = NodePut {
            hosted: Hosted::Set(&[Z]),
            ..put(b"h", &[5; 32], ValuePut::Value(b"tree"), None)
        };
        let moves = [SubtreeWrite::Move {
            from: Y,
            to: Z,
            host: HostPut {
                subtree: X,
                key: b"h",
                position: 0,
            },
            read,
            below: &[],
        }];
        let nodes = [host];
        let merks = [merk(X, &nodes, &[])];
        let batch = Batch {
            records: &[],
            merks: &merks,
            subtrees: &moves,
        };
        txn.apply(&batch, &Staged::at(stamp), &pages).map(drop)
    };
    let no_read = BatchError::NoRead { subtree: X };
    assert_eq!(refusal(back(&txn, None, txn.stamp())), no_read);
    let own = [put(b"k", &[6; 32], ValuePut::Value(b"own"), None)];
    apply(&txn, &pages, &[], &[merk(X, &own, &[])], &[]).expect("the host is written");
    back(&txn, None, txn.stamp()).expect("the subtree is moved");
    assert!(entered(&txn, &pages, Z) && !entered(&txn, &pages, Y));
    assert_eq!(txn.commit(), Ok(Committed::Published(3)));

    // A read from before a rollback is one that cannot be dated.
    let old = txn.stamp();
    txn.rollback().expect("no scope is open");
    assert_eq!(refusal(moved(&txn, read, old)), value_taken);
    moved(&txn, read, txn.stamp()).expect("the subtree is moved");
    assert_eq!(txn.commit(), Ok(Committed::Published(4)));
}

/// An enter is judged again at the commit of its transaction, by the
/// first thing the transaction stated of the prefix and whatever it did
/// there afterwards: a subtree that it entered and then dropped, or
/// whose Merk it then cleared, is held against the subtree that a
/// commit beside it entered under the prefix. The writer ends each
/// case as the engine's transaction ends it, which lays its writes out
/// again over that commit.
#[test]
fn an_enter_that_its_transaction_drops_or_clears_is_judged_again_at_the_commit() {
    use crate::txn::tests::enters::entered_then_taken;
    // The subtree `Y`, which nothing has entered, with no host; and
    // beside it: as stated, as another tree, under the node `h` of `X`.
    let ended = |if_absent: bool, clear: bool, beside: u8| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let (mine, other) = (session.begin(), session.begin());
        let first = match if_absent {
            true => SubtreeWrite::EnterIfAbsent {
                subtree: Y,
                tree_type: &[0],
                host: None,
            },
            false => SubtreeWrite::Enter {
                subtree: Y,
                tree_type: &[0],
                host: None,
            },
        };
        apply(&mine, &pages, &[first], &[], &[]).expect("entered");
        let taken = match clear {
            true => SubtreeWrite::Clear { subtree: Y },
            false => SubtreeWrite::Drop { subtree: Y },
        };
        apply(&mine, &pages, &[taken], &[], &[]).expect("taken out");
        let (tree_type, under): (&[u8], _) = match beside {
            0 => (&[0], None),
            1 => (&[1], None),
            _ => (&[0], host(b"h", 1)),
        };
        let beside = [SubtreeWrite::EnterIfAbsent {
            subtree: Y,
            tree_type,
            host: under,
        }];
        apply(&other, &pages, &beside, &[], &[]).expect("entered beside");
        assert_eq!(other.commit(), Ok(Committed::Published(1)));
        let refused = match mine.commit() {
            Ok(Committed::Published(2)) => None,
            Err(WriterError::Batch(refused)) => Some(refused),
            other => panic!("the commit ends as {other:?}"),
        };
        // A commit that is refused leaves the transaction as it was.
        if refused.is_some() {
            assert_eq!(entered(&mine, &pages, Y), clear);
        }
        refused
    };
    // What a refusal is, without the names of the two stores' subtrees
    // and of what each was entered with.
    let kind = |refused: &Option<BatchError>| match refused {
        None => "published",
        Some(BatchError::Entered { .. }) => "entered",
        Some(BatchError::EnteredOtherwise { differs, .. }) => match **differs {
            Differs::TreeType { .. } => "another tree type",
            Differs::Host { .. } => "another host",
        },
        Some(other) => panic!("a refusal of an enter: {other:?}"),
    };
    let mut refusals = 0;
    for if_absent in [true, false] {
        for clear in [false, true] {
            for beside in 0..3 {
                let got = ended(if_absent, clear, beside);
                let wanted = entered_then_taken(if_absent, clear, beside);
                let case = format!("if absent {if_absent}, cleared {clear}, beside {beside}");
                assert_eq!(kind(&got), kind(&wanted), "{case}");
                refusals += usize::from(got.is_some());
            }
        }
    }
    assert_eq!(refusals, 10);
}

/// The subtree `Z`, which the node `h` of `X` hosts, with a node under
/// `q` as its root: stated by a change set of `Z` alone.
#[cfg(debug_assertions)]
fn rooted_alone(txn: &Txn<'_>, pages: &Pages) {
    let nodes = [put(b"q", &[7; 32], ValuePut::Value(b"v"), None)];
    let below = MerkWrite {
        root: RootPut::Set(Some(b"q")),
        ..merk(Z, &nodes, &[])
    };
    apply(txn, pages, &[], &[below], &[]).expect("the Merk is written alone");
}

/// In a debug build, a commit that moved the root of a Merk under an
/// element and wrote no record of the element's node afterwards is
/// caught: the record of the host does not name the root.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "does not name the root of the Merk")]
fn a_commit_that_leaves_a_host_behind_the_root_of_its_merk_is_caught_in_a_debug_build() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    rooted_alone(&txn, &pages);
    let _ = txn.commit();
}

/// A batch enters a subtree under a node and puts that node with
/// nothing said of what it hosts, as a handle that stages its change
/// set as it is does: the record of the node states the Merk and its
/// root all the same. So does the put of a host beside a change set
/// that moves the root of a Merk of the pages. Both commits hold in a
/// debug build.
#[cfg(debug_assertions)]
#[test]
fn a_put_that_says_nothing_of_its_hosts_states_the_merk_under_its_node() {
    use lignin_tree::layer::HostedRoot;

    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let enter = [SubtreeWrite::EnterIfAbsent {
        subtree: Y,
        tree_type: &[0],
        host: host(b"g", 0),
    }];
    let made = [put(b"q", &[7; 32], ValuePut::Value(b"v"), None)];
    let above = [put(b"g", &[8; 32], ValuePut::Value(b"tree"), Some(cell(2)))];
    let merks = [
        merk(X, &above, &[]),
        MerkWrite {
            root: RootPut::Set(Some(b"q")),
            ..merk(Y, &made, &[])
        },
    ];
    apply(&txn, &pages, &enter, &merks, &[]).expect("the subtree is entered and written");
    let named = txn.hosted_root(X, b"g", Y).unwrap();
    assert!(
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    // The Merk of the pages under `h`: its root moves, and the batch
    // puts the node `h` with nothing said of what it hosts.
    let txn = session.begin();
    let made = [put(b"q", &[7; 32], ValuePut::Value(b"v"), None)];
    let above = [put(b"h", &[9; 32], ValuePut::Value(b"tree"), Some(cell(1)))];
    let merks = [
        merk(X, &above, &[]),
        MerkWrite {
            root: RootPut::Set(Some(b"q")),
            ..merk(Z, &made, &[])
        },
    ];
    apply(&txn, &pages, &[], &merks, &[]).expect("the Merk is written with its host");
    let named = txn.hosted_root(X, b"h", Z).unwrap();
    assert!(
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    let later = session.begin();
    let named = later.hosted_root(X, b"h", Z).unwrap();
    assert!(
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
}

/// A write of the host that comes after the root moved states the root,
/// whether or not its batch has a change set of the Merk: the commit
/// then holds. And a session of a caller that leaves hosts behind
/// commits either way.
#[cfg(debug_assertions)]
#[test]
fn a_host_that_is_written_after_the_root_of_its_merk_moved_names_that_root() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    rooted_alone(&txn, &pages);
    assert_eq!(txn.hosted_root(X, b"h", Z).unwrap(), None);
    let host = NodePut {
        hosted: Hosted::Set(&[Z]),
        ..put(
            b"h",
            &[8; 32],
            ValuePut::Value(b"tree again"),
            Some(cell(1)),
        )
    };
    let nodes = [host];
    apply(&txn, &pages, &[], &[merk(X, &nodes, &[])], &[]).expect("the host is written");
    let named = txn.hosted_root(X, b"h", Z).unwrap();
    assert!(
        matches!(&named, Some(lignin_tree::layer::HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    let session = Session::over(3).unwrap().with_hosts_left_behind();
    let txn = session.begin();
    rooted_alone(&txn, &pages);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}
