//! A Merk over the writer that keeps nothing (`lignindb::writer`), beside
//! the same Merk over the engine's transaction: with what the writer's
//! access tells a handle, and with an access that tells it nothing.

use std::{collections::BTreeMap, sync::atomic::Ordering};

use grovedb_costs::OperationCost;
use grovedb_path::SubtreePath;
use grovedb_storage::{rocksdb_storage::test_utils::TempStorage, Storage, StorageBatch};
use lignin_tree::node::Lease;
use lignindb::{
    txn::WriteTxn,
    writer::{Committed, Counts, WriterError},
};

use super::{
    access::{
        Access, BatchPart, Child, LigninEntryRefused, Location, Prefix, StoredNode, SubtreeChange,
        Walk, Write, Written,
    },
    flat::{FlatAccess, FlatWalk},
    tests::{apply, version, Lignin, Outcome, NO_VALUE_DEFINED_COST},
    LigninBatch, LigninEntry, LigninHost, LigninMove, LigninNodeStore, LigninSettled,
    LigninSnapshot, LigninSubtree, LigninUnkept, LigninView,
};
use crate::{
    cost_model::Keyspace, store::NodeStore, CryptoHash, Error, Merk, Op, TreeFeatureType, TreeType,
};

const ROOT: LigninSubtree = LigninSubtree::alone([0; 32]);

/// The writer's access with none of the methods overridden that have a
/// default: it tells a handle no stamp, does not say that the places it
/// states name the children, gives no version of a read, and takes no
/// place that a handle tells it.
struct Plain<'a, 's>(&'a LigninUnkept<'s>);

impl FlatAccess for Plain<'_, '_> {
    fn records<'a>(
        &'a self,
        keyspace: Keyspace,
        subtree: &Prefix,
    ) -> Result<Box<dyn FlatWalk + 'a>, Error> {
        self.0.records(keyspace, subtree)
    }
}

impl Access for Plain<'_, '_> {
    fn cursor<'a>(&'a self, subtree: &Prefix) -> Result<Box<dyn Walk + 'a>, Error> {
        self.0.cursor(subtree)
    }

    fn node(
        &self,
        subtree: &Prefix,
        key: &[u8],
        hint: Option<Location>,
        with_value: bool,
    ) -> Result<Option<StoredNode>, Error> {
        self.0.node(subtree, key, hint, with_value)
    }

    fn committed_node(&self, subtree: &Prefix, key: &[u8]) -> Result<Option<StoredNode>, Error> {
        self.0.committed_node(subtree, key)
    }

    fn child(&self, subtree: &Prefix, parent: Location, left: bool) -> Result<Child, Error> {
        self.0.child(subtree, parent, left)
    }

    fn subtree(&self, subtree: &Prefix) -> Result<Option<LigninEntry>, Error> {
        self.0.subtree(subtree)
    }

    fn record(
        &self,
        keyspace: Keyspace,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        Access::record(self.0, keyspace, subtree, key)
    }

    fn committed_record(
        &self,
        keyspace: Keyspace,
        subtree: &Prefix,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, Error> {
        self.0.committed_record(keyspace, subtree, key)
    }

    fn apply(&self, write: &Write) -> Result<Written, Error> {
        self.0.apply(write)
    }

    fn apply_parts(
        &self,
        parts: &[&dyn BatchPart],
        enters: &[(usize, SubtreeChange)],
        entry: &mut Option<LigninEntryRefused>,
    ) -> Result<Vec<Written>, Error> {
        self.0.apply_parts(parts, enters, entry)
    }

    fn name_hosted(&self, hosts: &[LigninHost]) -> Result<(), Error> {
        self.0.name_hosted(hosts)
    }

    fn set_pending(&self, subtree: &Prefix, key: &[u8], pending: bool) -> Result<(), Error> {
        self.0.set_pending(subtree, key, pending)
    }
}

fn be(n: u64) -> Vec<u8> {
    n.to_be_bytes().to_vec()
}

/// The value that the put of `round` gives the node with `key`.
fn value_of(key: u64, round: u64) -> Vec<u8> {
    [be(key), be(round), vec![7; (key % 40) as usize]].concat()
}

fn put(key: u64, round: u64) -> (Vec<u8>, Op) {
    let value = value_of(key, round);
    (be(key), Op::Put(value, TreeFeatureType::BasicMerkNode))
}

fn open<'db>(
    view: LigninView<'db>,
    staged: Option<&'db LigninBatch>,
    root: Option<Vec<u8>>,
) -> Merk<LigninNodeStore<'db>> {
    let store = LigninNodeStore::deferred(view, ROOT, staged);
    let tree_type = TreeType::NormalTree;
    Merk::open_layered_with_root_key(store, root, tree_type, NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the Merk opens")
}

/// What a batch left: the root's key and hash, what the batch cost, and
/// every node of the Merk as a handle that is opened after it reads it,
/// from the root along the links.
type Left = (
    Option<Vec<u8>>,
    CryptoHash,
    OperationCost,
    Vec<(Vec<u8>, Vec<u8>)>,
);

/// Applies `batch` to the Merk under `root` through `view`, in one
/// batch of the store, and reads the Merk again. The cost is Merk's and
/// the batch's.
fn write(view: LigninView<'_>, root: &mut Option<Vec<u8>>, batch: &[(Vec<u8>, Op)]) -> Left {
    let staged = LigninBatch::new();
    let mut merk = open(view, Some(&staged), root.clone());
    let mut cost = apply(&mut merk, batch);
    let hash = merk.root_hash().unwrap();
    *root = merk.root_key();
    drop(merk);
    let applied = staged.apply(view);
    cost += applied.cost;
    applied.value.expect("the batch is applied");
    (root.clone(), hash, cost, read(view, root))
}

/// Every node of the Merk under `root`, as a handle that is opened now
/// reads it through `view`, from the root along the links.
fn read(view: LigninView<'_>, root: &Option<Vec<u8>>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let reader = LigninNodeStore::deferred(view, ROOT, None);
    let mut found = Vec::new();
    let mut ahead: Vec<Vec<u8>> = root.clone().into_iter().collect();
    while let Some(key) = ahead.pop() {
        let node = reader
            .get_node(&key, NO_VALUE_DEFINED_COST, version())
            .unwrap()
            .expect("the node is read")
            .expect("a node that is linked is stored");
        for left in [true, false] {
            ahead.extend(node.link(left).map(|link| link.key().to_vec()));
        }
        found.push((key, node.encode()));
    }
    found.sort();
    found
}

/// The Merk of 150 nodes that these tests write over, committed, with
/// the key of its root.
fn grown(lignin: &Lignin) -> Option<Vec<u8>> {
    let mut root = None;
    let transaction = lignin.path().begin();
    let first: Vec<_> = (0..150).map(|key| put(key * 2, 0)).collect();
    write((&transaction).into(), &mut root, &first);
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    root
}

/// Two operations of one batch write one Merk, each through a handle of
/// its own that reads the Merk as it was before the batch: for each key
/// the later operation's write stands, as in a storage batch. The second
/// change set meets the first in the batch, so neither is kept beside the
/// engine's batch, and what the writer that keeps nothing is left with
/// is what the engine's transaction is left with, at the same cost.
#[test]
fn a_merk_that_two_operations_of_one_batch_write_is_left_as_the_engine_s_batch_has_it() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let root = grown(&lignin);
    // Values are replaced and no key is made or removed, so every link
    // of either change set leads to a node that is there.
    let first: Vec<_> = (0..20).map(|at| put(at * 14, 1)).collect();
    let second: Vec<_> = (0..13).map(|at| put(at * 22, 2)).collect();
    let twice = |view: LigninView<'_>| {
        let staged = LigninBatch::new();
        let mut cost = OperationCost::default();
        for batch in [&first, &second] {
            let mut merk = open(view, Some(&staged), root.clone());
            cost += apply(&mut merk, batch);
            drop(merk);
            staged.next_operation();
        }
        let applied = staged.apply(view);
        cost += applied.cost;
        applied.value.expect("the batch is applied");
        (cost, read(view, &root))
    };
    let wanted = {
        let transaction = path.begin();
        twice((&transaction).into())
    };
    let session = path.keep_nothing().expect("a session over the pages");
    let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
    let unkept = LigninUnkept::new(base, session.begin());
    let got = twice((&unkept).into());
    assert_eq!(got.0, wanted.0, "the cost");
    assert_eq!(got.1, wanted.1, "the nodes");
    let ended = unkept.txn().commit();
    assert!(matches!(ended, Ok(Committed::Published(_))), "{ended:?}");
}

/// A batch of the writer that keeps nothing holds the change set of a
/// Merk beside its resolved batch. A statement of whoever applies the
/// batch that changes what is handed over puts the change set into the
/// resolved batch, and the batch is applied to the same Merk at the same
/// cost.
#[test]
fn a_statement_after_the_settle_takes_the_change_set_into_the_resolved_batch() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let root = grown(&lignin);
    let batch: Vec<_> = (0..12)
        .map(|at| put(at * 26, 1))
        .chain((0..6).map(|at| put(at * 34 + 1, 1)))
        .collect();
    let mut batch = batch;
    batch.sort_by(|one, other| one.0.cmp(&other.0));
    let through = |stated: bool| {
        let session = path.keep_nothing().expect("a session over the pages");
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        let unkept = LigninUnkept::new(base, session.begin());
        let view: LigninView<'_> = (&unkept).into();
        let staged = LigninBatch::new();
        let mut merk = open(view, Some(&staged), root.clone());
        let mut cost = apply(&mut merk, &batch);
        let root = merk.root_key();
        drop(merk);
        let settled = staged.settle(view);
        cost += settled.cost;
        let mut settled = settled.value.expect("the batch is settled");
        assert_eq!(settled.kept_beside(), 1);
        if stated {
            settled.host(&LigninHost {
                subtree: [9; 32],
                key: b"host".to_vec(),
                hosted: vec![ROOT.prefix],
            });
            assert_eq!(settled.kept_beside(), 0);
        }
        let applied = LigninSettled::apply(vec![settled], view, &[]);
        cost += applied.cost;
        applied.value.expect("the batch is applied");
        (cost, read(view, &root), unkept.txn().commit())
    };
    let plain = through(false);
    assert!(
        matches!(plain.2, Ok(Committed::Published(_))),
        "{:?}",
        plain.2
    );
    assert_eq!(through(true), plain);
}

/// Six batches over a Merk of 150 nodes: each replaces values, makes
/// nodes among the old ones and after them.
fn rounds(view: LigninView<'_>, mut root: Option<Vec<u8>>) -> Vec<Left> {
    let batch = |round: u64| -> Vec<(Vec<u8>, Op)> {
        let replaced = (0..12).map(|at| put((round * 37 + at * 11) % 150 * 2, round));
        let among = (0..6).map(|at| put((round * 53 + at * 17) % 150 * 2 + 1, round));
        let after = (0..4).map(|at| put(1000 + round * 10 + at, round));
        let mut batch: Vec<_> = replaced.chain(among).chain(after).collect();
        batch.sort_by(|one, other| one.0.cmp(&other.0));
        batch.dedup_by(|one, other| one.0 == other.0);
        batch
    };
    (1..=6)
        .map(|round| write(view, &mut root, &batch(round)))
        .collect()
}

/// What a session counted: the batches it applied, those of them by
/// key, and the reads by key.
fn counted(counts: &Counts) -> (u64, u64, u64) {
    let of = |count: &std::sync::atomic::AtomicU64| count.load(Ordering::Relaxed);
    (
        of(&counts.applications),
        of(&counts.by_key_applications),
        of(&counts.by_key),
    )
}

/// Six batches over a Merk of 150 nodes, through the writer that keeps
/// nothing with what its access tells a handle: each is applied as its
/// handle read, to the Merk and at the cost that the engine's transaction
/// has, and the commit is taken.
#[test]
fn six_batches_through_the_writer_leave_what_the_engine_s_transaction_leaves() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let root = grown(&lignin);
    let wanted = {
        let transaction = path.begin();
        rounds((&transaction).into(), root.clone())
    };
    let session = path.keep_nothing().expect("a session over the pages");
    let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
    let unkept = LigninUnkept::new(base, session.begin());
    let got = rounds((&unkept).into(), root.clone());
    assert_eq!(got.len(), wanted.len());
    for (round, (got, wanted)) in got.iter().zip(&wanted).enumerate() {
        assert_eq!(got.0, wanted.0, "the root after batch {round}");
        assert_eq!(got.1, wanted.1, "the root hash after batch {round}");
        assert_eq!(got.2, wanted.2, "the cost of batch {round}");
        assert_eq!(got.3, wanted.3, "the nodes after batch {round}");
    }
    let (batches, by_key, _) = counted(session.counts());
    assert_eq!((batches, by_key), (6, 0));
    let ended = unkept.txn().commit();
    assert!(matches!(ended, Ok(Committed::Published(_))), "{ended:?}");
}

/// The naming of a Merk in its host, which a restore asks for where it
/// hands a Merk over under an element, is refused by name. The writer
/// states a Merk with the put of its host's node, and a naming with no
/// such put would answer for a record that was not written.
#[test]
fn the_naming_of_a_merk_in_its_host_is_refused_by_name() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let _ = grown(&lignin);
    let session = path.keep_nothing().expect("a session over the pages");
    let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
    let unkept = LigninUnkept::new(base, session.begin());
    let handle = LigninNodeStore::immediate(&unkept, ROOT);
    let refused = handle.name_hosted(&be(2), &[[7; 32]], &[]);
    let refused = refused.expect_err("the naming is not taken").to_string();
    assert!(
        refused.contains("does not take the naming of a Merk in its host"),
        "{refused}"
    );
}

/// An access that overrides none of the methods that have a default
/// tells a handle no stamp and no places of children. A batch that states
/// every value is applied by key, to the Merk and at the cost that the
/// engine's transaction has, and is committed. A batch that keeps a
/// value is refused by name where it is applied: the read of the value
/// it keeps cannot be dated. Nothing of it is taken.
#[test]
fn an_access_that_tells_a_handle_nothing_writes_by_key_and_keeps_no_value() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let first: Vec<_> = (0..150).map(|key| put(key * 2, 0)).collect();
    let wanted = {
        let transaction = path.begin();
        write((&transaction).into(), &mut None, &first)
    };
    let session = path.keep_nothing().expect("a session over the pages");
    let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
    let unkept = LigninUnkept::new(base, session.begin());
    let told_nothing = Plain(&unkept);
    let view = LigninView(&told_nothing);
    let mut root = None;
    let got = write(view, &mut root, &first);
    assert_eq!(got.0, wanted.0, "the root");
    assert_eq!(got.1, wanted.1, "the root hash");
    assert_eq!(got.2, wanted.2, "the cost");
    assert_eq!(got.3, wanted.3, "the nodes");
    let (batches, by_key, reads_by_key) = counted(session.counts());
    assert_eq!((batches, by_key), (1, 1));
    assert!(reads_by_key > 0, "the children are found by key");
    let ended = unkept.txn().commit();
    assert!(matches!(ended, Ok(Committed::Published(_))), "{ended:?}");
    // A value is replaced: the nodes above it keep theirs.
    let staged = LigninBatch::new();
    let mut merk = open(view, Some(&staged), root.clone());
    apply(&mut merk, &[put(2, 1)]);
    drop(merk);
    let refused = staged
        .apply(view)
        .value
        .expect_err("the batch keeps a value");
    let refused = format!("{refused:?}");
    assert!(refused.contains("names no handle of the read"), "{refused}");
    assert_eq!(read(view, &root), got.3, "nothing of the batch is taken");
    assert_eq!(unkept.txn().commit(), Ok(Committed::Empty));
}

/// What a cursor of a handle over `view` shows of the Merk at the root:
/// each key with the bytes of its record from the first key on, the
/// keys from the last back, the key that a seek to `sought` comes to
/// each way, and what all of it cost.
#[allow(clippy::type_complexity)]
fn under_a_cursor(
    view: LigninView<'_>,
    sought: u64,
) -> (
    Vec<(Vec<u8>, Vec<u8>)>,
    Vec<Vec<u8>>,
    [Option<Vec<u8>>; 2],
    OperationCost,
) {
    use crate::store::NodeCursor;

    let store = LigninNodeStore::deferred(view, ROOT, None);
    let mut cost = OperationCost::default();
    let mut cursor = store.cursor();
    let mut forward = Vec::new();
    cursor.seek_to_first().unwrap_add_cost(&mut cost);
    while cursor.valid().unwrap_add_cost(&mut cost) {
        let key = cursor.key().unwrap_add_cost(&mut cost).map(<[u8]>::to_vec);
        let record = cursor
            .value()
            .unwrap_add_cost(&mut cost)
            .map(<[u8]>::to_vec);
        forward.push((key.expect("a key"), record.expect("a record")));
        cursor.next().unwrap_add_cost(&mut cost);
        cursor.status().expect("the cursor steps");
    }
    let mut back = Vec::new();
    cursor.seek_to_last().unwrap_add_cost(&mut cost);
    while cursor.valid().unwrap_add_cost(&mut cost) {
        let key = cursor.key().unwrap_add_cost(&mut cost).map(<[u8]>::to_vec);
        back.push(key.expect("a key"));
        cursor.prev().unwrap_add_cost(&mut cost);
        cursor.status().expect("the cursor steps back");
    }
    cursor.seek(be(sought)).unwrap_add_cost(&mut cost);
    let ahead = cursor.key().unwrap_add_cost(&mut cost).map(<[u8]>::to_vec);
    cursor.seek_for_prev(be(sought)).unwrap_add_cost(&mut cost);
    let behind = cursor.key().unwrap_add_cost(&mut cost).map(<[u8]>::to_vec);
    cursor.status().expect("the cursor seeks");
    (forward, back, [ahead, behind], cost)
}

/// A cursor of a handle over the writer that keeps nothing shows what a
/// cursor of a handle over the engine's transaction shows, at the same
/// cost: over the committed Merk, with the transaction's own puts and
/// removals, and after the commit of those through a new transaction.
/// A cursor that was opened before a commit beside its transaction
/// shows the Merk as it was committed at its open.
#[test]
fn a_cursor_over_the_writer_shows_what_the_engine_s_cursor_shows() {
    let through = |writer: bool| {
        let lignin = Lignin::new();
        let path = lignin.path();
        let mut root = grown(&lignin);
        let session = path.keep_nothing().expect("a session over the pages");
        let begin = || match writer {
            true => {
                let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
                Side::Writer(LigninUnkept::new(base, session.begin()))
            }
            false => Side::Engine(&lignin, Box::new(path.begin())),
        };
        let mut shown = Vec::new();
        let first = begin();
        shown.push(under_a_cursor(first.view(), 101));
        // Its own writes: nodes that are made, replaced and removed.
        let batch = [
            put(3, 1),
            put(100, 1),
            put(101, 1),
            (be(102), Op::Delete),
            (be(298), Op::Delete),
            put(1000, 1),
        ];
        write(first.view(), &mut root, &batch);
        shown.push(under_a_cursor(first.view(), 101));
        shown.push(under_a_cursor(first.view(), 298));
        // A cursor that another transaction opens before the commit.
        let beside = begin();
        let held = {
            use crate::store::NodeCursor;
            let store = LigninNodeStore::deferred(beside.view(), ROOT, None);
            let mut cursor = store.cursor();
            cursor.seek(be(100)).unwrap();
            assert_eq!(first.commit(), Ended::Published);
            let mut keys = Vec::new();
            while cursor.valid().unwrap() {
                keys.push(cursor.key().unwrap().map(<[u8]>::to_vec).expect("a key"));
                if keys.len() == 4 {
                    break;
                }
                cursor.next().unwrap();
                cursor.status().expect("the cursor steps");
            }
            keys
        };
        assert_eq!(held, [be(100), be(102), be(104), be(106)], "{writer}");
        // And one that it opens afterwards.
        shown.push(under_a_cursor(beside.view(), 101));
        drop(beside);
        let after = begin();
        shown.push(under_a_cursor(after.view(), 1000));
        shown
    };
    let (wanted, got) = (through(false), through(true));
    assert_eq!(got.len(), wanted.len());
    for (at, (got, wanted)) in got.iter().zip(&wanted).enumerate() {
        assert_eq!(got.0, wanted.0, "the records, forward, of the walk {at}");
        assert_eq!(got.1, wanted.1, "the keys, back, of the walk {at}");
        assert_eq!(got.2, wanted.2, "the seeks of the walk {at}");
        assert_eq!(got.3, wanted.3, "the cost of the walk {at}");
    }
    // The walks are of what they say: 150 nodes before the writes, and
    // with them three more and two fewer.
    assert_eq!(wanted[0].0.len(), 150);
    assert_eq!(wanted[1].0.len(), 151);
    assert_eq!(wanted[1].2, [Some(be(101)), Some(be(101))]);
    assert_eq!(wanted[2].2, [Some(be(1000)), Some(be(296))]);
}

/// What the cursor of the flat records of the data keyspace of the
/// Merk's subtree shows through `view`: every key with its bytes from
/// the first on, and the keys from the last back.
fn under_the_flat_cursor(view: LigninView<'_>) -> (Vec<(Vec<u8>, Vec<u8>)>, Vec<Vec<u8>>) {
    use grovedb_storage::{FlatStore, RawIterator};

    let store = LigninNodeStore::deferred(view, ROOT, None);
    let mut cursor = FlatStore::cursor(&store);
    let mut forward = Vec::new();
    cursor.seek_to_first().unwrap();
    while cursor.valid().unwrap() {
        let key = cursor.key().unwrap().map(<[u8]>::to_vec);
        let record = cursor.value().unwrap().map(<[u8]>::to_vec);
        forward.push((key.expect("a key"), record.expect("a record")));
        cursor.next().unwrap();
        cursor.status().expect("the cursor steps");
    }
    let mut back = Vec::new();
    cursor.seek_to_last().unwrap();
    while cursor.valid().unwrap() {
        back.push(cursor.key().unwrap().map(<[u8]>::to_vec).expect("a key"));
        cursor.prev().unwrap();
        cursor.status().expect("the cursor steps back");
    }
    (forward, back)
}

/// A key of the data keyspace holds one record on the writer that keeps
/// nothing, as it does on an engine with one record for a key: the
/// cursor of the flat records of a Merk's subtree shows every node of
/// the Merk as the record Merk makes of it, which is what the cursor of
/// the nodes shows, and a read of a flat record under the key of a node
/// answers with that record. So it is over the nodes of the pages, with
/// the transaction's own puts and a removal, and after their commit
/// through a new transaction.
#[test]
fn the_flat_cursor_and_the_flat_read_show_a_node_as_the_record_merk_makes_of_it() {
    use grovedb_storage::FlatStore;

    let lignin = Lignin::new();
    let path = lignin.path();
    let mut root = grown(&lignin);
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        Side::Writer(LigninUnkept::new(base, session.begin()))
    };
    let one_line = |view: LigninView<'_>, nodes: usize, stage: &str| {
        let (by_node, back, ..) = under_a_cursor(view, 0);
        let (by_record, back_by_record) = under_the_flat_cursor(view);
        assert_eq!(by_node.len(), nodes, "{stage}");
        assert_eq!(by_record, by_node, "the records, forward, {stage}");
        assert_eq!(back_by_record, back, "the keys, back, {stage}");
        let store = LigninNodeStore::deferred(view, ROOT, None);
        for (key, record) in &by_node {
            let read = FlatStore::get(&store, key).unwrap().expect("a read");
            assert_eq!(read.as_ref(), Some(record), "under {key:?}, {stage}");
        }
        for absent in [be(1), be(102), be(5000)] {
            if by_node.iter().all(|(key, _)| *key != absent) {
                let read = FlatStore::get(&store, &absent).unwrap().expect("a read");
                assert_eq!(read, None, "no record under {absent:?}, {stage}");
            }
        }
    };
    let first = begin();
    one_line(first.view(), 150, "the nodes of the pages");
    let batch = [put(3, 1), put(100, 1), (be(102), Op::Delete), put(1000, 1)];
    write(first.view(), &mut root, &batch);
    one_line(first.view(), 151, "with its own puts and a removal");
    assert_eq!(first.commit(), Ended::Published);
    one_line(begin().view(), 151, "after the commit");
}

/// A transaction of the engine, or one of the writer that keeps nothing:
/// a sequence of several transactions is made on either.
enum Side<'a> {
    Engine(&'a Lignin, Box<WriteTxn<'a>>),
    Writer(LigninUnkept<'a>),
}

/// How the commit of a [`Side`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Empty,
    Conflict,
    Published,
}

impl Side<'_> {
    fn view(&self) -> LigninView<'_> {
        match self {
            Self::Engine(_, transaction) => (&**transaction).into(),
            Self::Writer(unkept) => unkept.into(),
        }
    }

    fn commit(&self) -> Ended {
        match self {
            Self::Engine(lignin, transaction) => match lignin.commit(transaction) {
                Outcome::Empty => Ended::Empty,
                Outcome::Conflict => Ended::Conflict,
                Outcome::Committed(_) => Ended::Published,
            },
            Self::Writer(unkept) => match unkept.txn().commit() {
                Ok(Committed::Empty) => Ended::Empty,
                Ok(Committed::Published(_)) => Ended::Published,
                Err(WriterError::Conflict) => Ended::Conflict,
                Err(refused) => panic!("the transaction commits: {refused:?}"),
            },
        }
    }

    fn set_savepoint(&self) {
        match self {
            Self::Engine(_, transaction) => transaction.set_savepoint().expect("a savepoint"),
            Self::Writer(unkept) => unkept.txn().set_savepoint().expect("a savepoint"),
        }
    }

    fn rollback_to_savepoint(&self) {
        match self {
            Self::Engine(_, transaction) => {
                (transaction.rollback_to_savepoint()).expect("a rollback")
            }
            Self::Writer(unkept) => (unkept.txn().rollback_to_savepoint()).expect("a rollback"),
        }
    }
}

/// The value of the node with `key`, as a handle that is opened now
/// reads it through `view`.
fn value(view: LigninView<'_>, key: u64) -> Option<Vec<u8>> {
    let reader = LigninNodeStore::deferred(view, ROOT, None);
    let node = reader
        .get_node(&be(key), NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the node is read");
    node.map(|node| node.value_as_slice().to_vec())
}

/// Commits a Merk of one node, with the key 1, through the engine.
fn one_node(lignin: &Lignin) {
    let transaction = lignin.path().begin();
    write((&transaction).into(), &mut None, &[put(1, 0)]);
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
}

/// How a write through a handle ended whose node two commits had made
/// again ([`moved_twice`]).
#[derive(Debug, PartialEq)]
struct Moved {
    /// What the handle's batch cost: Merk's cost and the batch's.
    cost: OperationCost,
    /// The refusal of the batch, where it was not applied.
    applied: Result<(), String>,
    /// How the commit of the handle's transaction ended.
    ended: Ended,
    /// The Merk's nodes as a transaction that is begun afterwards reads
    /// them, from the root along the links.
    nodes: Vec<(Vec<u8>, Vec<u8>)>,
    /// The values of the keys 1 and 2 then.
    values: [Option<Vec<u8>>; 2],
}

/// Over the Merk of [`one_node`]: a handle of one transaction reads the
/// node and is held; two other transactions, one after the other, each
/// remove the node, make it again with a value of their own and commit;
/// the handle then writes. With `stated` it puts the node with a value of
/// its own. Without, it puts a second node under the first, so the first
/// is written with the value that the handle read.
fn moved_twice<'a>(begin: &dyn Fn() -> Side<'a>, stated: bool) -> Moved {
    let root = Some(be(1));
    let mine = begin();
    let staged = LigninBatch::new();
    let mut held = open(mine.view(), Some(&staged), root.clone());
    for round in [1, 2] {
        let other = begin();
        let mut theirs = root.clone();
        let removed = write(other.view(), &mut theirs, &[(be(1), Op::Delete)]);
        assert!(removed.3.is_empty(), "round {round}: the Merk is empty");
        write(other.view(), &mut theirs, &[put(1, round)]);
        assert_eq!(theirs, root, "round {round}");
        assert_eq!(other.commit(), Ended::Published, "round {round}");
    }
    let batch = match stated {
        true => put(1, 9),
        false => put(2, 9),
    };
    let mut cost = apply(&mut held, &[batch]);
    assert_eq!(held.root_key(), root);
    drop(held);
    let applied = staged.apply(mine.view());
    cost += applied.cost;
    let applied = (applied.value.map(drop)).map_err(|refused| format!("{refused:?}"));
    let ended = mine.commit();
    let after = begin();
    Moved {
        cost,
        applied,
        ended,
        nodes: read(after.view(), &root),
        values: [1, 2].map(|key| value(after.view(), key)),
    }
}

/// A handle reads a node and is held while two commits of other
/// transactions each remove the node and make it again. A write through
/// the handle is then a write of the node that the key has now:
///
/// - with a value of its own it is committed, and the node has that
///   value;
/// - with the value that the handle read, it keeps a value that commits
///   have written since the read: the commit is refused as a conflict
///   (`transactions.md` CF2a), and the node stays as the second commit
///   made it.
///
/// The writer that keeps nothing takes the handle's batch by key, and
/// ends as the engine's transactions end, at the same cost.
#[test]
fn a_handle_writes_a_node_that_two_commits_have_removed_and_made_again() {
    for stated in [true, false] {
        let engine = Lignin::new();
        one_node(&engine);
        let wanted = moved_twice(
            &|| Side::Engine(&engine, Box::new(engine.path().begin())),
            stated,
        );

        let lignin = Lignin::new();
        one_node(&lignin);
        let path = lignin.path();
        let session = path.keep_nothing().expect("a session over the pages");
        let begin = || {
            let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
            Side::Writer(LigninUnkept::new(base, session.begin()))
        };
        let got = moved_twice(&begin, stated);
        assert_eq!(got, wanted, "stated: {stated}");
        assert_eq!(got.applied, Ok(()), "stated: {stated}");
        let (ended, left) = match stated {
            true => (Ended::Published, value_of(1, 9)),
            false => (Ended::Conflict, value_of(1, 2)),
        };
        assert_eq!(got.ended, ended, "stated: {stated}");
        assert_eq!(got.values, [Some(left), None], "stated: {stated}");
        assert_eq!(got.nodes.len(), 1, "stated: {stated}");
        // Of the five batches, the handle's alone met a stamp that had
        // changed since its handle was opened.
        let (batches, by_key, _) = counted(session.counts());
        assert_eq!((batches, by_key), (5, 1), "stated: {stated}");
    }
}

/// The key that the node with `key` links on its right, as a handle
/// that is opened now reads the node through `view`: `None` where the
/// key has no node.
fn right_of(view: LigninView<'_>, key: u64) -> Option<Option<Vec<u8>>> {
    let reader = LigninNodeStore::deferred(view, ROOT, None);
    let node = reader
        .get_node(&be(key), NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the node is read");
    node.map(|node| node.link(false).map(|link| link.key().to_vec()))
}

/// How a batch that removes a node and links it ended
/// ([`removed_and_linked`]).
#[derive(Debug, PartialEq)]
struct Linked {
    /// What the two operations and their batch cost.
    cost: OperationCost,
    /// Whether the batch was refused.
    refused: bool,
    /// The values of the keys 2, 4 and 6 as the transaction reads them
    /// after it.
    values: [Option<Vec<u8>>; 3],
    /// The key that the root links on its right then.
    right: Option<Option<Vec<u8>>>,
    /// What the put of the root afterwards cost, with its batch, and
    /// whether that batch was refused.
    after: (OperationCost, bool),
    /// How the commit ended.
    ended: Ended,
    /// The Merk's nodes as a transaction that is begun afterwards reads
    /// them.
    nodes: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Over a Merk of the keys 2, 4 and 6, with 4 as its root: one batch of
/// two operations, each through a handle of its own that reads the Merk
/// as it was before the batch. The first removes 6. The second puts 2,
/// and with it writes the root with the links its handle read, the one
/// to 6 among them. The batch holds one outcome for each key
/// (`transactions.md` GM0): the root of the second operation, and the
/// removal of 6. Then the root is put through a handle that reads now,
/// and the transaction is committed. The refusal of the batch is given
/// back as text.
///
/// With `met` the transaction has written the node 2 before, and a
/// commit of another transaction has written it since: the records of
/// the transaction may no longer fit together (WT7b).
fn removed_and_linked<'a>(begin: &dyn Fn() -> Side<'a>, met: bool) -> (Linked, String) {
    let root = Some(be(4));
    let mine = begin();
    let view = mine.view();
    if met {
        write(view, &mut root.clone(), &[put(2, 5)]);
        let other = begin();
        write(other.view(), &mut root.clone(), &[put(2, 7)]);
        assert_eq!(other.commit(), Ended::Published);
    }
    let staged = LigninBatch::new();
    let mut cost = OperationCost::default();
    for batch in [vec![(be(6), Op::Delete)], vec![put(2, 1)]] {
        let mut merk = open(view, Some(&staged), root.clone());
        cost += apply(&mut merk, &batch);
        assert_eq!(merk.root_key(), root);
        drop(merk);
        staged.next_operation();
    }
    let applied = staged.apply(view);
    cost += applied.cost;
    let refusal = applied.value.err().map(|refused| format!("{refused:?}"));
    let values = [2, 4, 6].map(|key| value(view, key));
    let right = right_of(view, 4);
    let staged = LigninBatch::new();
    let mut merk = open(view, Some(&staged), root.clone());
    let mut after = apply(&mut merk, &[put(4, 2)]);
    drop(merk);
    let applied = staged.apply(view);
    after += applied.cost;
    let after = (after, applied.value.is_err());
    let ended = mine.commit();
    let later = begin();
    let linked = Linked {
        cost,
        refused: refusal.is_some(),
        values,
        right,
        after,
        ended,
        nodes: read(later.view(), &root),
    };
    (linked, refusal.unwrap_or_default())
}

/// A Merk of the keys 2, 4 and 6, committed through the engine.
fn three_nodes(lignin: &Lignin) {
    let transaction = lignin.path().begin();
    let mut root = None;
    let nodes = [put(2, 0), put(4, 0), put(6, 0)];
    write((&transaction).into(), &mut root, &nodes);
    assert_eq!(root, Some(be(4)));
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
}

/// A batch whose operations together remove a node and put its parent
/// with the link to it is refused, and nothing of it is taken: the tree
/// it would leave links a key with no node. So it is on the engine's
/// transaction, which finds a pointer at a cell that the write removes,
/// and on the writer that keeps nothing, which finds a link to a child
/// that the change set removes. Both charge the same, and the Merk is
/// written and committed afterwards as if the batch had not been.
#[test]
fn a_batch_that_removes_a_node_and_links_it_is_refused_and_takes_nothing() {
    let engine = Lignin::new();
    three_nodes(&engine);
    let (wanted, by_the_engine) = removed_and_linked(
        &|| Side::Engine(&engine, Box::new(engine.path().begin())),
        false,
    );
    assert!(
        by_the_engine.contains("which the write removes"),
        "{by_the_engine}"
    );

    let lignin = Lignin::new();
    three_nodes(&lignin);
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        Side::Writer(LigninUnkept::new(base, session.begin()))
    };
    let (got, by_the_writer) = removed_and_linked(&begin, false);
    assert!(
        by_the_writer.contains("a link names a child the Merk"),
        "{by_the_writer}"
    );
    assert_eq!(got, wanted);
    assert!(got.refused);
    assert_eq!(
        got.values,
        [
            Some(value_of(2, 0)),
            Some(value_of(4, 0)),
            Some(value_of(6, 0))
        ]
    );
    assert_eq!(got.right, Some(Some(be(6))));
    assert!(!got.after.1);
    assert_eq!(got.ended, Ended::Published);
    assert_eq!(got.nodes.len(), 3);
}

/// The same batch in a transaction that a commit has met: what the
/// writer that keeps nothing does with it is what the engine's
/// transaction does, at the same cost, and the commit is refused as a
/// conflict on both.
#[test]
fn a_batch_that_removes_a_node_and_links_it_in_a_transaction_that_a_commit_met() {
    let engine = Lignin::new();
    three_nodes(&engine);
    let (wanted, by_the_engine) = removed_and_linked(
        &|| Side::Engine(&engine, Box::new(engine.path().begin())),
        true,
    );

    let lignin = Lignin::new();
    three_nodes(&lignin);
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        Side::Writer(LigninUnkept::new(base, session.begin()))
    };
    let (got, by_the_writer) = removed_and_linked(&begin, true);
    println!("the engine: {wanted:?}\n  {by_the_engine}");
    println!("the writer: {got:?}\n  {by_the_writer}");
    assert_eq!(got, wanted);
    assert_eq!(got.ended, Ended::Conflict);
    assert_eq!(got.nodes.len(), 3);
}

/// A Merk of `subtree`, opened with `root` through `view`.
fn open_in<'db>(
    view: LigninView<'db>,
    subtree: &LigninSubtree,
    staged: Option<&'db LigninBatch>,
    root: Option<Vec<u8>>,
) -> Merk<LigninNodeStore<'db>> {
    let store = LigninNodeStore::deferred(view, subtree.clone(), staged);
    let tree_type = TreeType::NormalTree;
    Merk::open_layered_with_root_key(store, root, tree_type, NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the Merk opens")
}

/// The root Merk under `root` on a handle that writes at once.
fn open_at_once<'db>(view: LigninView<'db>, root: &Option<Vec<u8>>) -> Merk<LigninNodeStore<'db>> {
    let store = LigninNodeStore::immediate(view, ROOT);
    let tree_type = TreeType::NormalTree;
    let root = root.clone();
    Merk::open_layered_with_root_key(store, root, tree_type, NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the Merk opens")
}

/// Every node of the Merk of `subtree` under `root`, as a handle that is
/// opened now reads it through `view`, from the root along the links.
fn read_in(
    view: LigninView<'_>,
    subtree: &LigninSubtree,
    root: &Option<Vec<u8>>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let reader = LigninNodeStore::deferred(view, subtree.clone(), None);
    let mut found = Vec::new();
    let mut ahead: Vec<Vec<u8>> = root.clone().into_iter().collect();
    while let Some(key) = ahead.pop() {
        let node = reader
            .get_node(&key, NO_VALUE_DEFINED_COST, version())
            .unwrap()
            .expect("the node is read")
            .expect("a node that is linked is stored");
        for left in [true, false] {
            ahead.extend(node.link(left).map(|link| link.key().to_vec()));
        }
        found.push((key, node.encode()));
    }
    found.sort();
    found
}

/// What the writes of [`hosted_merk`] cost and left.
#[derive(Debug, PartialEq)]
struct UnderAnElement {
    /// What each of the three batches cost: Merk's cost and the batch's.
    costs: [OperationCost; 3],
    /// The root of the hosted Merk after its two batches.
    roots: [Option<Vec<u8>>; 2],
    /// The nodes of the hosted Merk as the second transaction reads them
    /// when it begins, as it reads them after its batch, and as a
    /// transaction reads them that begins after both commits.
    nodes: [Vec<(Vec<u8>, Vec<u8>)>; 3],
    /// How the two commits ended.
    ended: [Ended; 2],
}

/// A Merk under an element of the Merk of `ROOT`. One transaction enters
/// it with the put of that element, then writes its first nodes and the
/// element in one batch, and commits. A second opens it, reads it,
/// writes more nodes and the element, reads it again, and commits.
fn hosted_merk<'a>(begin: &dyn Fn() -> Side<'a>) -> UnderAnElement {
    let child = LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    };
    // The element, and the nodes of the Merk it hosts, in one batch.
    let both = |view: LigninView<'_>,
                above: &mut Option<Vec<u8>>,
                below: &mut Option<Vec<u8>>,
                round: u64,
                keys: std::ops::Range<u64>| {
        let staged = LigninBatch::new();
        let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
        let mut cost = apply(&mut upper, &[put(50, round)]);
        *above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), below.clone());
        let nodes: Vec<_> = keys.map(|key| put(key, round)).collect();
        cost += apply(&mut lower, &nodes);
        *below = lower.root_key();
        drop(lower);
        let applied = staged.apply(view);
        cost += applied.cost;
        applied.value.expect("the batch is applied");
        cost
    };
    let (mut above, mut below) = (None, None);

    let first = begin();
    let view = first.view();
    // The batch that writes the element enters the Merk it hosts, which
    // has no node yet.
    let staged = LigninBatch::new();
    staged.enter(&child, b"tree").expect("the enter is staged");
    let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
    let mut entered = apply(&mut upper, &[put(50, 0)]);
    above = upper.root_key();
    drop(upper);
    let applied = staged.apply(view);
    entered += applied.cost;
    applied.value.expect("the batch is applied");
    let written = both(view, &mut above, &mut below, 1, 0..9);
    let after_first = below.clone();
    let ended_first = first.commit();
    drop(first);

    let second = begin();
    let view = second.view();
    let at_first = read_in(view, &child, &below);
    let more = both(view, &mut above, &mut below, 2, 100..109);
    let after = read_in(view, &child, &below);
    let ended_second = second.commit();
    drop(second);

    let later = begin();
    UnderAnElement {
        costs: [entered, written, more],
        roots: [after_first, below.clone()],
        nodes: [at_first, after, read_in(later.view(), &child, &below)],
        ended: [ended_first, ended_second],
    }
}

/// A Merk under an element is entered, written and opened again through
/// the writer that keeps nothing as through the engine's transactions:
/// the same costs, roots and nodes, and both commits published. The
/// writer finds the root of the Merk through the record of the element
/// that hosts it, which states it from the batch on that entered the
/// Merk.
#[test]
fn a_merk_under_an_element_is_opened_through_the_record_of_its_host() {
    let engine = Lignin::new();
    let wanted = hosted_merk(&|| Side::Engine(&engine, Box::new(engine.path().begin())));

    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        Side::Writer(LigninUnkept::new(base, session.begin()))
    };
    let got = hosted_merk(&begin);
    assert_eq!(got, wanted);
    assert_eq!(got.ended, [Ended::Published; 2]);
    assert_eq!(got.nodes[0].len(), 9);
    assert_eq!(got.nodes[1].len(), 18);
    assert_eq!(got.nodes[2], got.nodes[1]);
    let by_host = session.counts().roots_by_host.load(Ordering::Relaxed);
    assert!(by_host > 0, "no root was read through its host's record");
}

/// How a subtree is dropped and made again ([`made_again`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Again {
    /// One batch drops the subtree, enters it and writes its Merk.
    OneBatch,
    /// One batch of a transaction drops it, and a later batch of the
    /// same transaction enters it and writes its Merk.
    TwoBatches,
    /// One transaction drops it and commits, and another enters it,
    /// writes its Merk and commits.
    TwoCommits,
}

/// The subtree that the tests of a subtree made again write: under the
/// element with the key 50 of the Merk of `ROOT`.
fn hosted() -> LigninSubtree {
    LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    }
}

/// Commits through the engine: the element with the key 50 in the Merk
/// of `ROOT`, and under it the Merk of [`hosted`] with the keys 0 to 8.
/// Gives back the roots of the two Merks.
fn hosted_in_the_pages(lignin: &Lignin) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let child = hosted();
    let transaction = lignin.path().begin();
    let view: LigninView<'_> = (&transaction).into();
    let staged = LigninBatch::new();
    staged.enter(&child, b"tree").expect("the enter is staged");
    let mut upper = open_in(view, &ROOT, Some(&staged), None);
    apply(&mut upper, &[put(50, 0)]);
    let above = upper.root_key();
    drop(upper);
    let mut lower = open_in(view, &child, Some(&staged), None);
    let nodes: Vec<_> = (0..9).map(|key| put(key, 0)).collect();
    apply(&mut lower, &nodes);
    let below = lower.root_key();
    drop(lower);
    staged.apply(view).value.expect("the batch is applied");
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    (above, below)
}

/// Commits through the engine: the element with the key 50 again, the
/// keys 100 to 108 in the Merk of [`hosted`], and beside it the element
/// with the key 60 with a Merk of one node under it, which is entered
/// here. Gives back the root of the Merk of [`hosted`].
fn hosted_again_and_one_beside(
    lignin: &Lignin,
    above: Option<Vec<u8>>,
    below: Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let (child, beside) = (hosted(), beside_the_hosted());
    let transaction = lignin.path().begin();
    let view: LigninView<'_> = (&transaction).into();
    let staged = LigninBatch::new();
    staged.enter(&beside, b"tree").expect("the enter is staged");
    let mut upper = open_in(view, &ROOT, Some(&staged), above);
    apply(&mut upper, &[put(50, 1), put(60, 1)]);
    drop(upper);
    let mut lower = open_in(view, &child, Some(&staged), below);
    let nodes: Vec<_> = (100..109).map(|key| put(key, 1)).collect();
    apply(&mut lower, &nodes);
    let below = lower.root_key();
    drop(lower);
    let mut other = open_in(view, &beside, Some(&staged), None);
    apply(&mut other, &[put(7, 1)]);
    drop(other);
    staged.apply(view).value.expect("the batch is applied");
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    below
}

/// The subtree under the element with the key 60 of the Merk of `ROOT`.
fn beside_the_hosted() -> LigninSubtree {
    LigninSubtree {
        prefix: [233; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(60),
            hosted: vec![[233; 32]],
        }),
    }
}

/// The snapshots of a session share what they opened, and that is of
/// one version. A snapshot of a later version that is handed the same
/// memo reads its own version: the Merk that the earlier one opened as
/// it is now, and a subtree that the earlier one found not entered and
/// that was entered since. The earlier snapshot goes on reading its
/// version.
#[test]
fn a_snapshot_of_a_later_version_reads_nothing_that_an_earlier_one_kept() {
    use super::LigninOpened;

    let lignin = Lignin::new();
    let (above, below) = hosted_in_the_pages(&lignin);
    let path = lignin.path();
    let opened = std::sync::Arc::<LigninOpened>::default();
    let (child, beside) = (hosted(), beside_the_hosted());
    let older = LigninSnapshot::sharing(path.snapshot().under(Lease::take()), &opened);
    let at_first = read_in((&older).into(), &child, &below);
    assert_eq!(at_first.len(), 9);
    let entered = |snapshot: &LigninSnapshot<'_>| {
        let entry = Access::subtree(snapshot, &beside.prefix);
        entry.expect("the directory is read").is_some()
    };
    assert!(!entered(&older), "the second subtree is not entered yet");

    let later = hosted_again_and_one_beside(&lignin, above, below.clone());
    let newer = LigninSnapshot::sharing(path.snapshot().under(Lease::take()), &opened);
    assert_ne!(newer.snapshot().version(), older.snapshot().version());
    assert_eq!(read_in((&newer).into(), &child, &later).len(), 18);
    assert!(
        entered(&newer),
        "the later version holds the second subtree"
    );
    // The earlier snapshot reads what it read.
    assert_eq!(read_in((&older).into(), &child, &below), at_first);
    assert!(!entered(&older));
    // A second snapshot of the later version reads that version too.
    let again = LigninSnapshot::sharing(path.snapshot().under(Lease::take()), &opened);
    assert_eq!(read_in((&again).into(), &child, &later).len(), 18);
    assert!(entered(&again));
}

/// The cell of a host names the root of a Merk, and the bytes of the
/// host's node are no element of a tree with one Merk: the store does
/// not say what hangs there, and the writer asks the pages' directory.
/// With the fault planted that answers "nothing hangs there" instead,
/// a build with debug assertions, which asks the directory beside
/// every answer through a host, stops at the first read of the Merk.
#[test]
fn an_answer_of_nothing_for_a_host_that_does_not_say_is_caught_by_the_directory_asked_beside() {
    use super::view::NoneForUnsaid;

    // A build without debug assertions asks no directory beside, and
    // has nothing to catch the fault with.
    if !cfg!(debug_assertions) {
        return;
    }
    let lignin = Lignin::new();
    let (_, below) = hosted_in_the_pages(&lignin);
    let child = hosted();
    let path = lignin.path();
    {
        let session = path.keep_nothing().expect("a session over the pages");
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        let writer = LigninUnkept::new(base, session.begin());
        assert_eq!(read_in((&writer).into(), &child, &below).len(), 9);
        let counts = session.counts();
        assert!(counts.unsaid_hosts.load(Ordering::Relaxed) >= 1);
        assert_eq!(counts.hosts_none.load(Ordering::Relaxed), 0);
    }
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let session = path.keep_nothing().expect("a session over the pages");
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        let writer = LigninUnkept::new(base, session.begin());
        let _planted = NoneForUnsaid::planted();
        read_in((&writer).into(), &child, &below).len()
    }));
    let panic = caught.expect_err("the answer was taken for what the pages hold");
    let said = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(said.contains("by their directory"), "{said}");
}

/// The pages hold a Merk under an element, and the node of that
/// element is removed by a batch that states no drop: the Merk stays
/// entered under a host that is no node. No cell answers for it, so it
/// is one of the namespaces that the session is given, and the writer
/// reads it as the directory has it, through a handle that names the
/// host too.
#[test]
fn a_subtree_whose_host_was_removed_with_no_drop_is_one_of_the_namespaces() {
    let lignin = Lignin::new();
    let (above, below) = hosted_in_the_pages(&lignin);
    let child = hosted();
    // The subtrees that the store of these tests enters under no host.
    let before = {
        let session = lignin.path().keep_nothing();
        session.expect("a session over the pages").namespaces()
    };
    {
        let transaction = lignin.path().begin();
        let view: LigninView<'_> = (&transaction).into();
        let staged = LigninBatch::new();
        let mut upper = open_in(view, &ROOT, Some(&staged), above);
        apply(&mut upper, &[(be(50), Op::Delete)]);
        assert_eq!(upper.root_key(), None, "the element was the one node");
        drop(upper);
        staged.apply(view).value.expect("the batch is applied");
        let committed = lignin.commit(&transaction);
        assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    }
    {
        let path = lignin.path();
        let session = path.keep_nothing().expect("a session over the pages");
        // One more than before: the Merk whose host is gone.
        assert_eq!(session.namespaces(), before.map(|before| before + 1));
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        let writer = LigninUnkept::new(base, session.begin());
        let entry = Access::subtree(&writer, &child.prefix).expect("the writer answers");
        let entry = entry.expect("the Merk is entered");
        assert_eq!(entry.root_key, below);
        assert_eq!(read_in((&writer).into(), &child, &below).len(), 9);
        let counts = session.counts();
        assert!(counts.among_namespaces.load(Ordering::Relaxed) >= 1);
        assert_eq!(counts.through_hosts.load(Ordering::Relaxed), 0);
    }
    // The engine's own check does not call such a store sound: an entry
    // names a node as the host of its Merk. Only a writer that removes
    // a host and states no drop leaves one.
    let report = lignin.closed_and_checked();
    assert!(!report.is_sound());
    let found = report.to_string();
    assert!(found.contains("the host is no node of Merk"), "{found}");
}

/// Commits through the engine, over the pages of
/// [`hosted_in_the_pages`]: every node of the hosted Merk is removed,
/// which leaves it entered with no root, and a change set of that Merk
/// then puts one node and states no root, so that no node links the
/// record. Gives back the key of the record and the root of the Merk
/// above.
fn a_record_no_node_links_in_the_pages(
    lignin: &Lignin,
    above: Option<Vec<u8>>,
    below: Option<Vec<u8>>,
) -> (Vec<u8>, Option<Vec<u8>>) {
    use crate::{
        store::{NodeChange, NodeChangeSet},
        tree::TreeNode,
    };

    let child = hosted();
    let above = {
        let transaction = lignin.path().begin();
        let view: LigninView<'_> = (&transaction).into();
        let staged = LigninBatch::new();
        let mut upper = open_in(view, &ROOT, Some(&staged), above);
        apply(&mut upper, &[put(50, 1)]);
        let above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), below);
        let removed: Vec<_> = (0..9).map(|key| (be(key), Op::Delete)).collect();
        apply(&mut lower, &removed);
        assert_eq!(lower.root_key(), None, "every node is removed");
        drop(lower);
        staged.apply(view).value.expect("the batch is applied");
        let committed = lignin.commit(&transaction);
        assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
        above
    };
    let feature = TreeFeatureType::BasicMerkNode;
    let node = TreeNode::new(be(4), b"a record no node links".to_vec(), None, feature).unwrap();
    let transaction = lignin.path().begin();
    let view: LigninView<'_> = (&transaction).into();
    let staged = LigninBatch::new();
    let handle = LigninNodeStore::deferred(view, child, Some(&staged));
    let mut set = handle.change_set();
    let prepared = set.prepare_node(&node, NodeChange::ValueWritten);
    set.put_node(node.key(), prepared, None)
        .expect("the node is put");
    (handle.commit(set).value).expect("the change set is staged");
    drop(handle);
    staged.apply(view).value.expect("the batch is applied");
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    (node.key().to_vec(), above)
}

/// What [`dropped_with_its_record`] read, cost and left.
#[derive(Debug, PartialEq)]
struct WithItsRecord {
    /// The record as a handle reads it before the drop: Merk's record
    /// of the node, and whether its key has a node.
    before: (Option<Vec<u8>>, bool),
    /// What the batch cost: Merk's cost and the batch's.
    cost: OperationCost,
    /// Whether the key of the record has a node once the subtree is
    /// made again: for the transaction that made it, and for one that
    /// begins after its commit.
    after: [bool; 2],
    /// The nodes of the new Merk, from its root.
    made: Vec<(Vec<u8>, Vec<u8>)>,
    /// How the commit ended.
    ended: Ended,
}

/// Over the pages that [`a_record_no_node_links_in_the_pages`] left,
/// where `record` is the key of the record and `above` the root of the
/// Merk of the element: a transaction reads the record, and drops the
/// subtree and makes it again in one batch, with one node.
fn dropped_with_its_record<'a>(
    begin: &dyn Fn() -> Side<'a>,
    record: &[u8],
    above: Option<Vec<u8>>,
) -> WithItsRecord {
    let child = hosted();
    let read = |view: LigninView<'_>| {
        let reader = LigninNodeStore::deferred(view, child.clone(), None);
        let node = reader.get_node(record, NO_VALUE_DEFINED_COST, version());
        let node = node.unwrap().expect("the key is read");
        let has = reader.has_node(record).unwrap();
        (
            node.map(|node| node.encode()),
            has.expect("the key is looked for"),
        )
    };
    let maker = begin();
    let before = read(maker.view());
    let view = maker.view();
    let staged = LigninBatch::new();
    staged.drop_subtree(&child);
    staged.enter(&child, b"tree").expect("the enter is staged");
    let mut upper = open_in(view, &ROOT, Some(&staged), above);
    let mut cost = apply(&mut upper, &[put(50, 5)]);
    drop(upper);
    let mut lower = open_in(view, &child, Some(&staged), None);
    cost += apply(&mut lower, &[put(7, 5)]);
    let new_root = lower.root_key();
    drop(lower);
    let applied = staged.apply(view);
    cost += applied.cost;
    applied.value.expect("the subtree is made again");
    let made = reached(maker.view(), &child, &new_root);
    let inside = read(maker.view()).1;
    let ended = maker.commit();
    drop(maker);
    let later = begin();
    WithItsRecord {
        before,
        cost,
        after: [inside, read(later.view()).1],
        made,
        ended,
    }
}

/// The pages hold a Merk under an element that has no root and, under
/// a key of its keyspace, a record that no node links: every node of
/// the Merk was removed, and a change set then put one node and stated
/// no root. No cell names a root for the subtree, so it is one of the
/// namespaces that the session is given, and the writer reads the
/// record as the engine's transaction does. The subtree is then dropped
/// and made again in one batch, with one node: the record is gone with
/// it, and the writer reads, charges and ends as the engine does. The
/// engine's check calls both stores sound when they are closed.
#[test]
fn a_merk_of_the_pages_with_no_root_and_a_record_that_no_node_links_is_one_of_the_namespaces() {
    let engine = Lignin::new();
    let (above, below) = hosted_in_the_pages(&engine);
    let (record, above) = a_record_no_node_links_in_the_pages(&engine, above, below);
    let begin = || Side::Engine(&engine, Box::new(engine.path().begin()));
    let wanted = dropped_with_its_record(&begin, &record, above);

    let lignin = Lignin::new();
    let (above, below) = hosted_in_the_pages(&lignin);
    // The subtrees that the store of these tests enters under no host:
    // the hosted Merk has a root that the cell of its element names.
    let before = {
        let session = lignin.path().keep_nothing();
        session.expect("a session over the pages").namespaces()
    };
    let (record, above) = a_record_no_node_links_in_the_pages(&lignin, above, below);
    {
        let path = lignin.path();
        let session = path.keep_nothing().expect("a session over the pages");
        // One more than before: the Merk with no root.
        assert_eq!(session.namespaces(), before.map(|before| before + 1));
        let begin = || {
            let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
            Side::Writer(LigninUnkept::new(base, session.begin()))
        };
        let got = dropped_with_its_record(&begin, &record, above);
        assert_eq!(got, wanted);
        assert!(got.before.0.is_some(), "the record is read");
        assert_eq!(got.after, [false, false], "the record is gone");
        assert_eq!(got.made.len(), 1);
        assert_eq!(got.ended, Ended::Published);
        let counts = session.counts();
        assert!(counts.among_namespaces.load(Ordering::Relaxed) >= 1);
    }
    for store in [engine, lignin] {
        let report = store.closed_and_checked();
        assert!(report.is_sound(), "{report}");
    }
}

/// Every node of the Merk of `subtree` that a handle which is opened
/// now reaches from the node under `root`, through `view`: none where
/// no node is under that key.
fn reached(
    view: LigninView<'_>,
    subtree: &LigninSubtree,
    root: &Option<Vec<u8>>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let reader = LigninNodeStore::deferred(view, subtree.clone(), None);
    let mut found = Vec::new();
    let mut ahead: Vec<Vec<u8>> = root.clone().into_iter().collect();
    while let Some(key) = ahead.pop() {
        let node = reader.get_node(&key, NO_VALUE_DEFINED_COST, version());
        let Some(node) = node.unwrap().expect("the node is read") else {
            continue;
        };
        for left in [true, false] {
            ahead.extend(node.link(left).map(|link| link.key().to_vec()));
        }
        found.push((key, node.encode()));
    }
    found.sort();
    found
}

/// What [`made_again`] cost and left.
#[derive(Debug, PartialEq)]
struct MadeAgain {
    /// What each batch cost: Merk's cost and the batch's.
    costs: Vec<OperationCost>,
    /// The nodes that a transaction which was opened before the drop
    /// reaches from the root that the Merk had then: when it is opened,
    /// while the drop is applied and not committed, and once everything
    /// is committed.
    beside: [Vec<(Vec<u8>, Vec<u8>)>; 3],
    /// What the transaction that makes the subtree again reads there
    /// once it has: the nodes from the new root, and whether a key has a
    /// node that the Merk before had and the new one has not.
    made: (Vec<(Vec<u8>, Vec<u8>)>, bool),
    /// The same for a transaction that begins once everything is
    /// committed.
    later: (Vec<(Vec<u8>, Vec<u8>)>, bool),
    /// What a handle reads under the subtree between the drop and the
    /// enter, where the two are not one batch: whether the old root has
    /// a node.
    between: Option<bool>,
    /// How the commits ended.
    ended: Vec<Ended>,
}

/// Over the pages of [`hosted_in_the_pages`], whose roots are `above`
/// and `below`. A transaction writes one node of the hosted Merk and
/// commits, so that nodes of that Merk are held outside the pages, its
/// root among them. A second is opened and reads the Merk. A third
/// drops the subtree and makes it again as `how` says, with one node
/// under the key that the root of the Merk before had.
fn made_again<'a>(
    begin: &dyn Fn() -> Side<'a>,
    how: Again,
    above: Option<Vec<u8>>,
    below: Option<Vec<u8>>,
) -> MadeAgain {
    let child = hosted();
    let (mut above, old_root) = (above, below);
    let root_key = old_root.clone().expect("the Merk in the pages has a root");
    let root_number = u64::from_be_bytes(root_key.clone().try_into().expect("eight bytes"));
    // A key that the Merk before has, and the new one has not.
    let other = be((root_number + 1) % 9);
    let has = |view: LigninView<'_>, key: &[u8]| {
        let reader = LigninNodeStore::deferred(view, child.clone(), None);
        reader
            .has_node(key)
            .unwrap()
            .expect("the key is looked for")
    };
    let mut costs = Vec::new();
    let mut ended = Vec::new();

    // The element and one node of the Merk it hosts, in one batch.
    let first = begin();
    let view = first.view();
    let staged = LigninBatch::new();
    let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
    let mut cost = apply(&mut upper, &[put(50, 1)]);
    above = upper.root_key();
    drop(upper);
    let mut lower = open_in(view, &child, Some(&staged), old_root.clone());
    cost += apply(&mut lower, &[put(3, 1)]);
    assert_eq!(lower.root_key(), old_root, "the root stays");
    drop(lower);
    let applied = staged.apply(view);
    cost += applied.cost;
    applied.value.expect("the batch is applied");
    costs.push(cost);
    ended.push(first.commit());
    drop(first);

    let beside = begin();
    let at_first = reached(beside.view(), &child, &old_root);

    // The element without the subtree, and the drop of the subtree.
    let dropped = |view: LigninView<'_>, above: &mut Option<Vec<u8>>| {
        let staged = LigninBatch::new();
        staged.drop_subtree(&LigninSubtree {
            prefix: child.prefix,
            host: Some(LigninHost {
                subtree: ROOT.prefix,
                key: be(50),
                hosted: Vec::new(),
            }),
        });
        let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
        let mut cost = apply(&mut upper, &[put(50, 4)]);
        *above = upper.root_key();
        drop(upper);
        let applied = staged.apply(view);
        cost += applied.cost;
        applied.value.expect("the drop is applied");
        cost
    };
    // The element with the subtree, the enter, and the one node of the
    // new Merk, after the drop where `with_the_drop` says so.
    let entered = |view: LigninView<'_>, above: &mut Option<Vec<u8>>, with_the_drop: bool| {
        let staged = LigninBatch::new();
        if with_the_drop {
            staged.drop_subtree(&child);
        }
        staged.enter(&child, b"tree").expect("the enter is staged");
        let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
        let mut cost = apply(&mut upper, &[put(50, 5)]);
        *above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), None);
        cost += apply(&mut lower, &[put(root_number, 5)]);
        assert_eq!(
            lower.root_key(),
            old_root,
            "the new root has the key of the old"
        );
        drop(lower);
        let applied = staged.apply(view);
        cost += applied.cost;
        applied.value.expect("the subtree is made again");
        cost
    };

    let mut maker = begin();
    let mut between = None;
    match how {
        Again::OneBatch => costs.push(entered(maker.view(), &mut above, true)),
        Again::TwoBatches => {
            costs.push(dropped(maker.view(), &mut above));
            between = Some(has(maker.view(), &root_key));
            costs.push(entered(maker.view(), &mut above, false));
        }
        Again::TwoCommits => {
            costs.push(dropped(maker.view(), &mut above));
            between = Some(has(maker.view(), &root_key));
            ended.push(maker.commit());
            drop(maker);
            maker = begin();
            costs.push(entered(maker.view(), &mut above, false));
        }
    }
    let made = (
        reached(maker.view(), &child, &old_root),
        has(maker.view(), &other),
    );
    // The other transaction reads what is committed: the drop and the
    // new Merk are not, but for the drop that was committed alone.
    let meanwhile = reached(beside.view(), &child, &old_root);
    ended.push(maker.commit());
    drop(maker);
    let at_last = reached(beside.view(), &child, &old_root);
    let later = begin();
    MadeAgain {
        costs,
        beside: [at_first, meanwhile, at_last],
        made,
        later: (
            reached(later.view(), &child, &old_root),
            has(later.view(), &other),
        ),
        between,
        ended,
    }
}

/// A subtree whose Merk is in the pages is dropped and made again, with
/// one node under the key that its root had. The Merk that is read under
/// the prefix from then on is the new one: one node, and no node under a
/// key that only the Merk before had, although the pages still hold that
/// Merk, name its root under the same key, and the writer holds records
/// of its nodes. A transaction that was opened before the drop reads the
/// Merk as it was for as long as the drop is not committed, and what is
/// committed afterwards.
///
/// The writer that keeps nothing reads, charges and ends as the engine's
/// transactions do, whether the drop and the enter are one batch, two
/// batches of one transaction, or two commits.
#[test]
fn a_subtree_of_the_pages_that_is_dropped_and_made_again_is_read_as_the_new_one() {
    for how in [Again::OneBatch, Again::TwoBatches, Again::TwoCommits] {
        let engine = Lignin::new();
        let (above, below) = hosted_in_the_pages(&engine);
        let begin = || Side::Engine(&engine, Box::new(engine.path().begin()));
        let wanted = made_again(&begin, how, above, below);

        let lignin = Lignin::new();
        let (above, below) = hosted_in_the_pages(&lignin);
        let path = lignin.path();
        let session = path.keep_nothing().expect("a session over the pages");
        let begin = || {
            let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
            Side::Writer(LigninUnkept::new(base, session.begin()))
        };
        let got = made_again(&begin, how, above, below);
        assert_eq!(got, wanted, "{how:?}");

        assert!(
            got.ended.iter().all(|ended| *ended == Ended::Published),
            "{how:?}"
        );
        // The Merk of nine nodes, as it was written.
        assert_eq!(got.beside[0].len(), 9, "{how:?}");
        // The new Merk: one node, under the key of the old root.
        for (nodes, other) in [&got.made, &got.later] {
            assert_eq!(nodes.len(), 1, "{how:?}");
            assert!(!other, "{how:?}: a key of the Merk before is read");
        }
        assert_eq!(got.beside[2], got.later.0, "{how:?}");
        match how {
            // Nothing of the drop is committed while it is applied.
            Again::OneBatch | Again::TwoBatches => assert_eq!(got.beside[1], got.beside[0]),
            // The drop is committed, and the enter is not.
            Again::TwoCommits => assert!(got.beside[1].is_empty()),
        }
        if how != Again::OneBatch {
            assert_eq!(got.between, Some(false), "{how:?}");
        }
    }
}

/// What [`moved_onto`] cost and left.
#[derive(Debug, PartialEq)]
struct MovedOnto {
    /// What each batch cost: Merk's cost and the batch's.
    costs: Vec<OperationCost>,
    /// The nodes that a transaction which was opened before the drop
    /// reaches under the prefix of the dropped subtree, from the root
    /// that one had, and under the prefix of the moved one, from its
    /// root: when it is opened, and while the move is applied and not
    /// committed.
    beside: [[Vec<(Vec<u8>, Vec<u8>)>; 2]; 2],
    /// What the transaction that moves the subtree reads once it has:
    /// the nodes under the prefix the subtree was brought to, whether a
    /// key has a node there that only the dropped Merk had, and whether
    /// the root's key has a node under the prefix the subtree was taken
    /// from.
    made: (Vec<(Vec<u8>, Vec<u8>)>, bool, bool),
    /// The same for the transaction that was opened before the drop,
    /// once everything is committed, and for one that begins then.
    later: [(Vec<(Vec<u8>, Vec<u8>)>, bool, bool); 2],
    /// How the commits ended.
    ended: Vec<Ended>,
}

/// Over the pages of [`hosted_in_the_pages`], whose roots are `above`
/// and `below`. A transaction enters a second subtree under the element
/// with the key 60, with two nodes, one of them under the key that the
/// root of the first subtree has, and commits. A second is opened and
/// reads both. A third drops the first subtree and moves the second to
/// its prefix, under a new element with the key 51, as `how` says.
fn moved_onto<'a>(
    begin: &dyn Fn() -> Side<'a>,
    how: Again,
    above: Option<Vec<u8>>,
    below: Option<Vec<u8>>,
) -> MovedOnto {
    let child = hosted();
    let from: Prefix = [223; 32];
    let under = |prefix: Prefix, key: u64| LigninSubtree {
        prefix,
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(key),
            hosted: vec![prefix],
        }),
    };
    let (source, brought) = (under(from, 60), under(child.prefix, 51));
    let (mut above, old_root) = (above, below);
    let root_key = old_root.clone().expect("the Merk in the pages has a root");
    let root_number = u64::from_be_bytes(root_key.clone().try_into().expect("eight bytes"));
    // A key that the dropped Merk has, and the moved one has not.
    let other = be((root_number + 1) % 9);
    let has = |view: LigninView<'_>, subtree: &LigninSubtree, key: &[u8]| {
        let reader = LigninNodeStore::deferred(view, subtree.clone(), None);
        reader
            .has_node(key)
            .unwrap()
            .expect("the key is looked for")
    };
    let mut costs = Vec::new();
    let mut ended = Vec::new();

    // The second subtree: its element, the enter and two nodes. The
    // element is one of a tree: the handle that removes its node for the
    // move notes where it read it, and the move is dated at that read.
    let tree = grovedb_element::Element::empty_tree();
    let tree = tree.serialize(version()).expect("an element");
    let first = begin();
    let view = first.view();
    let staged = LigninBatch::new();
    staged.enter(&source, b"tree").expect("the enter is staged");
    let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
    let element = (be(60), Op::Put(tree, TreeFeatureType::BasicMerkNode));
    let mut cost = apply(&mut upper, &[element]);
    above = upper.root_key();
    drop(upper);
    let mut lower = open_in(view, &source, Some(&staged), None);
    cost += apply(&mut lower, &[put(root_number, 1), put(20, 1)]);
    let moved_root = lower.root_key();
    drop(lower);
    let applied = staged.apply(view);
    cost += applied.cost;
    applied.value.expect("the batch is applied");
    costs.push(cost);
    ended.push(first.commit());
    drop(first);

    let beside = begin();
    let both = |view: LigninView<'_>| {
        [
            reached(view, &child, &old_root),
            reached(view, &source, &moved_root),
        ]
    };
    let at_first = both(beside.view());

    // The element without the first subtree, and the drop of that
    // subtree.
    let gone = LigninSubtree {
        prefix: child.prefix,
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: Vec::new(),
        }),
    };
    let dropped = |view: LigninView<'_>, above: &mut Option<Vec<u8>>| {
        let staged = LigninBatch::new();
        staged.drop_subtree(&gone);
        let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
        let mut cost = apply(&mut upper, &[put(50, 4)]);
        *above = upper.root_key();
        drop(upper);
        let applied = staged.apply(view);
        cost += applied.cost;
        applied.value.expect("the drop is applied");
        cost
    };
    // The move: the element with the key 60 goes, one with the key 51
    // hosts the subtree under the prefix of the first, after the drop of
    // that one where `with_the_drop` says so.
    let moved = |view: LigninView<'_>, above: &mut Option<Vec<u8>>, with_the_drop: bool| {
        let staged = LigninBatch::new();
        let mut ops = vec![put(51, 5), (be(60), Op::Delete)];
        if with_the_drop {
            staged.drop_subtree(&gone);
            ops.insert(0, put(50, 4));
        }
        let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
        let mut cost = apply(&mut upper, &ops);
        *above = upper.root_key();
        drop(upper);
        // The move is said once the element that hosts the subtree
        // afterwards is written.
        staged.move_subtree(&from, &child.prefix);
        let settled = staged.settle(view);
        cost += settled.cost;
        let mut settled = settled.value.expect("the batch is settled");
        settled.move_as(&LigninMove {
            from,
            to: child.prefix,
            above: ROOT.prefix,
            old_key: be(60),
            new_key: be(51),
            position: 0,
            below: Vec::new(),
        });
        settled.host(brought.host.as_ref().expect("the new element"));
        let applied = LigninSettled::apply(vec![settled], view, &[]);
        cost += applied.cost;
        applied.value.expect("the subtree is moved");
        cost
    };

    let mut mover = begin();
    match how {
        Again::OneBatch => costs.push(moved(mover.view(), &mut above, true)),
        Again::TwoBatches => {
            costs.push(dropped(mover.view(), &mut above));
            costs.push(moved(mover.view(), &mut above, false));
        }
        Again::TwoCommits => {
            costs.push(dropped(mover.view(), &mut above));
            ended.push(mover.commit());
            drop(mover);
            mover = begin();
            costs.push(moved(mover.view(), &mut above, false));
        }
    }
    let read = |view: LigninView<'_>| {
        (
            reached(view, &brought, &moved_root),
            has(view, &brought, &other),
            has(view, &source, &root_key),
        )
    };
    let made = read(mover.view());
    let meanwhile = both(beside.view());
    ended.push(mover.commit());
    drop(mover);
    let later = begin();
    MovedOnto {
        costs,
        beside: [at_first, meanwhile],
        made,
        later: [read(beside.view()), read(later.view())],
        ended,
    }
}

/// A subtree whose Merk is in the pages is dropped, and another subtree
/// is moved to its prefix. The Merk that is read under the prefix from
/// then on is the moved one, with the nodes it had under the prefix it
/// came from, where nothing is entered any more: although the pages
/// still hold the dropped Merk under the prefix, name its root there,
/// and the moved Merk has a node under that root's key too. A
/// transaction that was opened before reads both subtrees as they were
/// for as long as nothing of it is committed.
///
/// The writer that keeps nothing reads, charges and ends as the engine's
/// transactions do, whether the drop and the move are one batch, two
/// batches of one transaction, or two commits.
#[test]
fn a_subtree_that_is_moved_onto_the_prefix_of_a_dropped_one_is_read_there() {
    for how in [Again::OneBatch, Again::TwoBatches, Again::TwoCommits] {
        let engine = Lignin::new();
        let (above, below) = hosted_in_the_pages(&engine);
        let begin = || Side::Engine(&engine, Box::new(engine.path().begin()));
        let wanted = moved_onto(&begin, how, above, below);

        let lignin = Lignin::new();
        let (above, below) = hosted_in_the_pages(&lignin);
        let path = lignin.path();
        let session = path.keep_nothing().expect("a session over the pages");
        let begin = || {
            let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
            Side::Writer(LigninUnkept::new(base, session.begin()))
        };
        let got = moved_onto(&begin, how, above, below);
        assert_eq!(got, wanted, "{how:?}");

        assert!(
            got.ended.iter().all(|ended| *ended == Ended::Published),
            "{how:?}"
        );
        // The Merk of nine nodes and the one of two, as they were
        // written.
        let [dropped, moved] = &got.beside[0];
        assert_eq!((dropped.len(), moved.len()), (9, 2), "{how:?}");
        // The moved Merk under the prefix of the dropped one, and
        // nothing where it came from.
        for (nodes, other, left) in std::iter::once(&got.made).chain(&got.later) {
            assert_eq!(nodes, moved, "{how:?}");
            assert!(!other, "{how:?}: a key of the dropped Merk is read");
            assert!(!left, "{how:?}: a node is read where the subtree came from");
        }
        match how {
            // Nothing is committed while the move is applied.
            Again::OneBatch | Again::TwoBatches => assert_eq!(got.beside[1], got.beside[0]),
            // The drop is committed, and the move is not.
            Again::TwoCommits => {
                assert!(got.beside[1][0].is_empty(), "{how:?}");
                assert_eq!(got.beside[1][1], *moved, "{how:?}");
            }
        }
    }
}

/// What [`second_of_two`] cost and left.
#[derive(Debug, PartialEq)]
struct SecondOfTwo {
    /// What each of the three batches cost: Merk's cost and the batch's.
    costs: [OperationCost; 3],
    /// The key of the root of the second Merk, as the store names it
    /// for the subtree: after the first batch, when the second
    /// transaction begins, as its handle left it, as the store names it
    /// then, and for a transaction that begins after both commits.
    roots: [Option<Vec<u8>>; 5],
    /// The nodes of the second Merk from the root that the store names:
    /// as the second transaction reads them after its batch, and as a
    /// transaction reads them that begins after both commits; and the
    /// nodes of the first Merk then.
    nodes: [Vec<(Vec<u8>, Vec<u8>)>; 3],
    /// How the two commits ended.
    ended: [Ended; 2],
}

/// An element of the Merk of `ROOT` that hosts two Merks. One
/// transaction enters both with the put of the element, writes three
/// nodes into each and commits. A second writes nine more nodes into
/// the second Merk alone, which gets another root, and reads it while
/// the node of the element is not written. It writes the element in a
/// batch of its own before it commits: the engine keeps every committed
/// element pointing at the roots that the Merks it hosts have.
fn second_of_two<'a>(begin: &dyn Fn() -> Side<'a>) -> SecondOfTwo {
    let (one, two): (Prefix, Prefix) = ([221; 32], [222; 32]);
    let under = |prefix: Prefix| LigninSubtree {
        prefix,
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![one, two],
        }),
    };
    let (first_of, second_of) = (under(one), under(two));
    let named = |view: LigninView<'_>, prefix: &Prefix| {
        let entry = view.entry(prefix).expect("the entry is read");
        entry.and_then(|entry| entry.root_key)
    };

    let first = begin();
    let view = first.view();
    let staged = LigninBatch::new();
    for subtree in [&first_of, &second_of] {
        staged.enter(subtree, b"tree").expect("the enter is staged");
    }
    let mut upper = open_in(view, &ROOT, Some(&staged), None);
    let mut entered = apply(&mut upper, &[put(50, 0)]);
    drop(upper);
    let nodes: Vec<_> = (0..3).map(|key| put(key, 1)).collect();
    for subtree in [&first_of, &second_of] {
        let mut lower = open_in(view, subtree, Some(&staged), None);
        entered += apply(&mut lower, &nodes);
    }
    let applied = staged.apply(view);
    entered += applied.cost;
    applied.value.expect("the batch is applied");
    let at_first = named(view, &two);
    let ended_first = first.commit();
    drop(first);

    let second = begin();
    let view = second.view();
    let found = named(view, &two);
    let staged = LigninBatch::new();
    let mut lower = open_in(view, &second_of, Some(&staged), found.clone());
    let more: Vec<_> = (100..109).map(|key| put(key, 2)).collect();
    let mut alone = apply(&mut lower, &more);
    let left = lower.root_key();
    drop(lower);
    let applied = staged.apply(view);
    alone += applied.cost;
    applied.value.expect("the second Merk is written alone");
    let then = named(view, &two);
    let within = read_in(view, &second_of, &then);
    // The element, with what it hosts said by whoever applies the batch.
    let staged = LigninBatch::new();
    let above = named(view, &ROOT.prefix);
    let mut upper = open_in(view, &ROOT, Some(&staged), above);
    let mut element = apply(&mut upper, &[put(50, 3)]);
    drop(upper);
    let settled = staged.settle(view);
    element += settled.cost;
    let mut settled = settled.value.expect("the batch is settled");
    settled.host(second_of.host.as_ref().expect("the element"));
    let applied = LigninSettled::apply(vec![settled], view, &[]);
    element += applied.cost;
    applied.value.expect("the element is written");
    let ended_second = second.commit();
    drop(second);

    let later = begin();
    let view = later.view();
    let at_last = named(view, &two);
    SecondOfTwo {
        costs: [entered, alone, element],
        nodes: [
            within,
            read_in(view, &second_of, &at_last),
            read_in(view, &first_of, &named(view, &one)),
        ],
        roots: [at_first, found, left, then, at_last],
        ended: [ended_first, ended_second],
    }
}

/// An element hosts two Merks, and the second is written alone and gets
/// another root. Until the node of the element is written again, what a
/// record of that node states of the second Merk is its root as it was.
/// The store names the new root for the subtree all the same, in the
/// transaction that wrote it, and every node of the Merk is read from
/// it: the writer that keeps nothing keeps the root of a Merk by the
/// Merk, from each change set that states another, and reads the node
/// under it by its key.
///
/// No such state is committed: the engine's check of a committed
/// version holds each element to the roots of the Merks it hosts, so a
/// transaction writes the element before it commits, and with it the
/// record of its node.
///
/// The writer reads, charges and ends as the engine's transactions do.
#[test]
fn the_second_merk_of_an_element_that_is_written_alone_is_opened_at_its_new_root() {
    let engine = Lignin::new();
    let wanted = second_of_two(&|| Side::Engine(&engine, Box::new(engine.path().begin())));

    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        Side::Writer(LigninUnkept::new(base, session.begin()))
    };
    let got = second_of_two(&begin);
    assert_eq!(got, wanted);
    assert_eq!(got.ended, [Ended::Published; 2]);
    let [at_first, found, left, then, at_last] = &got.roots;
    assert!(at_first.is_some() && found == at_first);
    assert_ne!(left, at_first, "the root is another node");
    assert!(then == left && at_last == left);
    assert_eq!(got.nodes[0].len(), 12);
    assert_eq!(got.nodes[1], got.nodes[0]);
    assert_eq!(got.nodes[2].len(), 3);
}

/// What a handle reads under the keys 100, 102 and 101, and what each
/// read is charged.
fn charged<'db, S: NodeStore<'db>>(handle: &S) -> Vec<(OperationCost, Option<Vec<u8>>)> {
    let read = |key: u64| {
        let read = handle.get_node(&be(key), NO_VALUE_DEFINED_COST, version());
        let node = read.value.expect("the node is read");
        (read.cost, node.map(|node| node.value_as_slice().to_vec()))
    };
    [100, 102, 101].map(read).to_vec()
}

fn open_on<'db, S: NodeStore<'db>>(store: S, root: Option<Vec<u8>>) -> Merk<S> {
    let tree_type = TreeType::NormalTree;
    Merk::open_layered_with_root_key(store, root, tree_type, NO_VALUE_DEFINED_COST, version())
        .unwrap()
        .expect("the Merk opens")
}

/// A handle that is kept across a rollback to a savepoint reads what a
/// handle that is opened afterwards reads, and each of its reads is
/// charged the same on the writer that keeps nothing, on the engine's
/// transaction and on RocksDB.
///
/// The three do not do the same inside. The engine ends what the handle
/// held of its nodes, and finds each by its key. The writer follows what
/// the handle held while the node it names is the node of the key.
/// RocksDB reads by the key and holds nothing. What is read, and what
/// the read is charged, is the same: before the savepoint, behind a
/// batch that replaces a node, removes one and makes one, after the
/// rollback, and for a handle that is opened then.
#[test]
fn a_handle_that_is_kept_across_a_rollback_to_a_savepoint_is_charged_as_on_rocksdb() {
    let batch = [put(100, 1), put(101, 1), (be(102), Op::Delete)];
    let through = |writer: bool| {
        let lignin = Lignin::new();
        let path = lignin.path();
        let mut root = grown(&lignin);
        let session = path.keep_nothing().expect("a session over the pages");
        let side = match writer {
            true => {
                let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
                Side::Writer(LigninUnkept::new(base, session.begin()))
            }
            false => Side::Engine(&lignin, Box::new(path.begin())),
        };
        let handle = LigninNodeStore::deferred(side.view(), ROOT, None);
        let mut reads = vec![charged(&handle)];
        side.set_savepoint();
        write(side.view(), &mut root, &batch);
        reads.push(charged(&handle));
        side.rollback_to_savepoint();
        reads.push(charged(&handle));
        reads.push(charged(&LigninNodeStore::deferred(side.view(), ROOT, None)));
        reads
    };
    let on_rocks = {
        let rocks = TempStorage::new();
        let first: Vec<_> = (0..150).map(|key| put(key * 2, 0)).collect();
        let transaction = rocks.start_transaction();
        let staged = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context(SubtreePath::empty(), Some(&staged), &transaction)
            .unwrap();
        let mut merk = open_on(context, None);
        apply(&mut merk, &first);
        let root = merk.root_key();
        drop(merk);
        let applied = rocks.commit_multi_context_batch(staged, Some(&transaction));
        applied.value.expect("the storage batch is applied");
        (rocks.commit_transaction(transaction).unwrap()).expect("the transaction commits");

        // A context with no batch reads the transaction, and is charged
        // as a deferred handle is.
        let transaction = rocks.start_transaction();
        let reader = || {
            rocks
                .get_transactional_storage_context(SubtreePath::empty(), None, &transaction)
                .unwrap()
        };
        let handle = reader();
        let mut reads = vec![charged(&handle)];
        transaction.set_savepoint();
        let staged = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context(SubtreePath::empty(), Some(&staged), &transaction)
            .unwrap();
        let mut merk = open_on(context, root);
        apply(&mut merk, &batch);
        drop(merk);
        let applied = rocks.commit_multi_context_batch(staged, Some(&transaction));
        applied.value.expect("the storage batch is applied");
        reads.push(charged(&handle));
        transaction.rollback_to_savepoint().expect("a rollback");
        reads.push(charged(&handle));
        reads.push(charged(&reader()));
        reads
    };
    let (on_engine, on_writer) = (through(false), through(true));
    assert_eq!(on_engine, on_rocks, "the engine beside RocksDB");
    assert_eq!(on_writer, on_rocks, "the writer beside RocksDB");
    // The reads are of what they say.
    let values = |reads: &[(OperationCost, Option<Vec<u8>>)]| -> Vec<Option<Vec<u8>>> {
        reads.iter().map(|(_, value)| value.clone()).collect()
    };
    let before = [Some(value_of(100, 0)), Some(value_of(102, 0)), None];
    let behind = [Some(value_of(100, 1)), None, Some(value_of(101, 1))];
    assert_eq!(values(&on_rocks[0]), before);
    assert_eq!(values(&on_rocks[1]), behind);
    assert_eq!(on_rocks[2], on_rocks[0], "after the rollback");
    assert_eq!(on_rocks[3], on_rocks[0], "a handle that is opened after it");
    assert!(on_rocks[0].iter().all(|(cost, _)| cost.seek_count == 1));
}

/// What a reader has of one node: the length of the record Merk encodes
/// of it, the keys of its children, its value, and what the read of it
/// is charged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    len: usize,
    children: [Option<Vec<u8>>; 2],
    value: Vec<u8>,
    cost: OperationCost,
}

/// Every node of the Merk under `root` by its key, as a handle that is
/// opened now reads it, from the root along the links.
fn rows<'db, S: NodeStore<'db>>(store: &S, root: &Option<Vec<u8>>) -> BTreeMap<Vec<u8>, Row> {
    let mut found = BTreeMap::new();
    let mut ahead: Vec<Vec<u8>> = root.clone().into_iter().collect();
    while let Some(key) = ahead.pop() {
        let read = store.get_node(&key, NO_VALUE_DEFINED_COST, version());
        let node = read.value.expect("the node is read");
        let node = node.expect("a node that is linked is stored");
        let children = [true, false].map(|left| node.link(left).map(|link| link.key().to_vec()));
        ahead.extend(children.iter().flatten().cloned());
        let row = Row {
            len: node.encode().len(),
            children,
            value: node.value_as_slice().to_vec(),
            cost: read.cost,
        };
        found.insert(key, row);
    }
    found
}

/// The key of the node `n` in the Merk of [`listed_for_its_length`]: of
/// one of five lengths, so that another child is often a key of another
/// length.
fn long_key(n: u64) -> Vec<u8> {
    [be(n), vec![0xEE; (n % 5) as usize]].concat()
}

fn long_put(n: u64, round: u64) -> (Vec<u8>, Op) {
    let value = value_of(n, round);
    (long_key(n), Op::Put(value, TreeFeatureType::BasicMerkNode))
}

/// The makes and removals of one round over the Merk of 120 nodes: no
/// node that stays is put, so each keeps its value.
fn makes_and_removals(round: u64) -> Vec<(Vec<u8>, Op)> {
    let mut batch = Vec::new();
    for n in 0..360 {
        let (made, removed) = match round {
            1 => (n % 12 == 4, n % 15 == 0),
            _ => (n % 12 == 5, n % 21 == 3 && n % 5 != 0),
        };
        if made {
            batch.push(long_put(n, round));
        } else if removed {
            batch.push((long_key(n), Op::Delete));
        }
    }
    batch
}

/// Holds a reader of rows over `unkept` to the pages and the list: a
/// node that the list does not have is on its page with the value and
/// the length of the record that it has now, and a node of the pages
/// that is gone is in the list. Counts the nodes that keep the value of
/// their page and are in the list for the length of their record: those
/// that gained a child, lost one, and have another child with a key of
/// another length.
fn by_the_list(
    unkept: &LigninUnkept<'_>,
    pages: &BTreeMap<Vec<u8>, Row>,
    now: &BTreeMap<Vec<u8>, Row>,
    what: &str,
) -> [usize; 3] {
    let listed = |key: &[u8]| unkept.lists(&ROOT.prefix, key).expect("the list answers");
    let mut counted = [0; 3];
    for (key, row) in now {
        let page = pages.get(key);
        if !listed(key) {
            let page = page.map(|page| (page.len, &page.value));
            assert_eq!(
                page,
                Some((row.len, &row.value)),
                "{what}: the row of {key:?} is taken from its page"
            );
            continue;
        }
        let Some(page) = page.filter(|page| page.value == row.value && page.len != row.len) else {
            continue;
        };
        for (was, is) in page.children.iter().zip(&row.children) {
            match (was, is) {
                (None, Some(_)) => counted[0] += 1,
                (Some(_), None) => counted[1] += 1,
                (Some(was), Some(is)) if was.len() != is.len() => counted[2] += 1,
                _ => {}
            }
        }
    }
    for key in pages.keys().filter(|key| !now.contains_key(*key)) {
        assert!(listed(key), "{what}: {key:?} is gone and is in the list");
    }
    counted
}

/// A reader of rows takes a node's key, its value and the length of
/// Merk's record of it from a page, and has them from the layer where
/// the Merk's list of changed nodes has the key. A write that makes or
/// removes a node gives other nodes a child, takes one from them or
/// gives them another, and leaves their values: the record of each is
/// then of another length, and the node is in the list. That holds in
/// the transaction that wrote, through a new one after its commit,
/// behind a savepoint and after the rollback to it, and after a second
/// commit; each node's record is as long as RocksDB has it, and its
/// read is charged the same.
///
/// The writer keeps nothing: no page is written again and no store is
/// opened again, so the list is all a reader has of these nodes for as
/// long as the session lives.
#[test]
fn a_node_whose_record_is_of_another_length_with_its_value_kept_is_in_the_list() {
    let first: Vec<_> = (0..120).map(|n| long_put(n * 3, 0)).collect();
    let (changes, more) = (makes_and_removals(1), makes_and_removals(2));

    let on_rocks = {
        let rocks = TempStorage::new();
        let mut root = None;
        macro_rules! put_in {
            ($transaction:expr, $batch:expr) => {{
                let staged = StorageBatch::new();
                let context = rocks
                    .get_transactional_storage_context(
                        SubtreePath::empty(),
                        Some(&staged),
                        $transaction,
                    )
                    .unwrap();
                let mut merk = open_on(context, root.clone());
                apply(&mut merk, $batch);
                root = merk.root_key();
                drop(merk);
                let applied = rocks.commit_multi_context_batch(staged, Some($transaction));
                applied.value.expect("the storage batch is applied");
            }};
        }
        macro_rules! rows_in {
            ($transaction:expr) => {{
                let context = rocks
                    .get_transactional_storage_context(SubtreePath::empty(), None, $transaction)
                    .unwrap();
                rows(&context, &root)
            }};
        }
        let transaction = rocks.start_transaction();
        put_in!(&transaction, &first);
        (rocks.commit_transaction(transaction).unwrap()).expect("the transaction commits");

        let transaction = rocks.start_transaction();
        let mut shown = vec![rows_in!(&transaction)];
        put_in!(&transaction, &changes);
        shown.push(rows_in!(&transaction));
        (rocks.commit_transaction(transaction).unwrap()).expect("the transaction commits");

        let transaction = rocks.start_transaction();
        shown.push(rows_in!(&transaction));
        transaction.set_savepoint();
        let before = root.clone();
        put_in!(&transaction, &more);
        shown.push(rows_in!(&transaction));
        transaction.rollback_to_savepoint().expect("a rollback");
        root = before;
        shown.push(rows_in!(&transaction));
        put_in!(&transaction, &more);
        (rocks.commit_transaction(transaction).unwrap()).expect("the transaction commits");

        let transaction = rocks.start_transaction();
        shown.push(rows_in!(&transaction));
        shown
    };

    let lignin = Lignin::new();
    let path = lignin.path();
    let mut root = None;
    let transaction = path.begin();
    write((&transaction).into(), &mut root, &first);
    let committed = lignin.commit(&transaction);
    assert!(matches!(committed, Outcome::Committed(_)), "{committed:?}");
    drop(transaction);
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        LigninUnkept::new(base, session.begin())
    };
    let read = |unkept: &LigninUnkept<'_>, root: &Option<Vec<u8>>| {
        rows(&LigninNodeStore::deferred(unkept, ROOT, None), root)
    };
    let published = |unkept: &LigninUnkept<'_>| {
        let committed = unkept.txn().commit();
        assert!(matches!(committed, Ok(Committed::Published(_))));
    };

    let one = begin();
    let pages = read(&one, &root);
    let mut shown = vec![pages.clone()];
    assert_eq!(by_the_list(&one, &pages, &pages, "before a write"), [0; 3]);
    write((&one).into(), &mut root, &changes);
    shown.push(read(&one, &root));
    let in_its_transaction = by_the_list(&one, &pages, &shown[1], "in the transaction");
    published(&one);
    drop(one);

    let two = begin();
    shown.push(read(&two, &root));
    let after_its_commit = by_the_list(&two, &pages, &shown[2], "after the commit");
    assert_eq!(after_its_commit, in_its_transaction);
    two.txn().set_savepoint().expect("a savepoint");
    let before = root.clone();
    write((&two).into(), &mut root, &more);
    shown.push(read(&two, &root));
    let behind_a_savepoint = by_the_list(&two, &pages, &shown[3], "behind a savepoint");
    (two.txn().rollback_to_savepoint()).expect("a rollback");
    root = before;
    shown.push(read(&two, &root));
    let rolled_back = by_the_list(&two, &pages, &shown[4], "after the rollback");
    assert_eq!(rolled_back, in_its_transaction);
    write((&two).into(), &mut root, &more);
    published(&two);
    drop(two);

    let three = begin();
    shown.push(read(&three, &root));
    let after_both = by_the_list(&three, &pages, &shown[5], "after the second commit");
    assert_eq!(after_both, behind_a_savepoint);

    assert_eq!(shown.len(), on_rocks.len());
    for (at, (got, wanted)) in shown.iter().zip(&on_rocks).enumerate() {
        assert_eq!(got, wanted, "the rows {at} beside RocksDB's");
    }
    // The rows are of what they say: the first write makes 30 nodes and
    // removes 24, and nodes of each kind are in the list for the length
    // of their record alone.
    assert_eq!(shown[0].len(), 120);
    assert_eq!(shown[1].len(), 120 + 30 - 24);
    assert_eq!(shown[4], shown[2], "after the rollback");
    assert_ne!(shown[3], shown[2]);
    println!("in the list for a length: {in_its_transaction:?}, then {behind_a_savepoint:?}");
    for counted in [in_its_transaction, behind_a_savepoint] {
        assert!(counted.iter().all(|kind| *kind > 0), "{counted:?}");
    }
}

/// Two handles of one group with another transaction's commit between
/// their openings. The handle of the Merk that holds the host's node is
/// the older, and the group states a value over that node, which the
/// other commit wrote after the handle was opened. The handles saw two
/// stamps, so the batch tells the transaction none for all of them,
/// and the oldest among them: the stated value is dated at it, and the
/// commit of the transaction is refused as a conflict. Where both
/// handles are opened after the other commit, the commit is taken.
#[test]
fn a_value_stated_over_a_host_is_dated_at_the_oldest_handle_of_its_group() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        LigninUnkept::new(base, session.begin())
    };
    let child = LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    };
    // The element and a node of the Merk it hosts, committed: the
    // record of the element's node names that Merk.
    let (above, below) = {
        let first = begin();
        let view: LigninView<'_> = (&first).into();
        let staged = LigninBatch::new();
        staged.enter(&child, b"tree").expect("the enter is staged");
        let mut upper = open_in(view, &ROOT, Some(&staged), None);
        apply(&mut upper, &[put(50, 0)]);
        let above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), None);
        apply(&mut lower, &[put(1, 0)]);
        let below = lower.root_key();
        drop(lower);
        (staged.apply(view).value).expect("the batch is applied");
        let committed = first.txn().commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        (above, below)
    };
    let ended = |older: bool| {
        let stale = begin();
        let view: LigninView<'_> = (&stale).into();
        let staged = LigninBatch::new();
        let early = older.then(|| open_in(view, &ROOT, Some(&staged), above.clone()));
        // Another transaction states a value for the host's node, and
        // commits.
        {
            let other = begin();
            let view: LigninView<'_> = (&other).into();
            let staged = LigninBatch::new();
            let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
            apply(&mut upper, &[put(50, 5)]);
            drop(upper);
            (staged.apply(view).value).expect("the other batch is applied");
            let committed = other.txn().commit();
            assert!(
                matches!(committed, Ok(Committed::Published(_))),
                "{committed:?}"
            );
        }
        let mut upper = early.unwrap_or_else(|| open_in(view, &ROOT, Some(&staged), above.clone()));
        let mut lower = open_in(view, &child, Some(&staged), below.clone());
        apply(&mut upper, &[put(50, 9)]);
        apply(&mut lower, &[put(2, 9)]);
        drop((upper, lower));
        (staged.apply(view).value).expect("the batch is applied");
        stale.txn().commit()
    };
    let met = || session.counts().stated_over_hosts.load(Ordering::Relaxed);
    assert_eq!(ended(true), Err(WriterError::Conflict));
    assert_eq!(met(), 1);
    let taken = ended(false);
    assert!(matches!(taken, Ok(Committed::Published(_))), "{taken:?}");
    assert_eq!(met(), 1);
}

/// A handle that writes at once states a value over a node that hosts a
/// Merk, which another transaction's commit wrote after the handle was
/// opened. The write tells the transaction the stamp that its handle
/// was opened under, the stated value is dated at it, and the commit of
/// the transaction is refused as a conflict. Where the handle is opened
/// after the other commit, the commit is taken.
#[test]
fn a_value_that_a_handle_states_at_once_over_a_host_is_dated_at_its_opening() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        LigninUnkept::new(base, session.begin())
    };
    let child = LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    };
    // The element and a node of the Merk it hosts, committed: the
    // record of the element's node names that Merk.
    let above = {
        let first = begin();
        let view: LigninView<'_> = (&first).into();
        let staged = LigninBatch::new();
        staged.enter(&child, b"tree").expect("the enter is staged");
        let mut upper = open_in(view, &ROOT, Some(&staged), None);
        apply(&mut upper, &[put(50, 0)]);
        let above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), None);
        apply(&mut lower, &[put(1, 0)]);
        drop(lower);
        (staged.apply(view).value).expect("the batch is applied");
        let committed = first.txn().commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        above
    };
    let ended = |older: bool| {
        let stale = begin();
        let view: LigninView<'_> = (&stale).into();
        let early = older.then(|| open_at_once(view, &above));
        // Another transaction states a value for the host's node, and
        // commits.
        {
            let other = begin();
            let view: LigninView<'_> = (&other).into();
            let staged = LigninBatch::new();
            let mut upper = open_in(view, &ROOT, Some(&staged), above.clone());
            apply(&mut upper, &[put(50, 5)]);
            drop(upper);
            (staged.apply(view).value).expect("the other batch is applied");
            let committed = other.txn().commit();
            assert!(
                matches!(committed, Ok(Committed::Published(_))),
                "{committed:?}"
            );
        }
        let mut upper = early.unwrap_or_else(|| open_at_once(view, &above));
        apply(&mut upper, &[put(50, 9)]);
        drop(upper);
        stale.txn().commit()
    };
    let met = || session.counts().stated_over_hosts.load(Ordering::Relaxed);
    assert_eq!(ended(true), Err(WriterError::Conflict));
    assert_eq!(met(), 1);
    let taken = ended(false);
    assert!(matches!(taken, Ok(Committed::Published(_))), "{taken:?}");
    assert_eq!(met(), 1);
}

/// One handle that writes at once makes several writes in one
/// transaction, as a restore and a load do: over the node that hosts a
/// Merk, over it again, and over another key. Its own earlier writes
/// are no commits from outside, and a second write of the host's key is
/// over the transaction's own entry: nothing is met, and the commit is
/// published.
#[test]
fn a_handle_that_writes_at_once_again_meets_no_write_of_its_own_transaction() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        LigninUnkept::new(base, session.begin())
    };
    let child = LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    };
    // The element and a node of the Merk it hosts, committed: the
    // record of the element's node names that Merk.
    let above = {
        let first = begin();
        let view: LigninView<'_> = (&first).into();
        let staged = LigninBatch::new();
        staged.enter(&child, b"tree").expect("the enter is staged");
        let mut upper = open_in(view, &ROOT, Some(&staged), None);
        apply(&mut upper, &[put(50, 0)]);
        let above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), None);
        apply(&mut lower, &[put(1, 0)]);
        drop(lower);
        (staged.apply(view).value).expect("the batch is applied");
        let committed = first.txn().commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        above
    };
    let met = || session.counts().stated_over_hosts.load(Ordering::Relaxed);
    let again = begin();
    let view: LigninView<'_> = (&again).into();
    let mut upper = open_at_once(view, &above);
    apply(&mut upper, &[put(50, 3)]);
    apply(&mut upper, &[put(50, 4)]);
    apply(&mut upper, &[put(60, 1)]);
    apply(&mut upper, &[put(50, 5), put(60, 2)]);
    drop(upper);
    let committed = again.txn().commit();
    assert!(
        matches!(committed, Ok(Committed::Published(_))),
        "{committed:?}"
    );
    assert_eq!(met(), 0);
}

/// A handle that writes at once and lives over the end of its
/// transaction has a stamp from before that end. What it read cannot be
/// dated: after a rollback it may hold what the rollback took back. So a
/// value that it states over the node that hosts a Merk is taken as
/// met, and the commit of the transaction is refused as a conflict,
/// after a rollback and after a commit alike. A handle that is opened
/// after the end states the same value, and its commit is published.
#[test]
fn a_handle_that_lives_over_the_end_of_its_transaction_is_not_dated() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let session = path.keep_nothing().expect("a session over the pages");
    let begin = || {
        let base = LigninSnapshot::new(path.snapshot().under(Lease::take()));
        LigninUnkept::new(base, session.begin())
    };
    let child = LigninSubtree {
        prefix: [222; 32],
        host: Some(LigninHost {
            subtree: ROOT.prefix,
            key: be(50),
            hosted: vec![[222; 32]],
        }),
    };
    // The element and a node of the Merk it hosts, committed: the
    // record of the element's node names that Merk.
    let above = {
        let first = begin();
        let view: LigninView<'_> = (&first).into();
        let staged = LigninBatch::new();
        staged.enter(&child, b"tree").expect("the enter is staged");
        let mut upper = open_in(view, &ROOT, Some(&staged), None);
        apply(&mut upper, &[put(50, 0)]);
        let above = upper.root_key();
        drop(upper);
        let mut lower = open_in(view, &child, Some(&staged), None);
        apply(&mut lower, &[put(1, 0)]);
        drop(lower);
        (staged.apply(view).value).expect("the batch is applied");
        let committed = first.txn().commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        above
    };
    let met = || session.counts().stated_over_hosts.load(Ordering::Relaxed);
    for (round, commits) in [(1, false), (2, true)] {
        let over = begin();
        let view: LigninView<'_> = (&over).into();
        let mut upper = open_at_once(view, &above);
        apply(&mut upper, &[put(50, 10 * round)]);
        match commits {
            true => {
                let committed = over.txn().commit();
                assert!(
                    matches!(committed, Ok(Committed::Published(_))),
                    "{committed:?}"
                );
            }
            false => over.txn().rollback().expect("the rollback"),
        }
        assert_eq!(met(), round - 1);
        apply(&mut upper, &[put(50, 10 * round + 1)]);
        drop(upper);
        assert_eq!(over.txn().commit(), Err(WriterError::Conflict));
        assert_eq!(met(), round);
        let mut anew = open_at_once(view, &above);
        apply(&mut anew, &[put(50, 10 * round + 1)]);
        drop(anew);
        let committed = over.txn().commit();
        assert!(
            matches!(committed, Ok(Committed::Published(_))),
            "{committed:?}"
        );
        assert_eq!(met(), round);
    }
}
