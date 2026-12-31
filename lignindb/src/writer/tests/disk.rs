//! A session over a page store on a file: its commits go to the log of
//! the store, a hand-over makes them pages of it, and a store that is
//! opened with commits which no write-back covers makes them pages
//! before its session is read.

use std::{path::Path, sync::Arc};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        log::{Change, GroupWriter, LogHosting, LogRecord, LogValue, MerkEntry},
        spine::{ValueKind, KIND_LEN},
    },
};
use lignin_io::{
    sim::{CrashPoint, Fault, FaultRule, OpKind, OpSet, SimConfig},
    SimVfs, StdVfs, Vfs,
};
use lignin_tree::layer::{Counter, Entry, Generation, Handle, Identity, Record};

use super::{link, put};
use crate::{
    txn::{
        Batch, HostName, HostPut, Hosted, MerkWrite, NodePut, RootPut, Subtree, SubtreeWrite,
        ValuePut,
    },
    writer::{
        over::Epoch, replay::replay, Base, DiskPages, Made, Namespaces, Recovered, Session, Staged,
        Txn, WriterError,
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
    /// The identity counter of the store's last commit, as the store
    /// that was made or opened gave it.
    counter: Counter,
}

impl OnDisk {
    fn logging(pages: &Arc<DiskPages<Plain>>, session: Session) -> Session {
        let log = Arc::clone(pages);
        let log = move |group: &[u8]| log.append(group).map_err(|error| error.to_string());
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

/// The group of one commit behind the commit `covered`, with the
/// entries that `state` writes of nodes of one Merk.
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
    let laid = replay(&**pages, covered, &own).expect("the change is laid");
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
        let refused = replay(&**pages, covered, &bytes).expect_err("another node lies there");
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
