//! The hand-over of a session's commits to pages that the maker makes
//! of them, held to small Merks: each rule that the hand-over needs of
//! the writer is taken out in turn, and the hand-over or the read after
//! it has to fail.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::Arc,
};

use lignin_tree::layer::{Counter, Handle, Record};

use super::{link, put};
use crate::{
    txn::{
        Batch, BatchError, Column, HostName, HostPut, Hosted, MerkWrite, NodePut, RecordWrite,
        RootPut, Subtree, SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        over::{row_key, Epoch},
        Base, Kept, Made, MemPages, PagesHosted, Session, Staged, Txn, WriterError,
    },
};

/// Makes the two hashes that a page does not keep, with no state.
#[derive(Debug, Clone, Copy, Default)]
struct Plain;

impl Made for Plain {
    fn value_hash(&self, value: &[u8]) -> [u8; 32] {
        [value.len() as u8; 32]
    }

    fn kv_hash(&self, key: &[u8], value_hash: &[u8; 32]) -> [u8; 32] {
        let mut hash = *value_hash;
        hash[0] ^= key.len() as u8;
        hash
    }

    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        Ok([b"the node ", &*record.key, b" with ", value].concat())
    }
}

/// The base Merk.
const ROOT: Subtree = Subtree::new([0; 32]);
/// A subtree that the node `h` of the base Merk hosts.
const UNDER: Subtree = Subtree::new([5; 32]);
/// The prefix that a move brings the subtree of `UNDER` to, under the
/// node `j` of the base Merk.
const MOVED: Subtree = Subtree::new([6; 32]);
/// A Merk that nothing hosts, beside the base Merk.
const ELSEWHERE: Subtree = Subtree::new([9; 32]);
const HOST: HostPut<'static> = HostPut {
    subtree: ROOT,
    key: b"h",
    position: 0,
};
const ONE: [u8; 32] = [1; 32];
const TWO: [u8; 32] = [2; 32];

/// A session over a page store in memory that holds nothing at first,
/// with the base Merk entered.
struct Store {
    pages: MemPages<Plain>,
    session: Session,
}

fn merk<'a>(
    subtree: Subtree,
    nodes: &'a [NodePut<'a>],
    removed: &'a [&'a [u8]],
    root: RootPut<'a>,
) -> MerkWrite<'a> {
    MerkWrite {
        subtree,
        nodes,
        removed,
        root,
        anchored: false,
        whole: false,
    }
}

impl Store {
    fn new() -> Self {
        Self::told(|session| session)
    }

    /// [`Self::new`], with a session that is told what `told` tells it.
    fn told(told: impl FnOnce(Session) -> Session) -> Self {
        let pages = MemPages::new(Plain);
        let session = Session::after(Counter::NONE).over_empty_pages(pages.epoch());
        let store = Self {
            pages,
            session: told(session.with_base(ROOT)),
        };
        let enter = [ROOT, ELSEWHERE].map(|subtree| SubtreeWrite::EnterIfAbsent {
            subtree,
            tree_type: &[0],
            host: None,
        });
        store
            .commit(&[], &enter)
            .expect("the Merks that nothing hosts are entered");
        store
    }

    /// A hand-over that writes no page of the base Merk and of none
    /// under it: the list of the last hand-over then names no node of
    /// theirs, and a place that a commit states of one has to be right
    /// by itself.
    fn hand_over_elsewhere(&self, round: u8) {
        let hash = [round; 32];
        let node = put(b"e", &hash, ValuePut::Value(&hash), None);
        let write = merk(
            ELSEWHERE,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"e")),
        );
        self.commit(&[write], &[]).expect("a commit");
        self.hand_over();
    }

    /// A transaction, with the pages under the view that it reads.
    fn begin(&self) -> (Txn<'_>, Arc<dyn Epoch>) {
        let txn = self.session.begin();
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        (txn, Arc::clone(pages))
    }

    fn apply(
        txn: &Txn<'_>,
        pages: &Arc<dyn Epoch>,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
    ) -> Result<(), WriterError> {
        let batch = Batch {
            merks,
            subtrees,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.map(|_| ())
    }

    /// One batch, committed by a transaction of its own.
    fn commit(
        &self,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
    ) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        Self::apply(&txn, &pages, merks, subtrees)?;
        txn.commit().map(|_| ())
    }

    fn hand_over(&self) {
        let handed = self.pages.hand_over(&self.session);
        assert!(handed.expect("a hand-over"), "there were commits to make");
    }

    /// Whether the pages under the newest view have a node under `key`.
    fn in_pages(&self, subtree: Subtree, key: &[u8]) -> bool {
        let view = self.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let found = Base::find(&**pages, subtree, key);
        found.expect("a read of the pages").is_some()
    }

    /// The base Merk with the node `h`, and under that node the Merk of
    /// `UNDER` with the root `m` and its left child `c`; handed over.
    fn with_a_hosted_merk() -> Self {
        let store = Self::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut host = put(b"h", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[UNDER]);
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
        let above = merk(
            ROOT,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"h")),
        );
        let below = [top, child];
        let below = merk(UNDER, &below, &[], RootPut::Set(Some(b"m")));
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        store
    }

    /// The node `h` stated again, with what it hosts.
    fn host<'a>(hash: &'a [u8; 32], hosted: &'a [Subtree]) -> NodePut<'a> {
        let mut host = put(b"h", hash, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(hosted);
        host
    }
}

/// Whether `scenario` fails with `fault` planted, after it passed with
/// nothing planted.
fn fails_without_its_rule(fault: Fault, scenario: impl Fn()) -> bool {
    scenario();
    plant(Some(fault));
    let outcome = catch_unwind(AssertUnwindSafe(scenario));
    plant(None);
    outcome.is_err()
}

#[test]
fn a_commit_is_made_into_pages_and_read_from_them() {
    let store = Store::new();
    let node = put(b"a", &ONE, ValuePut::Value(&[3; 40]), None);
    let write = merk(
        ROOT,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"a")),
    );
    store.commit(&[write], &[]).expect("a commit");
    assert!(!store.in_pages(ROOT, b"a"));
    store.hand_over();
    assert!(store.in_pages(ROOT, b"a"));
    assert!(!store.pages.hand_over(&store.session).expect("a hand-over"));
}

#[test]
fn a_node_of_the_pages_that_its_handle_names_is_removed_by_its_place() {
    let scenario = || {
        let store = Store::new();
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
        let nodes = [top, child];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"m")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        store.hand_over_elsewhere(1);
        // The handle that read the child tells where it lies, and the
        // removal names the node by that.
        let (txn, pages) = store.begin();
        let found = Base::find(&*pages, ROOT, b"c").expect("a read");
        let (identity, record) = found.expect("the child");
        let place = record.cell;
        txn.place(ROOT, b"c", Handle { identity, place });
        let top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
        let write = merk(ROOT, std::slice::from_ref(&top), &[b"c"], RootPut::Keep);
        Store::apply(&txn, &pages, &[write], &[]).expect("a batch");
        txn.commit().expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"m") && !store.in_pages(ROOT, b"c"));
    };
    assert!(fails_without_its_rule(Fault::RemovedWithNoPlace, scenario));
}

#[test]
fn a_root_that_moves_to_a_node_of_the_pages_is_stated_with_its_place() {
    // Of a Merk that nothing hosts.
    let alone = || {
        let store = Store::new();
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
        let nodes = [top, child];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"m")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        store.hand_over_elsewhere(1);
        // The root goes, and its child, which no commit writes, is the
        // root.
        let write = merk(ROOT, &[], &[b"m"], RootPut::Set(Some(b"c")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"c") && !store.in_pages(ROOT, b"m"));
    };
    assert!(fails_without_its_rule(Fault::RootOfPagesUnplaced, alone));
    // Of a Merk under a host, which is stated again with it.
    let hosted = || {
        let store = Store::with_a_hosted_merk();
        store.hand_over_elsewhere(1);
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let below = merk(UNDER, &[], &[b"m"], RootPut::Set(Some(b"c")));
        store.commit(&[above, below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"c") && !store.in_pages(UNDER, b"m"));
    };
    assert!(fails_without_its_rule(Fault::RootOfPagesUnplaced, hosted));
}

/// What the pages under the newest view have at the place of the node
/// `h` where `UNDER` hung.
fn under_the_host(store: &Store) -> PagesHosted {
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let host = HostName {
        subtree: ROOT,
        key: b"h"[..].into(),
        position: 0,
    };
    Base::hosted(&**pages, UNDER, &host, None).expect("a read of the pages")
}

#[test]
fn a_dropped_merk_names_its_root_in_the_pages_by_its_place() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        store.hand_over_elsewhere(1);
        // The root moves to a node that no commit writes: the pages
        // name another root for the Merk than the commits do.
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let below = merk(UNDER, &[], &[b"m"], RootPut::Set(Some(b"c")));
        store.commit(&[above, below], &[]).expect("a commit");
        // The Merk is dropped before the next hand-over, and its host
        // is written with nothing under it.
        let host = Store::host(&ONE, &[]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let drop = [SubtreeWrite::Drop { subtree: UNDER }];
        store.commit(&[above], &drop).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"h"));
        assert_eq!(under_the_host(&store), PagesHosted::Nothing);
    };
    assert!(fails_without_its_rule(Fault::DroppedRootUnplaced, scenario));
}

#[test]
fn a_host_that_keeps_what_its_page_hosts_hosts_no_merk_that_is_dropped() {
    let store = Store::with_a_hosted_merk();
    assert_ne!(under_the_host(&store), PagesHosted::Nothing);
    // The host is written with nothing under it: its record says
    // nothing of what it hosts, and keeps what its page has.
    let host = Store::host(&TWO, &[]);
    let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
    let drop = [SubtreeWrite::Drop { subtree: UNDER }];
    store.commit(&[above], &drop).expect("a commit");
    store.hand_over();
    assert!(store.in_pages(ROOT, b"h"));
    assert_eq!(under_the_host(&store), PagesHosted::Nothing);
}

#[test]
fn a_merk_that_is_entered_apart_from_the_put_of_its_host_is_named_at_the_hand_over() {
    let unit = Unit {
        subtree: UNDER,
        column: Column::Aux,
    };
    let scenario = || {
        let store = Store::new();
        let (txn, pages) = store.begin();
        // The host is put with nothing said of what it hosts, and the
        // subtree is entered by a batch that does not put the host: no
        // record names the Merk, which has a flat record and no node.
        let host = put(b"h", &ONE, ValuePut::Value(b"a tree"), None);
        let above = merk(
            ROOT,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"h")),
        );
        Store::apply(&txn, &pages, &[above], &[]).expect("a batch");
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let record = [RecordWrite::Put {
            unit,
            key: b"k",
            value: b"a flat record",
        }];
        let batch = Batch {
            records: &record,
            subtrees: &enter,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.expect("a batch");
        txn.commit().expect("a commit");
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let read = Base::record(&**pages, unit, b"k").expect("a read of the pages");
        assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
    };
    assert!(fails_without_its_rule(Fault::MadeMerkUnnamed, scenario));
}

/// The flat records of the subtree of `UNDER`, in a column that a clear
/// leaves.
const KEPT: Unit = Unit {
    subtree: UNDER,
    column: Column::Aux,
};

/// A store whose pages hold the Merk of `UNDER` with a flat record, and
/// a group that holds the move of that Merk to `MOVED`. Gives back the
/// store, and the key of the row that the pages hold of the record.
fn moved_in_the_group() -> (Store, Vec<u8>) {
    let store = Store::with_a_hosted_merk();
    let (txn, pages) = store.begin();
    let record = [RecordWrite::Put {
        unit: KEPT,
        key: b"k",
        value: b"a flat record",
    }];
    let batch = Batch {
        records: &record,
        ..Batch::default()
    };
    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
    applied.expect("a batch");
    txn.commit().expect("a commit");
    store.hand_over();
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
    let merk = entry.and_then(|entry| entry.merk).expect("the Merk");
    let row = row_key(KEPT, merk.generation, b"k").expect("a row");
    assert_eq!(
        store.pages.row(&row).as_deref(),
        Some(&b"a flat record"[..])
    );
    // The move: the host `h` goes and the host `j` names the Merk.
    let (txn, pages) = store.begin();
    let moved = move_under_j(&pages);
    let mut host = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[MOVED]);
    let above = merk_of_the_host(&host, &[b"h"], RootPut::Set(Some(b"j")));
    Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
    txn.commit().expect("a commit");
    (store, row)
}

/// The move of the Merk of `UNDER`, which the pages have under the node
/// `h`, to `MOVED` under the node `j`, dated at the read of `h`.
fn move_under_j(pages: &Arc<dyn Epoch>) -> [SubtreeWrite<'static>; 1] {
    let found = Base::find(&**pages, ROOT, b"h").expect("a read");
    let (identity, host) = found.expect("the host");
    let place = host.cell;
    let read = Handle { identity, place };
    [SubtreeWrite::Move {
        from: UNDER,
        to: MOVED,
        host: HostPut {
            subtree: ROOT,
            key: b"j",
            position: 0,
        },
        read: Some(read.carried()),
        below: &[],
    }]
}

/// A batch moves the Merk that the node `h` hosts under the node `j`
/// and puts `h` again as a node that hosts nothing: so two trees
/// change places of which one has no Merk. The record of `h` in the
/// pages names the Merk. The put states that `h` hosts nothing, one
/// node names the Merk in the new pages, and a Merk that is entered
/// under `h` afterwards is named there.
#[test]
fn a_node_that_a_move_takes_its_merk_from_and_that_is_put_again_names_it_no_more() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let (txn, pages) = store.begin();
        let moved = move_under_j(&pages);
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[MOVED]);
        let mut old = Store::host(&TWO, &[]);
        old.right = link(b"j", &ONE);
        let nodes = [old, new];
        let above = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"h")));
        Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
        txn.commit().expect("a commit");
        store.hand_over();
        assert!(store.in_pages(MOVED, b"m") && store.in_pages(MOVED, b"c"));
        {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
            assert!(entry.is_none(), "{entry:?}");
        }
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut old = Store::host(&ONE, &[UNDER]);
        old.right = link(b"j", &ONE);
        let above = merk_of_the_host(&old, &[], RootPut::Keep);
        let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"n") && !store.in_pages(UNDER, b"m"));
        assert!(store.in_pages(MOVED, b"m") && store.in_pages(MOVED, b"c"));
        assert_eq!(store.session.refused_unstated_hosts(), 0);
    };
    assert!(fails_without_its_rule(Fault::OldHostKeepsItsCell, scenario));
}

/// A batch moves the Merk that the node `h` hosts under the node `j`
/// and states nothing of what `h` hosts from then on: it does not
/// write `h`, or it puts `h` as a node that keeps what it hosts. The
/// record of `h` in the pages names the Merk, and so would the record
/// of `j`. The commit is taken, and the hand-over is refused by name,
/// tried or carried out, and counted; the pages stay as they were. No
/// caller of the engine makes such a batch: a move there removes the
/// node of the old host or puts it with what it hosts.
#[test]
fn a_moved_merk_that_its_host_before_names_still_is_refused_by_name_at_the_hand_over() {
    for put_again in [false, true] {
        let store = Store::with_a_hosted_merk();
        let (txn, pages) = store.begin();
        let moved = move_under_j(&pages);
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[MOVED]);
        new.left = link(b"h", &TWO);
        let old = put(b"h", &TWO, ValuePut::Value(b"a tree"), None);
        let nodes = [old, new];
        let nodes = match put_again {
            true => &nodes[..],
            false => &nodes[1..],
        };
        let above = merk(ROOT, nodes, &[], RootPut::Set(Some(b"j")));
        Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
        txn.commit().expect("a commit");
        let pages_before = store.pages.len();
        let by_name = |refused: Result<bool, WriterError>| match refused {
            Err(WriterError::HandOver(why)) => assert!(
                why.contains("before its move names it still"),
                "put again {put_again}: {why}"
            ),
            other => panic!("put again {put_again}: {other:?}"),
        };
        by_name(store.pages.would_hand_over(&store.session).map(|()| false));
        by_name(store.pages.hand_over(&store.session));
        assert_eq!(store.session.refused_unstated_hosts(), 2);
        assert_eq!(store.pages.len(), pages_before, "put again {put_again}");
        assert!(store.in_pages(UNDER, b"m"), "put again {put_again}");
    }
}

/// The change set of the base Merk that puts `host` and removes
/// `removed`.
fn merk_of_the_host<'a>(
    host: &'a NodePut<'a>,
    removed: &'a [&'a [u8]],
    root: RootPut<'a>,
) -> MerkWrite<'a> {
    merk(ROOT, std::slice::from_ref(host), removed, root)
}

/// The key of the row that a record of `KEPT` has under `MOVED`, where
/// the Merk keeps the generation that `row` names.
fn row_under_moved(row: &[u8]) -> Vec<u8> {
    let head = row_key(KEPT, generation_of(row), b"").expect("a row");
    assert!(row.starts_with(&head));
    let unit = Unit {
        subtree: MOVED,
        column: Column::Aux,
    };
    row_key(unit, generation_of(row), &row[head.len()..]).expect("a row")
}

/// The generation that the row `row` of a record is of.
fn generation_of(row: &[u8]) -> lignin_tree::layer::Generation {
    match lignin_format::v2::rows::Row::of(row).expect("a row") {
        lignin_format::v2::rows::Row::Record { generation, .. } => generation,
        other => panic!("no row of a record: {other:?}"),
    }
}

#[test]
fn a_merk_that_is_moved_and_cleared_in_one_group_has_its_flat_records_under_its_own_prefix() {
    let (store, row) = moved_in_the_group();
    let clear = [SubtreeWrite::Clear { subtree: MOVED }];
    let mut host = put(b"j", &TWO, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[MOVED]);
    let above = merk_of_the_host(&host, &[], RootPut::Keep);
    store.commit(&[above], &clear).expect("a commit");
    store.hand_over();
    // The clear takes the nodes and leaves the flat records of the
    // other columns: the pages have them under the prefix that the Merk
    // stands under, and no more under the one it came from.
    assert!(!store.in_pages(MOVED, b"m") && !store.in_pages(MOVED, b"c"));
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let unit = Unit {
        subtree: MOVED,
        column: Column::Aux,
    };
    let read = Base::record(&**pages, unit, b"k").expect("a read of the pages");
    assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
    assert_eq!(store.pages.row(&row), None);
}

#[test]
fn a_merk_that_is_moved_and_dropped_in_one_group_leaves_its_rows_where_they_lay() {
    let (store, row) = moved_in_the_group();
    let drop = [SubtreeWrite::Drop { subtree: MOVED }];
    let above = merk(ROOT, &[], &[b"j"], RootPut::Set(None));
    store.commit(&[above], &drop).expect("a commit");
    store.hand_over();
    // Nothing is entered under either prefix, and no node of the Merk
    // is read.
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    for subtree in [UNDER, MOVED] {
        let entry = Base::entry(&**pages, subtree).expect("a read of the pages");
        assert!(entry.is_none(), "{subtree:?}");
    }
    // The commit of the move states no row, and the hand-over writes
    // the rows of a Merk anew only where the Merk stands: the row of
    // the dropped Merk stays under the prefix that the Merk came from,
    // where nothing reads it, and the drop names the prefix that the
    // Merk was dropped under. A commit that states the rows of its
    // move removes this row with the drop.
    assert_eq!(
        store.pages.row(&row).as_deref(),
        Some(&b"a flat record"[..])
    );
    assert_eq!(store.pages.row(&row_under_moved(&row)), None);
}

#[test]
fn a_child_that_is_put_with_nothing_changed_is_linked_by_the_place_of_its_page() {
    let store = Store::new();
    let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
    top.left = link(b"c", &ONE);
    let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
    let nodes = [top, child];
    let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"m")));
    store.commit(&[write], &[]).expect("a commit");
    store.hand_over();
    store.hand_over_elsewhere(1);
    // The child is put as it is: its entry changes nothing, and the
    // group leaves it out. Its parent, whose hash changes, links it.
    let mut top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
    top.left = link(b"c", &ONE);
    let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
    let nodes = [top, child];
    let write = merk(ROOT, &nodes, &[], RootPut::Keep);
    store.commit(&[write], &[]).expect("a commit");
    store.hand_over();
    assert!(store.in_pages(ROOT, b"m") && store.in_pages(ROOT, b"c"));
}

/// The prefix of a subtree under the node `q` of the Merk of `UNDER`,
/// and the one it has once that Merk stands under `MOVED`.
const INNER: Subtree = Subtree::new([7; 32]);
const INNER_MOVED: Subtree = Subtree::new([8; 32]);

/// A Merk under the node `q` of a moved Merk, entered where the move
/// left a Merk with no node behind: the host `q`, which the move did
/// not write, names that Merk in the pages still. With `asked` the
/// pages are asked what is entered there.
fn entered_where_a_move_left_a_merk(asked: bool) -> Result<(), WriterError> {
    let store = Store::new();
    let hosts = [
        HOST,
        HostPut {
            subtree: UNDER,
            key: b"q",
            position: 0,
        },
    ];
    let enter = [UNDER, INNER].map(|subtree| SubtreeWrite::Enter {
        subtree,
        tree_type: &[0],
        host: Some(hosts[usize::from(subtree == INNER)]),
    });
    let host = Store::host(&ONE, &[UNDER]);
    let mut inner = put(b"q", &ONE, ValuePut::Value(b"a tree"), None);
    inner.hosted = Hosted::Set(&[INNER]);
    let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
    let below = merk(
        UNDER,
        std::slice::from_ref(&inner),
        &[],
        RootPut::Set(Some(b"q")),
    );
    store.commit(&[above, below], &enter).expect("a commit");
    store.hand_over();
    // The move names nothing below: the Merk under `q` has no node and
    // is left.
    let (txn, pages) = store.begin();
    let found = Base::find(&*pages, ROOT, b"h").expect("a read");
    let (identity, read) = found.expect("the host");
    let place = read.cell;
    let moved = [SubtreeWrite::Move {
        from: UNDER,
        to: MOVED,
        host: HostPut {
            subtree: ROOT,
            key: b"j",
            position: 0,
        },
        read: Some(Handle { identity, place }.carried()),
        below: &[],
    }];
    let mut host = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[MOVED]);
    let above = merk_of_the_host(&host, &[b"h"], RootPut::Set(Some(b"j")));
    Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
    txn.commit().expect("a commit");
    store.hand_over();
    // A subtree is entered under `q` where the Merk stands now.
    let enter = [SubtreeWrite::Enter {
        subtree: INNER_MOVED,
        tree_type: &[0],
        host: Some(HostPut {
            subtree: MOVED,
            key: b"q",
            position: 0,
        }),
    }];
    // Every node on the way from the base root is written, as a
    // change of a hash writes it.
    let mut host = put(b"j", &TWO, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[MOVED]);
    let top = merk_of_the_host(&host, &[], RootPut::Keep);
    let mut inner = put(b"q", &TWO, ValuePut::Value(b"a tree"), None);
    inner.hosted = Hosted::Set(&[INNER_MOVED]);
    let above = merk(MOVED, std::slice::from_ref(&inner), &[], RootPut::Keep);
    let node = put(b"u", &ONE, ValuePut::Value(b"under"), None);
    let below = merk(
        INNER_MOVED,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"u")),
    );
    if asked {
        plant(Some(Fault::PagesSayWhatIsEntered));
    }
    let entered = store.commit(&[top, above, below], &enter);
    plant(None);
    entered?;
    store.hand_over();
    assert!(store.in_pages(INNER_MOVED, b"u"));
    Ok(())
}

#[test]
fn a_place_that_a_host_names_where_a_move_left_a_merk_is_no_subtree_that_is_entered() {
    assert_eq!(entered_where_a_move_left_a_merk(false), Ok(()));
    let refused = WriterError::Batch(BatchError::Entered {
        subtree: INNER_MOVED,
    });
    assert_eq!(entered_where_a_move_left_a_merk(true), Err(refused));
}

#[test]
fn a_merk_that_is_entered_where_one_was_dropped_takes_its_place_in_a_host_that_keeps_its_page() {
    let store = Store::with_a_hosted_merk();
    // The Merk under the host goes, and the host is written with
    // nothing said of what it hosts: its record keeps what its page has.
    let host = Store::host(&TWO, &[]);
    let above = merk_of_the_host(&host, &[], RootPut::Keep);
    let drop = [SubtreeWrite::Drop { subtree: UNDER }];
    store.commit(&[above], &drop).expect("a commit");
    // Another subtree is entered under the same node, by a batch that
    // does not put the node: the hand-over names it there.
    let unit = Unit {
        subtree: MOVED,
        column: Column::Aux,
    };
    let enter = [SubtreeWrite::Enter {
        subtree: MOVED,
        tree_type: &[0],
        host: Some(HOST),
    }];
    let record = [RecordWrite::Put {
        unit,
        key: b"k",
        value: b"a flat record",
    }];
    let batch = Batch {
        records: &record,
        subtrees: &enter,
        ..Batch::default()
    };
    let (txn, pages) = store.begin();
    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
    applied.expect("a batch");
    txn.commit().expect("a commit");
    store.hand_over();
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let read = Base::record(&**pages, unit, b"k").expect("a read of the pages");
    assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
    assert!(!store.in_pages(MOVED, b"m"));
}

/// A Merk that a hand-over wrote has its nodes in the pages and none in
/// the layer. A cursor over the data column of its subtree and a read
/// of a flat record there ask whether the Merk may hold a node, and the
/// root that is stated of it answers: the pages are not asked what is
/// entered. A Merk that was entered and never written holds none.
#[test]
fn a_merk_that_a_hand_over_wrote_is_known_to_hold_its_nodes() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let (txn, pages) = store.begin();
        let view = txn.pin();
        for (subtree, holds) in [(ROOT, true), (UNDER, true), (ELSEWHERE, false)] {
            let now = txn.holds_nodes(&*pages, subtree);
            let at_a_view = txn.holds_nodes_at(&*pages, &view, subtree);
            let committed = txn.committed_holds_nodes(&*pages, subtree);
            let answers = [now, at_a_view, committed].map(|holds| holds.expect("an answer"));
            assert_eq!(answers, [holds; 3], "{subtree:?}");
        }
    };
    assert!(fails_without_its_rule(Fault::NoNodeOfAMadeMerk, scenario));
}

/// The tree type of a tree that keeps flat records, as the session of
/// the test below is told it.
const FLAT: &[u8] = &[7];

fn keeps_flat(tree_type: &[u8]) -> bool {
    tree_type == FLAT
}

/// The Merk under a tree that keeps flat records is opened with no
/// root, whatever it holds: each change set states a root of one node,
/// and the node that was the root is linked by nothing. The pages keep
/// such a node as a flat row of the data column, with the bytes that
/// the maker of the tree has for it, and a group holds no entry that no
/// root reaches. So the hand-over states the node as a row: one that a
/// hand-over before wrote as a record of the Merk, whose record is
/// removed, and one that the same group made.
#[test]
fn a_record_that_no_node_links_is_handed_over_as_a_flat_row() {
    for between in [true, false] {
        let scenario = || {
            let store = Store::told(|session| session.with_flat_kinds(keeps_flat));
            let enter = [SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: FLAT,
                host: Some(HOST),
            }];
            let host = Store::host(&ONE, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
            let first = put(b"m", &ONE, ValuePut::Value(b"first"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&first),
                &[],
                RootPut::Set(Some(b"m")),
            );
            store.commit(&[above, below], &enter).expect("a commit");
            if between {
                store.hand_over();
                assert!(store.in_pages(UNDER, b"m"));
            }
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
            let second = put(b"b", &TWO, ValuePut::Value(b"second"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&second),
                &[],
                RootPut::Set(Some(b"b")),
            );
            store.commit(&[above, below], &[]).expect("a commit");
            store.hand_over();
            // The tree of the Merk is the second node, and the first is
            // a row of its data column.
            assert!(store.in_pages(UNDER, b"b"));
            assert!(!store.in_pages(UNDER, b"m"));
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
            let merk = entry.and_then(|entry| entry.merk).expect("the Merk");
            assert!(merk.unlinked, "the Merk says that it holds such a record");
            assert_eq!(store.session.made_whole()[3], 1, "one node was made a row");
            let row = row_key(Unit::data(UNDER), merk.generation, b"m").expect("a row");
            assert_eq!(
                store.pages.row(&row).as_deref(),
                Some(&b"the node m with first"[..])
            );
        };
        assert!(
            fails_without_its_rule(Fault::UnlinkedLeftAsEntries, scenario),
            "with a hand-over between: {between}"
        );
    }
}

/// The pages find a Merk through its host, at the place where the
/// record of the host names it. A commit states a host again with its
/// two Merks in the other order: after the hand-over each prefix is
/// read as its own Merk, since the new pages are told the host of every
/// Merk that the commits of the group touched, at the place it has now.
/// The pages before the hand-over go on finding each Merk at the place
/// it had in them.
#[test]
fn a_host_that_names_its_merks_in_another_order_is_told_to_the_new_pages() {
    let scenario = || {
        let store = Store::new();
        let second = HostPut {
            position: 1,
            ..HOST
        };
        let enter = [
            SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            },
            SubtreeWrite::Enter {
                subtree: MOVED,
                tree_type: &[0],
                host: Some(second),
            },
        ];
        let host = Store::host(&ONE, &[UNDER, MOVED]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let (u, v) = (
            put(b"u", &ONE, ValuePut::Value(b"of the first"), None),
            put(b"v", &TWO, ValuePut::Value(b"of the second"), None),
        );
        let one = merk(
            UNDER,
            std::slice::from_ref(&u),
            &[],
            RootPut::Set(Some(b"u")),
        );
        let two = merk(
            MOVED,
            std::slice::from_ref(&v),
            &[],
            RootPut::Set(Some(b"v")),
        );
        store.commit(&[above, one, two], &enter).expect("a commit");
        store.hand_over();
        let (_held, before) = store.begin();
        // The host again, with its Merks in the other order.
        let anew = [(UNDER, 1), (MOVED, 0)].map(|(subtree, position)| SubtreeWrite::Convert {
            subtree,
            tree_type: &[0],
            position: Some(position),
        });
        let host = Store::host(&TWO, &[MOVED, UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        store.commit(&[above], &anew).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"u") && !store.in_pages(UNDER, b"v"));
        assert!(store.in_pages(MOVED, b"v") && !store.in_pages(MOVED, b"u"));
        let found = |subtree: Subtree, key: &[u8]| {
            let found = Base::find(&*before, subtree, key);
            found.expect("a read of the pages before").is_some()
        };
        assert!(found(UNDER, b"u") && found(MOVED, b"v"));
    };
    assert!(fails_without_its_rule(Fault::HostsToldOnce, scenario));
    assert!(fails_without_its_rule(Fault::StatedAnewUnnamed, scenario));
}

/// The record of a host has the tree type of each Merk that it hosts.
/// A commit states a Merk that lies in the pages anew, as a tree of
/// another type: the pages of the next hand-over say that type of it.
#[test]
fn a_merk_that_is_stated_anew_has_its_tree_type_in_the_new_pages() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let kind = |store: &Store| {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
            entry.expect("the Merk is entered").tree_type.to_vec()
        };
        assert_eq!(kind(&store), [0]);
        let anew = [SubtreeWrite::Convert {
            subtree: UNDER,
            tree_type: &[4],
            position: Some(0),
        }];
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        store.commit(&[above], &anew).expect("a commit");
        store.hand_over();
        assert_eq!(kind(&store), [4]);
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
    };
    assert!(fails_without_its_rule(Fault::StatedAnewUnnamed, scenario));
}

/// A hand-over leaves no record of the pages where no reader finds it.
/// A change set that is told tight states another root of a Merk and
/// says nothing of the node that was its root: the root that it states
/// does not link that node, which is neither removed nor a flat record
/// from here on. The hand-over is refused by name, and the pages are
/// as they were.
#[test]
fn a_root_that_does_not_link_the_root_of_the_pages_is_refused_at_the_hand_over() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let other = put(b"n", &TWO, ValuePut::Value(b"other"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&other),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store.commit(&[above, below], &[]).expect("a commit");
        let why = match store.pages.hand_over(&store.session) {
            Err(WriterError::HandOver(why)) => why,
            other => panic!("the hand-over ended as {other:?}"),
        };
        assert!(
            why.contains("does not link the root it has in the pages"),
            "{why}"
        );
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        assert!(!store.in_pages(UNDER, b"n"));
    };
    assert!(fails_without_its_rule(Fault::RootOfThePagesLeft, scenario));
}

/// A clear gives its Merk another generation, and the record of the
/// host is what names a Merk by its generation in the pages. A commit
/// clears a Merk and writes nothing of the node that hosts it, which
/// lies under the root of its own Merk: the hand-over states that node
/// and the root over it as their pages have them, and the host names
/// the Merk that the clear left.
#[test]
fn a_clear_whose_commit_states_no_host_is_handed_over_with_the_way_to_the_host() {
    let scenario = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &ONE);
        let host = Store::host(&ONE, &[UNDER]);
        let above = [over, host];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
        let below = [top, child];
        let below = merk(UNDER, &below, &[], RootPut::Set(Some(b"m")));
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        let generation = |store: &Store| {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
            let merk = entry.and_then(|entry| entry.merk).expect("the Merk");
            (merk.generation, merk.root.is_some())
        };
        let (before, rooted) = generation(&store);
        assert!(rooted);
        let clear = [SubtreeWrite::Clear { subtree: UNDER }];
        store.commit(&[], &clear).expect("a commit");
        store.hand_over();
        let (after, rooted) = generation(&store);
        assert!(after != before && !rooted, "the Merk that the clear left");
        assert!(!store.in_pages(UNDER, b"m") && !store.in_pages(UNDER, b"c"));
        assert!(store.in_pages(ROOT, b"k") && store.in_pages(ROOT, b"h"));
        assert_eq!(
            store.session.made_whole()[4],
            2,
            "the host and the root over it"
        );
        // The Merk is written into after it, with its host.
        let host = Store::host(&TWO, &[UNDER]);
        let mut over = put(b"k", &TWO, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &TWO);
        let above = [over, host];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
        let node = put(b"n", &TWO, ValuePut::Value(b"after the clear"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store.commit(&[above, below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"n") && !store.in_pages(UNDER, b"m"));
        assert_eq!(generation(&store), (after, true));
    };
    assert!(fails_without_its_rule(Fault::WayNotBrought, scenario));
}

/// A hand-over that fails after the maker has written its pages leaves
/// the store as it was, and the session with the commits to hand over:
/// the next hand-over makes the pages that this one would have made,
/// with the numbers and at the places it would have given them. The
/// maker is given numbers and places while it writes, so the write-back
/// is made in a copy of the store.
#[test]
fn a_hand_over_that_fails_in_its_write_back_leaves_the_store_as_it_was() {
    let scenario = || {
        let made = |refused: bool| {
            let store = Store::with_a_hosted_merk();
            let pages_before = store.pages.len();
            let hash = [7; 32];
            let node = put(b"e", &hash, ValuePut::Value(&hash), None);
            let write = merk(
                ELSEWHERE,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"e")),
            );
            store.commit(&[write], &[]).expect("a commit");
            if refused {
                store.pages.refuse_the_next_write_back();
                let handed = store.pages.hand_over(&store.session);
                assert!(
                    matches!(handed, Err(WriterError::HandOver(_))),
                    "{handed:?}"
                );
                assert_eq!(store.pages.len(), pages_before);
                assert!(!store.in_pages(ELSEWHERE, b"e"));
            }
            store.hand_over();
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let found = Base::find(&**pages, ELSEWHERE, b"e").expect("a read of the pages");
            let (_, record) = found.expect("the node that the commit made");
            (record.cell, store.pages.len())
        };
        assert_eq!(made(true), made(false));
    };
    assert!(fails_without_its_rule(
        Fault::WriteBackIntoTheStore,
        scenario
    ));
}

/// A hand-over that is only tried answers what the hand-over would,
/// and leaves the store and the session as they were: the commits are
/// handed over afterwards to the pages, the numbers and the places that
/// they would have had with no try before. A group that a hand-over
/// refuses is refused by the try with the same words, as often as it
/// is asked.
#[test]
fn a_hand_over_that_is_tried_answers_as_the_hand_over_and_changes_nothing() {
    let scenario = || {
        let made = |tried: bool| {
            let store = Store::with_a_hosted_merk();
            let pages_before = store.pages.len();
            let hash = [7; 32];
            let node = put(b"e", &hash, ValuePut::Value(&hash), None);
            let write = merk(
                ELSEWHERE,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"e")),
            );
            store.commit(&[write], &[]).expect("a commit");
            if tried {
                for _ in 0..2 {
                    let would = store.pages.would_hand_over(&store.session);
                    assert_eq!(would, Ok(()));
                    assert_eq!(store.pages.len(), pages_before);
                    assert!(!store.in_pages(ELSEWHERE, b"e"));
                }
            }
            store.hand_over();
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let found = Base::find(&**pages, ELSEWHERE, b"e").expect("a read of the pages");
            let (_, record) = found.expect("the node that the commit made");
            (record.cell, store.pages.len(), store.session.made_whole())
        };
        assert_eq!(made(true), made(false));
    };
    assert!(fails_without_its_rule(Fault::TrialIntoTheStore, scenario));
    // A group that the hand-over refuses: a node of a Merk that no
    // element hosts, told again behind the hand-over of that Merk.
    let store = Store::new();
    store.hand_over_elsewhere(1);
    let again = put(b"e", &TWO, ValuePut::Value(b"told again"), None);
    let write = merk(ELSEWHERE, std::slice::from_ref(&again), &[], RootPut::Keep);
    store.commit(&[write], &[]).expect("a commit");
    let pages_before = store.pages.len();
    let said = |refused: Result<(), WriterError>| format!("{:?}", refused.expect_err("a refusal"));
    let first = said(store.pages.would_hand_over(&store.session));
    assert!(first.contains("is reached from no root"), "{first}");
    assert_eq!(said(store.pages.would_hand_over(&store.session)), first);
    let handed = store.pages.hand_over(&store.session).map(|_| ());
    assert_eq!(said(handed), first);
    assert_eq!(store.pages.len(), pages_before);
}

/// The way to a host that no commit states starts at the root of its
/// Merk as the view has it. A group names a root by its identity alone,
/// and a commit of the same group may have made that root: a node `z`
/// over the root `k` that the pages have. Its key is in its entry of
/// the group, and the way goes from it through the records of the
/// pages to the host.
#[test]
fn the_way_to_a_host_starts_at_a_root_that_a_commit_of_its_group_made() {
    let scenario = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &ONE);
        let host = Store::host(&ONE, &[UNDER]);
        let above = [over, host];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
        let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(ROOT, b"h"));
        // One group: a clear that states nothing of the host, and a
        // commit that makes a root over the root of the host's Merk.
        let clear = [SubtreeWrite::Clear { subtree: UNDER }];
        store.commit(&[], &clear).expect("a commit");
        let mut made = put(b"z", &TWO, ValuePut::Value(b"a root"), None);
        made.left = link(b"k", &ONE);
        let above = merk(
            ROOT,
            std::slice::from_ref(&made),
            &[],
            RootPut::Set(Some(b"z")),
        );
        store.commit(&[above], &[]).expect("a commit");
        store.hand_over();
        assert!(!store.in_pages(UNDER, b"m"));
        for key in [&b"z"[..], b"k", b"h"] {
            assert!(store.in_pages(ROOT, key), "{key:?}");
        }
        assert_eq!(
            store.session.made_whole()[4],
            2,
            "the host and the node over it"
        );
        // The Merk is written into after it, with its host.
        let host = Store::host(&TWO, &[UNDER]);
        let mut over = put(b"k", &TWO, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &TWO);
        let mut top = put(b"z", &ONE, ValuePut::Value(b"a root"), None);
        top.left = link(b"k", &TWO);
        let above = [top, over, host];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"z")));
        let node = put(b"n", &TWO, ValuePut::Value(b"after the clear"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store.commit(&[above, below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"n") && !store.in_pages(UNDER, b"m"));
    };
    assert!(fails_without_its_rule(
        Fault::RootKeyOfThePagesAlone,
        scenario
    ));
}

/// Pages keep a node that no node of its Merk links as a flat record,
/// and a flat record hosts nothing. A change set that leaves a node
/// which hosts a Merk with no link to it is refused where it is
/// applied, by the name that a batch over the store's own pages is
/// refused with, and nothing of its batch is taken: the root that it
/// leaves for a root of one node, and the node under such a root.
#[test]
fn a_change_set_that_leaves_a_node_which_hosts_a_merk_is_refused_before_its_commit() {
    for under_the_root in [false, true] {
        let scenario = || {
            let store = Store::new();
            let enter = [SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&ONE, &[UNDER]);
            let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
            over.left = link(b"h", &ONE);
            let (above, top): (Vec<NodePut<'_>>, &[u8]) = match under_the_root {
                true => (vec![over, host], b"k"),
                false => (vec![host], b"h"),
            };
            let above = merk(ROOT, &above, &[], RootPut::Set(Some(top)));
            let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"m")),
            );
            store.commit(&[above, below], &enter).expect("a commit");
            store.hand_over();
            // A root of one node, which says nothing of the root before.
            let alone = put(b"n", &TWO, ValuePut::Value(b"alone"), None);
            let write = merk(
                ROOT,
                std::slice::from_ref(&alone),
                &[],
                RootPut::Set(Some(b"n")),
            );
            let (txn, pages) = store.begin();
            let refused = Store::apply(&txn, &pages, &[write], &[]);
            assert!(
                matches!(
                    refused,
                    Err(WriterError::Batch(BatchError::HostUnlinked { subtree })) if subtree == ROOT
                ),
                "{refused:?}"
            );
            assert!(txn.is_empty());
            // The same root is taken where it removes the host with the
            // Merk under it.
            let removed: [&[u8]; 2] = [b"h", b"k"];
            let removed = match under_the_root {
                true => &removed[..],
                false => &removed[..1],
            };
            let alone = put(b"n", &TWO, ValuePut::Value(b"alone"), None);
            let write = merk(
                ROOT,
                std::slice::from_ref(&alone),
                removed,
                RootPut::Set(Some(b"n")),
            );
            let drop = [SubtreeWrite::Drop { subtree: UNDER }];
            store.commit(&[write], &drop).expect("a commit");
            store.hand_over();
            assert!(store.in_pages(ROOT, b"n") && !store.in_pages(ROOT, b"h"));
        };
        assert!(
            fails_without_its_rule(Fault::LeftHostTaken, scenario),
            "the host under the root that is left: {under_the_root}"
        );
    }
    // A node that is put with a link less than it had lets go of the
    // child: the root stays, and the host is neither removed nor
    // linked by another node.
    let let_go = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &ONE);
        let above = [host, over];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
        let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        let over = put(b"k", &TWO, ValuePut::Value(b"over nothing"), None);
        let write = merk(ROOT, std::slice::from_ref(&over), &[], RootPut::Keep);
        let (txn, pages) = store.begin();
        let refused = Store::apply(&txn, &pages, &[write], &[]);
        assert!(
            matches!(
                refused,
                Err(WriterError::Batch(BatchError::HostUnlinked { subtree })) if subtree == ROOT
            ),
            "{refused:?}"
        );
        assert!(txn.is_empty());
        // The same put is taken where the change set removes the host
        // with the Merk under it, and where it keeps the link.
        let removed: [&[u8]; 1] = [b"h"];
        let over = put(b"k", &TWO, ValuePut::Value(b"over nothing"), None);
        let write = merk(ROOT, std::slice::from_ref(&over), &removed, RootPut::Keep);
        let drop = [SubtreeWrite::Drop { subtree: UNDER }];
        store.commit(&[write], &drop).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"k") && !store.in_pages(ROOT, b"h"));
    };
    assert!(
        fails_without_its_rule(Fault::LeftHostTaken, let_go),
        "a host that the node over it lets go of"
    );
}

/// The refusal of a batch that leaves a host does not stand before a
/// conflict. A batch that was worked out before a commit outside wrote
/// the node over the host states that node as it read it, with its
/// value kept by that read and with no link to the host: the batch is
/// taken, and the commit of its transaction is the conflict. So it is
/// for a batch of a transaction that a commit outside had met before.
#[test]
fn a_change_set_that_leaves_a_host_behind_a_commit_outside_is_answered_as_a_conflict() {
    for met_before in [false, true] {
        let scenario = || {
            let store = Store::new();
            let enter = [SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&ONE, &[UNDER]);
            let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
            over.left = link(b"h", &ONE);
            let above = [host, over];
            let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
            let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"m")),
            );
            store.commit(&[above, below], &enter).expect("a commit");
            store.hand_over();
            let (txn, pages) = store.begin();
            let opened = txn.stamp();
            let found = Base::find(&*pages, ROOT, b"k").expect("a read");
            let (identity, record) = found.expect("the node over the host");
            let read = Handle {
                identity,
                place: record.cell,
            };
            // A commit outside writes the node over the host, with its
            // link.
            let mut outside = put(b"k", &TWO, ValuePut::Value(b"written since"), None);
            outside.left = link(b"h", &ONE);
            let write = merk(ROOT, std::slice::from_ref(&outside), &[], RootPut::Keep);
            store.commit(&[write], &[]).expect("a commit outside");
            // What was worked out before it keeps the value of the node
            // as it was read, under the stamp of that read.
            let kept = |_: Subtree, _: &[u8]| {
                Some(Kept {
                    bytes: b"over the host",
                    read: None,
                    stamp: None,
                })
            };
            let staged = Staged {
                stamp: Some(opened),
                oldest: None,
                kept: &kept,
                made: &|_, _| false,
                tight: true,
            };
            let mut over = put(b"k", &TWO, ValuePut::Keep, Some(read));
            if met_before {
                // With the link, it leaves no host: the commit outside
                // meets the transaction, and the batch that lets go of
                // the host comes after it.
                over.left = link(b"h", &ONE);
            }
            let write = merk(ROOT, std::slice::from_ref(&over), &[], RootPut::Keep);
            let batch = Batch {
                merks: &[write],
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &staged, &*pages).map(|_| ());
            assert_eq!(applied, Ok(()), "the batch from before the commit");
            if met_before {
                let over = put(b"k", &TWO, ValuePut::Value(b"over nothing"), None);
                let write = merk(ROOT, std::slice::from_ref(&over), &[], RootPut::Keep);
                let applied = Store::apply(&txn, &pages, &[write], &[]);
                assert_eq!(applied, Ok(()), "the batch of a transaction that is met");
            }
            assert_eq!(txn.commit().map(|_| ()), Err(WriterError::Conflict));
            // The commit outside stands, and is handed over.
            store.hand_over();
            assert!(store.in_pages(ROOT, b"h") && store.in_pages(UNDER, b"m"));
        };
        assert!(
            fails_without_its_rule(Fault::LeftHostBeforeAConflict, scenario),
            "a transaction that was met before its batch: {met_before}"
        );
    }
    // A commit outside that wrote nothing of what the batch writes
    // leaves the refusal where it is: the batch is behind and leaves
    // the host all the same, and nothing of it is taken.
    let store = Store::new();
    let enter = [SubtreeWrite::Enter {
        subtree: UNDER,
        tree_type: &[0],
        host: Some(HOST),
    }];
    let host = Store::host(&ONE, &[UNDER]);
    let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
    over.left = link(b"h", &ONE);
    let above = [host, over];
    let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
    let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
    let below = merk(
        UNDER,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"m")),
    );
    store.commit(&[above, below], &enter).expect("a commit");
    store.hand_over();
    let (txn, pages) = store.begin();
    let opened = txn.stamp();
    let outside = put(b"m", &ONE, ValuePut::Value(b"written since"), None);
    let write = merk(UNDER, std::slice::from_ref(&outside), &[], RootPut::Keep);
    store.commit(&[write], &[]).expect("a commit outside");
    let over = put(b"k", &TWO, ValuePut::Value(b"over nothing"), None);
    let write = merk(ROOT, std::slice::from_ref(&over), &[], RootPut::Keep);
    let batch = Batch {
        merks: &[write],
        ..Batch::default()
    };
    let refused = txn.apply(&batch, &Staged::at(opened), &*pages);
    assert!(
        matches!(
            refused,
            Err(WriterError::Batch(BatchError::HostUnlinked { subtree })) if subtree == ROOT
        ),
        "{refused:?}"
    );
    assert!(txn.is_empty());
}

/// The mark of a commit that met a transaction goes with the rollback of
/// the write scope whose write it met. A batch of another scope that
/// leaves a host was taken while the mark stood, and stays: the commit
/// of the transaction is refused by the name the batch would have been
/// refused with, and nothing of it is published.
#[test]
fn a_change_set_that_leaves_a_host_is_refused_at_the_commit_where_the_scope_that_was_met_is_rolled_back(
) {
    let scenario = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let mut over = put(b"k", &ONE, ValuePut::Value(b"over the host"), None);
        over.left = link(b"h", &ONE);
        let above = [host, over];
        let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
        let node = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        let (txn, pages) = store.begin();
        let opened = txn.stamp();
        let found = Base::find(&*pages, UNDER, b"m").expect("a read");
        let (identity, record) = found.expect("the node under the host");
        let read = Handle {
            identity,
            place: record.cell,
        };
        // A commit outside tells the node under the host again.
        let outside = put(b"m", &ONE, ValuePut::Value(b"written since"), None);
        let write = merk(UNDER, std::slice::from_ref(&outside), &[], RootPut::Keep);
        store.commit(&[write], &[]).expect("a commit outside");
        // One scope keeps the value of that node by its read from
        // before: the commit outside meets it.
        let first = txn.scope().expect("a write scope");
        let second = txn.scope().expect("a write scope");
        let kept = |_: Subtree, _: &[u8]| {
            Some(Kept {
                bytes: b"top",
                read: None,
                stamp: None,
            })
        };
        let staged = Staged {
            stamp: Some(opened),
            oldest: None,
            kept: &kept,
            made: &|_, _| false,
            tight: true,
        };
        let keep = put(b"m", &TWO, ValuePut::Keep, Some(read));
        let write = merk(UNDER, std::slice::from_ref(&keep), &[], RootPut::Keep);
        let batch = Batch {
            merks: &[write],
            ..Batch::default()
        };
        let applied = first.txn().apply(&batch, &staged, &*pages).map(|_| ());
        assert_eq!(applied, Ok(()), "the batch that is met");
        // The other lets go of the host, and is taken behind the mark.
        let over = put(b"k", &TWO, ValuePut::Value(b"over nothing"), None);
        let write = merk(ROOT, std::slice::from_ref(&over), &[], RootPut::Keep);
        let applied = Store::apply(second.txn(), &pages, &[write], &[]);
        assert_eq!(applied, Ok(()), "the batch that leaves the host");
        first.rollback();
        second.merge();
        let refused = txn.commit();
        assert!(
            matches!(
                refused,
                Err(WriterError::Batch(BatchError::HostUnlinked { subtree })) if subtree == ROOT
            ),
            "{refused:?}"
        );
        assert!(txn.is_empty());
        // The commit outside is handed over, and the host stands.
        store.hand_over();
        assert!(store.in_pages(ROOT, b"h") && store.in_pages(UNDER, b"m"));
    };
    assert!(fails_without_its_rule(Fault::LeftHostCommitted, scenario));
}

/// Over pages, the tree type of a Merk is in the record of its host,
/// and that of a Merk which no element hosts is in its entry among the
/// namespaces, which a statement anew does not write: such a statement
/// is refused where it is applied, and nothing of its batch is taken.
#[test]
fn a_merk_that_no_element_hosts_is_not_stated_anew_over_pages() {
    let store = Store::new();
    let (txn, pages) = store.begin();
    let anew = [SubtreeWrite::Convert {
        subtree: ELSEWHERE,
        tree_type: &[3],
        position: None,
    }];
    let refused = Store::apply(&txn, &pages, &[], &anew);
    assert!(
        matches!(&refused, Err(WriterError::TreeType(why)) if why.contains("is stated anew")),
        "{refused:?}"
    );
    assert!(txn.is_empty());
}

/// A commit can move the root of a Merk to another node of the pages
/// and write nothing of that node: it removes the root, and the node
/// under it is the root from then on. The group names the new root by
/// its identity, no entry of the group has its key, and the pages have
/// another root: the key is the one that the commits stated of the
/// root, under which the pages have this node. A node that a commit of
/// the same group states with nothing over it is held to that root.
#[test]
fn a_root_that_a_commit_moves_to_a_node_it_does_not_write_is_found_by_its_key() {
    let scenario = || {
        let store = Store::new();
        let mut top = put(b"z", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"m", &ONE);
        let mut middle = put(b"m", &ONE, ValuePut::Value(b"middle"), None);
        middle.left = link(b"a", &ONE);
        let leaf = put(b"a", &ONE, ValuePut::Value(b"a leaf"), None);
        let nodes = [top, middle, leaf];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"z")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        // One group: the root moves to `m`, of which nothing is
        // written, and the value of `a` changes with none of its
        // hashes.
        let removed: [&[u8]; 1] = [b"z"];
        let write = merk(ROOT, &[], &removed, RootPut::Set(Some(b"m")));
        store.commit(&[write], &[]).expect("a commit");
        let leaf = put(b"a", &ONE, ValuePut::Value(b"a leaf, told again"), None);
        let write = merk(ROOT, std::slice::from_ref(&leaf), &[], RootPut::Keep);
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        assert!(!store.in_pages(ROOT, b"z"));
        assert!(store.in_pages(ROOT, b"m") && store.in_pages(ROOT, b"a"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let (identity, record) = Base::find(&**pages, ROOT, b"a")
            .expect("a read of the pages")
            .expect("the leaf");
        let at = Handle {
            identity,
            place: record.cell,
        };
        let value = Base::value(&**pages, ROOT, b"a", at).expect("its value");
        assert_eq!(value, b"a leaf, told again");
        assert_eq!(store.session.made_whole()[4], 1, "the root over the leaf");
    };
    assert!(fails_without_its_rule(
        Fault::RootKeyOfThePagesAlone,
        scenario
    ));
}

/// The guard of the pages' root takes a group in which the stated root
/// reaches the root of the pages through a node that no commit wrote.
/// The pages have `m` over `c` over `h`. One commit makes `z` the root
/// over `c`, hangs `m` under `h`, and writes nothing of `c`, whose
/// record in the pages links `h` as before. The hand-over states `c`
/// as its page has it, on the way to `h`, which the commit stated with
/// no stated node over it; the guard then follows the links from `z`
/// through `c` and `h` to `m`, and nothing is left behind.
#[test]
fn a_root_of_the_pages_that_is_linked_through_a_node_no_commit_wrote_is_kept() {
    let scenario = || {
        let store = Store::new();
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let mut middle = put(b"c", &ONE, ValuePut::Value(b"middle"), None);
        middle.right = link(b"h", &ONE);
        let low = put(b"h", &ONE, ValuePut::Value(b"low"), None);
        let nodes = [top, middle, low];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"m")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        let mut made = put(b"z", &TWO, ValuePut::Value(b"a root"), None);
        made.left = link(b"c", &ONE);
        let mut low = put(b"h", &TWO, ValuePut::Value(b"low"), None);
        low.right = link(b"m", &TWO);
        let old = put(b"m", &TWO, ValuePut::Value(b"top"), None);
        let nodes = [made, low, old];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"z")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        for key in [&b"z"[..], b"c", b"h", b"m"] {
            assert!(store.in_pages(ROOT, key), "{key:?}");
        }
    };
    assert!(fails_without_its_rule(Fault::WayNotBrought, scenario));
}

/// A Merk that a group drops leaves with every node, and the drop takes
/// what its root reaches. Under a tree that keeps flat records a change
/// set states a root of one node, and the node that was the root is
/// linked by nothing: where the same group drops the Merk, that node
/// leaves with it. One that a commit of the group made is named no
/// more, and one that the pages have is removed from them.
#[test]
fn a_record_that_no_node_links_leaves_with_a_merk_that_its_group_drops() {
    let scenario = |between: bool| {
        let store = Store::told(|session| session.with_flat_kinds(keeps_flat));
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: FLAT,
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let first = put(b"m", &ONE, ValuePut::Value(b"first"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&first),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        if between {
            store.hand_over();
            assert!(store.in_pages(UNDER, b"m"));
        }
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let second = put(b"b", &TWO, ValuePut::Value(b"second"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&second),
            &[],
            RootPut::Set(Some(b"b")),
        );
        store.commit(&[above, below], &[]).expect("a commit");
        let drop = [SubtreeWrite::Drop { subtree: UNDER }];
        let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
        store.commit(&[above], &drop).expect("a commit");
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
        assert!(entry.is_none(), "nothing is entered under the prefix");
        assert_eq!(store.session.made_whole()[3], 0, "no node was made a row");
    };
    scenario(true);
    assert!(fails_without_its_rule(Fault::UnlinkedLeftAsEntries, || {
        scenario(false);
    }));
}

/// A change set can state one node and nothing over it: the value of
/// the node changes and its hashes do not, so no node on the way to it
/// has anything to say. A group holds no entry that no root reaches:
/// the hand-over states the nodes on the way as their pages have them,
/// up to the root of the Merk and through the node that hosts it.
#[test]
fn a_node_that_is_stated_with_nothing_over_it_is_handed_over_with_the_way_to_it() {
    let scenario = |over: bool| {
        let store = Store::with_a_hosted_merk();
        let child = put(b"c", &ONE, ValuePut::Value(b"the child, told again"), None);
        // With `over` the change set puts the node over it as it is:
        // the layer holds an entry of that node which changed nothing,
        // and no commit states it.
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let nodes = match over {
            true => vec![child, top],
            false => vec![child],
        };
        let below = merk(UNDER, &nodes, &[], RootPut::Keep);
        store.commit(&[below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let (identity, record) = Base::find(&**pages, UNDER, b"c")
            .expect("a read of the pages")
            .expect("the child");
        let at = Handle {
            identity,
            place: record.cell,
        };
        let value = Base::value(&**pages, UNDER, b"c", at).expect("its value");
        assert_eq!(value, b"the child, told again");
        // The root of the Merk and the node that hosts it.
        assert_eq!(store.session.made_whole()[4], 2);
    };
    for over in [false, true] {
        assert!(
            fails_without_its_rule(Fault::WayNotBrought, || scenario(over)),
            "with the node over it told again: {over}"
        );
    }
}

/// A hand-over goes over the Merks that the commits of its group
/// touched. A Merk of which they wrote nothing, under a host that they
/// stated anew with what it hosts and with a node made over it, is in
/// the new pages where it was: its host names it there, and a later
/// commit writes it and is handed over.
#[test]
fn a_merk_that_no_commit_of_the_group_writes_stays_under_a_host_that_is_stated_anew() {
    let store = Store::with_a_hosted_merk();
    let hosted = [UNDER];
    let host = Store::host(&TWO, &hosted);
    let mut over = put(b"k", &TWO, ValuePut::Value(b"over the host"), None);
    over.left = link(b"h", &TWO);
    let above = [host, over];
    let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"k")));
    store.commit(&[above], &[]).expect("a commit");
    store.hand_over();
    assert!(store.in_pages(ROOT, b"k") && store.in_pages(ROOT, b"h"));
    assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
    assert_ne!(under_the_host(&store), PagesHosted::Nothing);
    let child = put(b"c", &TWO, ValuePut::Value(b"child, later"), None);
    let mut top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
    top.left = link(b"c", &TWO);
    let nodes = [child, top];
    let below = merk(UNDER, &nodes, &[], RootPut::Keep);
    let host = Store::host(&ONE, &hosted);
    let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
    store.commit(&[above, below], &[]).expect("a commit");
    store.hand_over();
    assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
    assert_ne!(under_the_host(&store), PagesHosted::Nothing);
}

/// A Merk that no element hosts, beside the base Merk, has its entry
/// among the namespaces, and its root hangs from that entry. A node
/// that a commit writes into such a Merk behind its first hand-over is
/// handed over like any other, with the root kept and with the root
/// stated.
#[test]
#[ignore = "until the entry among the namespaces is kept, the hand-over fails: the entry of the \
            node is reached from no root"]
fn a_node_written_into_a_merk_that_no_element_hosts_behind_its_first_hand_over_is_handed_over() {
    for stated in [false, true] {
        let store = Store::new();
        store.hand_over_elsewhere(1);
        assert!(store.in_pages(ELSEWHERE, b"e"));
        let pages_before = store.pages.len();
        let again = put(b"e", &TWO, ValuePut::Value(b"told again"), None);
        let root = match stated {
            true => RootPut::Set(Some(b"e")),
            false => RootPut::Keep,
        };
        let write = merk(ELSEWHERE, std::slice::from_ref(&again), &[], root);
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ELSEWHERE, b"e"), "the root stated: {stated}");
        assert!(
            store.pages.len() > pages_before,
            "the root stated: {stated}"
        );
    }
}

/// One transaction enters a Merk under the node `h`, and under a node
/// `k` of that one a Merk with a node; drops the first and removes its
/// host, which leaves the second entered below a Merk that left; and
/// enters a Merk under `h` again, with a node `k` that hosts nothing.
/// The view has the second Merk under its prefix still, and it stands
/// for no reader: its host was a node of the Merk that left, and the
/// hand-over names it in no node of the Merk that was entered there
/// since. The pages have nothing under its prefix.
#[test]
fn a_merk_below_one_that_left_is_named_in_no_node_at_the_hand_over() {
    const BELOW: Subtree = Subtree::new([7; 32]);
    let scenario = || {
        let store = Store::new();
        let (txn, pages) = store.begin();
        let enter = |subtree: Subtree, host: HostPut<'static>| SubtreeWrite::EnterIfAbsent {
            subtree,
            tree_type: &[0],
            host: Some(host),
        };
        let inner = HostPut {
            subtree: UNDER,
            key: b"k",
            position: 0,
        };
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        Store::apply(&txn, &pages, &[above], &[enter(UNDER, HOST)]).expect("a batch");
        let mut child = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
        child.hosted = Hosted::Set(&[BELOW]);
        let middle = merk(
            UNDER,
            std::slice::from_ref(&child),
            &[],
            RootPut::Set(Some(b"k")),
        );
        let node = put(b"b", &ONE, ValuePut::Value(b"below"), None);
        let below = merk(
            BELOW,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"b")),
        );
        let entered = [enter(BELOW, inner)];
        Store::apply(&txn, &pages, &[middle, below], &entered).expect("a batch");
        let dropped = [SubtreeWrite::DropIfEntered {
            subtree: UNDER,
            host: crate::txn::HostNode {
                subtree: ROOT,
                key: b"h",
            },
        }];
        let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
        Store::apply(&txn, &pages, &[above], &dropped).expect("a batch");
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let item = put(b"k", &TWO, ValuePut::Value(b"an item"), None);
        let middle = merk(
            UNDER,
            std::slice::from_ref(&item),
            &[],
            RootPut::Set(Some(b"k")),
        );
        Store::apply(&txn, &pages, &[above, middle], &[enter(UNDER, HOST)]).expect("a batch");
        txn.commit().expect("a commit");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"h") && store.in_pages(UNDER, b"k"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, BELOW).expect("a read of the pages");
        assert!(entry.is_none(), "{entry:?}");
        // The next commit is handed over as any other.
        drop(view);
        let more = put(b"l", &ONE, ValuePut::Value(b"one more"), None);
        let mut item = put(b"k", &TWO, ValuePut::Value(b"an item"), None);
        item.right = link(b"l", &ONE);
        let nodes = [item, more];
        let middle = merk(UNDER, &nodes, &[], RootPut::Set(Some(b"k")));
        store.commit(&[middle], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"k") && store.in_pages(UNDER, b"l"));
    };
    assert!(fails_without_its_rule(Fault::LeftMerkHandedOver, scenario));
}

/// A transaction enters a subtree if it is absent, under a prefix that
/// no commit has entered, and writes a flat record, or a node, under
/// it. A commit beside it is handed over before it commits: the
/// transaction then commits over other pages than it read, and of
/// those it never asked what they hold under the prefix. They hold
/// what the session handed over, so nothing is under a prefix that no
/// view has entered: the commit is taken, and the hand-over after it.
#[test]
fn a_transaction_that_entered_a_subtree_commits_over_a_hand_over_beside_it() {
    for flat in [true, false] {
        let scenario = || {
            // The base Merk: `a` over `h`, which hosts nothing yet.
            let store = Store::new();
            let mut top = put(b"a", &ONE, ValuePut::Value(b"top"), None);
            top.right = link(b"h", &ONE);
            let nodes = [top, Store::host(&ONE, &[])];
            let base = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"a")));
            store.commit(&[base], &[]).expect("a commit");
            store.hand_over();
            let (txn, pages) = store.begin();
            let enter = [SubtreeWrite::EnterIfAbsent {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Keep);
            let record = [RecordWrite::Put {
                unit: KEPT,
                key: b"k",
                value: b"a flat record",
            }];
            let node = put(b"m", &ONE, ValuePut::Value(b"a node"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"m")),
            );
            let merks = [above, below];
            let batch = Batch {
                merks: match flat {
                    true => &merks[..1],
                    false => &merks[..],
                },
                subtrees: &enter,
                records: match flat {
                    true => &record[..],
                    false => &[],
                },
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.expect("a batch");
            // The commit beside it writes other keys of the base Merk.
            let mut top = put(b"a", &TWO, ValuePut::Value(b"top"), None);
            top.right = link(b"h", &ONE);
            top.left = link(b"A", &ONE);
            let nodes = [put(b"A", &ONE, ValuePut::Value(b"beside"), None), top];
            let base = merk(ROOT, &nodes, &[], RootPut::Keep);
            store.commit(&[base], &[]).expect("a commit beside");
            store.hand_over();
            txn.commit().expect("a commit behind a hand-over beside it");
            store.hand_over();
            assert!(store.in_pages(ROOT, b"h"), "flat {flat}");
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            match flat {
                true => {
                    let read = Base::record(&**pages, KEPT, b"k").expect("a read of the pages");
                    assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
                }
                false => assert!(store.in_pages(UNDER, b"m")),
            }
        };
        assert!(
            fails_without_its_rule(Fault::PagesOfAnotherEpochUnasked, scenario),
            "flat {flat}"
        );
    }
}

/// The other side of the rule above: the commit beside the transaction
/// enters a subtree under the same prefix itself, with a node, and is
/// handed over. The pages then hold a subtree under the prefix, and
/// the view says so: the transaction, which entered the subtree if it
/// was absent and wrote a flat record under it, is held to the one that
/// is committed there, and the pages have its record beside that
/// commit's node. It is answered by the view, so the same with the
/// rule above planted out.
#[test]
fn a_transaction_that_entered_a_subtree_meets_the_one_that_a_hand_over_beside_it_brought() {
    for planted in [None, Some(Fault::PagesOfAnotherEpochUnasked)] {
        // The base Merk: `a` over `h`, which hosts nothing yet.
        let store = Store::new();
        let mut top = put(b"a", &ONE, ValuePut::Value(b"top"), None);
        top.right = link(b"h", &ONE);
        let nodes = [top, Store::host(&ONE, &[])];
        let base = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"a")));
        store.commit(&[base], &[]).expect("a commit");
        store.hand_over();
        plant(planted);
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let (txn, pages) = store.begin();
        let record = [RecordWrite::Put {
            unit: KEPT,
            key: b"k",
            value: b"a flat record",
        }];
        let batch = Batch {
            subtrees: &enter,
            records: &record,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.expect("a batch");
        // The commit beside it enters the subtree, with a node.
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        let node = put(b"m", &ONE, ValuePut::Value(b"a node"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store
            .commit(&[above, below], &enter)
            .expect("a commit beside");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m"), "{planted:?}");
        txn.commit().expect("a commit behind a hand-over beside it");
        store.hand_over();
        plant(None);
        assert!(store.in_pages(UNDER, b"m"), "{planted:?}");
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let read = Base::record(&**pages, KEPT, b"k").expect("a read of the pages");
        assert_eq!(read.as_deref(), Some(&b"a flat record"[..]), "{planted:?}");
    }
}

/// The hand-over states a host that no commit stated with the way to
/// it, and on through the hosts above up to the base Merk. A Merk that
/// no element hosts, beside the base Merk, has its root in its entry
/// among the namespaces, and the way does not start there: a host in
/// such a Merk that the hand-over has to state is refused by name, and
/// the pages stay as they were. No caller has an element in such a
/// Merk.
#[test]
fn a_host_in_a_merk_that_no_element_hosts_is_refused_where_the_hand_over_has_to_state_it() {
    let store = Store::new();
    let host = HostPut {
        subtree: ELSEWHERE,
        key: b"e",
        position: 0,
    };
    let enter = [SubtreeWrite::Enter {
        subtree: UNDER,
        tree_type: &[0],
        host: Some(host),
    }];
    let hosted = [UNDER];
    let mut node = put(b"e", &ONE, ValuePut::Value(b"a tree"), None);
    node.hosted = Hosted::Set(&hosted);
    let above = merk(
        ELSEWHERE,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"e")),
    );
    let top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
    let below = merk(
        UNDER,
        std::slice::from_ref(&top),
        &[],
        RootPut::Set(Some(b"m")),
    );
    store.commit(&[above, below], &enter).expect("a commit");
    store.hand_over();
    assert!(store.in_pages(ELSEWHERE, b"e") && store.in_pages(UNDER, b"m"));
    // The root of the Merk is told again with another value: its
    // commit states nothing of the host.
    let top = put(b"m", &ONE, ValuePut::Value(b"top, told again"), None);
    let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
    store.commit(&[below], &[]).expect("a commit");
    let pages_before = store.pages.len();
    let handed = store.pages.hand_over(&store.session);
    let said = format!("{:?}", handed.expect_err("the hand-over is refused"));
    assert!(
        said.contains("no element hosts it and it is not the base Merk"),
        "{said}"
    );
    assert_eq!(store.pages.len(), pages_before);
    assert!(store.in_pages(ELSEWHERE, b"e") && store.in_pages(UNDER, b"m"));
}

/// A change set that removes a node writes the node over it, with no
/// link to the node that goes: the change sets of a Merk do. One that
/// removes a node and says nothing of the node over it leaves a link in
/// the pages to a node that is no more, with what hung under it. Where
/// the way to a host that the hand-over has to state leads over that
/// link, the hand-over is refused by name, and the pages stay as they
/// were.
#[test]
fn a_way_to_a_host_over_a_link_to_a_node_that_a_commit_removed_is_refused_by_name() {
    let store = Store::new();
    let enter = [SubtreeWrite::Enter {
        subtree: UNDER,
        tree_type: &[0],
        host: Some(HOST),
    }];
    let hosted = [UNDER];
    let host = Store::host(&ONE, &hosted);
    let mut between = put(b"k", &ONE, ValuePut::Value(b"between"), None);
    between.left = link(b"h", &ONE);
    let mut over = put(b"n", &ONE, ValuePut::Value(b"over"), None);
    over.left = link(b"k", &ONE);
    let above = [host, between, over];
    let above = merk(ROOT, &above, &[], RootPut::Set(Some(b"n")));
    let top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
    let below = merk(
        UNDER,
        std::slice::from_ref(&top),
        &[],
        RootPut::Set(Some(b"m")),
    );
    store.commit(&[above, below], &enter).expect("a commit");
    store.hand_over();
    // The root of the hosted Merk is told again with another value:
    // the hand-over has to state the host.
    let top = put(b"m", &ONE, ValuePut::Value(b"top, told again"), None);
    let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
    store.commit(&[below], &[]).expect("a commit");
    // The node between is removed, and nothing is said of the node
    // over it.
    let gone: [&[u8]; 1] = [b"k"];
    let above = merk(ROOT, &[], &gone, RootPut::Keep);
    store.commit(&[above], &[]).expect("a commit");
    let pages_before = store.pages.len();
    let handed = store.pages.hand_over(&store.session);
    let said = format!("{:?}", handed.expect_err("the hand-over is refused"));
    assert!(said.contains("a node on it is removed"), "{said}");
    assert_eq!(store.pages.len(), pages_before);
    assert!(store.in_pages(ROOT, b"k") && store.in_pages(UNDER, b"m"));
}

/// A commit states a node of a Merk and nothing of the node that hosts
/// the Merk: its change sets leave the hashes of the Merk as they
/// were. The root of the Merk is told again with another value; or one
/// transaction puts an entry and removes it again, and puts the host
/// as it is. A group reaches the root of a Merk through the node that
/// hosts it, so the hand-over states that node as its page has it,
/// with the way to it.
#[test]
fn a_merk_whose_commit_states_nothing_of_its_host_is_handed_over_with_the_way_to_the_host() {
    let scenario = |put_and_removed: bool| {
        let store = Store::with_a_hosted_merk();
        let (txn, pages) = store.begin();
        let told = match put_and_removed {
            true => {
                let mut top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
                top.left = link(b"c", &ONE);
                top.right = link(b"x", &ONE);
                let entry = put(b"x", &ONE, ValuePut::Value(b"an entry"), None);
                let nodes = [top, entry];
                let below = merk(UNDER, &nodes, &[], RootPut::Keep);
                Store::apply(&txn, &pages, &[below], &[]).expect("the put of the entry");
                let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
                top.left = link(b"c", &ONE);
                let below = merk(UNDER, std::slice::from_ref(&top), &[b"x"], RootPut::Keep);
                let hosted = [UNDER];
                let host = Store::host(&ONE, &hosted);
                let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
                Store::apply(&txn, &pages, &[above, below], &[]).expect("its removal");
                &b"top"[..]
            }
            false => {
                let mut top = put(b"m", &ONE, ValuePut::Value(b"top, told again"), None);
                top.left = link(b"c", &ONE);
                let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
                Store::apply(&txn, &pages, &[below], &[]).expect("the root told again");
                &b"top, told again"[..]
            }
        };
        txn.commit().expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        assert!(!store.in_pages(UNDER, b"x"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let (identity, record) = Base::find(&**pages, UNDER, b"m")
            .expect("a read of the pages")
            .expect("the root");
        let at = Handle {
            identity,
            place: record.cell,
        };
        let value = Base::value(&**pages, UNDER, b"m", at).expect("its value");
        assert_eq!(value, told);
        // The node that hosts the Merk, and no node of the Merk.
        assert_eq!(store.session.made_whole()[4], 1);
        // Another commit is handed over from the pages that were made.
        let child = put(b"c", &TWO, ValuePut::Value(b"child"), None);
        let mut top = put(b"m", &TWO, ValuePut::Value(told), None);
        top.left = link(b"c", &TWO);
        let nodes = [top, child];
        let below = merk(UNDER, &nodes, &[], RootPut::Keep);
        let hosted = [UNDER];
        let host = Store::host(&TWO, &hosted);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        store.commit(&[above, below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
    };
    for put_and_removed in [false, true] {
        assert!(
            fails_without_its_rule(Fault::HostLeftOutUnowed, || scenario(put_and_removed)),
            "with an entry put and removed: {put_and_removed}"
        );
    }
}

/// A commit states a node with nothing over it, and a later commit of
/// the same group drops the Merk: the node leaves with its Merk, whose
/// drop takes what the root reaches in the pages, and the group is
/// given no entry of it that no root reaches.
#[test]
fn a_node_that_is_stated_with_nothing_over_it_leaves_with_a_merk_that_its_group_drops() {
    let store = Store::with_a_hosted_merk();
    let child = put(b"c", &ONE, ValuePut::Value(b"the child, told again"), None);
    let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
    store.commit(&[below], &[]).expect("a commit");
    let drop = [SubtreeWrite::Drop { subtree: UNDER }];
    let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
    store.commit(&[above], &drop).expect("a commit");
    store.hand_over();
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
    assert!(entry.is_none(), "nothing is entered under the prefix");
}

/// A change set that is told tight makes a node which none of its
/// nodes links, and states no root: the node is a record that no node
/// links, as a write at the seam leaves one. Over pages the Merk is
/// marked with that batch, and the hand-over states the node as a flat
/// record.
#[test]
fn a_node_that_its_change_set_links_nowhere_marks_its_merk_and_is_handed_over_as_a_flat_row() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let alone = put(b"x", &TWO, ValuePut::Value(b"linked by nothing"), None);
        let below = merk(UNDER, std::slice::from_ref(&alone), &[], RootPut::Keep);
        store.commit(&[below], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        assert!(!store.in_pages(UNDER, b"x"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
        let merk = entry.and_then(|entry| entry.merk).expect("the Merk");
        assert!(merk.unlinked, "the Merk says that it holds such a record");
        assert_eq!(store.session.made_whole()[3], 1, "one node was made a row");
        let row = row_key(Unit::data(UNDER), merk.generation, b"x").expect("a row");
        assert_eq!(
            store.pages.row(&row).as_deref(),
            Some(&b"the node x with linked by nothing"[..])
        );
    };
    assert!(fails_without_its_rule(
        Fault::MadeUnlinkedUnmarked,
        scenario
    ));
}

/// How many Merks the element with the bytes `value` hosts: the one
/// that is written as a tree of one Merk has one place, every other
/// two.
fn one_place_or_two(value: &[u8]) -> usize {
    match value == b"a tree of one" {
        true => 1,
        false => 2,
    }
}

/// A commit states a host with its two Merks, and with it the root of
/// each. A later commit of the same group writes the element as one of
/// one Merk and removes the node of the second, which hangs under the
/// node still: no record names that Merk any more, so nothing in the
/// group takes back the root that the earlier commit said of it. The
/// root that the hand-over names is the one that the view has, which
/// is none.
#[test]
fn a_root_that_an_earlier_commit_said_is_not_kept_for_a_merk_that_its_host_names_no_more() {
    let scenario = || {
        let store = Store::told(|session| session.with_places(one_place_or_two));
        let second = HostPut {
            position: 1,
            ..HOST
        };
        let enter = [
            SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            },
            SubtreeWrite::Enter {
                subtree: MOVED,
                tree_type: &[0],
                host: Some(second),
            },
        ];
        let host = Store::host(&ONE, &[UNDER, MOVED]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let (u, v) = (
            put(b"u", &ONE, ValuePut::Value(b"of the first"), None),
            put(b"v", &TWO, ValuePut::Value(b"of the second"), None),
        );
        let one = merk(
            UNDER,
            std::slice::from_ref(&u),
            &[],
            RootPut::Set(Some(b"u")),
        );
        let two = merk(
            MOVED,
            std::slice::from_ref(&v),
            &[],
            RootPut::Set(Some(b"v")),
        );
        store.commit(&[above, one, two], &enter).expect("a commit");
        let mut host = put(b"h", &TWO, ValuePut::Value(b"a tree of one"), None);
        host.hosted = Hosted::Set(&[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let gone: [&[u8]; 1] = [b"v"];
        let two = merk(MOVED, &[], &gone, RootPut::Set(None));
        store.commit(&[above, two], &[]).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"u"));
        assert!(!store.in_pages(MOVED, b"v"));
    };
    assert!(fails_without_its_rule(
        Fault::RootOfAnEarlierCommit,
        scenario
    ));
}

/// A subtree under the node `k` of the Merk of `UNDER`: the child of a
/// tree whose own record is written under that key.
const CHILD: Subtree = Subtree::new([7; 32]);
/// A subtree under the node `n` of the Merk of `CHILD`.
const GRANDCHILD: Subtree = Subtree::new([8; 32]);
const KEY_OF_THE_CHILD: HostPut<'static> = HostPut {
    subtree: UNDER,
    key: b"k",
    position: 0,
};

/// When the record that takes the node of the host is written, after
/// the batch that made the child under that node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    /// In the batch that writes the node of the child, behind the
    /// batch that put its host: a batch writes a key once, and one
    /// that puts the host and the record under its key is refused.
    InTheBatch,
    /// In the transaction of the child, by a batch of its own.
    InTheTransaction,
    /// In a commit after the one of the child, with no hand-over
    /// between the two.
    InALaterCommit,
    /// In a commit after the one of the child, which was handed over:
    /// the pages name the child in the record of its host.
    AfterAHandOver,
}

impl Written {
    const EACH: [Self; 4] = [
        Self::InTheBatch,
        Self::InTheTransaction,
        Self::InALaterCommit,
        Self::AfterAHandOver,
    ];
}

impl Store {
    /// The base Merk with the node `h`, and under it the Merk of
    /// `UNDER` with no node: a tree that writes a record of its own
    /// under the key `k`. Handed over.
    fn with_a_tree_of_records() -> Self {
        let store = Self::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Self::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        store.commit(&[above], &enter).expect("a commit");
        store.hand_over();
        store
    }

    /// Applies to `txn` the batch that makes the child under the node
    /// `k` of the tree, with the node `n` below it, and with
    /// `grandchild` a Merk under that node with the node `g`. With
    /// `record` they are two batches: the first puts the host and
    /// enters the subtrees, and the second writes below the host, with
    /// the record of the tree under `k`.
    fn make_the_child(txn: &Txn<'_>, pages: &Arc<dyn Epoch>, grandchild: bool, record: bool) {
        let enter = |subtree, host| SubtreeWrite::EnterIfAbsent {
            subtree,
            tree_type: &[0],
            host: Some(host),
        };
        let under_n = HostPut {
            subtree: CHILD,
            key: b"n",
            position: 0,
        };
        let entered = [enter(CHILD, KEY_OF_THE_CHILD), enter(GRANDCHILD, under_n)];
        let mut host = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[CHILD]);
        let mut node = put(b"n", &ONE, ValuePut::Value(b"below"), None);
        if grandchild {
            node.hosted = Hosted::Set(&[GRANDCHILD]);
        }
        let last = put(b"g", &ONE, ValuePut::Value(b"last"), None);
        let merks = [
            merk(
                UNDER,
                std::slice::from_ref(&host),
                &[],
                RootPut::Set(Some(b"k")),
            ),
            merk(
                CHILD,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"n")),
            ),
            merk(
                GRANDCHILD,
                std::slice::from_ref(&last),
                &[],
                RootPut::Set(Some(b"g")),
            ),
        ];
        let written = [Self::record_of_the_tree()];
        let below = match grandchild {
            true => &merks[1..],
            false => &merks[1..2],
        };
        let entered = match grandchild {
            true => &entered[..],
            false => &entered[..1],
        };
        let batches = match record {
            true => vec![
                Batch {
                    merks: &merks[..1],
                    subtrees: entered,
                    ..Batch::default()
                },
                Batch {
                    merks: below,
                    records: &written,
                    ..Batch::default()
                },
            ],
            false => vec![Batch {
                merks: match grandchild {
                    true => &merks[..],
                    false => &merks[..2],
                },
                subtrees: entered,
                ..Batch::default()
            }],
        };
        for batch in batches {
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
            applied.expect("the child is made");
        }
    }

    /// The record that the tree writes under the key `k`.
    const fn record_of_the_tree() -> RecordWrite<'static> {
        RecordWrite::Put {
            unit: Unit::data(UNDER),
            key: b"k",
            value: b"a record of the tree",
        }
    }

    /// Applies to `txn` the batch that writes the record of the tree.
    fn write_the_record(txn: &Txn<'_>, pages: &Arc<dyn Epoch>) {
        let written = [Self::record_of_the_tree()];
        let batch = Batch {
            records: &written,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.expect("the record is written");
    }

    /// The tree of [`Self::with_a_tree_of_records`] with the child
    /// made and the record written as `record` says; nothing is handed
    /// over behind the record.
    fn with_a_record_over_the_child(record: Written, grandchild: bool) -> Self {
        let store = Self::with_a_tree_of_records();
        let (txn, pages) = store.begin();
        Self::make_the_child(&txn, &pages, grandchild, record == Written::InTheBatch);
        match record {
            Written::InTheBatch => {}
            Written::InTheTransaction => Self::write_the_record(&txn, &pages),
            Written::InALaterCommit | Written::AfterAHandOver => {
                txn.commit().expect("the commit of the child");
                if record == Written::AfterAHandOver {
                    store.hand_over();
                    assert!(store.in_pages(UNDER, b"k") && store.in_pages(CHILD, b"n"));
                }
                let (txn, pages) = store.begin();
                Self::write_the_record(&txn, &pages);
                txn.commit().expect("the commit of the record");
                return store;
            }
        }
        txn.commit()
            .expect("the commit of the child and of the record");
        store
    }

    /// The host of the Merk that stands under `subtree` for the newest
    /// view.
    fn host_of(&self, subtree: Subtree) -> Option<HostName> {
        let view = self.session.view();
        let stands = view.subtrees.stands.get(subtree.as_bytes());
        let merk = stands.cloned().flatten().expect("a Merk stands there");
        merk.host.clone()
    }

    /// What the pages under the newest view hold under the key `k` of
    /// the tree as a flat record.
    fn record_in_pages(&self) -> Option<Vec<u8>> {
        let view = self.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let read = Base::record(&**pages, Unit::data(UNDER), b"k");
        read.expect("a read of the pages")
    }

    /// Whether the pages under the newest view have a Merk under
    /// `subtree`.
    fn entered_in_pages(&self, subtree: Subtree) -> bool {
        let view = self.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, subtree);
        entry.expect("a read of the pages").is_some()
    }

    /// One more record of the tree, committed and handed over: the
    /// commits go on into pages.
    fn one_more_hand_over(&self) {
        let (txn, pages) = self.begin();
        let written = [RecordWrite::Put {
            unit: Unit::data(UNDER),
            key: b"l",
            value: b"one more record",
        }];
        let batch = Batch {
            records: &written,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.expect("one more record");
        txn.commit().expect("a commit");
        self.hand_over();
    }
}

/// A tree writes a record of its own under the key of a node that
/// hosts a child of it: the record takes the node, a key of the data
/// column holds one record, and the child stays entered with what it
/// holds. From the commit of that record on the child is a Merk that
/// no element hosts: the commit states it by an entry of its own, and
/// the hand-over makes pages that name it among the namespaces, where
/// a read of the child finds it, and in no node. So where the record
/// is written in the batch of the child, in its transaction, in a
/// later commit, and after a hand-over of the child, which leaves the
/// pages naming the child in the record of its host.
#[test]
fn a_merk_whose_host_a_record_took_is_named_among_the_namespaces_at_the_hand_over() {
    for record in Written::EACH {
        let scenario = || {
            let store = Store::with_a_record_over_the_child(record, false);
            assert_eq!(store.host_of(CHILD), None, "{record:?}");
            store.hand_over();
            assert!(!store.in_pages(UNDER, b"k"), "{record:?}");
            let read = store.record_in_pages();
            assert_eq!(read.as_deref(), Some(&b"a record of the tree"[..]));
            assert!(store.entered_in_pages(CHILD), "{record:?}");
            assert!(store.in_pages(CHILD, b"n"), "{record:?}");
            store.one_more_hand_over();
            assert!(store.in_pages(CHILD, b"n"), "{record:?}");
            assert_eq!(store.host_of(CHILD), None, "{record:?}");
        };
        assert!(
            fails_without_its_rule(Fault::TakenHostKeepsItsMerk, scenario),
            "{record:?}"
        );
    }
}

/// The child whose host a record took has a child Merk of its own,
/// under a node of it: that one stays hosted by its node, in the view
/// and in the pages.
#[test]
fn a_merk_below_one_whose_host_a_record_took_stays_hosted_by_its_node() {
    for record in Written::EACH {
        let store = Store::with_a_record_over_the_child(record, true);
        let hosted = |store: &Store| {
            let host = store.host_of(GRANDCHILD).expect("a host");
            assert_eq!((host.subtree, &*host.key), (CHILD, &b"n"[..]), "{record:?}");
        };
        assert_eq!(store.host_of(CHILD), None, "{record:?}");
        hosted(&store);
        store.hand_over();
        assert!(store.in_pages(CHILD, b"n"), "{record:?}");
        assert!(store.in_pages(GRANDCHILD, b"g"), "{record:?}");
        store.one_more_hand_over();
        assert!(store.in_pages(GRANDCHILD, b"g"), "{record:?}");
        hosted(&store);
    }
}

/// The record is taken back: by a rollback of the transaction, by a
/// rollback to a savepoint, and by the rollback of an undo scope. The
/// child is hosted by its node as before, whether the pages have it or
/// the commit of the same transaction makes it.
#[test]
fn a_record_over_a_host_that_is_rolled_back_leaves_the_merk_hosted_by_its_node() {
    #[derive(Debug, Clone, Copy)]
    enum Back {
        Transaction,
        Savepoint,
        UndoScope,
    }
    for back in [Back::Transaction, Back::Savepoint, Back::UndoScope] {
        for handed_over in [false, true] {
            let named = format!("{back:?}, the child handed over before: {handed_over}");
            let store = Store::with_a_tree_of_records();
            let (txn, pages) = store.begin();
            Store::make_the_child(&txn, &pages, false, false);
            let (txn, pages) = match handed_over {
                true => {
                    txn.commit().expect("the commit of the child");
                    store.hand_over();
                    store.begin()
                }
                false => (txn, pages),
            };
            match back {
                Back::Transaction => {
                    if !handed_over {
                        txn.commit().expect("the commit of the child");
                    }
                    let (txn, pages) = store.begin();
                    Store::write_the_record(&txn, &pages);
                    txn.rollback().expect("a rollback");
                    txn.commit().expect("a commit of nothing");
                }
                Back::Savepoint => {
                    txn.set_savepoint().expect("a savepoint");
                    Store::write_the_record(&txn, &pages);
                    txn.rollback_to_savepoint().expect("a rollback to it");
                    txn.commit().expect("a commit");
                }
                Back::UndoScope => {
                    txn.begin_undo_scope().expect("an undo scope");
                    Store::write_the_record(&txn, &pages);
                    txn.rollback_undo_scope().expect("its rollback");
                    txn.commit().expect("a commit");
                }
            }
            let host = store.host_of(CHILD).expect("a host");
            assert_eq!((host.subtree, &*host.key), (UNDER, &b"k"[..]), "{named}");
            store.one_more_hand_over();
            assert!(store.in_pages(UNDER, b"k"), "{named}");
            assert!(store.in_pages(CHILD, b"n"), "{named}");
            assert_eq!(store.record_in_pages(), None, "{named}");
            assert!(store.host_of(CHILD).is_some(), "{named}");
        }
    }
}

/// The child whose host a record took is dropped by its prefix
/// afterwards: in the group of the record's commit, and after that
/// group was handed over, which left the child among the namespaces.
/// The pages have nothing under its prefix then, and the commits go on
/// into pages.
#[test]
fn a_merk_whose_host_a_record_took_is_dropped_by_its_prefix() {
    for record in Written::EACH {
        for handed_over in [false, true] {
            let named = format!("{record:?}, handed over before the drop: {handed_over}");
            let store = Store::with_a_record_over_the_child(record, false);
            if handed_over {
                store.hand_over();
                assert!(store.entered_in_pages(CHILD), "{named}");
            }
            let dropped = [SubtreeWrite::Drop { subtree: CHILD }];
            store.commit(&[], &dropped).expect("the drop");
            store.hand_over();
            assert!(!store.entered_in_pages(CHILD), "{named}");
            assert!(!store.in_pages(UNDER, b"k"), "{named}");
            let read = store.record_in_pages();
            assert_eq!(
                read.as_deref(),
                Some(&b"a record of the tree"[..]),
                "{named}"
            );
            store.one_more_hand_over();
            assert!(!store.entered_in_pages(CHILD), "{named}");
        }
    }
}

/// A batch writes a key of the data column once: one that puts the
/// node of a host and writes a flat record under its key is refused by
/// name, and nothing of it is taken.
#[test]
fn a_batch_that_puts_a_host_and_a_record_under_its_key_is_refused_by_name() {
    let store = Store::with_a_tree_of_records();
    let (txn, pages) = store.begin();
    let enter = [SubtreeWrite::EnterIfAbsent {
        subtree: CHILD,
        tree_type: &[0],
        host: Some(KEY_OF_THE_CHILD),
    }];
    let mut host = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[CHILD]);
    let tree = [merk(
        UNDER,
        std::slice::from_ref(&host),
        &[],
        RootPut::Set(Some(b"k")),
    )];
    let written = [Store::record_of_the_tree()];
    let batch = Batch {
        merks: &tree,
        subtrees: &enter,
        records: &written,
    };
    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
    let unit = Unit::data(UNDER);
    assert_eq!(
        applied.map(|_| ()),
        Err(WriterError::Batch(BatchError::KeyTwice { unit }))
    );
    assert!(txn.is_empty());
}

/// A node is put again under the key that the record took, with an
/// element that hosts nothing, after the child became a Merk that no
/// element hosts. The pages find the child by its entry among the
/// namespaces all the same: the node under the key of the host that
/// its callers told names no Merk.
#[test]
fn a_merk_whose_host_a_record_took_is_read_where_a_node_is_put_under_the_key_again() {
    for record in Written::EACH {
        for handed_over in [false, true] {
            let named = format!("{record:?}, handed over before the put: {handed_over}");
            let store = Store::with_a_record_over_the_child(record, false);
            if handed_over {
                store.hand_over();
            }
            let mut item = put(b"k", &TWO, ValuePut::Value(b"an item"), None);
            item.hosted = Hosted::Set(&[]);
            let tree = merk(
                UNDER,
                std::slice::from_ref(&item),
                &[],
                RootPut::Set(Some(b"k")),
            );
            store
                .commit(&[tree], &[])
                .expect("a node under the key again");
            store.hand_over();
            assert!(store.in_pages(UNDER, b"k"), "{named}");
            assert_eq!(store.host_of(CHILD), None, "{named}");
            assert!(store.entered_in_pages(CHILD), "{named}");
            assert!(store.in_pages(CHILD, b"n"), "{named}");
        }
    }
}

/// A change set removes the node of a host, and no statement of its
/// batch drops the Merk under that node: the writer has no word for
/// such a Merk yet. Where the transaction that entered the Merk if it
/// was absent removes the host itself, its commit is refused. Any
/// other such commit is taken, and the Merk stands on in the views
/// under a key that has no node. A hand-over whose group holds an
/// entry of the Merk is then refused, in the words of the maker, and
/// so is every one after it; one whose group holds none is taken, and
/// its pages have nothing under the prefix.
#[test]
fn a_merk_whose_host_a_change_set_removed_with_no_drop_is_handed_over_only_where_no_commit_wrote_it(
) {
    #[derive(Debug, PartialEq, Eq)]
    enum Ends {
        CommitRefused,
        HandOverRefused,
        NothingInPages,
    }
    let ends = |if_absent: bool, later: bool, handed_over: bool| {
        let store = Store::with_a_tree_of_records();
        let (txn, pages) = store.begin();
        let enter = [match if_absent {
            true => SubtreeWrite::EnterIfAbsent {
                subtree: CHILD,
                tree_type: &[0],
                host: Some(KEY_OF_THE_CHILD),
            },
            false => SubtreeWrite::Enter {
                subtree: CHILD,
                tree_type: &[0],
                host: Some(KEY_OF_THE_CHILD),
            },
        }];
        let mut host = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[CHILD]);
        let node = put(b"n", &ONE, ValuePut::Value(b"below"), None);
        let merks = [
            merk(
                UNDER,
                std::slice::from_ref(&host),
                &[],
                RootPut::Set(Some(b"k")),
            ),
            merk(
                CHILD,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"n")),
            ),
        ];
        Store::apply(&txn, &pages, &merks, &enter).expect("the child");
        let (txn, pages) = match later {
            true => {
                txn.commit().expect("the commit of the child");
                if handed_over {
                    store.hand_over();
                }
                store.begin()
            }
            false => (txn, pages),
        };
        let gone = merk(UNDER, &[], &[b"k"], RootPut::Set(None));
        Store::apply(&txn, &pages, &[gone], &[]).expect("the removal of the host");
        match txn.commit() {
            Err(WriterError::Batch(BatchError::HostAbsent { subtree })) => {
                assert_eq!(subtree, CHILD);
                return Ends::CommitRefused;
            }
            committed => committed.map(|_| ()).expect("a commit"),
        }
        assert!(store.host_of(CHILD).is_some());
        let said = |refused: WriterError| format!("{refused:?}");
        match store.pages.would_hand_over(&store.session).map_err(said) {
            Err(why) => {
                assert!(why.contains("is reached from no root"), "{why}");
                let handed = store.pages.hand_over(&store.session);
                assert_eq!(handed.map_err(said), Err(why));
                Ends::HandOverRefused
            }
            Ok(()) => {
                store.hand_over();
                assert!(!store.entered_in_pages(CHILD) && !store.in_pages(UNDER, b"k"));
                Ends::NothingInPages
            }
        }
    };
    // The Merk was entered, and its host removed, by one transaction.
    assert_eq!(ends(true, false, false), Ends::CommitRefused);
    assert_eq!(ends(false, false, false), Ends::HandOverRefused);
    for if_absent in [false, true] {
        // By a later commit: in the group of the commit that wrote the
        // Merk, and behind the hand-over of that group.
        assert_eq!(ends(if_absent, true, false), Ends::HandOverRefused);
        assert_eq!(ends(if_absent, true, true), Ends::NothingInPages);
    }
}

/// A second subtree under the node `h` of the base Merk, at the place
/// behind the one of `UNDER`.
const BESIDE: Subtree = Subtree::new([10; 32]);

impl Store {
    /// The base Merk with the node `h`, which hosts two Merks: the one
    /// of `UNDER` at its first place and the one of `BESIDE` behind
    /// it, each with one node. With `handed_over` the pages have them,
    /// and the group that follows holds nothing of the node `h`.
    fn with_two_merks_under_one_node(handed_over: bool) -> Self {
        let store = Self::new();
        let second = HostPut {
            position: 1,
            ..HOST
        };
        let enter = [(UNDER, HOST), (BESIDE, second)].map(|(subtree, host)| SubtreeWrite::Enter {
            subtree,
            tree_type: &[0],
            host: Some(host),
        });
        let host = Self::host(&ONE, &[UNDER, BESIDE]);
        let node = put(b"m", &ONE, ValuePut::Value(b"a node"), None);
        let merks = [
            merk_of_the_host(&host, &[], RootPut::Set(Some(b"h"))),
            merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"m")),
            ),
            merk(
                BESIDE,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"m")),
            ),
        ];
        store.commit(&merks, &enter).expect("a commit");
        if handed_over {
            store.hand_over();
            assert!(store.in_pages(UNDER, b"m") && store.in_pages(BESIDE, b"m"));
        }
        store
    }
}

/// The pages find a hosted Merk through the record of its node, by
/// its place among the Merks of that node. A commit that drops such a
/// Merk by its prefix alone, while the node stays as it is, would
/// leave a record that names the Merk still: it is refused at the
/// commit, by name, and nothing of it is published. So for the Merk at
/// the first place of its node and for the one at the last, where the
/// node is of the group that the commit would be in and where the
/// pages have it. With a write of the node that says what it hosts,
/// the drop is taken; and so is the drop of a Merk whose host is gone.
#[test]
fn a_drop_by_its_prefix_alone_of_a_merk_whose_node_stays_is_refused_at_the_commit() {
    let named = "is dropped where the node that hosts it stays as it is";
    for handed_over in [false, true] {
        for dropped in [UNDER, BESIDE] {
            let scenario = || {
                let store = Store::with_two_merks_under_one_node(handed_over);
                let version = store.session.view().version();
                let refused = store.commit(&[], &[SubtreeWrite::Drop { subtree: dropped }]);
                let Err(WriterError::Group(why)) = refused else {
                    panic!("the drop is not refused: {refused:?}");
                };
                assert!(why.contains(named), "{why}");
                // Nothing of it is published, and the commits go on
                // into pages.
                assert_eq!(store.session.view().version(), version);
                assert!(store.host_of(dropped).is_some());
                store.hand_over_elsewhere(3);
                assert!(store.in_pages(UNDER, b"m") && store.in_pages(BESIDE, b"m"));
            };
            assert!(
                fails_without_its_rule(Fault::DropLeavesItsHost, scenario),
                "handed over before: {handed_over}, {dropped:?}"
            );
        }
    }
    // Without the rule the commit is taken. Where the node of the host
    // is of its group, the hand-over cannot state the node with a
    // Merk behind a place that holds none.
    let taken = |handed_over: bool| {
        let store = Store::with_two_merks_under_one_node(handed_over);
        plant(Some(Fault::DropLeavesItsHost));
        let taken = store.commit(&[], &[SubtreeWrite::Drop { subtree: UNDER }]);
        plant(None);
        taken.expect("the drop is taken with the rule planted out");
        store
    };
    let store = taken(false);
    let would = store.pages.would_hand_over(&store.session);
    let why = format!("{:?}", would.expect_err("a refusal"));
    assert!(
        why.contains("would host a Merk behind a place that holds none"),
        "{why}"
    );
    // Where the pages have the node, the hand-over is taken, and the
    // pages go on naming the Merk that was dropped.
    let store = taken(true);
    store.hand_over();
    assert_eq!(
        store.session.view().subtrees.stands.get(UNDER.as_bytes()),
        Some(&None)
    );
    assert!(store.entered_in_pages(UNDER));
    // The drop of both with a write of the node that hosts none.
    for handed_over in [false, true] {
        let store = Store::with_two_merks_under_one_node(handed_over);
        let both = [UNDER, BESIDE].map(|subtree| SubtreeWrite::Drop { subtree });
        let host = Store::host(&TWO, &[]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        store.commit(&[above], &both).expect("the drop of both");
        store.hand_over();
        assert!(!store.entered_in_pages(UNDER) && !store.entered_in_pages(BESIDE));
        assert!(store.in_pages(ROOT, b"h"));
    }
    // The drop of both where a commit before removed the node.
    let store = Store::with_two_merks_under_one_node(true);
    let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
    store
        .commit(&[above], &[])
        .expect("the removal of the host");
    store.hand_over();
    for subtree in [UNDER, BESIDE] {
        let dropped = [SubtreeWrite::Drop { subtree }];
        store
            .commit(&[], &dropped)
            .expect("the drop behind the host");
    }
    store.hand_over();
    assert!(!store.in_pages(ROOT, b"h"));
}
