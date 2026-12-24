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

use grovedb_storage::{prefix::build_prefix, FlatStore};

use super::{
    apply, basic, be, commit, key, open, random_batch, version, views::Facade, Lignin, Outcome,
    Random, Unsteady, NO_VALUE_DEFINED_COST, ROOT, TREE_TYPES,
};
use crate::{
    store::{
        lignin::{
            reader::{
                Answer, HashOf, Keyed, Lower, Pages, Record, Rule, Span, Stop, FLAT_RECORDS,
                NOT_HOSTED, NO_BASE, SECONDARY, UNLINKED,
            },
            LigninNodeStore, LigninSnapshot, LigninSubtree, LigninView, LigninWriter,
        },
        NodeChange, NodeStore,
    },
    tree::TreeNode,
    TreeFeatureType, TreeType,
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
        let mut shown: Vec<L::Record> = Vec::new();
        let went_through = lower
            .values(&mut keys, span, &mut |record, value| {
                seen.push((record.key().to_vec(), value.map(<[u8]>::to_vec)));
                shown.push(record.clone());
                Ok(seen.len() < most)
            })
            .expect("the values");
        let asked = format!("from {from:?} to {to:?}, ascending {ascending}, at most {most}, {at}");
        assert_eq!(seen, expected, "{asked}");
        assert_eq!(went_through, through, "{asked}");

        // A record that the walk showed names its children.
        for record in shown.iter().take(3) {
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
    let range = keyed.values(&mut keys, WHOLE, &mut |_, _| Ok(true));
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
    let through = keyed.values(&mut keys, WHOLE, &mut |record, _| {
        shown.push(record.key().to_vec());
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
