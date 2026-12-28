//! What a write scope claims by a clear and by a statement anew, what
//! is read and written beside those claims, and a claim that cannot ask
//! what its subtree is below (`transactions.md` section 9, SC3).
//!
//! The trees are those of [`super::refused`]: before a scope is opened,
//! the transaction makes the tree `P` under the node `e` of `X`, and
//! the tree `W` under the node `s` of `P`.

use std::{
    ops::Bound,
    sync::{atomic::Ordering::Relaxed, Arc},
};

use lignin_tree::{layer::Record, node::NodeHandle};

use super::{
    cursors::Shown,
    looks::{apply, merk, pages},
    refused::{leaf, make, N, P, W},
    Pages, X,
};
use crate::{
    txn::{Batch, Column, HostName, RecordWrite, Subtree, SubtreeWrite, Unit},
    writer::{
        Asker, Base, Committed, PagesEntry, PagesHosted, Session, Staged, Txn, View, WriterError,
    },
};

/// How a read or a write through a handle ended.
type Ended = Result<(), WriterError>;

/// How many of the reads of [`reads`] are of nodes: they come first.
const OF_NODES: usize = 6;

/// How every read ends that takes a read claim for the handle
/// `through`: those of the nodes of `subtree`, then those of the flat
/// records it keeps beside them.
fn reads(
    through: &Txn<'_>,
    pages: &Pages,
    at: &Arc<View>,
    subtree: Subtree,
) -> Vec<(&'static str, Ended)> {
    let shown = Shown(pages);
    let aux = Unit::new(Column::Aux, subtree);
    let all: Bound<&[u8]> = Bound::Unbounded;
    let step = through.step(&shown, at, subtree, all, false);
    let listed = through.listed(&shown, at, subtree, b"n");
    let read_at = through.read_at(&shown, at, subtree, b"n", false);
    let committed = through.committed_read(&shown, subtree, b"n", false);
    let read = through.read(&shown, subtree, None, b"n", None, false);
    let noted = through.noted(subtree, b"n");
    let flat_step = through.flat_step(&shown, at, aux, all, false);
    let flat_at = through.flat_at(&shown, at, aux, b"a");
    let committed_flat = through.committed_flat_read(&shown, aux, b"a");
    let flat = through.flat(&shown, aux, b"a");
    vec![
        ("a step of a cursor", step.map(drop)),
        ("a key of a cursor", listed.map(drop)),
        ("a node of a cursor", read_at.map(drop)),
        ("a committed node", committed.map(drop)),
        ("a node", read.map(drop)),
        ("what is noted of a key", noted.map(drop)),
        ("a step among the flat records", flat_step.map(drop)),
        ("a flat record of a cursor", flat_at.map(drop)),
        ("a committed flat record", committed_flat.map(drop)),
        ("a flat record", flat.map(drop)),
    ]
}

/// A clear and a statement anew of a subtree claim the nodes of that
/// subtree for the scope that states them: until it ends, no other
/// scope and not the transaction itself reads or writes one, by any
/// read. The flat records that the subtree keeps beside its nodes are
/// read all the same. A clear holds what is entered below the subtree
/// as well, in every column, and a statement anew holds nothing there.
/// What is above is read by everybody. Once the scope is rolled back,
/// everything is read.
#[test]
fn a_clear_and_a_statement_anew_claim_the_nodes_of_their_subtree() {
    let mut failed = Vec::new();
    for (clears, by_a_scope) in [(true, true), (true, false), (false, true), (false, false)] {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let txn = session.begin();
        make(&txn, &pages, 2, false);
        let at = txn.pin();
        let stating = txn.scope().unwrap();
        // Who reads and writes beside the scope: another scope, or the
        // transaction itself.
        let other = by_a_scope.then(|| txn.scope().unwrap());
        let through = other.as_ref().map_or(&txn, |other| other.txn());
        let write = match clears {
            true => SubtreeWrite::Clear { subtree: P },
            false => SubtreeWrite::Convert {
                subtree: P,
                tree_type: &[7],
                position: None,
            },
        };
        apply(stating.txn(), &pages, &[write], &[], &[]).expect("the statement of a scope");

        let held: Ended = Err(WriterError::ScopeOverlap(Unit::data(P)));
        let below = match clears {
            true => held.clone(),
            false => Ok(()),
        };
        let history = format!("clears {clears}, by a scope {by_a_scope}");
        let mut hold = |what: String, got: Ended, expected: &Ended| {
            if got != *expected {
                failed.push(format!("{history}: {what}: {got:?}"));
            }
        };
        for (place, (what, got)) in reads(through, &pages, &at, P).into_iter().enumerate() {
            let expected = match place < OF_NODES {
                true => &held,
                false => &Ok(()),
            };
            hold(format!("{what} of the subtree"), got, expected);
        }
        for (what, got) in reads(through, &pages, &at, W) {
            hold(format!("{what} below the subtree"), got, &below);
        }
        for (what, got) in reads(through, &pages, &at, X) {
            hold(format!("{what} above the subtree"), got, &Ok(()));
        }
        let leaf = leaf();
        let put = apply(through, &pages, &[], &[merk(P, &leaf, &[])], &[]);
        hold("a put into the subtree".to_owned(), put, &held);
        let put = apply(through, &pages, &[], &[merk(W, &leaf, &[])], &[]);
        hold("a put below the subtree".to_owned(), put, &below);

        stating.rollback();
        let of_both = reads(through, &pages, &at, P).into_iter();
        for (what, got) in of_both.chain(reads(through, &pages, &at, W)) {
            hold(format!("{what} after the rollback"), got, &Ok(()));
        }
        if let Some(other) = other {
            other.merge();
        }
        let committed = txn.commit();
        if committed != Ok(Committed::Published(1)) {
            failed.push(format!("{history}: the commit: {committed:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// What pages whose directory cannot be read say of the prefix `N`.
const UNREAD: &str = "the directory is not read";

/// Pages whose directory cannot be read for the prefix `N`.
struct Unread(Pages);

impl Base for Unread {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String> {
        self.0.find(subtree, key)
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String> {
        self.0.node(subtree, key, at)
    }

    fn value(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Vec<u8>, String> {
        self.0.value(subtree, key, at)
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.0.record(unit, key)
    }

    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        self.0.flat_keys(unit, start, end)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        match subtree == N {
            true => Err(UNREAD.to_owned()),
            false => self.0.entry(subtree),
        }
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<NodeHandle>,
    ) -> Result<PagesHosted, String> {
        self.0.hosted(subtree, host, at)
    }

    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        self.0.below(subtree)
    }
}

/// While a scope holds a whole subtree, a claim of another handle asks
/// what its own subtree is below. Where the pages cannot say, the claim
/// is refused with their error and not as an overlap, before anything
/// of its batch is looked at; the handle holds nothing for it, and
/// writes elsewhere afterwards.
#[test]
fn a_claim_that_cannot_ask_what_its_subtree_is_below_is_refused_with_the_error_of_the_pages() {
    let session = Session::over(3).unwrap();
    let base = Unread(pages());
    let txn = session.begin();
    make(&txn, &base.0, 1, false);
    let (stating, other) = (txn.scope().unwrap(), txn.scope().unwrap());
    let over = |through: &Txn<'_>, batch: &Batch<'_>| {
        let applied = through.apply(batch, &Staged::at(through.stamp()), &base);
        applied.map(drop)
    };
    // How often the pages' directory was asked, by who asked.
    let counts = session.counts();
    let asked = || Asker::ALL.map(|who| counts.directory_asks[who as usize].load(Relaxed));
    let claim = Asker::Claim as usize;
    let record = [RecordWrite::put(Column::Aux, N, b"a", b"v")];
    let under_n = Batch {
        records: &record,
        ..Batch::default()
    };
    let unread: Ended = Err(WriterError::Base(UNREAD.to_owned()));

    // No scope holds a subtree whole: the claim asks nothing, and the
    // write is what asks. The transaction itself writes here, whose
    // claim ends with the call: a scope keeps the claim of a batch that
    // is refused after its claims were granted.
    let before = asked();
    assert_eq!(over(&txn, &under_n), unread);
    assert_eq!(asked()[claim], before[claim]);
    assert_ne!(asked(), before);

    let clear = Batch {
        subtrees: &[SubtreeWrite::Clear { subtree: P }],
        ..Batch::default()
    };
    assert_eq!(over(stating.txn(), &clear), Ok(()));
    // One does: the claim asks, and the write is not come to.
    let mut after = asked();
    for through in [other.txn(), &txn] {
        assert_eq!(over(through, &under_n), unread);
        after[claim] += 1;
        assert_eq!(asked(), after);
    }

    let record = [RecordWrite::put(Column::Aux, X, b"a", b"v")];
    let under_x = Batch {
        records: &record,
        ..Batch::default()
    };
    assert_eq!(over(other.txn(), &under_x), Ok(()));
    stating.merge();
    other.merge();
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}
