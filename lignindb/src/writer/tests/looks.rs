//! What a batch says its writer found of a subtree, held where the
//! batch is applied and at the commit (`transactions.md` CV9a): the
//! cases of the engine's own tests of them
//! (`crate::txn::tests::looks`), as far as this writer reaches.
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use std::sync::atomic::Ordering;

use lignin_tree::layer::{Entry, Handle, HostedRoot};

use super::{cell, put, Asked, Pages, X, Y, Z};
use crate::txn::Unit;
use crate::{
    txn::{
        Batch, BatchError, Column, Differs, HostName, HostNode, HostPut, Hosted, MerkWrite,
        NodePut, RecordWrite, RootPut, Subtree, SubtreeWrite, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Committed, Entered, Session, Staged, Txn, WriterError,
    },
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
    let drop_under = |subtree, host, read: Option<Handle>| SubtreeWrite::DropUnder {
        subtree,
        host,
        read: read.map(Handle::carried),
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

/// A removal under a subtree if it is entered says nothing of what the
/// data column of the subtree holds. With nothing entered under the
/// prefix, such a delete of a key of the data column, and such a
/// removal of a range of it, is taken and holds nothing of the subtree:
/// a later batch enters the subtree and puts a node there. The same
/// delete with no such statement is refused, since nothing is entered.
///
/// The engine's case also holds a change set against a flat record in
/// the data column (`BatchError::NotMerk`). This writer does not hold
/// the data column of a subtree to nodes or to flat records
/// (`transactions.md` ST1), so that half has no counterpart here.
#[test]
fn a_removal_if_entered_leaves_what_the_data_column_holds_as_it_was() {
    let pages = pages();
    let unit = Unit::data(Y);
    for range in [false, true] {
        let session = Session::over(3).unwrap();
        let txn = session.begin();
        let removal = match range {
            false => RecordWrite::delete(Column::Data, Y, b"x"),
            true => RecordWrite::DeleteRange {
                unit,
                start: b"a",
                end: Some(&b"z"[..]),
            },
        };
        let refused = apply(&txn, &pages, &[], &[], &[removal]);
        let subtree = Y;
        assert_eq!(
            refusal(refused),
            BatchError::NotEntered { subtree },
            "range: {range}"
        );
        assert!(txn.is_empty(), "range: {range}");
        let removing = [SubtreeWrite::RemoveIfEntered { subtree: Y }];
        apply(&txn, &pages, &removing, &[], &[removal]).expect("the delete is taken");
        assert!(!entered(&txn, &pages, Y), "range: {range}");
        let enter = [SubtreeWrite::Enter {
            subtree: Y,
            tree_type: &[0],
            host: None,
        }];
        let node = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
        let made = MerkWrite {
            root: RootPut::Set(Some(b"n")),
            ..merk(Y, &node, &[])
        };
        let applied = apply(&txn, &pages, &enter, &[made], &[]);
        applied.unwrap_or_else(|refused| panic!("range: {range}: {refused:?}"));
        assert!(matches!(txn.noted(Y, b"n"), Ok(Some(Some(_)))));
        assert_eq!(txn.commit(), Ok(Committed::Published(1)), "range: {range}");
    }
}

/// A drop of a subtree if it is entered that is below a Merk which its
/// batch takes with what is below it goes with that one, and is no
/// second drop of it: below another such drop that finds its subtree,
/// and below a plain drop, where a second plain drop is refused.
#[test]
fn a_drop_if_entered_below_a_merk_that_its_batch_takes_goes_with_that_one() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    // `Y` under the node `one` of `Z`, with a record. The root of `Z`
    // moves, so its host is written with it.
    let txn = session.begin();
    let below = [Y];
    let one = [NodePut {
        hosted: Hosted::Set(&below),
        ..put(b"one", &[9; 32], ValuePut::Value(b"tree"), None)
    }];
    let above = [put(b"h", &[8; 32], ValuePut::Value(b"tree"), Some(cell(1)))];
    let merks = [
        merk(X, &above, &[]),
        MerkWrite {
            root: RootPut::Set(Some(b"one")),
            ..merk(Z, &one, &[])
        },
    ];
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: Some(HostPut {
            subtree: Z,
            key: b"one",
            position: 0,
        }),
    }];
    let record = [RecordWrite::put(Column::Aux, Y, b"d", b"1")];
    apply(&txn, &pages, &enter, &merks, &record).expect("the subtree below is entered");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    // Both hang under a node: the one above takes the one below.
    let txn = session.begin();
    let drop_if = |subtree, host| SubtreeWrite::DropIfEntered { subtree, host };
    let both = [drop_if(Y, node(Z, b"one")), drop_if(Z, node(X, b"h"))];
    apply(&txn, &pages, &both, &[merk(X, &[], &[b"h"])], &[]).expect("both leave");
    assert!(!entered(&txn, &pages, Z) && !entered(&txn, &pages, Y));
    txn.rollback().expect("no scope is open");

    // Below a plain drop: two plain drops are refused, and the drop of
    // the lower one if it is entered is not.
    let plain = SubtreeWrite::Drop { subtree: X };
    let twice = [plain, SubtreeWrite::Drop { subtree: Z }];
    let refused = apply(&txn, &pages, &twice, &[], &[]);
    assert_eq!(refusal(refused), BatchError::NotEntered { subtree: Z });
    assert!(txn.is_empty(), "nothing of the batch is taken");
    let lower = [drop_if(Z, node(X, b"h")), plain];
    apply(&txn, &pages, &lower, &[], &[]).expect("the drop above takes both");
    assert!(!entered(&txn, &pages, X) && !entered(&txn, &pages, Z));
    assert!(!entered(&txn, &pages, Y));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    let reader = session.begin();
    assert!(!entered(&reader, &pages, X) && !entered(&reader, &pages, Z));
    assert!(!entered(&reader, &pages, Y));
}

/// Where the subtree is entered when the batch is applied, what the
/// batch removes under it if it is entered is removed: a record that a
/// commit put there before. Where it is not, and a commit enters the
/// subtree afterwards and writes another key, the removal meets
/// nothing and the transaction commits over that commit.
#[test]
fn what_is_removed_if_entered_is_removed_where_the_subtree_is_entered() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let aux = Unit::new(Column::Aux, Y);
    let removing = [SubtreeWrite::RemoveIfEntered { subtree: Y }];
    let removal = [RecordWrite::delete(Column::Aux, Y, b"k")];
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    // Entered before the batch is applied.
    let first = session.begin();
    let records = [
        RecordWrite::put(Column::Aux, Y, b"k", b"v"),
        RecordWrite::put(Column::Aux, Y, b"kept", b"w"),
    ];
    apply(&first, &pages, &enter, &[], &records).expect("the subtree is entered");
    assert_eq!(first.commit(), Ok(Committed::Published(1)));
    let txn = session.begin();
    apply(&txn, &pages, &removing, &[], &removal).expect("the record is removed");
    assert_eq!(flat(&txn, &pages, aux, b"k"), None);
    assert_eq!(flat(&txn, &pages, aux, b"kept"), Some(b"w".to_vec()));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    let reader = session.begin();
    assert_eq!(flat(&reader, &pages, aux, b"k"), None);

    // Not entered when the batch is applied, and entered by a commit
    // that writes another key.
    let gone = session.begin();
    let dropped = [SubtreeWrite::Drop { subtree: Y }];
    apply(&gone, &pages, &dropped, &[], &[]).expect("a drop");
    assert_eq!(gone.commit(), Ok(Committed::Published(3)));
    let txn = session.begin();
    apply(&txn, &pages, &removing, &[], &removal).expect("nothing is refused");
    let again = session.begin();
    let kept = [RecordWrite::put(Column::Aux, Y, b"kept", b"w")];
    apply(&again, &pages, &enter, &[], &kept).expect("the subtree is entered again");
    assert_eq!(again.commit(), Ok(Committed::Published(4)));
    assert_eq!(txn.commit(), Ok(Committed::Published(5)));
    let reader = session.begin();
    assert_eq!(flat(&reader, &pages, aux, b"kept"), Some(b"w".to_vec()));
    assert_eq!(flat(&reader, &pages, aux, b"k"), None);
}

/// What a batch states of a subtree if the subtree is entered is all it
/// states of it: a batch that drops a subtree if it is entered writes
/// nothing under it and neither enters it nor states it anew, and one
/// that removes under a subtree if it is entered puts nothing there.
/// Each is refused before anything of the batch is taken.
#[test]
fn a_batch_states_nothing_else_of_a_subtree_that_it_writes_if_it_is_entered() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let subtree = Z;
    let if_entered = BatchError::IfEntered { subtree };
    let twice = BatchError::SubtreeTwice { subtree };
    let dropping = SubtreeWrite::DropIfEntered {
        subtree,
        host: node(X, b"h"),
    };
    let record = [RecordWrite::put(Column::Aux, Z, b"k", b"v")];
    let refused = apply(&txn, &pages, &[dropping], &[], &record);
    assert_eq!(refusal(refused), if_entered);
    let refused = apply(&txn, &pages, &[dropping], &[merk(Z, &[], &[b"one"])], &[]);
    assert_eq!(refusal(refused), if_entered);
    let enter = |tree_type, host| SubtreeWrite::Enter {
        subtree,
        tree_type,
        host,
    };
    let enter_if_absent = SubtreeWrite::EnterIfAbsent {
        subtree,
        tree_type: &[0],
        host: host(b"h", 0),
    };
    for beside in [enter(&[0], host(b"h", 0)), enter_if_absent] {
        let refused = apply(&txn, &pages, &[dropping, beside], &[], &[]);
        assert_eq!(refusal(refused), if_entered);
    }
    for beside in [
        SubtreeWrite::Drop { subtree },
        SubtreeWrite::Clear { subtree },
        SubtreeWrite::Convert {
            subtree,
            tree_type: b"other",
            position: None,
        },
        SubtreeWrite::DropUnder {
            subtree,
            host: node(X, b"h"),
            read: None,
        },
    ] {
        let refused = apply(&txn, &pages, &[dropping, beside], &[], &[]);
        assert_eq!(refusal(refused), twice, "{beside:?}");
    }

    let removing = SubtreeWrite::RemoveIfEntered { subtree };
    let refused = apply(&txn, &pages, &[removing], &[], &record);
    assert_eq!(refusal(refused), if_entered);
    let three = [put(b"three", &[5; 32], ValuePut::Value(b"v"), None)];
    let refused = apply(&txn, &pages, &[removing], &[merk(Z, &three, &[])], &[]);
    assert_eq!(refusal(refused), if_entered);
    let refused = apply(&txn, &pages, &[removing, removing], &[], &[]);
    assert_eq!(refusal(refused), twice);

    // A root that is set with no node is refused as that, before what
    // the batch states of the subtree if it is entered is asked: the
    // engine's check holds the batch, in the order of its rules.
    let alone = BatchError::RootAlone { subtree };
    for root in [RootPut::Set(Some(&b"q"[..])), RootPut::Set(None)] {
        for stated in [dropping, removing] {
            let rooted = MerkWrite {
                root,
                ..merk(Z, &[], &[])
            };
            let refused = apply(&txn, &pages, &[stated], &[rooted], &[]);
            assert_eq!(refusal(refused), alone, "{stated:?} beside {root:?}");
        }
    }
    assert!(txn.is_empty(), "nothing of a refused batch is taken");
    assert!(entered(&txn, &pages, Z));
}

/// A transaction enters a subtree if it is absent, under a node that
/// its writer found, and writes a record there and no node. A commit
/// beside it removes that node and drops the subtree if it is entered
/// under it, which takes nothing: neither wrote a key of the other. The
/// commit of the first is refused as a conflict, in both orders of its
/// batch and the other's commit, and leaves it as it was: the subtree
/// would hang under a node that is none. Once the node is there again
/// it commits.
#[test]
fn a_subtree_entered_if_absent_under_a_node_that_a_commit_removed_is_a_conflict() {
    for first in [false, true] {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let entering = [SubtreeWrite::EnterIfAbsent {
            subtree: Y,
            tree_type: &[0],
            host: host(b"g", 0),
        }];
        let record = [RecordWrite::put(Column::Aux, Y, b"k", b"v")];
        let enterer = session.begin();
        if first {
            (apply(&enterer, &pages, &entering, &[], &record)).expect("entered under the node");
        }
        let remover = session.begin();
        let drop_if = [SubtreeWrite::DropIfEntered {
            subtree: Y,
            host: node(X, b"g"),
        }];
        apply(&remover, &pages, &drop_if, &[merk(X, &[], &[b"g"])], &[])
            .expect("nothing hangs under the node");
        assert_eq!(remover.commit(), Ok(Committed::Published(1)));
        if !first {
            // The node is asked for at the commit, and not where the
            // batch is applied.
            (apply(&enterer, &pages, &entering, &[], &record)).expect("the subtree is entered");
        }
        for _ in 0..2 {
            let refused = enterer.commit();
            assert!(
                matches!(&refused, Err(error) if error.is_conflict()),
                "{first}: {refused:?}"
            );
            let subtree = Y;
            assert_eq!(
                refusal(refused),
                BatchError::HostAbsent { subtree },
                "{first}"
            );
            assert!(entered(&enterer, &pages, Y), "{first}: it is as it was");
        }
        // The node is there again: the subtree hangs under it.
        let back = session.begin();
        let again = [put(b"g", &[7; 32], ValuePut::Value(b"tree"), None)];
        apply(&back, &pages, &[], &[merk(X, &again, &[])], &[]).expect("the node is put");
        assert_eq!(back.commit(), Ok(Committed::Published(2)));
        assert_eq!(enterer.commit(), Ok(Committed::Published(3)), "{first}");
        let reader = session.begin();
        assert!(entered(&reader, &pages, Y), "{first}");
    }
}

/// An enter of a subtree if it is absent that finds the subtree
/// committed as it states it is a statement of its transaction all the
/// same, as on the engine
/// (`crate::txn::tests::enters::found_then_dropped`). Where a commit
/// beside the transaction then drops the subtree, the transaction has
/// it entered again, as the enter states it, and commits so. Where
/// that commit also entered it again as it was, the transaction commits
/// and leaves it. Where it entered it with another tree type, or under
/// a node, the transaction's commit is refused for the difference, and
/// the subtree stays as that commit entered it.
#[test]
fn an_enter_if_absent_that_found_its_subtree_is_laid_out_again_over_a_drop() {
    for again in 0..4u8 {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let enter = |tree_type, host| {
            [SubtreeWrite::EnterIfAbsent {
                subtree: Y,
                tree_type,
                host,
            }]
        };
        let first = session.begin();
        apply(&first, &pages, &enter(&[0], None), &[], &[]).expect("the subtree is entered");
        assert_eq!(first.commit(), Ok(Committed::Published(1)));

        let (mine, other) = (session.begin(), session.begin());
        // It finds the subtree entered, and writes a record elsewhere.
        let elsewhere = [RecordWrite::put(Column::Aux, X, b"mine", b"v")];
        apply(&mine, &pages, &enter(&[0], None), &[], &elsewhere).expect("it is found");
        let dropped = [SubtreeWrite::Drop { subtree: Y }];
        apply(&other, &pages, &dropped, &[], &[]).expect("a drop");
        let entered_again = match again {
            0 => Ok(()),
            1 => apply(&other, &pages, &enter(&[0], None), &[], &[]),
            2 => apply(&other, &pages, &enter(&[9], None), &[], &[]),
            _ => apply(&other, &pages, &enter(&[0], host(b"g", 0)), &[], &[]),
        };
        entered_again.expect("the commit beside enters it again");
        assert_eq!(other.commit(), Ok(Committed::Published(2)));

        assert!(entered(&mine, &pages, Y), "{again}");
        let ended = mine.commit();
        let subtree = Y;
        match again {
            0 | 1 => assert_eq!(ended, Ok(Committed::Published(3)), "{again}"),
            2 => {
                let differs = Box::new(Differs::TreeType {
                    entered: [9][..].into(),
                    stated: [0][..].into(),
                });
                assert_eq!(
                    refusal(ended),
                    BatchError::EnteredOtherwise { subtree, differs }
                );
            }
            _ => {
                let under = HostName {
                    subtree: X,
                    key: b"g"[..].into(),
                    position: 0,
                };
                let differs = Box::new(Differs::Host {
                    entered: Some(under),
                    stated: None,
                });
                assert_eq!(
                    refusal(ended),
                    BatchError::EnteredOtherwise { subtree, differs }
                );
            }
        }
        let reader = session.begin();
        let tree_type = stated(&reader, &pages, Y).map(|(tree_type, _)| tree_type);
        let wanted = match again {
            2 => vec![9],
            _ => vec![0],
        };
        assert_eq!(tree_type, Some(wanted), "{again}");
    }
}

/// A transaction finds a subtree by an enter if absent and clears it.
/// The Merk it found had no node, so what the clear left kept that
/// Merk's name. A commit beside the transaction then drops the subtree:
/// the transaction has the subtree entered all the same, with no node,
/// as its enter and its clear laid out again leave it, under a name of
/// its own. Both took the subtree, so its commit is a conflict, and the
/// subtree stays dropped.
#[test]
fn what_a_clear_left_of_a_found_subtree_stands_by_itself_once_the_subtree_is_dropped() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let enter = [SubtreeWrite::EnterIfAbsent {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    let first = session.begin();
    apply(&first, &pages, &enter, &[], &[]).expect("the subtree is entered");
    assert_eq!(first.commit(), Ok(Committed::Published(1)));

    let (mine, other) = (session.begin(), session.begin());
    let elsewhere = [RecordWrite::put(Column::Aux, X, b"mine", b"v")];
    apply(&mine, &pages, &enter, &[], &elsewhere).expect("it is found");
    let cleared = [SubtreeWrite::Clear { subtree: Y }];
    apply(&mine, &pages, &cleared, &[], &[]).expect("a clear");
    let dropped = [SubtreeWrite::Drop { subtree: Y }];
    apply(&other, &pages, &dropped, &[], &[]).expect("a drop");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));

    assert!(entered(&mine, &pages, Y));
    let own = mine.own_name(Y).expect("it has the subtree entered itself");
    let before = session.view();
    assert!(
        before.subtrees.gone.get(&own.bytes()).is_none(),
        "the view has not left the name {own:?}"
    );
    assert_eq!(mine.commit(), Err(WriterError::Conflict));
    let reader = session.begin();
    assert!(!entered(&reader, &pages, Y));
}

/// The mark of a Merk under an element is the word of the Merk's
/// generation: the record of the element's node names the Merk and no
/// mark. The log has the mark of a hosted Merk in the whole record of
/// its host, so a commit that is the first to mark such a Merk states
/// that record whole, with the mark. A batch that is not tight and
/// writes into the Merk without a put of that node is the first to
/// mark it: it is taken, and so is the commit. Where the transaction
/// holds no entry of the node, the commit brings it into its group as
/// it is committed, and nothing of the node is written; where it holds
/// one that states less than the whole record, the group states the
/// whole one. A host that the pages alone hold names no Merk for the
/// group, which says that it is in part. A rewind takes back the
/// batch, and its mark with it.
#[test]
fn a_first_mark_of_a_merk_under_an_element_is_stated_by_its_commit() {
    let loose = |txn: &Txn<'_>, pages: &Pages, merks: &[MerkWrite<'_>]| {
        let batch = Batch {
            merks,
            ..Batch::default()
        };
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, pages).map(drop)
    };
    let more = [put(b"r", &[6; 32], ValuePut::Value(b"v"), None)];
    // The marks that the group of the last commit states of the Merks
    // it names under a host, how many nodes it states whole and in
    // part, and whether it is in part.
    let stated = |session: &Session| {
        let group = session.group_named().expect("a group of the log");
        let marks: Vec<bool> = group.hosted.iter().map(|(.., mark)| *mark).collect();
        let [whole, changed, _] = group.nodes;
        (marks, [whole, changed], session.group_leaves_rows_out())
    };

    // The transaction holds no entry of the host: the commit brings
    // it. With the host left out, the group does not make the
    // published view of the one before.
    let brought = |fault: Option<Fault>| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        hosted_in_the_layer(&session, &pages);
        let txn = session.begin();
        loose(&txn, &pages, &[merk(Z, &more, &[])]).expect("the batch is taken");
        assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(true)));
        let before = session.view();
        plant(fault);
        let ended = txn.commit();
        plant(None);
        assert_eq!(ended, Ok(Committed::Published(2)));
        let after = session.view();
        let held = super::group::holds(&session, &before, &after, &|_| None);
        let brought = session.counts().hosts_brought.load(Ordering::Relaxed);
        (brought, stated(&session), held.map(|_| ()))
    };
    assert_eq!(brought(None), (1, (vec![true], [2, 0], false), Ok(())));
    let (count, (marks, ..), held) = brought(Some(Fault::HostNotBrought));
    assert_eq!((count, marks), (0, Vec::new()));
    let fault = held.expect_err("a group with no word of the host");
    assert!(fault.contains("the published view has"), "{fault}");

    // The transaction holds an entry of the host that states less than
    // the whole record: a put that keeps the value of the node. The
    // group states the record whole all the same. With that taken out
    // the group has no word of the mark.
    let in_part = |fault: Option<Fault>| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        hosted_in_the_layer(&session, &pages);
        let txn = session.begin();
        let above = [put(b"h", &[5; 32], ValuePut::Keep, Some(cell(1)))];
        apply(&txn, &pages, &[], &[merk(X, &above, &[])], &[]).expect("a put of the host");
        loose(&txn, &pages, &[merk(Z, &more, &[])]).expect("the batch is taken");
        let before = session.view();
        plant(fault);
        let ended = txn.commit();
        plant(None);
        assert_eq!(ended, Ok(Committed::Published(2)));
        let after = session.view();
        let held = super::group::holds(&session, &before, &after, &|_| None);
        (stated(&session), held.map(|_| ()))
    };
    assert_eq!(in_part(None), ((vec![true], [2, 0], false), Ok(())));
    let ((marks, nodes, _), held) = in_part(Some(Fault::MarkLeavesTheHostInPart));
    assert_eq!((marks, nodes), (Vec::new(), [1, 1]));
    let fault = held.expect_err("a group with no word of the mark");
    assert!(fault.contains("the published view has"), "{fault}");

    // A put of the host beside the batch: its record is stated whole
    // as it is, with the mark.
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let above = [put(b"h", &[9; 32], ValuePut::Value(b"tree"), Some(cell(1)))];
    loose(&txn, &pages, &[merk(X, &above, &[]), merk(Z, &more, &[])])
        .expect("with the put of the host");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(true)));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let (marks, _, in_part) = stated(&session);
    assert_eq!((marks, in_part), (vec![true], false));

    // A host that the pages alone hold names no Merk for the group.
    let session = Session::over(3).unwrap();
    let txn = session.begin();
    loose(&txn, &pages, &[merk(Z, &more, &[])]).expect("the batch is taken");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(None));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(session.group_leaves_rows_out());
    let in_part = session
        .counts()
        .groups_without_hosts
        .load(Ordering::Relaxed);
    assert_eq!(in_part, 1);

    // A rewind takes the batch back, and its mark with it.
    let session = Session::over(3).unwrap();
    let txn = session.begin();
    txn.set_savepoint().unwrap();
    loose(&txn, &pages, &[merk(Z, &more, &[])]).expect("the batch is taken");
    txn.rollback_to_savepoint().unwrap();
    assert_eq!(txn.commit(), Ok(Committed::Empty));
}

/// A change set that neither puts nor removes a node leaves no record
/// behind: a batch that is not tight and has such a change set of a
/// Merk does not mark the Merk. One that puts a node does.
#[test]
fn a_change_set_that_writes_no_node_marks_nothing() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    hosted_in_the_layer(&session, &pages);
    let txn = session.begin();
    let loose = |merks: &[MerkWrite<'_>]| {
        let batch = Batch {
            merks,
            ..Batch::default()
        };
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &pages).map(drop)
    };
    loose(&[merk(Z, &[], &[])]).expect("a change set with no node");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(false)));
    let more = [put(b"r", &[6; 32], ValuePut::Value(b"v"), None)];
    loose(&[merk(Z, &more, &[])]).expect("a change set with a node");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(true)));
}

/// Whether the Merk under the node of a host may hold a record that
/// its tree does not reach is read by the Merk's generation, by the
/// transaction that marked it and by a later one, and the group of the
/// commit states it with the Merk. A batch that is tight and applied as
/// its handles read leaves the Merk unmarked. A batch that is not
/// tight marks it, and the put of the host in that batch, which says
/// nothing of what its node hosts, is stated with the Merk and its
/// mark.
#[test]
fn the_group_of_a_commit_states_the_mark_of_the_merk_under_a_host() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let above =
        |hash: &'static [u8; 32]| [put(b"h", hash, ValuePut::Value(b"tree"), Some(cell(1)))];
    let made = [put(b"q", &[7; 32], ValuePut::Value(b"v"), None)];
    let host_put = above(&[8; 32]);
    let merks = [
        merk(X, &host_put, &[]),
        MerkWrite {
            root: RootPut::Set(Some(b"q")),
            ..merk(Z, &made, &[])
        },
    ];
    apply(&txn, &pages, &[], &merks, &[]).expect("the Merk is written with its host");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(false)));

    // One that is not tight.
    let more = [put(b"r", &[6; 32], ValuePut::Value(b"v"), None)];
    let host_put = above(&[9; 32]);
    let merks = [merk(X, &host_put, &[]), merk(Z, &more, &[])];
    let batch = Batch {
        merks: &merks,
        ..Batch::default()
    };
    let staged = Staged {
        tight: false,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&batch, &staged, &pages)
        .expect("a batch that is not tight");
    assert_eq!(txn.hosted_mark(X, b"h", Z), Ok(Some(true)));
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    let stated = session.group_named().expect("a group of the log");
    assert!(matches!(stated.hosted[..], [(_, true, true)]), "{stated:?}");
    let later = session.begin();
    assert_eq!(later.hosted_mark(X, b"h", Z), Ok(Some(true)));
}

/// A drop of a subtree if it is entered that takes nothing ends no
/// place: its batch is applied as its handles read. So is one that
/// takes its subtree, where it writes the Merk of the host: that Merk
/// stands as its handle read it.
#[test]
fn a_drop_if_entered_that_takes_nothing_leaves_its_batch_applied_as_read() {
    use std::sync::atomic::Ordering::Relaxed;

    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let by_key = || session.counts().by_key_applications.load(Relaxed);
    let drop_if = |subtree, key| {
        [SubtreeWrite::DropIfEntered {
            subtree,
            host: node(X, key),
        }]
    };
    let written = [put(b"g", &[4; 32], ValuePut::Value(b"item"), Some(cell(2)))];
    apply(
        &txn,
        &pages,
        &drop_if(Y, b"g"),
        &[merk(X, &written, &[])],
        &[],
    )
    .expect("nothing hangs under the node");
    assert_eq!(by_key(), 0);
    apply(
        &txn,
        &pages,
        &drop_if(Z, b"h"),
        &[merk(X, &[], &[b"h"])],
        &[],
    )
    .expect("the subtree leaves");
    assert!(!entered(&txn, &pages, Z));
    assert_eq!(by_key(), 0);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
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
    let moved = |txn: &Txn<'_>, read: Option<Handle>, stamp: (u64, u64)| {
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
            read: read.map(Handle::carried),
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
    let back = |txn: &Txn<'_>, read: Option<Handle>, stamp: (u64, u64)| {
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
            read: read.map(Handle::carried),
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

/// Two subtrees change places in one batch, each with what is below it
/// (`transactions.md` MV2, MV4). A Merk below the first, which its move
/// names, goes with it. A Merk with no node below the second, which no
/// move names, leaves with the move of the second: its prefix is free
/// for the Merk that the first move brings there, and the batch is not
/// refused for a subtree that is entered under it.
#[test]
fn a_merk_goes_to_the_prefix_of_one_that_leaves_with_another_move_of_the_batch() {
    const BELOW_Z: Subtree = Subtree::new([10; 32]);
    const BELOW_Y: Subtree = Subtree::new([11; 32]);
    let under = |subtree, key| {
        Some(HostPut {
            subtree,
            key,
            position: 0,
        })
    };
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    // `Y` under a new node `k` of `X`, and a subtree under the node `n`
    // of each of `Z` and `Y`: the one below `Z` has a node, the one
    // below `Y` has none.
    let enters = [
        SubtreeWrite::Enter {
            subtree: Y,
            tree_type: &[0],
            host: host(b"k", 0),
        },
        SubtreeWrite::Enter {
            subtree: BELOW_Z,
            tree_type: &[0],
            host: under(Z, b"n"),
        },
        SubtreeWrite::Enter {
            subtree: BELOW_Y,
            tree_type: &[0],
            host: under(Y, b"n"),
        },
    ];
    let tree = ValuePut::Value(b"tree");
    let in_x = [
        NodePut {
            hosted: Hosted::Set(&[Z]),
            ..put(b"h", &[1; 32], tree, Some(cell(1)))
        },
        NodePut {
            hosted: Hosted::Set(&[Y]),
            ..put(b"k", &[2; 32], tree, None)
        },
    ];
    let in_y = [NodePut {
        hosted: Hosted::Set(&[BELOW_Y]),
        ..put(b"n", &[3; 32], tree, None)
    }];
    let in_z = [NodePut {
        hosted: Hosted::Set(&[BELOW_Z]),
        ..put(b"n", &[4; 32], tree, None)
    }];
    let below_z = [put(b"v", &[5; 32], ValuePut::Value(b"item"), None)];
    let rooted = |subtree, nodes, root| MerkWrite {
        root: RootPut::Set(Some(root)),
        ..merk(subtree, nodes, &[])
    };
    let made = [
        merk(X, &in_x, &[]),
        rooted(Y, &in_y, b"n"),
        rooted(Z, &in_z, b"n"),
        rooted(BELOW_Z, &below_z, b"v"),
    ];
    apply(&txn, &pages, &enters, &made, &[]).expect("the subtrees are made");
    for subtree in [Y, Z, BELOW_Y, BELOW_Z] {
        assert!(entered(&txn, &pages, subtree), "{subtree}");
    }

    let pairs = [(BELOW_Z, BELOW_Y)];
    let moves = [
        SubtreeWrite::Move {
            from: Z,
            to: Y,
            host: HostPut {
                subtree: X,
                key: b"k",
                position: 0,
            },
            read: None,
            below: &pairs,
        },
        SubtreeWrite::Move {
            from: Y,
            to: Z,
            host: HostPut {
                subtree: X,
                key: b"h",
                position: 0,
            },
            read: None,
            below: &[],
        },
    ];
    let hosts = [
        NodePut {
            hosted: Hosted::Set(&[Z]),
            ..put(b"h", &[6; 32], tree, None)
        },
        NodePut {
            hosted: Hosted::Set(&[Y]),
            ..put(b"k", &[7; 32], tree, None)
        },
    ];
    apply(&txn, &pages, &moves, &[merk(X, &hosts, &[])], &[]).expect("the two change places");
    // The Merk that was below `Z` is below `Y`, and nothing came to the
    // prefix it left.
    let moved_along = |txn: &Txn<'_>| {
        assert!(entered(txn, &pages, Y) && entered(txn, &pages, Z));
        assert!(entered(txn, &pages, BELOW_Y), "the Merk below went along");
        assert!(!entered(txn, &pages, BELOW_Z), "nothing came where it was");
    };
    moved_along(&txn);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    moved_along(&session.begin());
}

/// A Merk that a transaction moves keeps its root for that transaction.
/// A commit before stated the root; the mover asks for the entry of the
/// subtree under the prefix it brought the Merk to, and is answered the
/// root before its commit as after it. An entry with no root there would
/// say of a Merk with nodes that it has none.
#[test]
fn a_moved_merk_has_its_root_under_its_new_prefix_before_the_commit() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let root_under = |txn: &Txn<'_>, subtree| match txn.entry(&Asked(&pages), subtree).unwrap() {
        Entered::This { root_key, .. } => root_key,
        other => panic!("{other:?}"),
    };
    // A commit makes a node the root of the Merk under `Z`.
    let maker = session.begin();
    let node = [put(b"n", &[1; 32], ValuePut::Value(b"item"), None)];
    let made = MerkWrite {
        root: RootPut::Set(Some(b"n")),
        ..merk(Z, &node, &[])
    };
    apply(&maker, &pages, &[], &[made], &[]).expect("a node");
    assert_eq!(maker.commit(), Ok(Committed::Published(1)));

    // The subtree goes to `Y`, under a new node `k` of `X`.
    let txn = session.begin();
    assert_eq!(root_under(&txn, Z), Some(b"n".to_vec()));
    let hosted = [Y];
    let host = NodePut {
        hosted: Hosted::Set(&hosted),
        ..put(b"k", &[2; 32], ValuePut::Value(b"tree"), None)
    };
    let moves = [SubtreeWrite::Move {
        from: Z,
        to: Y,
        host: HostPut {
            subtree: X,
            key: b"k",
            position: 0,
        },
        read: Some(cell(1).carried()),
        below: &[],
    }];
    apply(&txn, &pages, &moves, &[merk(X, &[host], &[])], &[]).expect("the subtree is moved");
    assert!(!entered(&txn, &pages, Z));
    assert_eq!(
        root_under(&txn, Y),
        Some(b"n".to_vec()),
        "before the commit"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
    assert_eq!(root_under(&session.begin(), Y), Some(b"n".to_vec()));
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
fn rooted_alone(txn: &Txn<'_>, pages: &Pages) {
    let nodes = [put(b"q", &[7; 32], ValuePut::Value(b"v"), None)];
    let below = MerkWrite {
        root: RootPut::Set(Some(b"q")),
        ..merk(Z, &nodes, &[])
    };
    apply(txn, pages, &[], &[below], &[]).expect("the Merk is written alone");
}

/// Commits the node `h` of `X` beside a change set of the Merk under
/// `Z` that makes `q` its root: the layer holds the record of the
/// host, which names the Merk.
fn hosted_in_the_layer(session: &Session, pages: &Pages) {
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
    apply(&txn, pages, &[], &merks, &[]).expect("the Merk is written with its host");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}

/// A change set of `Z` alone that makes a node under `r` its root.
fn rooted_anew(txn: &Txn<'_>, pages: &Pages) {
    let nodes = [put(b"r", &[6; 32], ValuePut::Value(b"w"), None)];
    let below = MerkWrite {
        root: RootPut::Set(Some(b"r")),
        ..merk(Z, &nodes, &[])
    };
    apply(txn, pages, &[], &[below], &[]).expect("the Merk is written alone");
}

/// The root of the Merk under `Z` as a transaction that begins now
/// reads it through the record of the node `h`.
fn root_through_the_host(session: &Session) -> Option<Vec<u8>> {
    let later = session.begin();
    match later.hosted_root(X, b"h", Z).unwrap() {
        Some(HostedRoot::Node(root)) => Some(root.key.to_vec()),
        Some(HostedRoot::Empty | HostedRoot::Pages) | None => None,
    }
}

/// A commit that states the root of a Merk under an element and holds
/// no entry of the element's node brings that node into its group, as
/// it is committed: the log has the root of a hosted Merk in the whole
/// record of its host. Nothing of the node is written. With the host
/// left out, the group does not make the published view of the one
/// before.
#[test]
fn a_commit_that_states_a_root_and_no_host_brings_the_host_into_its_group() {
    let stated = |left_out: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        hosted_in_the_layer(&session, &pages);
        let txn = session.begin();
        rooted_anew(&txn, &pages);
        let before = session.view();
        plant(left_out.then_some(Fault::HostNotBrought));
        let ended = txn.commit();
        plant(None);
        assert_eq!(ended, Ok(Committed::Published(2)));
        let after = session.view();
        assert!(!session.group_leaves_rows_out());
        assert_eq!(root_through_the_host(&session), Some(b"r".to_vec()));
        let held = super::group::holds(&session, &before, &after, &|_| None);
        let brought = session.counts().hosts_brought.load(Ordering::Relaxed);
        (brought, held.map(|_| ()))
    };
    assert_eq!(stated(false), (1, Ok(())));
    let (brought, held) = stated(true);
    assert_eq!(brought, 0);
    let fault = held.expect_err("a group with no word of the host");
    assert!(fault.contains("the published view has"), "{fault}");
}

/// A host that is stated whole names the root of a Merk of the pages
/// whose root did not move. No root is stated for such a Merk: it has
/// the root that it was entered with, and the group names that root by
/// the node which the transaction wrote under its key. The root is read
/// through the record of the host all the same, by the transaction and
/// after its commit.
#[test]
fn a_host_that_is_stated_whole_names_the_root_that_the_pages_have() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    pages.cell_under(Z, 3, b"q", b"v", None);
    pages.root_of_z = Some(b"q".to_vec());
    let txn = session.begin();
    let below = [put(b"q", &[7; 32], ValuePut::Value(b"w"), Some(cell(3)))];
    let above = [NodePut {
        hosted: Hosted::Set(&[Z]),
        ..put(
            b"h",
            &[9; 32],
            ValuePut::Value(b"tree, again"),
            Some(cell(1)),
        )
    }];
    let merks = [
        merk(X, &above, &[]),
        MerkWrite {
            root: RootPut::Set(Some(b"q")),
            ..merk(Z, &below, &[])
        },
    ];
    apply(&txn, &pages, &[], &merks, &[]).expect("the Merk is written with its host");
    assert_eq!(txn.root_stated(Z), None, "the root did not move");
    let named = txn.hosted_root(X, b"h", Z).unwrap();
    assert!(
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(!session.group_leaves_rows_out());
    let stated = session.group_named().expect("a group of the log");
    // The one Merk that the group names under a host: with its root.
    assert!(
        matches!(stated.hosted[..], [(_, true, false)]),
        "{stated:?}"
    );
    assert_eq!(root_through_the_host(&session), Some(b"q".to_vec()));
}

/// A change set that removes the node under the key of its Merk's root
/// and names no other leaves the Merk with no root: the statement of
/// the Merk says so from that write on, and the commit states the host
/// with it. With the planted fault the root stays stated as the key
/// that has no node, and the group has no word of the host.
#[test]
fn a_removal_of_the_node_of_the_root_leaves_its_merk_with_no_root() {
    let stated = |fault: Option<Fault>| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        hosted_in_the_layer(&session, &pages);
        let txn = session.begin();
        let removed = [&b"q"[..]];
        let below = merk(Z, &[], &removed);
        plant(fault);
        let applied = apply(&txn, &pages, &[], &[below], &[]);
        plant(None);
        applied.expect("the node is removed");
        let own = txn.root_stated(Z);
        let before = session.view();
        assert_eq!(txn.commit(), Ok(Committed::Published(2)));
        let after = session.view();
        assert_eq!(root_through_the_host(&session), None);
        let held = super::group::holds(&session, &before, &after, &|_| None);
        (own, held.map(|_| ()))
    };
    assert_eq!(stated(None), (Some(None), Ok(())));
    let (own, held) = stated(Some(Fault::RemovalOfTheRootSaysNothing));
    assert_eq!(own, Some(Some(b"q".to_vec())));
    let fault = held.expect_err("a group with no word of the host");
    assert!(fault.contains("the published view has"), "{fault}");
}

/// The host that a commit brings is no write of its transaction: a
/// transaction that puts the node of the host beside it commits before
/// it or after it. The commit that comes later states the host as the
/// earlier one left it, with the root as it is then.
#[test]
fn a_host_that_is_brought_is_no_write_of_its_commit() {
    for first in [0, 1] {
        let session = Session::over(3).unwrap();
        let pages = pages();
        hosted_in_the_layer(&session, &pages);
        let roots = session.begin();
        let hosts = session.begin();
        rooted_anew(&roots, &pages);
        let above = [put(
            b"h",
            &[5; 32],
            ValuePut::Value(b"tree, again"),
            Some(cell(1)),
        )];
        apply(&hosts, &pages, &[], &[merk(X, &above, &[])], &[]).expect("the host is put");
        let order = match first {
            0 => [&roots, &hosts],
            _ => [&hosts, &roots],
        };
        for (at, txn) in order.into_iter().enumerate() {
            let before = session.view();
            let version = 2 + at as u64;
            assert_eq!(
                txn.commit(),
                Ok(Committed::Published(version)),
                "first {first}"
            );
            let after = session.view();
            assert!(!session.group_leaves_rows_out());
            if let Err(fault) = super::group::holds(&session, &before, &after, &|_| None) {
                panic!("first {first}, the commit {at}: {fault}");
            }
        }
        let brought = session.counts().hosts_brought.load(Ordering::Relaxed);
        assert_eq!(brought, 1, "first {first}");
        assert_eq!(
            root_through_the_host(&session),
            Some(b"r".to_vec()),
            "first {first}"
        );
        let later = session.begin();
        let host = later.noted(X, b"h").unwrap().flatten();
        let host = host.and_then(|host| later.committed_node(host).expect("a read"));
        let Some(Entry::Record(record)) = host else {
            panic!("first {first}: the host is held as {host:?}");
        };
        assert_eq!(record.value_hash, [5; 32], "first {first}");
    }
}

/// A host that no entry of the layer states has its Merks from its
/// cell, which a group cannot name: the commit says that its group
/// leaves rows out, and the root is the statement's all the same.
#[test]
fn a_commit_that_states_a_root_under_a_host_of_the_pages_says_that_its_group_is_in_part() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    rooted_alone(&txn, &pages);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(session.group_leaves_rows_out());
    assert_eq!(session.counts().hosts_brought.load(Ordering::Relaxed), 0);
    let later = session.begin();
    assert_eq!(later.root_stated(Z), Some(Some(b"q".to_vec())));
}

/// A batch enters a subtree under a node and puts that node with
/// nothing said of what it hosts, as a handle that stages its change
/// set as it is does: the record of the node names the Merk all the
/// same, and the root is read through it. So does the put of a host
/// beside a change set that moves the root of a Merk of the pages.
/// Both commits hold in a debug build.
#[cfg(debug_assertions)]
#[test]
fn a_put_that_says_nothing_of_its_hosts_states_the_merk_under_its_node() {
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

/// A write of the host that comes after the root moved names the Merk,
/// whether or not its batch has a change set of the Merk: the root is
/// read through the record of the host from then on. And a session of
/// a caller that leaves hosts behind commits either way.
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
        matches!(&named, Some(HostedRoot::Node(root)) if *root.key == *b"q"),
        "{named:?}"
    );
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));

    let session = Session::over(3).unwrap();
    let txn = session.begin();
    rooted_alone(&txn, &pages);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}

/// Whether the bytes are those of a tree whose data is a Merk, for
/// the session of [`stated_over`].
fn is_tree(value: &[u8]) -> bool {
    value.ends_with(b"tree")
}

/// What the other transaction of [`stated_over`] commits between the
/// read of the batch's handles and the application of the batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    /// Nothing.
    Nothing,
    /// A value for the key, stated.
    States(&'static [u8], &'static [u8]),
    /// The node under the key again with the value it has: its hashes
    /// alone change.
    Keeps(&'static [u8]),
}

/// The stamps that the batch of [`stated_over`] tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamps {
    /// One for all its handles: the one from before the other commit.
    Before,
    /// One for all its handles, which read after the other commit.
    After,
    /// None for all, and the one from before the other commit as the
    /// oldest among them.
    OldestBefore,
    /// None at all, as a write that no handle carries tells.
    Untold,
    /// One for all its handles, from before the transaction last
    /// ended.
    OfAnEarlierLife,
}

/// A value stated over the node under `key` of `X` by a batch whose
/// handles read before another transaction's commit: `h`, whose cell
/// holds a tree and whose record names the Merk under `Z` where
/// `hosted` says so, or `g`, whose cell holds an item. Gives back how
/// the commit of the batch's transaction ends, and how many stated
/// values the session took to be met by the date of a host.
fn stated_over(
    key: &'static [u8],
    hosted: bool,
    beside: Beside,
    stamps: Stamps,
) -> (Result<Committed, WriterError>, u64) {
    let session = Session::over(3).unwrap().with_merk_trees(is_tree);
    let pages = pages();
    if hosted {
        hosted_in_the_layer(&session, &pages);
    }
    let slot = |key: &[u8]| Some(cell(if key == b"h" { 1 } else { 2 }));
    let txn = session.begin();
    let before = txn.stamp();
    if stamps == Stamps::OfAnEarlierLife {
        rooted_anew(&txn, &pages);
        assert!(matches!(txn.commit(), Ok(Committed::Published(_))));
    }
    let other = session.begin();
    match beside {
        Beside::Nothing => {}
        Beside::States(key, value) => {
            let node = [put(key, &[5; 32], ValuePut::Value(value), slot(key))];
            apply(&other, &pages, &[], &[merk(X, &node, &[])], &[]).expect("a stated value");
            assert!(matches!(other.commit(), Ok(Committed::Published(_))));
        }
        Beside::Keeps(key) => {
            let node = [put(key, &[5; 32], ValuePut::Keep, slot(key))];
            apply(&other, &pages, &[], &[merk(X, &node, &[])], &[]).expect("a kept value");
            assert!(matches!(other.commit(), Ok(Committed::Published(_))));
        }
    }
    let staged = match stamps {
        Stamps::Before | Stamps::OfAnEarlierLife => Staged {
            tight: false,
            ..Staged::at(before)
        },
        Stamps::After => Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        },
        Stamps::OldestBefore => Staged {
            oldest: Some(before),
            ..Staged::UNTOLD
        },
        Stamps::Untold => Staged::UNTOLD,
    };
    let node = [put(key, &[6; 32], ValuePut::Value(b"stated"), slot(key))];
    let batch = Batch {
        merks: &[merk(X, &node, &[])],
        ..Batch::default()
    };
    txn.apply(&batch, &staged, &pages)
        .expect("the batch is taken");
    let met = session.counts().stated_over_hosts.load(Ordering::Relaxed);
    (txn.commit(), met)
}

/// Whether a history of [`stated_over`] ended with its commit taken
/// and no stated value met by the date of a host.
fn taken(ended: &(Result<Committed, WriterError>, u64)) -> bool {
    matches!(ended, (Ok(Committed::Published(_)), 0))
}

/// Whether a history of [`stated_over`] ended with its commit refused
/// as a conflict, for one stated value met by the date of a host.
fn met_once(ended: &(Result<Committed, WriterError>, u64)) -> bool {
    *ended == (Err(WriterError::Conflict), 1)
}

/// A value that a batch states over a node of the committed state
/// whose record names a Merk is dated at the read of the batch's
/// handles: where a commit wrote the node since, the value is taken
/// to be met, and the commit of its transaction is refused as a
/// conflict (`transactions.md` CF9). With the date taken out the
/// commit is taken. Nothing is met where no commit came since the
/// read, where the commit wrote another key, and where the handles
/// read after it. Handles that saw different stamps are dated at the
/// oldest; a batch that tells no stamp at all is dated at nothing; a
/// stamp from before the transaction last ended cannot be dated, and
/// what stands decides.
#[test]
fn a_value_stated_over_a_node_that_hosts_is_dated_at_the_read_of_its_batch() {
    let another = Beside::States(b"h", b"another tree");
    let ended = stated_over(b"h", true, another, Stamps::Before);
    assert!(met_once(&ended), "{ended:?}");
    plant(Some(Fault::StatedOverAHostUndated));
    let undated = stated_over(b"h", true, another, Stamps::Before);
    plant(None);
    assert!(taken(&undated), "the plant is not found: {undated:?}");
    let left_alone = [
        (Beside::Nothing, Stamps::Before),
        (Beside::States(b"g", b"other"), Stamps::Before),
        (another, Stamps::After),
        (another, Stamps::Untold),
    ];
    for (beside, stamps) in left_alone {
        let ended = stated_over(b"h", true, beside, stamps);
        assert!(taken(&ended), "{beside:?}, {stamps:?}: {ended:?}");
    }
    let dated = [
        (another, Stamps::OldestBefore),
        // The commit left the node with its value: the record names
        // the Merk still.
        (Beside::Keeps(b"h"), Stamps::Before),
        (Beside::Nothing, Stamps::OfAnEarlierLife),
    ];
    for (beside, stamps) in dated {
        let ended = stated_over(b"h", true, beside, stamps);
        assert!(met_once(&ended), "{beside:?}, {stamps:?}: {ended:?}");
    }
}

/// Where the record under the key names no Merk, what stands there
/// decides: the element of a tree whose data is a Merk is dated as
/// a node that hosts one, also where the commit left the node with
/// the value of its cell, which is read then. A value that is no such
/// tree's is dated by nothing, whether a commit stated it or left it
/// in its cell, and whether or not a tree stood there before.
#[test]
fn a_value_stated_over_a_node_is_dated_by_the_element_that_stands_there() {
    let trees = [Beside::States(b"h", b"another tree"), Beside::Keeps(b"h")];
    for beside in trees {
        let ended = stated_over(b"h", false, beside, Stamps::Before);
        assert!(met_once(&ended), "{beside:?}: {ended:?}");
    }
    let others = [
        (b"h", Beside::States(b"h", b"item")),
        (b"g", Beside::States(b"g", b"another item")),
        (b"g", Beside::Keeps(b"g")),
    ];
    for (key, beside) in others {
        let ended = stated_over(key, false, beside, Stamps::Before);
        assert!(taken(&ended), "{beside:?}: {ended:?}");
    }
}
