//! A tree that keeps flat records with a keyed child: the nodes of the
//! child's level and the tree's own records in one data keyspace (grove
//! versions 1 to 3, `engine.md`, "What differs on grove versions 1 to 3
//! under a tree that keeps flat records").
//!
//! The histories that hold every answer to RocksDB's are in
//! [`append_only`](super::append_only). Here: the store at a close while
//! both kinds are there, the child and the appends in one transaction,
//! a child whose key is the key of one of the tree's own records,
//! two children beside the tree's records, the second made in a
//! transaction, with what the cursors of that transaction show, a
//! clear of a tree that keeps flat records and has keyed children, with
//! what is written after it, and an element put at the key of a child
//! tree of such a tree.

use grovedb_costs::OperationCost;
use grovedb_merk::{proofs::Query, store::lignin::hash::MerkHashRules};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{
    append_only::{
        check, sound, taken, verified, Answer, Appended, Bulk, Commitment, Dense, History, Mmr,
    },
    Lignin,
};
use crate::{
    batch::QualifiedGroveDbOp, engine::Engine, operations::delete::DeleteOptions, Element, GroveDb,
    PathQuery, TransactionArg,
};

const ROOT: &[&[u8]] = &[];

fn child_under(tree: &[u8], key: &[u8]) -> QualifiedGroveDbOp {
    let item = Element::new_item(b"a keyed child".to_vec());
    QualifiedGroveDbOp::insert_or_replace_op(vec![tree.to_vec()], key.to_vec(), item)
}

/// The options of a delete that takes a tree with what it holds.
fn with_what_it_holds() -> Option<DeleteOptions> {
    Some(DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        ..Default::default()
    })
}

/// The store is sound at a close that finds the nodes of the keyed
/// child's level and the tree's flat records under one prefix: with the
/// child before the appends and after them, for the four kinds of tree,
/// on grove versions 1 to 3.
#[test]
fn a_store_with_nodes_and_flat_records_under_one_tree_is_sound_at_its_close() {
    fn case<T: Appended>(v: &GroveVersion, child_first: bool) {
        let tree = T::NAME.as_bytes();
        let made = QualifiedGroveDbOp::insert_or_replace_op(vec![], tree.to_vec(), T::empty(None));
        let dir = tempfile::tempdir().expect("a directory");
        {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let batch = |ops| {
                (db.apply_batch(ops, None, None, v).unwrap()).expect("the batch is taken");
            };
            let appends = || {
                for n in 0..2 {
                    (T::append(&db, ROOT, tree, n, None, v).unwrap()).expect("an append");
                }
            };
            match child_first {
                true => {
                    batch(vec![made, child_under(tree, b"child")]);
                    appends();
                }
                false => {
                    batch(vec![made]);
                    appends();
                    batch(vec![child_under(tree, b"child")]);
                }
            }
            db.flush().expect("a flush");
        }
        check(dir.path(), v);
    }
    for v in GROVE_VERSIONS.iter().take(3) {
        for child_first in [true, false] {
            case::<Mmr>(v, child_first);
            case::<Bulk>(v, child_first);
            case::<Dense>(v, child_first);
            case::<Commitment>(v, child_first);
        }
    }
}

/// A tree, a keyed child under it and two appends in one transaction, the
/// child before the appends or between them, with the tree's own reads
/// through the transaction; the commit, and the reads after it; then an
/// append and the delete of the tree in a second transaction; and in a
/// third the tree, the child, an append and the delete of the tree.
fn in_one_transaction<'db, T: Appended, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    child_first: bool,
) -> Vec<Answer> {
    let tree = T::NAME.as_bytes();
    let mut h = History::new(db, v);
    let made = QualifiedGroveDbOp::insert_or_replace_op(vec![], tree.to_vec(), T::empty(None));
    let child = || child_under(tree, b"child");
    let tx = db.start_transaction();
    let through = Some(&tx);
    match child_first {
        true => {
            let batch = db.apply_batch(vec![made, child()], None, through, v);
            h.write_in("batch", batch, through);
            for n in 0..2 {
                h.write_in("append", T::append(db, ROOT, tree, n, through, v), through);
            }
        }
        false => {
            let batch = db.apply_batch(vec![made], None, through, v);
            h.write_in("batch", batch, through);
            h.write_in("append", T::append(db, ROOT, tree, 0, through, v), through);
            let batch = db.apply_batch(vec![child()], None, through, v);
            h.write_in("batch", batch, through);
            h.write_in("append", T::append(db, ROOT, tree, 1, through, v), through);
        }
    }
    T::reads(&mut h, ROOT, tree, 0, through);
    h.write("commit", db.commit_transaction(tx));
    T::reads(&mut h, ROOT, tree, 1, None);
    let tx = db.start_transaction();
    let through = Some(&tx);
    h.write_in("append", T::append(db, ROOT, tree, 2, through, v), through);
    T::reads(&mut h, ROOT, tree, 2, through);
    let deleted = db.delete(ROOT, tree, with_what_it_holds(), through, v);
    h.write_in("delete", deleted, through);
    h.write("commit", db.commit_transaction(tx));
    verified(&mut h);
    // And the whole of it in one transaction: the tree, the child, an
    // append and the delete of the tree.
    let tx = db.start_transaction();
    let through = Some(&tx);
    let made = QualifiedGroveDbOp::insert_or_replace_op(vec![], tree.to_vec(), T::empty(None));
    let batch = db.apply_batch(vec![made, child()], None, through, v);
    h.write_in("batch", batch, through);
    h.write_in("append", T::append(db, ROOT, tree, 0, through, v), through);
    let deleted = db.delete(ROOT, tree, with_what_it_holds(), through, v);
    h.write_in("delete", deleted, through);
    h.write("commit", db.commit_transaction(tx));
    verified(&mut h);
    h.answers
}

/// The nodes of the keyed child's level and the tree's records are
/// written and read inside one transaction as on RocksDB: every answer,
/// cost and root hash of [`in_one_transaction`], for the four kinds of
/// tree on grove versions 1 to 3, and the store is sound at its close.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn a_keyed_child_and_appends_in_one_transaction_answer_as_on_rocksdb() {
    fn case<T: Appended>(number: usize, v: &GroveVersion, child_first: bool) {
        let case = format!(
            "{}, grove version {number}, child first: {child_first}",
            T::NAME
        );
        let on_rocksdb = {
            let dir = tempfile::tempdir().expect("a directory");
            let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
            in_one_transaction::<T, _>(&db.expect("a database on RocksDB"), v, child_first)
        };
        let dir = tempfile::tempdir().expect("a directory");
        let on_lignin = {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let answers = in_one_transaction::<T, _>(&db, v, child_first);
            db.flush().expect("a flush");
            answers
        };
        check(dir.path(), v);
        assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
        for (at, (lignin, rocks)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
            assert_eq!(lignin, rocks, "{case}: step {at}");
        }
        // The history is the one it says: every write of it is taken.
        let batches = if child_first { 2 } else { 3 };
        let writes = [
            ("batch", batches),
            ("append", 4),
            ("delete", 2),
            ("commit", 3),
        ];
        for (call, times) in writes {
            assert_eq!(taken(&on_lignin, call), times, "{case}: {call}");
        }
    }
    for (number, v) in GROVE_VERSIONS.iter().enumerate().take(3) {
        for child_first in [true, false] {
            case::<Mmr>(number + 1, v, child_first);
            case::<Bulk>(number + 1, v, child_first);
            case::<Dense>(number + 1, v, child_first);
            case::<Commitment>(number + 1, v, child_first);
        }
    }
}

/// The key of the first node of a Merkle mountain range in the data
/// keyspace of its tree: the node's position as eight bytes, with the
/// first bit set (`mmr_node_key_sized`).
fn first_node() -> Vec<u8> {
    (1u64 << 63).to_be_bytes().to_vec()
}

/// A key of that length that a Merkle mountain range writes no record
/// under: its first bit is not set.
fn no_node() -> Vec<u8> {
    (1u64 << 62).to_be_bytes().to_vec()
}

/// What a history of [`same_key`] does, in its order.
#[derive(Clone, Copy)]
enum Order {
    ChildThenAppend,
    ChildAndNoAppend,
    AppendThenChild,
}

/// A Merkle mountain range and a keyed child under `key`, with one value
/// appended before the child, after it, or not at all; then the child
/// read by its key, the typed reads of the tree, the delete of the tree,
/// and the grove's own check.
fn same_key<E: Engine>(db: &GroveDb<E>, v: &GroveVersion, order: Order, key: &[u8]) -> Vec<Answer> {
    const TREE: &[u8] = b"mmr";
    let mut h = History::new(db, v);
    let at_tree: &[&[u8]] = &[TREE];
    let made = || {
        QualifiedGroveDbOp::insert_or_replace_op(vec![], TREE.to_vec(), Element::empty_mmr_tree())
    };
    let child = || child_under(TREE, key);
    match order {
        Order::ChildThenAppend | Order::ChildAndNoAppend => {
            h.write(
                "batch",
                db.apply_batch(vec![made(), child()], None, None, v),
            );
        }
        Order::AppendThenChild => {
            h.write("batch", db.apply_batch(vec![made()], None, None, v));
        }
    }
    if !matches!(order, Order::ChildAndNoAppend) {
        h.write(
            "append",
            db.mmr_tree_append(ROOT, TREE, vec![7; 40], None, v),
        );
    }
    if matches!(order, Order::AppendThenChild) {
        h.write("batch", db.apply_batch(vec![child()], None, None, v));
    }
    h.element("get child", db.get(at_tree, key, None, v));
    h.read("count", db.mmr_tree_leaf_count(ROOT, TREE, None, v));
    h.read("value", db.mmr_tree_get_value(ROOT, TREE, 0, None, v));
    h.read("root hash", db.mmr_tree_root_hash(ROOT, TREE, None, v));
    h.write(
        "delete",
        db.delete(ROOT, TREE, with_what_it_holds(), None, v),
    );
    verified(&mut h);
    h.answers
}

/// The answers of [`same_key`] on RocksDB.
#[cfg(feature = "rocksdb_storage")]
fn same_key_on_rocksdb(v: &GroveVersion, order: Order, key: &[u8]) -> Vec<Answer> {
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
    same_key(&db.expect("a database on RocksDB"), v, order, key)
}

/// The answers of [`same_key`] on LigninDB, whose store is checked at
/// its close.
#[cfg(feature = "rocksdb_storage")]
fn same_key_on_lignin(v: &GroveVersion, order: Order, key: &[u8]) -> Vec<Answer> {
    let dir = tempfile::tempdir().expect("a directory");
    let answers = {
        let db = Lignin::open_with_engine(dir.path()).expect("a database");
        let answers = same_key(&db, v, order, key);
        db.flush().expect("a flush");
        answers
    };
    check(dir.path(), v);
    answers
}

/// What a history answered the first time it made `call`.
#[cfg(feature = "rocksdb_storage")]
fn said<'a>(answers: &'a [Answer], call: &str) -> &'a Answer {
    let made = answers.iter().find(|(name, ..)| name == call);
    made.unwrap_or_else(|| panic!("the history makes the call {call}"))
}

/// The steps of [`same_key`] that LigninDB answers otherwise than RocksDB
/// where the append goes under the key of the child: the append, the
/// root hash after it, the three typed reads of the tree, the delete of
/// the tree, and the root hash after that.
#[cfg(feature = "rocksdb_storage")]
const WHERE_AN_APPEND_GOES_UNDER_THE_KEY_OF_A_CHILD: [&str; 7] = [
    "append",
    "root",
    "count",
    "value",
    "root hash",
    "delete",
    "root",
];

/// An open difference, and no property of the engine (D-311). Grove
/// versions 1 to 3 hold the key of a child under a tree of flat records
/// to nothing, so a caller can choose a key that the tree writes a
/// record of its own under: here the key of the first node of a Merkle
/// mountain range, with the child made before the first append.
///
/// RocksDB keeps one record for a key, and the append overwrites the
/// child's node with the tree's record. Its answers are the required
/// ones and are held here on RocksDB: the append is taken, the tree
/// reads the value, and the delete of the tree removes less than where
/// the child is under another key of that length, because one record is
/// under the key.
///
/// LigninDB keeps one record for a key as well, and does not let a flat
/// record take the place of a node: the append is refused, as what the
/// engine does not support, in words that name the state. Nothing of the
/// call is kept: the root hash is the one before it, every later answer
/// and cost is the one RocksDB gives where the append is not made, and
/// the store is sound at its close.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn lignindb_does_not_yet_take_an_append_under_the_key_of_a_keyed_child() {
    use Order::{ChildAndNoAppend, ChildThenAppend};
    for (number, v) in GROVE_VERSIONS.iter().enumerate().take(3) {
        let case = format!("grove version {}", number + 1);
        let required = same_key_on_rocksdb(v, ChildThenAppend, &first_node());
        let not_made = same_key_on_rocksdb(v, ChildAndNoAppend, &first_node());
        let elsewhere = same_key_on_rocksdb(v, ChildThenAppend, &no_node());
        let on_lignin = same_key_on_lignin(v, ChildThenAppend, &first_node());

        // The required answers.
        assert!(said(&required, "append").2.starts_with("Ok("), "{case}");
        assert_eq!(said(&required, "count").2, "Ok(1)", "{case}");
        assert!(
            said(&required, "value").2.starts_with("Ok(Some([7, 7,"),
            "{case}"
        );
        assert_eq!(said(&required, "delete").2, "Ok(())", "{case}");
        let removed = |answers: &[Answer]| {
            let (_, cost, _) = said(answers, "delete");
            cost.storage_cost.removed_bytes.total_removed_bytes()
        };
        assert!(removed(&required) < removed(&elsewhere), "{case}");

        // What LigninDB answers.
        let append = on_lignin.iter().position(|(name, ..)| name == "append");
        let append = append.expect("the history makes the append");
        assert_eq!(on_lignin[..append], required[..append], "{case}");
        let refused = &on_lignin[append].2;
        let named = refused.starts_with("Err(NotSupported(\"lignindb: ")
            && refused.contains("a flat record is written under a key of")
            && refused.contains("that a Merk node is under")
            && refused.contains(
                "a tree that keeps flat records has a child under a key of one of its records",
            );
        assert!(named, "{case}: {refused}");
        assert_eq!(on_lignin[append + 1], on_lignin[append - 1], "{case}");
        let mut after = on_lignin.clone();
        after.drain(append..append + 2);
        assert_eq!(after, not_made, "{case}");
        // And the difference is the one that is written down.
        assert_eq!(on_lignin.len(), required.len(), "{case}");
        let steps = on_lignin.iter().zip(&required);
        let differ: Vec<&str> = steps
            .filter(|(lignin, rocks)| lignin != rocks)
            .map(|(lignin, _)| lignin.0.as_str())
            .collect();
        assert_eq!(
            differ, WHERE_AN_APPEND_GOES_UNDER_THE_KEY_OF_A_CHILD,
            "{case}"
        );
    }
}

/// The other order is taken by both engines: a child that is made under
/// the key of a record of its tree takes the record. The node of the
/// child is written under the key, where RocksDB had the tree's record
/// and has one record still, and where LigninDB's node takes the flat
/// record under its key as it takes an unlinked record.
///
/// So the tree has lost the record of its first node on both engines,
/// and the two typed reads that need it say so each in the engine's way:
/// RocksDB decodes the child's node as a node of the tree and fails,
/// LigninDB finds no record. Every other step is equal in its answer and
/// its cost, the delete of the tree and the grove's own check after it
/// among them.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn a_child_made_under_the_key_of_a_record_of_its_tree_takes_the_record_on_both_engines() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate().take(3) {
        let case = format!("grove version {}", number + 1);
        let on_rocksdb = same_key_on_rocksdb(v, Order::AppendThenChild, &first_node());
        let on_lignin = same_key_on_lignin(v, Order::AppendThenChild, &first_node());
        assert_eq!(on_rocksdb.len(), on_lignin.len(), "{case}");
        for answers in [&on_rocksdb, &on_lignin] {
            for (call, times) in [("batch", 2), ("append", 1), ("delete", 1)] {
                assert_eq!(taken(answers, call), times, "{case}: {call}");
            }
        }
        for (at, (rocks, lignin)) in on_rocksdb.iter().zip(&on_lignin).enumerate() {
            let call = rocks.0.as_str();
            if !["value", "root hash"].contains(&call) {
                assert_eq!(lignin, rocks, "{case}: step {at}");
                continue;
            }
            assert!(rocks.2.starts_with("Err("), "{case}: {}", rocks.2);
            assert!(
                rocks.2.contains("deserialize node at pos 0"),
                "{case}: {}",
                rocks.2
            );
            match call {
                "value" => assert_eq!(lignin.2, "Ok(None)", "{case}"),
                _ => {
                    let said = lignin.2.starts_with("Err(") && lignin.2.contains("Inconsistent");
                    assert!(said, "{case}: {}", lignin.2);
                }
            }
        }
    }
}

/// What the node cursor of the subtree of `tree` shows through `through`,
/// from its first record on or from its last back: every key with the
/// bytes under it, then the cursor's status, and what the walk is charged.
fn walked<'db, E: Engine>(
    h: &mut History<'db, E>,
    tree: &[u8],
    back: bool,
    through: TransactionArg<'db, '_, E>,
) {
    use grovedb_merk::store::{NodeCursor, NodeStore};

    let engine = h.db.engine();
    let own;
    let transaction = match through {
        Some(transaction) => transaction,
        None => {
            own = engine.start_read_transaction();
            &own
        }
    };
    let mut cost = OperationCost::default();
    let path: &[&[u8]] = &[tree];
    let handle = (engine.subtree(path.into(), None, transaction)).unwrap_add_cost(&mut cost);
    let mut cursor = NodeStore::cursor(&handle);
    match back {
        false => cursor.seek_to_first().unwrap_add_cost(&mut cost),
        true => cursor.seek_to_last().unwrap_add_cost(&mut cost),
    }
    let mut shown = Vec::new();
    while shown.len() < 1_000 && cursor.valid().unwrap_add_cost(&mut cost) {
        let key = cursor.key().unwrap_add_cost(&mut cost).map(<[u8]>::to_vec);
        let value = (cursor.value().unwrap_add_cost(&mut cost)).map(<[u8]>::to_vec);
        let ends = value.is_none();
        shown.push(format!("{key:?} {value:?}"));
        if ends {
            break;
        }
        match back {
            false => cursor.next().unwrap_add_cost(&mut cost),
            true => cursor.prev().unwrap_add_cost(&mut cost),
        }
    }
    let shown = format!("{} | {:?}", shown.join(" | "), cursor.status());
    (h.answers).push(("walk".to_owned(), cost, shown));
}

/// How a walk shows the node or the record under `key`.
fn shown_under(key: &[u8]) -> String {
    format!("{:?} Some(", Some(key.to_vec()))
}

/// A tree that keeps flat records, three appends and a keyed child; then
/// in a transaction an append and a second keyed child, which leaves the
/// node of the first with no link to it. The node cursor of the tree's
/// subtree is walked both ways before the transaction, through it,
/// beside it and after its commit.
fn children_beside_records<'db, T: Appended, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
) -> Vec<Answer> {
    let tree = T::NAME.as_bytes();
    let under: &[&[u8]] = &[tree];
    let child = || Element::new_item(b"a keyed child".to_vec());
    let mut h = History::new(db, v);
    h.write(
        "insert",
        db.insert(ROOT, tree, T::empty(None), None, None, v),
    );
    for n in 0..3 {
        h.write("append", T::append(db, ROOT, tree, n, None, v));
    }
    h.write("insert", db.insert(under, b"child", child(), None, None, v));
    walked(&mut h, tree, false, None);
    walked(&mut h, tree, true, None);
    let tx = db.start_transaction();
    let through = Some(&tx);
    h.write_in("append", T::append(db, ROOT, tree, 3, through, v), through);
    let late = db.insert(under, b"late", child(), None, through, v);
    h.write_in("insert", late, through);
    walked(&mut h, tree, false, through);
    walked(&mut h, tree, true, through);
    walked(&mut h, tree, false, None);
    walked(&mut h, tree, true, None);
    h.write("commit", db.commit_transaction(tx));
    walked(&mut h, tree, false, None);
    walked(&mut h, tree, true, None);
    h.answers
}

/// Keyed children beside the records of their tree: the node cursor of
/// the tree's subtree shows the node of each child and each record of
/// the tree with RocksDB's bytes at RocksDB's charges, from its first
/// key on and from its last back. So it is before a transaction that
/// appends and makes a second child, through that transaction, beside
/// it and after its commit. The second child leaves the node of the
/// first with no link to it, and that node is kept: the cursor shows it
/// in the transaction and after the commit. Every answer, cost and root
/// hash of [`children_beside_records`] is RocksDB's, for the four kinds
/// of tree on every grove version, and the store is sound at its close.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn keyed_children_beside_the_records_of_their_tree_are_walked_as_on_rocksdb() {
    fn case<T: Appended>(number: usize, v: &GroveVersion) {
        let case = format!("{}, grove version {number}", T::NAME);
        let on_rocksdb = {
            let dir = tempfile::tempdir().expect("a directory");
            let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
            children_beside_records::<T, _>(&db.expect("a database on RocksDB"), v)
        };
        let dir = tempfile::tempdir().expect("a directory");
        let on_lignin = {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let answers = children_beside_records::<T, _>(&db, v);
            db.flush().expect("a flush");
            answers
        };
        check(dir.path(), v);
        assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
        for (at, (lignin, rocks)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
            assert_eq!(lignin, rocks, "{case}: step {at}");
        }
        // The history is the one it says: every write of it is taken,
        // and each walk comes to its end.
        for (call, times) in [("insert", 3), ("append", 4), ("commit", 1)] {
            assert_eq!(taken(&on_lignin, call), times, "{case}: {call}");
        }
        let walks = on_lignin.iter().filter(|(call, ..)| call == "walk");
        let walks: Vec<&str> = walks.map(|(.., shown)| shown.as_str()).collect();
        assert_eq!(walks.len(), 8, "{case}");
        for (at, walk) in walks.iter().enumerate() {
            assert!(walk.ends_with(" | Ok(())"), "{case}, walk {at}: {walk}");
            // The first child in every walk, also once the second has
            // left its node; the second in its transaction and after
            // the commit.
            assert!(walk.contains(&shown_under(b"child")), "{case}, walk {at}");
            let late = walk.contains(&shown_under(b"late"));
            assert_eq!(late, matches!(at, 2 | 3 | 6 | 7), "{case}, walk {at}");
        }
    }
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        case::<Mmr>(number + 1, v);
        case::<Bulk>(number + 1, v);
        case::<Dense>(number + 1, v);
        case::<Commitment>(number + 1, v);
    }
}

/// What a transaction reads of the tree: the node cursor both ways, the
/// tree's own reads and the root hash.
#[cfg(feature = "unsafe-dump-load")]
fn looked<'db, T: Appended, E: Engine>(
    h: &mut History<'db, E>,
    tree: &[u8],
    through: TransactionArg<'db, '_, E>,
) {
    walked(h, tree, false, through);
    walked(h, tree, true, through);
    T::reads(h, ROOT, tree, 1, through);
    let root = h.db.root_hash(through, h.v);
    h.read("root", root);
}

/// In the transaction that made a keyed child, the cursor of flat
/// records stands on the key of the child's node and gives no value
/// there (`transactions.md` ST1). A dump of the tree through that
/// transaction walks that cursor, and is refused in the dump's own
/// words. Nothing is damaged: every read through the transaction
/// answers and is charged as before the dump, the transaction commits,
/// and the store is sound at its close. For the four kinds of tree on
/// every grove version.
#[cfg(feature = "unsafe-dump-load")]
#[test]
fn a_dump_through_the_transaction_that_made_a_keyed_child_is_refused_and_damages_nothing() {
    fn case<T: Appended>(number: usize, v: &GroveVersion) {
        let case = format!("{}, grove version {number}", T::NAME);
        let tree = T::NAME.as_bytes();
        let under: &[&[u8]] = &[tree];
        let dir = tempfile::tempdir().expect("a directory");
        {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let mut h = History::new(&db, v);
            h.write(
                "insert",
                db.insert(ROOT, tree, T::empty(None), None, None, v),
            );
            for n in 0..3 {
                h.write("append", T::append(&db, ROOT, tree, n, None, v));
            }
            let tx = db.start_transaction();
            let through = Some(&tx);
            let child = Element::new_item(b"a keyed child".to_vec());
            let made = db.insert(under, b"child", child, None, through, v);
            h.write_in("insert", made, through);
            let before = h.answers.len();
            looked::<T, _>(&mut h, tree, through);
            let asked = h.answers.len();
            let mut out = Vec::new();
            let refused = db
                .dump_subtree(ROOT, tree, &mut out, through, v)
                .expect_err("the dump walks the cursor of flat records");
            let refused = refused.to_string();
            assert!(
                refused.contains("a cursor at a record returned no key or value"),
                "{case}: {refused}"
            );
            looked::<T, _>(&mut h, tree, through);
            assert_eq!(
                &h.answers[asked..],
                &h.answers[before..asked],
                "{case}: every read is what it was"
            );
            h.write("commit", db.commit_transaction(tx));
            walked(&mut h, tree, false, None);
            for (call, times) in [("insert", 2), ("append", 3), ("commit", 1)] {
                assert_eq!(taken(&h.answers, call), times, "{case}: {call}");
            }
            let (.., committed) = h.answers.last().expect("a walk");
            assert!(committed.contains(&shown_under(b"child")), "{case}");
            assert!(committed.ends_with(" | Ok(())"), "{case}: {committed}");
            db.flush().expect("a flush");
        }
        check(dir.path(), v);
    }
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        case::<Mmr>(number + 1, v);
        case::<Bulk>(number + 1, v);
        case::<Dense>(number + 1, v);
        case::<Commitment>(number + 1, v);
    }
}

/// What a tree has under it where it is cleared, and what is committed
/// around the clear.
#[derive(Clone, Copy, Debug)]
struct Cleared {
    /// How many records of its own the tree holds.
    records: usize,
    /// Its keyed children: one item, two items, or a tree, with an
    /// insert below it that GroveDB refuses.
    children: Children,
    /// Whether the set-up is committed before the clear.
    committed_before: bool,
    /// Whether the clear is committed before the next write.
    committed_after: bool,
}

#[derive(Clone, Copy, Debug)]
enum Children {
    One,
    Two,
    ATree,
}

const CLEARED: [Cleared; 5] = [
    // The shortest: one child, the clear, and a write beside the tree
    // in the same transaction.
    Cleared {
        records: 0,
        children: Children::One,
        committed_before: false,
        committed_after: false,
    },
    Cleared {
        records: 1,
        children: Children::Two,
        committed_before: true,
        committed_after: false,
    },
    Cleared {
        records: 0,
        children: Children::ATree,
        committed_before: false,
        committed_after: true,
    },
    Cleared {
        records: 1,
        children: Children::One,
        committed_before: true,
        committed_after: true,
    },
    Cleared {
        records: 2,
        children: Children::ATree,
        committed_before: true,
        committed_after: false,
    },
];

/// A tree that keeps flat records in a tree `host` beside an item, with
/// records of its own and keyed children under it, each child made by
/// the dedicated insert; the clear of the tree; and then, in the
/// transaction of the clear or after its commit as `shape` says: the
/// tree's own reads, an item put beside the tree by an insert and one
/// by a batch, an append to the tree, a child under it again, and a
/// second clear; the commit; and in a transaction after it another item
/// beside the tree and the reads of what was put, with the grove's own
/// check. The items beside the tree are proved after each commit.
fn cleared<'db, T: Appended, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    shape: Cleared,
) -> Vec<Answer> {
    let tree = T::NAME.as_bytes();
    let host: &[&[u8]] = &[b"host"];
    let at_tree: &[&[u8]] = &[b"host", tree];
    let item = |n: u8| Element::new_item(vec![n; 6]);
    let mut h = History::new(db, v);
    let root = |h: &mut History<'db, E>, through: TransactionArg<'db, '_, E>| {
        let root = db.root_hash(through, v);
        h.read("root", root);
    };
    // The proof of the items under `keys` beside the tree, as they are
    // committed.
    let proved = |h: &mut History<'db, E>, keys: &[&[u8]]| {
        let mut beside = Query::new();
        for key in keys {
            beside.insert_key(key.to_vec());
        }
        let query = PathQuery::new_unsized(vec![b"host".to_vec()], beside);
        h.read("proof", db.prove_query(&query, None, v));
    };

    let tx = db.start_transaction();
    {
        let through = Some(&tx);
        let made = db.insert(ROOT, b"host", Element::empty_tree(), None, through, v);
        h.write_in("tree", made, through);
        let made = db.insert(host, tree, T::empty(None), None, through, v);
        h.write_in("made", made, through);
        let put = db.insert(host, b"first", item(0), None, through, v);
        h.write_in("first", put, through);
        for n in 0..shape.records {
            h.write_in("append", T::append(db, host, tree, n, through, v), through);
        }
        let child = |h: &mut History<'db, E>, key: &[u8], element: Element| {
            let put = db.insert(at_tree, key, element, None, through, v);
            h.write_in("child", put, through);
        };
        match shape.children {
            Children::One => child(&mut h, b"key-0", item(1)),
            Children::Two => {
                child(&mut h, b"key-0", item(1));
                child(&mut h, b"key-1", item(2));
            }
            Children::ATree => {
                child(&mut h, b"key-0", Element::empty_tree());
                let below: &[&[u8]] = &[b"host", tree, b"key-0"];
                let put = db.insert(below, b"below", item(3), None, through, v);
                h.write_in("below", put, through);
            }
        }
    }
    let tx = match shape.committed_before {
        true => {
            h.write("commit", db.commit_transaction(tx));
            proved(&mut h, &[b"first"]);
            db.start_transaction()
        }
        false => tx,
    };
    {
        let through = Some(&tx);
        h.plain("clear", db.clear_subtree(at_tree, None, through, v));
        root(&mut h, through);
        T::reads(&mut h, host, tree, 0, through);
    }
    let tx = match shape.committed_after {
        true => {
            h.write("commit", db.commit_transaction(tx));
            proved(&mut h, &[b"first"]);
            db.start_transaction()
        }
        false => tx,
    };
    {
        let through = Some(&tx);
        let put = db.insert(host, b"beside", item(4), None, through, v);
        h.write_in("beside", put, through);
        let by_a_batch = QualifiedGroveDbOp::insert_or_replace_op(
            vec![b"host".to_vec()],
            b"second".to_vec(),
            item(5),
        );
        let batch = db.apply_batch(vec![by_a_batch], None, through, v);
        h.write_in("batch", batch, through);
        let appended = T::append(db, host, tree, shape.records, through, v);
        h.write_in("append", appended, through);
        let put = db.insert(at_tree, b"key-0", item(6), None, through, v);
        h.write_in("child", put, through);
        h.plain("clear", db.clear_subtree(at_tree, None, through, v));
        root(&mut h, through);
        let put = db.insert(host, b"third", item(7), None, through, v);
        h.write_in("beside", put, through);
    }
    h.write("commit", db.commit_transaction(tx));
    proved(&mut h, &[b"first", b"beside", b"second", b"third"]);

    let tx = db.start_transaction();
    {
        let through = Some(&tx);
        let put = db.insert(host, b"fourth", item(8), None, through, v);
        h.write_in("beside", put, through);
        for key in [b"beside".as_slice(), b"second", b"third", b"fourth", tree] {
            h.element("get", db.get(host, key, through, v));
        }
        T::reads(&mut h, host, tree, 0, through);
    }
    h.write("commit", db.commit_transaction(tx));
    proved(
        &mut h,
        &[b"first", b"beside", b"second", b"third", b"fourth"],
    );
    verified(&mut h);
    h.answers
}

/// A clear of a tree that keeps flat records and has keyed children
/// removes the nodes of the children's level and leaves the element of
/// the tree as it is, on the grove versions on which such a clear
/// writes nothing above the tree. The node of that element then names
/// no root, in the transaction of the clear and after its commit: every
/// answer, cost, root hash and proof of [`cleared`] is RocksDB's, for the four
/// kinds of tree on every grove version, the writes beside the tree
/// after the clear are taken, in the transaction and after it, and the
/// store is sound at its close.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn a_clear_of_a_tree_that_keeps_flat_records_and_has_keyed_children_is_written_on_after() {
    fn case<T: Appended>(number: usize, v: &GroveVersion, shape: Cleared) {
        let case = format!("{}, grove version {number}, {shape:?}", T::NAME);
        let on_rocksdb = {
            let dir = tempfile::tempdir().expect("a directory");
            let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
            cleared::<T, _>(&db.expect("a database on RocksDB"), v, shape)
        };
        let dir = tempfile::tempdir().expect("a directory");
        let on_lignin = {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let answers = cleared::<T, _>(&db, v, shape);
            db.flush().expect("a flush");
            answers
        };
        check(dir.path(), v);
        assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
        for (at, (lignin, rocks)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
            assert_eq!(lignin, rocks, "{case}: step {at}");
        }
        // The history is the one it says: both clears are taken, and so
        // is every element put beside the tree after the first.
        let commits = 2 + usize::from(shape.committed_before) + usize::from(shape.committed_after);
        let writes = [
            ("tree", 1),
            ("made", 1),
            ("first", 1),
            ("proof", commits),
            ("clear", 2),
            ("beside", 3),
            ("batch", 1),
            ("commit", commits),
        ];
        for (call, times) in writes {
            assert_eq!(taken(&on_lignin, call), times, "{case}: {call}");
        }
    }
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        for shape in CLEARED {
            case::<Mmr>(number + 1, v, shape);
            case::<Bulk>(number + 1, v, shape);
            case::<Dense>(number + 1, v, shape);
            case::<Commitment>(number + 1, v, shape);
        }
    }
}

/// What a history of [`put_at`] puts at the key of the child tree.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Put {
    /// An item, by the dedicated insert.
    Item,
    /// An item, by a batch.
    ItemByABatch,
    /// A tree.
    Tree,
    /// A tree, with an item below it, by one batch.
    TreeWithAnItem,
    /// Nothing.
    Nothing,
}

#[derive(Clone, Copy, Debug)]
struct PutAt {
    put: Put,
    /// How many records of its own the tree holds.
    records: usize,
    /// Whether the child tree holds an item.
    filled: bool,
    /// Whether the child tree is committed before the put.
    committed_before: bool,
    /// Whether the history ends at the commit of the put, where the
    /// tree stands with what was put under it.
    ends_at_the_put: bool,
}

const PUT_AT: [PutAt; 10] = [
    PutAt {
        put: Put::Item,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Item,
        records: 0,
        filled: true,
        committed_before: false,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Item,
        records: 1,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Item,
        records: 0,
        filled: false,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Tree,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::ItemByABatch,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Nothing,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::TreeWithAnItem,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: false,
    },
    PutAt {
        put: Put::Item,
        records: 1,
        filled: true,
        committed_before: true,
        ends_at_the_put: true,
    },
    PutAt {
        put: Put::Tree,
        records: 0,
        filled: true,
        committed_before: true,
        ends_at_the_put: true,
    },
];

/// A tree that keeps flat records in a tree `host` beside an item, with
/// records of its own; a child tree under it, with an item below the
/// child tree where `shape` says so, both put by one batch; then, in the
/// transaction of the batch or after its commit, what `shape` puts at
/// the key of the child tree, the tree's own reads, a read of the item
/// below the child tree and of one that the put brings below a tree,
/// and an item beside the tree; the commit, where the history ends if
/// `shape` says so; and in a transaction after it an append to the tree
/// and another item beside it; the commit; and in a last transaction
/// the delete of the tree with what it holds and an item beside it,
/// with the grove's own check after the commit. That delete clears what
/// is under the tree, level by level, on the first three grove
/// versions, and merges the batches of its levels on the later ones.
/// The items beside the tree are proved after each commit, and
/// `committed` is called after each.
fn put_at<'db, T: Appended, E: Engine>(
    db: &'db GroveDb<E>,
    v: &'db GroveVersion,
    shape: PutAt,
    committed: &dyn Fn(),
) -> Vec<Answer> {
    let tree = T::NAME.as_bytes();
    let host: &[&[u8]] = &[b"host"];
    let at_tree: &[&[u8]] = &[b"host", tree];
    let below: &[&[u8]] = &[b"host", tree, b"key-0"];
    let under = |path: &[&[u8]]| -> Vec<Vec<u8>> { path.iter().map(|key| key.to_vec()).collect() };
    let item = |n: u8| Element::new_item(vec![n; 6]);
    let records = shape.records as u64;
    let mut h = History::new(db, v);
    let proved = |h: &mut History<'db, E>, keys: &[&[u8]]| {
        let mut beside = Query::new();
        for key in keys {
            beside.insert_key(key.to_vec());
        }
        let query = PathQuery::new_unsized(vec![b"host".to_vec()], beside);
        h.read("proof", db.prove_query(&query, None, v));
    };

    let tx = db.start_transaction();
    {
        let through = Some(&tx);
        let made = db.insert(ROOT, b"host", Element::empty_tree(), None, through, v);
        h.write_in("tree", made, through);
        let made = db.insert(host, tree, T::empty(None), None, through, v);
        h.write_in("made", made, through);
        let put = db.insert(host, b"first", item(0), None, through, v);
        h.write_in("first", put, through);
        for n in 0..shape.records {
            h.write_in("append", T::append(db, host, tree, n, through, v), through);
        }
        let key = b"key-0".to_vec();
        let child = Element::empty_tree();
        let mut children = vec![QualifiedGroveDbOp::insert_or_replace_op(
            under(at_tree),
            key,
            child,
        )];
        if shape.filled {
            let key = b"below".to_vec();
            children.push(QualifiedGroveDbOp::insert_or_replace_op(
                under(below),
                key,
                item(1),
            ));
        }
        let batch = db.apply_batch(children, None, through, v);
        h.write_in("children", batch, through);
    }
    let tx = match shape.committed_before {
        true => {
            h.write("commit", db.commit_transaction(tx));
            committed();
            proved(&mut h, &[b"first"]);
            db.start_transaction()
        }
        false => tx,
    };
    {
        let through = Some(&tx);
        match shape.put {
            Put::Item => {
                let put = db.insert(at_tree, b"key-0", item(2), None, through, v);
                h.write_in("put", put, through);
            }
            Put::ItemByABatch => {
                let key = b"key-0".to_vec();
                let put = QualifiedGroveDbOp::insert_or_replace_op(under(at_tree), key, item(2));
                h.write_in("put", db.apply_batch(vec![put], None, through, v), through);
            }
            Put::Tree => {
                let put = db.insert(at_tree, b"key-0", Element::empty_tree(), None, through, v);
                h.write_in("put", put, through);
            }
            Put::TreeWithAnItem => {
                let key = b"key-0".to_vec();
                let child = Element::empty_tree();
                let put = vec![
                    QualifiedGroveDbOp::insert_or_replace_op(under(at_tree), key, child),
                    QualifiedGroveDbOp::insert_or_replace_op(
                        under(below),
                        b"inside".to_vec(),
                        item(6),
                    ),
                ];
                h.write_in("put", db.apply_batch(put, None, through, v), through);
            }
            Put::Nothing => {}
        }
        T::reads(&mut h, host, tree, records, through);
        h.element("below", db.get(below, b"below", through, v));
        h.element("inside", db.get(below, b"inside", through, v));
        let put = db.insert(host, b"beside", item(3), None, through, v);
        h.write_in("beside", put, through);
    }
    h.write("commit", db.commit_transaction(tx));
    committed();
    proved(&mut h, &[b"first", b"beside"]);
    if shape.ends_at_the_put {
        return h.answers;
    }

    let tx = db.start_transaction();
    {
        let through = Some(&tx);
        let appended = T::append(db, host, tree, shape.records, through, v);
        h.write_in("append", appended, through);
        let put = db.insert(host, b"second", item(4), None, through, v);
        h.write_in("beside", put, through);
        T::reads(&mut h, host, tree, records, through);
    }
    h.write("commit", db.commit_transaction(tx));
    committed();
    proved(&mut h, &[b"first", b"beside", b"second"]);

    let tx = db.start_transaction();
    {
        let through = Some(&tx);
        let gone = db.delete(host, tree, with_what_it_holds(), through, v);
        h.write_in("gone", gone, through);
        let put = db.insert(host, b"third", item(5), None, through, v);
        h.write_in("beside", put, through);
    }
    h.write("commit", db.commit_transaction(tx));
    committed();
    proved(&mut h, &[b"first", b"beside", b"second", b"third"]);
    verified(&mut h);
    h.answers
}

/// An element put at the key of a child tree, under a tree that keeps
/// flat records, takes the place of the child tree's element, and what
/// the child tree hosted leaves with it: an item, by the dedicated
/// insert or by a batch, and a tree, alone or with an item below it by
/// the same batch; with the child tree committed before the put or in
/// its transaction, with records of the tree's own or none, and with an
/// item below the child tree or none. Every answer, cost, root hash and
/// proof of [`put_at`] is RocksDB's, for the four kinds of tree on
/// every grove version, and the store is sound after each commit and at
/// a close and an open after the history: one that ends where the tree
/// is deleted with what it holds, and one that ends at the commit of
/// the put, where the tree stands.
#[cfg(feature = "rocksdb_storage")]
#[test]
fn an_element_put_at_the_key_of_a_child_tree_under_flat_records_leaves_the_store_sound() {
    fn case<T: Appended>(number: usize, v: &GroveVersion, shape: PutAt) {
        let case = format!("{}, grove version {number}, {shape:?}", T::NAME);
        let on_rocksdb = {
            let dir = tempfile::tempdir().expect("a directory");
            let db = GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
            put_at::<T, _>(&db.expect("a database on RocksDB"), v, shape, &|| {})
        };
        let dir = tempfile::tempdir().expect("a directory");
        let on_lignin = {
            let db = Lignin::open_with_engine(dir.path()).expect("a database");
            let checked = || {
                let mut rules = MerkHashRules::for_check(v);
                let report = db.engine().database().verify(Some(&mut rules));
                assert!(report.is_sound(), "{case}: {:#?}", report.findings);
            };
            let answers = put_at::<T, _>(&db, v, shape, &checked);
            db.flush().expect("a flush");
            answers
        };
        check(dir.path(), v);
        assert_eq!(on_lignin.len(), on_rocksdb.len(), "{case}");
        for (at, (lignin, rocks)) in on_lignin.iter().zip(&on_rocksdb).enumerate() {
            assert_eq!(lignin, rocks, "{case}: step {at}");
        }
        // The history is the one it says. A batch below such a tree is
        // taken on the first three grove versions alone, and with it
        // the child tree is made; the dedicated insert is taken on all.
        let below = usize::from(number <= 3);
        let put = match shape.put {
            Put::Item | Put::Tree => 1,
            Put::ItemByABatch | Put::TreeWithAnItem => below,
            Put::Nothing => 0,
        };
        let whole = usize::from(!shape.ends_at_the_put);
        let commits = 1 + 2 * whole + usize::from(shape.committed_before);
        let writes = [
            ("tree", 1),
            ("made", 1),
            ("first", 1),
            ("children", below),
            ("put", put),
            ("beside", 1 + 2 * whole),
            ("gone", whole),
            ("verified", whole),
            ("proof", commits),
            ("commit", commits),
        ];
        for (call, times) in writes {
            assert_eq!(taken(&on_lignin, call), times, "{case}: {call}");
        }
        // The item that comes with a tree by one batch is read below
        // it, and the item that was below the child tree is not.
        let inside = usize::from(shape.put == Put::TreeWithAnItem) * below;
        assert_eq!(taken(&on_lignin, "inside"), inside, "{case}: inside");
        if inside == 1 {
            assert_eq!(taken(&on_lignin, "below"), 0, "{case}: below");
        }
        assert!(sound(&on_lignin), "{case}");
    }
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        for shape in PUT_AT {
            case::<Mmr>(number + 1, v, shape);
            case::<Bulk>(number + 1, v, shape);
            case::<Dense>(number + 1, v, shape);
            case::<Commitment>(number + 1, v, shape);
        }
    }
}
