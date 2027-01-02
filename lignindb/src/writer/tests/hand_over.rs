//! The hand-over of a session's commits to pages that the maker makes
//! of them, held to small Merks: each rule that the hand-over needs of
//! the writer is taken out in turn, and the hand-over or the read after
//! it has to fail.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{atomic::Ordering, Arc},
};

use lignin_tree::layer::{Counter, Entry, Handle, Hosts, Record};

use super::{link, put};
use crate::{
    txn::{
        Batch, BatchError, Column, HostName, HostPut, Hosted, MerkWrite, NodePut, RecordWrite,
        RootPut, Subtree, SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        over::{row_key, Epoch},
        session::Through,
        stands::{Name, Standing},
        Base, Flat, Kept, Made, MemPages, PagesHosted, Session, Staged, Txn, WriterError,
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

/// What `scenario` fails with when `fault` is planted, after it passed
/// with nothing planted: the words of its panic.
fn said_without_its_rule(fault: Fault, scenario: impl Fn()) -> Option<String> {
    scenario();
    plant(Some(fault));
    let outcome = catch_unwind(AssertUnwindSafe(scenario));
    plant(None);
    let said = outcome.err()?;
    let words = said.downcast_ref::<String>().cloned();
    let words = words.or_else(|| said.downcast_ref::<&str>().map(|said| said.to_string()));
    Some(words.unwrap_or_default())
}

/// Whether `scenario` fails with `fault` planted, after it passed with
/// nothing planted.
fn fails_without_its_rule(fault: Fault, scenario: impl Fn()) -> bool {
    said_without_its_rule(fault, scenario).is_some()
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
        // The group of the commit states the host with the Merk, which
        // has no root.
        let group = store.session.group_named().expect("a group of the log");
        let [(_, false, false)] = group.hosted[..] else {
            panic!("{group:?}");
        };
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let read = Base::record(&**pages, unit, b"k").expect("a read of the pages");
        assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
    };
    assert!(fails_without_its_rule(Fault::EnteredMerkUnstated, scenario));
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
        // The transaction's record of `h` says so from the batch on:
        // whoever reads it before the commit is told no Merk that the
        // cell in the pages names.
        {
            let found = Base::find(&*pages, ROOT, b"h").expect("a read");
            let (identity, _) = found.expect("the host");
            let entry = txn.node(identity);
            let Some(lignin_tree::layer::Entry::Record(record)) = entry else {
                panic!("no record of the host in the transaction: {entry:?}");
            };
            let hosts = &record.hosts;
            let none = matches!(hosts, lignin_tree::layer::Hosts::These(of) if of.is_empty());
            assert!(none, "{hosts:?}");
        }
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

/// The batch that moves the Merk which the node `h` hosts under the
/// node `j` and states nothing of what `h` hosts from then on: it does
/// not write `h`, or it puts `h` as a node that keeps what it hosts.
/// Applied and committed.
fn move_that_leaves_h(store: &Store, put_again: bool) {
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
}

/// How many Merks the record that the pages have under `key` in the
/// base Merk hosts.
fn hosted_in_pages(store: &Store, key: &[u8]) -> usize {
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let found = Base::find(&**pages, ROOT, key).expect("a read of the pages");
    let (identity, record) = found.expect("the node");
    let at = record.cell.expect("a node of the pages");
    let hosted = lignin_tree::layer::Below::hosted(&**pages, identity, at);
    hosted.expect("a read of the pages").len()
}

/// A batch moves the Merk that the node `h` hosts under the node `j`
/// and states nothing of what `h` hosts from then on. The record of
/// `h` in the pages names the Merk. The commit states `h` without the
/// Merk, and the hand-over gives it so: in the new pages `j` hosts the
/// Merk, `h` hosts nothing, and nothing is entered under the prefix
/// that the Merk came from. No caller of the engine makes such a
/// batch: a move there removes the node of the old host or puts it
/// with what it hosts.
#[test]
fn a_moved_merk_whose_batch_leaves_the_node_it_came_from_as_it_was_is_handed_over() {
    for put_again in [false, true] {
        let scenario = || {
            let store = Store::with_a_hosted_merk();
            move_that_leaves_h(&store, put_again);
            let tried = store.pages.would_hand_over(&store.session);
            tried.expect("a hand-over that is tried");
            store.hand_over();
            assert_eq!(store.session.refused_unstated_hosts(), 0);
            assert!(store.in_pages(MOVED, b"m") && store.in_pages(MOVED, b"c"));
            assert!(!store.entered_in_pages(UNDER), "put again {put_again}");
            let hosted = (hosted_in_pages(&store, b"h"), hosted_in_pages(&store, b"j"));
            assert_eq!(hosted, (0, 1), "put again {put_again}");
        };
        assert!(
            fails_without_its_rule(Fault::OldHostUnstated, scenario),
            "put again {put_again}"
        );
    }
}

/// Behind such a move the node `h` is the element of a tree that hosts
/// nothing. What a transaction is answered at the prefix that the Merk
/// came from is the same from the layer, before the commit of the move
/// is made into pages, and from the pages behind the hand-over: nothing
/// is entered there and no node is held; a write of a node there with
/// no enter is refused as under any prefix that nothing stands under;
/// and a Merk that is entered there under `h` if none is, with a node,
/// is taken, and is the Merk of that prefix in the pages, beside the
/// one that moved. So it is with the element of a tree whose Merk was
/// never entered.
#[test]
fn the_prefix_that_a_merk_moved_from_answers_alike_from_the_layer_and_from_the_pages() {
    for put_again in [false, true] {
        let answers = |handed_over: bool| {
            let store = Store::with_a_hosted_merk();
            move_that_leaves_h(&store, put_again);
            if handed_over {
                store.hand_over();
            }
            let (txn, pages) = store.begin();
            let entered = {
                let view = txn.pin();
                let stands = view.subtrees.stands.get(UNDER.as_bytes());
                stands.cloned().flatten().is_some()
            };
            let holds = txn.holds_nodes(&*pages, UNDER).expect("an answer");
            let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"n")),
            );
            let written = Store::apply(&txn, &pages, std::slice::from_ref(&below), &[]);
            let written = format!("{written:?}");
            drop(txn);
            let enter = [SubtreeWrite::EnterIfAbsent {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Keep);
            let taken = store.commit(&[above, below], &enter).map(|_| ());
            store.hand_over();
            let in_pages = [
                store.in_pages(UNDER, b"n"),
                store.in_pages(UNDER, b"m"),
                store.in_pages(MOVED, b"m"),
                store.in_pages(MOVED, b"c"),
            ];
            let hosted = (hosted_in_pages(&store, b"h"), hosted_in_pages(&store, b"j"));
            (
                entered,
                holds,
                written,
                format!("{taken:?}"),
                in_pages,
                hosted,
            )
        };
        let (layer, pages) = (answers(false), answers(true));
        assert_eq!(layer, pages, "put again {put_again}");
        let (entered, holds, written, taken, in_pages, hosted) = layer;
        assert!(!entered && !holds, "put again {put_again}");
        assert!(
            written.contains("NotEntered"),
            "put again {put_again}: {written}"
        );
        assert_eq!(taken, "Ok(())", "put again {put_again}");
        assert_eq!(in_pages, [true, false, true, true], "put again {put_again}");
        assert_eq!(hosted, (1, 1), "put again {put_again}");
    }
}

/// A batch moves the Merk that the node `h` hosts under the node `j`
/// and leaves `h` as it was, or puts it as a node that keeps what it
/// hosts. The group of the commit states `h` whole, as it is committed
/// and as a node that hosts nothing: one record of the group names the
/// Merk. A commit that puts `h` afterwards, as a node that keeps what
/// it hosts, states it so again, whatever its cell in the pages names;
/// and a Merk that is entered under `h` then is the one that the record
/// of `h` names.
#[test]
fn a_node_that_a_move_takes_its_merk_from_is_stated_without_the_merk() {
    for put_again in [false, true] {
        let scenario = || {
            let store = Store::with_a_hosted_merk();
            move_that_leaves_h(&store, put_again);
            let group = store.session.group_named().expect("a group of the log");
            assert_eq!(group.nodes, [2, 0, 0], "put again {put_again}");
            let [(left, _, false)] = group.hosted[..] else {
                panic!("put again {put_again}: {group:?}");
            };
            // The node again, with another value and with what it
            // hosts kept: its cell in the pages names the Merk still.
            let again = put(b"h", &ONE, ValuePut::Value(b"another tree"), None);
            let above = merk_of_the_host(&again, &[], RootPut::Keep);
            store.commit(&[above], &[]).expect("a commit");
            let group = store.session.group_named().expect("a group of the log");
            assert_eq!(group.nodes[0], 1, "put again {put_again}: {group:?}");
            assert_eq!(group.hosted, [], "put again {put_again}");
            // A tree is entered under the node.
            let enter = [SubtreeWrite::EnterIfAbsent {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Keep);
            let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
            let below = merk(
                UNDER,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"n")),
            );
            store.commit(&[above, below], &enter).expect("a commit");
            let group = store.session.group_named().expect("a group of the log");
            let [(entered, true, false)] = group.hosted[..] else {
                panic!("put again {put_again}: {group:?}");
            };
            assert_ne!(entered, left, "put again {put_again}");
        };
        assert!(
            fails_without_its_rule(Fault::OldHostUnstated, scenario),
            "put again {put_again}"
        );
    }
}

/// The prefix that a move brings a subtree of the node `h` to, under
/// the node `j` of the base Merk, where `h` hosts two.
const BROUGHT: Subtree = Subtree::new([13; 32]);

/// The move of the Merk of `from`, which the pages have under the node
/// `h` at the place `position`, to `BROUGHT` under the node `j`, at
/// the same place, dated at the read of `h`.
fn move_from_h(pages: &Arc<dyn Epoch>, from: Subtree, position: u8) -> SubtreeWrite<'static> {
    let found = Base::find(&**pages, ROOT, b"h").expect("a read");
    let (identity, host) = found.expect("the host");
    let place = host.cell;
    let read = Handle { identity, place };
    SubtreeWrite::Move {
        from,
        to: BROUGHT,
        host: HostPut {
            subtree: ROOT,
            key: b"j",
            position,
        },
        read: Some(read.carried()),
        below: &[],
    }
}

/// A store whose node `h` hosts two Merks, that of `UNDER` and behind
/// it that of `MOVED`, each with one node, in its pages.
fn with_two_merks_under_h() -> Store {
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
    store
}

/// The node `h` hosts two Merks, and a batch moves the first under the
/// node `j` and leaves `h` as it was. The Merk that stays would be
/// named at its place with nothing before it, which no record states:
/// the commit is refused by name, and nothing of it is published.
#[test]
fn a_move_from_before_a_merk_that_stays_under_its_node_is_refused_by_name_at_the_commit() {
    let store = with_two_merks_under_h();
    let (txn, pages) = store.begin();
    let moved = [move_from_h(&pages, UNDER, 0)];
    let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
    new.hosted = Hosted::Set(&[BROUGHT]);
    new.left = link(b"h", &ONE);
    let above = merk(
        ROOT,
        std::slice::from_ref(&new),
        &[],
        RootPut::Set(Some(b"j")),
    );
    Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
    let version = store.session.version();
    match txn.commit() {
        Err(WriterError::Group(why)) => assert!(
            why.contains("lies before one that the node hosts still"),
            "{why}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.session.version(), version);
    assert!(!store.pages.hand_over(&store.session).expect("a hand-over"));
    assert!(store.in_pages(UNDER, b"u") && store.in_pages(MOVED, b"v"));
}

/// The node `h` hosts two Merks, and a batch moves the second under
/// the node `j`, behind a Merk that it enters there, and leaves `h` as
/// it was. The group states `h` whole with the Merk that stays, at the
/// place it had, and `j` with the two that it hosts: each Merk is named
/// by one record.
#[test]
fn a_move_of_the_last_merk_of_a_node_states_the_node_with_those_that_stay() {
    let scenario = || {
        let store = with_two_merks_under_h();
        let (txn, pages) = store.begin();
        let [stays, goes] = [UNDER, MOVED].map(|subtree| {
            let entry = Base::entry(&*pages, subtree).expect("a read of the pages");
            let merk = entry.and_then(|entry| entry.merk).expect("the Merk");
            merk.generation.get()
        });
        let first = HostPut {
            subtree: ROOT,
            key: b"j",
            position: 0,
        };
        let subtrees = [
            move_from_h(&pages, MOVED, 1),
            SubtreeWrite::Enter {
                subtree: BESIDE,
                tree_type: &[0],
                host: Some(first),
            },
        ];
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[BESIDE, BROUGHT]);
        new.left = link(b"h", &ONE);
        let above = merk(
            ROOT,
            std::slice::from_ref(&new),
            &[],
            RootPut::Set(Some(b"j")),
        );
        Store::apply(&txn, &pages, &[above], &subtrees).expect("a batch");
        txn.commit().expect("a commit");
        let group = store.session.group_named().expect("a group of the log");
        assert_eq!(group.nodes, [2, 0, 0], "{group:?}");
        let mut hosted: Vec<u64> = group.hosted.iter().map(|merk| merk.0).collect();
        assert_eq!(hosted.len(), 3, "{group:?}");
        hosted.retain(|merk| ![stays, goes].contains(merk));
        assert_eq!(hosted.len(), 1, "{group:?}");
    };
    assert!(fails_without_its_rule(Fault::OldHostUnstated, scenario));
}

/// The third Merk that the node `h` hosts in [`with_three_merks_under_h`],
/// and the two that a batch enters under the node `j` before it.
const LAST: Subtree = Subtree::new([14; 32]);
const FIRST_OF_J: Subtree = Subtree::new([15; 32]);
const SECOND_OF_J: Subtree = Subtree::new([16; 32]);

/// A store whose node `h` hosts three Merks, those of `UNDER`, `MOVED`
/// and `LAST`, each with one node, in its pages.
fn with_three_merks_under_h() -> Store {
    let store = Store::new();
    let at = |position: u8| HostPut { position, ..HOST };
    let enter =
        [(UNDER, 0), (MOVED, 1), (LAST, 2)].map(|(subtree, position)| SubtreeWrite::Enter {
            subtree,
            tree_type: &[0],
            host: Some(at(position)),
        });
    let host = Store::host(&ONE, &[UNDER, MOVED, LAST]);
    let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
    let nodes = [
        put(b"u", &ONE, ValuePut::Value(b"of the first"), None),
        put(b"v", &TWO, ValuePut::Value(b"of the second"), None),
        put(b"w", &ONE, ValuePut::Value(b"of the third"), None),
    ];
    let merks = [
        above,
        merk(UNDER, &nodes[..1], &[], RootPut::Set(Some(b"u"))),
        merk(MOVED, &nodes[1..2], &[], RootPut::Set(Some(b"v"))),
        merk(LAST, &nodes[2..], &[], RootPut::Set(Some(b"w"))),
    ];
    store.commit(&merks, &enter).expect("a commit");
    store.hand_over();
    store
}

/// The two writes of a batch that states nothing of `h`, on the store
/// of [`with_three_merks_under_h`]: the move of the third Merk under
/// the node `j`, behind two Merks that are entered there, and a new
/// root of the second Merk, over the root it has. Each is applied to
/// `txn` where `which` says so.
fn leave_and_move_a_root(txn: &Txn<'_>, pages: &Arc<dyn Epoch>, which: [bool; 2]) {
    if which[0] {
        let found = Base::find(&**pages, ROOT, b"h").expect("a read");
        let (identity, host) = found.expect("the host");
        let read = Handle {
            identity,
            place: host.cell,
        };
        let under_j = |position: u8| HostPut {
            subtree: ROOT,
            key: b"j",
            position,
        };
        let subtrees = [
            SubtreeWrite::Enter {
                subtree: FIRST_OF_J,
                tree_type: &[0],
                host: Some(under_j(0)),
            },
            SubtreeWrite::Enter {
                subtree: SECOND_OF_J,
                tree_type: &[0],
                host: Some(under_j(1)),
            },
            SubtreeWrite::Move {
                from: LAST,
                to: BROUGHT,
                host: under_j(2),
                read: Some(read.carried()),
                below: &[],
            },
        ];
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[FIRST_OF_J, SECOND_OF_J, BROUGHT]);
        new.left = link(b"h", &ONE);
        let above = merk(
            ROOT,
            std::slice::from_ref(&new),
            &[],
            RootPut::Set(Some(b"j")),
        );
        Store::apply(txn, pages, &[above], &subtrees).expect("the move");
    }
    if which[1] {
        let mut over = put(b"x", &ONE, ValuePut::Value(b"over"), None);
        over.left = link(b"v", &TWO);
        let second = merk(
            MOVED,
            std::slice::from_ref(&over),
            &[],
            RootPut::Set(Some(b"x")),
        );
        Store::apply(txn, pages, &[second], &[]).expect("a new root");
    }
}

/// What the pages have of the store of [`with_three_merks_under_h`]:
/// how many Merks `h` hosts and how many `j` does, none where `j` is
/// no node; and the key of the root of the second Merk.
fn of_three(store: &Store) -> (usize, Option<usize>, Option<Vec<u8>>) {
    let under_j = store
        .in_pages(ROOT, b"j")
        .then(|| hosted_in_pages(store, b"j"));
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let entry = Base::entry(&**pages, MOVED).expect("a read of the pages");
    let root = entry.and_then(|entry| entry.root_key);
    (hosted_in_pages(store, b"h"), under_j, root)
}

/// The node `h` hosts three Merks. One batch, which writes nothing of
/// `h`, gives the second a new root and moves the third under a node
/// `j`; the first is not touched. The commit states `h` with the two
/// that stay, and with the root that the second has now: the pages
/// that are made of it have `h` with two Merks, `j` with three, the
/// new root of the second over its old one, and every node.
#[test]
fn a_host_of_three_merks_of_which_one_leaves_and_one_moves_its_root_is_handed_over() {
    let scenario = || {
        let store = with_three_merks_under_h();
        let (txn, pages) = store.begin();
        leave_and_move_a_root(&txn, &pages, [true, true]);
        txn.commit().expect("a commit");
        store.hand_over();
        assert_eq!(of_three(&store), (2, Some(3), Some(b"x".to_vec())));
        assert!(store.in_pages(UNDER, b"u") && store.in_pages(BROUGHT, b"w"));
        assert!(store.in_pages(MOVED, b"x") && store.in_pages(MOVED, b"v"));
        assert!(!store.entered_in_pages(LAST));
        assert_eq!(store.session.refused_unstated_hosts(), 0);
    };
    assert!(fails_without_its_rule(Fault::OldHostUnstated, scenario));
}

/// The node `h` hosts two Merks, and a batch gives one of them a new
/// root and writes nothing of `h`. The commit states `h` as it is
/// committed, with both Merks and the root that each has in the pages;
/// the hand-over names the new root in `h`, and the root of the other
/// Merk, which is stated as the pages have it, is no root that nothing
/// names. So for the first Merk of the node and for the second, and
/// also where the batch puts `h` with another value, as a node that
/// keeps what it hosts: its record is stated whole then, with the root
/// of each Merk.
#[test]
fn a_new_root_in_one_of_two_merks_of_a_node_that_its_batch_does_not_write_is_handed_over() {
    let cases = [(UNDER, b"u"), (MOVED, b"v")];
    let scenario = |(subtree, old): (Subtree, &[u8; 1]), put_again: bool| {
        let store = with_two_merks_under_h();
        let mut over = put(b"x", &ONE, ValuePut::Value(b"over"), None);
        over.left = link(old, &ONE);
        let write = merk(
            subtree,
            std::slice::from_ref(&over),
            &[],
            RootPut::Set(Some(b"x")),
        );
        let host = put(b"h", &TWO, ValuePut::Value(b"a tree, told again"), None);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let merks = [write, above];
        let merks = match put_again {
            true => &merks[..],
            false => &merks[..1],
        };
        store.commit(merks, &[]).expect("a new root");
        let handed = store.pages.hand_over(&store.session);
        assert_eq!(
            handed,
            Ok(true),
            "{subtree:?}, the host put again: {put_again}"
        );
        assert_eq!(hosted_in_pages(&store, b"h"), 2, "{subtree:?}");
        assert!(store.in_pages(subtree, b"x") && store.in_pages(subtree, old));
        assert!(store.in_pages(UNDER, b"u") && store.in_pages(MOVED, b"v"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, subtree).expect("a read of the pages");
        let root = entry.and_then(|entry| entry.root_key);
        assert_eq!(root.as_deref(), Some(&b"x"[..]), "{subtree:?}");
        assert_eq!(store.session.refused_unstated_hosts(), 0);
    };
    for case in cases {
        for put_again in [false, true] {
            scenario(case, put_again);
        }
    }
    // A put of the node that named the first Merk alone would leave
    // the second out.
    assert!(fails_without_its_rule(
        Fault::PutNamesOneMerkOverItsCell,
        || scenario(cases[0], true)
    ));
}

/// The same two writes in one transaction, with a savepoint between
/// them and a roll back to it: the commit states what the first write
/// left and nothing of the second. So in either order.
#[test]
fn a_roll_back_between_a_move_from_a_host_and_a_new_root_under_it_leaves_the_first_alone() {
    for moved_first in [true, false] {
        let store = with_three_merks_under_h();
        let (txn, pages) = store.begin();
        leave_and_move_a_root(&txn, &pages, [moved_first, !moved_first]);
        txn.set_savepoint().expect("a savepoint");
        leave_and_move_a_root(&txn, &pages, [!moved_first, moved_first]);
        txn.rollback_to_savepoint().expect("a rollback to it");
        txn.commit().expect("a commit");
        let handed = store.pages.hand_over(&store.session);
        assert_eq!(handed, Ok(true), "the move first: {moved_first}");
        let wanted = match moved_first {
            true => (2, Some(3), Some(b"v".to_vec())),
            false => (3, None, Some(b"x".to_vec())),
        };
        assert_eq!(of_three(&store), wanted, "the move first: {moved_first}");
        assert_eq!(store.in_pages(MOVED, b"x"), !moved_first);
        assert_eq!(store.entered_in_pages(LAST), !moved_first);
        assert_eq!(store.session.refused_unstated_hosts(), 0);
        // The commits go on into pages.
        store.hand_over_elsewhere(4);
        assert_eq!(of_three(&store), wanted, "the move first: {moved_first}");
    }
}

/// A batch enters a Merk under a node of the pages that it does not
/// write, with a node of the Merk; a later commit writes one more. The
/// record of the host in the pages names no Merk. The Merk is handed
/// over with both nodes, and the record of its host in the new pages
/// names it.
#[test]
fn a_merk_that_is_entered_under_a_node_which_its_batch_does_not_write_is_handed_over() {
    let scenario = |later: bool| {
        let store = Store::new();
        let host = Store::host(&ONE, &[]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        store.commit(&[above], &[]).expect("a commit");
        store.hand_over();
        assert_eq!(hosted_in_pages(&store, b"h"), 0);
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&top),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[below], &enter).expect("the Merk");
        if later {
            top.left = link(b"c", &ONE);
            let child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
            let nodes = [top, child];
            let below = merk(UNDER, &nodes, &[], RootPut::Keep);
            store.commit(&[below], &[]).expect("one more node");
        }
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m"), "later {later}");
        assert_eq!(store.in_pages(UNDER, b"c"), later);
        assert_eq!(hosted_in_pages(&store, b"h"), 1, "later {later}");
    };
    for later in [false, true] {
        let scenario = || scenario(later);
        assert!(
            fails_without_its_rule(Fault::EnteredMerkUnstated, scenario),
            "later {later}"
        );
    }
}

/// A batch clears a Merk and writes a node of it, and does not write
/// the node that hosts it: the record of that node in the pages names
/// the Merk as it was. The Merk is handed over with the node, and the
/// pages have none of the nodes that the clear took.
#[test]
fn a_merk_that_is_cleared_and_written_under_a_node_which_its_batch_does_not_write_is_handed_over() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let clear = [SubtreeWrite::Clear { subtree: UNDER }];
        let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store.commit(&[below], &clear).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"n"));
        assert!(!store.in_pages(UNDER, b"m") && !store.in_pages(UNDER, b"c"));
        assert_eq!(hosted_in_pages(&store, b"h"), 1);
    };
    assert!(fails_without_its_rule(Fault::EnteredMerkUnstated, scenario));
}

/// A commit moves the root of a hosted Merk to another node of the
/// pages and writes nothing of the node that hosts the Merk; a later
/// commit of the group changes a value in the Merk and none of its
/// hashes. Each states the record of the host as it is committed, with
/// the root that the Merk has then: the later one states the root that
/// the earlier one moved, and not the one that the cell of the host has
/// in the pages. The new pages name the Merk with that root.
#[test]
fn a_host_that_a_later_commit_states_again_names_the_root_that_an_earlier_one_moved() {
    let scenario = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let mut top = put(b"z", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"m", &ONE);
        let mut middle = put(b"m", &ONE, ValuePut::Value(b"middle"), None);
        middle.left = link(b"a", &ONE);
        let leaf = put(b"a", &ONE, ValuePut::Value(b"a leaf"), None);
        let nodes = [top, middle, leaf];
        let below = merk(UNDER, &nodes, &[], RootPut::Set(Some(b"z")));
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        let removed: [&[u8]; 1] = [b"z"];
        let below = merk(UNDER, &[], &removed, RootPut::Set(Some(b"m")));
        store.commit(&[below], &[]).expect("the root moves");
        let leaf = put(b"a", &ONE, ValuePut::Value(b"a leaf, told again"), None);
        let below = merk(UNDER, std::slice::from_ref(&leaf), &[], RootPut::Keep);
        store.commit(&[below], &[]).expect("a value changes");
        // What the last commit states of the host: its record, whole,
        // with the Merk and a root.
        let group = store.session.group_named().expect("a group of the log");
        let [(_, true, false)] = group.hosted[..] else {
            panic!("{group:?}");
        };
        let said = store.session.group_roots().expect("a group of the log");
        store.hand_over();
        assert!(!store.in_pages(UNDER, b"z"));
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"a"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
        let root = entry
            .and_then(|entry| entry.merk)
            .and_then(|merk| merk.root);
        let root = root.expect("the root of the Merk").identity;
        let found = Base::find(&**pages, UNDER, b"m").expect("a read of the pages");
        assert_eq!(Some(root), found.map(|(identity, _)| identity));
        assert_eq!(said, [root]);
    };
    assert!(fails_without_its_rule(Fault::RootOfTheCellStated, scenario));
}

/// The record of a host that a commit brings for the tie is no write
/// of its transaction. A transaction reads the node `h` and keeps the
/// read. Another changes a value in the Merk that `h` hosts, and none
/// of its hashes: its group states `h` as it is committed. The first
/// then puts `h` with its value kept, by that read, and commits: it is
/// answered as where the other commit states no tie. Where the other
/// transaction writes `h` itself, the first is met.
#[test]
fn the_record_of_a_host_that_a_commit_brings_meets_no_other_transaction() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Other {
        Ties,
        TiesNothing,
        WritesTheHost,
    }
    let answer = |other: Other| {
        let store = Store::with_a_hosted_merk();
        let (first, pages) = store.begin();
        let stamp = first.stamp();
        let found = Base::find(&*pages, ROOT, b"h").expect("a read");
        let (identity, host) = found.expect("the host");
        let read = Handle {
            identity,
            place: host.cell,
        };
        {
            let ties = || store.session.counts().ties.load(Ordering::Relaxed);
            let before = ties();
            plant((other == Other::TiesNothing).then_some(Fault::NoTie));
            let (txn, pages) = store.begin();
            let child = put(b"c", &ONE, ValuePut::Value(b"another child"), None);
            let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Keep);
            let merks = match other {
                Other::WritesTheHost => vec![above, below],
                Other::Ties | Other::TiesNothing => vec![below],
            };
            Store::apply(&txn, &pages, &merks, &[]).expect("a batch");
            txn.commit().expect("a commit");
            plant(None);
            assert_eq!(
                ties() - before,
                u64::from(other == Other::Ties),
                "{other:?}"
            );
        }
        let keep = put(b"h", &TWO, ValuePut::Keep, Some(read));
        let above = merk_of_the_host(&keep, &[], RootPut::Keep);
        let batch = Batch {
            merks: std::slice::from_ref(&above),
            ..Batch::default()
        };
        let applied = first.apply(&batch, &Staged::at(stamp), &*pages);
        let applied = applied
            .map(|_| ())
            .map_err(|refused| format!("{refused:?}"));
        let committed = first.commit().map_err(|refused| format!("{refused:?}"));
        (applied, committed.map(|_| ()))
    };
    let tied = answer(Other::Ties);
    assert_eq!(tied, (Ok(()), Ok(())));
    assert_eq!(tied, answer(Other::TiesNothing));
    assert_ne!(tied, answer(Other::WritesTheHost));
}

/// A batch that enters a subtree if it is absent, where it is entered,
/// changes nothing: its commit states nothing, and no host is brought
/// for it.
#[test]
fn an_enter_that_changes_nothing_states_no_host() {
    let store = Store::with_a_hosted_merk();
    let ties = store.session.counts().ties.load(Ordering::Relaxed);
    let version = store.session.version();
    let enter = [SubtreeWrite::EnterIfAbsent {
        subtree: UNDER,
        tree_type: &[0],
        host: Some(HOST),
    }];
    store.commit(&[], &enter).expect("a commit");
    assert_eq!(store.session.version(), version);
    assert_eq!(store.session.counts().ties.load(Ordering::Relaxed), ties);
    assert!(!store.pages.hand_over(&store.session).expect("a hand-over"));
}

/// The node `k` of a Merk hosts a Merk, under the root `r`. A batch
/// moves that one under a node `j` which it makes the root, over `r`,
/// and writes nothing of `r` and of `k`: the commit states `k` without
/// the Merk, with nothing over it. A later commit drops the Merk that
/// they are in. The root of the drop is `j`, which names the Merk that
/// moved, and the page of `k` names it too: the hand-over gives `k` as
/// the commit left it, with the way to it, so that one record names
/// the Merk when the drop takes them.
#[test]
fn a_host_in_a_dropped_merk_is_given_with_what_the_commits_said_it_hosts() {
    let scenario = || {
        let store = Store::new();
        let enter = [
            SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            },
            SubtreeWrite::Enter {
                subtree: CHILD,
                tree_type: &[0],
                host: Some(KEY_OF_THE_CHILD),
            },
        ];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let mut top = put(b"r", &ONE, ValuePut::Value(b"an item"), None);
        top.left = link(b"k", &ONE);
        let mut inner = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
        inner.hosted = Hosted::Set(&[CHILD]);
        let middle = [top, inner];
        let middle = merk(UNDER, &middle, &[], RootPut::Set(Some(b"r")));
        let node = put(b"n", &ONE, ValuePut::Value(b"below"), None);
        let below = merk(
            CHILD,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        store
            .commit(&[above, middle, below], &enter)
            .expect("a commit");
        store.hand_over();
        // The move of the innermost Merk under a new root of its
        // host's Merk, with nothing written of the node that it leaves.
        let (txn, pages) = store.begin();
        let found = Base::find(&*pages, UNDER, b"k").expect("a read");
        let (identity, was) = found.expect("the host");
        let read = Handle {
            identity,
            place: was.cell,
        };
        let moved = [SubtreeWrite::Move {
            from: CHILD,
            to: BROUGHT,
            host: HostPut {
                subtree: UNDER,
                key: b"j",
                position: 0,
            },
            read: Some(read.carried()),
            below: &[],
        }];
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[BROUGHT]);
        new.right = link(b"r", &ONE);
        let middle = merk(
            UNDER,
            std::slice::from_ref(&new),
            &[],
            RootPut::Set(Some(b"j")),
        );
        Store::apply(&txn, &pages, &[middle], &moved).expect("a batch");
        txn.commit().expect("the move");
        // The drop of the Merk that the old host is in, with its host
        // put as one that hosts nothing.
        let drop = [SubtreeWrite::Drop { subtree: UNDER }];
        let host = Store::host(&TWO, &[]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        store.commit(&[above], &drop).expect("a drop");
        store.hand_over();
        assert!(!store.entered_in_pages(UNDER) && !store.entered_in_pages(CHILD));
        assert!(!store.entered_in_pages(BROUGHT));
        assert_eq!(hosted_in_pages(&store, b"h"), 0);
    };
    // The maker shows this rule out: two records name one node in the
    // group that the hand-over gives it then, and it refuses the group.
    let said = said_without_its_rule(Fault::HostOfADroppedMerkAsItsPage, scenario);
    let said = said.expect("the hand-over fails without the rule");
    assert!(
        said.contains("no group: node ") && said.contains(" is named twice"),
        "{said}"
    );
    // The way to `k` starts at `j`, the root that the commit made.
    assert!(fails_without_its_rule(
        Fault::WayFromTheRootOfThePagesAlone,
        scenario
    ));
}

/// A commit changes a value in a Merk and none of its hashes; a later
/// one moves the Merk under another prefix; a third drops it there.
/// The drop record states the prefix that the Merk was dropped under,
/// and the pages have its nodes under the one that it came from. The
/// node that the first commit stated is a node of the tree as the
/// pages have it: the hand-over leaves it to the drop, and states no
/// removal of it.
#[test]
fn a_merk_that_is_moved_and_then_dropped_keeps_a_node_that_a_commit_stated_alone() {
    let scenario = || {
        let store = Store::with_a_hosted_merk();
        let child = put(b"c", &ONE, ValuePut::Value(b"another child"), None);
        let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
        store.commit(&[below], &[]).expect("a value");
        let (txn, pages) = store.begin();
        let moved = move_under_j(&pages);
        let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        new.hosted = Hosted::Set(&[MOVED]);
        let removed: [&[u8]; 1] = [b"h"];
        let above = merk(
            ROOT,
            std::slice::from_ref(&new),
            &removed,
            RootPut::Set(Some(b"j")),
        );
        Store::apply(&txn, &pages, &[above], &moved).expect("a batch");
        txn.commit().expect("the move");
        let drop = [SubtreeWrite::Drop { subtree: MOVED }];
        let above = merk(ROOT, &[], &[b"j"], RootPut::Set(None));
        store.commit(&[above], &drop).expect("the drop");
        store.hand_over();
        assert!(!store.in_pages(ROOT, b"h") && !store.in_pages(ROOT, b"j"));
        assert!(!store.entered_in_pages(UNDER) && !store.entered_in_pages(MOVED));
    };
    assert!(fails_without_its_rule(
        Fault::DroppedWhereItsRecordSays,
        scenario
    ));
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

/// A commit moves a Merk that has a flat record, and a second commit
/// clears the Merk where the move brought it: what the clear leaves
/// has its nodes under a generation of its own, and its flat records
/// under the generation and the prefix that they had. The hand-over of
/// both writes the flat records under the generation of the nodes and
/// the prefix that the Merk stands under. A transaction that moved the
/// Merk once more before that hand-over holds it as it stood then. It
/// goes onto the new pages, and has the flat records of the Merk where
/// the pages have them now, by the generation of its nodes: it writes
/// one more, its commit is taken, and the pages that are made of it
/// hold both records under the prefix that its move brought the Merk
/// to, and none where the Merk was. A cursor of the transaction that
/// was opened before the hand-over reads the pages before it still,
/// and has the flat records where those pages have them.
///
/// Where the transaction keeps the Merk as it stood before the
/// hand-over, it looks for the flat records under the generation and
/// the prefix that the pages have them under no more.
#[test]
fn a_merk_that_a_commit_cleared_and_a_transaction_moved_keeps_its_flat_records_over_a_hand_over() {
    let scenario = || {
        let (store, row) = moved_in_the_group();
        let clear = [SubtreeWrite::Clear { subtree: MOVED }];
        let mut host = put(b"j", &TWO, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[MOVED]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        store.commit(&[above], &clear).expect("the clear");
        let aux = |subtree| Unit {
            subtree,
            column: Column::Aux,
        };
        // The transaction moves the Merk once more, under the node
        // `r`: the node `j`, which hosts it, is an entry of the log.
        let (txn, pages) = store.begin();
        let noted = txn.noted(ROOT, b"j").expect("what is noted of the key");
        let identity = noted.flatten().expect("the host");
        let read = Handle {
            identity,
            place: None,
        };
        let moved = [SubtreeWrite::Move {
            from: MOVED,
            to: BROUGHT,
            host: HostPut {
                subtree: ROOT,
                key: b"r",
                position: 0,
            },
            read: Some(read.carried()),
            below: &[],
        }];
        let mut host = put(b"r", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[BROUGHT]);
        let above = merk_of_the_host(&host, &[b"j"], RootPut::Set(Some(b"r")));
        Store::apply(&txn, &pages, &[above], &moved).expect("the move");
        // A cursor of the transaction is opened here: it reads the
        // pages before the hand-over from here on.
        let before = txn.pin();
        let pages_before = Arc::clone(before.under().pages().expect("a view over pages"));
        store.hand_over();
        {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let read = Base::record(&**pages, aux(MOVED), b"k").expect("a read of the pages");
            assert_eq!(read.as_deref(), Some(&b"a flat record"[..]));
            assert_eq!(store.pages.row(&row), None);
        }
        // It goes onto the new pages. It has the flat record where
        // they have it, and its cursor where the pages before have it.
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        let now = txn.flat(&Through(&**pages), aux(BROUGHT), b"k");
        assert_eq!(now.expect("a read"), Flat::Pages(MOVED));
        let then = txn.flat_at(&Through(&*pages_before), &before, aux(BROUGHT), b"k");
        assert_eq!(then.expect("a read of the cursor"), Flat::Pages(UNDER));
        // It writes a flat record more.
        let record = [RecordWrite::Put {
            unit: aux(BROUGHT),
            key: b"l",
            value: b"one more",
        }];
        let batch = Batch {
            records: &record,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.expect("a flat record");
        txn.commit().expect("the commit behind the hand-over");
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        for (key, value) in [(&b"k"[..], &b"a flat record"[..]), (b"l", b"one more")] {
            let read = Base::record(&**pages, aux(BROUGHT), key).expect("a read of the pages");
            assert_eq!(read.as_deref(), Some(value), "{key:?}");
        }
        let read = Base::record(&**pages, aux(MOVED), b"k").expect("a read of the pages");
        assert_eq!(read, None);
    };
    assert!(fails_without_its_rule(
        Fault::StandingsOfThePagesBefore,
        scenario
    ));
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

/// A commit changes the left child of the node `h` to a node whose key
/// is as long: the record of `h` in the layer differs from its page's
/// in a link alone, and its key is not noted, since a reader of rows
/// takes nothing else from the layer. A later commit enters a Merk
/// under `h` and does not write `h`. The record that it makes of `h`,
/// to say what `h` hosts now, is the layer's, found by the identity of
/// the node that the pages give under the key: with the page's record
/// the group would link the node `a` twice.
#[test]
fn the_record_that_a_commit_makes_of_a_host_is_the_newest_one_whatever_is_noted_of_its_key() {
    let scenario = || {
        let store = Store::new();
        let mut host = Store::host(&ONE, &[]);
        host.left = link(b"a", &ONE);
        let child = put(b"a", &ONE, ValuePut::Value(b"child"), None);
        let nodes = [host, child];
        let write = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"h")));
        store.commit(&[write], &[]).expect("a commit");
        store.hand_over();
        // The node `b` comes between: `h` links it, and it links `a`.
        let (txn, pages) = store.begin();
        let found = Base::find(&*pages, ROOT, b"h").expect("a read");
        let (identity, read) = found.expect("the host");
        let at = Handle {
            identity,
            place: read.cell,
        };
        let mut host = put(b"h", &TWO, ValuePut::Keep, Some(at));
        host.left = link(b"b", &TWO);
        let mut between = put(b"b", &TWO, ValuePut::Value(b"between"), None);
        between.left = link(b"a", &ONE);
        let nodes = [host, between];
        let write = merk(ROOT, &nodes, &[], RootPut::Keep);
        Store::apply(&txn, &pages, &[write], &[]).expect("a batch");
        txn.commit().expect("a commit");
        // A Merk is entered under `h`, which the batch does not write.
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&top),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[below], &enter).expect("the Merk");
        store.hand_over();
        assert!(store.in_pages(ROOT, b"b") && store.in_pages(ROOT, b"a"));
        assert!(store.in_pages(UNDER, b"m"));
        assert_eq!(hosted_in_pages(&store, b"h"), 1);
    };
    assert!(fails_without_its_rule(
        Fault::HostByTheNoteOfItsKey,
        scenario
    ));
}

/// The hand-over follows the links of the records that it goes over by
/// the identity of the child, and asks the layer for a node before the
/// pages. It can, because no commit lays a link that names no node. A
/// batch that links a key under which no node is, is refused. Where a
/// planted fault lets the batch lay such a link, the commit cannot
/// state it and is refused by name, with nothing published. So the
/// hand-over has no key to look up in the pages, whose record of a node
/// can be older than the layer's, and its own refusal of such a link
/// counts nothing.
#[test]
fn no_commit_lays_a_link_that_names_no_node() {
    let attempt = || {
        let store = Store::new();
        let mut host = Store::host(&ONE, &[]);
        host.left = link(b"a", &ONE);
        let write = merk(
            ROOT,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"h")),
        );
        let committed = store.commit(&[write], &[]);
        (store, committed)
    };
    let (_, refused) = attempt();
    assert!(
        matches!(refused, Err(WriterError::Batch(BatchError::NoChild { .. }))),
        "{refused:?}"
    );
    plant(Some(Fault::NoChildLaid));
    let (store, refused) = attempt();
    plant(None);
    match refused {
        Err(WriterError::Group(why)) => {
            assert!(why.contains("a link to a key that has no node"), "{why}");
        }
        other => panic!("the commit was answered with {other:?}"),
    }
    let fresh = Store::new().session.version();
    assert_eq!(store.session.version(), fresh, "nothing is published");
    assert_eq!(store.session.refused_links_by_key(), 0);
}

/// One transaction enters a Merk under the node `h`, puts a node into
/// it, removes that node, and writes `h` as it was: an entry with
/// nothing changed, which a group leaves out. Its commit makes that
/// entry whole, with the Merk that the transaction entered, and the
/// tie, which runs behind it, brings nothing of `h`: the group states
/// `h` once, and the Merk is handed over under it.
///
/// With the tie before the records of the hosts, `h` is brought as it
/// was committed, hosting nothing, and the group would state it twice:
/// the commit is refused by name and counted. Where that group is
/// taken, the later of the two statements counts, and the hand-over
/// finds no node that hosts the Merk.
#[test]
fn a_host_whose_own_entry_a_commit_makes_whole_is_stated_once() {
    let till_the_commit = || {
        let store = Store::new();
        let host = Store::host(&ONE, &[]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        store.commit(&[above], &[]).expect("a commit");
        store.hand_over();
        let (txn, pages) = store.begin();
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&top),
            &[],
            RootPut::Set(Some(b"m")),
        );
        Store::apply(&txn, &pages, &[below], &enter).expect("the Merk");
        let below = merk(UNDER, &[], &[b"m"], RootPut::Set(None));
        Store::apply(&txn, &pages, &[below], &[]).expect("the removal");
        let host = put(b"h", &ONE, ValuePut::Value(b"a tree"), None);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        Store::apply(&txn, &pages, &[above], &[]).expect("the host as it was");
        let committed = txn.commit().map(|_| ());
        (store, committed)
    };
    let scenario = || {
        let (store, committed) = till_the_commit();
        committed.expect("a commit");
        let named = store.session.group_named().expect("a group");
        assert_eq!(named.nodes[0], 1, "the host is stated once, whole");
        store.hand_over();
        assert_eq!(hosted_in_pages(&store, b"h"), 1);
        assert_eq!(store.session.refused_stated_twice(), 0);
    };
    assert!(fails_without_its_rule(Fault::NodeStatedTwice, scenario));
    assert!(fails_without_its_rule(Fault::TieBeforeTheHosts, scenario));
    // The refusal, by its name and counted.
    plant(Some(Fault::TieBeforeTheHosts));
    let (store, committed) = till_the_commit();
    plant(None);
    match committed {
        Err(WriterError::Group(why)) => assert!(why.contains("twice"), "{why}"),
        other => panic!("the commit was answered with {other:?}"),
    }
    assert_eq!(store.session.refused_stated_twice(), 1);
}

/// The prefix of a subtree under the node `q` of the Merk of `UNDER`,
/// and the one it has once that Merk stands under `MOVED`.
const INNER: Subtree = Subtree::new([7; 32]);
const INNER_MOVED: Subtree = Subtree::new([8; 32]);

/// A commit enters a Merk under a node, and stays in the log: the
/// entry of the node names the Merk with the tree type that its enter
/// gave, as one that the pages do not have. A transaction moves the
/// Merk above, and that one with it, and then puts the node again with
/// what it hosts: its entry names the Merk by the prefix that the move
/// brought it to. A hand-over makes pages of the commit, and the
/// transaction goes onto them. The pages have the Merk now, under the
/// prefix that it had: the view says nothing of the move, which is not
/// committed. The transaction finds the Merk by its generation: its
/// entry of the node names the Merk from there on as one that the
/// pages have, with no tree type of its own, and the Merk that the
/// move brought stands for it with its nodes in the pages. Its commit
/// is taken, and the pages that are made of that commit hold the Merk
/// under its host, under the prefix that the move brought it to, with
/// its root.
///
/// Where the transaction looks for the Merk under the prefix of the
/// record alone, its entry names the Merk still as one that an entry
/// entered. Where it keeps the Merk that the move brought as the Merk
/// stood before the hand-over, with no node in the pages, its commit
/// states the Merk with no root, and the hand-over behind it is
/// refused.
#[test]
fn a_host_of_a_merk_below_a_moved_one_is_stated_behind_a_hand_over_as_the_pages_have_it() {
    let scenario = || {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let inner = put(b"q", &ONE, ValuePut::Value(b"an item"), None);
        let below = merk(
            UNDER,
            std::slice::from_ref(&inner),
            &[],
            RootPut::Set(Some(b"q")),
        );
        store.commit(&[above, below], &enter).expect("a commit");
        store.hand_over();
        // A Merk is entered under `q`: the commit stays in the log,
        // and its entry of `q` names the Merk with its tree type.
        let enter = [SubtreeWrite::Enter {
            subtree: INNER,
            tree_type: &[0],
            host: Some(HostPut {
                subtree: UNDER,
                key: b"q",
                position: 0,
            }),
        }];
        let mut inner = put(b"q", &TWO, ValuePut::Value(b"a tree"), None);
        inner.hosted = Hosted::Set(&[INNER]);
        let above = merk(UNDER, std::slice::from_ref(&inner), &[], RootPut::Keep);
        let node = put(b"m", &ONE, ValuePut::Value(b"under"), None);
        let below = merk(
            INNER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"m")),
        );
        store.commit(&[above, below], &enter).expect("the enter");
        // The transaction moves the Merk above, and the one under `q`
        // with it: no node of either is written.
        let (txn, pages) = store.begin();
        {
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
                below: &[(INNER, INNER_MOVED)],
            }];
            let mut host = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
            host.hosted = Hosted::Set(&[MOVED]);
            let above = merk_of_the_host(&host, &[b"h"], RootPut::Set(Some(b"j")));
            Store::apply(&txn, &pages, &[above], &moved).expect("the move");
        }
        // Then it puts `q` again, with what it hosts.
        let kept = put(b"q", &ONE, ValuePut::Value(b"a tree"), None);
        let above = merk(MOVED, std::slice::from_ref(&kept), &[], RootPut::Keep);
        Store::apply(&txn, &pages, &[above], &[]).expect("the put of the host");
        // The prefix by which the transaction's entry of `q` names the
        // Merk, and whether it names it with a tree type.
        let named = |txn: &Txn<'_>| {
            let noted = txn.noted(MOVED, b"q").expect("what is noted of the key");
            let identity = noted.flatten().expect("the node of the transaction");
            let Some(Entry::Record(record)) = txn.node(identity) else {
                panic!("the entry of the host");
            };
            let Hosts::These(hosted) = &record.hosts else {
                panic!("the record names what it hosts");
            };
            let [merk] = &hosted[..] else {
                panic!("{hosted:?}");
            };
            (merk.subtree, merk.tree_type.is_some())
        };
        // By the prefix that the move brought the Merk to, as one
        // that an entry entered.
        assert_eq!(named(&txn), (*INNER_MOVED.as_bytes(), true));
        store.hand_over();
        // It goes onto the pages of the hand-over, as a caller that
        // takes the pages anew for its next operation.
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        assert!(Base::entry(&**pages, INNER)
            .expect("a read of the pages")
            .is_some());
        assert_eq!(named(&txn), (*INNER_MOVED.as_bytes(), false));
        txn.commit().expect("the commit behind the hand-over");
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, INNER_MOVED).expect("a read of the pages");
        let under = entry.and_then(|entry| entry.merk).expect("the Merk");
        let root = under.root.expect("the root of the Merk").identity;
        let found = Base::find(&**pages, INNER_MOVED, b"m").expect("a read of the pages");
        assert_eq!(Some(root), found.map(|(identity, _)| identity));
        let found = Base::find(&**pages, MOVED, b"q").expect("a read of the pages");
        let (identity, record) = found.expect("the node q");
        assert_eq!(record.value_hash, ONE);
        let at = record.cell.expect("a node of the pages");
        let hosted = lignin_tree::layer::Below::hosted(&**pages, identity, at);
        assert_eq!(hosted.expect("a read of the pages").len(), 1);
        assert!(Base::entry(&**pages, INNER)
            .expect("a read of the pages")
            .is_none());
    };
    assert!(fails_without_its_rule(
        Fault::MovedMerkByThePrefixOfItsRecord,
        scenario
    ));
    assert!(fails_without_its_rule(
        Fault::StandingsOfThePagesBefore,
        scenario
    ));
}

/// A Merk under the node `q` of a moved Merk, with no root and with a
/// record that no node links. The move names nothing below, so the
/// Merk is let go: it stands no more, and nothing is entered under the
/// prefix that its place has once the Merk above stands under `MOVED`.
///
/// The move does not write `q`. Its commit states `q` without the
/// Merk, as a record that it brings, and a drop record of the Merk
/// with no root, which names the prefix and the generation of its
/// row, the data column and the mark. After the hand-over the pages
/// name the Merk nowhere: `q` hosts nothing, nothing is entered under
/// either prefix, and no row of the Merk lies outside what the drop
/// record names. A subtree is then entered under `q` as under a node
/// that hosts nothing, and the views say so with no ask of the pages.
#[test]
fn a_merk_that_a_move_lets_go_below_the_moved_one_is_named_by_no_page_after_it() {
    let scenario = || {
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
        // A node of the Merk under `q` that its tree does not reach.
        let loose = put(b"m", &ONE, ValuePut::Value(b"loose"), None);
        let lowest = merk(INNER, std::slice::from_ref(&loose), &[], RootPut::Set(None));
        (store.commit(&[above, below, lowest], &enter)).expect("a commit");
        store.hand_over();
        let (txn, pages) = store.begin();
        let entry = Base::entry(&*pages, INNER).expect("a read of the pages");
        let let_go = entry.and_then(|entry| entry.merk).expect("the Merk");
        assert!(let_go.root.is_none() && let_go.unlinked);
        let row = row_key(Unit::data(INNER), let_go.generation, b"m").expect("a row");
        assert!(store.pages.row(&row).is_some(), "the record is a row");
        // The move names nothing below.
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
        // The commit states a drop record of the Merk, which says what
        // is there: the prefix and the generation that the pages have
        // its row under, the data column, and the mark.
        let drops = store.session.group_drops().expect("the group of the move");
        let of_it = (let_go.generation.get(), *INNER.as_bytes(), true, true);
        assert_eq!(drops, [of_it]);
        store.hand_over();
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        for subtree in [INNER, INNER_MOVED] {
            let entry = Base::entry(&**pages, subtree).expect("a read of the pages");
            assert!(entry.is_none(), "{subtree:?}");
        }
        let found = Base::find(&**pages, MOVED, b"q").expect("a read of the pages");
        let (identity, record) = found.expect("the node q");
        let at = record.cell.expect("a node of the pages");
        let hosted = lignin_tree::layer::Below::hosted(&**pages, identity, at);
        assert_eq!(hosted.expect("a read of the pages").len(), 0);
        // No row of the Merk lies outside what its drop record names:
        // none under the prefix that its place has now.
        let under_moved = row_key(Unit::data(INNER_MOVED), let_go.generation, b"m");
        assert_eq!(store.pages.row(&under_moved.expect("a row")), None);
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
        let asked = || {
            let counts = store.session.counts();
            let through = counts.through_hosts.load(Ordering::Relaxed);
            through + counts.hosts_none.load(Ordering::Relaxed)
        };
        let before = asked();
        (store.commit(&[top, above, below], &enter)).expect("a commit");
        assert_eq!(asked(), before, "the views say what is entered");
        store.hand_over();
        assert!(store.in_pages(INNER_MOVED, b"u"));
        // Before anything drains the pages, a tree is made again at the
        // old path, down to the key of the Merk that was let go: `h`
        // in the base Merk, `q` in its Merk, and a Merk under `q`. Each
        // is a new Merk, with a generation of its own. The row of the
        // old record lies in the store still, under the old
        // generation, and nothing under the old path reads it: not
        // the open of the subtree, not a read of the key, not a range.
        assert!(store.pages.row(&row).is_some(), "nothing was drained");
        let enter = [UNDER, INNER].map(|subtree| SubtreeWrite::Enter {
            subtree,
            tree_type: &[0],
            host: Some(hosts[usize::from(subtree == INNER)]),
        });
        let mut top = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        top.hosted = Hosted::Set(&[MOVED]);
        top.left = link(b"h", &TWO);
        let again = Store::host(&TWO, &[UNDER]);
        let nodes = [again, top];
        let above = merk(ROOT, &nodes, &[], RootPut::Keep);
        let mut inner = put(b"q", &ONE, ValuePut::Value(b"a tree"), None);
        inner.hosted = Hosted::Set(&[INNER]);
        let below = merk(
            UNDER,
            std::slice::from_ref(&inner),
            &[],
            RootPut::Set(Some(b"q")),
        );
        (store.commit(&[above, below], &enter)).expect("the tree again");
        for handed in [false, true] {
            if handed {
                store.hand_over();
            }
            let (txn, pages) = store.begin();
            let holds = txn.holds_nodes(&*pages, INNER).expect("an answer");
            assert!(
                !holds,
                "handed over {handed}: the Merk under the old path holds no node"
            );
            if !handed {
                continue;
            }
            let entry = Base::entry(&*pages, INNER).expect("a read of the pages");
            let made = entry.expect("the subtree is entered").merk;
            if let Some(made) = made {
                assert_ne!(made.generation, let_go.generation);
                assert!(made.root.is_none() && !made.unlinked);
            }
            let found = Base::find(&*pages, INNER, b"m").expect("a read of the pages");
            assert!(found.is_none(), "no node under the key");
            let read = Base::record(&*pages, Unit::data(INNER), b"m");
            assert_eq!(
                read.expect("a read of the pages"),
                None,
                "no record under the key"
            );
            let keys = Base::flat_keys(&*pages, Unit::data(INNER), &[], None);
            assert!(
                keys.expect("a read of the pages").is_empty(),
                "no record in the range"
            );
        }
        assert!(store.pages.row(&row).is_some(), "nothing was drained");
    };
    assert!(fails_without_its_rule(
        Fault::LetGoBelowAMoveUnstated,
        scenario
    ));
    assert!(fails_without_its_rule(
        Fault::PagesSayWhatIsEntered,
        scenario
    ));
}

/// How a record that no node links is held when a move comes.
#[derive(Debug, Clone, Copy)]
enum Loose {
    /// A hand-over ran between its write and the move: a flat row.
    Row,
    /// None ran: a node that its commit made, which the layer holds.
    Made,
    /// A node of the pages that a later change set left with nothing
    /// over it, with no hand-over since.
    OfThePages,
}

/// A move takes a Merk below the moved one that it does not name and
/// that has no root as a drop takes it, and a record that no node
/// links goes with it: as a flat row, where a hand-over ran between
/// the write of the record and the move, and as a node, where none
/// ran, be it a node that its commit made or a node of the pages that
/// a later change set left with nothing over it. In each the record is
/// gone, and nothing stands under the old prefix nor under the one
/// that its place has now: behind the commit of the move, and behind
/// the hand-over of that commit.
#[test]
fn a_record_that_no_node_links_leaves_with_a_merk_that_a_move_lets_go_as_a_node_and_as_a_row() {
    for loose in [Loose::Row, Loose::Made, Loose::OfThePages] {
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
        store.commit(&[above, below], &enter).expect("the trees");
        store.hand_over();
        let record = put(b"m", &ONE, ValuePut::Value(b"loose"), None);
        match loose {
            Loose::Row | Loose::Made => {
                let lowest = merk(
                    INNER,
                    std::slice::from_ref(&record),
                    &[],
                    RootPut::Set(None),
                );
                store.commit(&[lowest], &[]).expect("the record");
                if matches!(loose, Loose::Row) {
                    store.hand_over();
                }
            }
            Loose::OfThePages => {
                let mut over = put(b"n", &ONE, ValuePut::Value(b"over it"), None);
                over.left = link(b"m", &ONE);
                let nodes = [over, record];
                let lowest = merk(INNER, &nodes, &[], RootPut::Set(Some(b"n")));
                store
                    .commit(&[lowest], &[])
                    .expect("the record under a node");
                store.hand_over();
                // The node over it is removed by a change set that is
                // not tight and does not name the record.
                let rootless = merk(INNER, &[], &[b"n"], RootPut::Set(None));
                let batch = Batch {
                    merks: &[rootless],
                    ..Batch::default()
                };
                let (txn, pages) = store.begin();
                let staged = Staged {
                    tight: false,
                    ..Staged::at(txn.stamp())
                };
                txn.apply(&batch, &staged, &*pages).expect("a batch");
                txn.commit().expect("a commit");
            }
        }
        // The record is held as the case says, and a reader has it.
        assert!(store.standing(INNER).is_some(), "{loose:?}");
        let (txn, pages) = store.begin();
        let entry = Base::entry(&*pages, INNER).expect("a read of the pages");
        let let_go = entry.and_then(|entry| entry.merk).expect("the Merk");
        let row = row_key(Unit::data(INNER), let_go.generation, b"m").expect("a row");
        let as_a_row = store.pages.row(&row).is_some();
        let of_the_pages = store.in_pages(INNER, b"m");
        let noted = txn.noted(INNER, b"m").expect("an answer");
        match loose {
            Loose::Row => assert!(as_a_row && !of_the_pages, "{loose:?}"),
            Loose::Made => {
                assert!(!as_a_row && !of_the_pages, "{loose:?}");
                assert!(matches!(noted, Some(Some(_))), "{loose:?}: {noted:?}");
            }
            Loose::OfThePages => {
                assert!(!as_a_row && of_the_pages, "{loose:?}");
                assert_eq!(noted, None, "{loose:?}");
            }
        }
        // The move names nothing below.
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
        for handed in [false, true] {
            if handed {
                store.hand_over();
            }
            let named = format!("{loose:?}, behind the hand-over of the move: {handed}");
            let (txn, pages) = store.begin();
            for subtree in [INNER, INNER_MOVED] {
                assert!(store.standing(subtree).is_none(), "{named}: {subtree:?}");
                let noted = txn.noted(subtree, b"m").expect("an answer");
                assert_eq!(noted, Some(None), "{named}: {subtree:?}");
                let holds = txn.holds_nodes(&*pages, subtree).expect("an answer");
                assert!(!holds, "{named}: {subtree:?}");
                if !handed {
                    continue;
                }
                let entry = Base::entry(&*pages, subtree).expect("a read of the pages");
                assert!(entry.is_none(), "{named}: {subtree:?}");
                let found = Base::find(&*pages, subtree, b"m").expect("a read of the pages");
                assert!(found.is_none(), "{named}: {subtree:?}");
                let read = Base::record(&*pages, Unit::data(subtree), b"m");
                assert_eq!(
                    read.expect("a read of the pages"),
                    None,
                    "{named}: {subtree:?}"
                );
                let keys = Base::flat_keys(&*pages, Unit::data(subtree), &[], None);
                assert!(
                    keys.expect("a read of the pages").is_empty(),
                    "{named}: {subtree:?}"
                );
            }
        }
    }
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

/// What a scenario panics with, where it does.
fn panics_with(scenario: impl Fn()) -> Option<String> {
    let payload = catch_unwind(AssertUnwindSafe(scenario)).err()?;
    let said = payload.downcast_ref::<String>().cloned();
    said.or_else(|| {
        payload
            .downcast_ref::<&str>()
            .map(|said| (*said).to_owned())
    })
}

/// A change set that is not tight can put a node as it was and leave
/// it with nothing over it: the node over it is put with no link to
/// it, and the key is not removed. The pages have the node as a record
/// of the Merk, linked. No commit states a node that is put as it was:
/// the layer holds an entry of the node that the group does not state,
/// and the hand-over takes such a node as the pages have it. It states
/// the node as a flat row and its record removed: with `under` the node
/// has a child, which becomes a row with it.
///
/// Where the hand-over passes over a node that the layer holds an entry
/// of, the node is neither a row nor removed, and the hand-over is held
/// to what a reader had before it: the key has no record any more.
#[test]
fn a_node_of_the_pages_that_is_put_as_it_was_and_linked_no_more_is_handed_over_as_a_flat_row() {
    for under in [false, true] {
        let scenario = || {
            let store = Store::new();
            let enter = [SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            }];
            let host = Store::host(&ONE, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
            let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
            top.left = link(b"c", &ONE);
            let mut child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
            let below = put(b"a", &ONE, ValuePut::Value(b"below"), None);
            let mut nodes = vec![top];
            if under {
                child.left = link(b"a", &ONE);
                nodes.push(below);
            }
            nodes.push(child);
            let merk_under = merk(UNDER, &nodes, &[], RootPut::Set(Some(b"m")));
            store
                .commit(&[above, merk_under], &enter)
                .expect("a commit");
            store.hand_over();
            assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
            // The node over it with no link, and the node as it was.
            let host = Store::host(&TWO, &[UNDER]);
            let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
            let top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
            let mut child = put(b"c", &ONE, ValuePut::Value(b"child"), None);
            if under {
                child.left = link(b"a", &ONE);
            }
            let nodes = [top, child];
            let merk_under = merk(UNDER, &nodes, &[], RootPut::Set(Some(b"m")));
            let batch = Batch {
                merks: &[above, merk_under],
                ..Batch::default()
            };
            let (txn, pages) = store.begin();
            let staged = Staged {
                tight: false,
                ..Staged::at(txn.stamp())
            };
            txn.apply(&batch, &staged, &*pages).expect("a batch");
            txn.commit().expect("a commit");
            store.hand_over();
            assert!(store.in_pages(UNDER, b"m"));
            assert!(!store.in_pages(UNDER, b"c") && !store.in_pages(UNDER, b"a"));
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
            let named = entry.and_then(|entry| entry.merk).expect("the Merk");
            assert!(named.unlinked, "the Merk says that it holds such a record");
            let rows: &[(&[u8], &[u8])] = match under {
                true => &[
                    (b"c", b"the node c with child"),
                    (b"a", b"the node a with below"),
                ],
                false => &[(b"c", b"the node c with child")],
            };
            assert_eq!(store.session.made_whole()[3], rows.len() as u64);
            for (key, row) in rows {
                let at = row_key(Unit::data(UNDER), named.generation, key).expect("a row");
                assert_eq!(store.pages.row(&at).as_deref(), Some(*row));
            }
        };
        scenario();
        plant(Some(Fault::UnlinkedAsItWasLeft));
        let said = panics_with(scenario);
        plant(None);
        let said = said.expect("the hand-over fails without the rule");
        // A build with debug assertions fails it by this name; one
        // without them fails the scenario at what it asks.
        let named = said.contains("a hand-over changed a stored record");
        assert!(
            named || !cfg!(debug_assertions),
            "with a node under it: {under}: {said}"
        );
    }
}

/// A node that is left with nothing over it is left with what hangs
/// under it as far as the tree does not reach it. A change set that is
/// not tight makes the child of the root the root, and puts the node
/// that was the root as it was, with its link to that child. The child
/// hosts a Merk and stays in its tree: the batch is taken, the node
/// that was the root is handed over as a flat row, and the child hosts
/// its Merk in the new pages. Asked for everything that its record
/// links, the node would be one that leaves a host with it, and its
/// batch would be refused.
#[test]
fn a_node_that_is_left_with_a_link_to_a_host_that_the_tree_keeps_is_taken() {
    let scenario = || {
        let store = Store::new();
        let below = HostPut {
            subtree: UNDER,
            key: b"c",
            position: 0,
        };
        let enter = [
            SubtreeWrite::Enter {
                subtree: UNDER,
                tree_type: &[0],
                host: Some(HOST),
            },
            SubtreeWrite::Enter {
                subtree: CHILD,
                tree_type: &[0],
                host: Some(below),
            },
        ];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let mut child = put(b"c", &ONE, ValuePut::Value(b"a tree"), None);
        child.hosted = Hosted::Set(&[CHILD]);
        let nodes = [top, child];
        let node = put(b"n", &ONE, ValuePut::Value(b"below"), None);
        let merks = [
            above,
            merk(UNDER, &nodes, &[], RootPut::Set(Some(b"m"))),
            merk(
                CHILD,
                std::slice::from_ref(&node),
                &[],
                RootPut::Set(Some(b"n")),
            ),
        ];
        store.commit(&merks, &enter).expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"m") && store.in_pages(UNDER, b"c"));
        // The child is the root, and the node that was the root is
        // put as it was.
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
        top.left = link(b"c", &ONE);
        let mut child = put(b"c", &TWO, ValuePut::Value(b"a tree"), None);
        child.hosted = Hosted::Set(&[CHILD]);
        let nodes = [child, top];
        let merk_under = merk(UNDER, &nodes, &[], RootPut::Set(Some(b"c")));
        let batch = Batch {
            merks: &[above, merk_under],
            ..Batch::default()
        };
        let (txn, pages) = store.begin();
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages).expect("a batch");
        txn.commit().expect("a commit");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"c") && !store.in_pages(UNDER, b"m"));
        assert!(store.entered_in_pages(CHILD) && store.in_pages(CHILD, b"n"));
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
        let named = entry.and_then(|entry| entry.merk).expect("the Merk");
        let row = row_key(Unit::data(UNDER), named.generation, b"m").expect("a row");
        assert_eq!(
            store.pages.row(&row).as_deref(),
            Some(&b"the node m with top"[..])
        );
    };
    assert!(fails_without_its_rule(
        Fault::LeftWithWhatTheTreeKeeps,
        scenario
    ));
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
    assert!(fails_without_its_rule(Fault::MadeMerkUnnamed, scenario));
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
        // The commit stated the host; the hand-over states the root
        // over it as its page has it.
        assert_eq!(store.session.made_whole()[4], 1, "the root over the host");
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
    // element hosts, told again behind the hand-over of that Merk, in
    // a commit that is taken with its refusal planted out.
    let store = Store::new();
    store.hand_over_elsewhere(1);
    let again = put(b"e", &TWO, ValuePut::Value(b"told again"), None);
    let write = merk(ELSEWHERE, std::slice::from_ref(&again), &[], RootPut::Keep);
    plant(Some(Fault::NodeBehindTheHandOverOfAMerkWithNoHost));
    let taken = store.commit(&[write], &[]);
    plant(None);
    taken.expect("a commit");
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
        // The commit stated the host; the hand-over states the node
        // over it as its page has it.
        assert_eq!(store.session.made_whole()[4], 1, "the node over the host");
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
/// among the namespaces, and its root hangs from that entry, which the
/// pages do not keep for a later commit. A commit that writes a node
/// into such a Merk behind its hand-over and states nothing of the
/// entry is refused at the commit by name, counted, and nothing of it
/// is published: no hand-over could state it. So with the root kept
/// and with the root stated as it is. In the group of the commit that
/// stated the entry the node is taken, and behind the hand-over a
/// commit that moves the root is: it states the entry.
#[test]
fn a_node_written_into_a_merk_that_no_element_hosts_behind_its_hand_over_is_refused_by_name() {
    let named = "which no element hosts, behind its hand-over";
    for stated in [false, true] {
        let root = || match stated {
            true => RootPut::Set(Some(b"e")),
            false => RootPut::Keep,
        };
        let scenario = || {
            let store = Store::new();
            store.hand_over_elsewhere(1);
            let version = store.session.version();
            let again = put(b"e", &TWO, ValuePut::Value(b"told again"), None);
            let write = merk(ELSEWHERE, std::slice::from_ref(&again), &[], root());
            match store.commit(&[write], &[]) {
                Err(WriterError::Group(why)) => assert!(why.contains(named), "{why}"),
                other => panic!("the root stated: {stated}: {other:?}"),
            }
            assert_eq!(store.session.version(), version);
            assert_eq!(store.session.refused_with_no_host(), 1);
            let handed = store.pages.hand_over(&store.session);
            assert!(!handed.expect("a hand-over"), "nothing was committed");
            // The commits go on into pages.
            let mut over = put(b"o", &TWO, ValuePut::Value(b"over"), None);
            over.left = link(b"e", &[1; 32]);
            let write = merk(
                ELSEWHERE,
                std::slice::from_ref(&over),
                &[],
                RootPut::Set(Some(b"o")),
            );
            store
                .commit(&[write], &[])
                .expect("a commit that moves the root");
            store.hand_over();
            assert!(store.in_pages(ELSEWHERE, b"o") && store.in_pages(ELSEWHERE, b"e"));
        };
        assert!(
            fails_without_its_rule(Fault::NodeBehindTheHandOverOfAMerkWithNoHost, scenario),
            "the root stated: {stated}"
        );
        // In the group of the commit that stated the entry.
        let store = Store::new();
        let first = put(b"e", &ONE, ValuePut::Value(b"told"), None);
        let write = merk(
            ELSEWHERE,
            std::slice::from_ref(&first),
            &[],
            RootPut::Set(Some(b"e")),
        );
        store.commit(&[write], &[]).expect("the first node");
        let again = put(b"e", &TWO, ValuePut::Value(b"told again"), None);
        let write = merk(ELSEWHERE, std::slice::from_ref(&again), &[], root());
        store
            .commit(&[write], &[])
            .expect("a node in the same group");
        store.hand_over();
        assert!(store.in_pages(ELSEWHERE, b"e"), "the root stated: {stated}");
        assert_eq!(store.session.refused_with_no_host(), 0);
    }
}

/// What the writer is to take once the pages keep the entry among the
/// namespaces of a Merk that no element hosts: a node that a commit
/// writes into such a Merk behind its first hand-over is handed over
/// like any other, with the root kept and with the root stated.
#[test]
#[ignore = "until the entry among the namespaces is kept, the commit is refused by name: a node \
            is written into a Merk which no element hosts, behind its hand-over"]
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
        // The commit states the node that hosts the Merk, as it is
        // committed. Where the pages alone hold that node the
        // hand-over lays its entry, and no node of the Merk; where the
        // transaction put it as it is, the layer has the entry.
        assert_eq!(store.session.made_whole()[4], u64::from(!put_and_removed));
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
    assert!(fails_without_its_rule(Fault::HostLeftOutUnowed, || {
        scenario(false)
    }));
    // Where the transaction put the host as it is, the commit states
    // it as the tie of the Merk, whatever the hand-over is owed.
    scenario(true);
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
/// one Merk and removes the node of the second, with no drop of that
/// Merk. No record names the Merk any more, and it holds nothing: it
/// leaves with the commit. The commit states its drop record, the view
/// has nothing under its prefix from then on, and the record of the
/// host in the new pages hosts the one Merk that its element has a
/// place for.
#[test]
fn a_merk_with_nothing_in_it_that_the_record_of_its_host_names_no_more_leaves_with_the_commit() {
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
        let standing = |subtree: Subtree| {
            let view = store.session.view();
            let stands = view.subtrees.stands.get(subtree.as_bytes());
            stands.cloned().flatten()
        };
        let second = standing(MOVED).expect("the second Merk");
        let mut host = put(b"h", &TWO, ValuePut::Value(b"a tree of one"), None);
        host.hosted = Hosted::Set(&[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
        let gone: [&[u8]; 1] = [b"v"];
        let two = merk(MOVED, &[], &gone, RootPut::Set(None));
        store.commit(&[above, two], &[]).expect("a commit");
        assert!(standing(MOVED).is_none(), "nothing stands there");
        assert!(standing(UNDER).is_some());
        let drops = store
            .session
            .group_drops()
            .expect("the group of the commit");
        let of_it = (second.generation.get(), *MOVED.as_bytes(), true, false);
        assert_eq!(drops, [of_it]);
        assert_eq!(store.session.unnamed_holding(), 0);
        store.hand_over();
        assert!(store.in_pages(UNDER, b"u"));
        assert!(!store.in_pages(MOVED, b"v") && !store.entered_in_pages(MOVED));
        assert_eq!(hosted_in_pages(&store, b"h"), 1);
    };
    assert!(fails_without_its_rule(
        Fault::GoneHostKeepsItsMerk,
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

/// A commit that is refused and keeps its transaction leaves the
/// transaction as it was. A transaction enters a child under a node of
/// a tree, writes a record of the tree under the key of that node, and
/// states a second tree anew, which a commit beside it drops. Its
/// commit is refused for that tree, and the child is hosted by its
/// node for the transaction still, as it was before the commit: the
/// commit makes the child one that no element hosts only where it is
/// taken.
#[test]
fn a_refused_commit_leaves_a_merk_that_it_would_let_go_as_the_transaction_entered_it() {
    let scenario = || {
        let store = Store::with_a_tree_of_records();
        let second = HostPut {
            subtree: ROOT,
            key: b"j",
            position: 0,
        };
        let enter = [SubtreeWrite::Enter {
            subtree: BESIDE,
            tree_type: &[0],
            host: Some(second),
        }];
        let mut tree = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        tree.hosted = Hosted::Set(&[BESIDE]);
        tree.left = link(b"h", &ONE);
        let above = merk(
            ROOT,
            std::slice::from_ref(&tree),
            &[],
            RootPut::Set(Some(b"j")),
        );
        store.commit(&[above], &enter).expect("a second tree");
        store.hand_over();
        let (txn, pages) = store.begin();
        Store::make_the_child(&txn, &pages, false, false);
        Store::write_the_record(&txn, &pages);
        let anew = [SubtreeWrite::Convert {
            subtree: BESIDE,
            tree_type: &[7],
            position: None,
        }];
        Store::apply(&txn, &pages, &[], &anew).expect("stated anew");
        let before = txn.own_host(CHILD);
        assert!(matches!(before, Some(Some(_))), "{before:?}");
        // A commit beside it drops the second tree.
        let mut gone = put(b"j", &TWO, ValuePut::Value(b"an item"), None);
        gone.hosted = Hosted::Set(&[]);
        gone.left = link(b"h", &ONE);
        let above = merk(ROOT, std::slice::from_ref(&gone), &[], RootPut::Keep);
        let drop = [SubtreeWrite::Drop { subtree: BESIDE }];
        store.commit(&[above], &drop).expect("the drop beside");
        let refused = txn.commit().map(|_| ());
        let not_entered = WriterError::Batch(BatchError::NotEntered { subtree: BESIDE });
        assert_eq!(refused, Err(not_entered));
        assert_eq!(txn.own_host(CHILD), before);
    };
    assert!(fails_without_its_rule(
        Fault::LetGoKeptOverARefusal,
        scenario
    ));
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

/// What the writer is to take once a Merk that no element hosts is
/// taken out from under the names above it: it stands by its entry,
/// also below a tree that is dropped. The tree above the child whose
/// host a record took is dropped; the child stays entered with what it
/// holds, in the views as in the pages, and is dropped by its prefix
/// afterwards.
#[test]
#[ignore = "until a Merk that no element hosts stands by its entry below a tree that is dropped, \
            the views have it standing no more there: its drop by its prefix is refused as not \
            entered, and the pages keep its entry"]
fn a_merk_that_no_element_hosts_stands_by_its_entry_below_a_tree_that_is_dropped() {
    for record in Written::EACH {
        let store = Store::with_a_record_over_the_child(record, false);
        store.hand_over();
        assert!(store.entered_in_pages(CHILD), "{record:?}");
        let host = Store::host(&TWO, &[]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        let dropped = [SubtreeWrite::Drop { subtree: UNDER }];
        store
            .commit(&[above], &dropped)
            .expect("the drop of the tree");
        store.hand_over();
        assert!(!store.entered_in_pages(UNDER), "{record:?}");
        assert!(store.entered_in_pages(CHILD), "{record:?}");
        assert!(store.in_pages(CHILD, b"n"), "{record:?}");
        let dropped = [SubtreeWrite::Drop { subtree: CHILD }];
        store.commit(&[], &dropped).expect("the drop of the child");
        store.hand_over();
        assert!(!store.entered_in_pages(CHILD), "{record:?}");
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
/// batch drops the Merk under that node, which holds a node. Where the
/// transaction that entered the Merk if it was absent removes the host
/// itself, its commit is refused. Any other such commit is taken: no
/// record names the Merk from then on, and it stands on by an entry of
/// its own, as a Merk that no element hosts, and is counted. The new
/// pages have it entered, with its node, and no node under the key of
/// its host.
#[test]
fn a_merk_with_a_node_whose_host_a_change_set_removed_with_no_drop_stands_by_its_entry() {
    #[derive(Debug, PartialEq, Eq)]
    enum Ends {
        CommitRefused,
        StandsByItsEntry,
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
        assert_eq!(store.host_of(CHILD), None);
        assert_eq!(store.session.unnamed_holding(), 1);
        let tried = store.pages.would_hand_over(&store.session);
        tried.expect("a hand-over that is tried");
        store.hand_over();
        assert!(store.entered_in_pages(CHILD) && !store.in_pages(UNDER, b"k"));
        assert!(store.in_pages(CHILD, b"n"));
        Ends::StandsByItsEntry
    };
    // The Merk was entered, and its host removed, by one transaction.
    assert_eq!(ends(true, false, false), Ends::CommitRefused);
    let scenario = || {
        assert_eq!(ends(false, false, false), Ends::StandsByItsEntry);
        // By a later commit, in the group of the commit that wrote the
        // Merk.
        assert_eq!(ends(false, true, false), Ends::StandsByItsEntry);
        assert_eq!(ends(true, true, false), Ends::StandsByItsEntry);
    };
    // With the Merk left under the node that is gone, no record names
    // it and it has no entry.
    assert!(fails_without_its_rule(
        Fault::GoneHostKeepsItsMerk,
        scenario
    ));
}

/// The same behind the hand-over of the group that wrote the Merk: the
/// group of the removal states the entry of the Merk, and the new
/// pages have it entered by that entry, with the node that the pages
/// before had of it.
#[test]
fn a_merk_in_the_pages_whose_host_a_change_set_removed_with_no_drop_stands_by_its_entry() {
    for if_absent in [false, true] {
        let scenario = || {
            let store = Store::with_a_tree_of_records();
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
            store.commit(&merks, &enter).expect("the child");
            store.hand_over();
            let gone = merk(UNDER, &[], &[b"k"], RootPut::Set(None));
            store.commit(&[gone], &[]).expect("the removal of the host");
            assert_eq!(store.host_of(CHILD), None);
            assert_eq!(store.session.unnamed_holding(), 1);
            store.hand_over();
            assert!(store.entered_in_pages(CHILD) && !store.in_pages(UNDER, b"k"));
            assert!(store.in_pages(CHILD, b"n"));
        };
        assert!(
            fails_without_its_rule(Fault::GoneHostKeepsItsMerk, scenario),
            "entered if absent: {if_absent}"
        );
    }
}

/// The same of a Merk that has no root and holds a node all the same.
/// A change set that is not tight removes the node of the root, states
/// no root and leaves the node that hung under it: the pages have that
/// node, no node links it, and a read finds it by its key. With the
/// host removed and no drop, in the same batch or in a later commit,
/// the Merk stands by its entry, and the hand-over states the node as
/// a flat row of it.
#[test]
fn a_merk_with_no_root_that_holds_a_node_of_the_pages_stands_by_its_entry_when_its_host_goes() {
    for same in [true, false] {
        let scenario = || node_of_the_pages_under_no_root(same);
        assert!(
            fails_without_its_rule(Fault::NodeOfThePagesUnasked, scenario),
            "in the same batch: {same}"
        );
    }
}

/// The commit that lets a Merk go asks the pages of a Merk with the
/// mark alone, and a Merk has no mark only while every change set that
/// left it a node which no node links put or removed a node. A change
/// set that is not tight, writes no node and states no root leaves the
/// node of the pages under no root and marks nothing: Merk's store
/// stages no such change set. A debug build holds the commit to it,
/// and fails where the Merk would leave with a node that the pages
/// hold.
#[test]
#[cfg(debug_assertions)]
fn a_merk_with_no_root_and_no_mark_that_is_let_go_is_held_to_no_node_in_the_pages() {
    let scenario = || {
        let store = Store::with_a_tree_of_records();
        let enter = [SubtreeWrite::Enter {
            subtree: CHILD,
            tree_type: &[0],
            host: Some(KEY_OF_THE_CHILD),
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
        store.commit(&merks, &enter).expect("the child");
        store.hand_over();
        let rootless = merk(CHILD, &[], &[], RootPut::Set(None));
        let gone = merk(UNDER, &[], &[b"k"], RootPut::Set(None));
        let batch = Batch {
            merks: &[gone, rootless],
            ..Batch::default()
        };
        let (txn, pages) = store.begin();
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages).expect("a batch");
        let _ = txn.commit();
    };
    let said = panics_with(scenario).expect("the commit is held to it");
    assert!(
        said.contains("has no root and no mark, and the pages hold a node of it"),
        "{said}"
    );
}

/// The scenario of the test above: with `same` the host is removed in
/// the batch that leaves the Merk with no root.
fn node_of_the_pages_under_no_root(same: bool) {
    let store = Store::with_a_tree_of_records();
    let enter = [SubtreeWrite::Enter {
        subtree: CHILD,
        tree_type: &[0],
        host: Some(KEY_OF_THE_CHILD),
    }];
    let mut host = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
    host.hosted = Hosted::Set(&[CHILD]);
    let mut node = put(b"n", &ONE, ValuePut::Value(b"below"), None);
    node.left = link(b"c", &ONE);
    let left = put(b"c", &ONE, ValuePut::Value(b"left"), None);
    let below = [node, left];
    let merks = [
        merk(
            UNDER,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"k")),
        ),
        merk(CHILD, &below, &[], RootPut::Set(Some(b"n"))),
    ];
    store.commit(&merks, &enter).expect("the child");
    store.hand_over();
    assert!(store.in_pages(CHILD, b"n") && store.in_pages(CHILD, b"c"));
    let rootless = merk(CHILD, &[], &[b"n"], RootPut::Set(None));
    let gone = merk(UNDER, &[], &[b"k"], RootPut::Set(None));
    let loose = |merks: &[MerkWrite<'_>]| {
        let batch = Batch {
            merks,
            ..Batch::default()
        };
        let (txn, pages) = store.begin();
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages).expect("a batch");
        txn.commit().expect("a commit");
    };
    match same {
        true => loose(&[gone, rootless]),
        false => {
            loose(&[rootless]);
            store.commit(&[gone], &[]).expect("the removal of the host");
        }
    }
    assert_eq!(store.host_of(CHILD), None, "in the same batch: {same}");
    assert_eq!(
        store.session.unnamed_holding(),
        1,
        "in the same batch: {same}"
    );
    store.hand_over();
    assert!(store.entered_in_pages(CHILD) && !store.in_pages(UNDER, b"k"));
    assert!(!store.in_pages(CHILD, b"n") && !store.in_pages(CHILD, b"c"));
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let entry = Base::entry(&**pages, CHILD).expect("a read of the pages");
    let named = entry.and_then(|entry| entry.merk).expect("the Merk");
    let row = row_key(Unit::data(CHILD), named.generation, b"c").expect("a row");
    assert_eq!(
        store.pages.row(&row).as_deref(),
        Some(&b"the node c with left"[..]),
        "in the same batch: {same}"
    );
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
        Self::with_two_merks_under(Self::new(), handed_over)
    }

    /// [`Self::with_two_merks_under_one_node`], made in `store`.
    fn with_two_merks_under(store: Self, handed_over: bool) -> Self {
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
    // Without the rule, the commit states the node without the Merk
    // that was dropped. The drop of the Merk at the last place is
    // taken, and the pages name it no more. The drop of the Merk at
    // the first place would leave the other at a place with nothing
    // before it, and is refused by that name.
    let without = |handed_over: bool, dropped: Subtree| {
        let store = Store::with_two_merks_under_one_node(handed_over);
        plant(Some(Fault::DropLeavesItsHost));
        let taken = store.commit(&[], &[SubtreeWrite::Drop { subtree: dropped }]);
        plant(None);
        (store, taken)
    };
    for handed_over in [false, true] {
        match without(handed_over, UNDER).1 {
            Err(WriterError::Group(why)) => assert!(
                why.contains("lies before one that the node hosts still"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
        let (store, taken) = without(handed_over, BESIDE);
        taken.expect("the drop of the last Merk of its node");
        store.hand_over();
        assert!(store.entered_in_pages(UNDER) && !store.entered_in_pages(BESIDE));
        assert!(store.in_pages(UNDER, b"m"));
    }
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

/// A subtree under the node `m` of the Merk of `GRANDCHILD`.
const DEEPEST: Subtree = Subtree::new([12; 32]);

impl Store {
    /// A chain of four Merks, each under the node `m` of the one
    /// above it, and the first under the node `h` of the base Merk:
    /// those of `UNDER`, `CHILD`, `GRANDCHILD` and `DEEPEST`. Each has
    /// the root `m` and its left child `c`. Handed over.
    fn with_a_chain_of_merks() -> Self {
        let store = Self::new();
        store.make_the_chain().expect("a commit");
        store.hand_over();
        for subtree in [UNDER, CHILD, GRANDCHILD, DEEPEST] {
            assert!(store.in_pages(subtree, b"m") && store.in_pages(subtree, b"c"));
        }
        store
    }

    /// One commit that enters the four Merks of
    /// [`Self::with_a_chain_of_merks`] and writes their nodes and the
    /// node `h` of the base Merk.
    fn make_the_chain(&self) -> Result<(), WriterError> {
        let chain = [UNDER, CHILD, GRANDCHILD, DEEPEST];
        let under_m = |subtree| HostPut {
            subtree,
            key: b"m",
            position: 0,
        };
        let hosts = [HOST, under_m(UNDER), under_m(CHILD), under_m(GRANDCHILD)];
        let enter: Vec<SubtreeWrite<'_>> = (chain.iter().zip(hosts))
            .map(|(subtree, host)| SubtreeWrite::Enter {
                subtree: *subtree,
                tree_type: &[0],
                host: Some(host),
            })
            .collect();
        let host = Self::host(&ONE, &[UNDER]);
        let below = [[CHILD], [GRANDCHILD], [DEEPEST]];
        let tops: Vec<[NodePut<'_>; 2]> = (0..chain.len())
            .map(|at| {
                let mut top = put(b"m", &ONE, ValuePut::Value(b"top"), None);
                top.left = link(b"c", &ONE);
                if let Some(below) = below.get(at) {
                    top.hosted = Hosted::Set(&below[..]);
                }
                [top, put(b"c", &ONE, ValuePut::Value(b"child"), None)]
            })
            .collect();
        let mut merks = vec![merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")))];
        for (subtree, nodes) in chain.iter().zip(&tops) {
            merks.push(merk(*subtree, nodes, &[], RootPut::Set(Some(b"m"))));
        }
        self.commit(&merks, &enter)
    }
}

/// A commit states a node with nothing over it, in a Merk that the
/// pages have, and a later commit of the same group drops a Merk above
/// that one with its host. The Merk of the node stays in the view and
/// stands for no reader. A hand-over brings nothing for a Merk that
/// stands no more: the node leaves the group with its Merk, and no way
/// to it is looked for through the Merk that left. So for a Merk one,
/// two and three levels below the one that is dropped.
#[test]
fn a_node_stated_alone_in_a_merk_that_stands_no_more_leaves_the_group_with_it() {
    for (level, below) in [CHILD, GRANDCHILD, DEEPEST].into_iter().enumerate() {
        let scenario = || {
            let store = Store::with_a_chain_of_merks();
            let told = put(b"c", &ONE, ValuePut::Value(b"the child, told again"), None);
            let alone = merk(below, std::slice::from_ref(&told), &[], RootPut::Keep);
            store.commit(&[alone], &[]).expect("a node stated alone");
            // The Merk stands for a reader: the way to the node is
            // brought, and the group could be handed over.
            assert_eq!(store.pages.would_hand_over(&store.session), Ok(()));
            let dropped = [SubtreeWrite::DropIfEntered {
                subtree: UNDER,
                host: crate::txn::HostNode {
                    subtree: ROOT,
                    key: b"h",
                },
            }];
            let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
            store.commit(&[above], &dropped).expect("the drop above");
            store.hand_over();
            assert!(!store.in_pages(ROOT, b"h") && !store.entered_in_pages(UNDER));
            // The commits go on into pages.
            store.hand_over_elsewhere(4);
        };
        assert!(
            fails_without_its_rule(Fault::LeftMerkGoneOver, scenario),
            "{} below the Merk that is dropped",
            level + 1
        );
    }
}

/// A commit states a node with nothing over it, in a Merk that the
/// pages have; a later commit drops a Merk above that one with its
/// host; and a commit behind that enters Merks again under the same
/// prefixes and writes their nodes. All three are of one hand-over.
/// The Merk that stood under a prefix and the one that stands there
/// now are two Merks: what was said of the first leaves the group with
/// it, and the pages hold the second. So for a Merk one, two and three
/// levels below the one that is dropped.
#[test]
fn merks_made_again_under_the_prefixes_of_merks_that_stand_no_more_are_handed_over() {
    for (level, below) in [CHILD, GRANDCHILD, DEEPEST].into_iter().enumerate() {
        let level = level + 1;
        let store = Store::with_a_chain_of_merks();
        let told = put(b"c", &ONE, ValuePut::Value(b"the child, told again"), None);
        let alone = merk(below, std::slice::from_ref(&told), &[], RootPut::Keep);
        store.commit(&[alone], &[]).expect("a node stated alone");
        let dropped = [SubtreeWrite::DropIfEntered {
            subtree: UNDER,
            host: crate::txn::HostNode {
                subtree: ROOT,
                key: b"h",
            },
        }];
        let above = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
        store.commit(&[above], &dropped).expect("the drop above");
        store.make_the_chain().expect("the Merks again");
        let handed = store.pages.would_hand_over(&store.session);
        assert_eq!(handed, Ok(()), "{level} below the Merk that is dropped");
        store.hand_over();
        for subtree in [UNDER, CHILD, GRANDCHILD, DEEPEST] {
            assert!(store.in_pages(subtree, b"m") && store.in_pages(subtree, b"c"));
        }
        // The commits go on into pages.
        store.hand_over_elsewhere(4);
    }
}

/// A commit removes the nodes of a Merk that the pages have, and a
/// later commit of the same group clears the Merk. The clear finds a
/// Merk with no node, which keeps its name under another generation.
/// The drop record of the generation before is stated all the same,
/// with no root: the removals of its nodes are entries of a Merk that
/// the group names, and the pages keep no node of it. So with the two
/// commits in one hand-over, and with a hand-over between them.
#[test]
fn a_merk_that_is_cleared_behind_the_removal_of_its_last_nodes_keeps_no_node_in_the_pages() {
    for between in [false, true] {
        let store = Store::new();
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let host = Store::host(&ONE, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Set(Some(b"h")));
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
        let emptied = merk(UNDER, &[], &[b"m", b"c"], RootPut::Set(None));
        store
            .commit(&[emptied], &[])
            .expect("the removal of its nodes");
        if between {
            store.hand_over();
            assert_eq!(generation(&store), (before, false));
        }
        let clear = [SubtreeWrite::Clear { subtree: UNDER }];
        store.commit(&[], &clear).expect("the clear");
        let handed = store.pages.would_hand_over(&store.session);
        assert_eq!(handed, Ok(()), "a hand-over between: {between}");
        store.hand_over();
        let (after, rooted) = generation(&store);
        assert!(after != before && !rooted, "the Merk that the clear left");
        assert!(!store.in_pages(UNDER, b"m") && !store.in_pages(UNDER, b"c"));
        assert!(store.in_pages(ROOT, b"h"));
        // The drop record of the generation before stands, with no
        // root: nothing of that Merk is left for it to host.
        let record = lignin_format::v2::rows::Row::Drop {
            prefix: UNDER.as_bytes(),
            generation: before,
        };
        let record = store.pages.row(&record.key().expect("a key"));
        let record = record.expect("the drop record of the generation before");
        let record = lignin_format::v2::rows::Dropped::read(&record).expect("a drop record");
        assert_eq!(record.merk.root, None);
        // The commits go on into pages, and the Merk is written again.
        let node = put(b"n", &TWO, ValuePut::Value(b"after the clear"), None);
        let again = merk(
            UNDER,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"n")),
        );
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        store
            .commit(&[above, again], &[])
            .expect("a write behind the clear");
        store.hand_over();
        assert!(store.in_pages(UNDER, b"n") && !store.in_pages(UNDER, b"m"));
        assert_eq!(generation(&store), (after, true));
    }
}

impl Store {
    /// The Merk that stands under `subtree` for the newest view: none
    /// where the view has left the name of the Merk that it has under
    /// the prefix, or a name above it.
    fn standing(&self, subtree: Subtree) -> Option<Arc<Standing>> {
        let view = self.session.view();
        let stands = view.subtrees.stands.get(subtree.as_bytes());
        let merk = stands.cloned().flatten()?;
        let left = |name: &Name| view.subtrees.gone.get(&name.bytes()).is_some();
        (!left(&merk.name) && !merk.above.iter().any(left)).then_some(merk)
    }
}

/// The node `h` hosts two Merks. A batch drops the first and removes
/// the node, and says nothing of the second: no record names that one
/// from the commit on.
///
/// - Where the second holds a node, also one that no node links and
///   that the pages have as a flat row, or a flat record of another
///   column alone, it stands on by an entry of
///   its own, as a Merk that no element hosts, and is counted. The
///   commit states the drop record of the first alone, and the new
///   pages have the second entered with what it holds.
/// - Where it holds nothing, its node removed by a commit before, it
///   leaves with the commit: the commit states a drop record of each,
///   the view has nothing under either prefix, and the new pages have
///   neither.
///
/// So where the node is of the group that the commit is in, and where
/// the pages have it.
#[test]
fn a_merk_beside_a_dropped_one_whose_node_the_batch_removes_is_stated_by_the_commit() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Holds {
        ANode,
        ANodeThatNothingLinks,
        ARecordOfAnotherColumn,
        Nothing,
    }
    let kinds = [
        Holds::ANode,
        Holds::ANodeThatNothingLinks,
        Holds::ARecordOfAnotherColumn,
        Holds::Nothing,
    ];
    let beside = Unit::new(Column::Aux, BESIDE);
    for handed_over in [false, true] {
        for holds in kinds {
            let emptied = holds == Holds::Nothing;
            let scenario = || {
                let store = Store::with_two_merks_under_one_node(handed_over);
                let loose = put(b"x", &TWO, ValuePut::Value(b"loose"), None);
                if holds != Holds::ANode {
                    let stays: &[NodePut<'_>] = match holds {
                        Holds::ANodeThatNothingLinks => std::slice::from_ref(&loose),
                        _ => &[],
                    };
                    let none = [merk(BESIDE, stays, &[b"m"], RootPut::Set(None))];
                    let record = [RecordWrite::Put {
                        unit: beside,
                        key: b"a",
                        value: b"beside the tree",
                    }];
                    let records: &[RecordWrite<'_>] = match holds {
                        Holds::ARecordOfAnotherColumn => &record,
                        _ => &[],
                    };
                    let (txn, pages) = store.begin();
                    let batch = Batch {
                        merks: &none,
                        records,
                        ..Batch::default()
                    };
                    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
                    applied.expect("the node of the second removed");
                    txn.commit().expect("a commit");
                    if handed_over {
                        store.hand_over();
                    }
                }
                let first = store.standing(UNDER).expect("the first Merk");
                let second = store.standing(BESIDE).expect("the second Merk");
                let gone = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
                let drop = [SubtreeWrite::Drop { subtree: UNDER }];
                (store.commit(&[gone], &drop)).expect("the drop of the first with the node");
                assert!(store.standing(UNDER).is_none());
                let drops = store
                    .session
                    .group_drops()
                    .expect("the group of the commit");
                let of = |merk: &Standing, subtree: Subtree| {
                    (merk.generation.get(), *subtree.as_bytes(), true, false)
                };
                match emptied {
                    true => {
                        assert!(store.standing(BESIDE).is_none(), "nothing stands there");
                        assert_eq!(drops, [of(&first, UNDER), of(&second, BESIDE)]);
                        assert_eq!(store.session.unnamed_holding(), 0);
                    }
                    false => {
                        let stands = store.standing(BESIDE).expect("the second stands");
                        assert_eq!(stands.generation, second.generation);
                        assert_eq!(stands.host, None, "no element hosts it");
                        assert_eq!(drops, [of(&first, UNDER)]);
                        assert_eq!(store.session.unnamed_holding(), 1);
                    }
                }
                store.hand_over();
                assert!(!store.entered_in_pages(UNDER) && !store.in_pages(ROOT, b"h"));
                assert_eq!(store.entered_in_pages(BESIDE), !emptied);
                assert_eq!(store.in_pages(BESIDE, b"m"), holds == Holds::ANode);
                let row = row_key(Unit::data(BESIDE), second.generation, b"x");
                let row = store.pages.row(&row.expect("a row"));
                assert_eq!(row.is_some(), holds == Holds::ANodeThatNothingLinks);
                let view = store.session.view();
                let pages = view.under().pages().expect("a view over pages");
                let record = Base::record(&**pages, beside, b"a").expect("a read of the pages");
                assert_eq!(record.is_some(), holds == Holds::ARecordOfAnotherColumn);
            };
            assert!(
                fails_without_its_rule(Fault::GoneHostKeepsItsMerk, scenario),
                "handed over before: {handed_over}, the second holds: {holds:?}"
            );
        }
    }
}

/// A transaction enters a Merk under a node, writes nothing into it,
/// and removes the node again with no drop of the Merk. Nothing stands
/// under the prefix from its commit on, the commit states nothing of
/// the Merk, and the new pages have nothing entered there.
#[test]
fn a_merk_that_its_transaction_entered_under_a_node_which_it_removes_stands_for_no_commit() {
    let scenario = || {
        let store = Store::with_a_tree_of_records();
        let (txn, pages) = store.begin();
        let enter = [SubtreeWrite::Enter {
            subtree: CHILD,
            tree_type: &[0],
            host: Some(KEY_OF_THE_CHILD),
        }];
        let mut host = put(b"k", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[CHILD]);
        let made = merk(
            UNDER,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"k")),
        );
        Store::apply(&txn, &pages, &[made], &enter).expect("the child");
        let gone = merk(UNDER, &[], &[b"k"], RootPut::Set(None));
        Store::apply(&txn, &pages, &[gone], &[]).expect("the removal of the host");
        txn.commit().expect("a commit");
        assert!(store.standing(CHILD).is_none(), "nothing stands there");
        let drops = store
            .session
            .group_drops()
            .expect("the group of the commit");
        assert_eq!(drops, []);
        assert_eq!(store.session.unnamed_holding(), 0);
        store.hand_over_elsewhere(3);
        assert!(!store.entered_in_pages(CHILD) && !store.in_pages(UNDER, b"k"));
    };
    assert!(fails_without_its_rule(
        Fault::GoneHostKeepsItsMerk,
        scenario
    ));
}

/// The move of
/// [`a_merk_that_a_move_lets_go_below_the_moved_one_is_named_by_no_page_after_it`],
/// and in the same transaction a tree is made again at the old place:
/// the node `h`, a Merk under it, and the node `q` in that Merk; with
/// `entered` a Merk under that `q` as well. The Merk that the move let
/// go is no Merk of the new tree: the commit states its drop record,
/// the new `q` hosts nothing, or the Merk that was entered under it,
/// which has a generation of its own, and nothing under the old path
/// reads the record that the old Merk held.
#[test]
fn a_tree_made_again_at_the_old_place_in_the_transaction_of_a_move_hosts_no_merk_that_it_let_go() {
    for entered in [false, true] {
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
        let loose = put(b"m", &ONE, ValuePut::Value(b"loose"), None);
        let lowest = merk(INNER, std::slice::from_ref(&loose), &[], RootPut::Set(None));
        (store.commit(&[above, below, lowest], &enter)).expect("a commit");
        store.hand_over();
        let (txn, pages) = store.begin();
        let entry = Base::entry(&*pages, INNER).expect("a read of the pages");
        let let_go = entry.and_then(|entry| entry.merk).expect("the Merk");
        let row = row_key(Unit::data(INNER), let_go.generation, b"m").expect("a row");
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
        Store::apply(&txn, &pages, &[above], &moved).expect("the move");
        // The tree again, in the same transaction.
        let again = [UNDER, INNER].map(|subtree| SubtreeWrite::Enter {
            subtree,
            tree_type: &[0],
            host: Some(hosts[usize::from(subtree == INNER)]),
        });
        let again = &again[..1 + usize::from(entered)];
        let mut top = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
        top.hosted = Hosted::Set(&[MOVED]);
        top.left = link(b"h", &TWO);
        let nodes = [Store::host(&TWO, &[UNDER]), top];
        let above = merk(ROOT, &nodes, &[], RootPut::Keep);
        let mut inner = put(b"q", &ONE, ValuePut::Value(b"a tree"), None);
        let under_q = [INNER];
        inner.hosted = Hosted::Set(&under_q[..usize::from(entered)]);
        let below = merk(
            UNDER,
            std::slice::from_ref(&inner),
            &[],
            RootPut::Set(Some(b"q")),
        );
        Store::apply(&txn, &pages, &[above, below], again).expect("the tree again");
        txn.commit().expect("a commit");
        let drops = store
            .session
            .group_drops()
            .expect("the group of the commit");
        let of_it = (let_go.generation.get(), *INNER.as_bytes(), true, true);
        assert_eq!(drops, [of_it], "entered: {entered}");
        let made = store.standing(INNER);
        assert_eq!(made.is_some(), entered);
        if let Some(made) = &made {
            assert_ne!(made.generation, let_go.generation);
        }
        store.hand_over();
        let (txn, pages) = store.begin();
        let holds = txn.holds_nodes(&*pages, INNER).expect("an answer");
        assert!(!holds, "entered: {entered}");
        let entry = Base::entry(&*pages, INNER).expect("a read of the pages");
        assert_eq!(entry.is_some(), entered);
        if let Some(of_pages) = entry.and_then(|entry| entry.merk) {
            assert_ne!(of_pages.generation, let_go.generation);
            assert!(of_pages.root.is_none() && !of_pages.unlinked);
        }
        for (subtree, hosted) in [(UNDER, usize::from(entered)), (MOVED, 0)] {
            let found = Base::find(&*pages, subtree, b"q").expect("a read of the pages");
            let (identity, record) = found.expect("the node q");
            let at = record.cell.expect("a node of the pages");
            let named = lignin_tree::layer::Below::hosted(&*pages, identity, at);
            assert_eq!(
                named.expect("a read of the pages").len(),
                hosted,
                "{subtree:?}"
            );
        }
        let read = Base::record(&*pages, Unit::data(INNER), b"m");
        assert_eq!(read.expect("a read of the pages"), None);
        let keys = Base::flat_keys(&*pages, Unit::data(INNER), &[], None);
        assert!(keys.expect("a read of the pages").is_empty());
        assert!(store.pages.row(&row).is_some(), "nothing was drained");
    }
}

/// The drop that a commit makes of a Merk which holds nothing, where
/// the node of its host goes, meets a transaction that wrote under the
/// Merk before, as the drop of a batch does.
///
/// A transaction that wrote the key of the host as well is met by the
/// removal of that key: its commit is a conflict with the rule and
/// without it. One that wrote under the Merk and not the key of its
/// host is met by the drop alone: without the rule its commit is no
/// conflict, and what it wrote would lie in a Merk that no record
/// names.
#[test]
fn the_drop_of_a_merk_whose_host_went_meets_what_was_written_under_it() {
    let ends = |with_the_host: bool| {
        let store = Store::with_two_merks_under_one_node(false);
        let none = merk(BESIDE, &[], &[b"m"], RootPut::Set(None));
        (store.commit(&[none], &[])).expect("the node of the second removed");
        // A transaction writes under the second Merk, before the
        // commit that removes the node of its host.
        let (txn, pages) = store.begin();
        let node = put(b"x", &TWO, ValuePut::Value(b"written before"), None);
        let below = merk(
            BESIDE,
            std::slice::from_ref(&node),
            &[],
            RootPut::Set(Some(b"x")),
        );
        let host = Store::host(&TWO, &[UNDER, BESIDE]);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        let merks = [above, below];
        let merks = &merks[usize::from(!with_the_host)..];
        Store::apply(&txn, &pages, merks, &[]).expect("a batch");
        let gone = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
        let drop = [SubtreeWrite::Drop { subtree: UNDER }];
        (store.commit(&[gone], &drop)).expect("the drop of the first with the node");
        let without = crate::writer::fault::planted(Fault::GoneHostKeepsItsMerk);
        assert!(store.standing(BESIDE).is_none() || without);
        txn.commit().map(|_| ())
    };
    assert!(matches!(ends(true), Err(WriterError::Conflict)));
    plant(Some(Fault::GoneHostKeepsItsMerk));
    let without = ends(true);
    plant(None);
    assert!(
        matches!(without, Err(WriterError::Conflict)),
        "the key of the host alone meets it: {without:?}"
    );
    let scenario = || {
        let ended = ends(false);
        assert!(matches!(ended, Err(WriterError::Conflict)), "{ended:?}");
    };
    assert!(fails_without_its_rule(
        Fault::GoneHostKeepsItsMerk,
        scenario
    ));
}

/// What a commit asked for the Merks that a host names no more: the
/// nodes, their cells, and the standings of the view.
fn asked_for_the_unnamed(store: &Store) -> [u64; 3] {
    let counts = store.session.counts();
    [
        &counts.hosts_asked,
        &counts.cells_asked,
        &counts.standings_asked,
    ]
    .map(|count| count.load(Ordering::Relaxed))
}

/// What a commit looks at for the Merks that a host names no more is
/// as much as its transaction removed and wrote, whatever stands. A
/// node that it removes is asked what it hosted, by its cell where the
/// layer has no record of it; where it hosted nothing, no standing of
/// the view is looked at. Four Merks stand under hosts here. The
/// commit that writes the same node with another value and removes
/// none asks the cells that its group states, and no node.
#[test]
fn a_commit_looks_at_no_standing_of_the_view_for_a_removed_node_that_hosted_nothing() {
    let asked = |removes: bool| {
        let store = Store::with_a_chain_of_merks();
        let before = asked_for_the_unnamed(&store);
        let mut top = put(b"m", &TWO, ValuePut::Value(b"another top"), None);
        let removed: &[&[u8]] = match removes {
            true => &[b"c"],
            false => {
                top.left = link(b"c", &ONE);
                &[]
            }
        };
        let write = merk(DEEPEST, std::slice::from_ref(&top), removed, RootPut::Keep);
        store.commit(&[write], &[]).expect("a commit");
        assert_eq!(store.session.unnamed_holding(), 0);
        let now = asked_for_the_unnamed(&store);
        [now[0] - before[0], now[1] - before[1], now[2] - before[2]]
    };
    let [nodes, cells, standings] = asked(false);
    assert_eq!([nodes, standings], [0, 0]);
    // The removed node is one of the pages, and the layer has no
    // record of it: the node is asked, by its cell, and it hosts
    // nothing.
    assert_eq!(asked(true), [1, cells + 1, 0]);
}

/// The element `h` written as a tree of one Merk, which is the first:
/// it has no place for the second ([`one_place_or_two`]).
fn as_a_tree_of_one(hash: &[u8; 32]) -> NodePut<'_> {
    let mut host = put(b"h", hash, ValuePut::Value(b"a tree of one"), None);
    host.hosted = Hosted::Set(&[UNDER]);
    host
}

/// A host whose record in the layer names two Merks is put as an
/// element of one: the record says under which prefix the second was
/// stated, and that one standing is looked at, behind a drop of the
/// Merk and with none.
#[test]
fn a_commit_looks_at_one_standing_for_a_merk_that_the_record_of_its_host_names_no_more() {
    for dropped in [true, false] {
        let told = Store::told(|session| session.with_places(one_place_or_two));
        let store = Store::with_two_merks_under(told, false);
        let before = asked_for_the_unnamed(&store);
        let drop = [SubtreeWrite::Drop { subtree: BESIDE }];
        let host = as_a_tree_of_one(&TWO);
        let above = merk_of_the_host(&host, &[], RootPut::Keep);
        let drops = &drop[..usize::from(dropped)];
        store.commit(&[above], drops).expect("the second leaves");
        let now = asked_for_the_unnamed(&store);
        assert_eq!(
            [now[0] - before[0], now[2] - before[2]],
            [1, 1],
            "dropped {dropped}"
        );
        assert_eq!(store.session.unnamed_holding(), u64::from(!dropped));
        assert!(store.standing(UNDER).is_some());
        match dropped {
            true => assert!(store.standing(BESIDE).is_none()),
            false => assert_eq!(store.host_of(BESIDE), None),
        }
    }
}

/// The read of what a removed node hosted is a read of the store.
/// Where it fails the commit ends with that error: nothing of it is
/// laid or logged, and the view is the one that was.
#[test]
fn a_commit_that_cannot_read_what_a_removed_node_hosted_ends_with_the_error() {
    let store = Store::with_a_chain_of_merks();
    let view = store.session.view();
    let removal = |hash: &[u8; 32]| {
        let top = put(b"m", hash, ValuePut::Value(b"top"), None);
        let gone = merk(DEEPEST, std::slice::from_ref(&top), &[b"c"], RootPut::Keep);
        store.commit(&[gone], &[])
    };
    plant(Some(Fault::CellOfAGoneHostUnread));
    let refused = removal(&TWO);
    plant(None);
    match refused {
        Err(WriterError::Base(why)) => assert_eq!(why, "a cell that is not read"),
        other => panic!("the commit ended with {other:?}"),
    }
    assert!(
        Arc::ptr_eq(&view, &store.session.view()),
        "a view was published"
    );
    let (stood, roots) = store.session.folded_now().expect("a fold");
    assert!(stood.is_empty() && roots.is_empty(), "a group was logged");
    assert!(store.in_pages(DEEPEST, b"c"));
    // The same removal is taken once the read holds.
    removal(&TWO).expect("the removal");
    store.hand_over();
    assert!(!store.in_pages(DEEPEST, b"c") && store.in_pages(DEEPEST, b"m"));
}

/// A node below the root `m` of the Merk under `subtree`, written by a
/// commit of its own.
fn write_below(store: &Store, subtree: Subtree) {
    let below = put(b"n", &TWO, ValuePut::Value(b"beside"), None);
    let mut top = put(b"m", &TWO, ValuePut::Value(b"a node"), None);
    top.right = link(b"n", &TWO);
    let nodes = [top, below];
    let beside = merk(subtree, &nodes, &[], RootPut::Keep);
    store.commit(&[beside], &[]).expect("a commit beside");
}

/// The cell that says what a node hosted is the one of the view that
/// the commit is laid on. A transaction removes the node that hosts
/// two Merks, with no drop of them, and a hand-over ends before it
/// commits: the commit finds the node by its key in the pages of that
/// hand-over, and both Merks stand by their entries. The cell names a
/// Merk by its generation alone, and the transaction did nothing to
/// these two: the standings are gone over for them.
#[test]
fn a_removed_host_is_asked_in_the_pages_of_a_hand_over_that_ended_since_its_batch() {
    let store = Store::with_two_merks_under_one_node(true);
    let (txn, pages) = store.begin();
    let gone = merk(ROOT, &[], &[b"h"], RootPut::Set(None));
    let batch = Batch {
        merks: std::slice::from_ref(&gone),
        subtrees: &[],
        records: &[],
    };
    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
    applied.expect("a batch");
    write_below(&store, UNDER);
    store.hand_over();
    let held = [(UNDER, b"m"), (UNDER, b"n"), (BESIDE, b"m")];
    let found = || held.map(|(subtree, key)| store.in_pages(subtree, key));
    assert_eq!(found(), [true; 3]);
    let before = asked_for_the_unnamed(&store);
    txn.commit().expect("a commit behind a hand-over beside it");
    let now = asked_for_the_unnamed(&store);
    assert_eq!(now[0] - before[0], 1);
    // The two Merks that no element hosts, and the two under the node,
    // stand, and each of the two is looked for among them in the order
    // of their prefixes: the first is found behind the base Merk, the
    // second behind those two and the other that no element hosts.
    assert_eq!(now[2] - before[2], 2 + 4, "{before:?} {now:?}");
    assert_eq!(store.session.unnamed_holding(), 2);
    assert_eq!((store.host_of(UNDER), store.host_of(BESIDE)), (None, None));
    store.hand_over();
    assert!(store.entered_in_pages(UNDER) && store.entered_in_pages(BESIDE));
    assert!(!store.in_pages(ROOT, b"h"));
    assert_eq!(found(), [true; 3]);
}

/// A third Merk is entered under the node between the batch that puts
/// the node, as the host of the two that it had, and the commit of
/// that batch, by a commit that does not write the node; and a
/// hand-over ends before the commit. The record of the transaction
/// names the two, and the commit asks what the node hosts in the pages
/// of that hand-over, by the node as the transaction holds it: the
/// third, which the cell names and the record does not, stands by its
/// entry from this commit on. The list that the batch read names it
/// not.
#[test]
fn a_host_is_asked_in_the_pages_of_a_hand_over_that_ended_since_the_batch_that_put_it() {
    const THIRD: Subtree = Subtree::new([11; 32]);
    let store = Store::with_two_merks_under_one_node(false);
    let (txn, pages) = store.begin();
    let host = Store::host(&TWO, &[UNDER, BESIDE]);
    let above = merk_of_the_host(&host, &[], RootPut::Keep);
    let batch = Batch {
        merks: std::slice::from_ref(&above),
        subtrees: &[],
        records: &[],
    };
    let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
    applied.expect("a batch");
    let third = HostPut {
        position: 2,
        ..HOST
    };
    let enter = [SubtreeWrite::Enter {
        subtree: THIRD,
        tree_type: &[0],
        host: Some(third),
    }];
    let node = put(b"m", &ONE, ValuePut::Value(b"a node"), None);
    let below = merk(
        THIRD,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"m")),
    );
    store.commit(&[below], &enter).expect("a commit beside");
    store.hand_over();
    assert!(store.host_of(THIRD).is_some());
    let before = asked_for_the_unnamed(&store);
    txn.commit().expect("a commit behind a hand-over beside it");
    let now = asked_for_the_unnamed(&store);
    assert_eq!(now[0] - before[0], 1, "{before:?} {now:?}");
    // The two Merks that no element hosts, and the three under the
    // node, stand: the third is looked for among them, and its prefix
    // is the last of the five.
    assert_eq!(now[2] - before[2], 5, "{before:?} {now:?}");
    assert_eq!(store.session.unnamed_holding(), 1);
    assert_eq!(store.host_of(THIRD), None);
    assert!(store.host_of(UNDER).is_some() && store.host_of(BESIDE).is_some());
    store.hand_over();
    assert!(store.entered_in_pages(THIRD));
    let held = [(THIRD, b"m"), (UNDER, b"m"), (BESIDE, b"m"), (ROOT, b"h")];
    let found = held.map(|(subtree, key)| store.in_pages(subtree, key));
    assert_eq!(found, [true; 4]);
    assert_eq!(hosted_in_pages(&store, b"h"), 2);
}

/// A batch moves the second Merk of the node `h` under the node `j`,
/// behind a Merk that it enters there, and puts `h` as the host of the
/// first. The cell of `h` names the second by its generation, and the
/// commit looks for it under the prefixes that the transaction
/// touched: the one that the Merk was moved from, where the view has
/// it, the one that it was moved to and the one that was entered. No
/// other standing is looked at. The Merk stands under its new prefix,
/// hosted by `j`, and none is let go.
#[test]
fn a_merk_moved_from_a_host_that_its_batch_puts_is_looked_for_where_the_transaction_touched() {
    let store = with_two_merks_under_h();
    let (txn, pages) = store.begin();
    let first = HostPut {
        subtree: ROOT,
        key: b"j",
        position: 0,
    };
    let subtrees = [
        move_from_h(&pages, MOVED, 1),
        SubtreeWrite::Enter {
            subtree: BESIDE,
            tree_type: &[0],
            host: Some(first),
        },
    ];
    let mut new = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
    new.hosted = Hosted::Set(&[BESIDE, BROUGHT]);
    new.left = link(b"h", &TWO);
    let nodes = [new, Store::host(&TWO, &[UNDER])];
    let above = merk(ROOT, &nodes, &[], RootPut::Set(Some(b"j")));
    Store::apply(&txn, &pages, &[above], &subtrees).expect("a batch");
    let before = asked_for_the_unnamed(&store);
    txn.commit().expect("a commit");
    let now = asked_for_the_unnamed(&store);
    assert_eq!(
        [now[0] - before[0], now[2] - before[2]],
        [1, 3],
        "{before:?} {now:?}"
    );
    assert_eq!(store.session.unnamed_holding(), 0);
    assert!(store.standing(MOVED).is_none());
    let host = store
        .host_of(BROUGHT)
        .expect("the Merk under its new prefix");
    assert_eq!(&*host.key, b"j");
    store.hand_over();
    assert!(store.in_pages(BROUGHT, b"v") && store.in_pages(UNDER, b"u"));
    assert_eq!(hosted_in_pages(&store, b"h"), 1);
    assert_eq!(hosted_in_pages(&store, b"j"), 2);
}

/// A batch that removes a node and leaves the record that links it
/// unstated is none that pages are made of, with a node made under the
/// key or without: the record over the key links the node that is
/// gone, the maker refuses the group by name, and the hand-over fails.
/// No change set of a Merk is so. A session whose commits go to the
/// log of a store refuses the commit that makes a node under the key,
/// as one that leaves a record which no node links, and takes no
/// commit behind such a hand-over; this one has no log, and takes the
/// next.
#[test]
fn a_removal_that_leaves_the_record_over_its_node_unstated_makes_its_hand_over_fail_by_name() {
    for made_again in [false, true] {
        let store = Store::with_a_hosted_merk();
        let (txn, pages) = store.begin();
        let again = put(b"c", &TWO, ValuePut::Value(b"again"), None);
        let parts = [
            merk(UNDER, &[], &[b"c"], RootPut::Keep),
            merk(UNDER, std::slice::from_ref(&again), &[], RootPut::Keep),
        ];
        for part in &parts[..1 + usize::from(made_again)] {
            let batch = Batch {
                merks: std::slice::from_ref(part),
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::UNTOLD, &*pages);
            applied.expect("a batch that is applied by key");
        }
        txn.commit().expect("a commit");
        let handed = store.pages.hand_over(&store.session);
        let failed = handed.expect_err("no pages are made of the group");
        let WriterError::HandOver(why) = &failed else {
            panic!("made again: {made_again}: {failed}");
        };
        assert!(why.contains("is removed and named"), "{why}");
        assert_eq!(store.session.stopped(), None);
        let host = Store::host(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let before = store.session.view().version();
        store
            .commit(&[above], &[])
            .expect("the next commit is taken");
        assert_eq!(store.session.view().version(), before + 1);
    }
}
