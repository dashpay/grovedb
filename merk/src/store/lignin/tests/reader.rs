//! The lower halves of the reader held to what a handle of Merk reads.
//!
//! A Merk of each tree type is written by random batches and committed
//! now and then. After each batch every node of it is read through a
//! handle of the store, which is what Merk reads, and the lower halves of
//! the reader are asked for the same Merk: [`Pages`] on a snapshot of what
//! is committed, and [`Keyed`] on the write transaction with the batches
//! it has not committed, and on a write scope of it. Each is held to the
//! handle on its own view:
//!
//! - the records it reaches from the root by their names are the nodes of
//!   the tree, each with its key, its value, its hashes, its feature, the
//!   aggregate of each link and the length of Merk's record;
//! - a read by key finds every node, and none under a key that the tree
//!   does not hold;
//! - the values from key to key, in both orders and from and to keys the
//!   tree holds and does not hold, are the nodes of that span in order,
//!   with the first record past its end shown without a value, and a
//!   record that is shown names its children as one that is read by its
//!   key.
//!
//! A second test holds each rule by which a lower half leaves a read to
//! Merk's path, and what the lower half on a view that reads by key does
//! where the location of a cell ends under it.
//!
//! A third holds the proof that the reader makes of a list of query items
//! in one Merk ([`prove`]) to the one a Merk makes on a handle of the same
//! view: the same operations, the same limit left and the same cost.
//!
//! The last holds how deep the two walks of proofs go. They go down a
//! Merk of the greatest depth on the stack of an ordinary thread, and
//! where the links of a Merk lead in a round they fail the read there
//! and do not go on.

use std::{cell::Cell, collections::BTreeMap};

use grovedb_costs::OperationCost;
use grovedb_element::{
    reference_path::ReferencePathType, BackwardReference, BackwardReferences, Element,
};
use grovedb_storage::{prefix::build_prefix, FlatStore};
use grovedb_version::version::GROVE_VERSIONS;
use lignin_format::v2::spine::DEEPEST;

use super::{
    apply, basic, be, commit, feature, key, open, proof::elements, random_batch, version,
    views::Facade, Lignin, Outcome, Random, Unsteady, NO_VALUE_DEFINED_COST, ROOT, TREE_TYPES,
};
use crate::{
    proofs::{query::QueryItem, Node, Op as ProofOp, Query},
    store::{
        lignin::{
            reader::{
                prove, prove_aggregate, root_hash, Answer, HashOf, Keyed, Lower, Over, Pages, Paid,
                Record, Rule, Span, Stop, Visit, FLAT_RECORDS, NOT_HOSTED, NO_BASE, NO_PROOF,
                SECONDARY, UNLINKED,
            },
            LigninNodeStore, LigninSnapshot, LigninSubtree, LigninView, LigninWriter,
        },
        NodeChange, NodeStore,
    },
    tree::{AggregateData, TreeNode},
    CryptoHash, Error, Merk, Op, TreeFeatureType, TreeType,
};

const NO_PATH: &[&[u8]] = &[];

/// Every node of the Merk of `store`, in key order, as a handle reads it.
fn nodes<'db, S: NodeStore<'db>>(store: &S) -> Vec<TreeNode> {
    let root = store.root_key().unwrap().expect("the root-key record");
    let mut found = Vec::new();
    let mut ahead: Vec<Vec<u8>> = root.into_iter().collect();
    while let Some(key) = ahead.pop() {
        let node = store
            .get_node(&key, NO_VALUE_DEFINED_COST, version())
            .unwrap()
            .expect("the node is read")
            .expect("a node that is linked is stored");
        for left in [true, false] {
            ahead.extend(node.link(left).map(|link| link.key().to_vec()));
        }
        found.push(node);
    }
    found.sort_by(|a, b| a.key().cmp(b.key()));
    found
}

/// Holds `record`, a record of `merk`, to `node`.
fn same_node<L: Lower>(lower: &mut L, merk: &L::Merk, record: &L::Record, node: &TreeNode) {
    let at = format!("the node under {:?}", node.key());
    assert_eq!(record.key(), node.key(), "{at}");
    assert_eq!(
        lower.value(merk, record).expect("a value"),
        node.value_as_slice(),
        "{at}"
    );
    assert_eq!(
        record.value_len() as usize,
        node.value_as_slice().len(),
        "{at}"
    );
    assert_eq!(
        record.record_len().expect("a length"),
        node.encode().len(),
        "{at}"
    );
    assert_eq!(
        record.feature().expect("a feature"),
        node.feature_type(),
        "{at}"
    );
    assert_eq!(
        record.is_plain(),
        node.feature_type() == crate::TreeFeatureType::BasicMerkNode,
        "{at}"
    );
    let hash = |lower: &mut L, of| lower.hash(merk, record, of).expect("a hash");
    assert_eq!(hash(lower, HashOf::Value), *node.value_hash(), "{at}");
    assert_eq!(hash(lower, HashOf::KeyValue), *node.kv_hash(), "{at}");
    for left in [true, false] {
        let link = node.link(left);
        assert_eq!(record.has_child(left), link.is_some(), "{at}");
        assert_eq!(record.child(left).is_some(), link.is_some(), "{at}");
        assert_eq!(
            record.child_aggregate(left).expect("an aggregate"),
            link.map(|link| link.aggregate_data()),
            "{at}"
        );
        match link {
            Some(link) => assert_eq!(hash(lower, HashOf::Child { left }), *link.hash(), "{at}"),
            None => assert!(lower.hash(merk, record, HashOf::Child { left }).is_err()),
        }
    }
}

/// Holds what `lower` answers for the Merk that no element hosts to
/// `nodes`, the nodes of that Merk in key order, with reads the numbers
/// of `random` choose.
fn held_to<L: Lower>(lower: &mut L, nodes: &[TreeNode], random: &mut Random, at: &str) {
    let merk = lower.base().expect("the base Merk");

    // Every node, by the names the records give.
    let mut reached = Vec::new();
    let mut ahead: Vec<L::Link> = lower.root(&merk).expect("a root").into_iter().collect();
    while let Some(link) = ahead.pop() {
        let Answer::Record(record) = lower.record(&merk, &link).expect("a record") else {
            panic!("a node that is linked is removed, {at}");
        };
        ahead.extend(
            [true, false]
                .into_iter()
                .filter_map(|left| record.child(left)),
        );
        reached.push(record);
    }
    reached.sort_by(|a, b| a.key().cmp(b.key()));
    assert_eq!(
        reached.len(),
        nodes.len(),
        "the nodes that are reached, {at}"
    );
    for (record, node) in reached.iter().zip(nodes) {
        same_node(lower, &merk, record, node);
    }
    let root_key = lower.base_root_key().expect("the root-key record");
    let root = lower.root(&merk).expect("a root");
    assert_eq!(root.is_some(), root_key.is_some(), "{at}");

    // Every node by its key, and keys that hold none.
    for node in nodes {
        let found = lower.find(&merk, NO_PATH, node.key()).expect("a read");
        same_node(lower, &merk, &found.expect("the node is found"), node);
    }
    for _ in 0..40 {
        let mut absent = key(random.below(400));
        absent.push(0xfe);
        let found = lower.find(&merk, NO_PATH, &absent).expect("a read");
        assert!(found.is_none(), "a node under {absent:?}, {at}");
    }

    // The values from key to key, in a walk that goes on from one span to
    // the next and is begun again now and then.
    let mut keys = lower.keys(Some(&merk), NO_PATH).expect("a walk");
    for _ in 0..60 {
        if random.below(4) == 0 {
            keys = lower.keys(Some(&merk), NO_PATH).expect("a walk");
        }
        let bound = |random: &mut Random| match random.below(4) {
            0 => None,
            1 if !nodes.is_empty() => {
                let node = &nodes[random.below(nodes.len() as u64) as usize];
                Some(node.key().to_vec())
            }
            _ => {
                let mut bound = key(random.below(400));
                if random.below(2) == 0 {
                    bound.push(0x80);
                }
                Some(bound)
            }
        };
        let ascending = random.below(2) == 0;
        let (from, to) = (bound(random), bound(random));
        let most = match random.below(3) {
            0 => 1 + random.below(5) as usize,
            _ => usize::MAX,
        };
        let span = Span {
            from: from.as_deref(),
            to: to.as_deref(),
            ascending,
        };
        // What the span holds, in its order: the keys from `from` on, up
        // to the first that is past `to`, which is shown with no value.
        let from_on = |key: &[u8]| match (&from, ascending) {
            (None, _) => true,
            (Some(from), true) => key >= from.as_slice(),
            (Some(from), false) => key <= from.as_slice(),
        };
        let mut ordered: Vec<&TreeNode> = nodes.iter().filter(|node| from_on(node.key())).collect();
        if !ascending {
            ordered.reverse();
        }
        let mut expected: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        let mut through = true;
        for node in ordered {
            if span.is_past(node.key()) {
                expected.push((node.key().to_vec(), None));
                through = false;
                break;
            }
            expected.push((node.key().to_vec(), Some(node.value_as_slice().to_vec())));
            if expected.len() == most {
                through = false;
                break;
            }
        }
        let mut seen: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        let mut lengths: Vec<usize> = Vec::new();
        let went_through = lower
            .values(&mut keys, span, &mut |row| {
                seen.push((row.key.to_vec(), row.value.map(<[u8]>::to_vec)));
                lengths.push(row.record_len);
                Ok(seen.len() < most)
            })
            .expect("the values");
        let asked = format!("from {from:?} to {to:?}, ascending {ascending}, at most {most}, {at}");
        assert_eq!(seen, expected, "{asked}");
        assert_eq!(went_through, through, "{asked}");

        // A row states the length of Merk's record of its node where it
        // has a value, and the record under its key names the node's
        // children.
        for ((key, value), stated) in seen.iter().zip(&lengths).take(3) {
            let record = lower.find(&merk, NO_PATH, key).expect("a read by key");
            let record = record.expect("the record of a row");
            let record_len = match value {
                Some(_) => record.record_len().expect("a length"),
                None => 0,
            };
            assert_eq!(*stated, record_len, "{asked}");
            let node = nodes.binary_search_by(|node| node.key().cmp(record.key()));
            let node = &nodes[node.expect("a node of the tree")];
            for left in [true, false] {
                let child = record.child(left).map(|link| {
                    match lower.record(&merk, &link).expect("a record") {
                        Answer::Record(child) => child.key().to_vec(),
                        Answer::Removed => panic!("a node that is linked is removed, {asked}"),
                    }
                });
                let linked = node.link(left).map(|link| link.key());
                assert_eq!(child.as_deref(), linked, "{asked}");
            }
        }
    }
}

fn one_merk(tree_type: TreeType, seed: u64) {
    let lignin = Lignin::with_stated_value_hashes();
    let path = lignin.path();
    let mut random = Random(seed);
    let mut model = std::collections::BTreeMap::new();
    let mut transaction = path.begin();
    for round in 0..14 {
        let at = format!("round {round} of {tree_type:?}, seed {seed}");
        let batch = random_batch(&mut random, tree_type, &mut model, true);
        let mut merk = open(LigninNodeStore::immediate(&transaction, ROOT), tree_type);
        apply(&mut merk, &batch);
        drop(merk);

        // The transaction with what it has not committed, read from
        // outside every scope and through a scope of it.
        let handle = LigninNodeStore::read_only(&transaction, ROOT);
        let written = nodes(&handle);
        let mut keyed = Keyed::new(LigninView::from(&transaction));
        held_to(
            &mut keyed,
            &written,
            &mut random,
            &format!("in the transaction, {at}"),
        );
        {
            let writer = LigninWriter::new(transaction.scope().expect("a scope"));
            let mut keyed = Keyed::new(LigninView::from(&writer));
            held_to(
                &mut keyed,
                &written,
                &mut random,
                &format!("in a scope, {at}"),
            );
            writer.into_scope().merge();
        }

        if round % 3 == 2 {
            assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
            transaction = path.begin();
        }

        // What is committed, on the pages of a snapshot.
        let snapshot = LigninSnapshot::new(path.snapshot());
        let committed = nodes(&LigninNodeStore::read_only(&snapshot, ROOT));
        let operation = snapshot.snapshot().operation();
        let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
        held_to(
            &mut pages,
            &committed,
            &mut random,
            &format!("on pages, {at}"),
        );
    }
}

#[test]
fn the_lower_halves_of_the_reader_read_a_merk_as_its_handle_does() {
    for (number, tree_type) in TREE_TYPES.into_iter().enumerate() {
        one_merk(tree_type, 0x0bad_5eed + number as u64);
    }
}

/// The rule by which `answer` is passed on.
fn passed<T>(answer: Result<T, Stop>, read: &str) -> Rule {
    match answer {
        Err(Stop::Passed(rule)) => rule,
        Err(Stop::Failed(error)) => panic!("{read} failed: {error}"),
        Ok(_) => panic!("{read} is answered"),
    }
}

const WHOLE: Span<'static> = Span {
    from: None,
    to: None,
    ascending: true,
};

/// What a lower half leaves to Merk's path, each by the rule it names.
///
/// On pages: a grove with no root subtree; a root subtree of a tree that
/// keeps flat records; a subtree that the directory holds under a path
/// which nothing was said to host; and a miss by key and a range in a
/// subtree that holds a record no node links, where a node that the tree
/// links is found. On a view that reads by key: a flat record, by key
/// and in a range, and a Merk that an element hosts beside its first.
/// Such a view reads the record that no node links as a node, as a
/// handle does.
#[test]
fn the_lower_halves_pass_on_what_they_do_not_read() {
    // No root subtree, and then one of a tree that keeps flat records.
    let facade = Facade::new();
    {
        let snapshot = LigninSnapshot::new(facade.db.snapshot());
        let operation = snapshot.snapshot().operation();
        let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
        assert_eq!(passed(pages.base(), "the base Merk"), NO_BASE);
        let root_key = pages.base_root_key();
        assert_eq!(passed(root_key, "the root-key record"), NO_BASE);
        assert_eq!(format!("{pages:?}"), "Pages { .. }");
    }
    let transaction = facade.db.begin();
    let handle = LigninNodeStore::immediate(&transaction, ROOT);
    (handle.enter(TreeType::MmrTree)).expect("the subtree is entered");
    let put = FlatStore::put(&handle, b"a record", b"its bytes", None);
    put.unwrap().expect("a put");
    drop(handle);
    facade.commit(&transaction);
    {
        let snapshot = LigninSnapshot::new(facade.db.snapshot());
        let operation = snapshot.snapshot().operation();
        let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
        assert_eq!(passed(pages.base(), "the base Merk"), FLAT_RECORDS);
    }
    let transaction = facade.db.begin();
    let mut keyed = Keyed::new(LigninView::from(&transaction));
    let merk = keyed.base().expect("the base Merk");
    let by_key = keyed.find(&merk, NO_PATH, b"a record");
    assert_eq!(passed(by_key, "a flat record by its key"), FLAT_RECORDS);
    let mut keys = keyed.keys(Some(&merk), NO_PATH).expect("a walk");
    let range = keyed.values(&mut keys, WHOLE, &mut |_| Ok(true));
    assert_eq!(passed(range, "a range over a flat record"), FLAT_RECORDS);
    assert_eq!(format!("{keys:?}"), "KeyedKeys { .. }");
    drop(keys);
    assert_eq!(format!("{keyed:?}"), "Keyed { .. }");
    drop(transaction);

    // How a stop and an answer print.
    let stop = Stop::Passed(NO_BASE);
    assert_eq!(
        stop.to_string(),
        "the reader passes on a grove with no root subtree"
    );
    assert_eq!(
        format!("{stop:?}"),
        "Passed(Rule(\"a grove with no root subtree\"))"
    );
    let stop = Stop::from(crate::Error::CorruptedState("a state"));
    let printed = stop.to_string();
    assert!(
        printed.starts_with("a read of the reader failed: "),
        "{printed}"
    );
    assert_eq!(format!("{:?}", Answer::<u8>::Removed), "Removed");

    // A Merk, a record in its subtree that no node links, and a subtree
    // that nothing hosts.
    let lignin = Lignin::new();
    let path = lignin.path();
    let transaction = path.begin();
    let batch: Vec<_> = (1..=7).map(|n| basic(n, &[n as u8; 8])).collect();
    let mut merk = open(
        LigninNodeStore::immediate(&transaction, ROOT),
        TreeType::NormalTree,
    );
    apply(&mut merk, &batch);
    drop(merk);
    assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().expect("a scope"));
    let feature = TreeFeatureType::BasicMerkNode;
    let unlinked = TreeNode::new(be(100), vec![9; 30], None, feature).unwrap();
    let store = LigninNodeStore::immediate(&writer, ROOT);
    let put = store.write_node(&unlinked, NodeChange::ValueWritten);
    put.unwrap().expect("the record is put");
    drop(store);
    let stray: &[&[u8]] = &[b"hosted by none"];
    let prefix = build_prefix(stray.into()).value;
    let store = LigninNodeStore::immediate(&writer, LigninSubtree::alone(prefix));
    (store.enter(TreeType::NormalTree)).expect("the subtree is entered");
    drop(store);
    writer.into_scope().merge();
    assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));

    let snapshot = LigninSnapshot::new(path.snapshot());
    let linked = nodes(&LigninNodeStore::read_only(&snapshot, ROOT));
    assert_eq!(linked.len(), 7);
    {
        let operation = snapshot.snapshot().operation();
        let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
        let merk = pages.base().expect("the base Merk");
        for node in &linked {
            let found = pages.find(&merk, NO_PATH, node.key()).expect("a read");
            assert_eq!(found.expect("the node is found").key(), node.key());
        }
        let record = pages.find(&merk, NO_PATH, unlinked.key());
        assert_eq!(passed(record, "the key of the record"), UNLINKED);
        let miss = pages.find(&merk, NO_PATH, &be(50));
        assert_eq!(passed(miss, "a key that holds nothing"), UNLINKED);
        let range = pages.keys(Some(&merk), NO_PATH);
        assert_eq!(passed(range, "a range"), UNLINKED);
        assert_eq!(passed(pages.none_at(stray), "a path"), NOT_HOSTED);
        let walk = pages.keys(None, stray);
        assert_eq!(passed(walk, "a walk of the path"), NOT_HOSTED);
        let nothing: &[&[u8]] = &[b"no subtree"];
        pages.none_at(nothing).expect("a path with no subtree");
    }

    let transaction = path.begin();
    let mut keyed = Keyed::new(LigninView::from(&transaction));
    let merk = keyed.base().expect("the base Merk");
    let record = keyed.find(&merk, NO_PATH, unlinked.key()).expect("a read");
    let record = record.expect("the record is read as a node");
    assert!(format!("{record:?}").starts_with("KeyedRecord("));
    let value = keyed.value(&merk, &record).expect("a value").to_vec();
    assert_eq!(value, unlinked.value_as_slice());
    let mut shown = Vec::new();
    let mut keys = keyed.keys(Some(&merk), NO_PATH).expect("a walk");
    let through = keyed.values(&mut keys, WHOLE, &mut |row| {
        shown.push(row.key.to_vec());
        Ok(true)
    });
    assert!(through.expect("the values"));
    let mut expected: Vec<Vec<u8>> = linked.iter().map(|node| node.key().to_vec()).collect();
    expected.push(unlinked.key().to_vec());
    assert_eq!(shown, expected);
    let host = keyed.find(&merk, NO_PATH, &be(4)).expect("a read");
    let host = host.expect("a node");
    let second = keyed.hosted(&host, 1, stray);
    assert_eq!(passed(second, "a second Merk of an element"), SECONDARY);
    (keyed.hosted(&host, 0, stray)).expect("the first Merk of an element");
    assert!(keyed.at(stray).expect("a Merk by its path").is_some());
    keyed
        .none_at(stray)
        .expect("a view that names a Merk by its path");
}

/// The lower half on a view that reads by key loads a node as a handle
/// does (`a_node_whose_location_went_stale_between_two_reads_is_read_again`):
/// where the location of its cell ended before a child was read through
/// it, the node is read again, and a link that leads to no node is a
/// read that failed.
#[test]
fn the_lower_half_by_key_reads_a_node_again_whose_location_ended() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().expect("a scope"));
    let mut root = None;
    let batch: Vec<_> = (1..=7).map(|n| basic(n, &[n as u8; 8])).collect();
    commit(&writer, &ROOT, &mut root, &batch);

    for (stale, asked) in [(0, [1, 2, 0]), (1, [2, 3, 1]), (20, [21, 22, 20])] {
        let view = Unsteady::over(&writer).stale(stale);
        let mut keyed = Keyed::new(LigninView(&view));
        let merk = keyed.base().expect("the base Merk");
        let found = keyed.find(&merk, NO_PATH, &be(4)).expect("a read");
        let found = found.expect("the root of the tree");
        assert_eq!(view.asked.counts(), asked);
        for (left, key) in [(true, be(2)), (false, be(6))] {
            let link = found.child(left).expect("the root has two children");
            let Answer::Record(child) = keyed.record(&merk, &link).expect("a record") else {
                panic!("a node that is linked is removed");
            };
            assert_eq!(child.key(), key);
        }
    }

    let view = Unsteady::over(&writer).stale(1).missing(1);
    let mut keyed = Keyed::new(LigninView(&view));
    let merk = keyed.base().expect("the base Merk");
    match keyed.find(&merk, NO_PATH, &be(4)) {
        Err(Stop::Failed(error)) => assert!(
            error.to_string().contains("a link leads to no node"),
            "{error}"
        ),
        Err(Stop::Passed(rule)) => panic!("passed on: {rule}"),
        Ok(_) => panic!("a node whose link leads to no node is read"),
    }
    assert_eq!(view.asked.counts(), [2, 2, 1]);
}

/// The lower half on a view that reads by key gives the value of a record
/// that was read without it only for the node the record is of
/// (`LigninNodeStore::load_node_value`): a node that was written or
/// removed since is a read that failed.
#[test]
fn the_lower_half_by_key_gives_no_value_of_a_node_that_changed_since_its_record() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().expect("a scope"));
    let mut root = None;
    let batch: Vec<_> = (1..=7).map(|n| basic(n, &[n as u8; 8])).collect();
    commit(&writer, &ROOT, &mut root, &batch);

    let mut keyed = Keyed::new(LigninView::from(&writer));
    let merk = keyed.base().expect("the base Merk");
    let top = keyed.find(&merk, NO_PATH, &be(4)).expect("a read");
    let top = top.expect("the root of the tree");
    let child = |keyed: &mut Keyed<'_>, left| {
        let link = top.child(left).expect("the root has two children");
        match keyed.record(&merk, &link).expect("a record") {
            Answer::Record(child) => child,
            Answer::Removed => panic!("a node that is linked is removed"),
        }
    };
    let (left, right) = (child(&mut keyed, true), child(&mut keyed, false));
    assert_eq!((left.key(), right.key()), (&be(2)[..], &be(6)[..]));
    // Read as they are, each has the value it was written with.
    assert_eq!(keyed.value(&merk, &left).expect("a value"), [2; 8]);
    assert_eq!(keyed.value(&merk, &right).expect("a value"), [6; 8]);

    commit(&writer, &ROOT, &mut root, &[basic(2, b"another value")]);
    commit(&writer, &ROOT, &mut root, &[(be(6), crate::Op::Delete)]);
    let failed = |keyed: &mut Keyed<'_>, record, words: &str| match keyed.value(&merk, record) {
        Err(Stop::Failed(error)) => assert!(error.to_string().contains(words), "{error}"),
        Err(Stop::Passed(rule)) => panic!("passed on: {rule}"),
        Ok(value) => panic!("{value:?} is given"),
    };
    let written = "a node was written before its value was read";
    failed(&mut keyed, &left, written);
    let removed = "a node was removed before its value was read";
    failed(&mut keyed, &right, removed);
}

/// A query item over the keys a test Merk holds and keys it does not.
fn an_item(random: &mut Random) -> QueryItem {
    let a_key = |random: &mut Random| match random.below(8) {
        // A node whose value is an element of GroveDB.
        0 | 1 => vec![0xe0, random.below(12) as u8],
        2 => Vec::new(),
        3 => vec![0xff; 9],
        4 => {
            let mut between = key(random.below(300));
            between.push(0);
            between
        }
        _ => key(random.below(300)),
    };
    let (a, b) = (a_key(random), a_key(random));
    let (low, high) = match a <= b {
        true => (a, b),
        false => (b, a),
    };
    match random.below(12) {
        0..=2 => QueryItem::Key(low),
        3 => QueryItem::Range(low..high),
        4 => QueryItem::RangeInclusive(low..=high),
        5 => QueryItem::RangeFull(..),
        6 => QueryItem::RangeFrom(low..),
        7 => QueryItem::RangeTo(..high),
        8 => QueryItem::RangeToInclusive(..=high),
        9 => QueryItem::RangeAfter(low..),
        10 => QueryItem::RangeAfterTo(low..high),
        _ => QueryItem::RangeAfterToInclusive(low..=high),
    }
}

/// The key of the node that holds an item with a referrer.
const REFERRED: [u8; 2] = [0xe0, 11];

/// An item with a referrer in its list: the value it is stored with, and
/// the value a proof shows it with, which has the list emptied.
fn referred_item() -> (Vec<u8>, Vec<u8>) {
    let referrer = BackwardReference {
        inverted_reference: ReferencePathType::AbsolutePathReference(vec![vec![4], vec![5]]),
        cascade_on_update: false,
    };
    let item = |referrers| {
        Element::ItemWithBackwardsReferences(vec![8; 30], referrers, None)
            .serialize(version())
            .expect("an element")
    };
    let stored = item(BackwardReferences::new(3, vec![referrer]));
    let shown = item(BackwardReferences::with_max_incoming(3));
    assert_ne!(stored, shown);
    (stored, shown)
}

/// Holds the proofs that the reader makes through `lower` of lists of
/// query items in the Merk that no element hosts to those of `merk`, a
/// Merk on a handle of the same view, on every grove version: three lists
/// that are named here, then drawn ones. It answers how many proofs were
/// compared and how many nodes they found.
fn proves_as<'db, L: Lower, S: NodeStore<'db>>(
    lower: &mut L,
    merk: impl Fn() -> Merk<S>,
    tree_type: TreeType,
    random: &mut Random,
    at: &str,
) -> (usize, usize) {
    let base = lower.base().expect("the base Merk");
    let Some(root) = lower.root(&base).expect("a root") else {
        return (0, 0);
    };
    let Answer::Record(root) = lower.record(&base, &root).expect("a record") else {
        panic!("the root is removed, {at}");
    };
    let (mut proofs, mut found) = (0, 0);
    // The lists that are asked on every grove version before the drawn
    // ones: the item with a referrer, and a range that begins after the
    // key of the root with nothing left of the limit, in both orders.
    let after_the_root = || vec![QueryItem::RangeAfter(root.key().to_vec()..)];
    let named: [(Vec<QueryItem>, Option<u16>, bool); 3] = [
        (vec![QueryItem::Key(REFERRED.to_vec())], None, true),
        (after_the_root(), Some(0), true),
        (after_the_root(), Some(0), false),
    ];
    for round in 0..named.len() * GROVE_VERSIONS.len() + 40 {
        let grove_version = &GROVE_VERSIONS[round % GROVE_VERSIONS.len()];
        let (items, limit, left_to_right) = match named.get(round / GROVE_VERSIONS.len()) {
            Some(named) => named.clone(),
            None => {
                let mut query = Query::new();
                for _ in 0..1 + random.below(3) {
                    query.insert_item(an_item(random));
                }
                let limit = match random.below(5) {
                    0 | 1 => None,
                    2 => Some(1),
                    _ => Some(1 + random.below(7) as u16),
                };
                (query.items, limit, random.below(3) != 0)
            }
        };
        let asked = format!(
            "{items:?} with the limit {limit:?}, left to right {left_to_right}, round {round}, \
             {at}"
        );

        // A Merk that was opened for this proof alone: it has its root
        // in memory and fetches every other node it goes to.
        let mut through_merk = OperationCost::default();
        let expected = merk()
            .prove_unchecked_query_items(&items, limit, left_to_right, grove_version)
            .unwrap_add_cost(&mut through_merk);
        let (expected, left) = expected.unwrap_or_else(|error| panic!("{asked}: {error}"));
        let expected: Vec<ProofOp> = expected.into_iter().collect();
        let nodes = || {
            expected.iter().filter_map(|op| match op {
                ProofOp::Push(node) | ProofOp::PushInverted(node) => Some(node),
                _ => None,
            })
        };
        match round / GROVE_VERSIONS.len() {
            // The item is shown with its list of referrers emptied.
            0 => {
                let shown: Vec<_> = nodes().filter_map(Node::key_and_value).collect();
                let (_, emptied) = referred_item();
                assert_eq!(shown, [(&REFERRED[..], &emptied[..])], "{asked}");
            }
            // With nothing left of the limit the root is shown with its
            // key, as the bound of the range, by a proof of version 0 and
            // by no later one.
            1 | 2 => {
                let proof = &grove_version.grovedb_versions.operations.proof;
                let version_0 = proof.prove_query_non_serialized == 0;
                let shows_a_bound = nodes().any(|node| node.key().is_some());
                assert_eq!(shows_a_bound, version_0, "{asked}");
            }
            _ => {}
        }

        let mut cost = OperationCost::default();
        let proved = prove(
            lower,
            &base,
            &root,
            &items,
            limit,
            left_to_right,
            None,
            grove_version,
            &mut cost,
        );
        let proved = proved.unwrap_or_else(|stop| panic!("{asked}: {stop}"));
        assert_eq!(proved.ops, expected, "{asked}");
        assert_eq!(proved.limit, left, "{asked}");
        assert_eq!(cost, through_merk, "{asked}");

        // The nodes the query found are those the proof shows with a
        // value, and in a tree whose hashes hold an aggregate the proof
        // shows nodes with one.
        let with_a_value = |node: &Node| {
            matches!(
                node,
                Node::KV(..)
                    | Node::KVValueHash(..)
                    | Node::KVValueHashFeatureType(..)
                    | Node::KVCount(..)
                    | Node::KVSum(..)
                    | Node::KVCountSum(..)
                    | Node::KVCountBigSum(..)
                    | Node::KVBigSum(..)
            )
        };
        let shown = expected.iter().filter(|op| match op {
            ProofOp::Push(node) | ProofOp::PushInverted(node) => with_a_value(node),
            _ => false,
        });
        proofs += 1;
        found += shown.count();
        // One Merk that makes the proof and then a shorter one is charged
        // for a node once, and so is the reader that is told what the
        // first proof paid for.
        if let Some(limit) = limit.filter(|limit| *limit > 1) {
            let one = merk();
            let prove_with = |limit: u16, cost: &mut OperationCost| {
                one.prove_unchecked_query_items(&items, Some(limit), left_to_right, grove_version)
                    .unwrap_add_cost(cost)
                    .unwrap_or_else(|error| panic!("{asked}: {error}"))
            };
            let (mut first, mut second) = (OperationCost::default(), OperationCost::default());
            prove_with(limit, &mut first);
            let (again, _) = prove_with(limit - 1, &mut second);
            let mut paid = Paid::default();
            let (mut first_read, mut second_read) =
                (OperationCost::default(), OperationCost::default());
            let mut prove_through = |limit: u16, cost: &mut OperationCost| {
                let proved = prove(
                    lower,
                    &base,
                    &root,
                    &items,
                    Some(limit),
                    left_to_right,
                    Some(&mut paid),
                    grove_version,
                    cost,
                );
                proved.unwrap_or_else(|stop| panic!("{asked}: {stop}"))
            };
            prove_through(limit, &mut first_read);
            let shorter = prove_through(limit - 1, &mut second_read);
            assert_eq!(
                shorter.ops,
                again.into_iter().collect::<Vec<_>>(),
                "{asked}"
            );
            assert_eq!((first_read, second_read), (first, second), "{asked}");
        }
        // The root hash of the Merk, as a tree that is a row of a proof
        // is shown with it.
        let mut through_merk = OperationCost::default();
        let expected = merk().root_hash().unwrap_add_cost(&mut through_merk);
        let mut cost = OperationCost::default();
        let hash = root_hash(lower, &base, &root, tree_type, &mut cost);
        let hash = hash.unwrap_or_else(|stop| panic!("the root hash, {at}: {stop}"));
        assert_eq!(
            (hash, cost),
            (expected, through_merk),
            "the root hash, {at}"
        );
    }
    (proofs, found)
}

/// The proof of a list of query items in one Merk, through each lower
/// half and on every grove version, is the proof a Merk makes on a handle
/// of the same view and costs what that costs: for a Merk of each tree
/// type that holds elements of the kinds a proof tells apart, written by
/// random batches, in the transaction that wrote it and in a snapshot of
/// what is committed. So is the root hash of the Merk.
#[test]
fn the_reader_proves_a_list_of_query_items_as_a_merk_does() {
    let (mut proofs, mut found) = (0, 0);
    for (number, tree_type) in TREE_TYPES.into_iter().enumerate() {
        let lignin = Lignin::with_stated_value_hashes();
        let path = lignin.path();
        let mut random = Random(0x0c0f_fee0 + number as u64);
        let mut model = BTreeMap::new();
        let mut transaction = path.begin();
        for round in 0..6 {
            let at = format!("round {round} of {tree_type:?}");
            let mut batch: BTreeMap<Vec<u8>, _> =
                (random_batch(&mut random, tree_type, &mut model, true).into_iter()).collect();
            if round == 0 {
                batch.extend(elements(tree_type));
                let (stored, _) = referred_item();
                batch.insert(REFERRED.to_vec(), Op::Put(stored, feature(tree_type, 71)));
            }
            let batch: Vec<_> = batch.into_iter().collect();
            let mut merk = open(LigninNodeStore::immediate(&transaction, ROOT), tree_type);
            apply(&mut merk, &batch);
            drop(merk);

            let mut keyed = Keyed::new(LigninView::from(&transaction));
            let opened = || open(LigninNodeStore::read_only(&transaction, ROOT), tree_type);
            let at_view = format!("in the transaction, {at}");
            let compared = proves_as(&mut keyed, opened, tree_type, &mut random, &at_view);
            (proofs, found) = (proofs + compared.0, found + compared.1);

            if round % 2 == 1 {
                assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
                transaction = path.begin();
            }
            let snapshot = LigninSnapshot::new(path.snapshot());
            let operation = snapshot.snapshot().operation();
            let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
            // Before the first commit the Merk has no node, and nothing is
            // proved.
            let opened = || open(LigninNodeStore::read_only(&snapshot, ROOT), tree_type);
            let at_view = format!("on pages, {at}");
            let compared = proves_as(&mut pages, opened, tree_type, &mut random, &at_view);
            (proofs, found) = (proofs + compared.0, found + compared.1);
        }
    }
    assert!(proofs > 3_000, "{proofs} proofs");
    assert!(found > 6_000, "{found} nodes found");
}

/// Merk's five proofs of an aggregate over a range.
const OVER: [Over; 5] = [
    Over::Count,
    Over::Sum,
    Over::BigSum,
    Over::CountAndSum,
    Over::CountAndBigSum,
];

/// Holds the proofs that the reader makes through `lower` of an aggregate
/// over each of `ranges` in the Merk that no element hosts to those of
/// `merk`, a Merk on a handle of the same view, by each of Merk's five
/// proofs of one and on the grove versions in turn. Where the Merk makes
/// a proof the reader makes the same operations at the same cost, and
/// where the Merk ends in an error the reader passes the proof on. It
/// answers how many proofs of each of the five were made, and how many
/// were passed on.
fn aggregates_as<'db, L: Lower, S: NodeStore<'db>>(
    lower: &mut L,
    merk: impl Fn() -> Merk<S>,
    tree_type: TreeType,
    ranges: &[QueryItem],
    at: &str,
) -> ([usize; 5], usize) {
    let base = lower.base().expect("the base Merk");
    let root = match lower.root(&base).expect("a root") {
        None => None,
        Some(root) => match lower.record(&base, &root).expect("a record") {
            Answer::Record(root) => Some(root),
            Answer::Removed => panic!("the root is removed, {at}"),
        },
    };
    let (mut made, mut passed_on) = ([0; 5], 0);
    for (round, range) in ranges.iter().enumerate() {
        let grove_version = &GROVE_VERSIONS[round % GROVE_VERSIONS.len()];
        for (number, over) in OVER.into_iter().enumerate() {
            let asked = format!("{over:?} over {range:?}, {at}");
            // A Merk that was opened for this proof alone.
            let one = merk();
            let mut through_merk = OperationCost::default();
            let ops = |ops: std::collections::LinkedList<ProofOp>| -> Vec<ProofOp> {
                ops.into_iter().collect()
            };
            let expected = match over {
                Over::Count => one
                    .prove_aggregate_count_on_range(range, grove_version)
                    .unwrap_add_cost(&mut through_merk)
                    .map(|(proof, _)| ops(proof)),
                Over::Sum => one
                    .prove_aggregate_sum_on_range(range, grove_version)
                    .unwrap_add_cost(&mut through_merk)
                    .map(|(proof, _)| ops(proof)),
                Over::BigSum => one
                    .prove_aggregate_big_sum_on_range(range, grove_version)
                    .unwrap_add_cost(&mut through_merk)
                    .map(|(proof, _)| ops(proof)),
                Over::CountAndSum => one
                    .prove_aggregate_count_and_sum_on_range(range, grove_version)
                    .unwrap_add_cost(&mut through_merk)
                    .map(|(proof, ..)| ops(proof)),
                Over::CountAndBigSum => one
                    .prove_aggregate_count_and_big_sum_on_range(range, grove_version)
                    .unwrap_add_cost(&mut through_merk)
                    .map(|(proof, ..)| ops(proof)),
            };
            let mut cost = OperationCost::default();
            let proved = prove_aggregate(
                lower,
                &base,
                root.as_ref(),
                range,
                over,
                tree_type,
                &mut cost,
            );
            match (expected, proved) {
                (Ok(expected), Ok(proved)) => {
                    assert_eq!(proved, expected, "{asked}");
                    assert_eq!(cost, through_merk, "{asked}");
                    made[number] += 1;
                }
                (Err(_), Err(Stop::Passed(rule))) => {
                    assert_eq!(rule, NO_PROOF, "{asked}");
                    passed_on += 1;
                }
                (expected, proved) => {
                    panic!("{asked}: a Merk answers {expected:?} and the reader {proved:?}")
                }
            }
        }
    }
    (made, passed_on)
}

/// The proof of an aggregate over a range in one Merk, through each lower
/// half, is the proof a Merk makes on a handle of the same view and costs
/// what that costs, and the reader passes on what a Merk makes no proof
/// of: for a Merk of each tree type before it has a node and as random
/// batches write it, in the transaction that wrote it and in a snapshot
/// of what is committed, over drawn ranges and over all keys. So it is
/// in a tree whose sum fits 64 bits over a range whose sum does not.
#[test]
fn the_reader_proves_an_aggregate_over_a_range_as_a_merk_does() {
    let (mut made, mut passed_on) = ([0; 5], 0);
    let mut counted = |compared: ([usize; 5], usize)| {
        for (all, here) in made.iter_mut().zip(compared.0) {
            *all += here;
        }
        passed_on += compared.1;
        compared
    };
    for (number, tree_type) in TREE_TYPES.into_iter().enumerate() {
        let lignin = Lignin::with_stated_value_hashes();
        let path = lignin.path();
        let mut random = Random(0x0a66_7e60 + number as u64);
        let mut model = BTreeMap::new();
        let mut transaction = path.begin();
        for round in 0..5 {
            let at = format!("before round {round} of {tree_type:?}");
            let mut ranges: Vec<QueryItem> = (0..9).map(|_| an_item(&mut random)).collect();
            ranges.push(QueryItem::RangeFull(..));
            {
                let mut keyed = Keyed::new(LigninView::from(&transaction));
                let opened = || open(LigninNodeStore::read_only(&transaction, ROOT), tree_type);
                let at_view = format!("in the transaction, {at}");
                counted(aggregates_as(
                    &mut keyed, opened, tree_type, &ranges, &at_view,
                ));
            }
            {
                let snapshot = LigninSnapshot::new(path.snapshot());
                let operation = snapshot.snapshot().operation();
                let mut pages = Pages::new(&snapshot, &operation).expect("the pages of a snapshot");
                let opened = || open(LigninNodeStore::read_only(&snapshot, ROOT), tree_type);
                let at_view = format!("on pages, {at}");
                counted(aggregates_as(
                    &mut pages, opened, tree_type, &ranges, &at_view,
                ));
            }

            let mut batch: BTreeMap<Vec<u8>, _> =
                (random_batch(&mut random, tree_type, &mut model, true).into_iter()).collect();
            if round == 0 {
                batch.extend(elements(tree_type));
            }
            let batch: Vec<_> = batch.into_iter().collect();
            let mut merk = open(LigninNodeStore::immediate(&transaction, ROOT), tree_type);
            apply(&mut merk, &batch);
            drop(merk);
            if round % 2 == 1 {
                assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
                transaction = path.begin();
            }
        }
    }

    // Seven keys in a tree whose every subtree has a sum of 64 bits, and
    // two keys beside each other whose sum has more: Merk makes no proof
    // of a sum of 64 bits over the two, and makes one over all seven.
    let sums = [-i64::MAX, 0, i64::MAX, i64::MAX, 0, 0, -i64::MAX];
    let the_two = QueryItem::RangeInclusive(vec![3]..=vec![4]);
    let ranges = [the_two, QueryItem::RangeFull(..)];
    for (tree_type, expected) in [
        (TreeType::ProvableSumTree, ([0, 1, 0, 0, 0], 9)),
        (TreeType::ProvableCountProvableSumTree, ([2, 1, 0, 1, 0], 6)),
    ] {
        let lignin = Lignin::with_stated_value_hashes();
        let path = lignin.path();
        let transaction = path.begin();
        let feature = |sum: i64| match tree_type {
            TreeType::ProvableSumTree => TreeFeatureType::ProvableSummedMerkNode(sum),
            _ => TreeFeatureType::ProvableCountedAndProvableSummedMerkNode(1, sum),
        };
        let batch: Vec<_> = (sums.iter().zip(1u8..))
            .map(|(sum, key)| (vec![key], Op::Put(vec![7; 5], feature(*sum))))
            .collect();
        let mut merk = open(LigninNodeStore::immediate(&transaction, ROOT), tree_type);
        apply(&mut merk, &batch);
        drop(merk);
        let mut keyed = Keyed::new(LigninView::from(&transaction));
        let opened = || open(LigninNodeStore::read_only(&transaction, ROOT), tree_type);
        let at = format!("a sum that leaves 64 bits, {tree_type:?}");
        let compared = counted(aggregates_as(&mut keyed, opened, tree_type, &ranges, &at));
        assert_eq!(compared, expected, "{at}");
    }

    // Each of the five proofs was made, a count most often: four of the
    // twelve tree types bear one.
    assert!(made.iter().all(|made| *made > 60), "{made:?} proofs made");
    assert!(made[0] > 300, "{made:?} proofs made");
    assert!(passed_on > 3_000, "{passed_on} proofs passed on");
}

/// The stack of an ordinary thread: what a thread is given that asks for
/// no other.
const ORDINARY_STACK: usize = 2 << 20;

/// Whether a walk that took `stack` bytes of the stack of an ordinary
/// thread left its callers theirs: half of it in an optimized build,
/// and an eighth in one that is not, whose frames are several times as
/// large. A build with debug assertions is taken for one that is not
/// optimized, and so is one that says so where it is compiled
/// (`LIGNIN_TEST_UNOPTIMIZED`): the dev profile with its debug
/// assertions switched off.
fn leaves_room(stack: usize) -> bool {
    let unoptimized = cfg!(debug_assertions) || option_env!("LIGNIN_TEST_UNOPTIMIZED").is_some();
    match unoptimized {
        true => stack < ORDINARY_STACK / 8 * 7,
        false => stack < ORDINARY_STACK / 2,
    }
}

/// The address of `here`, which lies on the stack of its thread.
fn on_the_stack(here: &u8) -> usize {
    std::ptr::from_ref(here) as usize
}

/// The record of a node of [`OneWay`].
#[derive(Debug, Clone)]
struct Rung {
    at: usize,
    key: [u8; 4],
    /// The child on the right.
    below: Option<usize>,
    /// The nodes of the subtree, the node among them.
    under: u64,
}

impl Record for Rung {
    type Link = usize;

    fn key(&self) -> &[u8] {
        &self.key
    }

    fn value_len(&self) -> u32 {
        3
    }

    fn record_len(&self) -> Result<usize, Error> {
        Ok(100)
    }

    fn feature(&self) -> Result<TreeFeatureType, Error> {
        Ok(TreeFeatureType::ProvableCountedMerkNode(self.under))
    }

    fn is_plain(&self) -> bool {
        false
    }

    fn child(&self, left: bool) -> Option<usize> {
        self.below.filter(|_| !left)
    }

    fn has_child(&self, left: bool) -> bool {
        self.child(left).is_some()
    }

    fn child_aggregate(&self, left: bool) -> Result<Option<AggregateData>, Error> {
        let below = self.child(left);
        Ok(below.map(|_| AggregateData::ProvableCount(self.under.saturating_sub(1))))
    }
}

/// A lower half on a Merk that is one way down: each of its `deep` nodes
/// hangs from the one before on the right, the keys ascending, and with
/// `round` the last names the first as its child on the right. The nodes
/// count their subtrees, as those of a provable count tree do. It notes the lowest
/// address of the stack that a call of it was made at.
struct OneWay {
    deep: usize,
    round: bool,
    value: Vec<u8>,
    lowest: Cell<usize>,
}

impl OneWay {
    fn rung(&self, at: usize) -> Rung {
        let below = match (at + 1 == self.deep, self.round) {
            (false, _) => Some(at + 1),
            (true, true) => Some(0),
            (true, false) => None,
        };
        Rung {
            at,
            key: (at as u32).to_be_bytes(),
            below,
            under: (self.deep - at) as u64,
        }
    }

    fn called(&self) {
        let here = 0;
        let lowest = self.lowest.get().min(on_the_stack(&here));
        self.lowest.set(lowest);
    }
}

impl Lower for OneWay {
    type Keys = ();
    type Link = usize;
    type Merk = ();
    type Record = Rung;

    fn base(&mut self) -> Result<(), Stop> {
        Ok(())
    }

    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        Ok(None)
    }

    fn hosted<S: AsRef<[u8]>>(&mut self, _: &Rung, _: usize, _: &[S]) -> Result<(), Stop> {
        Ok(())
    }

    fn root(&mut self, (): &()) -> Result<Option<usize>, Stop> {
        Ok(Some(0))
    }

    fn record(&mut self, (): &(), link: &usize) -> Result<Answer<Rung>, Stop> {
        self.called();
        Ok(Answer::Record(self.rung(*link)))
    }

    fn find<S: AsRef<[u8]>>(&mut self, (): &(), _: &[S], _: &[u8]) -> Result<Option<Rung>, Stop> {
        Ok(None)
    }

    fn hash(&mut self, (): &(), record: &Rung, _: HashOf) -> Result<CryptoHash, Stop> {
        self.called();
        Ok([record.at as u8; 32])
    }

    fn value<'r>(&'r mut self, (): &(), _: &'r Rung) -> Result<&'r [u8], Stop> {
        self.called();
        Ok(&self.value)
    }

    fn keys<S: AsRef<[u8]>>(&mut self, _: Option<&()>, _: &[S]) -> Result<(), Stop> {
        Ok(())
    }

    fn values(&mut self, (): &mut (), _: Span<'_>, _: &mut Visit<'_>) -> Result<bool, Stop> {
        Ok(true)
    }

    fn beside(
        &mut self,
        (): &mut (),
        _: bool,
        _: usize,
        _: &mut dyn FnMut() -> Result<[u8; 32], Stop>,
        _: &mut dyn crate::store::lignin::reader::Names,
    ) -> Result<usize, Stop> {
        Ok(0)
    }
}

/// Makes `walk` on a Merk that is one way down, of `deep` nodes and with
/// `round`, on a thread with the stack of an ordinary thread: whether the
/// walk answered, or failed the read, and how many bytes of the stack lay
/// between the call of the walk and the lowest call of the lower half.
fn on_an_ordinary_thread(
    deep: usize,
    round: bool,
    walk: fn(&mut OneWay, &Rung, &QueryItem) -> Result<usize, Stop>,
) -> (Result<usize, String>, usize) {
    let walked = move || {
        let top = 0;
        let item = Element::new_item(vec![7]);
        let mut way = OneWay {
            deep,
            round,
            value: item.serialize(version()).expect("an item has its bytes"),
            lowest: Cell::new(on_the_stack(&top)),
        };
        let root = way.rung(0);
        // A key behind every key of the Merk: a walk for it goes down to
        // the last node.
        let behind = QueryItem::RangeFrom((deep as u32).to_be_bytes().to_vec()..);
        let answer = match walk(&mut way, &root, &behind) {
            Ok(ops) => Ok(ops),
            Err(Stop::Failed(error)) => Err(error.to_string()),
            Err(Stop::Passed(rule)) => panic!("the walk is passed on: {rule}"),
        };
        (answer, on_the_stack(&top) - way.lowest.get())
    };
    let thread = std::thread::Builder::new().stack_size(ORDINARY_STACK);
    let thread = thread.spawn(walked).expect("a thread");
    thread.join().expect("the walk overflowed no stack")
}

/// The walk of a proof and the walk of an aggregate's proof go down a
/// Merk whose last node is the 257th on its way, which is as deep as a
/// Merk can be (`lignin_format::v2::spine::DEEPEST`), on a thread with
/// the stack of an ordinary thread, in both orders of a proof, and leave
/// room on it for their callers. Where the links of a Merk lead in a
/// round, the walk fails the read at that depth, and does not go on
/// until the stack is used up. A way of one record more fails the read
/// as well.
#[test]
fn the_walks_of_proofs_go_as_deep_as_a_merk_is_and_fail_the_read_on_a_round() {
    const TOO_DEEP: &str = "the links of a Merk lead deeper than a Merk is";
    fn proof(
        ascending: bool,
        way: &mut OneWay,
        root: &Rung,
        item: &QueryItem,
    ) -> Result<usize, Stop> {
        let mut cost = OperationCost::default();
        let items = std::slice::from_ref(item);
        let proved = prove(
            way,
            &(),
            root,
            items,
            None,
            ascending,
            None,
            version(),
            &mut cost,
        );
        proved.map(|proof| proof.ops.len())
    }
    fn forward(way: &mut OneWay, root: &Rung, item: &QueryItem) -> Result<usize, Stop> {
        proof(true, way, root, item)
    }
    fn backward(way: &mut OneWay, root: &Rung, item: &QueryItem) -> Result<usize, Stop> {
        proof(false, way, root, item)
    }
    fn count(way: &mut OneWay, root: &Rung, item: &QueryItem) -> Result<usize, Stop> {
        let mut cost = OperationCost::default();
        let tree_type = TreeType::ProvableCountTree;
        let proved = prove_aggregate(
            way,
            &(),
            Some(root),
            item,
            Over::Count,
            tree_type,
            &mut cost,
        );
        proved.map(|ops| ops.len())
    }
    type Walk = fn(&mut OneWay, &Rung, &QueryItem) -> Result<usize, Stop>;
    let walks: [(&str, Walk); 3] = [
        ("a proof, forward", forward),
        ("a proof, backward", backward),
        ("an aggregate's proof", count),
    ];
    for (name, walk) in walks {
        let (sound, full) = on_an_ordinary_thread(DEEPEST, false, walk);
        let ops = sound.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(ops >= DEEPEST, "{name}: {ops} operations");
        println!("{name}: {DEEPEST} records deep on {full} bytes of stack");
        assert!(leaves_room(full), "{name}: {full} bytes");
        // Whether a walk that failed went as deep as that one and no
        // deeper: to within the frames of two records.
        let as_deep = |stack: usize| stack.abs_diff(full) <= 2 * full / DEEPEST;

        let (deeper, stack) = on_an_ordinary_thread(DEEPEST + 1, false, walk);
        let error = deeper.expect_err("a Merk of one record more");
        assert!(error.contains(TOO_DEEP), "{name}: {error}");
        assert!(as_deep(stack), "{name}: {stack} bytes for {full}");

        for deep in [1, 2, 7, DEEPEST] {
            let (round, stack) = on_an_ordinary_thread(deep, true, walk);
            let error = round.expect_err("a round");
            assert!(
                error.contains(TOO_DEEP),
                "{name}, a round of {deep}: {error}"
            );
            assert!(
                as_deep(stack),
                "{name}, a round of {deep}: {stack} bytes for {full}"
            );
        }
    }
}
