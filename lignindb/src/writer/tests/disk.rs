//! A session over a page store on a file: its commits go to the log of
//! the store, a hand-over makes them pages of it, and a store that is
//! opened with commits which no write-back covers makes them pages
//! before its session is read.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{atomic::Ordering::Relaxed, Arc},
};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{
            scan, write_file_start, Change, GroupWriter, LogHosting, LogNamespace, LogRecord,
            LogStart, LogUnhosted, LogValue, MerkEntry,
        },
        rows::{Column as RowColumn, Columns, Dropped, NamespaceEntry, Row},
        spine::{ValueKind, KIND_LEN},
        NodePlace, PageKind, SpinePage,
    },
};
use lignin_io::{
    sim::{CrashPoint, Fault, FaultRule, OpKind, OpSet, SimConfig},
    SimVfs, StdVfs, Vfs,
};
use lignin_store::v2::Pages as _;
use lignin_tree::{
    layer::{Counter, Entry, Generation, Handle, Identity, Record, Stated},
    maker::check::Walk,
};

use super::{link, put};
use crate::{
    txn::{
        Batch, Column, HostName, HostPut, Hosted, MerkWrite, NodePut, RecordWrite, RootPut,
        Subtree, SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault as Planted, Said},
        over::Epoch,
        replay::{replay, Beside},
        session::HAND_OVERS_KEPT,
        Base, Committed, DiskPages, Made, Namespaces, PagesHosted, Recovered, Session, Staged, Txn,
        Unlogged, WriterError,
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
const HOST: HostPut<'static> = HostPut {
    subtree: ROOT,
    key: b"h",
    position: 0,
};
const ONE: [u8; 32] = [1; 32];
const TWO: [u8; 32] = [2; 32];
/// Where a move brings the Merk of `UNDER`.
const MOVED: Subtree = Subtree::new([6; 32]);
/// A subtree that stands under no element, or under one that is no
/// tree.
const ALONE: Subtree = Subtree::new([7; 32]);
/// A subtree that the node `f` of the base Merk hosts, under a tree
/// that keeps flat records.
const FLATS: Subtree = Subtree::new([8; 32]);
/// The tree type of a tree that keeps flat records, as the sessions of
/// the tests are told it.
const FLAT: &[u8] = &[7];
/// A subtree that the node `g` of the base Merk hosts: a node that
/// hangs under the root of that Merk.
const LOWER: Subtree = Subtree::new([9; 32]);

fn lower_host() -> HostName {
    HostName {
        subtree: ROOT,
        key: b"g"[..].into(),
        position: 0,
    }
}

fn flat_host() -> HostName {
    HostName {
        subtree: ROOT,
        key: b"f"[..].into(),
        position: 0,
    }
}

fn keeps_flat(tree_type: &[u8]) -> bool {
    tree_type == FLAT
}

/// How many Merks the element with the bytes `value` hosts: none for
/// the one that is written as no tree, two for one that is written as
/// a tree of two, and one for every other.
fn places(value: &[u8]) -> usize {
    match value {
        b"no tree" => 0,
        _ if value.starts_with(b"a tree of two") => 2,
        _ => 1,
    }
}

/// The subtrees that the node `t` of the base Merk hosts, an element
/// of two Merks: one at its first place and one at its second.
const FIRST: Subtree = Subtree::new([13; 32]);
const SECOND: Subtree = Subtree::new([14; 32]);

fn host_of_two(position: u8) -> HostName {
    HostName {
        subtree: ROOT,
        key: b"t"[..].into(),
        position,
    }
}

fn host() -> HostName {
    HostName {
        subtree: ROOT,
        key: b"h"[..].into(),
        position: 0,
    }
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

/// How the last step of a history finds the store: with the session
/// that made the history, or closed and opened again before it. A
/// session that an open made has what the pages and the log hold, and
/// nothing that the session before it kept of the steps that it took.
/// What a history leaves must not depend on which of the two takes
/// its last step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Kept,
    Opened,
}

impl Last {
    /// Runs `history` both ways.
    fn both(history: impl Fn(Last)) {
        for last in [Last::Kept, Last::Opened] {
            println!("the last step finds the session: {last:?}");
            history(last);
        }
    }
}

/// One step of a history: what it does with the store.
type Step<'a> = &'a dyn Fn(&OnDisk);

/// A session over a page store in a directory, whose commits go to the
/// store's log.
struct OnDisk {
    pages: Arc<DiskPages<Plain>>,
    session: Session,
    /// What the open made of the commits that no write-back covered.
    recovered: Recovered,
    /// The identity counter of the store's last commit, as the store
    /// that was made or opened gave it.
    counter: Counter,
}

impl OnDisk {
    fn logging(pages: &Arc<DiskPages<Plain>>, session: Session) -> Session {
        let log = Arc::clone(pages);
        let log = move |group: &[u8]| log.append(group).map_err(|error| error.to_string());
        let session = session.with_flat_kinds(keeps_flat).with_places(places);
        session.with_base(ROOT).logging_to(Arc::new(log))
    }

    /// A store that is made in `dir`, with the base Merk entered.
    fn made(dir: &Path) -> Self {
        Self::made_on(Arc::new(StdVfs), dir)
    }

    /// [`Self::made`], through the file layer `vfs`.
    fn made_on(vfs: Arc<dyn Vfs>, dir: &Path) -> Self {
        let (pages, begun) = DiskPages::make(vfs, dir, Plain).expect("a store is made");
        assert!(begun.outstanding.is_empty() && begun.version == 0);
        let pages = Arc::new(pages);
        let session = Session::after(begun.covers).over_empty_pages(pages.epoch());
        let store = Self {
            session: Self::logging(&pages, session),
            pages,
            recovered: Recovered::default(),
            counter: begun.counter,
        };
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: ROOT,
            tree_type: &[0],
            host: None,
        }];
        store.commit(&[], &enter).expect("the base Merk is entered");
        store
    }

    /// The store in `dir`, opened again: the commits that no write-back
    /// covers are made into pages before the session is read.
    fn again(dir: &Path) -> Self {
        Self::opened_on(Arc::new(StdVfs), dir, || ()).expect("the store is opened again")
    }

    /// The store in `dir` as the last step of a history finds it
    /// ([`Last`]).
    fn for_the_last_step(self, dir: &Path, last: Last) -> Self {
        match last {
            Last::Kept => self,
            Last::Opened => {
                drop(self);
                Self::again(dir)
            }
        }
    }

    /// [`Self::again`], through the file layer `vfs`, with `before` run
    /// between the store's own open and the recovery of the commits
    /// that it read from its log.
    fn opened_on(
        vfs: Arc<dyn Vfs>,
        dir: &Path,
        before: impl FnOnce(),
    ) -> Result<Self, WriterError> {
        let (pages, begun) = DiskPages::open(vfs, dir, Plain).expect("a store is opened");
        let pages = Arc::new(pages);
        let session = Session::after(begun.covers).beginning_at(begun.covered);
        let session = session.over_pages(pages.epoch());
        let session = session.with_namespaces(Namespaces::these(std::iter::empty()));
        let session = Self::logging(&pages, session);
        before();
        let recovered = pages.recover(&session, &begun)?;
        assert_eq!(session.view().version(), begun.version);
        assert_eq!(session.outstanding_bytes(), 0);
        Ok(Self {
            pages,
            session,
            recovered,
            counter: begun.counter,
        })
    }

    fn begin(&self) -> (Txn<'_>, Arc<dyn Epoch>) {
        let txn = self.session.begin();
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        (txn, Arc::clone(pages))
    }

    /// One batch, committed by a transaction of its own that is told
    /// the host of `UNDER`.
    fn commit(
        &self,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
    ) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        let batch = Batch {
            merks,
            subtrees,
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)?;
        txn.commit().map(|_| ())
    }

    fn hand_over(&self) {
        let handed = self.pages.hand_over(&self.session);
        assert!(handed.expect("a hand-over"), "there were commits to make");
        assert_eq!(self.pages.uncut(), None);
    }

    /// The node under `key` as the pages under the newest view have it.
    fn in_pages(&self, subtree: Subtree, key: &[u8]) -> Option<(Identity, Record)> {
        let view = self.session.view();
        let pages = view.under().pages().expect("a view over pages");
        Base::told(&**pages, UNDER, &host());
        Base::find(&**pages, subtree, key).expect("a read of the pages")
    }

    /// The handle of the node under `key` that the pages have: what a
    /// write names that keeps the node's value.
    fn read(&self, subtree: Subtree, key: &[u8]) -> Handle {
        let (identity, record) = self.in_pages(subtree, key).expect("a node of the pages");
        Handle {
            identity,
            place: record.cell,
        }
    }

    /// The base Merk with the node `h`, and under that node the Merk of
    /// `UNDER` with the root `m` and its left child `c`: one commit.
    fn with_a_hosted_merk(&self) {
        self.with_a_hosted_merk_of(&[0]);
    }

    /// [`Self::with_a_hosted_merk`], the Merk of `UNDER` entered as a
    /// tree of the type `tree_type`.
    fn with_a_hosted_merk_of(&self, tree_type: &[u8]) {
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type,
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
        self.commit(&[above, below], &enter).expect("a commit");
    }

    /// The base Merk with the node `h`, and under that node the Merk of
    /// `UNDER` with the nodes of `many`, as a balanced tree: one
    /// commit. The place of the root among the keys is answered.
    fn with_a_hosted_merk_of_many(&self, many: &Many) -> usize {
        type Side = Option<(usize, (u8, u8))>;
        fn balanced<'a>(
            many: &'a Many,
            (from, to): (usize, usize),
            nodes: &mut Vec<NodePut<'a>>,
        ) -> Side {
            if from >= to {
                return None;
            }
            let at = from + (to - from) / 2;
            let left = balanced(many, (from, at), nodes);
            let right = balanced(many, (at + 1, to), nodes);
            let linked = |side: Side| {
                let (child, heights) = side?;
                link(&many.keys[child], &many.hashes[child]).map(|mut link| {
                    link.heights = heights;
                    link
                })
            };
            let height = |side: Side| side.map_or(0, |(_, (left, right))| 1 + left.max(right));
            let value = ValuePut::Value(&many.values[at]);
            let mut node = put(&many.keys[at], &ONE, value, None);
            node.left = linked(left);
            node.right = linked(right);
            nodes.push(node);
            Some((at, (height(left), height(right))))
        }
        let enter = [SubtreeWrite::Enter {
            subtree: UNDER,
            tree_type: &[0],
            host: Some(HOST),
        }];
        let mut host = put(b"h", &ONE, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(&[UNDER]);
        let above = merk(
            ROOT,
            std::slice::from_ref(&host),
            &[],
            RootPut::Set(Some(b"h")),
        );
        let mut nodes = Vec::new();
        let top = balanced(many, (0, many.keys.len()), &mut nodes);
        let (top, _) = top.expect("a key");
        let below = merk(UNDER, &nodes, &[], RootPut::Set(Some(&many.keys[top])));
        self.commit(&[above, below], &enter).expect("a commit");
        top
    }

    /// A store in `dir` with the Merk of `many` in pages, and behind
    /// them one commit that writes `written`, its group stating `said`
    /// otherwise where one is given: the commit is taken, and its group
    /// is in the log.
    ///
    /// The pages under the session are of a hand-over that gave no
    /// node of the Merk a place: it made a commit of the base Merk
    /// alone. So the place that the log states of the root of the Merk
    /// or of a child of that root is all that an open has of it. The
    /// root lies in the page of the node that hosts its Merk, and so
    /// does its right child; its left child lies in another page, with
    /// another node of the Merk in the slot behind it. The commit finds
    /// the store as `how` says.
    fn of_many_pages(
        dir: &Path,
        many: &Many,
        (written, how): (Written, Last),
        said: Option<Said>,
    ) -> Self {
        let store = Self::made(dir);
        let top = store.with_a_hosted_merk_of_many(many);
        store.hand_over();
        let host = Self::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        store.commit(&[above], &[]).expect("a commit");
        store.hand_over();
        assert!(store.pages.len() >= 16, "{} pages", store.pages.len());
        let (root, record) = store.in_pages(UNDER, &many.keys[top]).expect("the root");
        let cell = record.cell.expect("the place of the root");
        let sides = [&record.left, &record.right].map(|link| {
            let link = link.as_ref().expect("a child");
            let child = link.child.expect("the child by its identity");
            (child, link.hint.expect("the place of the child"))
        });
        {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            for node in [root, sides[0].0, sides[1].0] {
                let moved = lignin_tree::layer::Below::moved(&**pages, node);
                assert_eq!(moved, None, "the node {node}");
            }
        }
        let (_, host) = store.in_pages(ROOT, b"h").expect("the host");
        assert_eq!(host.cell.map(NodePlace::page), Some(cell.page()));
        assert_eq!(sides[1].1.page(), cell.page());
        assert_ne!(sides[0].1.page(), cell.page());
        let slot = |slot: usize| {
            let slot = lignin_format::v2::Slot::new(slot).expect("a slot");
            NodePlace::new(sides[0].1.page(), slot)
        };
        let behind = slot(sides[0].1.slot().index() + 1);
        let last = slot(lignin_format::v2::Slot::MAX.index());
        let lies_at = |place: NodePlace| {
            let at = |key: &Vec<u8>| {
                let (node, record) = store.in_pages(UNDER, key)?;
                (record.cell == Some(place)).then_some(node)
            };
            many.keys.iter().find_map(at)
        };
        assert!(lies_at(behind).is_some_and(|other| other != sides[0].0));
        assert_eq!(lies_at(last), None);
        // The slot behind the root's own holds another node, and the
        // last slot of the root's page none.
        let of_the_root = |slot: usize| {
            let slot = lignin_format::v2::Slot::new(slot).expect("a slot");
            NodePlace::new(cell.page(), slot)
        };
        let behind_the_root = of_the_root(cell.slot().index() + 1);
        let other = lies_at(behind_the_root);
        assert!(
            other.is_some_and(|other| other != root) || host.cell == Some(behind_the_root),
            "the slot behind the root's own holds no other node"
        );
        let last = of_the_root(lignin_format::v2::Slot::MAX.index());
        assert!(lies_at(last).is_none() && host.cell != Some(last));
        let (subtree, node) = match written {
            Written::RootWithAValue => {
                let value = ValuePut::Value(b"the root, written");
                let mut again = put(&many.keys[top], &TWO, value, None);
                again.left = many.link(&record.left);
                again.right = many.link(&record.right);
                (UNDER, again)
            }
            Written::ChildByItsHash => {
                let child = record.right.as_ref().expect("a child");
                let (at, key) = many.key_of(child.key.as_slice());
                let (_, was) = store.in_pages(UNDER, key).expect("the right child");
                let mut alone = put(key, &TWO, ValuePut::Keep, Some(store.read(UNDER, key)));
                alone.left = many.link(&was.left);
                alone.right = many.link(&was.right);
                assert!(at > top && alone.left.is_some() && alone.right.is_some());
                (UNDER, alone)
            }
            Written::Host => {
                let value = ValuePut::Value(b"a tree, written");
                let mut host = put(b"h", &ONE, value, None);
                host.hosted = Hosted::Set(&[UNDER]);
                (ROOT, host)
            }
        };
        let part = merk(subtree, std::slice::from_ref(&node), &[], RootPut::Keep);
        let store = store.for_the_last_step(dir, how);
        plant(said.map(Planted::SaidOtherwiseToTheLog));
        let committed = store.commit(&[part], &[]);
        plant(None);
        committed.expect("the commit is taken");
        store
    }

    /// The node `h` stated again with the hash `hash`, hosting `UNDER`.
    fn host_again<'a>(hash: &'a [u8; 32], hosted: &'a [Subtree]) -> NodePut<'a> {
        let mut host = put(b"h", hash, ValuePut::Value(b"a tree"), None);
        host.hosted = Hosted::Set(hosted);
        host
    }
}

#[test]
fn commits_that_no_write_back_covers_are_made_into_pages_by_the_open() {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        assert!(
            store.in_pages(ROOT, b"h").is_none(),
            "no hand-over was made"
        );
        assert!(store.session.outstanding_bytes() > 0);
    }
    let store = OnDisk::again(dir.path());
    // The commit that entered the base Merk and the one that wrote.
    assert_eq!(
        store.recovered,
        Recovered {
            commits: 2,
            read: 0
        }
    );
    for (subtree, key) in [(ROOT, &b"h"[..]), (UNDER, b"m"), (UNDER, b"c")] {
        assert!(store.in_pages(subtree, key).is_some(), "{key:?}");
    }
    drop(store);
    // Nothing is left for a second open to make.
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered, Recovered::default());
    assert!(store.in_pages(UNDER, b"c").is_some());
}

#[test]
fn a_change_that_the_log_states_is_laid_over_the_record_of_its_page() {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        // The root of the Merk gets another hash for its value and for
        // its child, the child another value, and the host is stated
        // again: changes of nodes whose records are in the pages.
        let host = OnDisk::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let mut top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
        top.left = link(b"c", &TWO);
        let child = put(b"c", &TWO, ValuePut::Value(b"another"), None);
        let below = [top, child];
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        store.commit(&[above, below], &[]).expect("a commit");
        let (_, top) = store.in_pages(UNDER, b"m").expect("the root");
        assert_eq!(top.value_hash, ONE, "the pages are those of the hand-over");
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 1);
    let (_, top) = store.in_pages(UNDER, b"m").expect("the root");
    assert_eq!(top.value_hash, TWO);
    assert_eq!(top.left.as_ref().map(|link| link.side.hash), Some(TWO));
    let (_, child) = store.in_pages(UNDER, b"c").expect("the child");
    assert_eq!((child.value_hash, child.value_len), (TWO, 7));
    let (_, host) = store.in_pages(ROOT, b"h").expect("the host");
    assert_eq!(host.value_hash, TWO);
}

#[test]
fn a_node_that_the_log_removes_goes_from_the_pages_by_its_place() {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        // The child goes, and a node is made and removed again in the
        // commits behind it.
        let host = OnDisk::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
        let below = merk(UNDER, std::slice::from_ref(&top), &[b"c"], RootPut::Keep);
        store.commit(&[above, below], &[]).expect("a commit");
        let host = OnDisk::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let mut top = put(b"m", &ONE, ValuePut::Keep, Some(store.read(UNDER, b"m")));
        top.left = link(b"d", &ONE);
        let made = put(b"d", &ONE, ValuePut::Value(b"made"), None);
        let below = [top, made];
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        store.commit(&[above, below], &[]).expect("a commit");
        let host = OnDisk::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
        let below = merk(UNDER, std::slice::from_ref(&top), &[b"d"], RootPut::Keep);
        store.commit(&[above, below], &[]).expect("a commit");
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 3);
    assert!(store.in_pages(UNDER, b"c").is_none());
    assert!(store.in_pages(UNDER, b"d").is_none());
    let (_, top) = store.in_pages(UNDER, b"m").expect("the root");
    assert_eq!((top.value_hash, top.left), (TWO, None));
}

#[test]
fn a_store_that_is_opened_again_takes_commits_and_gives_no_identity_twice() {
    let dir = tempfile::tempdir().expect("a directory");
    let before = {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.session.view().version()
    };
    let store = OnDisk::again(dir.path());
    let held: Vec<Identity> = [(ROOT, &b"h"[..]), (UNDER, b"m"), (UNDER, b"c")]
        .map(|(subtree, key)| store.in_pages(subtree, key).expect("a node").0)
        .to_vec();
    // A commit behind the open, which makes a node and hangs it under
    // the root of the Merk.
    let host = OnDisk::host_again(&TWO, &[UNDER]);
    let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
    let mut top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
    top.left = link(b"c", &ONE);
    top.right = link(b"x", &ONE);
    let made = put(b"x", &ONE, ValuePut::Value(b"behind the open"), None);
    let below = [top, made];
    let below = merk(UNDER, &below, &[], RootPut::Keep);
    store.commit(&[above, below], &[]).expect("a commit");
    assert_eq!(store.session.view().version(), before + 1);
    store.hand_over();
    let (made, _) = store.in_pages(UNDER, b"x").expect("the node");
    assert!(held.iter().all(|held| *held < made), "{held:?} {made:?}");
    drop(store);
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered, Recovered::default());
    assert!(store.in_pages(UNDER, b"x").is_some());
    assert_ne!(Counter::NONE, store.session.view().covered);
}

/// The group of one commit behind the commit `covered`, with the
/// entries that `state` writes of nodes of one Merk.
/// A commit that a session takes over pages in memory, and takes not
/// while its commits go to a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotTaken {
    /// The Merk of `UNDER` is cleared and a node of it written.
    Clear,
    /// The Merk of `UNDER` is moved to `MOVED`, under a node `j`.
    Move,
    /// The root of the Merk of `UNDER` is stated, and the node of its
    /// host is removed with the Merk left where it is.
    HostGone,
    /// The root of the Merk of `UNDER` is stated and its host is not
    /// written, with the rule taken out by which the commit brings the
    /// host as its page has it: the group names the Merk in no record.
    RootAlone,
    /// The Merk under the tree that keeps flat records gets another
    /// root, which does not link the root before, and that node is not
    /// removed.
    Unlinked,
    /// A subtree is entered under a node that is no tree.
    UnderNoTree,
    /// A subtree is entered under no element, and a node of it is
    /// written.
    Alone,
}

impl OnDisk {
    /// The node `f` of the base Merk, a tree that keeps flat records,
    /// with the Merk of `FLATS` under it and the node `x` as its root:
    /// one commit, which is taken. A node that is made as the root of
    /// its Merk leaves no record that nothing links.
    fn with_a_flat_tree(&self) {
        let enter = [SubtreeWrite::Enter {
            subtree: FLATS,
            tree_type: FLAT,
            host: Some(HostPut {
                subtree: ROOT,
                key: b"f",
                position: 0,
            }),
        }];
        let mut top = Self::host_again(&ONE, &[UNDER]);
        top.left = link(b"f", &ONE);
        let mut flat = put(b"f", &ONE, ValuePut::Value(b"a tree"), None);
        flat.hosted = Hosted::Set(&[FLATS]);
        let above = [top, flat];
        let above = merk(ROOT, &above, &[], RootPut::Keep);
        let first = put(b"x", &ONE, ValuePut::Value(b"first"), None);
        let below = std::slice::from_ref(&first);
        let below = merk(FLATS, below, &[], RootPut::Set(Some(b"x")));
        self.commit(&[above, below], &enter).expect("a commit");
        let counted = self.session.counts().unlogged.each_ref();
        assert_eq!(counted.map(|count| count.load(Relaxed)), [0; 6]);
    }

    /// The root `m` of the Merk of `UNDER` goes and its child `c` is
    /// the root, with nothing written of the host.
    fn root_alone(&self, txn: &Txn<'_>, pages: &Arc<dyn Epoch>) -> Result<(), WriterError> {
        txn.tell_host(UNDER, || Some(host()));
        let child = put(b"c", &TWO, ValuePut::Keep, Some(self.read(UNDER, b"c")));
        let below = std::slice::from_ref(&child);
        let below = merk(UNDER, below, &[b"m"], RootPut::Set(Some(b"c")));
        let batch = Batch {
            merks: &[below],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.map(|_| ())
    }

    /// Applies the batch of `which` through `txn`, over a store that
    /// holds the hosted Merk in its pages.
    fn apply_what_is_not_taken(
        &self,
        txn: &Txn<'_>,
        pages: &Arc<dyn Epoch>,
        which: NotTaken,
    ) -> Result<(), WriterError> {
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(FLATS, || Some(flat_host()));
        let apply = |merks: &[MerkWrite<'_>], subtrees: &[SubtreeWrite<'_>]| {
            let batch = Batch {
                merks,
                subtrees,
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
            applied.map(|_| ())
        };
        match which {
            NotTaken::Clear => {
                let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
                let below = std::slice::from_ref(&node);
                let below = merk(UNDER, below, &[], RootPut::Set(Some(b"n")));
                apply(&[below], &[SubtreeWrite::Clear { subtree: UNDER }])
            }
            NotTaken::Move => {
                let moved = [SubtreeWrite::Move {
                    from: UNDER,
                    to: MOVED,
                    host: HostPut {
                        subtree: ROOT,
                        key: b"j",
                        position: 0,
                    },
                    read: Some(self.read(ROOT, b"h").carried()),
                    below: &[],
                }];
                let mut to = put(b"j", &ONE, ValuePut::Value(b"a tree"), None);
                to.hosted = Hosted::Set(&[MOVED]);
                to.left = link(b"f", &ONE);
                let above = std::slice::from_ref(&to);
                let above = merk(ROOT, above, &[b"h"], RootPut::Set(Some(b"j")));
                apply(&[above], &moved)
            }
            NotTaken::HostGone => {
                let above = merk(ROOT, &[], &[b"h"], RootPut::Set(Some(b"f")));
                let child = put(b"c", &TWO, ValuePut::Keep, Some(self.read(UNDER, b"c")));
                let below = std::slice::from_ref(&child);
                let below = merk(UNDER, below, &[b"m"], RootPut::Set(Some(b"c")));
                apply(&[above, below], &[])
            }
            NotTaken::RootAlone => self.root_alone(txn, pages),
            NotTaken::Unlinked => {
                // The change set of the Merk above states the path to
                // the host, as one does whose hashes changed.
                let mut top = Self::host_again(&TWO, &[UNDER]);
                top.left = link(b"f", &TWO);
                let mut flat = put(b"f", &TWO, ValuePut::Value(b"a tree"), None);
                flat.hosted = Hosted::Set(&[FLATS]);
                let above = [top, flat];
                let above = merk(ROOT, &above, &[], RootPut::Keep);
                let second = put(b"b", &TWO, ValuePut::Value(b"second"), None);
                let below = std::slice::from_ref(&second);
                let below = merk(FLATS, below, &[], RootPut::Set(Some(b"b")));
                apply(&[above, below], &[])
            }
            NotTaken::UnderNoTree => {
                let enter = [SubtreeWrite::Enter {
                    subtree: ALONE,
                    tree_type: &[0],
                    host: Some(HostPut {
                        subtree: ROOT,
                        key: b"n",
                        position: 0,
                    }),
                }];
                let mut under = put(b"n", &ONE, ValuePut::Value(b"no tree"), None);
                under.hosted = Hosted::Set(&[ALONE]);
                under.left = link(b"h", &ONE);
                let above = std::slice::from_ref(&under);
                let above = merk(ROOT, above, &[], RootPut::Set(Some(b"n")));
                apply(&[above], &enter)
            }
            NotTaken::Alone => {
                let enter = [SubtreeWrite::Enter {
                    subtree: ALONE,
                    tree_type: &[0],
                    host: None,
                }];
                let node = put(b"x", &ONE, ValuePut::Value(b"alone"), None);
                let below = std::slice::from_ref(&node);
                let below = merk(ALONE, below, &[], RootPut::Set(Some(b"x")));
                apply(&[below], &enter)
            }
        }
    }
}

/// A session whose commits go to a log refuses a commit whose group
/// does not say all of it in the form that the pages of a store keep,
/// by the name of the reason and counted under it. Nothing of the
/// commit is appended, kept or published; the transaction is empty and
/// takes the next writes, and the store that is opened afterwards
/// holds the commits that were taken and no other.
#[test]
fn a_commit_that_a_log_does_not_take_is_refused_with_nothing_appended_and_the_store_is_used_on() {
    Last::both(a_commit_that_a_log_does_not_take_is_refused);
}

fn a_commit_that_a_log_does_not_take_is_refused(last: Last) {
    let cases = [
        (NotTaken::Clear, Unlogged::Rows),
        (NotTaken::Move, Unlogged::Rows),
        (NotTaken::HostGone, Unlogged::Unhosted),
        (NotTaken::RootAlone, Unlogged::Host),
        (NotTaken::Unlinked, Unlogged::Unlinked),
        (NotTaken::UnderNoTree, Unlogged::UnderNoTree),
        (NotTaken::Alone, Unlogged::Unhosted),
    ];
    for (which, why) in cases {
        // A commit that takes the host of a Merk away with no drop is
        // refused both ways, and named by what the transaction has of
        // the Merk. The session that entered the Merk has it in its
        // views, and the Merk stands on as one that no element hosts.
        // Behind an open the transaction has it as the pages host it,
        // and no whole record of the group names it.
        let why = match (which, last) {
            (NotTaken::HostGone, Last::Opened) => Unlogged::Host,
            _ => why,
        };
        let dir = tempfile::tempdir().expect("a directory");
        {
            let store = OnDisk::made(dir.path());
            store.with_a_hosted_merk();
            store.with_a_flat_tree();
            store.hand_over();
            let store = store.for_the_last_step(dir.path(), last);
            let session = &store.session;
            let before = (session.view().version(), session.outstanding_bytes());
            let (txn, pages) = store.begin();
            let applied = store.apply_what_is_not_taken(&txn, &pages, which);
            // A move asks what is entered below the subtree. The views
            // of the session that entered it say so; the pages of a
            // store on a file list nothing below a subtree, so behind
            // an open the move is refused where its batch is applied,
            // by the pages, and no commit counts it.
            let at_the_batch = (which, last) == (NotTaken::Move, Last::Opened);
            let expected = match at_the_batch {
                true => {
                    let refused = applied.expect_err("the move is refused");
                    let refused = refused.to_string();
                    assert!(
                        refused.contains("a move is not taken over them"),
                        "{refused}"
                    );
                    [0; 6]
                }
                false => {
                    applied
                        .unwrap_or_else(|error| panic!("{which:?}: the batch is applied: {error}"));
                    if which == NotTaken::RootAlone {
                        plant(Some(Planted::NoTie));
                    }
                    let refused = txn.commit();
                    plant(None);
                    let refused = refused.expect_err("the commit is refused");
                    assert_eq!(refused, WriterError::Unlogged(why), "{which:?}");
                    Unlogged::ALL.map(|known| u64::from(known == why))
                }
            };
            let after = (session.view().version(), session.outstanding_bytes());
            assert_eq!(after, before, "{which:?}: nothing is kept or published");
            let counted = session.counts().unlogged.each_ref();
            let counted = counted.map(|count| count.load(Relaxed));
            assert_eq!(counted, expected, "{which:?}");
            // The transaction is as one that wrote nothing.
            txn.rollback().expect("a rollback");
            let mut host = OnDisk::host_again(&TWO, &[UNDER]);
            host.left = link(b"f", &ONE);
            let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
            let batch = Batch {
                merks: &[above],
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.expect("a batch behind the refusal");
            txn.commit().expect("a commit behind the refusal");
        }
        // The log holds the one commit that was taken.
        let store = OnDisk::again(dir.path());
        assert_eq!(store.recovered.commits, 1, "{which:?}");
        let (_, host) = store.in_pages(ROOT, b"h").expect("the host");
        assert_eq!(host.value_hash, TWO, "{which:?}");
        for key in [&b"m"[..], b"c"] {
            assert!(store.in_pages(UNDER, key).is_some(), "{which:?}: {key:?}");
        }
        for key in [&b"j"[..], b"n"] {
            assert!(store.in_pages(ROOT, key).is_none(), "{which:?}: {key:?}");
        }
    }
}

/// Should a group that a log does not take stand in one all the same,
/// the open that meets it refuses it by name and makes no page of it:
/// here the rule of the commit is taken out, so that the group is
/// appended. The store is as it was, and the next open says the same.
#[test]
fn a_group_that_a_log_does_not_take_is_refused_by_the_open_that_meets_it() {
    let cases = [
        (NotTaken::Clear, "it clears a subtree"),
        (NotTaken::Move, "states no row of that move"),
        (NotTaken::HostGone, "of a Merk that no element hosts"),
        (NotTaken::UnderNoTree, "under an element that is no tree"),
        (NotTaken::Alone, "of a Merk that no element hosts"),
    ];
    let mut wrong = Vec::new();
    for (which, named) in cases {
        let dir = tempfile::tempdir().expect("a directory");
        {
            let store = OnDisk::made(dir.path());
            store.with_a_hosted_merk();
            store.with_a_flat_tree();
            store.hand_over();
            let (txn, pages) = store.begin();
            let applied = store.apply_what_is_not_taken(&txn, &pages, which);
            applied.unwrap_or_else(|error| panic!("{which:?}: the batch is applied: {error}"));
            plant(Some(Planted::UnloggedToTheLog));
            let committed = txn.commit();
            plant(None);
            committed.unwrap_or_else(|error| panic!("{which:?}: with the rule out: {error}"));
        }
        for open in 0..2 {
            let refused = match OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ()) {
                Ok(_) => {
                    wrong.push(format!("{which:?}: the open {open} took the group"));
                    break;
                }
                Err(refused) => refused,
            };
            let WriterError::Recover(why) = &refused else {
                panic!("{which:?}: the open {open} fails otherwise: {refused}");
            };
            if !why.contains(named) {
                wrong.push(format!("{which:?}, the open {open}: {why}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A commit that states the root of a hosted Merk and writes nothing
/// of its host is taken: over pages that are made of the commits, the
/// commit brings the host as its page has it, and the group states it
/// whole with the root. The store that is opened with that group in
/// its log has the Merk with its new root.
#[test]
fn a_root_that_is_stated_with_nothing_written_of_its_host_is_taken_and_the_open_has_it() {
    Last::both(a_root_alone_brings_its_host);
}

fn a_root_alone_brings_its_host(last: Last) {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let store = store.for_the_last_step(dir.path(), last);
        let (txn, pages) = store.begin();
        store.root_alone(&txn, &pages).expect("a batch");
        txn.commit().expect("a commit");
        let named = store.session.group_named().expect("a group");
        assert_eq!(named.hosted.len(), 1, "the host names the Merk: {named:?}");
        assert!(named.hosted[0].1, "with its root: {named:?}");
        let counted = store.session.counts().unlogged.each_ref();
        assert_eq!(counted.map(|count| count.load(Relaxed)), [0; 6]);
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 1);
    assert!(store.in_pages(UNDER, b"m").is_none());
    let (child, _) = store.in_pages(UNDER, b"c").expect("the child");
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let hosted = Base::hosted(&**pages, UNDER, &host(), None).expect("a read");
    let PagesHosted::Merk {
        root_key,
        merk: Some(said),
        ..
    } = hosted
    else {
        panic!("the Merk under the host: {hosted:?}");
    };
    assert_eq!(root_key.as_deref(), Some(&b"c"[..]));
    assert_eq!(said.root.map(|root| root.identity), Some(child));
}

/// A transaction that writes the host of a Merk with what it hosts
/// kept, and states another root of that Merk with a later batch,
/// holds an entry of the host that names no Merk: its record keeps
/// what its cell hosts. The group states that record whole all the
/// same, with the root, where the pages are made of the commits. With
/// the rule taken out the host is stated by its change alone, no
/// record names the Merk, and the commit is refused: nothing goes to
/// the log in part.
#[test]
fn a_host_that_keeps_what_its_cell_hosts_is_stated_whole_where_a_root_under_it_moves() {
    Last::both(a_host_that_keeps_its_cell_over_a_root_that_moves);
}

fn a_host_that_keeps_its_cell_over_a_root_that_moves(last: Last) {
    let through = |fault: Option<Planted>| {
        let dir = tempfile::tempdir().expect("a directory");
        let committed = {
            let store = OnDisk::made(dir.path());
            store.with_a_hosted_merk();
            store.hand_over();
            let store = store.for_the_last_step(dir.path(), last);
            let (txn, pages) = store.begin();
            txn.tell_host(UNDER, || Some(host()));
            let kept = put(b"h", &TWO, ValuePut::Keep, Some(store.read(ROOT, b"h")));
            let above = merk(ROOT, std::slice::from_ref(&kept), &[], RootPut::Keep);
            let child = put(b"c", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"c")));
            let below = std::slice::from_ref(&child);
            let below = merk(UNDER, below, &[b"m"], RootPut::Set(Some(b"c")));
            for part in [above, below] {
                let batch = Batch {
                    merks: std::slice::from_ref(&part),
                    ..Batch::default()
                };
                txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)
                    .expect("a batch");
            }
            plant(fault);
            let committed = txn.commit();
            plant(None);
            committed.map(|_| store.session.group_named().expect("a group"))
        };
        (dir, committed)
    };
    let (dir, named) = through(None);
    let named = named.expect("a commit");
    assert_eq!(named.hosted.len(), 1, "the host names the Merk: {named:?}");
    assert!(named.hosted[0].1, "with its root: {named:?}");
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 1);
    assert!(store.in_pages(UNDER, b"m").is_none());
    let (_, kept) = store.in_pages(ROOT, b"h").expect("the host");
    assert_eq!(kept.value_hash, TWO);
    let (child, _) = store.in_pages(UNDER, b"c").expect("the child");
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let hosted = Base::hosted(&**pages, UNDER, &host(), None).expect("a read");
    let PagesHosted::Merk {
        merk: Some(said), ..
    } = hosted
    else {
        panic!("the Merk under the host: {hosted:?}");
    };
    assert_eq!(said.root.map(|root| root.identity), Some(child));
    let (_, refused) = through(Some(Planted::HostOfItsCellInPart));
    assert_eq!(refused, Err(WriterError::Unlogged(Unlogged::Host)));
}

/// A commit removes the root of a Merk, whose one child is the root
/// from then on, puts that child as it was, and writes the host with
/// another value. It holds an entry of the new root of which nothing
/// changed: the group leaves that entry out and names the root by its
/// identity, in the record of the host. It names the place of the
/// root's record with it: whoever has the group and the pages alone
/// finds a node that the group does not state by its place. With the
/// rule taken out the root is named with no place.
#[test]
fn a_root_whose_entry_is_not_stated_is_named_with_the_place_of_its_record() {
    Last::both(a_root_that_is_not_stated_is_named_with_its_place);
}

fn a_root_that_is_not_stated_is_named_with_its_place(last: Last) {
    let through = |fault: Option<Planted>| {
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let store = store.for_the_last_step(dir.path(), last);
        let covered = store.session.view().version();
        let (root, at_root) = store.in_pages(UNDER, b"c").expect("the child");
        let mut host = put(b"h", &TWO, ValuePut::Value(b"a tree, again"), None);
        host.hosted = Hosted::Set(&[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let child = put(b"c", &ONE, ValuePut::Keep, Some(store.read(UNDER, b"c")));
        let below = std::slice::from_ref(&child);
        let below = merk(UNDER, below, &[b"m"], RootPut::Set(Some(b"c")));
        plant(fault);
        let committed = store.commit(&[above, below], &[]);
        plant(None);
        committed.expect("a commit");
        let named = store.session.group_named().expect("a group");
        assert_eq!(
            named.nodes,
            [1, 0, 1],
            "the new root is not stated: {named:?}"
        );
        // The root that the group names of the Merk.
        let after = CommitVersion::new(covered).expect("a version");
        let header = FileHeader::new(FileKind::Log, 1).expect("a header");
        let mut file = Vec::new();
        write_file_start(&header, &LogStart { base: 0, after }, &mut file).expect("a start");
        file.extend_from_slice(&store.session.group());
        let (_, _, mut groups) = scan(&file).expect("a log");
        let (_, group) = groups.next().expect("the group");
        let mut stated = Stated::default();
        stated.read(&group, ROOT.as_bytes()).expect("a group");
        let merk = Generation::new(named.hosted[0].0).expect("a generation");
        let said = stated.said_root(merk).expect("a root is said");
        let said = said.expect("the Merk has a root");
        assert_eq!(said.identity, root);
        (said.hint, at_root.cell)
    };
    let (named, lies) = through(None);
    assert!(lies.is_some());
    assert_eq!(named, lies);
    let (named, _) = through(Some(Planted::RootOfPagesUnplaced));
    assert_eq!(named, None);
}

/// A Merk that the transaction marked and then drops leaves with
/// everything under its root: the commit is taken, whatever a batch
/// before the drop left there with no node over it.
#[test]
fn a_merk_that_is_dropped_with_a_record_that_no_node_links_is_taken() {
    Last::both(a_marked_merk_is_dropped_with_what_it_holds);
}

fn a_marked_merk_is_dropped_with_what_it_holds(last: Last) {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_flat_tree();
        store.hand_over();
        let store = store.for_the_last_step(dir.path(), last);
        let (txn, pages) = store.begin();
        store
            .apply_what_is_not_taken(&txn, &pages, NotTaken::Unlinked)
            .expect("a batch that leaves a record with no node over it");
        let drop = [SubtreeWrite::Drop { subtree: FLATS }];
        let top = OnDisk::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[b"f"], RootPut::Keep);
        let batch = Batch {
            merks: &[above],
            subtrees: &drop,
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)
            .expect("the drop");
        txn.commit().expect("a commit");
        let counted = store.session.counts().unlogged.each_ref();
        assert_eq!(counted.map(|count| count.load(Relaxed)), [0; 6]);
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 1);
    assert!(store.in_pages(ROOT, b"f").is_none());
    assert!(store.in_pages(UNDER, b"m").is_some());
}

/// The groups that a replay refuses by what they state, each built by
/// hand: no commit of this writer appends one.
#[test]
fn a_replay_refuses_by_name_each_group_that_a_store_on_a_file_does_not_take() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let covered = store.session.view().version();
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let (top, at_top) = store.in_pages(UNDER, b"m").expect("the root");
    let (host_node, at_host) = store.in_pages(ROOT, b"h").expect("the host");
    let merk = Generation::new(77).expect("a generation");
    let entry = |prefix: &'static [u8; 32], columns: Columns, unlinked: bool| LogNamespace {
        prefix,
        generation: merk,
        tree_type: 0,
        columns,
        unlinked,
        unhosted: Some(LogUnhosted { root: None }),
    };
    let made = Identity::new(900).expect("an identity");
    let other = Identity::new(901).expect("an identity");
    let every = RowColumn::RECORDS
        .iter()
        .fold(Columns::NONE, |columns, column| {
            columns.with(*column).expect("a column of records")
        });
    let data = Columns::NONE
        .with(RowColumn::Data)
        .expect("the data column");
    // A Merk that is named with the mark of one that may hold a record
    // which no node links is taken: the mark says what may be, and a
    // commit that leaves such a record is none that a log takes.
    let hosting = |unlinked: bool| {
        [lignin_format::v2::log::LogMerk {
            tree_type: 0,
            generation: merk,
            root: None,
            unlinked,
        }]
    };
    fn record<'a>(
        identity: Identity,
        key: &'a [u8],
        merks: lignin_format::v2::log::LogMerks<'a>,
    ) -> LogRecord<'a> {
        LogRecord {
            identity,
            hint: None,
            key,
            left: None,
            right: None,
            feature: &[0],
            value_hash: Some(&TWO),
            hosting: LogHosting::Merks(merks),
            value: LogValue::whole(b"a tree"),
        }
    }
    let alone = ALONE.as_bytes();
    let refused: Vec<(Vec<u8>, &str)> = vec![
        (
            group(covered, |group| {
                let named = MerkEntry::Unhosted(merk, alone);
                group.merk(named).expect("the Merk");
            }),
            "of a Merk that no element hosts",
        ),
        (
            group(covered, |group| {
                let mut entered = entry(alone, every, false);
                entered.unhosted = Some(LogUnhosted {
                    root: Some((made, None)),
                });
                group.namespace(&entered).expect("an entry");
            }),
            "of a Merk that no element hosts",
        ),
        (
            group(covered, |group| {
                let row = Row::Namespace {
                    prefix: alone,
                    generation: merk,
                };
                let key = row.key().expect("a key");
                group.flat_remove(&key).expect("a removal of a row");
            }),
            "of a Merk that no element hosts",
        ),
        (
            group(covered, |group| {
                let cleared = entry(UNDER.as_bytes(), data, false);
                group.dropped(&cleared).expect("a drop record");
            }),
            "it clears a subtree",
        ),
        // The Merk that the host `h` hosts in the pages comes under a
        // node that is made, and `h` is stated with none.
        (
            group(covered, |group| {
                let view = store.session.view();
                let pages = view.under().pages().expect("a view over pages");
                let hosts = Base::hosts_at(
                    &**pages,
                    Handle {
                        identity: host_node,
                        place: at_host.cell,
                    },
                );
                let hosts = hosts.expect("a read").expect("the record of the host");
                let moved = [lignin_format::v2::log::LogMerk {
                    tree_type: 0,
                    generation: hosts[0],
                    root: Some((top, at_top.cell)),
                    unlinked: false,
                }];
                let moved = lignin_format::v2::log::LogMerks::new(&moved).expect("one Merk");
                group.record(&record(other, b"j", moved)).expect("a record");
                let emptied = LogRecord {
                    identity: host_node,
                    hint: at_host.cell,
                    key: b"h",
                    left: None,
                    right: None,
                    feature: &[0],
                    value_hash: Some(&TWO),
                    hosting: LogHosting::Nothing,
                    value: LogValue::whole(b"no tree"),
                };
                group.record(&emptied).expect("a record");
            }),
            "states no row of that move",
        ),
    ];
    let beside = Beside {
        base: Some(ROOT),
        places: &|_| None,
    };
    for (bytes, why) in &refused {
        let refused = replay(&**pages, covered, bytes, &beside);
        let refused = refused.expect_err("a group that is not taken");
        assert!(refused.contains(why), "{why}: {refused}");
        assert!(
            refused.contains("is none that a store on a file takes"),
            "{refused}"
        );
    }
    // The same Merk under the same node, stated again, is no move, and
    // neither is a Merk that a node which is made hosts. The entry of a
    // namespace that no element hosts, with no root, is taken.
    let taken = [
        group(covered, |group| {
            let entered = entry(alone, every, false);
            group.namespace(&entered).expect("an entry");
        }),
        group(covered, |group| {
            let merks = hosting(true);
            let merks = lignin_format::v2::log::LogMerks::new(&merks).expect("one Merk");
            group.record(&record(made, b"k", merks)).expect("a record");
        }),
        group(covered, |group| {
            let merks = hosting(false);
            let merks = lignin_format::v2::log::LogMerks::new(&merks).expect("one Merk");
            group.record(&record(made, b"k", merks)).expect("a record");
        }),
        group(covered, |group| {
            let view = store.session.view();
            let pages = view.under().pages().expect("a view over pages");
            let at = Handle {
                identity: host_node,
                place: at_host.cell,
            };
            let hosts = Base::hosts_at(&**pages, at).expect("a read");
            let hosts = hosts.expect("the record of the host");
            let same = [lignin_format::v2::log::LogMerk {
                tree_type: 0,
                generation: hosts[0],
                root: Some((top, at_top.cell)),
                unlinked: false,
            }];
            let same = lignin_format::v2::log::LogMerks::new(&same).expect("one Merk");
            let mut again = record(host_node, b"h", same);
            again.hint = at_host.cell;
            group.record(&again).expect("a record");
        }),
    ];
    for bytes in &taken {
        replay(&**pages, covered, bytes, &beside).expect("a group that is taken");
    }
    // A record that names a Merk under an element which is no tree, to
    // a replay that is told the places of an element.
    let told = Beside {
        base: Some(ROOT),
        places: &|value| match value {
            lignin_tree::layer::Value::Bytes(bytes) => Some(places(bytes)),
            lignin_tree::layer::Value::Cell => None,
        },
    };
    let under_no_tree = group(covered, |group| {
        let merks = hosting(false);
        let merks = lignin_format::v2::log::LogMerks::new(&merks).expect("one Merk");
        let mut named = record(made, b"k", merks);
        named.value = LogValue::whole(b"no tree");
        group.record(&named).expect("a record");
    });
    let refused = replay(&**pages, covered, &under_no_tree, &told);
    let refused = refused.expect_err("under no tree");
    assert!(
        refused.contains("under an element that is no tree"),
        "{refused}"
    );
    replay(&**pages, covered, &under_no_tree, &beside).expect("told nothing of the places");
}

fn group(covered: u64, state: impl FnOnce(&mut GroupWriter<'_>)) -> Vec<u8> {
    let mut out = Vec::new();
    let version = CommitVersion::new(covered + 1).expect("a version");
    let mut group = GroupWriter::new(version, Counter::NONE, &mut out);
    group
        .merk(MerkEntry::Hosted(Generation::MIN))
        .expect("the Merk");
    state(&mut group);
    group.finish().expect("a group");
    out
}

#[test]
fn a_place_that_a_group_names_is_laid_over_only_where_its_record_is_the_nodes() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let covered = store.session.view().version();
    let view = store.session.view();
    let pages = view.under().pages().expect("a view over pages");
    let (top, at_top) = store.in_pages(UNDER, b"m").expect("the root");
    let (child, _) = store.in_pages(UNDER, b"c").expect("the child");
    let place = at_top.cell.expect("a place");
    // The root's own change, at the root's place, is laid over its
    // record: one read.
    let own = group(covered, |group| {
        let mut change = Change::of(top, Some(place));
        change.value_hash = Some(&TWO);
        group.change(&change).expect("a change");
    });
    let beside = Beside {
        base: Some(ROOT),
        places: &|_| None,
    };
    let laid = replay(&**pages, covered, &own, &beside).expect("the change is laid");
    assert_eq!((laid.groups, laid.read), (1, 1));
    let Some(Entry::Hashes(record)) = laid.part.get(top) else {
        panic!("the root is among the hashes");
    };
    assert_eq!((record.value_hash, &record.key[..]), (TWO, &b"m"[..]));
    // The same three of the child, each at the place of the root:
    // another node's record lies there, and nothing is laid over it.
    let change = group(covered, |group| {
        let mut change = Change::of(child, Some(place));
        change.value_hash = Some(&TWO);
        group.change(&change).expect("a change");
    });
    let kept = group(covered, |group| {
        let record = LogRecord {
            identity: child,
            hint: Some(place),
            key: b"c",
            left: None,
            right: None,
            feature: &[0],
            value_hash: Some(&TWO),
            hosting: LogHosting::Nothing,
            value: LogValue::Kept {
                len: 5,
                kind: ValueKind([0; KIND_LEN]),
            },
        };
        group.record(&record).expect("a record");
    });
    let removed = group(covered, |group| {
        group.removed(child, Some(place), b"c").expect("a removal");
    });
    let refused = [
        (change, "at the place that its change names"),
        (kept, "names for the value it keeps"),
        (removed, "at the place that its removal names"),
    ];
    for (bytes, why) in refused {
        let refused = replay(&**pages, covered, &bytes, &beside);
        let refused = refused.expect_err("another node lies there");
        assert!(refused.contains(why), "{refused}");
    }
}

/// Whether `check` fails in a build with debug assertions.
#[cfg(debug_assertions)]
fn fails(check: impl FnOnce() + std::panic::UnwindSafe) -> bool {
    std::panic::catch_unwind(check).is_err()
}

#[test]
#[cfg(debug_assertions)]
fn the_check_behind_a_recovery_holds_each_node_to_its_page_by_its_identity() {
    use std::panic::AssertUnwindSafe;

    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
    }
    // The recovery made its own check, and passed it.
    let store = OnDisk::again(dir.path());
    let (top, record) = store.in_pages(UNDER, b"m").expect("the root");
    let stands = [top];
    let stated = |record: Record| vec![(top, Entry::Record(Arc::new(record)))];
    let check = |laid: Vec<(Identity, Entry)>, stands: &[Identity]| {
        let session = AssertUnwindSafe(&store.session);
        let stands = stands.to_vec();
        fails(move || {
            (session.recovered_as_stated(&laid, &stands)).expect("a read of the pages");
        })
    };
    // The record that the pages hold is the one that was laid.
    assert!(!check(stated(record.clone()), &stands));
    // Another hash, another child and another length of the value are
    // each another record.
    let mut other = record.clone();
    other.value_hash = TWO;
    assert!(check(stated(other), &stands));
    let mut other = record.clone();
    other.left = None;
    assert!(check(stated(other), &stands));
    let mut other = record.clone();
    other.value_len += 1;
    assert!(check(stated(other.clone()), &stands));
    // Of a node whose Merk does not stand, nothing is asked.
    assert!(!check(stated(other), &[]));
    // A node that the log removes is held nowhere, and one that stands
    // is held somewhere.
    let gone = Entry::Removed(Arc::new((record.key.clone(), record.cell)));
    assert!(check(vec![(top, gone)], &[]));
    let mut lost = record.clone();
    lost.cell = None;
    let never = Identity::new(u64::from(u32::MAX)).expect("an identity");
    assert!(check(
        vec![(never, Entry::Record(Arc::new(lost.clone())))],
        &[never]
    ));
    assert!(!check(vec![(never, Entry::Record(Arc::new(lost)))], &[]));
}

impl OnDisk {
    /// Three commits behind a hand-over of [`Self::with_a_hosted_merk`]:
    /// the child goes, a node is made, and that node goes again.
    fn three_commits(&self) {
        let keep = self.read(UNDER, b"m");
        let host = Self::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let top = put(b"m", &TWO, ValuePut::Keep, Some(keep));
        let below = merk(UNDER, std::slice::from_ref(&top), &[b"c"], RootPut::Keep);
        self.commit(&[above, below], &[]).expect("a commit");
        let host = Self::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let mut top = put(b"m", &ONE, ValuePut::Keep, Some(keep));
        top.left = link(b"d", &ONE);
        let made = put(b"d", &ONE, ValuePut::Value(b"made"), None);
        let below = [top, made];
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        self.commit(&[above, below], &[]).expect("a commit");
        let host = Self::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let mut top = put(b"m", &TWO, ValuePut::Keep, Some(keep));
        top.left = link(b"e", &TWO);
        let made = put(b"e", &TWO, ValuePut::Value(b"made behind"), None);
        let below = [top, made];
        let below = merk(UNDER, &below, &[b"d"], RootPut::Keep);
        self.commit(&[above, below], &[]).expect("a commit");
    }

    /// What the pages hold of every node that these tests write: its
    /// identity and what its record states, with no place.
    fn state(&self) -> Vec<String> {
        let nodes = [
            (ROOT, &b"h"[..]),
            (UNDER, b"m"),
            (UNDER, b"c"),
            (UNDER, b"d"),
            (UNDER, b"e"),
        ];
        let said = |(identity, record): (Identity, Record)| {
            let link = |link: &Option<lignin_tree::layer::Link>| {
                (link.as_ref()).map(|link| (link.child, link.key.clone(), link.side.clone()))
            };
            format!(
                "{identity:?} {:?} {:?} {:?} {:?} {} {:?} {:?}",
                record.key,
                record.feature,
                record.value_hash,
                record.kv_hash,
                record.value_len,
                link(&record.left),
                link(&record.right)
            )
        };
        nodes
            .map(|(subtree, key)| self.in_pages(subtree, key).map_or("none".into(), said))
            .to_vec()
    }
}

/// Every file under `dir` by its path from there, with its bytes.
fn files(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn walk(
        top: &Path,
        dir: &Path,
        into: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        for entry in std::fs::read_dir(dir).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                walk(top, &path, into);
            } else {
                let name = path.strip_prefix(top).expect("under the top").to_path_buf();
                into.insert(name, std::fs::read(&path).expect("a file"));
            }
        }
    }
    let mut into = std::collections::BTreeMap::new();
    walk(dir, dir, &mut into);
    into
}

/// A checkpoint of a store that has commits in its log has them in its
/// own. The open of the checkpoint makes them pages in files of the
/// checkpoint's own: no byte of a file of the live store changes by
/// it, the files that the checkpoint was made with are there afterwards
/// as they were, the live store takes commits and hands them over
/// beside it, and a second open of the checkpoint, with no commit
/// between, has nothing to make and writes no page.
#[test]
fn a_checkpoint_that_is_opened_with_commits_in_its_log_writes_to_files_of_its_own_alone() {
    let live_dir = tempfile::tempdir().expect("a directory");
    let other = tempfile::tempdir().expect("a directory");
    let checkpoint_dir = other.path().join("checkpoint");
    let live = OnDisk::made(live_dir.path());
    live.with_a_hosted_merk();
    live.hand_over();
    live.three_commits();
    let made = live.pages.store().checkpoint(&checkpoint_dir);
    drop(made.expect("a checkpoint"));
    let live_files = files(live_dir.path());
    // The files that the checkpoint has of the live store: one file
    // under two names.
    let shared: Vec<std::path::PathBuf> = files(&checkpoint_dir)
        .into_keys()
        .filter(|name| {
            use std::os::unix::fs::MetadataExt;
            let of = |dir: &Path| std::fs::metadata(dir.join(name)).ok();
            let (Some(theirs), Some(own)) = (of(live_dir.path()), of(&checkpoint_dir)) else {
                return false;
            };
            (theirs.dev(), theirs.ino()) == (own.dev(), own.ino())
        })
        .collect();
    assert!(
        shared.iter().any(|name| name.starts_with("pages")),
        "the checkpoint has pages of the live store: {shared:?}"
    );
    // The state that the live store has now, where its commits are
    // pages: of a twin that hands them over.
    let (wanted, _) = never_failed();
    {
        let checkpoint = OnDisk::again(&checkpoint_dir);
        assert_eq!(checkpoint.recovered.commits, 3);
        assert_eq!(checkpoint.state(), wanted);
        // Nothing of the live store was written: every file of it has
        // the bytes that it had, those that the checkpoint has too
        // among them.
        assert_eq!(files(live_dir.path()), live_files);
        let own = files(&checkpoint_dir);
        for name in &shared {
            assert_eq!(own.get(name), live_files.get(name), "{name:?}");
        }
        // The live store goes on: a commit and a hand-over.
        let host = OnDisk::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let mut top = put(b"m", &ONE, ValuePut::Keep, Some(live.read(UNDER, b"m")));
        top.left = link(b"e", &TWO);
        top.right = link(b"x", &ONE);
        let made = put(b"x", &ONE, ValuePut::Value(b"beside"), None);
        let below = [top, made];
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        live.commit(&[above, below], &[])
            .expect("a commit of the live store");
        live.hand_over();
        assert!(live.in_pages(UNDER, b"x").is_some());
        // The checkpoint is where it was.
        assert_eq!(checkpoint.state(), wanted);
        assert!(checkpoint.in_pages(UNDER, b"x").is_none());
    }
    // A file of the live store that it did not write since has the
    // bytes that it had.
    let live_now = files(live_dir.path());
    for (name, bytes) in &live_files {
        if let Some(now) = live_now.get(name)
            && now.len() == bytes.len()
        {
            assert_eq!(now, bytes, "{name:?} of the live store");
        }
    }
    // A second open with no commit between: nothing to make, and no
    // page is written.
    let before = files(&checkpoint_dir);
    {
        let again = OnDisk::again(&checkpoint_dir);
        assert_eq!(again.recovered, Recovered::default());
        assert_eq!(again.state(), wanted);
    }
    let pages = |files: std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>| {
        let mut pages = files;
        pages.retain(|name, _| name.starts_with("pages"));
        pages
    };
    let (before, behind) = (pages(before), pages(files(&checkpoint_dir)));
    assert!(
        before.len() > shared.len(),
        "the checkpoint has a file of pages of its own"
    );
    assert!(before == behind, "the second open wrote a page");
}

/// The directory of a store on a simulated file layer.
const STORE: &str = "/store";

/// A simulated file layer that holds a store in [`STORE`], closed with
/// three commits in its log that no write-back covers. The log is
/// durable.
fn with_commits_in_the_log() -> Arc<SimVfs> {
    let sim = Arc::new(SimVfs::new(SimConfig::new(7)));
    sim.create_dir(Path::new(STORE)).expect("a directory");
    let store = OnDisk::made_on(sim.clone(), Path::new(STORE));
    store.with_a_hosted_merk();
    store.hand_over();
    store.three_commits();
    store.pages.sync().expect("a sync of the log");
    sim
}

/// What a store that never failed holds behind its open, and the
/// identity counter that its open gave.
fn never_failed() -> (Vec<String>, Counter) {
    let sim = with_commits_in_the_log();
    let store = OnDisk::opened_on(sim, Path::new(STORE), || ()).expect("an open");
    assert_eq!(store.recovered.commits, 3);
    assert!(store.in_pages(UNDER, b"e").is_some() && store.in_pages(UNDER, b"d").is_none());
    (store.state(), store.counter)
}

#[test]
fn an_open_that_cannot_finish_fails_by_name_and_the_next_open_loses_nothing() {
    let (expected, counter) = never_failed();
    let faults = [
        (
            FaultRule::new(Fault::Enospc).on(OpSet::WRITES).forever(),
            "no room on the device",
        ),
        (
            FaultRule::new(Fault::Eio).on(OpSet::WRITES).forever(),
            "a write that fails",
        ),
        (
            FaultRule::new(Fault::Eio).on(OpSet::SYNCS).forever(),
            "a sync that fails",
        ),
        (
            FaultRule::new(Fault::Eio).on(OpKind::Read).forever(),
            "a page that cannot be read",
        ),
    ];
    for (rule, what) in faults {
        let sim = with_commits_in_the_log();
        let before = sim.stats().faults;
        let failing = Arc::clone(&sim);
        let failed = OnDisk::opened_on(sim.clone(), Path::new(STORE), move || {
            failing.add_rule(rule);
        });
        let why = match failed {
            Err(WriterError::Recover(why)) => why,
            Err(other) => panic!("{what}: the open failed by another name: {other}"),
            Ok(_) => panic!("{what}: the open finished"),
        };
        assert!(sim.stats().faults > before, "{what}: no call was failed");
        // With the cause gone, the next open makes the same recovery.
        sim.clear_rules();
        let store = OnDisk::opened_on(sim.clone(), Path::new(STORE), || ());
        let store = store.unwrap_or_else(|error| panic!("{what}, then {why}: {error}"));
        assert_eq!(store.recovered.commits, 3, "{what}: {why}");
        assert_eq!(store.state(), expected, "{what}: {why}");
        assert_eq!(store.counter, counter, "{what}");
    }
}

#[test]
fn a_crash_inside_the_recovery_and_one_inside_the_recovery_behind_it_leave_the_same_state() {
    let (expected, counter) = never_failed();
    let base = with_commits_in_the_log();
    // Whether the power went off inside the open: in its write-back,
    // which fails the open, or in the cut of the log behind it, which
    // does not.
    let crash_in = |sim: &Arc<SimVfs>, ops: u64| {
        let point = Arc::clone(sim);
        let opened = OnDisk::opened_on(sim.clone(), Path::new(STORE), move || {
            point.crash_at(CrashPoint::AfterOp(point.stats().ops + ops));
        });
        match opened {
            Ok(store) => {
                // The power can go off behind the last call of the cut.
                let off = sim.is_powered_off();
                assert!(off || store.pages.uncut().is_none());
                off
            }
            Err(WriterError::Recover(_)) => true,
            Err(other) => panic!("the open failed by another name: {other}"),
        }
    };
    let (mut inside, mut behind) = (0, 0);
    for ops in 1.. {
        // The power goes off `ops` calls of the file layer into the
        // recovery, on what a crash of the closed store left.
        let first = Arc::new(base.crash(0));
        if !crash_in(&first, ops) {
            // The open ended before that many calls.
            break;
        }
        inside += 1;
        for draw in 0..2 {
            // What that crash left is opened, and the power goes off
            // inside that recovery too, earlier or at the same call.
            let second = Arc::new(first.crash(draw));
            for again in [1, ops.div_ceil(2), ops] {
                let second = Arc::new(second.crash(draw));
                behind += u64::from(crash_in(&second, again));
                let last = Arc::new(second.crash(draw));
                let store = OnDisk::opened_on(last, Path::new(STORE), || ());
                let store = store.unwrap_or_else(|error| {
                    panic!("the open behind the crashes at {ops} and {again}, draw {draw}: {error}")
                });
                assert_eq!(store.state(), expected, "{ops} {again} {draw}");
                assert_eq!(store.counter, counter, "{ops} {again} {draw}");
                // A commit behind it is given an identity that no node
                // has had.
                let held = store.read(UNDER, b"m");
                let host = OnDisk::host_again(&ONE, &[UNDER]);
                let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
                let mut top = put(b"m", &ONE, ValuePut::Keep, Some(held));
                top.left = link(b"e", &TWO);
                top.right = link(b"x", &ONE);
                let made = put(b"x", &ONE, ValuePut::Value(b"behind"), None);
                let below = [top, made];
                let below = merk(UNDER, &below, &[], RootPut::Keep);
                store.commit(&[above, below], &[]).expect("a commit");
                store.hand_over();
                let (made, _) = store.in_pages(UNDER, b"x").expect("the node");
                assert!(counter.last().is_some_and(|last| last < made));
            }
        }
    }
    // The write-back and the cut are some tens of calls of the file
    // layer, and the power went off at each.
    assert!(inside >= 10 && behind >= inside, "{inside} {behind}");
}

/// A store that is opened finds a Merk through the element that hosts
/// it, which a caller with the path tells. A caller that comes with
/// the prefix alone is answered that nothing is entered there, and
/// the answer is kept for the pages of that epoch. Where the element
/// is told behind such an answer, and its record names a Merk there,
/// the session refuses the next ask of the prefix by a name of its
/// own and counts it: in the transaction that told the host, in one
/// that begins afterwards, on this thread and on another, and in one
/// that had asked before, once it is told a host. A transaction that
/// had asked before and is told none goes on with the answer it has.
/// A host that names none leaves the answer as it is.
#[test]
fn a_host_that_is_told_behind_an_ask_by_the_prefix_alone_refuses_the_next_ask_by_name() {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
    }
    let store = OnDisk::again(dir.path());
    let refused = || store.session.counts().prefix_alone.load(Relaxed);
    let write_under = |txn: &Txn<'_>, pages: &Arc<dyn Epoch>, subtree: Subtree| {
        let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
        let below = merk(subtree, std::slice::from_ref(&node), &[], RootPut::Keep);
        let batch = Batch {
            merks: &[below],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.map(|_| ())
    };
    let (txn, pages) = store.begin();
    // The prefix alone: the Merk that the pages hold there is not
    // found, and the write is refused as one under no subtree.
    let alone = write_under(&txn, &pages, UNDER).expect_err("a write by the prefix alone");
    assert!(matches!(alone, WriterError::Batch(_)), "{alone}");
    assert_eq!(refused(), 0);
    // A second transaction asks so too, before any host is told.
    let (early, early_pages) = store.begin();
    let before = write_under(&early, &early_pages, UNDER).expect_err("a write by the prefix alone");
    assert_eq!(before, alone);
    // The element is told behind that answer: it is kept beside it.
    assert!(txn.tell_host(UNDER, || Some(host())));
    let told = write_under(&txn, &pages, UNDER);
    assert_eq!(told, Err(WriterError::PrefixAlone(UNDER)));
    assert_eq!(refused(), 1);
    // Every ask over those pages is answered so, of another
    // transaction too, and one that tells the element first.
    let (other, pages) = store.begin();
    assert!(!other.tell_host(UNDER, || Some(host())));
    let again = write_under(&other, &pages, UNDER);
    assert_eq!(again, Err(WriterError::PrefixAlone(UNDER)));
    assert_eq!(refused(), 2);
    // And of a transaction on another thread.
    let beside = std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            let (beside, pages) = store.begin();
            write_under(&beside, &pages, UNDER)
        });
        asked.join().expect("the thread of the ask")
    });
    assert_eq!(beside, Err(WriterError::PrefixAlone(UNDER)));
    assert_eq!(refused(), 3);
    // The transaction that had asked before keeps its answer while it
    // is told no host, and asks the session again once it is told one.
    let kept = write_under(&early, &early_pages, UNDER).expect_err("the answer it has");
    assert_eq!(kept, alone);
    assert_eq!(refused(), 3);
    assert!(!early.tell_host(UNDER, || Some(host())));
    let told = write_under(&early, &early_pages, UNDER);
    assert_eq!(told, Err(WriterError::PrefixAlone(UNDER)));
    assert_eq!(refused(), 4);
    // A prefix that the pages hold nothing under: the element that is
    // told behind the answer names no Merk, and the answer stands.
    let absent = HostName {
        subtree: ROOT,
        key: b"j"[..].into(),
        position: 0,
    };
    let first = write_under(&other, &pages, MOVED).expect_err("a write under no subtree");
    assert!(other.tell_host(MOVED, || Some(absent.clone())));
    let second = write_under(&other, &pages, MOVED).expect_err("a write under no subtree");
    assert_eq!(first, second);
    assert!(matches!(second, WriterError::Batch(_)), "{second}");
    assert_eq!(refused(), 4);
}

/// Two groups in part are none that an open tells from a whole group:
/// one whose commit left a record that no node links, and one that
/// states a host by its change alone where the root of a Merk under
/// it moved. The commit refuses both, and appends neither. With that
/// rule taken out the group is in the log, and the dry run of the
/// open names it: what an open would make of the log is held to what
/// the hand-over makes of the same commits. A commit of change sets
/// as a Merk stages them, which is taken, leaves a log of which the
/// two make the same.
#[test]
fn the_dry_run_of_the_open_names_the_groups_in_part_that_an_open_does_not_tell() {
    let named = |store: &OnDisk| match store.pages.would_recover(&store.session) {
        Ok(()) => None,
        Err(WriterError::Recover(why)) => Some(why),
        Err(other) => panic!("the dry run of the open fails otherwise: {other}"),
    };
    // Commits that are taken: the two make the same of them.
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    assert_eq!(named(&store), None);
    store.hand_over();
    assert_eq!(named(&store), None);
    store.three_commits();
    assert_eq!(named(&store), None);
    // A record that no node links.
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.with_a_flat_tree();
    assert_eq!(named(&store), None);
    store.hand_over();
    let (txn, pages) = store.begin();
    let applied = store.apply_what_is_not_taken(&txn, &pages, NotTaken::Unlinked);
    applied.expect("the batch is applied");
    plant(Some(Planted::UnlinkedToTheLog));
    let committed = txn.commit();
    plant(None);
    committed.expect("a commit with the rule out");
    let why = named(&store).expect("the dry run names the record that no node links");
    assert!(why.contains("the flat rows are others"), "{why}");
    // A root that moved under a host which is stated by its change
    // alone: the child is the root, and the root before is removed, or
    // hangs under the child. The page of the host names the root
    // before, and the open lays out from there.
    let in_part = |removed: bool| {
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        let kept = put(b"h", &TWO, ValuePut::Keep, Some(store.read(ROOT, b"h")));
        let above = merk(ROOT, std::slice::from_ref(&kept), &[], RootPut::Keep);
        let mut child = put(b"c", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"c")));
        let before = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
        let (stated, gone): (&[NodePut<'_>], &[&[u8]]) = match removed {
            true => (std::slice::from_ref(&child), &[b"m"]),
            false => {
                child.right = link(b"m", &TWO);
                (&[before, child], &[])
            }
        };
        let below = merk(UNDER, stated, gone, RootPut::Set(Some(b"c")));
        for part in [above, below] {
            let batch = Batch {
                merks: std::slice::from_ref(&part),
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.expect("a batch");
        }
        plant(Some(Planted::HostInPartToTheLog));
        let committed = txn.commit();
        plant(None);
        committed.expect("a commit with the rule out");
        named(&store).expect("the dry run names the root that the log does not")
    };
    let why = in_part(true);
    assert!(why.contains("is removed and named"), "{why}");
    let why = in_part(false);
    assert!(why.contains("is reached from no root"), "{why}");
}

/// Nothing is read of a store before the commits of its log are its
/// pages: a session that was asked for a subtree before its recovery
/// is refused the recovery by name, and the store is as it was. The
/// open that makes the recovery first has the commits.
#[test]
fn a_session_that_was_read_before_its_recovery_is_refused_the_recovery() {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
    }
    {
        let (pages, begun) = DiskPages::open(Arc::new(StdVfs), dir.path(), Plain).expect("a store");
        assert!(!begun.outstanding.is_empty());
        let pages = Arc::new(pages);
        let session = Session::after(begun.covers).beginning_at(begun.covered);
        let session = session.over_pages(pages.epoch());
        let session = session.with_namespaces(Namespaces::these(std::iter::empty()));
        let session = OnDisk::logging(&pages, session);
        // A read before the recovery: the pages have nothing under the
        // prefix yet.
        let txn = session.begin();
        let view = txn.pin();
        let under = view.under().pages().expect("a view over pages");
        let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
        let below = merk(UNDER, std::slice::from_ref(&node), &[], RootPut::Keep);
        let batch = Batch {
            merks: &[below],
            ..Batch::default()
        };
        let early = txn.apply(&batch, &Staged::at(txn.stamp()), &**under);
        assert!(matches!(early, Err(WriterError::Batch(_))), "{early:?}");
        let refused = pages
            .recover(&session, &begun)
            .expect_err("a recovery behind a read");
        let WriterError::Recover(why) = &refused else {
            panic!("the recovery fails otherwise: {refused}");
        };
        assert!(
            why.contains("before the commits of the log were made into pages"),
            "{why}"
        );
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 2);
    assert!(store.in_pages(UNDER, b"m").is_some());
}

impl OnDisk {
    /// The node `f`, which hangs under the root `h` of the base Merk,
    /// written with the hash `hash` by a batch that states `f` alone.
    fn flat_alone(&self, hash: &[u8; 32]) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(FLATS, || Some(flat_host()));
        let mut flat = put(b"f", hash, ValuePut::Value(b"a tree"), None);
        flat.hosted = Hosted::Set(&[FLATS]);
        let above = merk(ROOT, std::slice::from_ref(&flat), &[], RootPut::Keep);
        let batch = Batch {
            merks: &[above],
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)?;
        txn.commit().map(|_| ())
    }

    /// How many commits brought the way to a node, and how many nodes
    /// they brought on it.
    fn ways(&self) -> [u64; 2] {
        let counts = self.session.counts();
        [&counts.ways, &counts.ways_brought].map(|count| count.load(Relaxed))
    }

    /// What `commit` answers where it brings no way.
    fn without_the_way(
        &self,
        commit: impl FnOnce() -> Result<(), WriterError>,
    ) -> Result<(), WriterError> {
        plant(Some(Planted::WayNotBroughtToTheLog));
        let answered = commit();
        plant(None);
        answered
    }
}

/// A commit that states a node of a Merk and not the record over it
/// is one that the hand-over makes pages of. An open makes pages of
/// it where the log states the way to the node: the lay-out of an
/// open reaches an entry from the root of its Merk through the
/// records that the log states, and through none that the pages alone
/// hold. So the commit brings the record over the node into its
/// group, as it is committed. The dry run of the open holds, and the
/// store opens with the commit. Behind it the log holds the way, and
/// the same write brings none. A commit that brings no way is refused
/// by name with nothing appended.
#[test]
fn a_commit_that_states_a_node_and_not_the_record_over_it_brings_the_way_to_the_node() {
    Last::both(a_commit_brings_the_way_to_a_node);
}

fn a_commit_brings_the_way_to_a_node(last: Last) {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_flat_tree();
        store.hand_over();
        let session = &store.session;
        let before = (session.view().version(), session.outstanding_bytes());
        assert_eq!(store.without_the_way(|| store.flat_alone(&TWO)), NO_WAY);
        let after = (session.view().version(), session.outstanding_bytes());
        assert_eq!(after, before, "nothing is kept or published");
        let expected = Unlogged::ALL.map(|known| u64::from(known == Unlogged::NoWay));
        assert_eq!(store.refused(), expected);
        assert_eq!(store.ways(), [0, 0]);
        // The node `f` hangs under the root `h` of the base Merk: the
        // commit brings `h`.
        store.flat_alone(&TWO).expect("the commit brings the way");
        assert_eq!(store.ways(), [1, 1]);
        assert_eq!(store.refused(), expected);
        assert!(session.outstanding_bytes() > before.1);
        let tried = store.pages.would_recover(session);
        tried.expect("the open would make of the log what the hand-over makes");
        // With the session kept the way is in the log. An open makes
        // pages of the log, and the way is in no group behind them:
        // the session that is opened brings it again, and counts it
        // as its first.
        let store = store.for_the_last_step(dir.path(), last);
        let session = &store.session;
        store.flat_alone(&ONE).expect("the commit is taken");
        assert_eq!(store.ways(), [1, 1]);
        let tried = store.pages.would_recover(session);
        tried.expect("the open would make of the log what the hand-over makes");
    }
    let in_the_log = match last {
        Last::Kept => 2,
        Last::Opened => 1,
    };
    for (open, commits) in [in_the_log, 0].into_iter().enumerate() {
        let store = OnDisk::again(dir.path());
        assert_eq!(store.recovered.commits, commits, "the open {open}");
        let (_, flat) = store.in_pages(ROOT, b"f").expect("the node under the root");
        assert_eq!(flat.value_hash, ONE, "the open {open}");
    }
}

/// A group that states a node of a Merk and not the record over it,
/// in a log: the dry run of the open names the commit, and the open of
/// the store refuses the group by the same name, each time.
#[test]
fn a_group_that_states_a_node_and_not_the_record_over_it_is_refused_by_an_open() {
    const NAMED: &str = "is reached from no root";
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_flat_tree();
        store.hand_over();
        // With the rule out the commit brings nothing, and its group
        // is in the log.
        plant(Some(Planted::NoWayToTheLog));
        let committed = store.flat_alone(&TWO);
        plant(None);
        committed.expect("the commit is taken with the rule out");
        assert_eq!(store.ways(), [0, 0]);
        assert_eq!(store.refused(), [0; 6]);
        let tried = store.pages.would_recover(&store.session);
        let Err(WriterError::Recover(why)) = &tried else {
            panic!("the dry run of the open: {tried:?}");
        };
        assert!(why.contains(NAMED), "{why}");
    }
    for open in 0..2 {
        let refused = OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ());
        let Err(WriterError::Recover(why)) = refused.map(|_| ()) else {
            panic!("the open {open} took the group");
        };
        assert!(why.contains(NAMED), "the open {open}: {why}");
    }
}

/// A link names its child by the identity of the node. A batch that
/// removes a node and makes another under its key, and does not state
/// the record over it, leaves the node that it made under nothing:
/// the record over it links the node that is gone. The commit is
/// refused as one that leaves a record which no node links, with
/// nothing appended, and the transaction takes the next writes. With
/// the record over the key stated, as a change set of a Merk states
/// it, the same removal and the same node are taken, and the open has
/// them.
#[test]
fn a_node_that_is_made_under_the_key_of_one_that_is_removed_is_linked_by_no_record_that_is_not_stated(
) {
    Last::both(a_node_is_made_under_the_key_of_one_that_is_removed);
}

fn a_node_is_made_under_the_key_of_one_that_is_removed(last: Last) {
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let store = store.for_the_last_step(dir.path(), last);
        let session = &store.session;
        let before = (session.view().version(), session.outstanding_bytes());
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        let apply = |part: MerkWrite<'_>| {
            let batch = Batch {
                merks: std::slice::from_ref(&part),
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::UNTOLD, &*pages);
            applied.expect("a batch that is applied by key");
        };
        let again = put(b"c", &TWO, ValuePut::Value(b"again"), None);
        apply(merk(UNDER, &[], &[b"c"], RootPut::Keep));
        apply(merk(
            UNDER,
            std::slice::from_ref(&again),
            &[],
            RootPut::Keep,
        ));
        let refused = txn.commit().expect_err("the commit is refused");
        assert_eq!(refused, WriterError::Unlogged(Unlogged::Unlinked));
        let after = (session.view().version(), session.outstanding_bytes());
        assert_eq!(after, before, "nothing is kept or published");
        let counted = session.counts().unlogged.each_ref();
        let counted = counted.map(|count| count.load(Relaxed));
        let expected = Unlogged::ALL.map(|known| u64::from(known == Unlogged::Unlinked));
        assert_eq!(counted, expected);
        txn.rollback().expect("a rollback");
        // The record over the key lets go of the node that goes, and
        // links the one that is made.
        let alone = put(b"m", &TWO, ValuePut::Value(b"top"), None);
        apply(merk(
            UNDER,
            std::slice::from_ref(&alone),
            &[b"c"],
            RootPut::Keep,
        ));
        let mut over = alone;
        over.left = link(b"c", &TWO);
        let both = [again, over];
        apply(merk(UNDER, &both, &[], RootPut::Keep));
        txn.commit().expect("the commit is taken");
        let counted = session.counts().unlogged.each_ref();
        assert_eq!(counted.map(|count| count.load(Relaxed)), expected);
        let tried = store.pages.would_recover(session);
        tried.expect("the open would make of the log what the hand-over makes");
    }
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 1);
    let (_, top) = store.in_pages(UNDER, b"m").expect("the node over the key");
    let (made, child) = store.in_pages(UNDER, b"c").expect("the node that was made");
    assert_eq!((top.value_hash, child.value_hash), (TWO, TWO));
    let linked = top.left.as_ref().and_then(|link| link.child);
    assert_eq!(linked, Some(made), "the record over the key links it");
}

impl OnDisk {
    /// A batch that no Merk stages, applied through `txn`: one that
    /// removes the node `c` of the Merk of `UNDER` and leaves the
    /// record of `m`, which links it, unstated; or one that makes the
    /// node `j` under `h` and puts it as the host of the Merk that `h`
    /// hosts by its page.
    fn unstaged(&self, txn: &Txn<'_>, pages: &Arc<dyn Epoch>, removal: bool) {
        txn.tell_host(UNDER, || Some(host()));
        let mut taker = put(b"j", &TWO, ValuePut::Value(b"a tree"), None);
        taker.hosted = Hosted::Set(&[UNDER]);
        let mut top = put(b"h", &TWO, ValuePut::Keep, Some(self.read(ROOT, b"h")));
        top.right = link(b"j", &TWO);
        let two = [top, taker];
        let (part, staged) = match removal {
            true => (merk(UNDER, &[], &[b"c"], RootPut::Keep), Staged::UNTOLD),
            false => (
                merk(ROOT, &two, &[], RootPut::Keep),
                Staged::at(txn.stamp()),
            ),
        };
        let batch = Batch {
            merks: std::slice::from_ref(&part),
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &staged, &**pages);
        applied.expect("the batch is applied");
    }
}

/// A change set that a Merk stages states the record that named a
/// node which it removes, and hangs a Merk under one node. No pages
/// are made of a group that is otherwise. A commit whose batch removes
/// a node and leaves the record that links it unstated, and one that
/// puts a second node as the host of a Merk, are refused by name
/// before their group is appended: nothing is kept or published, each
/// is counted, and the store is used on and opens with what it took.
#[test]
fn a_commit_of_a_batch_that_no_merk_stages_is_refused_before_its_group_is_appended() {
    Last::both(a_commit_of_a_batch_that_no_merk_stages_is_refused);
}

fn a_commit_of_a_batch_that_no_merk_stages_is_refused(last: Last) {
    let cases = [
        (true, "leaves a record that names it"),
        (false, "which another node hosts"),
    ];
    for (removal, named) in cases {
        let dir = tempfile::tempdir().expect("a directory");
        {
            let store = OnDisk::made(dir.path());
            store.with_a_hosted_merk();
            store.hand_over();
            let store = store.for_the_last_step(dir.path(), last);
            let session = &store.session;
            let before = (session.view().version(), session.outstanding_bytes());
            let (txn, pages) = store.begin();
            store.unstaged(&txn, &pages, removal);
            let refused = txn.commit();
            let Err(WriterError::Group(why)) = &refused else {
                panic!("{named}: the commit answers {refused:?}");
            };
            assert!(why.contains(named), "{why}");
            let after = (session.view().version(), session.outstanding_bytes());
            assert_eq!(after, before, "{named}: nothing is kept or published");
            let counts = session.counts();
            let counted = [&counts.removed_and_named, &counts.second_hosts];
            let counted = counted.map(|count| count.load(Relaxed));
            assert_eq!(counted, [u64::from(removal), u64::from(!removal)]);
            assert_eq!(store.refused(), [0; 6]);
            // The store is used on: the root of the Merk with another
            // hash, and its host.
            let top = put(b"m", &TWO, ValuePut::Value(b"top"), None);
            let mut top = top;
            top.left = link(b"c", &ONE);
            let host = OnDisk::host_again(&TWO, &[UNDER]);
            let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
            let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
            store
                .commit(&[above, below], &[])
                .unwrap_or_else(|error| panic!("{named}: the next commit: {error}"));
            let tried = store.pages.would_recover(session);
            tried.unwrap_or_else(|error| panic!("{named}: the dry run of the open: {error}"));
        }
        let store = OnDisk::again(dir.path());
        assert_eq!(store.recovered.commits, 1, "{named}");
        let (_, top) = store.in_pages(UNDER, b"m").expect("the root of the Merk");
        assert_eq!(top.value_hash, TWO, "{named}");
        assert!(store.in_pages(UNDER, b"c").is_some(), "{named}");
        assert!(store.in_pages(ROOT, b"j").is_none(), "{named}");
    }
}

/// A record that the commit states and that links a node which the
/// commit removes names it, on whichever side the link is. A batch
/// states the root `m` with the node `c` on its right, where the key of
/// `c` does not lie, and a batch behind it removes `c` by its key and
/// leaves the record of `m`: the walk to the key of `c` goes to the
/// left of `m` and finds no link. The commit is refused by name all the
/// same, with nothing appended, kept or published.
#[test]
fn a_removal_is_refused_where_a_stated_record_links_the_node_on_the_other_side() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let session = &store.session;
    let before = (session.view().version(), session.outstanding_bytes());
    let (txn, pages) = store.begin();
    txn.tell_host(UNDER, || Some(host()));
    let apply = |part: MerkWrite<'_>, staged: &Staged| {
        let batch = Batch {
            merks: std::slice::from_ref(&part),
            ..Batch::default()
        };
        let applied = txn.apply(&batch, staged, &*pages);
        applied.map(|_| ()).expect("the batch is applied");
    };
    let mut top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
    top.right = link(b"c", &ONE);
    let stated = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
    apply(stated, &Staged::at(txn.stamp()));
    apply(merk(UNDER, &[], &[b"c"], RootPut::Keep), &Staged::UNTOLD);
    let refused = txn.commit();
    let Err(WriterError::Group(why)) = &refused else {
        panic!("the commit answers {refused:?}");
    };
    assert!(why.contains("leaves a record that names it"), "{why}");
    let after = (session.view().version(), session.outstanding_bytes());
    assert_eq!(after, before, "nothing is kept or published");
    let counts = session.counts();
    assert_eq!(counts.removed_and_named.load(Relaxed), 1);
    assert_eq!(store.refused(), [0; 6]);
}

/// The pages that a hand-over as an open lays its groups over are
/// asked for under the lock that a commit holds, and so are those of
/// its try and of the try of an open: a hand-over that ran before has
/// made its pages by then, and no commit adds a group between the
/// pages and the groups that are taken. The two tries are asked with
/// a source of pages that looks at the lock; of the dry run of an
/// open the test shows that the lock is let go.
#[test]
fn the_pages_of_a_hand_over_as_an_open_are_asked_for_under_the_lock_of_a_commit() {
    const TRIED: &str = "nothing was written";
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    let session = &store.session;
    let asked = std::cell::Cell::new(0);
    let pages = || {
        asked.set(asked.get() + 1);
        assert!(session.commit.try_lock().is_err(), "a commit may run");
        store.pages.epoch()
    };
    let not_made = || Err(crate::writer::NotMade::Store(TRIED.to_owned()));
    let tried = session.would_hand_over_as_opened(&pages, &mut |_| not_made());
    assert_eq!(tried, Err(WriterError::HandOver(TRIED.to_owned())));
    let tried = session.would_recover(&pages, &mut |_| not_made());
    assert_eq!(
        tried.map(|_| ()),
        Err(WriterError::Recover(TRIED.to_owned()))
    );
    assert_eq!(asked.get(), 2);
    assert!(session.commit.try_lock().is_ok(), "the lock is let go");
    // The dry run of an open holds the lock from its first question to
    // its last, and lets it go.
    let tried = store.pages.would_recover(session);
    tried.expect("the open would make of the log what the hand-over makes");
    assert!(session.commit.try_lock().is_ok(), "the lock is let go");
    store.hand_over();
    assert_eq!(session.outstanding_bytes(), 0);
}

/// The group of such a batch, in a log: with the refusal of the commit
/// taken out, the commit is taken and no pages are made of its group.
/// The dry run of the open names the commit by what the hand-over is
/// refused for, and each open of the store fails by that name and
/// leaves the log as it is.
#[test]
fn a_batch_that_no_merk_stages_is_named_by_the_dry_run_and_refused_by_each_open() {
    let cases = [
        (true, "is removed and named"),
        (false, "name the Merk of the generation"),
    ];
    for (removal, named) in cases {
        let dir = tempfile::tempdir().expect("a directory");
        {
            let store = OnDisk::made(dir.path());
            store.with_a_hosted_merk();
            store.hand_over();
            let (txn, pages) = store.begin();
            store.unstaged(&txn, &pages, removal);
            plant(Some(Planted::UnstagedToTheLog));
            let committed = txn.commit();
            plant(None);
            committed.unwrap_or_else(|error| panic!("{named}: the commit is taken: {error}"));
            let counts = store.session.counts();
            let counted = [&counts.removed_and_named, &counts.second_hosts];
            assert_eq!(counted.map(|count| count.load(Relaxed)), [0, 0]);
            let tried = store.pages.would_recover(&store.session);
            let Err(WriterError::HandOver(why)) = &tried else {
                panic!("{named}: the dry run of the open: {tried:?}");
            };
            assert!(why.contains(named), "{why}");
        }
        for open in 0..2 {
            let refused = OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ());
            let Err(WriterError::Recover(why)) = refused.map(|_| ()) else {
                panic!("{named}: the open {open} took the group");
            };
            assert!(why.contains(named), "the open {open}: {why}");
        }
    }
}

/// Behind a hand-over that failed for its group the session takes no
/// commit: the group is in the log, no open makes pages of it, and a
/// commit that were appended behind it would be one that no open comes
/// to. Each commit is refused by a name of its own, with nothing
/// appended, kept or published, and the transaction is empty
/// afterwards. A transaction that a commit outside met before the
/// hand-over is told the same, and no conflict. A try of the hand-over
/// that is refused for the same group stops nothing.
#[test]
fn a_session_whose_hand_over_failed_for_its_group_takes_no_further_commit() {
    const NAMED: &str = "is removed and named";
    let dir = tempfile::tempdir().expect("a directory");
    {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let session = &store.session;
        // A node is removed, and the record that links it is not
        // stated: its group is put into the log.
        let (txn, pages) = store.begin();
        store.unstaged(&txn, &pages, true);
        plant(Some(Planted::UnstagedToTheLog));
        let committed = txn.commit();
        plant(None);
        committed.expect("the commit is taken");
        let again = |hash: &'static [u8; 32]| {
            let top = OnDisk::host_again(hash, &[UNDER]);
            let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
            store.commit(&[above], &[])
        };
        // A try names the group and stops nothing.
        let tried = store.pages.would_hand_over(session);
        let Err(WriterError::HandOver(why)) = &tried else {
            panic!("the try of the hand-over: {tried:?}");
        };
        assert!(why.contains(NAMED), "{why}");
        assert_eq!(session.stopped(), None);
        // A transaction that writes the host, which the commit behind
        // the try writes too.
        let (met, under) = store.begin();
        met.tell_host(UNDER, || Some(host()));
        let top = OnDisk::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        let batch = Batch {
            merks: std::slice::from_ref(&above),
            ..Batch::default()
        };
        let applied = met.apply(&batch, &Staged::at(met.stamp()), &*under);
        applied.expect("a batch of the transaction that is met");
        again(&TWO).expect("a commit behind the try");
        // The hand-over fails for the group.
        let failed = store.pages.hand_over(session);
        let failed = failed.expect_err("no pages are made of the group");
        let WriterError::HandOver(why) = &failed else {
            panic!("the hand-over fails otherwise: {failed}");
        };
        assert!(why.contains(NAMED), "{why}");
        assert_eq!(session.stopped(), Some(why.as_str()));
        // No commit is taken from here on.
        let before = (session.view().version(), session.outstanding_bytes());
        for _ in 0..2 {
            let refused = again(&ONE).expect_err("the commit is refused");
            assert_eq!(refused, WriterError::Stopped(why.clone()));
        }
        assert_eq!(met.commit(), Err(WriterError::Stopped(why.clone())));
        // It is empty afterwards.
        assert_eq!(met.commit(), Ok(Committed::Empty));
        let after = (session.view().version(), session.outstanding_bytes());
        assert_eq!(after, before, "nothing is kept or published");
        // A transaction that wrote nothing commits nothing, as ever.
        let (txn, _) = store.begin();
        assert_eq!(txn.commit(), Ok(Committed::Empty));
        // The hand-over fails as it did.
        let failed = store.pages.hand_over(session);
        assert_eq!(failed, Err(WriterError::HandOver(why.clone())));
    }
    let refused = OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ());
    let Err(WriterError::Recover(why)) = refused.map(|_| ()) else {
        panic!("the open took the group");
    };
    assert!(why.contains(NAMED), "{why}");
}

/// A hand-over that the store did not carry out says nothing of the
/// group, and stops no session: the commits stay to be handed over,
/// the session takes the next one, and the hand-over behind it makes
/// pages of all of them.
#[test]
fn a_hand_over_that_the_store_did_not_carry_out_stops_no_session() {
    let sim = Arc::new(SimVfs::new(SimConfig::new(7)));
    sim.create_dir(Path::new(STORE)).expect("a directory");
    {
        let store = OnDisk::made_on(sim.clone(), Path::new(STORE));
        store.with_a_hosted_merk();
        store.hand_over();
        store.three_commits();
        let session = &store.session;
        let outstanding = session.outstanding_bytes();
        let before = sim.stats().faults;
        sim.add_rule(FaultRule::new(Fault::Enospc).on(OpSet::WRITES).forever());
        let failed = store.pages.hand_over(session);
        let failed = failed.expect_err("no room on the device");
        assert!(matches!(failed, WriterError::HandOver(_)), "{failed}");
        assert!(sim.stats().faults > before, "no call was failed");
        assert_eq!(session.stopped(), None);
        assert_eq!(session.outstanding_bytes(), outstanding);
        sim.clear_rules();
        let top = OnDisk::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        store
            .commit(&[above], &[])
            .expect("the next commit is taken");
        store.hand_over();
        assert_eq!(session.outstanding_bytes(), 0);
        assert!(store.in_pages(UNDER, b"e").is_some() && store.in_pages(UNDER, b"d").is_none());
        let (_, top) = store.in_pages(ROOT, b"h").expect("the host");
        assert_eq!(top.value_hash, ONE);
    }
    let store = OnDisk::opened_on(sim, Path::new(STORE), || ()).expect("an open");
    assert_eq!(store.recovered.commits, 0);
    assert!(store.in_pages(UNDER, b"e").is_some() && store.in_pages(UNDER, b"d").is_none());
}

impl OnDisk {
    /// One batch, committed by a transaction of its own that is told
    /// the hosts of `UNDER` and of `LOWER`.
    fn commit_told(
        &self,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
    ) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(LOWER, || Some(lower_host()));
        let batch = Batch {
            merks,
            subtrees,
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)?;
        txn.commit().map(|_| ())
    }

    /// The root `h` of the base Merk with the hash `hash`, as a change
    /// set of that Merk states it: with its link to `g`.
    fn top_over_g<'a>(hash: &'a [u8; 32]) -> NodePut<'a> {
        let mut top = Self::host_again(hash, &[UNDER]);
        top.left = link(b"g", &ONE);
        top
    }

    /// The node `g` under the root `h` of the base Merk, and under `g`
    /// the Merk of `LOWER` with the root `x`: one commit behind
    /// [`Self::with_a_hosted_merk`].
    fn with_a_merk_under_a_node_below_the_root(&self) {
        self.with_a_merk_of_the_type_below_the_root(&[0]);
    }

    /// [`Self::with_a_merk_under_a_node_below_the_root`], the Merk of
    /// `LOWER` entered as a tree of the type `tree_type`.
    fn with_a_merk_of_the_type_below_the_root(&self, tree_type: &[u8]) {
        let enter = [SubtreeWrite::Enter {
            subtree: LOWER,
            tree_type,
            host: Some(HostPut {
                subtree: ROOT,
                key: b"g",
                position: 0,
            }),
        }];
        let mut lower = put(b"g", &ONE, ValuePut::Value(b"a tree"), None);
        lower.hosted = Hosted::Set(&[LOWER]);
        let above = [lower, Self::top_over_g(&TWO)];
        let above = merk(ROOT, &above, &[], RootPut::Keep);
        let low = put(b"x", &ONE, ValuePut::Value(b"low"), None);
        let below = merk(
            LOWER,
            std::slice::from_ref(&low),
            &[],
            RootPut::Set(Some(b"x")),
        );
        self.commit_told(&[above, below], &enter).expect("a commit");
    }

    /// The root `x` of the Merk of `LOWER` with the hash `hash`, and
    /// nothing of the base Merk: the commit brings the host `g`, which
    /// hangs under `h`, and the record of `h` where the log has none
    /// that links `g`.
    fn lower_alone(&self, hash: &[u8; 32]) -> Result<(), WriterError> {
        let low = put(b"x", hash, ValuePut::Value(b"low"), None);
        let below = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
        self.commit_told(&[below], &[])
    }

    /// The root `h` of the base Merk stated with its link to `g`: the
    /// way to `g` is in the log behind it.
    fn way_to_g(&self, hash: &[u8; 32]) -> Result<(), WriterError> {
        let top = Self::top_over_g(hash);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        self.commit_told(&[above], &[])
    }

    fn refused(&self) -> [u64; 6] {
        let counted = self.session.counts().unlogged.each_ref();
        counted.map(|count| count.load(Relaxed))
    }

    /// The root `x` of the Merk of `LOWER` is written by a batch that
    /// is not tight: the Merk is marked as one that may hold a record
    /// which no node links.
    fn lower_written_by_a_batch_that_is_not_tight(&self) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(LOWER, || Some(lower_host()));
        let low = put(b"x", &TWO, ValuePut::Value(b"low, written"), None);
        let below = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
        let batch = Batch {
            merks: std::slice::from_ref(&below),
            ..Batch::default()
        };
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages)?;
        txn.commit().map(|_| ())
    }

    /// The tree `g` is deleted: its node goes from the base Merk and
    /// the Merk of `LOWER` is dropped. Where `before` is not empty, a
    /// batch of the same transaction states it of the subtrees first:
    /// one batch does not state a subtree anew and drop it.
    fn lower_is_dropped(&self, before: &[SubtreeWrite<'_>]) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(LOWER, || Some(lower_host()));
        let apply = |merks: &[MerkWrite<'_>], subtrees: &[SubtreeWrite<'_>]| {
            let batch = Batch {
                merks,
                subtrees,
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.map(|_| ())
        };
        if !before.is_empty() {
            apply(&[], before)?;
        }
        let top = Self::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[b"g"], RootPut::Keep);
        apply(&[above], &[SubtreeWrite::Drop { subtree: LOWER }])?;
        txn.commit().map(|_| ())
    }

    /// The tree type and the mark of each drop record in the group of
    /// the newest commit, as the bytes of the log state them.
    fn dropped_by_the_last_commit(&self) -> Vec<(u8, bool)> {
        self.said_by_the_last_commit(|entry| match entry {
            lignin_format::v2::log::Entry::Dropped(record) => {
                Some((record.tree_type, record.unlinked))
            }
            _ => None,
        })
    }

    /// What `of` reads of each entry in the group of the last commit,
    /// from the bytes of the group.
    fn said_by_the_last_commit<T>(
        &self,
        of: impl Fn(&lignin_format::v2::log::Entry<'_>) -> Option<T>,
    ) -> Vec<T> {
        let version = self.session.view().version();
        let after = CommitVersion::new(version - 1).expect("a version");
        let header = FileHeader::new(FileKind::Log, 1).expect("a header");
        let mut file = Vec::new();
        let start = LogStart { base: 0, after };
        write_file_start(&header, &start, &mut file).expect("the start of a log");
        file.extend_from_slice(&self.session.group());
        let (_, _, mut groups) = scan(&file).expect("a log");
        let (_, group) = groups.next().expect("the group of the commit");
        group.entries().filter_map(|entry| of(&entry)).collect()
    }

    /// The nodes that the group of the last commit states, each with
    /// whether it states the whole record: a change of its hashes
    /// otherwise.
    fn nodes_of_the_last_commit(&self) -> Vec<(Identity, bool)> {
        self.said_by_the_last_commit(|entry| match entry {
            lignin_format::v2::log::Entry::Record(record) => Some((record.identity, true)),
            lignin_format::v2::log::Entry::Change(change) => Some((change.identity, false)),
            _ => None,
        })
    }

    /// The tree type of the Merk of `UNDER`, as the pages under the
    /// newest view have it.
    fn tree_type_under(&self) -> Vec<u8> {
        let view = self.session.view();
        let pages = view.under().pages().expect("a view over pages");
        Base::told(&**pages, UNDER, &host());
        let entry = Base::entry(&**pages, UNDER).expect("a read of the pages");
        entry.expect("the Merk is entered").tree_type.to_vec()
    }
}

const NO_WAY: Result<(), WriterError> = Err(WriterError::Unlogged(Unlogged::NoWay));

/// A commit that states a node of a hosted Merk and writes nothing of
/// the element that hosts it brings the record of the host into its
/// group. Where the host is not the root of its Merk an open does not
/// come to it, unless a record of the log links it: the commit brings
/// the record over the host too, and the open has the commit. While
/// the log holds that record the same commit brings none. A hand-over
/// that makes pages lets the links of the log go, and so does an
/// open: the same commit behind it brings the way again. Where it
/// brings none it is refused by name, with nothing appended.
#[test]
fn a_commit_that_brings_a_host_brings_the_record_over_it_where_the_log_holds_none() {
    Last::both(a_commit_that_brings_a_host_brings_the_record_over_it);
}

fn a_commit_that_brings_a_host_brings_the_record_over_it(last: Last) {
    let dir = tempfile::tempdir().expect("a directory");
    let in_the_log = {
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_merk_under_a_node_below_the_root();
        store.hand_over();
        let session = &store.session;
        let ties = || session.counts().ties.load(Relaxed);
        let before = (
            session.view().version(),
            session.outstanding_bytes(),
            ties(),
        );
        assert_eq!(store.without_the_way(|| store.lower_alone(&TWO)), NO_WAY);
        let after = (session.view().version(), session.outstanding_bytes());
        assert_eq!(after, (before.0, before.1), "nothing is kept or published");
        assert_eq!(ties(), before.2 + 1, "the commit brought the host");
        let expected = Unlogged::ALL.map(|known| u64::from(known == Unlogged::NoWay));
        assert_eq!(store.refused(), expected);
        // The host `g` hangs under the root `h` of the base Merk: the
        // commit brings `h`.
        store.lower_alone(&TWO).expect("the commit brings the way");
        assert_eq!(store.ways(), [1, 1]);
        // The log holds the record over the host: by the commit that
        // brought it, and by one that states it.
        store.lower_alone(&ONE).expect("the way is in the log");
        store.way_to_g(&ONE).expect("the root over the host");
        // With the session kept the way is in the log still. Behind
        // an open the pages hold it and no group does: the session
        // that is opened brings it again, as its first, and has
        // refused nothing.
        let store = store.for_the_last_step(dir.path(), last);
        let session = &store.session;
        let (expected, in_the_log) = match last {
            Last::Kept => (expected, 4),
            Last::Opened => ([0; 6], 1),
        };
        store.lower_alone(&TWO).expect("the commit is taken");
        assert_eq!(store.ways(), [1, 1]);
        assert_eq!(store.refused(), expected);
        let tried = store.pages.would_recover(session);
        tried.expect("the open would make of the log what the hand-over makes");
        in_the_log
    };
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, in_the_log);
    let lower = |store: &OnDisk| {
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        Base::told(&**pages, LOWER, &lower_host());
        let found = Base::find(&**pages, LOWER, b"x").expect("a read of the pages");
        found.expect("the root of the Merk under g").1.value_hash
    };
    assert_eq!(lower(&store), TWO);
    // The pages are what an open goes on from: the way is in no group
    // behind them.
    assert_eq!(store.without_the_way(|| store.lower_alone(&ONE)), NO_WAY);
    store.lower_alone(&ONE).expect("the commit brings the way");
    assert_eq!(store.ways(), [1, 1]);
    store.hand_over();
    assert_eq!(lower(&store), ONE);
    assert_eq!(store.without_the_way(|| store.lower_alone(&TWO)), NO_WAY);
    store.lower_alone(&TWO).expect("the commit brings the way");
    assert_eq!(store.ways(), [2, 2]);
    let tried = store.pages.would_recover(&store.session);
    tried.expect("the open would make of the log what the hand-over makes");
}

/// The links of the log are those of the commits whose groups are in
/// it. A commit that is refused and one whose group the log did not
/// take leave none: the commit that needs the way behind them finds
/// none in the log, as before them.
#[test]
fn the_links_of_a_commit_are_taken_only_where_its_group_is_appended() {
    let sim = Arc::new(SimVfs::new(SimConfig::new(7)));
    sim.create_dir(Path::new(STORE)).expect("a directory");
    let store = OnDisk::made_on(sim.clone(), Path::new(STORE));
    store.with_a_hosted_merk();
    store.with_a_merk_under_a_node_below_the_root();
    store.hand_over();
    let session = &store.session;
    // A commit that states the way and clears a subtree is refused.
    let node = put(b"n", &ONE, ValuePut::Value(b"anew"), None);
    let cleared = merk(
        UNDER,
        std::slice::from_ref(&node),
        &[],
        RootPut::Set(Some(b"n")),
    );
    let top = OnDisk::top_over_g(&ONE);
    let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
    let refused = store.commit_told(&[above, cleared], &[SubtreeWrite::Clear { subtree: UNDER }]);
    assert_eq!(refused, Err(WriterError::Unlogged(Unlogged::Rows)));
    assert_eq!(store.without_the_way(|| store.lower_alone(&TWO)), NO_WAY);
    // A commit that states the way, and whose group the log does not
    // take.
    let before = (session.view().version(), sim.stats().faults);
    sim.add_rule(FaultRule::new(Fault::Enospc).on(OpSet::WRITES).forever());
    let failed = store.way_to_g(&ONE).expect_err("no room on the device");
    assert!(matches!(failed, WriterError::Log(_)), "{failed}");
    assert!(sim.stats().faults > before.1, "no call was failed");
    // A commit that brings the way, and whose group the log does not
    // take: it is counted as none that brought one.
    let failed = store.lower_alone(&TWO).expect_err("no room on the device");
    assert!(matches!(failed, WriterError::Log(_)), "{failed}");
    assert_eq!(store.ways(), [0, 0]);
    sim.clear_rules();
    assert_eq!(session.view().version(), before.0);
    assert_eq!(store.without_the_way(|| store.lower_alone(&TWO)), NO_WAY);
    // The same commit appended: its links are of the log.
    store.way_to_g(&ONE).expect("the root over the host");
    store.lower_alone(&TWO).expect("the way is in the log");
    assert_eq!(store.ways(), [0, 0]);
    let tried = store.pages.would_recover(session);
    tried.expect("the open would make of the log what the hand-over makes");
}

/// The links of the log are let go where a hand-over makes pages, and
/// not where one begins: a hand-over that the store did not carry out
/// leaves the groups in the log and their links with the session, and
/// the commit that needs the way behind it brings none. Behind the
/// hand-over that makes pages the log holds no way.
#[test]
fn the_links_of_the_log_are_let_go_where_a_hand_over_makes_pages_and_not_where_one_fails() {
    let sim = Arc::new(SimVfs::new(SimConfig::new(7)));
    sim.create_dir(Path::new(STORE)).expect("a directory");
    {
        let store = OnDisk::made_on(sim.clone(), Path::new(STORE));
        store.with_a_hosted_merk();
        store.with_a_merk_under_a_node_below_the_root();
        store.hand_over();
        let session = &store.session;
        store.way_to_g(&ONE).expect("the root over the host");
        let before = sim.stats().faults;
        sim.add_rule(FaultRule::new(Fault::Enospc).on(OpSet::WRITES).forever());
        let failed = store.pages.hand_over(session);
        let failed = failed.expect_err("no room on the device");
        assert!(matches!(failed, WriterError::HandOver(_)), "{failed}");
        assert!(sim.stats().faults > before, "no call was failed");
        sim.clear_rules();
        assert_eq!(session.stopped(), None);
        store
            .lower_alone(&TWO)
            .expect("the way is in the log still");
        assert_eq!(store.ways(), [0, 0]);
        let tried = store.pages.would_recover(session);
        tried.expect("the open would make of the log what the hand-over makes");
        store.hand_over();
        assert_eq!(store.without_the_way(|| store.lower_alone(&ONE)), NO_WAY);
    }
    let store = OnDisk::opened_on(sim, Path::new(STORE), || ()).expect("an open");
    assert_eq!(store.recovered.commits, 0);
}

/// The session keeps a link that a later record of the log took back.
/// No change set of a Merk uses such a link: a record that lets go of
/// a child is stated with the child removed or with the record that
/// links it from then on. Batches made by hand do: the root of the
/// Merk is stated with its link, then without it and with the child
/// left where it is, then the child alone. The last commit is taken,
/// and the dry run names it.
#[test]
fn a_link_that_a_later_record_of_the_log_took_back_is_found_by_the_dry_run() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let top = |hash: &'static [u8; 32], linked: bool| {
        let mut top = put(b"m", hash, ValuePut::Value(b"top"), None);
        if linked {
            top.left = link(b"c", &ONE);
        }
        let host = OnDisk::host_again(hash, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&host), &[], RootPut::Keep);
        let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
        store.commit(&[above, below], &[])
    };
    top(&TWO, true).expect("the root with its link");
    top(&ONE, false).expect("the root without it, and the child left");
    let child = put(b"c", &TWO, ValuePut::Value(b"child"), None);
    let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
    store
        .commit(&[below], &[])
        .expect("the child alone is taken");
    assert_eq!(store.refused(), [0; 6]);
    let tried = store.pages.would_recover(&store.session);
    let why = match &tried {
        Err(WriterError::HandOver(why) | WriterError::Recover(why)) => why,
        other => panic!("the dry run: {other:?}"),
    };
    assert!(why.contains("is reached from no root"), "{why}");
}

/// A subtree that the root `x` of the Merk of `LOWER` hosts.
const MID: Subtree = Subtree::new([10; 32]);
/// A subtree that the root `y` of the Merk of `MID` hosts.
const DEEP: Subtree = Subtree::new([11; 32]);

fn mid_host() -> HostName {
    HostName {
        subtree: LOWER,
        key: b"x"[..].into(),
        position: 0,
    }
}

fn deep_host() -> HostName {
    HostName {
        subtree: MID,
        key: b"y"[..].into(),
        position: 0,
    }
}

/// A subtree that the node `w` of the Merk of `MID` hosts: a node
/// that hangs under the root `y` of that Merk.
const SIDE: Subtree = Subtree::new([12; 32]);

fn side_host() -> HostName {
    HostName {
        subtree: MID,
        key: b"w"[..].into(),
        position: 0,
    }
}

impl OnDisk {
    /// One batch, committed by a transaction of its own that is told
    /// the host of every subtree of these tests.
    fn commit_deep(
        &self,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
    ) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(LOWER, || Some(lower_host()));
        txn.tell_host(MID, || Some(mid_host()));
        txn.tell_host(DEEP, || Some(deep_host()));
        txn.tell_host(SIDE, || Some(side_host()));
        let batch = Batch {
            merks,
            subtrees,
            ..Batch::default()
        };
        txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)?;
        txn.commit().map(|_| ())
    }

    /// The change set of the base Merk that goes with a write below
    /// `g`: `g` with the hash `hash`, and the root `h` over it.
    fn way_down<'a>(hash: &'a [u8; 32], nodes: &'a mut Vec<NodePut<'a>>) -> MerkWrite<'a> {
        let mut lower = put(b"g", hash, ValuePut::Value(b"a tree"), None);
        lower.hosted = Hosted::Set(&[LOWER]);
        nodes.extend([lower, Self::top_over_g(hash)]);
        merk(ROOT, nodes, &[], RootPut::Keep)
    }

    /// Under the root `x` of the Merk of `LOWER` the Merk of `MID` with
    /// the root `y` and its left child `w`; under `y` the Merk of
    /// `DEEP` with the root `p`, and under `w` the Merk of `SIDE` with
    /// the root `v`: one commit behind
    /// [`Self::with_a_merk_under_a_node_below_the_root`].
    fn with_two_merks_below_the_lower_one(&self) {
        let enter = [
            SubtreeWrite::Enter {
                subtree: MID,
                tree_type: &[0],
                host: Some(HostPut {
                    subtree: LOWER,
                    key: b"x",
                    position: 0,
                }),
            },
            SubtreeWrite::Enter {
                subtree: DEEP,
                tree_type: &[0],
                host: Some(HostPut {
                    subtree: MID,
                    key: b"y",
                    position: 0,
                }),
            },
            SubtreeWrite::Enter {
                subtree: SIDE,
                tree_type: &[0],
                host: Some(HostPut {
                    subtree: MID,
                    key: b"w",
                    position: 0,
                }),
            },
        ];
        let mut above = Vec::new();
        let above = Self::way_down(&ONE, &mut above);
        let mut low = put(b"x", &TWO, ValuePut::Value(b"a tree"), None);
        low.hosted = Hosted::Set(&[MID]);
        let lower = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
        let mut middle = put(b"y", &ONE, ValuePut::Value(b"a tree"), None);
        middle.hosted = Hosted::Set(&[DEEP]);
        middle.left = link(b"w", &ONE);
        let mut beside = put(b"w", &ONE, ValuePut::Value(b"a tree"), None);
        beside.hosted = Hosted::Set(&[SIDE]);
        let mid = [middle, beside];
        let mid = merk(MID, &mid, &[], RootPut::Set(Some(b"y")));
        let deepest = put(b"p", &ONE, ValuePut::Value(b"deep"), None);
        let deep = merk(
            DEEP,
            std::slice::from_ref(&deepest),
            &[],
            RootPut::Set(Some(b"p")),
        );
        let aside = put(b"v", &ONE, ValuePut::Value(b"aside"), None);
        let side = merk(
            SIDE,
            std::slice::from_ref(&aside),
            &[],
            RootPut::Set(Some(b"v")),
        );
        self.commit_deep(&[above, lower, mid, deep, side], &enter)
            .expect("a commit");
    }

    /// A node `q` is made the root of the Merk of `DEEP`, over `p`, and
    /// the elements over it are written by their values, each hosting
    /// what its page says: `y`, `x`, `g` and `h`.
    fn root_of_the_deepest_moves(&self) -> Result<(), WriterError> {
        let mut above = Vec::new();
        let above = Self::way_down(&TWO, &mut above);
        let low = put(b"x", &ONE, ValuePut::Value(b"a tree, written"), None);
        let lower = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
        let mut middle = put(b"y", &TWO, ValuePut::Value(b"a tree, written"), None);
        middle.left = link(b"w", &ONE);
        let mid = merk(MID, std::slice::from_ref(&middle), &[], RootPut::Keep);
        let mut top = put(b"q", &ONE, ValuePut::Value(b"deeper"), None);
        top.left = link(b"p", &ONE);
        let deep = merk(
            DEEP,
            std::slice::from_ref(&top),
            &[],
            RootPut::Set(Some(b"q")),
        );
        self.commit_deep(&[above, lower, mid, deep], &[])
    }

    /// The node `c` of the Merk of `UNDER` is written by a batch that
    /// is not tight: the Merk is marked as one that may hold a record
    /// which no node links, and the commit states the mark in the whole
    /// record of the host.
    fn written_by_a_batch_that_is_not_tight(&self) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        let child = put(b"c", &TWO, ValuePut::Value(b"child, written"), None);
        let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
        let batch = Batch {
            merks: std::slice::from_ref(&below),
            ..Batch::default()
        };
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages)?;
        txn.commit().map(|_| ())
    }

    /// The tree `g` is deleted: its node goes from the base Merk and
    /// the Merk of `LOWER` is dropped, with what lies below it.
    fn tree_above_is_deleted(&self) -> Result<(), WriterError> {
        let drop = [SubtreeWrite::Drop { subtree: LOWER }];
        let top = Self::host_again(&ONE, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[b"g"], RootPut::Keep);
        self.commit_deep(&[above], &drop)
    }
}

/// What a walk of the pages of a store finds: how many nodes from
/// the root of the base Merk, and how many from the root of each drop
/// record, in the order of the records.
#[derive(Debug, PartialEq, Eq)]
struct Walked {
    live: u64,
    dropped: Vec<u64>,
}

impl OnDisk {
    /// The tree `w` is deleted: its node goes from under the root `y`
    /// of the Merk of `MID`, which keeps its root, and the Merk of
    /// `SIDE` is dropped. The elements over it are written by their
    /// values, each hosting what its page says.
    fn tree_below_is_deleted(&self) -> Result<(), WriterError> {
        let drop = [SubtreeWrite::Drop { subtree: SIDE }];
        let mut above = Vec::new();
        let above = Self::way_down(&TWO, &mut above);
        let low = put(b"x", &ONE, ValuePut::Value(b"a tree, written"), None);
        let lower = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
        let middle = put(b"y", &TWO, ValuePut::Value(b"a tree, written"), None);
        let mid = merk(MID, std::slice::from_ref(&middle), &[b"w"], RootPut::Keep);
        self.commit_deep(&[above, lower, mid], &drop)
    }

    /// The store of these tests behind its hand-over, and `history`
    /// behind that: the commits are in the log, and no pages are made
    /// of them.
    fn with_commits_over_two_merks(dir: &Path, history: impl Fn(&Self)) -> Self {
        let store = Self::made(dir);
        store.with_a_hosted_merk();
        store.with_a_merk_under_a_node_below_the_root();
        store.with_two_merks_below_the_lower_one();
        store.hand_over();
        history(&store);
        store
    }

    /// What a reader has of the trees that stand: the nodes `h` and
    /// `g` of the base Merk and the nodes of the Merk of `UNDER`.
    fn standing(&self) -> Vec<String> {
        let mut said = self.state();
        let lower = self.in_pages(ROOT, b"g");
        said.push(format!("{:?}", lower.map(|(identity, _)| identity)));
        said
    }

    /// Walks the pages of the store from the root of the base Merk and
    /// from the root of every drop record, and holds them to what
    /// whoever takes a drop relies on: every link leads to a record,
    /// no node and no Merk is reached twice, and neither a page nor a
    /// record of a page is one that no walk comes to.
    fn walked(&self) -> Walked {
        let view = self.pages.store().view();
        let flat_root = view.table().head().flat_root.expect("a flat tree");
        let mut walk = Walk::new(&view);
        // Each root with whether a drop record names it.
        let mut roots: Vec<(bool, NodePlace, bool)> = Vec::new();
        let rows = walk.flat(flat_root, &mut |key, value| match Row::of(key) {
            Ok(Row::Namespace { .. }) => {
                let entry = NamespaceEntry::read(value).expect("the entry of a namespace");
                let merk = entry.unhosted.and_then(|merk| Some((merk.root?, merk)));
                roots.extend(merk.map(|(root, merk)| (false, root, merk.own_value_pages)));
            }
            Ok(Row::Drop { .. }) => {
                let merk = Dropped::read(value).expect("a drop record").merk;
                roots.extend(merk.root.map(|root| (true, root, merk.own_value_pages)));
            }
            _ => {}
        });
        rows.expect("the flat tree is walked");
        let mut passed = std::collections::HashSet::new();
        let mut walked = Walked {
            live: 0,
            dropped: Vec::new(),
        };
        for (dropped, root, own) in roots {
            let mut nodes = 0;
            let merks = walk.merk(root, own, &mut |seen| {
                nodes += 1;
                passed.insert(seen.place);
            });
            merks.expect("every link leads to a record, and no node is reached twice");
            match dropped {
                true => walked.dropped.push(nodes),
                false => walked.live += nodes,
            }
        }
        assert_eq!(walk.unnamed_values(), 0, "values that no record names");
        let lost = walk.lost(view.numbers());
        assert_eq!(lost, Vec::new(), "pages that no walk comes to");
        for (page, kind) in walk.reached() {
            if *kind != PageKind::Spine {
                continue;
            }
            let image = view.page(*page).expect("a page");
            let spine = SpinePage::from_opened(&image).expect("a spine page");
            for record in spine.nodes() {
                let (slot, node) = record.expect("a record");
                assert!(
                    passed.contains(&NodePlace::new(*page, slot)),
                    "the record of the node {} lies in the pages, and neither the trees that \
                     stand nor a drop record comes to it",
                    node.identity
                );
            }
        }
        walked
    }
}

/// The two stores of one history behind a hand-over: one that makes
/// pages of its commits by a hand-over, and one that is cut off with
/// them in its log and opened. A hand-over makes its pages as an open
/// makes them, so both read the same of the trees that stand, and the
/// pages of both are walked ([`OnDisk::walked`]): what each has from
/// the base Merk and from each drop record. The dry run of the open,
/// which holds the log to what the views of the session make of the
/// commits, passes behind the history with `spared` left out as lying
/// under a drop.
///
/// The history is `before` and then `last_step`, which finds the store
/// as `last` says. Where the store is opened before the last step the
/// commits before it are pages by then: the session that takes the
/// last step has no view of them, and the log behind it holds the
/// last commit alone.
fn handed_over_and_opened(
    last: Last,
    (before, last_step): (Step<'_>, Step<'_>),
    spared: [u64; 2],
) -> (Walked, Walked) {
    let made = |dir: &Path| {
        let store = OnDisk::with_commits_over_two_merks(dir, before);
        let store = store.for_the_last_step(dir, last);
        last_step(&store);
        store
    };
    let dir = tempfile::tempdir().expect("a directory");
    let store = made(dir.path());
    let tried = store.pages.would_recover(&store.session);
    tried.expect("the open would make of the log what the hand-over makes");
    assert_eq!(store.pages.spared_under_a_drop(), spared);
    assert_eq!(store.refused(), [0; 6]);
    store.hand_over();
    let (read, handed) = (store.standing(), store.walked());
    let dir = tempfile::tempdir().expect("a directory");
    drop(made(dir.path()));
    let store = OnDisk::again(dir.path());
    let commits = match last {
        Last::Kept => 2,
        Last::Opened => 1,
    };
    assert_eq!(store.recovered.commits, commits);
    assert_eq!(store.standing(), read);
    (handed, store.walked())
}

/// The dry run of an open holds the log to the views of the session
/// in everything that a group gives the maker. Three commits write
/// whole records with links into five Merks: one by a batch that is
/// not tight, which marks its Merk; one moves the root of a Merk; one
/// removes a node and drops a tree. Stated as they are, the dry run
/// holds. Then each commits with one thing of its group stated
/// otherwise, twenty-three things: the counter, the Merk of a node, a
/// removal; of a record the key, the place, a link, and of a link's
/// child the key, the heights, the hash and the aggregate, the
/// feature, the hash of the value and the value; the mark of a hosted
/// Merk; the tree type, the columns and the mark of a drop record;
/// and six places of a node that the group does not state, four of a
/// link's child and two of the root of a hosted Merk. Fourteen are
/// named in every build, each by the commit or by the dry run and in
/// the words that are held here. The three of a drop record are named
/// by the commit of a build with debug assertions; without them the
/// columns are named by the dry run, and the tree type and the mark
/// by nothing in this history. The six places are named by nothing
/// here. What is named by nothing is held too.
#[test]
fn a_commit_that_states_one_thing_otherwise_is_named_by_the_dry_run_of_the_open() {
    let said_by = |panic: Box<dyn std::any::Any + Send>| {
        let why = (panic.downcast_ref::<String>().cloned())
            .or_else(|| panic.downcast_ref::<&str>().map(|why| (*why).to_owned()));
        why.unwrap_or_default()
    };
    // Who names it: the commit, which is refused, or which reads back
    // in a debug build what it encoded; the dry run of the open behind
    // the commits; or the hand-over, which holds in a debug build that
    // a reader has behind it what it had before.
    let named = |said: Option<Said>| -> Option<(&'static str, String)> {
        let dir = tempfile::tempdir().expect("a directory");
        let refused = std::cell::RefCell::new(None);
        let history = |store: &OnDisk| {
            plant(said.map(Planted::SaidOtherwiseToTheLog));
            let committed = catch_unwind(AssertUnwindSafe(|| {
                let marked = store.written_by_a_batch_that_is_not_tight();
                let moved = marked.and_then(|()| store.root_of_the_deepest_moves());
                moved.and_then(|()| store.tree_below_is_deleted())
            }));
            plant(None);
            *refused.borrow_mut() = match committed {
                Ok(committed) => committed.err().map(|why| ("the commit", why.to_string())),
                Err(panic) => Some(("an assertion of the commit", said_by(panic))),
            };
        };
        let store = OnDisk::with_commits_over_two_merks(dir.path(), history);
        if let Some(named) = refused.take() {
            return Some(named);
        }
        assert_eq!(store.refused(), [0; 6], "{said:?}");
        let tried = catch_unwind(AssertUnwindSafe(|| {
            store.pages.would_recover(&store.session)
        }));
        match tried {
            Ok(Ok(())) => {}
            Ok(Err(WriterError::Recover(why) | WriterError::HandOver(why))) => {
                return Some(("the dry run", why));
            }
            Ok(Err(other)) => panic!("{said:?}: the dry run fails otherwise: {other}"),
            Err(panic) => return Some(("an assertion of the dry run", said_by(panic))),
        }
        let handed = catch_unwind(AssertUnwindSafe(|| store.hand_over()));
        Some(("the hand-over", said_by(handed.err()?)))
    };
    assert_eq!(named(None), None, "the commits as they are");
    // Who names each, and by what words. A row that names a root is
    // read back by the commit of a debug build; in a build without
    // debug assertions the columns of a drop record are named where
    // they read as a clear, and its tree type and its mark by nothing
    // in this history.
    let by_the_dry_run = "the dry run";
    let read_back = "states the rows that name a root otherwise";
    let of_a_row =
        |said: Said, without: Option<(&'static str, &'static str)>| match cfg!(debug_assertions) {
            true => Some((said, "an assertion of the commit", read_back)),
            false => without.map(|(by, words)| (said, by, words)),
        };
    let rows = [
        of_a_row(Said::RowTreeType, None),
        of_a_row(
            Said::RowColumns,
            Some((by_the_dry_run, "it clears a subtree")),
        ),
        of_a_row(Said::RowMark, None),
    ];
    let mut namers = vec![
        (Said::Counter, by_the_dry_run, "the identity counter"),
        (Said::MerkOfNodes, by_the_dry_run, "as a node of two Merks"),
        (Said::Removal, by_the_dry_run, "is gone for the views"),
        (Said::Key, by_the_dry_run, "has the key"),
        (
            Said::Place,
            "the commit",
            "no record of its group names the Merk",
        ),
        (Said::Link, by_the_dry_run, "is reached from no root"),
        (Said::ChildKey, by_the_dry_run, "has the left link"),
        (Said::ChildHeights, by_the_dry_run, "has the left link"),
        (Said::ChildHash, by_the_dry_run, "has the left link"),
        (Said::ChildAggregate, by_the_dry_run, "has the left link"),
        (Said::Feature, by_the_dry_run, "has the feature"),
        (Said::ValueHash, by_the_dry_run, "has the hash of its value"),
        (Said::Value, by_the_dry_run, "has the value"),
        (
            Said::MerkMark,
            by_the_dry_run,
            "names it in the log with no mark",
        ),
    ];
    namers.extend(rows.into_iter().flatten());
    let mut unnamed = Vec::new();
    for said in Said::ALL {
        let Some((by, why)) = named(Some(said)) else {
            unnamed.push(said);
            continue;
        };
        println!("{said:?}: {by}: {why}");
        let namer = namers.iter().find(|(of, ..)| *of == said);
        let (_, namer, words) = namer.unwrap_or_else(|| panic!("{said:?} is named: {by}: {why}"));
        assert_eq!(by, *namer, "{said:?}: {why}");
        assert!(why.contains(words), "{said:?}: {why}");
    }
    // What nothing names here. An open goes by the place that the log
    // states of a child or of a root only where the group does not
    // state that node and the last hand-over gave it no place: in
    // these stores of one page each node has its entry or a place from
    // the last hand-over, and a store of many pages holds those places
    // to their nodes in a test of its own. The tree type and the mark
    // of a drop record are read from the log by both sides of the dry
    // run, and the views say nothing of a Merk that stands no more.
    let places = [
        Said::ChildPlace,
        Said::ChildPlaceOfNothing,
        Said::ChildPlaceOfTheSibling,
        Said::ChildPlaceOfAnother,
        Said::RootPlaceOfNothing,
        Said::RootPlaceOfAnother,
    ];
    let unseen = match cfg!(debug_assertions) {
        true => places.to_vec(),
        false => [&places[..], &[Said::RowTreeType, Said::RowMark]].concat(),
    };
    assert_eq!(unnamed, unseen, "stated otherwise, and not named");
    // The tree type and the mark of a drop record are named in every
    // build by the test that reads the log against what it made
    // itself: by the commit's own reading where it is built with debug
    // assertions, and else by what the log states.
    for said in [Said::RowTreeType, Said::RowMark] {
        plant(Some(Planted::SaidOtherwiseToTheLog(said)));
        let read = catch_unwind(AssertUnwindSafe(|| drop_records_as_made(Last::Kept)));
        plant(None);
        let asserts = cfg!(debug_assertions);
        match read {
            Err(panic) if asserts => {
                assert!(said_by(panic).contains(read_back), "{said:?}");
            }
            Ok(read) if !asserts => {
                let why = read.expect_err("the drop record is stated otherwise");
                assert!(why.contains("the drop record states"), "{said:?}: {why}");
            }
            Err(panic) => panic!(
                "{said:?}: a build with no debug assertions read its group back: {}",
                said_by(panic)
            ),
            Ok(read) => panic!("{said:?}: the commit did not read its group back: {read:?}"),
        }
    }
}

/// The nodes of a Merk of many pages: the key of each, a value that
/// lies outside its record, and the hash that a link states of it,
/// one of its own for each node as the hashes of a Merk are.
struct Many {
    keys: Vec<Vec<u8>>,
    values: Vec<Vec<u8>>,
    hashes: Vec<[u8; 32]>,
}

impl Many {
    const NODES: usize = 240;

    fn new() -> Self {
        let nodes = 0..Self::NODES;
        Self {
            keys: (nodes.clone())
                .map(|at| format!("k{at:03}").into_bytes())
                .collect(),
            values: nodes.clone().map(|at| vec![at as u8; 300]).collect(),
            hashes: nodes.map(|at| [at as u8; 32]).collect(),
        }
    }

    /// The key `key` among the keys, with its place there.
    fn key_of(&self, key: &[u8]) -> (usize, &[u8]) {
        let at = self.keys.iter().position(|known| known == key);
        let at = at.expect("a key of the Merk");
        (at, &self.keys[at])
    }

    /// The link `named` of a record of the pages, as a write states
    /// it again.
    fn link(&self, named: &Option<lignin_tree::layer::Link>) -> Option<crate::txn::LinkPut<'_>> {
        let named = named.as_ref()?;
        let (at, key) = self.key_of(named.key.as_slice());
        link(key, &self.hashes[at]).map(|mut link| {
            link.heights = named.side.heights;
            link
        })
    }

    /// Every node of the Merk is found by its key in the pages under
    /// `store`, with the hash of its value: the one that `written`
    /// gave the node it wrote, where the pages hold that commit, under
    /// the key of that node, and the one that the Merk was made with
    /// under every other key. A walk of the pages comes to each node
    /// once.
    fn is_held_by(&self, store: &OnDisk, written: Option<Written>) {
        let record = |key: &Vec<u8>| {
            store
                .in_pages(UNDER, key)
                .expect("the node under the key")
                .1
        };
        let records: Vec<_> = self.keys.iter().map(record).collect();
        let links = records
            .iter()
            .flat_map(|record| [&record.left, &record.right]);
        let linked: Vec<&[u8]> = links.flatten().map(|link| link.key.as_slice()).collect();
        let mut roots = (records.iter()).filter(|record| !linked.contains(&record.key.as_slice()));
        let root = roots.next().expect("the root");
        assert!(roots.next().is_none(), "one node is linked by no other");
        let written: Option<&[u8]> = match written {
            Some(Written::RootWithAValue) => Some(root.key.as_slice()),
            Some(Written::ChildByItsHash) => {
                Some(root.right.as_ref().expect("a child").key.as_slice())
            }
            Some(Written::Host) | None => None,
        };
        for (key, record) in self.keys.iter().zip(&records) {
            assert_eq!(*record.key.as_slice(), key[..]);
            let hash = match written == Some(&key[..]) {
                true => TWO,
                false => ONE,
            };
            assert_eq!(record.value_hash, hash, "the key {key:?}");
        }
        let walked = store.walked();
        assert_eq!(
            (walked.live, walked.dropped.len()),
            (Self::NODES as u64 + 1, 0)
        );
    }
}

/// What the commit behind the pages of [`OnDisk::of_many_pages`]
/// writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    /// The root of the Merk with another value and its two links: the
    /// lay-out of its pages walks the Merk for the place of the value.
    RootWithAValue,
    /// The right child of the root by the hash of its value alone. The
    /// commit brings the root, whole and with its value kept: the
    /// lay-out reads the page of the root and of the right child, and
    /// has no reason of its own to read the page of the left child.
    ChildByItsHash,
    /// The node that hosts the Merk, with another value: its record is
    /// stated whole, and names the root of the Merk with the root's
    /// place.
    Host,
}

/// The places that a group states otherwise, each with the commit that
/// states it: the place of a child of the root as one that holds
/// nothing, as the place of the other child, which lies in the page of
/// the root, and as one that holds another node of the Merk in a page
/// that nothing else of the group names; and the place of the root of
/// the Merk in the record of its host.
const PLACES_OTHERWISE: [(Said, Written); 8] = [
    (Said::ChildPlaceOfNothing, Written::RootWithAValue),
    (Said::ChildPlaceOfTheSibling, Written::RootWithAValue),
    (Said::ChildPlaceOfAnother, Written::RootWithAValue),
    (Said::ChildPlaceOfNothing, Written::ChildByItsHash),
    (Said::ChildPlaceOfTheSibling, Written::ChildByItsHash),
    (Said::ChildPlaceOfAnother, Written::ChildByItsHash),
    (Said::RootPlaceOfNothing, Written::Host),
    (Said::RootPlaceOfAnother, Written::Host),
];

const NO_RECORD: &str = "has no record at";

/// A record of the log names a node that its group does not state by
/// the node's identity and the place of its record in the pages. An
/// open makes pages of the group that link that place, so the place
/// has to hold the node's record: where it holds nothing, or the
/// record of another node, the open is refused by name and the log
/// stays, whether or not the lay-out had another reason to read the
/// page of that place. The dry run of the open names the commit the
/// same way.
#[test]
fn a_place_that_the_log_states_of_a_node_otherwise_is_refused_by_each_open_by_name() {
    let many = Many::new();
    for (said, written) in PLACES_OTHERWISE {
        let named = format!("{said:?} in {written:?}");
        let dir = tempfile::tempdir().expect("a directory");
        {
            let kept = (written, Last::Kept);
            let store = OnDisk::of_many_pages(dir.path(), &many, kept, Some(said));
            let tried = store.pages.would_recover(&store.session);
            let (Err(WriterError::Recover(why)) | Err(WriterError::HandOver(why))) = &tried else {
                panic!("{named}: the dry run of the open: {tried:?}");
            };
            assert!(why.contains(NO_RECORD), "{named}: {why}");
        }
        for open in 0..2 {
            let refused = OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ());
            let Err(WriterError::Recover(why)) = refused.map(|_| ()) else {
                panic!("{named}: the open {open} took the group");
            };
            assert!(why.contains(NO_RECORD), "{named}: the open {open}: {why}");
        }
    }
}

/// The hand-over of a session whose commits go to a log makes its
/// pages as an open does, of the bytes of the log: a place that the
/// log states of a node otherwise fails it by the same name. No pages
/// are made, so every node is found as before, and the session takes
/// no commit from then on. The open of that store is refused too.
#[test]
fn a_place_that_the_log_states_of_a_node_otherwise_fails_the_hand_over_by_name() {
    let many = Many::new();
    for (said, written) in PLACES_OTHERWISE {
        let named = format!("{said:?} in {written:?}");
        let dir = tempfile::tempdir().expect("a directory");
        {
            let kept = (written, Last::Kept);
            let store = OnDisk::of_many_pages(dir.path(), &many, kept, Some(said));
            let handed = store.pages.hand_over(&store.session);
            let Err(WriterError::HandOver(why)) = &handed else {
                panic!("{named}: the hand-over: {handed:?}");
            };
            assert!(why.contains(NO_RECORD), "{named}: {why}");
            let stopped = store.session.stopped();
            assert!(
                stopped.is_some_and(|why| why.contains(NO_RECORD)),
                "{named}"
            );
            many.is_held_by(&store, None);
        }
        let refused = OnDisk::opened_on(Arc::new(StdVfs), dir.path(), || ());
        let Err(WriterError::Recover(why)) = refused.map(|_| ()) else {
            panic!("{named}: the open took the group");
        };
        assert!(why.contains(NO_RECORD), "{named}: {why}");
    }
}

/// A group that states the places as the pages have them is taken, and
/// no page is read for a place: each node that a record of the group
/// names and that the group does not state was named at its place
/// before, by a record that the group states again, or lies in a page
/// that is read for another record. The store that is cut off behind
/// the commit opens with every node.
#[test]
fn a_group_that_states_the_places_as_the_pages_have_them_has_no_page_read_for_a_place() {
    Last::both(a_group_that_states_the_places_as_they_are_is_taken);
}

fn a_group_that_states_the_places_as_they_are_is_taken(last: Last) {
    let many = Many::new();
    let cases = [
        Written::RootWithAValue,
        Written::ChildByItsHash,
        Written::Host,
    ];
    for written in cases {
        let written_so = (written, last);
        let dir = tempfile::tempdir().expect("a directory");
        {
            let store = OnDisk::of_many_pages(dir.path(), &many, written_so, None);
            // The dry run makes no pages, and counts nothing.
            let before = store.pages.places_held();
            let tried = store.pages.would_recover(&store.session);
            tried.unwrap_or_else(|error| panic!("{written:?}: the dry run: {error}"));
            assert_eq!(store.pages.places_held(), before, "{written:?}");
            store.hand_over();
            let held = store.pages.places_held();
            assert_eq!(
                held[1], before[1],
                "{written:?}: a page was read for a place"
            );
            assert!(
                held[0] > before[0],
                "{written:?}: {held:?} behind {before:?}"
            );
            many.is_held_by(&store, Some(written));
        }
        let dir = tempfile::tempdir().expect("a directory");
        drop(OnDisk::of_many_pages(dir.path(), &many, written_so, None));
        let store = OnDisk::again(dir.path());
        assert_eq!(store.recovered.commits, 1, "{written:?}");
        assert_eq!(store.pages.places_held()[1], 0, "{written:?}");
        many.is_held_by(&store, Some(written));
    }
}

/// Every drop record of the log against what this function made
/// itself, or the first that states another tree type or another mark
/// than the Merk was made with. A Merk is entered as a tree of one
/// type or another, in the pages or in the log alone; it is marked as
/// one that may hold a record which no node links by a commit of the
/// same log, or by one that a hand-over made pages of, or by one of a
/// session before, so that the pages alone hold the mark and no view
/// of the session that drops the Merk does, or not at all; it is
/// stated anew as a tree of another type by the commit before its
/// drop, or by a batch before the drop in the commit that drops it,
/// or not at all. Then its tree is deleted, and the drop record is
/// read from the bytes of the group. The delete finds the store as
/// `last` says.
fn drop_records_as_made(last: Last) -> Result<(), String> {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Marked {
        No,
        InTheLog,
        InThePages,
        InThePagesAlone,
    }
    #[derive(Clone, Copy, Debug)]
    enum Anew {
        No,
        Before(&'static [u8]),
        With(&'static [u8]),
    }
    type Case = (&'static [u8], bool, Marked, Anew);
    let cases: [Case; 14] = [
        (&[0], true, Marked::No, Anew::No),
        (&[3], true, Marked::No, Anew::No),
        (&[3], false, Marked::No, Anew::No),
        (&[3], true, Marked::InTheLog, Anew::No),
        (&[0], false, Marked::InTheLog, Anew::No),
        (&[3], true, Marked::InThePages, Anew::No),
        (&[3], true, Marked::No, Anew::Before(&[5])),
        (&[3], false, Marked::No, Anew::Before(&[5])),
        (&[3], true, Marked::No, Anew::With(&[5])),
        (&[3], false, Marked::No, Anew::With(&[5])),
        (&[3], true, Marked::InThePages, Anew::Before(&[5])),
        (&[3], true, Marked::InThePagesAlone, Anew::No),
        (&[3], true, Marked::InThePagesAlone, Anew::Before(&[5])),
        (&[3], true, Marked::InThePagesAlone, Anew::With(&[5])),
    ];
    for (entered, in_pages, marked, anew) in cases {
        let named = format!(
            "entered as {entered:?}, in the pages: {in_pages}, marked: {marked:?}, stated anew: \
             {anew:?}, the session of the drop: {last:?}"
        );
        let said = |done: Result<(), WriterError>, what: &str| {
            done.map_err(|error| format!("{named}: {what}: {error}"))
        };
        let dir = tempfile::tempdir().expect("a directory");
        let mut store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_merk_of_the_type_below_the_root(entered);
        if matches!(marked, Marked::InThePages | Marked::InThePagesAlone) {
            said(
                store.lower_written_by_a_batch_that_is_not_tight(),
                "the mark",
            )?;
        }
        if in_pages {
            store.hand_over();
        }
        if marked == Marked::InThePagesAlone {
            assert!(in_pages, "{named}");
            drop(store);
            store = OnDisk::again(dir.path());
            assert_eq!(store.session.holds().unreached, 0, "{named}");
        }
        if marked == Marked::InTheLog {
            said(
                store.lower_written_by_a_batch_that_is_not_tight(),
                "the mark",
            )?;
        }
        let convert = |tree_type| SubtreeWrite::Convert {
            subtree: LOWER,
            tree_type,
            position: Some(0),
        };
        let (with, kind) = match anew {
            Anew::No => (Vec::new(), entered),
            Anew::Before(kind) => {
                let stated = store.commit_told(&[], &[convert(kind)]);
                said(stated, "the statement anew")?;
                (Vec::new(), kind)
            }
            Anew::With(kind) => (vec![convert(kind)], kind),
        };
        let store = store.for_the_last_step(dir.path(), last);
        said(store.lower_is_dropped(&with), "the drop")?;
        let stated = store.dropped_by_the_last_commit();
        let made = vec![(kind[0], marked != Marked::No)];
        if stated != made {
            return Err(format!(
                "{named}: the drop record states {stated:?}, and the Merk was made as {made:?}"
            ));
        }
    }
    Ok(())
}

/// The drop record of a Merk states the tree type and the mark that
/// the Merk has when it is dropped, whatever stated them: the commit
/// that entered it, a commit that stated it anew, the commit that
/// drops it, a commit that marked it, or the pages. The bytes of the
/// log are read here against what the test made, and nothing of the
/// session is asked: both sides of the dry run of an open read these
/// two from the log, and the views say nothing of a Merk that stands
/// no more.
#[test]
fn the_drop_record_of_a_merk_states_the_tree_type_and_the_mark_that_the_merk_was_made_with() {
    Last::both(|last| assert_eq!(drop_records_as_made(last), Ok(())));
}

/// A Merk whose mark the pages alone hold, behind an open: no view of
/// the session has the mark. Five commits state the host of the Merk
/// whole. One writes the host, and the group takes what it hosts from
/// its page. One writes the host and states the root of the Merk as
/// it is, so that the transaction names the Merks of the host itself.
/// One writes the host as an element that hosts nothing and takes the
/// one node of the Merk out, behind a commit whose record of the host
/// names the Merk: the put leaves the Merk out, it hangs under the
/// node still, and the record names it with no root. One moves the
/// root of the Merk and so brings the host, as its page has it; and
/// one does so behind a commit whose record of the host names the
/// Merk, and brings that record. Each states the Merk with
/// its mark in the record of its host, and no other Merk with one,
/// which the bytes of the group show. The views of the session state
/// the host the same: the dry run of an open holds behind each. The
/// pages that are made of the commit keep the mark, and behind
/// another open the drop record of the Merk states it.
#[test]
fn a_mark_that_the_pages_alone_hold_is_stated_with_the_host_behind_an_open() {
    #[derive(Debug, Clone, Copy)]
    enum Behind {
        TheHost,
        TheHostAndTheRootAsItIs,
        TheHostThatLeavesTheMerkOut,
        AnotherRoot,
        AnotherRootBehindARecordThatNamesTheMerk,
    }
    let commits = [
        Behind::TheHost,
        Behind::TheHostAndTheRootAsItIs,
        Behind::TheHostThatLeavesTheMerkOut,
        Behind::AnotherRoot,
        Behind::AnotherRootBehindARecordThatNamesTheMerk,
    ];
    for behind in commits {
        let dir = tempfile::tempdir().expect("a directory");
        let mut store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_merk_of_the_type_below_the_root(&[3]);
        let marked = store.lower_written_by_a_batch_that_is_not_tight();
        marked.expect("the mark");
        store.hand_over();
        drop(store);
        store = OnDisk::again(dir.path());
        assert_eq!(store.session.holds().unreached, 0);
        let host_written = |root: Option<MerkWrite<'_>>| {
            let mut lower = put(b"g", &TWO, ValuePut::Value(b"a tree, again"), None);
            lower.hosted = Hosted::Set(&[LOWER]);
            let above = [lower, OnDisk::top_over_g(&ONE)];
            let above = merk(ROOT, &above, &[], RootPut::Keep);
            let merks: Vec<MerkWrite<'_>> = [above].into_iter().chain(root).collect();
            store.commit_told(&merks, &[])
        };
        let written = match behind {
            Behind::TheHost => host_written(None),
            Behind::TheHostAndTheRootAsItIs => {
                let as_it_is = RootPut::Set(Some(b"x"));
                host_written(Some(merk(LOWER, &[], &[], as_it_is)))
            }
            Behind::TheHostThatLeavesTheMerkOut => {
                let as_it_is = RootPut::Set(Some(b"x"));
                let named = host_written(Some(merk(LOWER, &[], &[], as_it_is)));
                named.expect("a commit whose record of the host names the Merk");
                let mut lower = put(b"g", &ONE, ValuePut::Value(b"a tree, emptied"), None);
                lower.hosted = Hosted::Set(&[]);
                let above = [lower, OnDisk::top_over_g(&TWO)];
                let above = merk(ROOT, &above, &[], RootPut::Keep);
                let emptied = merk(LOWER, &[], &[b"x"], RootPut::Set(None));
                store.commit_told(&[above, emptied], &[])
            }
            Behind::AnotherRoot | Behind::AnotherRootBehindARecordThatNamesTheMerk => {
                if matches!(behind, Behind::AnotherRootBehindARecordThatNamesTheMerk) {
                    let as_it_is = RootPut::Set(Some(b"x"));
                    let named = host_written(Some(merk(LOWER, &[], &[], as_it_is)));
                    named.expect("a commit whose record of the host names the Merk");
                }
                let mut low = put(b"w", &ONE, ValuePut::Value(b"low, over x"), None);
                low.right = link(b"x", &TWO);
                let root = RootPut::Set(Some(b"w"));
                let below = merk(LOWER, std::slice::from_ref(&low), &[], root);
                store.commit_told(&[below], &[])
            }
        };
        written.unwrap_or_else(|error| panic!("{behind:?}: {error}"));
        // The marks of the Merks that each record of the group hosts,
        // by the key of the record: the node `g` hosts the Merk that
        // the pages mark, and the root `h`, where the group states
        // what it hosts, a Merk that nothing marks.
        let marks = store.said_by_the_last_commit(|entry| match entry {
            lignin_format::v2::log::Entry::Record(record) => match record.hosting {
                lignin_format::v2::log::LogHosting::Merks(merks) => {
                    let marks = merks.iter().map(|merk| merk.unlinked).collect::<Vec<_>>();
                    Some((record.key.to_vec(), marks))
                }
                _ => None,
            },
            _ => None,
        });
        let of_the_host = marks.iter().filter(|(key, _)| key == b"g");
        let of_the_host: Vec<&Vec<bool>> = of_the_host.map(|(_, marks)| marks).collect();
        assert_eq!(of_the_host, [&vec![true]], "{behind:?}: {marks:?}");
        let others = marks.iter().filter(|(key, _)| key != b"g");
        let others: Vec<bool> = others.flat_map(|(_, marks)| marks.clone()).collect();
        assert!(!others.contains(&true), "{behind:?}: {marks:?}");
        let tried = store.pages.would_recover(&store.session);
        tried.unwrap_or_else(|error| panic!("{behind:?}: the dry run: {error}"));
        store.hand_over();
        drop(store);
        store = OnDisk::again(dir.path());
        store.lower_is_dropped(&[]).expect("the drop");
        let stated = store.dropped_by_the_last_commit();
        assert_eq!(stated, [(3, true)], "{behind:?}");
    }
}

/// What a transaction writes before a hand-over that its commit comes
/// behind.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Wrote {
    ANode,
    AnotherRoot,
    TheHostAndTheRootAsItIs,
    ADrop,
    AnotherRootOfTheBase,
}

/// A hand-over between a batch of a transaction and its commit leaves
/// the commit over pages that the transaction asked nothing: its
/// batch was applied over the pages before them. The commit says of
/// each prefix that it wrote under what the pages of its view hold
/// there, also where no view of the session holds the Merk, as behind
/// an open. A node that is written in a hosted Merk, a root of such a
/// Merk that moves, a host that is written with the root of its Merk
/// as it is, a Merk that is dropped and a root of the base Merk that
/// moves are each taken: the dry run of an open holds, and the pages
/// that are made of the commit, and the store that is opened behind
/// them, hold what was written, and of the Merk the mark that the
/// pages had.
#[test]
fn a_commit_behind_a_hand_over_that_fell_behind_its_batch_states_what_it_wrote() {
    Last::both(a_commit_behind_a_hand_over_states_what_it_wrote);
}

fn a_commit_behind_a_hand_over_states_what_it_wrote(last: Last) {
    let all = [
        Wrote::ANode,
        Wrote::AnotherRoot,
        Wrote::TheHostAndTheRootAsItIs,
        Wrote::ADrop,
        Wrote::AnotherRootOfTheBase,
    ];
    for wrote in all {
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.with_a_merk_of_the_type_below_the_root(&[3]);
        let marked = store.lower_written_by_a_batch_that_is_not_tight();
        marked.expect("the mark");
        store.hand_over();
        let mut store = store.for_the_last_step(dir.path(), last);
        {
            let (txn, pages) = store.begin();
            txn.tell_host(UNDER, || Some(host()));
            txn.tell_host(LOWER, || Some(lower_host()));
            let apply = |merks: &[MerkWrite<'_>], subtrees: &[SubtreeWrite<'_>]| {
                let batch = Batch {
                    merks,
                    subtrees,
                    ..Batch::default()
                };
                let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
                applied.unwrap_or_else(|error| panic!("{wrote:?}: the batch: {error}"));
            };
            match wrote {
                Wrote::ANode => {
                    let low = put(b"x", &ONE, ValuePut::Value(b"low, written"), None);
                    let below = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
                    apply(&[below], &[]);
                }
                Wrote::AnotherRoot => {
                    let mut low = put(b"w", &ONE, ValuePut::Value(b"low, over x"), None);
                    low.right = link(b"x", &TWO);
                    let root = RootPut::Set(Some(b"w"));
                    apply(&[merk(LOWER, std::slice::from_ref(&low), &[], root)], &[]);
                }
                Wrote::TheHostAndTheRootAsItIs => {
                    let mut lower = put(b"g", &TWO, ValuePut::Value(b"a tree, again"), None);
                    lower.hosted = Hosted::Set(&[LOWER]);
                    let above = [lower, OnDisk::top_over_g(&ONE)];
                    let above = merk(ROOT, &above, &[], RootPut::Keep);
                    let as_it_is = merk(LOWER, &[], &[], RootPut::Set(Some(b"x")));
                    apply(&[above, as_it_is], &[]);
                }
                Wrote::ADrop => {
                    let top = OnDisk::host_again(&ONE, &[UNDER]);
                    let above = merk(ROOT, std::slice::from_ref(&top), &[b"g"], RootPut::Keep);
                    apply(&[above], &[SubtreeWrite::Drop { subtree: LOWER }]);
                }
                Wrote::AnotherRootOfTheBase => {
                    let mut over = put(b"a", &ONE, ValuePut::Value(b"over the root"), None);
                    over.right = link(b"h", &TWO);
                    let root = RootPut::Set(Some(b"a"));
                    apply(&[merk(ROOT, std::slice::from_ref(&over), &[], root)], &[]);
                }
            }
            // A commit outside the transaction, which writes none of
            // its keys, and the hand-over that makes pages of it.
            let child = put(b"c", &ONE, ValuePut::Value(b"child, written"), None);
            let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
            store.commit(&[below], &[]).expect("a commit outside");
            store.hand_over();
            let committed = txn.commit();
            committed.unwrap_or_else(|error| panic!("{wrote:?}: the commit: {error}"));
        }
        let tried = store.pages.would_recover(&store.session);
        tried.unwrap_or_else(|error| panic!("{wrote:?}: the dry run: {error}"));
        if wrote == Wrote::ADrop {
            assert_eq!(store.dropped_by_the_last_commit(), [(3, true)]);
        }
        store.hand_over();
        // The pages that are made, and then the store that is opened
        // behind them.
        for opened in [false, true] {
            if opened {
                drop(store);
                store = OnDisk::again(dir.path());
            }
            let hash_of = |subtree: Subtree, key: &[u8]| {
                let view = store.session.view();
                let pages = view.under().pages().expect("a view over pages");
                Base::told(&**pages, UNDER, &host());
                Base::told(&**pages, LOWER, &lower_host());
                let found = Base::find(&**pages, subtree, key).expect("a read of the pages");
                found.map(|(_, record)| record.value_hash)
            };
            assert_eq!(hash_of(UNDER, b"c"), Some(ONE), "{wrote:?}");
            match wrote {
                Wrote::ANode => assert_eq!(hash_of(LOWER, b"x"), Some(ONE)),
                Wrote::AnotherRoot => {
                    assert_eq!(hash_of(LOWER, b"w"), Some(ONE));
                    assert!(hash_of(LOWER, b"x").is_some());
                }
                Wrote::TheHostAndTheRootAsItIs => assert_eq!(hash_of(ROOT, b"g"), Some(TWO)),
                Wrote::ADrop => assert_eq!(hash_of(ROOT, b"g"), None),
                Wrote::AnotherRootOfTheBase => assert_eq!(hash_of(ROOT, b"a"), Some(ONE)),
            }
        }
        if wrote != Wrote::ADrop {
            store.lower_is_dropped(&[]).expect("the drop");
            assert_eq!(store.dropped_by_the_last_commit(), [(3, true)], "{wrote:?}");
        }
    }
}

/// Where the nodes that a transaction changes were when its batch was
/// applied.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ReadIn {
    /// In the log: no hand-over had made pages of their commit.
    TheLog,
    /// In the pages, and in the log behind them: a commit that no
    /// hand-over had made pages of changed them. The hand-over writes
    /// their records again where they lay.
    ThePagesAndTheLog,
}

/// A hand-over between a batch of a transaction and its commit, with
/// no commit beside the transaction, makes pages of the commits that
/// were in the log when the batch was applied. A node of such a commit
/// had no place in the pages then. The commit states every node with
/// the place that the pages of its view have it at: its group goes
/// into a log that lies over those pages, and an open has nothing else
/// of a node that no group of that log states. So the commit is
/// taken, the dry run of an open holds, and the pages that are made of
/// it, and the store that is opened behind them, hold what was
/// written: where the nodes were changed by their hashes alone and
/// where they were stated with their values. The places are made
/// exact where the transaction goes onto those pages. With the places
/// left as the batch read them, the dry run names the first node: its
/// change names no place.
///
/// The same history over nodes that lay in the pages, with a commit in
/// the log that changed them, is taken too, with the session kept and
/// behind an open: the hand-over writes those records again where
/// they lay, so their places stand either way.
#[test]
fn a_commit_behind_the_hand_over_of_what_its_batch_read_in_the_log_states_the_places_of_its_pages()
{
    a_commit_states_the_places_of_its_pages(ReadIn::TheLog, Last::Kept);
    Last::both(|last| a_commit_states_the_places_of_its_pages(ReadIn::ThePagesAndTheLog, last));
    let as_read = ends_with(Planted::PlacesOfThePagesBefore, || {
        a_commit_states_the_places_of_its_pages(ReadIn::TheLog, Last::Kept);
    });
    assert!(as_read.contains("names no place"), "{as_read}");
}

/// The words that `history` ends with where `fault` is planted: those
/// of its panic, and none where it ends well.
fn ends_with(fault: Planted, history: impl Fn() + std::panic::UnwindSafe) -> String {
    plant(Some(fault));
    let ended = catch_unwind(history);
    plant(None);
    let Err(panic) = ended else {
        return String::new();
    };
    match panic.downcast::<String>() {
        Ok(words) => *words,
        Err(panic) => match panic.downcast::<&str>() {
            Ok(words) => (*words).to_owned(),
            Err(_) => String::new(),
        },
    }
}

fn a_commit_states_the_places_of_its_pages(read_in: ReadIn, last: Last) {
    let three = [3; 32];
    for hashes in [true, false] {
        let how = format!("{read_in:?}, {last:?}, by hashes alone: {hashes}");
        let dir = tempfile::tempdir().expect("a directory");
        let mut store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        let made = store.said_by_the_last_commit(|entry| match entry {
            lignin_format::v2::log::Entry::Record(record) => {
                Some((record.key.to_vec(), record.identity))
            }
            _ => None,
        });
        if read_in == ReadIn::ThePagesAndTheLog {
            store.hand_over();
            store = store.for_the_last_step(dir.path(), last);
            // A commit that stays in the log: it writes the child, and
            // with it the hashes of the two nodes over it.
            let above = OnDisk::host_again(&TWO, &[UNDER]);
            let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
            let mut top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
            top.left = link(b"c", &TWO);
            let child = put(b"c", &TWO, ValuePut::Value(b"child, written"), None);
            let below = [top, child];
            let below = merk(UNDER, &below, &[], RootPut::Keep);
            let stays = store.commit(&[above, below], &[]);
            stays.unwrap_or_else(|error| panic!("{how}: the commit that stays: {error}"));
        }
        // What a read of the transaction names a node by: a node of
        // the log alone has no place.
        let read = |subtree: Subtree, key: &[u8]| match read_in {
            ReadIn::ThePagesAndTheLog => store.read(subtree, key),
            ReadIn::TheLog => {
                let (_, identity) = made
                    .iter()
                    .find(|(known, _)| known == key)
                    .expect("the node");
                Handle {
                    identity: *identity,
                    place: None,
                }
            }
        };
        {
            let (txn, pages) = store.begin();
            txn.tell_host(UNDER, || Some(host()));
            let (above, mut top) = match hashes {
                true => (
                    put(b"h", &three, ValuePut::Keep, Some(read(ROOT, b"h"))),
                    put(b"m", &three, ValuePut::Keep, Some(read(UNDER, b"m"))),
                ),
                false => (
                    OnDisk::host_again(&three, &[UNDER]),
                    put(b"m", &three, ValuePut::Value(b"top, written"), None),
                ),
            };
            top.left = link(b"c", &three);
            let child = put(b"c", &three, ValuePut::Value(b"child, written again"), None);
            let below = [top, child];
            let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
            let below = merk(UNDER, &below, &[], RootPut::Keep);
            let batch = Batch {
                merks: &[above, below],
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.unwrap_or_else(|error| panic!("{how}: the batch: {error}"));
            // The hand-over of what was in the log, with nothing
            // committed beside the transaction.
            store.hand_over();
            let committed = txn.commit();
            committed.unwrap_or_else(|error| panic!("{how}: the commit: {error}"));
        }
        let tried = store.pages.would_recover(&store.session);
        tried.unwrap_or_else(|error| panic!("{how}: the dry run: {error}"));
        store.hand_over();
        for opened in [false, true] {
            if opened {
                drop(store);
                store = OnDisk::again(dir.path());
            }
            for (subtree, key) in [(ROOT, &b"h"[..]), (UNDER, b"m"), (UNDER, b"c")] {
                let (_, record) = store.in_pages(subtree, key).expect("the node");
                assert_eq!(record.value_hash, three, "{how}: {key:?}, opened: {opened}");
            }
        }
    }
}

impl OnDisk {
    /// [`Self::with_a_hosted_merk`], which stays in the log, and how a
    /// read over that log names each of its nodes by its key: with no
    /// place.
    fn with_a_hosted_merk_in_the_log(&self) -> impl Fn(&[u8]) -> Handle + use<> {
        self.with_a_hosted_merk();
        let made = self.said_by_the_last_commit(|entry| match entry {
            lignin_format::v2::log::Entry::Record(record) => {
                Some((record.key.to_vec(), record.identity))
            }
            _ => None,
        });
        move |key| {
            let (_, identity) = made
                .iter()
                .find(|(known, _)| known == key)
                .expect("the node");
            Handle {
                identity: *identity,
                place: None,
            }
        }
    }

    /// The nodes `m` and `c` of the Merk of `UNDER`, and with `host`
    /// the node `h` over them, hold the hash `hash` in the pages under
    /// the newest view, and in the store that is opened again.
    fn holds_in_pages_and_opened_again(mut self, dir: &Path, hash: [u8; 32], host: bool) {
        for opened in [false, true] {
            if opened {
                drop(self);
                self = Self::again(dir);
            }
            let nodes = [(UNDER, &b"m"[..]), (UNDER, b"c"), (ROOT, b"h")];
            for (subtree, key) in &nodes[..2 + usize::from(host)] {
                let (_, record) = self.in_pages(*subtree, key).expect("the node");
                assert_eq!(record.value_hash, hash, "{key:?}, opened: {opened}");
            }
        }
    }
}

/// A hand-over between two batches of a transaction, with no commit
/// beside it, leaves the second batch over pages that the transaction
/// asked nothing. The first batch enters a subtree if it is absent,
/// under a node that it writes; the second states that node again and
/// keeps what it hosts. The writer looks under the prefix that the
/// record of the node names, before anything of the second batch asks
/// the pages under that prefix, and no view says anything of a
/// subtree that no commit entered. The session asks the pages of an
/// epoch, at the first use, what it asked the pages before: so the
/// batch is taken as it is with no hand-over before it, the dry run
/// of an open holds behind the commit, and the pages that are made of
/// it, and the store that is opened behind them, hold what was
/// written. Without that rule the batch is refused: what the pages
/// hold of the subtree was not asked.
#[test]
fn a_batch_behind_a_hand_over_states_a_host_again_with_what_it_hosts() {
    Last::both(a_host_is_stated_again_behind_a_hand_over);
    for last in [Last::Kept, Last::Opened] {
        let unasked = ends_with(Planted::PagesOfAnotherEpochUnasked, || {
            a_host_is_stated_again_behind_a_hand_over(last);
        });
        assert!(
            unasked.contains("what the pages hold of a subtree was not asked"),
            "{last:?}: {unasked}"
        );
    }
}

fn a_host_is_stated_again_behind_a_hand_over(last: Last) {
    // The subtree that the transaction enters, under the node `n`.
    let entered = Subtree::new([21; 32]);
    let (three, four) = ([3; 32], [4; 32]);
    let dir = tempfile::tempdir().expect("a directory");
    let mut store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    store = store.for_the_last_step(dir.path(), last);
    // A commit that stays in the log.
    store.with_a_flat_tree();
    {
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: entered,
            tree_type: &[0],
            host: Some(HostPut {
                subtree: ROOT,
                key: b"n",
                position: 0,
            }),
        }];
        let mut top = OnDisk::host_again(&three, &[UNDER]);
        top.left = link(b"f", &ONE);
        top.right = link(b"n", &three);
        let mut named = put(b"n", &three, ValuePut::Value(b"a tree"), None);
        let hosted = [entered];
        named.hosted = Hosted::Set(&hosted);
        let above = [top, named];
        let above = merk(ROOT, &above, &[], RootPut::Keep);
        let batch = Batch {
            merks: &[above],
            subtrees: &enter,
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.unwrap_or_else(|error| panic!("{last:?}: the first batch: {error}"));
        store.hand_over();
        // The pages that the hand-over made, as a caller takes them
        // for its next operation, and the host with what it hosts
        // already.
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        let kept = put(b"n", &four, ValuePut::Value(b"a tree"), None);
        let above = merk(ROOT, std::slice::from_ref(&kept), &[], RootPut::Keep);
        let batch = Batch {
            merks: &[above],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.unwrap_or_else(|error| panic!("{last:?}: the batch behind the hand-over: {error}"));
        let committed = txn.commit();
        committed.unwrap_or_else(|error| panic!("{last:?}: the commit: {error}"));
    }
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("{last:?}: the dry run: {error}"));
    store.hand_over();
    for opened in [false, true] {
        if opened {
            drop(store);
            store = OnDisk::again(dir.path());
        }
        let (_, record) = store.in_pages(ROOT, b"n").expect("the host");
        assert_eq!(record.value_hash, four, "{last:?}, opened: {opened}");
    }
}

/// The same history with pages that are not read from the hand-over
/// on, in a store that an open made: the ask at the first use fails.
/// The caller has the error, and no answer: at the batch that states
/// the host again, and at the commit of a transaction that did
/// nothing behind the hand-over, whose commit is the first to ask.
/// Nothing of the transaction is appended. From there on the session
/// takes no batch and no commit and answers no read of a transaction:
/// each is refused where it begins. The store that is opened again
/// holds what was committed before the transaction, whole, and
/// nothing of it.
///
/// The read is failed where the ask is made
/// ([`Planted::AskOfTheFirstUseUnread`]): behind a hand-over the pages
/// that such an ask reads are held in memory, and a failure of the
/// file layer does not reach it.
#[test]
fn pages_that_are_not_read_at_an_ask_of_the_first_use_fail_the_operation_and_the_commit() {
    let unread = "were asked what they hold under";
    // Each refusal has the words of the first failure: the epoch and
    // the prefix that were asked, and what the pages said of the read.
    let first = "a page was not read";
    let refused = |what: &str, answer: Result<(), WriterError>| match answer {
        Err(WriterError::Base(why)) if why.contains(unread) && why.contains(first) => why,
        other => panic!("{what}: {other:?}"),
    };
    for at_the_commit in [false, true] {
        let entered = Subtree::new([21; 32]);
        let (three, four) = ([3; 32], [4; 32]);
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        store.with_a_hosted_merk();
        store.hand_over();
        let store = store.for_the_last_step(dir.path(), Last::Opened);
        // A commit that stays in the log.
        store.with_a_flat_tree();
        {
            let (txn, pages) = store.begin();
            txn.tell_host(UNDER, || Some(host()));
            let enter = [SubtreeWrite::EnterIfAbsent {
                subtree: entered,
                tree_type: &[0],
                host: Some(HostPut {
                    subtree: ROOT,
                    key: b"n",
                    position: 0,
                }),
            }];
            let mut top = OnDisk::host_again(&three, &[UNDER]);
            top.left = link(b"f", &ONE);
            top.right = link(b"n", &three);
            let mut named = put(b"n", &three, ValuePut::Value(b"a tree"), None);
            let hosted = [entered];
            named.hosted = Hosted::Set(&hosted);
            let above = [top, named];
            let above = merk(ROOT, &above, &[], RootPut::Keep);
            let batch = Batch {
                merks: &[above],
                subtrees: &enter,
                ..Batch::default()
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
            applied.expect("the first batch");
            store.hand_over();
            // From here on the pages are not read at such an ask.
            plant(Some(Planted::AskOfTheFirstUseUnread));
            if !at_the_commit {
                let view = txn.pin();
                let pages = view.under().pages().expect("a view over pages");
                let kept = put(b"n", &four, ValuePut::Value(b"a tree"), None);
                let above = merk(ROOT, std::slice::from_ref(&kept), &[], RootPut::Keep);
                let batch = Batch {
                    merks: &[above],
                    ..Batch::default()
                };
                let stamp = txn.stamp();
                let applied = txn.apply(&batch, &Staged::at(stamp), &**pages);
                refused("the batch behind the hand-over", applied.map(|_| ()));
                // A batch that is refused is not counted.
                assert_eq!(txn.stamp(), stamp);
            }
            refused("the commit", txn.commit().map(|_| ()));
            plant(None);
        }
        // The session takes no batch more, with the cause gone too,
        // and answers no read.
        assert!(store
            .session
            .unread()
            .is_some_and(|why| why.contains(unread)));
        let again = store.flat_alone(&TWO);
        refused("a batch behind the failed ask", again);
        {
            let reader = store.session.begin();
            let read = reader.hosted_root(ROOT, b"h", UNDER);
            refused("a read behind the failed ask", read.map(|_| ()));
        }
        // The store opens whole.
        drop(store);
        let store = OnDisk::again(dir.path());
        // Nothing of the transaction was in the log: the hand-over had
        // made pages of the commit before it.
        assert_eq!(store.recovered.commits, 0, "at the commit: {at_the_commit}");
        let (_, top) = store
            .in_pages(ROOT, b"h")
            .expect("the root of the base Merk");
        assert_eq!(top.value_hash, ONE, "at the commit: {at_the_commit}");
        assert!(store.in_pages(ROOT, b"f").is_some() && store.in_pages(UNDER, b"m").is_some());
        assert!(
            store.in_pages(ROOT, b"n").is_none(),
            "at the commit: {at_the_commit}"
        );
    }
}

/// A commit is held against the open transactions where it is
/// published, and a read of a node answers by what that comparison
/// met. A transaction writes under a Merk of the pages and goes onto
/// the pages of a hand-over, and a commit beside it takes a range of
/// flat records out: the comparison asks what the Merk that the
/// transaction wrote under is below, of pages that were not asked
/// under that prefix yet. Where that ask fails the commit stays, which
/// is appended, and the read of a node by the transaction gives the
/// error of the ask and no node.
#[test]
fn a_read_of_a_node_gives_the_error_of_an_ask_that_failed_where_a_commit_was_held_against_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let store = store.for_the_last_step(dir.path(), Last::Opened);
    store.with_a_flat_tree();
    let (txn, pages) = store.begin();
    let child = store.read(UNDER, b"c").identity;
    store
        .root_alone(&txn, &pages)
        .expect("a batch under the Merk");
    store.hand_over();
    let _onto = txn.pin();
    // A commit beside the transaction that takes a range out.
    {
        let (beside, pages) = store.begin();
        beside.tell_host(FLATS, || Some(flat_host()));
        let range = [RecordWrite::DeleteRange {
            unit: Unit {
                subtree: FLATS,
                column: Column::Aux,
            },
            start: b"a",
            end: None,
        }];
        let batch = Batch {
            records: &range,
            ..Batch::default()
        };
        let applied = beside.apply(&batch, &Staged::at(beside.stamp()), &*pages);
        applied.expect("the range is taken out");
        plant(Some(Planted::AskOfTheFirstUseUnread));
        let committed = beside.commit();
        plant(None);
        committed.expect("the commit beside the transaction");
    }
    assert!(store.session.unread().is_some(), "the comparison asked");
    let read = txn.committed_node(child);
    match read {
        Err(WriterError::Base(why)) if why.contains("were asked what they hold under") => {}
        other => panic!("the read: {other:?}"),
    }
}

/// A transaction writes nodes that are in the log, sets a savepoint or
/// begins an undo scope, and writes them again: its undo list holds
/// the entries of before, which name no place. A hand-over makes pages
/// of the log, the transaction goes onto them, and a rewind puts the
/// entries back. The crossing made their places exact as it made those
/// of the entries that stood: the commit states each node at the place
/// that the pages have it at, the dry run of an open holds, and the
/// pages that are made of the commit, and the store that is opened
/// behind them, hold what the first write stated. With the entries of
/// the undo list left as they were read, the dry run names the first
/// node: its change names no place.
#[test]
fn a_rewind_behind_a_hand_over_puts_back_entries_with_the_places_of_its_pages() {
    for scope in [false, true] {
        a_rewind_behind_a_hand_over(scope);
        let as_read = ends_with(Planted::UndoOfThePagesBefore, || {
            a_rewind_behind_a_hand_over(scope);
        });
        assert!(
            as_read.contains("names no place"),
            "an undo scope: {scope}: {as_read}"
        );
    }
}

fn a_rewind_behind_a_hand_over(scope: bool) {
    let (three, four) = ([3; 32], [4; 32]);
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    let read = store.with_a_hosted_merk_in_the_log();
    {
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        // By their hashes alone: each entry keeps what its node holds.
        let above = put(b"h", &three, ValuePut::Keep, Some(read(b"h")));
        let mut top = put(b"m", &three, ValuePut::Keep, Some(read(b"m")));
        top.left = link(b"c", &three);
        let child = put(b"c", &three, ValuePut::Value(b"child, written"), None);
        let below = [top, child];
        let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        let batch = Batch {
            merks: &[above, below],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.expect("the first batch");
        let marked = match scope {
            true => txn.begin_undo_scope(),
            false => txn.set_savepoint(),
        };
        marked.expect("a mark");
        // The same nodes again, each with its whole record.
        let above = OnDisk::host_again(&four, &[UNDER]);
        let mut top = put(b"m", &four, ValuePut::Value(b"top, written"), None);
        top.left = link(b"c", &four);
        let child = put(b"c", &four, ValuePut::Value(b"child, written again"), None);
        let below = [top, child];
        let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        let batch = Batch {
            merks: &[above, below],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &*pages);
        applied.expect("the second batch");
        store.hand_over();
        let _onto = txn.pin();
        let rewound = match scope {
            true => txn.rollback_undo_scope(),
            false => txn.rollback_to_savepoint(),
        };
        rewound.expect("a rewind");
        txn.commit().expect("the commit");
    }
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("the dry run: {error}"));
    store.hand_over();
    store.holds_in_pages_and_opened_again(dir.path(), three, true);
}

impl OnDisk {
    /// A transaction that writes the nodes `m` and `c` of the Merk of
    /// `UNDER` with the hash `hash`, by the handles that `read` gives:
    /// with nothing of their host.
    fn writes_under(&self, read: &impl Fn(&[u8]) -> Handle, hash: &[u8; 32]) -> Txn<'_> {
        let (txn, pages) = self.begin();
        Self::write_under(&txn, &pages, read, hash);
        txn
    }

    /// The batch of [`Self::writes_under`], through `txn` over the
    /// pages `pages` that it took.
    fn write_under(
        txn: &Txn<'_>,
        pages: &Arc<dyn Epoch>,
        read: &impl Fn(&[u8]) -> Handle,
        hash: &[u8; 32],
    ) {
        txn.tell_host(UNDER, || Some(host()));
        let mut top = put(b"m", hash, ValuePut::Keep, Some(read(b"m")));
        top.left = link(b"c", hash);
        let child = put(b"c", hash, ValuePut::Value(b"child, written"), None);
        let below = [top, child];
        let below = merk(UNDER, &below, &[], RootPut::Keep);
        let batch = Batch {
            merks: &[below],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &**pages);
        applied.expect("the batch");
    }

    /// A commit beside a transaction that wrote under `UNDER`, which
    /// writes no key of it, and the hand-over of that commit: the
    /// `made`th hand-over since the transaction wrote, the first of
    /// which is of the commit that its nodes were in.
    fn hands_over_beside(&self, made: usize) {
        match made {
            1 => {}
            2 => self.with_a_flat_tree(),
            _ => {
                let hash = [u8::try_from(made).expect("few hand-overs") + 10; 32];
                self.flat_alone(&hash)
                    .expect("a commit beside the transaction");
            }
        }
        self.hand_over();
    }
}

/// A transaction writes nodes that are in the log, and hand-overs are
/// made before its commit: of the commit that the nodes were in, and
/// of commits beside the transaction. The list of a hand-over says
/// where that hand-over laid each node, and is the pages' of that
/// epoch alone, so the session gives a transaction that has written
/// the pages of each hand-over as it is made, and the transaction
/// makes its places exact by each list in turn where it goes onto the
/// newest. Its commit is taken behind two hand-overs, whether it took
/// the pages anew between them or did nothing, and behind as many as
/// a transaction is given the pages of: the dry run of an open holds,
/// and the pages and the store that is opened behind them hold what it
/// wrote. Behind one more it has let the pages go: its commit is
/// refused by name and counted, and the session goes on.
///
/// The pages are counted while a transaction holds them. One that has
/// written nothing is given none, and one that went onto the newest,
/// was committed or was refused holds none.
#[test]
fn a_transaction_over_hand_overs_is_committed_while_it_has_the_pages_of_each() {
    let three = [3; 32];
    for (slept, anew) in [
        (2, true),
        (2, false),
        (HAND_OVERS_KEPT, false),
        (HAND_OVERS_KEPT + 1, false),
    ] {
        let how = format!("{slept} hand-overs, the pages taken anew between them: {anew}");
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        let read = store.with_a_hosted_merk_in_the_log();
        let held = || store.session.pages_held_for_transactions();
        // A transaction that writes nothing, open to the end.
        let (idle, _) = store.begin();
        let committed = {
            let txn = store.writes_under(&read, &three);
            for made in 1..=slept {
                store.hands_over_beside(made);
                let given = match (anew, made <= HAND_OVERS_KEPT) {
                    (true, _) => 1,
                    (false, true) => made,
                    (false, false) => 0,
                };
                assert_eq!(held(), given as u64, "{how}: behind {made}");
                if anew {
                    let _onto = txn.pin();
                    assert_eq!(held(), 0, "{how}: onto the pages of {made}");
                }
            }
            txn.commit()
        };
        assert_eq!(held(), 0, "{how}: behind the commit");
        drop(idle);
        if slept > HAND_OVERS_KEPT {
            let why = "the transaction holds nodes that it read before more hand-overs than it \
                       has the pages of";
            let refused = committed.err().map(|error| error.to_string());
            assert!(
                refused.as_ref().is_some_and(|said| said.contains(why)),
                "{how}: {refused:?}"
            );
            assert_eq!(store.session.refused_over_hand_overs(), 1, "{how}");
            // The session goes on: a commit is taken, and the pages
            // hold what they held before the transaction.
            let next = store.flat_alone(&[99; 32]);
            next.unwrap_or_else(|error| panic!("{how}: a commit behind the refusal: {error}"));
            let tried = store.pages.would_recover(&store.session);
            tried.unwrap_or_else(|error| panic!("{how}: the dry run behind the refusal: {error}"));
            store.hand_over();
            store.holds_in_pages_and_opened_again(dir.path(), ONE, false);
            continue;
        }
        committed.unwrap_or_else(|error| panic!("{how}: the commit: {error}"));
        assert_eq!(store.session.refused_over_hand_overs(), 0, "{how}");
        let tried = store.pages.would_recover(&store.session);
        tried.unwrap_or_else(|error| panic!("{how}: the dry run: {error}"));
        store.hand_over();
        store.holds_in_pages_and_opened_again(dir.path(), three, false);
    }
}

/// A transaction begins an operation between the moment at which a
/// hand-over publishes its view and the moment at which the session
/// gives the open transactions the pages of that view. It has those
/// pages with the view, and those of the hand-over before it from the
/// session: it goes through each, and its commit is taken. The pages
/// that the session gives it afterwards, of the epoch that it has
/// reached, it does not take.
#[test]
fn a_transaction_that_comes_to_a_view_before_it_is_given_its_pages_lacks_nothing() {
    let three = [3; 32];
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    let read = store.with_a_hosted_merk_in_the_log();
    let held = || store.session.pages_held_for_transactions();
    let txn = store.writes_under(&read, &three);
    store.hands_over_beside(1);
    assert_eq!(held(), 1);
    // The second hand-over gives its pages late.
    plant(Some(Planted::PagesOfAHandOverGivenLate));
    store.hands_over_beside(2);
    plant(None);
    assert_eq!(held(), 1);
    let onto = txn.pin();
    assert_eq!(held(), 0, "onto the newest pages");
    let pages = Arc::clone(onto.under().pages().expect("a view over pages"));
    store.session.passes(&pages);
    assert_eq!(held(), 0, "the pages of an epoch that is reached");
    let committed = txn.commit();
    committed.unwrap_or_else(|error| panic!("the commit: {error}"));
    drop((onto, pages, txn));
    assert_eq!(store.session.refused_over_hand_overs(), 0);
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("the dry run: {error}"));
    store.hand_over();
    store.holds_in_pages_and_opened_again(dir.path(), three, false);
}

/// A transaction that has written nothing is given no pages. Where it
/// then writes on the view that it has, behind a hand-over that it did
/// not go onto, and another hand-over is made, it has the pages of the
/// second alone: its places are of the epoch that it read them in, its
/// commit is refused by name, and the session goes on. A caller that
/// takes the pages anew before it writes is on the newest view when
/// it writes, and is given the pages of every hand-over from there.
#[test]
fn a_transaction_that_first_writes_behind_a_hand_over_it_did_not_go_onto_is_refused_by_name() {
    let three = [3; 32];
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    let read = store.with_a_hosted_merk_in_the_log();
    let held = || store.session.pages_held_for_transactions();
    let (txn, pages) = store.begin();
    store.hands_over_beside(1);
    assert_eq!(held(), 0, "it has written nothing");
    OnDisk::write_under(&txn, &pages, &read, &three);
    store.hands_over_beside(2);
    assert_eq!(held(), 1);
    let refused = txn.commit().err().map(|error| error.to_string());
    let why = "the transaction holds nodes that it read before more hand-overs than it has the \
               pages of";
    assert!(
        refused.as_ref().is_some_and(|said| said.contains(why)),
        "{refused:?}"
    );
    assert_eq!(held(), 0, "behind the refusal");
    assert_eq!(store.session.refused_over_hand_overs(), 1);
    drop((pages, txn));
    let next = store.flat_alone(&[99; 32]);
    next.unwrap_or_else(|error| panic!("a commit behind the refusal: {error}"));
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("the dry run behind the refusal: {error}"));
    store.hand_over();
    store.holds_in_pages_and_opened_again(dir.path(), ONE, false);
}

/// A transaction that went over a hand-over whose pages it did not
/// have holds places of the epoch that it read them in, and its commit
/// would be refused. Where it rewinds what it wrote then, to a
/// savepoint from before, it holds no such place any more and no
/// rewind puts one back: what it writes from there on has places of
/// the pages of its view, and its commit is taken.
#[test]
fn a_rewind_that_leaves_no_place_of_the_pages_before_lets_the_transaction_commit() {
    let three = [3; 32];
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    let read = store.with_a_hosted_merk_in_the_log();
    let (txn, pages) = store.begin();
    store.hands_over_beside(1);
    txn.set_savepoint().expect("a savepoint");
    OnDisk::write_under(&txn, &pages, &read, &[7; 32]);
    store.hands_over_beside(2);
    // Onto the newest pages, with the pages of the second hand-over
    // alone: the places stay of the epoch that they were read in.
    let onto = txn.pin();
    let newest = Arc::clone(onto.under().pages().expect("a view over pages"));
    txn.rollback_to_savepoint().expect("a rewind");
    // What it writes now, it reads in the pages of its view.
    let now = |key: &[u8]| store.read(UNDER, key);
    OnDisk::write_under(&txn, &newest, &now, &three);
    let committed = txn.commit();
    committed.unwrap_or_else(|error| panic!("the commit: {error}"));
    drop((onto, newest, pages, txn));
    assert_eq!(store.session.refused_over_hand_overs(), 0);
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("the dry run: {error}"));
    store.hand_over();
    store.holds_in_pages_and_opened_again(dir.path(), three, false);
}

/// A transaction that ends lets go of the pages of the hand-overs that
/// it was given: one that is rolled back, and one that is dropped.
#[test]
fn a_transaction_that_ends_lets_go_of_the_pages_that_it_was_given() {
    for rolled_back in [true, false] {
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(dir.path());
        let read = store.with_a_hosted_merk_in_the_log();
        let txn = store.writes_under(&read, &[3; 32]);
        store.hands_over_beside(1);
        store.hands_over_beside(2);
        assert_eq!(store.session.pages_held_for_transactions(), 2);
        if rolled_back {
            txn.rollback().expect("a rollback");
            assert_eq!(store.session.pages_held_for_transactions(), 0);
        }
        drop(txn);
        assert_eq!(store.session.pages_held_for_transactions(), 0);
        // A hand-over more gives nothing to a transaction that is
        // gone.
        store.hands_over_beside(3);
        assert_eq!(store.session.pages_held_for_transactions(), 0);
    }
}

/// The base Merk, which no element hosts, is marked by a batch that
/// is not tight, and a hand-over makes pages of the commit: its entry
/// among the namespaces has the mark. Behind an open no view of the
/// session has it. A commit moves the root of the base Merk and so
/// states that entry again, with the mark that the pages alone hold:
/// the pages that are made of it keep the mark, and so does the store
/// that is opened behind them.
#[test]
fn a_mark_that_the_pages_alone_hold_is_stated_with_the_entry_of_a_merk_that_no_element_hosts() {
    let marked = |store: &OnDisk| {
        let view = store.session.view();
        let pages = view.under().pages().expect("a view over pages");
        let entry = Base::entry(&**pages, ROOT).expect("a read of the pages");
        let merk = entry.and_then(|entry| entry.merk);
        merk.expect("the base Merk by its generation").unlinked
    };
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    assert!(!marked(&store), "no commit marked the base Merk");
    {
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        let top = OnDisk::host_again(&TWO, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        let batch = Batch {
            merks: std::slice::from_ref(&above),
            ..Batch::default()
        };
        let staged = Staged {
            tight: false,
            ..Staged::at(txn.stamp())
        };
        let applied = txn.apply(&batch, &staged, &*pages);
        applied.expect("a batch that is not tight");
        txn.commit().expect("the commit that marks the base Merk");
    }
    store.hand_over();
    assert!(marked(&store), "the pages mark the base Merk");
    drop(store);
    let store = OnDisk::again(dir.path());
    assert_eq!(store.session.holds().unreached, 0);
    let mut over = put(b"a", &ONE, ValuePut::Value(b"over the root"), None);
    over.right = link(b"h", &TWO);
    let root = RootPut::Set(Some(b"a"));
    let above = merk(ROOT, std::slice::from_ref(&over), &[], root);
    let moved = store.commit_told(&[above], &[]);
    moved.expect("the root of the base Merk moves");
    let tried = store.pages.would_recover(&store.session);
    tried.expect("the dry run of the open");
    store.hand_over();
    assert!(marked(&store), "the pages that are made keep the mark");
    drop(store);
    let store = OnDisk::again(dir.path());
    assert!(marked(&store), "the store that is opened has the mark");
    assert!(store.in_pages(ROOT, b"a").is_some());
}

/// A session keeps the marks of its pages by the generations of the
/// Merks that it has read and found marked, and of no other Merk: none
/// before it reads one, none for a Merk that the pages do not mark.
/// A Merk that is dropped leaves what is kept once a hand-over has
/// made pages of its drop and no view is read over pages from before
/// them: here behind the hand-over after that one.
#[test]
fn a_session_keeps_the_marks_of_its_pages_for_the_marked_merks_that_it_read_and_that_stand() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.with_a_merk_of_the_type_below_the_root(&[3]);
    let marked = store.lower_written_by_a_batch_that_is_not_tight();
    marked.expect("the mark");
    store.hand_over();
    drop(store);
    let store = OnDisk::again(dir.path());
    let kept = || store.session.holds().marked_by_pages;
    assert_eq!((store.session.holds().unreached, kept()), (0, 0));
    // A commit into the Merk that nothing marks, with its host.
    let child = put(b"c", &ONE, ValuePut::Value(b"child, written"), None);
    let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
    let above = OnDisk::top_over_g(&ONE);
    let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
    store.commit_told(&[above, below], &[]).expect("a commit");
    assert_eq!(kept(), 0, "the pages mark neither Merk that was read");
    // A commit into the Merk that the pages mark.
    let low = put(b"x", &ONE, ValuePut::Value(b"low, again"), None);
    let below = merk(LOWER, std::slice::from_ref(&low), &[], RootPut::Keep);
    store.commit_told(&[below], &[]).expect("a commit");
    assert_eq!(kept(), 1, "the Merk that the pages mark");
    store.hand_over();
    assert_eq!(kept(), 1, "the Merk stands");
    store.lower_is_dropped(&[]).expect("the drop");
    assert_eq!(store.dropped_by_the_last_commit(), [(3, true)]);
    assert_eq!(kept(), 1, "no hand-over has made pages of the drop");
    store.hand_over();
    let above = OnDisk::host_again(&TWO, &[UNDER]);
    let above = merk(ROOT, std::slice::from_ref(&above), &[], RootPut::Keep);
    store.commit_told(&[above], &[]).expect("a commit");
    store.hand_over();
    assert_eq!(kept(), 0, "the Merk is dropped in the pages of every view");
}

impl OnDisk {
    /// The root `h` of the base Merk with the hash `hash`, as a change
    /// set of that Merk states it: with its link to `t`.
    fn top_over_t<'a>(hash: &'a [u8; 32]) -> NodePut<'a> {
        let mut top = Self::host_again(hash, &[UNDER]);
        top.right = link(b"t", &ONE);
        top
    }

    /// One batch, committed by a transaction of its own that is told
    /// the hosts of `UNDER` and of the two Merks under `t`.
    fn commit_told_of_two(
        &self,
        merks: &[MerkWrite<'_>],
        subtrees: &[SubtreeWrite<'_>],
        tight: bool,
    ) -> Result<(), WriterError> {
        let (txn, pages) = self.begin();
        txn.tell_host(UNDER, || Some(host()));
        txn.tell_host(FIRST, || Some(host_of_two(0)));
        txn.tell_host(SECOND, || Some(host_of_two(1)));
        let batch = Batch {
            merks,
            subtrees,
            ..Batch::default()
        };
        let staged = Staged {
            tight,
            ..Staged::at(txn.stamp())
        };
        txn.apply(&batch, &staged, &*pages)?;
        txn.commit().map(|_| ())
    }

    /// The node `t` under the root `h` of the base Merk, an element of
    /// two Merks, and under it the Merk of `FIRST` with the root `p`
    /// and the Merk of `SECOND` with the root `q`: one commit behind
    /// [`Self::with_a_hosted_merk`]. Then the root of the first is
    /// written by a batch that is not tight, which marks that Merk.
    fn with_two_merks_under_one_node_and_the_first_marked(&self) {
        let enter = |subtree: Subtree, position: u8| SubtreeWrite::Enter {
            subtree,
            tree_type: &[3],
            host: Some(HostPut {
                subtree: ROOT,
                key: b"t",
                position,
            }),
        };
        let enter = [enter(FIRST, 0), enter(SECOND, 1)];
        let mut two = put(b"t", &ONE, ValuePut::Value(b"a tree of two"), None);
        two.hosted = Hosted::Set(&[FIRST, SECOND]);
        let above = [Self::top_over_t(&TWO), two];
        let above = merk(ROOT, &above, &[], RootPut::Keep);
        let first = put(b"p", &ONE, ValuePut::Value(b"first"), None);
        let root = RootPut::Set(Some(b"p"));
        let first = merk(FIRST, std::slice::from_ref(&first), &[], root);
        let second = put(b"q", &ONE, ValuePut::Value(b"second"), None);
        let root = RootPut::Set(Some(b"q"));
        let second = merk(SECOND, std::slice::from_ref(&second), &[], root);
        let entered = self.commit_told_of_two(&[above, first, second], &enter, true);
        entered.expect("a commit that enters two Merks under one node");
        let first = put(b"p", &TWO, ValuePut::Value(b"first, written"), None);
        let first = merk(FIRST, std::slice::from_ref(&first), &[], RootPut::Keep);
        let marked = self.commit_told_of_two(&[first], &[], false);
        marked.expect("a commit that marks the first Merk");
    }
}

/// What a node hosts can change with no word of it in the put of the
/// node: a drop takes the second of two Merks from under a node that
/// its batch writes as it is. The commit makes the record of what the
/// node hosts from then on, and states the Merk that stays with its
/// mark, which the bytes of the group show: the mark that a commit of
/// the session set, and behind an open the mark that the pages alone
/// hold. Behind an open the record names the Merk that stays where a
/// commit of the session stated the node with its Merks before, and
/// the root of one of them with it. Where
/// none did, the cell of the node names that Merk by its generation
/// alone, the session holds no prefix of it, and the commit is refused
/// by name with nothing appended: no mark is stated of a Merk that the
/// session has not read. The pages that are made keep the mark, and
/// behind another open the drop record of the Merk states it.
#[test]
fn a_mark_is_stated_where_a_commit_makes_the_record_of_what_a_node_of_two_merks_hosts() {
    Last::both(|last| {
        for named_before in [false, true] {
            a_merk_is_dropped_beside_a_marked_one(last, named_before);
        }
    });
}

fn a_merk_is_dropped_beside_a_marked_one(last: Last, named_before: bool) {
    let how = format!("{last:?}, the node stated with its Merks before: {named_before}");
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.with_two_merks_under_one_node_and_the_first_marked();
    store.hand_over();
    let mut store = store.for_the_last_step(dir.path(), last);
    if last == Last::Opened {
        assert_eq!(store.session.holds().unreached, 0, "{how}");
    }
    if named_before {
        let mut two = put(b"t", &TWO, ValuePut::Value(b"a tree of two, again"), None);
        two.hosted = Hosted::Set(&[FIRST, SECOND]);
        let above = [OnDisk::top_over_t(&ONE), two];
        let above = merk(ROOT, &above, &[], RootPut::Keep);
        // The root of the first Merk as it is: the record of a node
        // that is written with another value names its Merks where
        // the batch speaks of one of them.
        let as_it_is = merk(FIRST, &[], &[], RootPut::Set(Some(b"p")));
        let named = store.commit_told_of_two(&[above, as_it_is], &[], true);
        named.unwrap_or_else(|error| panic!("{how}: the node with its Merks: {error}"));
    }
    // The second Merk is dropped, and the node is written as it is.
    let two = put(b"t", &ONE, ValuePut::Keep, Some(store.read(ROOT, b"t")));
    let above = [OnDisk::top_over_t(&TWO), two];
    let above = merk(ROOT, &above, &[], RootPut::Keep);
    let before = (
        store.session.view().version(),
        store.session.outstanding_bytes(),
    );
    let drop_of_the_second = [SubtreeWrite::Drop { subtree: SECOND }];
    let dropped = store.commit_told_of_two(&[above], &drop_of_the_second, true);
    if last == Last::Opened && !named_before {
        let Err(WriterError::Group(why)) = &dropped else {
            panic!("{how}: the commit answers {dropped:?}");
        };
        assert!(why.contains("holds no prefix of a Merk"), "{how}: {why}");
        let after = (
            store.session.view().version(),
            store.session.outstanding_bytes(),
        );
        assert_eq!(after, before, "{how}: nothing is kept or published");
        return;
    }
    dropped.unwrap_or_else(|error| panic!("{how}: the drop: {error}"));
    let marks = store.said_by_the_last_commit(|entry| match entry {
        lignin_format::v2::log::Entry::Record(record) => match record.hosting {
            lignin_format::v2::log::LogHosting::Merks(merks) => {
                let marks = merks.iter().map(|merk| merk.unlinked).collect::<Vec<_>>();
                Some((record.key.to_vec(), marks))
            }
            _ => None,
        },
        _ => None,
    });
    let of_the_node = marks.iter().filter(|(key, _)| key == b"t");
    let of_the_node: Vec<&Vec<bool>> = of_the_node.map(|(_, marks)| marks).collect();
    assert_eq!(of_the_node, [&vec![true]], "{how}: {marks:?}");
    let tried = store.pages.would_recover(&store.session);
    tried.unwrap_or_else(|error| panic!("{how}: the dry run: {error}"));
    store.hand_over();
    drop(store);
    store = OnDisk::again(dir.path());
    let top = OnDisk::host_again(&ONE, &[UNDER]);
    let above = merk(ROOT, std::slice::from_ref(&top), &[b"t"], RootPut::Keep);
    let drop_of_the_first = [SubtreeWrite::Drop { subtree: FIRST }];
    let dropped = store.commit_told_of_two(&[above], &drop_of_the_first, true);
    dropped.unwrap_or_else(|error| panic!("{how}: the drop of the first: {error}"));
    assert_eq!(store.dropped_by_the_last_commit(), [(3, true)], "{how}");
}

/// A commit states a record by its hashes alone, and a commit behind
/// it states a child of that record alone. A record that is stated by
/// a change names no child in the log. An open reads such a record
/// with its page, which links the child: the second commit is taken
/// with no way brought, the dry run holds, and the store that is cut
/// off opens with the child as it was written.
#[test]
fn a_node_under_a_record_that_the_log_states_by_its_hashes_alone_is_led_to_by_the_page() {
    let dir = tempfile::tempdir().expect("a directory");
    let store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.hand_over();
    let (root, _) = store.in_pages(UNDER, b"m").expect("the root");
    let mut top = put(b"m", &TWO, ValuePut::Keep, Some(store.read(UNDER, b"m")));
    top.left = link(b"c", &ONE);
    let below = merk(UNDER, std::slice::from_ref(&top), &[], RootPut::Keep);
    store.commit(&[below], &[]).expect("the hashes of the root");
    // The bytes of the group state the root by a change, and by no
    // record.
    let stated = store.nodes_of_the_last_commit();
    let of_the_root: Vec<bool> = (stated.iter())
        .filter_map(|(node, whole)| (*node == root).then_some(*whole))
        .collect();
    assert_eq!(of_the_root, [false], "{stated:?}");
    let tried = store.pages.would_recover(&store.session);
    tried.expect("the dry run behind the hashes");
    let child = put(b"c", &ONE, ValuePut::Value(b"child, written"), None);
    let below = merk(UNDER, std::slice::from_ref(&child), &[], RootPut::Keep);
    store.commit(&[below], &[]).expect("the child alone");
    assert_eq!(store.refused(), [0; 6]);
    // No way is brought: the group states nothing of the root.
    let stated = store.nodes_of_the_last_commit();
    assert!(stated.iter().all(|(node, _)| *node != root), "{stated:?}");
    assert_eq!(store.ways(), [0, 0]);
    let tried = store.pages.would_recover(&store.session);
    tried.expect("the dry run behind the child");
    drop(store);
    let store = OnDisk::again(dir.path());
    assert_eq!(store.recovered.commits, 2);
    let (_, child) = store.in_pages(UNDER, b"c").expect("the child");
    let (_, top) = store.in_pages(UNDER, b"m").expect("the root");
    assert_eq!((child.value_hash, top.value_hash), (ONE, TWO));
    assert_eq!(store.walked().live, 3);
}

/// A commit writes into two Merks that lie one below the other under
/// a tree, and states the element that hosts the lower one with its
/// new root; the commit behind it deletes the tree. The views of the
/// session walk from the dropped root through the entries of the
/// group, and end at the element that hosts the upper Merk, whose
/// record keeps what its page hosts: by them what the first commit
/// stated of the two Merks leaves the group. The log states that
/// element whole with its Merk, so the walk of an open goes on. Both
/// lie under the drop, where no reader comes: the dry run leaves the
/// differences out and counts them, the element that names another
/// root of the lower Merk, and the node that the first commit made the
/// root of that Merk, which the views have nothing of and which the
/// drop takes for the open. The hand-over makes its pages as the open
/// does: both stores read the same, and both hold under the drop what
/// the first commit left there.
///
/// That is the session which made both commits. One that is opened
/// between them has the first commit in its pages: its views and the
/// log say the same of what lies under the drop, and the dry run
/// leaves nothing out.
#[test]
fn what_the_log_states_below_a_tree_that_is_deleted_behind_it_lies_under_the_drop_for_both() {
    Last::both(a_root_moves_below_a_tree_that_is_deleted_behind_it);
}

fn a_root_moves_below_a_tree_that_is_deleted_behind_it(last: Last) {
    let before = |store: &OnDisk| {
        store.root_of_the_deepest_moves().expect("a commit");
        let tried = store.pages.would_recover(&store.session);
        tried.expect("the two make the same of the first commit");
        assert_eq!(store.pages.spared_under_a_drop(), [0, 0]);
    };
    let last_step = |store: &OnDisk| {
        store
            .tree_above_is_deleted()
            .expect("the delete of the tree");
    };
    // A session that is opened before the delete has no view of the
    // first commit, whose nodes are pages by then: its views and the
    // log say the same of what lies under the drop.
    let spared = match last {
        Last::Kept => [1, 2],
        Last::Opened => [0, 0],
    };
    let (handed, opened) = handed_over_and_opened(last, (&before, &last_step), spared);
    // The base Merk has `h`, and under it the Merk with `m` and `c`.
    // Under the drop: `x`, `y`, `w`, `v` and `p` as the pages had
    // them, and with them the root `q` that the commit made.
    let under_the_drop = Walked {
        live: 3,
        dropped: vec![6],
    };
    assert_eq!(opened, under_the_drop);
    assert_eq!(handed, under_the_drop);
}

/// A commit deletes a tree inside the Merk below, with a drop record
/// of its own, and the commit behind it deletes the tree above both.
/// The views of the session let the removal of the inner tree's
/// element leave with the Merk it lies in, and withhold the inner drop
/// record: by them the pages name the inner Merk under that element
/// still, and the outer drop takes it there. An open comes to the
/// removal through the element that the log states whole, and keeps
/// the inner drop record. The dry run leaves three things out and
/// counts them: the drop record, since the views come to its Merk from
/// the outer drop; the element, which the outer drop takes as its page
/// has it for the one and which is gone from a Merk that the drop
/// takes for the other; and the node over the element, which links it
/// for the one and not for the other, and which the outer drop takes
/// for both. The hand-over makes its pages as the open does: each
/// store holds every node under one of the two drop records, and none
/// twice.
///
/// That is the session which made both commits. One that is opened
/// between them has the inner drop record in its pages and no view
/// that withholds it, and the dry run leaves nothing out.
#[test]
fn a_tree_that_is_deleted_below_a_tree_that_is_deleted_behind_it_is_dropped_once_for_both() {
    Last::both(a_tree_is_deleted_below_a_tree_that_is_deleted_behind_it);
}

fn a_tree_is_deleted_below_a_tree_that_is_deleted_behind_it(last: Last) {
    let before = |store: &OnDisk| {
        store.tree_below_is_deleted().expect("a commit");
        let tried = store.pages.would_recover(&store.session);
        tried.expect("the two make the same of the first commit");
        assert_eq!(store.pages.spared_under_a_drop(), [0, 0]);
    };
    let last_step = |store: &OnDisk| {
        store
            .tree_above_is_deleted()
            .expect("the delete of the tree");
    };
    // A session that is opened before the outer delete has the inner
    // drop record in its pages, and no view that withholds it: its
    // views and the log say the same of what lies under the drop.
    let spared = match last {
        Last::Kept => [1, 3],
        Last::Opened => [0, 0],
    };
    let (handed, opened) = handed_over_and_opened(last, (&before, &last_step), spared);
    // The outer drop takes `x`, `y` and `p`, and the inner one takes
    // `v`: `w` is gone.
    assert_eq!(handed, opened);
    let mut dropped = opened.dropped.clone();
    dropped.sort_unstable();
    assert_eq!((opened.live, dropped), (3, vec![1, 3]));
}

/// The record of a host has the tree type of each Merk that it hosts.
/// A commit states a Merk anew, as a tree of another type. An open has
/// the log and the pages, so the commit says that type in the whole
/// record of the host: where it writes the host, and where it writes
/// nothing else and brings the host. A commit behind it that writes
/// the host again, naming the Merk or keeping what the host hosts,
/// says nothing of the type, whatever the record of the host named
/// the Merk with before: the type that the log stated last stands.
///
/// So of a Merk that lies in the pages when it is stated anew and of
/// one that the log alone holds, entered as a tree of the type whose
/// byte says nothing and as one of another. The hand-over, which
/// makes its pages as an open makes them, names the Merk with the new
/// type; the dry run of the open holds; and a store that is cut off
/// with the commits in its log opens with the same type and the same
/// nodes.
///
/// With the statement left out of the group the views of the session
/// have the new type and the log has none: the dry run of the open
/// names the commit, by what the host hosts.
#[test]
fn a_merk_that_is_stated_anew_has_its_tree_type_behind_a_hand_over_and_behind_an_open() {
    Last::both(a_merk_that_is_stated_anew_has_its_tree_type);
}

fn a_merk_that_is_stated_anew_has_its_tree_type(last: Last) {
    let kind = OnDisk::tree_type_under;
    let nodes = |store: &OnDisk| {
        let held = [b"m", b"c"].map(|key| store.in_pages(UNDER, key));
        held.map(|held| held.map(|(_, record)| record.value_hash))
    };
    let anew = [SubtreeWrite::Convert {
        subtree: UNDER,
        tree_type: &[4],
        position: Some(0),
    }];
    let host_written = |store: &OnDisk, hash: &'static [u8; 32], subtrees: &[SubtreeWrite<'_>]| {
        let top = OnDisk::host_again(hash, &[UNDER]);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        store.commit_told(&[above], subtrees).expect("a commit");
    };
    // The host stated again with another hash, keeping what it hosts.
    let host_kept = |store: &OnDisk, hash: &'static [u8; 32]| {
        let top = put(b"h", hash, ValuePut::Value(b"a tree"), None);
        let above = merk(ROOT, std::slice::from_ref(&top), &[], RootPut::Keep);
        store.commit_told(&[above], &[]).expect("a commit");
    };
    // Each history by its commits, one behind the other.
    type History<'a> = (&'a str, &'a [Step<'a>]);
    let with_the_host: Step<'_> = &|store| host_written(store, &TWO, &anew);
    let alone: Step<'_> = &|store| store.commit_told(&[], &anew).expect("a commit");
    let host_again: Step<'_> = &|store| host_written(store, &ONE, &[]);
    let host_behind: Step<'_> = &|store| host_written(store, &TWO, &[]);
    let host_keeps: Step<'_> = &|store| host_kept(store, &TWO);
    let histories: [History<'_>; 5] = [
        ("the host is written with it", &[with_the_host]),
        ("nothing else is written", &[alone]),
        (
            "the host is written again behind it",
            &[with_the_host, host_again],
        ),
        (
            "nothing else is written, and the host behind it",
            &[alone, host_behind],
        ),
        (
            "the host is written behind it and keeps what it hosts",
            &[alone, host_keeps],
        ),
    ];
    // The Merk lies in the pages when it is stated anew, or the log
    // alone holds it: the record that entered it names its type, and a
    // record of the host behind the statement says nothing of it.
    let cases = histories.into_iter().flat_map(|history| {
        let entered: [&'static [u8]; 2] = [&[0], &[3]];
        entered
            .into_iter()
            .flat_map(move |entered| [(true, entered, history), (false, entered, history)])
    });
    for (in_pages, entered, (named, steps)) in cases {
        let named = &format!("{named}, in the pages: {in_pages}, entered as {entered:?}, {last:?}");
        let (before, last_step) = steps.split_at(steps.len() - 1);
        // The commits that the open of the store which is cut off
        // finds in its log: those of the history, and before them the
        // commit that enters the base Merk and the one that enters the
        // hosted Merk where no hand-over made pages of those; or the
        // last commit alone, where the store was opened before it.
        let commits = match (last, in_pages) {
            (Last::Opened, _) => 1,
            (Last::Kept, true) => steps.len() as u64,
            (Last::Kept, false) => steps.len() as u64 + 2,
        };
        let made = |dir: &Path| {
            let store = OnDisk::made(dir);
            store.with_a_hosted_merk_of(entered);
            if in_pages {
                store.hand_over();
                assert_eq!(kind(&store), entered, "{named}");
            }
            before.iter().for_each(|step| step(&store));
            let store = store.for_the_last_step(dir, last);
            last_step.iter().for_each(|step| step(&store));
            assert_eq!(store.refused(), [0; 6], "{named}");
            let tried = store.pages.would_recover(&store.session);
            tried.unwrap_or_else(|error| panic!("{named}: the dry run of the open: {error}"));
            store
        };
        let handed = tempfile::tempdir().expect("a directory");
        let store = made(handed.path());
        store.hand_over();
        assert_eq!(kind(&store), [4], "{named}: behind the hand-over");
        assert_eq!(nodes(&store), [Some(ONE), Some(ONE)], "{named}");
        let cut_off = tempfile::tempdir().expect("a directory");
        drop(made(cut_off.path()));
        let store = OnDisk::again(cut_off.path());
        assert_eq!(store.recovered.commits, commits, "{named}");
        assert_eq!(kind(&store), [4], "{named}: behind the open");
        assert_eq!(nodes(&store), [Some(ONE), Some(ONE)], "{named}");
        // What the dry run names is a difference between the log and
        // the views of the session that made the commits: it is asked
        // of the session that is kept.
        if last == Last::Opened {
            continue;
        }
        let unsaid = tempfile::tempdir().expect("a directory");
        let store = OnDisk::made(unsaid.path());
        store.with_a_hosted_merk_of(entered);
        if in_pages {
            store.hand_over();
        }
        plant(Some(Planted::AnewUnsaidToTheLog));
        steps.iter().for_each(|step| step(&store));
        plant(None);
        let why = match store.pages.would_recover(&store.session) {
            Err(WriterError::Recover(why)) => why,
            other => panic!("{named}: the dry run with the rule out: {other:?}"),
        };
        assert!(why.contains("hosts"), "{named}: {why}");
    }
}

/// A record of the log names the tree type of a Merk by one byte, and
/// zero says nothing of the type. A Merk that has another type, by the
/// log or by the pages, is stated anew as a tree of the type whose
/// byte is zero: the commit is refused before anything is appended,
/// since an open would read the type that the Merk had. The
/// transaction is as it was, and commits with a later statement of a
/// type that the log can say. A Merk whose type has that byte is
/// stated anew with it as any other.
#[test]
fn a_merk_that_is_stated_anew_with_the_type_that_the_log_leaves_unsaid_is_refused_at_the_commit() {
    Last::both(a_statement_of_the_type_that_the_log_leaves_unsaid_is_refused);
}

fn a_statement_of_the_type_that_the_log_leaves_unsaid_is_refused(last: Last) {
    let anew = |tree_type: &'static [u8]| {
        [SubtreeWrite::Convert {
            subtree: UNDER,
            tree_type,
            position: Some(0),
        }]
    };
    let dir = tempfile::tempdir().expect("a directory");
    let mut store = OnDisk::made(dir.path());
    store.with_a_hosted_merk();
    store.commit_told(&[], &anew(&[0])).expect("a commit");
    store.commit_told(&[], &anew(&[4])).expect("a commit");
    // With the session kept the type is in the log alone in the first
    // round; with the store opened before the statement the pages have
    // it. In the second round the pages have it both ways.
    for (in_pages, then) in [(false, &[5][..]), (true, &[6][..])] {
        if in_pages {
            store.hand_over();
        }
        store = store.for_the_last_step(dir.path(), last);
        let (txn, pages) = store.begin();
        txn.tell_host(UNDER, || Some(host()));
        let apply = |subtrees: &[SubtreeWrite<'_>]| {
            let batch = Batch {
                subtrees,
                ..Batch::default()
            };
            txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)
        };
        apply(&anew(&[0])).expect("the statement is taken");
        let before = (
            store.session.outstanding_bytes(),
            store.session.view().version(),
        );
        let refused = txn.commit();
        assert!(
            matches!(refused, Err(WriterError::TreeType(_))),
            "{refused:?}"
        );
        let after = (
            store.session.outstanding_bytes(),
            store.session.view().version(),
        );
        assert_eq!(before, after, "nothing is appended and nothing published");
        let later = [SubtreeWrite::Convert {
            subtree: UNDER,
            tree_type: then,
            position: Some(0),
        }];
        apply(&later).expect("a later statement");
        txn.commit().expect("a commit");
        let tried = store.pages.would_recover(&store.session);
        tried.expect("the dry run of the open");
    }
    assert_eq!(store.refused(), [0; 6]);
    drop(store);
    let store = OnDisk::again(dir.path());
    assert_eq!(store.tree_type_under(), [6]);
}

/// The dry run leaves a node out only where a drop record takes it
/// for the views of the session and for the open. With the walk of
/// the views left out, the element whose Merk has another root in the
/// log lies under a drop for the open alone, and is named. And a drop
/// record that the open is made to leave out is named: the drop
/// records stay compared. A node that the views have nothing of is
/// left out only where a drop record of the views takes its Merk too:
/// with the Merks of that walk left out, it is named.
#[test]
fn a_node_under_a_drop_for_one_alone_and_a_drop_record_of_one_alone_are_named() {
    let named = |fault: Planted| {
        let dir = tempfile::tempdir().expect("a directory");
        let store = OnDisk::with_commits_over_two_merks(dir.path(), |store| {
            store.root_of_the_deepest_moves().expect("a commit");
            store
                .tree_above_is_deleted()
                .expect("the delete of the tree");
        });
        plant(Some(fault));
        let tried = store.pages.would_recover(&store.session);
        plant(None);
        assert_eq!(store.pages.spared_under_a_drop(), [0, 0]);
        match tried {
            Err(WriterError::Recover(why)) => why,
            other => panic!("the dry run of the open answers {other:?}"),
        }
    };
    let why = named(Planted::UnderADropForTheOpenAlone);
    assert!(why.contains("by the hand-over and"), "{why}");
    assert!(why.contains("hosts"), "{why}");
    let why = named(Planted::DropLeftOutOfTheOpen);
    assert!(why.contains("the roots that a row names"), "{why}");
    // The node that the first commit made the root of the lower Merk:
    // the views have nothing of it, and the drop takes it for the
    // open. With no Merk taken by the drop records of the views it is
    // named, and the element over it, which both walks still take, is
    // not.
    let why = named(Planted::NoMerkUnderADropForTheViews);
    assert!(why.contains("is gone by the hand-over"), "{why}");
}
