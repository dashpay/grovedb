//! A session over a page store on a file: its commits go to the log of
//! the store, a hand-over makes them pages of it, and a store that is
//! opened with commits which no write-back covers makes them pages
//! before its session is read.

use std::{path::Path, sync::Arc};

use lignin_io::{StdVfs, Vfs};
use lignin_tree::layer::{Counter, Handle, Identity, Record};

use super::{link, put};
use crate::{
    txn::{
        Batch, HostName, HostPut, Hosted, MerkWrite, NodePut, RootPut, Subtree, SubtreeWrite,
        ValuePut,
    },
    writer::{
        over::Epoch, Base, DiskPages, Made, Namespaces, Recovered, Session, Staged, Txn,
        WriterError,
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

/// A session over a page store in a directory, whose commits go to the
/// store's log.
struct OnDisk {
    pages: Arc<DiskPages<Plain>>,
    session: Session,
    /// What the open made of the commits that no write-back covered.
    recovered: Recovered,
}

impl OnDisk {
    fn logging(pages: &Arc<DiskPages<Plain>>, session: Session) -> Session {
        let log = Arc::clone(pages);
        let log = move |group: &[u8]| log.append(group).map_err(|error| error.to_string());
        session.with_base(ROOT).logging_to(Arc::new(log))
    }

    /// A store that is made in `dir`, with the base Merk entered.
    fn made(dir: &Path) -> Self {
        let vfs: Arc<dyn Vfs> = Arc::new(StdVfs);
        let (pages, begun) = DiskPages::make(vfs, dir, Plain).expect("a store is made");
        assert!(begun.outstanding.is_empty() && begun.version == 0);
        let pages = Arc::new(pages);
        let session = Session::after(begun.covers).over_empty_pages(pages.epoch());
        let store = Self {
            session: Self::logging(&pages, session),
            pages,
            recovered: Recovered::default(),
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
        Self::opened(dir).expect("the store is opened again")
    }

    fn opened(dir: &Path) -> Result<Self, WriterError> {
        let vfs: Arc<dyn Vfs> = Arc::new(StdVfs);
        let (pages, begun) = DiskPages::open(vfs, dir, Plain).expect("a store is opened");
        let pages = Arc::new(pages);
        let session = Session::after(begun.covers).beginning_at(begun.covered);
        let session = session.over_pages(pages.epoch());
        let session = session.with_namespaces(Namespaces::these(std::iter::empty()));
        let session = Self::logging(&pages, session);
        let recovered = pages.recover(&session, &begun)?;
        assert_eq!(session.view().version(), begun.version);
        assert_eq!(session.outstanding_bytes(), 0);
        Ok(Self {
            pages,
            session,
            recovered,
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
        self.commit(&[above, below], &enter).expect("a commit");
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
