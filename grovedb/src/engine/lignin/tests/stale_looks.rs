//! Values that a batch states from a look which a commit beside its
//! transaction made stale, on the writer that keeps nothing
//! (`LigninEngine::open_keeping_nothing`).
//!
//! That writer dates a value which a batch states over a node that
//! hosts a Merk, or that holds the element of a tree whose data is a
//! Merk, at the read of the batch's handles (`transactions.md` CF9):
//! where a commit wrote the node since, the commit of the batch's
//! transaction is refused as a conflict and nothing of it is
//! published. Its caller applies the batch again, and from there on
//! the history is the one in which no commit came between the look and
//! the application. So the record of a node names a Merk only at a
//! place that its element has, with the root that the element names:
//! [`hosts_name_what_their_elements_have`] holds a whole grove to that.
//!
//! Four tests of [`super::over`] have another writer's commit beside a
//! group as well, and are no tests of this writer: here the group of
//! each is refused as a conflict by this rule. They are
//! `a_tree_that_is_entered_after_the_look_outlives_the_item_written_over_it`,
//! `a_tree_that_a_commit_writes_into_after_the_look_keeps_its_merks_under_an_empty_indexed_tree`,
//! `a_partial_batch_under_an_element_that_the_race_left_naming_none_of_its_merks`
//! and `a_tree_that_is_entered_between_the_looks_is_dropped_and_entered_once`.

use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    sync::{atomic::Ordering::Relaxed, Arc},
};

use grovedb_costs::CostResult;
use grovedb_merk::element::tree_type::ElementTreeTypeExtensions;
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignindb::Options;

use super::{apart, batches::insert, version, Lignin, ROOT};
use crate::{
    batch::BatchApplyOptions,
    engine::{
        lignin::{LigninEngine, AFTER_A_LOOK, AFTER_ENTRY_READS, REFUSED},
        Engine,
    },
    query_result_type::QueryResultType,
    Element, Error, GroveDb, PathQuery, Query, TransactionArg,
};

const T: &[&[u8]] = &[b"t"];

fn item(byte: u8) -> Element {
    Element::new_item(vec![byte; 6])
}

/// At how many bytes of groups the writer of these tests hands its
/// commits over.
const HAND_OVER_AT: usize = 4096;

/// A grove on the writer that keeps nothing, over what `dir` holds.
fn writer(dir: &Path) -> Arc<Lignin> {
    let engine = LigninEngine::open_keeping_nothing(dir, &Options::default());
    let engine = engine.expect("a database on the writer");
    engine.unkept_hand_over_at(HAND_OVER_AT);
    Arc::new(GroveDb::from_engine(engine))
}

/// Closes a grove on the writer. Its files hold nothing of what was
/// written through it, so the close checks none of it.
fn close(db: Arc<Lignin>) {
    db.engine().database().unchecked_at_close();
    drop(Arc::into_inner(db).expect("the only handle on the grove"));
}

/// What another writer does beside a group, with whether it did.
fn beside(
    db: &Arc<Lignin>,
    writes: impl FnOnce(&Lignin) + 'static,
) -> (Box<dyn FnOnce()>, Rc<Cell<bool>>) {
    let (db, done) = (db.clone(), Rc::new(Cell::new(false)));
    let said = done.clone();
    let other = Box::new(move || {
        writes(&db);
        said.set(true);
    });
    (other, done)
}

/// How many values that a batch stated over a node which hosts a Merk
/// the writer of `db` took to be met by a commit since the read of the
/// batch.
fn met(db: &Lignin) -> u64 {
    let counts = db.engine().unkept_counts();
    let counts = counts.expect("the writer that keeps nothing");
    counts.stated_over_hosts.load(Relaxed)
}

/// Appends what `call` answered, with its cost, to `said`.
fn answered<A: std::fmt::Debug>(said: &mut Vec<String>, what: &str, call: CostResult<A, Error>) {
    let (value, cost) = (call.value, call.cost);
    let value = value.map_err(|error| error.to_string());
    said.push(format!("{what} = {value:?} cost {cost:?}"));
}

/// Holds the record of every host of a grove on the writer that keeps
/// nothing to the element of its node: the record names a Merk only at
/// a place that the element has, with the root that the element names.
///
/// It walks the grove from its root through every tree whose elements
/// are the nodes of a Merk, by a query of each, and asks the writer of
/// the Merk under each element (`LigninEngine::unkept_said_of_root`):
///
/// - what is no tree has a record that names no Merk;
/// - a tree that names no root has a record that names no Merk with a
///   root;
/// - a tree that names a root has a record whose Merk, where a write of
///   the session stated its root, has that root.
///
/// A tree that keeps flat records names no root of the Merk of its
/// keyed children, and no query reads the elements below it by their
/// keys on the grove versions that put them there: the walk does not go
/// below it. `below_flat` are elements below such trees that are held
/// as well, each by its path with the element that its caller put
/// there. For an indexed tree the primary alone is held. Any test of
/// this crate can call it at the close of a history on that writer.
pub(crate) fn hosts_name_what_their_elements_have(
    db: &Lignin,
    v: &GroveVersion,
    below_flat: &[(&[&[u8]], &Element)],
) {
    let mut wrong = Vec::new();
    let mut paths: Vec<Vec<Vec<u8>>> = vec![Vec::new()];
    while let Some(at) = paths.pop() {
        let mut query = Query::new();
        query.insert_all();
        let query = PathQuery::new_unsized(at.clone(), query);
        let pairs = QueryResultType::QueryKeyElementPairResultType;
        let read = db.query_raw(&query, true, true, true, pairs, None, v);
        let (elements, _) = match read.unwrap() {
            Ok(read) => read,
            Err(error) => panic!("the elements at {at:?}: {error}"),
        };
        for (key, element) in elements.to_key_elements() {
            let mut below = at.clone();
            below.push(key);
            if held_to_its_element(db, &below, &element, &mut wrong) {
                paths.push(below);
            }
        }
    }
    for (at, element) in below_flat {
        let at: Vec<Vec<u8>> = at.iter().map(|segment| segment.to_vec()).collect();
        held_to_its_element(db, &at, element, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Holds what the writer says of the Merk under the node at `at` to
/// `element`, the element of that node, and says whether the walk goes
/// on below it.
fn held_to_its_element(
    db: &Lignin,
    at: &[Vec<u8>],
    element: &Element,
    wrong: &mut Vec<String>,
) -> bool {
    let segments: Vec<&[u8]> = at.iter().map(Vec::as_slice).collect();
    let said = db.engine().unkept_said_of_root(&segments, None);
    // Under a prefix that the writer was never asked of, nothing stands
    // for it.
    let said = match said.expect("the writer that keeps nothing") {
        Ok(said) => said,
        Err(unasked) if unasked.contains("was not asked") => None,
        Err(other) => panic!("{at:?}: {other}"),
    };
    let named = said.as_ref().filter(|said| said.named);
    match element.root_key_and_tree_type() {
        None => {
            if named.is_some() {
                wrong.push(format!(
                    "{at:?}: the element is no tree, and its record names a Merk: {said:?}"
                ));
            }
            false
        }
        Some((_, tree_type)) if tree_type.uses_non_merk_data_storage() => false,
        Some((root, _)) => {
            let stated = named.and_then(|said| said.stated.as_ref());
            if stated.is_some_and(|stated| stated != root) {
                wrong.push(format!(
                    "{at:?}: the element names the root {root:?}, and the Merk that its record \
                     names has another: {said:?}"
                ));
            }
            root.is_some()
        }
    }
}

const H: &[&[u8]] = &[b"h"];
const F: &[&[u8]] = &[b"h", b"f"];
const IN_T: &[&[u8]] = &[b"h", b"f", b"t"];

/// A tree that keeps flat records, `f` under `h`, with a record of its
/// own and a keyed child.
fn records_and_a_keyed_child<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) {
    (db.insert(ROOT, b"h", Element::empty_tree(), None, None, v))
        .unwrap()
        .expect("a tree");
    (db.insert(H, b"f", Element::empty_mmr_tree(), None, None, v))
        .unwrap()
        .expect("a tree that keeps flat records");
    (db.mmr_tree_append(H, b"f", vec![7; 20], None, v))
        .unwrap()
        .expect("an append");
    (db.apply_batch(vec![insert(F, b"i", item(1))], None, None, v))
        .unwrap()
        .expect("a keyed child");
}

/// The child tree `t` under `f` with an item below it, by one batch.
fn child_tree<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) {
    let ops = vec![
        insert(F, b"t", Element::empty_tree()),
        insert(IN_T, b"y", item(5)),
    ];
    (db.apply_batch(ops, None, None, v))
        .unwrap()
        .expect("a child tree and an item below it");
}

/// The put at the key `t` of `f`: an item, or with `tree` an empty
/// tree, by the dedicated insert or by a batch.
fn put_at_t<'db, E: Engine>(
    db: &'db GroveDb<E>,
    (tree, by_batch): (bool, bool),
    through: TransactionArg<'db, '_, E>,
    v: &GroveVersion,
) -> CostResult<(), Error> {
    let element = match tree {
        true => Element::empty_tree(),
        false => item(9),
    };
    match by_batch {
        true => db.apply_batch(vec![insert(F, b"t", element)], None, through, v),
        false => db.insert(F, b"t", element, None, through, v),
    }
}

/// The put at `t` once, alone or in a transaction of its caller that
/// is committed, and what the grove answers from there on: the reads
/// of `t` and of what was below it, the root hash, a keyed child put
/// beside, and the reads and the root hash again. Each answer with its
/// cost.
fn the_put_and_after<E: Engine>(
    db: &GroveDb<E>,
    how: (bool, bool),
    in_a_transaction: bool,
    v: &GroveVersion,
) -> Vec<String> {
    let mut said = Vec::new();
    match in_a_transaction {
        false => answered(&mut said, "the put", put_at_t(db, how, None, v)),
        true => {
            let transaction = db.start_transaction();
            let put = put_at_t(db, how, Some(&transaction), v);
            answered(&mut said, "the put", put);
            answered(&mut said, "its commit", db.commit_transaction(transaction));
        }
    }
    for at in ["after the put", "after a keyed child beside"] {
        answered(
            &mut said,
            &format!("{at}: has t"),
            db.has_raw(F, b"t", None, v),
        );
        answered(&mut said, &format!("{at}: get t"), db.get(F, b"t", None, v));
        answered(
            &mut said,
            &format!("{at}: has t/y"),
            db.has_raw(IN_T, b"y", None, v),
        );
        answered(
            &mut said,
            &format!("{at}: get t/y"),
            db.get(IN_T, b"y", None, v),
        );
        answered(
            &mut said,
            &format!("{at}: has i"),
            db.has_raw(F, b"i", None, v),
        );
        answered(
            &mut said,
            &format!("{at}: the root hash"),
            db.root_hash(None, v),
        );
        if at == "after the put" {
            let child = vec![insert(F, b"j", item(4))];
            answered(
                &mut said,
                "a keyed child beside",
                db.apply_batch(child, None, None, v),
            );
        }
    }
    said
}

/// A put at a key of a tree that keeps flat records, whose look found
/// no tree under the key, with a commit of another writer after that
/// look that puts a child tree there with an item below it: the put
/// states a value over a node which hosts a Merk by then, from a look
/// that did not see it. Its commit is refused as a conflict: the put
/// itself where it is made alone, the commit of the transaction where a
/// caller's transaction carries it. Applied again, it is the put of the
/// history in which the child tree was there before the look: every
/// answer, cost and root hash from there on is that history's, and
/// every record names what its element has. On grove versions 1 to 3,
/// for an item and a tree, by the dedicated insert and by a batch.
#[test]
fn a_put_over_a_child_tree_that_a_commit_made_since_the_look_is_a_conflict_and_is_put_again() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate().take(3) {
        for tree in [false, true] {
            for by_batch in [false, true] {
                for in_a_transaction in [false, true] {
                    let named = format!(
                        "grove version {}, a tree {tree}, by a batch {by_batch}, in a \
                         transaction {in_a_transaction}",
                        number + 1
                    );
                    let how = (tree, by_batch);
                    // The element that the put leaves under the key.
                    let put = match tree {
                        true => Element::empty_tree(),
                        false => item(9),
                    };
                    let dir = tempfile::tempdir().expect("a directory");
                    let db = writer(dir.path());
                    records_and_a_keyed_child(&*db, v);
                    let (other, done) = beside(&db, move |db| child_tree(db, v));
                    REFUSED.take();
                    AFTER_A_LOOK.set([apart(other)].into());
                    let refused = match in_a_transaction {
                        false => put_at_t(&*db, how, None, v).unwrap(),
                        true => {
                            let transaction = db.start_transaction();
                            (put_at_t(&*db, how, Some(&transaction), v).unwrap())
                                .expect("the put is taken into its transaction");
                            db.commit_transaction(transaction).unwrap()
                        }
                    };
                    assert!(AFTER_A_LOOK.take().is_empty(), "{named}: the group looked");
                    assert!(done.get(), "{named}");
                    let refused = refused.expect_err("a value stated from a stale look");
                    assert!(refused.is_commit_conflict(), "{named}: {refused}");
                    assert_eq!(met(&db), 1, "{named}");
                    // Nothing of the refused transaction is there: the
                    // child tree stands as the other writer left it.
                    let below = db.get(IN_T, b"y", None, v).unwrap();
                    assert_eq!(below.expect("the item below the child tree"), item(5));
                    hosts_name_what_their_elements_have(&db, v, &[]);
                    let again = the_put_and_after(&*db, how, in_a_transaction, v);
                    assert_eq!(met(&db), 1, "{named}");
                    hosts_name_what_their_elements_have(&db, v, &[(IN_T, &put)]);
                    close(db);

                    // The same calls with the child tree there before
                    // the look.
                    let dir = tempfile::tempdir().expect("a directory");
                    let db = writer(dir.path());
                    records_and_a_keyed_child(&*db, v);
                    child_tree(&*db, v);
                    let with_no_race = the_put_and_after(&*db, how, in_a_transaction, v);
                    assert_eq!(met(&db), 0, "{named}");
                    hosts_name_what_their_elements_have(&db, v, &[(IN_T, &put)]);
                    close(db);
                    assert!(
                        with_no_race[0].starts_with("the put = Ok"),
                        "{named}: {}",
                        with_no_race[0]
                    );
                    assert_eq!(again, with_no_race, "{named}");
                }
            }
        }
    }
}

/// The histories of [`a_tree_that_a_commit_wrote_since_the_look`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Since {
    /// The other writer puts the first element into the tree.
    Entered,
    /// It deletes the tree and makes it again, with an element in it.
    MadeAgain,
    /// It deletes the tree and makes it again, empty.
    MadeAgainEmpty,
    /// It puts an item where the tree was.
    AnItem,
}

/// What the other writer of [`Since`] commits.
fn written_since<E: Engine>(db: &GroveDb<E>, since: Since, v: &GroveVersion) {
    let again = |db: &GroveDb<E>| {
        (db.delete(ROOT, b"t", None, None, v))
            .unwrap()
            .expect("the tree is deleted");
        (db.insert(ROOT, b"t", Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("the tree is made again");
    };
    let first = |db: &GroveDb<E>| {
        (db.insert(T, b"x", item(1), None, None, v))
            .unwrap()
            .expect("an element in the tree");
    };
    match since {
        Since::Entered => first(db),
        Since::MadeAgain => {
            again(db);
            first(db);
        }
        Since::MadeAgainEmpty => again(db),
        Since::AnItem => {
            (db.apply_batch(vec![insert(&[], b"t", item(9))], None, None, v))
                .unwrap()
                .expect("an item where the tree was");
        }
    }
}

/// An item put over `t` by a batch, and what the grove answers after
/// it. Each answer with its cost.
fn an_item_over_t_and_after<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<String> {
    let mut said = Vec::new();
    let over = vec![insert(&[], b"t", item(2))];
    answered(&mut said, "the put", db.apply_batch(over, None, None, v));
    answered(&mut said, "get t", db.get(ROOT, b"t", None, v));
    answered(&mut said, "has t/x", db.has_raw(T, b"x", None, v));
    answered(&mut said, "the root hash", db.root_hash(None, v));
    said
}

/// A batch writes an item over an empty tree that nothing was written
/// into: its look finds no subtree and states no drop. Before it is
/// applied another writer's commit writes the node of the tree. Where
/// a tree whose data is a Merk stands there then, with a Merk under it
/// or with none, the batch is refused as a conflict, and applied again
/// it is the batch of the history with no race: every answer, cost and
/// root hash.
/// Where the other writer put an item there, the batch states a value
/// over what hosts nothing and is no tree: no conflict, as on any
/// other key.
#[test]
fn a_tree_that_a_commit_wrote_since_the_look() {
    let v = version();
    for since in [
        Since::Entered,
        Since::MadeAgain,
        Since::MadeAgainEmpty,
        Since::AnItem,
    ] {
        let dir = tempfile::tempdir().expect("a directory");
        let db = writer(dir.path());
        (db.insert(ROOT, b"t", Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("a tree");
        let (other, done) = beside(&db, move |db| written_since(db, since, v));
        REFUSED.take();
        AFTER_A_LOOK.set([apart(other)].into());
        let over = vec![insert(&[], b"t", item(2))];
        let put = db.apply_batch(over, None, None, v).unwrap();
        assert!(
            AFTER_A_LOOK.take().is_empty(),
            "{since:?}: the group looked"
        );
        assert!(done.get(), "{since:?}");
        let conflicts = since != Since::AnItem;
        match conflicts {
            true => {
                let refused = put.expect_err("a value stated from a stale look");
                assert!(refused.is_commit_conflict(), "{since:?}: {refused}");
            }
            false => put.expect("an item over an item"),
        }
        assert_eq!(met(&db), u64::from(conflicts), "{since:?}");
        hosts_name_what_their_elements_have(&db, v, &[]);
        let again = conflicts.then(|| an_item_over_t_and_after(&*db, v));
        let read = (db.get(ROOT, b"t", None, v).unwrap()).expect("the item");
        assert_eq!(read, item(2), "{since:?}");
        hosts_name_what_their_elements_have(&db, v, &[]);
        close(db);

        let dir = tempfile::tempdir().expect("a directory");
        let db = writer(dir.path());
        (db.insert(ROOT, b"t", Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("a tree");
        written_since(&*db, since, v);
        let with_no_race = an_item_over_t_and_after(&*db, v);
        assert_eq!(met(&db), 0, "{since:?}");
        hosts_name_what_their_elements_have(&db, v, &[]);
        close(db);
        assert!(
            with_no_race[0].starts_with("the put = Ok"),
            "{since:?}: {}",
            with_no_race[0]
        );
        if let Some(again) = again {
            assert_eq!(again, with_no_race, "{since:?}");
        }
    }
}

/// Another tree with an element in it, put over `t` by a batch, and
/// what the grove answers after it. Each answer with its cost.
fn a_tree_over_t_and_after<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<String> {
    let mut said = Vec::new();
    let over = vec![
        insert(&[], b"t", Element::empty_sum_tree()),
        insert(T, b"five", Element::new_sum_item(5)),
    ];
    answered(&mut said, "the put", db.apply_batch(over, None, None, v));
    answered(&mut said, "get t", db.get(ROOT, b"t", None, v));
    answered(&mut said, "get t/five", db.get(T, b"five", None, v));
    answered(&mut said, "has t/x", db.has_raw(T, b"x", None, v));
    answered(&mut said, "the root hash", db.root_hash(None, v));
    said
}

/// A group writes another tree over a tree that nothing was written
/// into, with an element in it. Between its look for what it enters and
/// its look for what it drops, another writer's commit puts the first
/// element into the old tree. The second look finds that subtree, and
/// the group drops it; but the value that the group states for the node
/// of the tree is from a read before that commit, over a node which
/// hosts a Merk by then. The group is refused as a conflict, and what
/// the other writer wrote stands. Applied again, it is the group of the
/// history with no race: every answer, cost and root hash.
///
/// RocksDB takes the group in the race itself, with no retry: the other
/// writer's commit came before the group's first write of the key
/// (`transactions.md` CF2), and an element written over a tree changes
/// one record there, so the other writer's element stays under the
/// prefix of the new tree. A read by its key finds it, in the race and
/// in the history with no race alike: that read is the one answer in
/// which RocksDB and this writer differ (`engine.md`, "An element
/// written over a tree").
#[test]
fn a_tree_over_a_tree_that_a_commit_wrote_into_between_the_looks_is_put_again() {
    let v = version();
    fn tree<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) {
        (db.insert(ROOT, b"t", Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("a tree");
    }

    let dir = tempfile::tempdir().expect("a directory");
    let db = writer(dir.path());
    tree(&*db, v);
    let (other, done) = beside(&db, move |db| written_since(db, Since::Entered, v));
    REFUSED.take();
    // The look for what is entered reads the entry of the root Merk and
    // then that of the tree.
    AFTER_ENTRY_READS.set(Some((2, other)));
    let over = vec![
        insert(&[], b"t", Element::empty_sum_tree()),
        insert(T, b"five", Element::new_sum_item(5)),
    ];
    let put = db.apply_batch(over, None, None, v).unwrap();
    assert!(AFTER_ENTRY_READS.take().is_none());
    assert!(done.get(), "the other writer came inside the look");
    let refused = put.expect_err("a value stated from a stale look");
    assert!(refused.is_commit_conflict(), "{refused}");
    assert_eq!(met(&db), 1);
    // What the other writer committed stands.
    let there = (db.get(T, b"x", None, v).unwrap()).expect("the element of the other writer");
    assert_eq!(there, item(1));
    hosts_name_what_their_elements_have(&db, v, &[]);
    let again = a_tree_over_t_and_after(&*db, v);
    assert_eq!(met(&db), 1);
    hosts_name_what_their_elements_have(&db, v, &[]);
    close(db);

    let dir = tempfile::tempdir().expect("a directory");
    let db = writer(dir.path());
    tree(&*db, v);
    written_since(&*db, Since::Entered, v);
    let with_no_race = a_tree_over_t_and_after(&*db, v);
    assert_eq!(met(&db), 0);
    hosts_name_what_their_elements_have(&db, v, &[]);
    close(db);
    assert!(
        with_no_race[0].starts_with("the put = Ok"),
        "{}",
        with_no_race[0]
    );
    assert_eq!(again, with_no_race);

    #[cfg(feature = "rocksdb_storage")]
    {
        let dir = tempfile::tempdir().expect("a directory");
        let db = crate::GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
        let db = db.expect("a database on RocksDB");
        tree(&db, v);
        written_since(&db, Since::Entered, v);
        let on_rocksdb = a_tree_over_t_and_after(&db, v);
        assert_eq!(on_rocksdb.len(), with_no_race.len());
        for (rocksdb, here) in on_rocksdb.iter().zip(&with_no_race) {
            match here.starts_with("has t/x") {
                true => {
                    assert!(rocksdb.starts_with("has t/x = Ok(true)"), "{rocksdb}");
                    assert!(here.starts_with("has t/x = Ok(false)"), "{here}");
                }
                false => assert_eq!(rocksdb, here),
            }
        }
    }
}

/// A transaction of a caller that was opened before other writers'
/// commits, and whose batch reads after them, states its values from a
/// look that saw them: no conflict.
#[test]
fn a_transaction_opened_before_a_commit_whose_batch_reads_after_it_is_no_conflict() {
    let v = version();
    let dir = tempfile::tempdir().expect("a directory");
    let db = writer(dir.path());
    (db.insert(ROOT, b"t", Element::empty_tree(), None, None, v))
        .unwrap()
        .expect("a tree");
    let transaction = db.start_transaction();
    written_since(&*db, Since::Entered, v);
    let over = vec![insert(&[], b"t", item(2))];
    (db.apply_batch(over, None, Some(&transaction), v))
        .unwrap()
        .expect("the batch read after the commit");
    (db.commit_transaction(transaction).unwrap()).expect("the commit");
    assert_eq!(met(&db), 0);
    let read = (db.get(ROOT, b"t", None, v).unwrap()).expect("the item");
    assert_eq!(read, item(2));
    hosts_name_what_their_elements_have(&db, v, &[]);
    close(db);
}

/// Two writers of one item: a batch states a value for an item at the
/// root of the root Merk, and before it is applied another writer's
/// commit writes that node again with its value kept, for an item it
/// puts beside. What stands under the key is no tree, whether its
/// value is one that a read of the node brings or one that is read
/// from its cell for the question: no conflict by the date of a host,
/// for a small item and for a large one alike. The item is written
/// through the writer and made pages before the race, so that the node
/// is one of the pages.
#[test]
fn two_writers_of_an_item_do_not_meet_by_the_date_of_a_host_whatever_its_size() {
    let v = version();
    for size in [6usize, 9_000] {
        let dir = tempfile::tempdir().expect("a directory");
        let db = writer(dir.path());
        (db.insert(ROOT, b"m", Element::new_item(vec![1; size]), None, None, v))
            .unwrap()
            .expect("an item");
        let handed = db.engine().unkept_hand_over().expect("the writer");
        handed.expect("a hand-over");
        let (pages, _) = db.engine().unkept_pages().expect("the writer");
        assert!(pages > 0, "{size}: the item is in the pages");
        let (other, done) = beside(&db, move |db| {
            (db.insert(ROOT, b"z", item(3), None, None, v))
                .unwrap()
                .expect("an item beside");
        });
        REFUSED.take();
        AFTER_A_LOOK.set([apart(other)].into());
        let over = vec![insert(&[], b"m", Element::new_item(vec![2; size]))];
        let put = db.apply_batch(over, None, None, v).unwrap();
        assert!(AFTER_A_LOOK.take().is_empty(), "{size}: the group looked");
        assert!(done.get(), "{size}");
        put.expect("a value stated over an item");
        assert_eq!(met(&db), 0, "{size}");
        let read = (db.get(ROOT, b"m", None, v).unwrap()).expect("the item");
        assert_eq!(read, Element::new_item(vec![2; size]), "{size}");
        close(db);
    }
}

/// The race of an empty indexed tree written over an indexed tree into
/// which another writer's commit puts a child after the look, and what
/// follows it in
/// `over::a_partial_batch_under_an_element_that_the_race_left_naming_none_of_its_merks`:
/// a tree and an item beside, and a partial batch that pauses below the
/// tree, puts a child into it and writes an item over the tree beside.
///
/// The batch that writes the empty tree states a value over a node
/// which hosts the Merks that the other writer's commit gave roots:
/// it is refused as a conflict, and what that commit wrote stands.
/// Applied again, it reads the child and is the batch of the history
/// with no race, on this writer and on RocksDB: the element of the tree
/// after the partial batch, with the root of its secondary, whether the
/// child of the race is there, and the root hash are RocksDB's.
#[test]
fn an_empty_indexed_tree_over_a_tree_that_a_commit_wrote_into_since_the_look_is_put_again() {
    use super::indexed::{Count, CountSum, Indexed};

    let v = version();
    fn trees<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) {
        (db.insert(ROOT, b"t", CountSum::empty(), None, None, v))
            .unwrap()
            .expect("an indexed tree");
        (CountSum::insert(db, T, b"x", CountSum::leaf(1), None, v).unwrap()).expect("a child");
        (CountSum::delete(db, T, b"x", None, v).unwrap()).expect("the child is deleted");
    }
    fn child<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) {
        (CountSum::insert(db, T, b"y", CountSum::leaf(2), None, v).unwrap()).expect("a child");
    }
    fn over<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Result<(), Error> {
        db.apply_batch(vec![insert(&[], b"t", Count::empty())], None, None, v)
            .unwrap()
    }
    // What follows the race, and what the grove answers at the end.
    fn after<E: Engine>(db: &GroveDb<E>, v: &GroveVersion) -> Vec<String> {
        let u: &[&[u8]] = &[b"u"];
        (db.insert(ROOT, b"u", Element::empty_tree(), None, None, v))
            .unwrap()
            .expect("a tree");
        (db.insert(u, b"k", item(1), None, None, v))
            .unwrap()
            .expect("an element of it");
        (db.insert(ROOT, b"v", item(2), None, None, v))
            .unwrap()
            .expect("an item");
        let ops = vec![insert(T, b"z", Count::leaf(3)), insert(&[], b"u", item(7))];
        let paused = Some(BatchApplyOptions {
            batch_pause_height: Some(1),
            ..Default::default()
        });
        let written = db.apply_partial_batch(ops, paused, |_cost, _left| Ok(vec![]), None, v);
        written.unwrap().expect("the partial batch is taken");
        let said = |answer: Result<String, Error>| answer.map_err(|error| error.to_string());
        let element = db.get(ROOT, b"t", None, v).unwrap();
        let child = db.has_raw(T, b"y", None, v).unwrap();
        let hash = db.root_hash(None, v).unwrap();
        vec![
            format!(
                "get t = {:?}",
                said(element.map(|element| format!("{element:?}")))
            ),
            format!("has t/y = {:?}", said(child.map(|has| has.to_string()))),
            format!(
                "the root hash = {:?}",
                said(hash.map(|hash| format!("{hash:?}")))
            ),
        ]
    }

    let dir = tempfile::tempdir().expect("a directory");
    let db = writer(dir.path());
    trees(&*db, v);
    let (other, done) = beside(&db, move |db| child(db, v));
    REFUSED.take();
    AFTER_A_LOOK.set([apart(other)].into());
    let refused = over(&*db, v);
    assert!(AFTER_A_LOOK.take().is_empty(), "the group looked");
    assert!(done.get());
    let refused = refused.expect_err("a value stated from a stale look");
    assert!(refused.is_commit_conflict(), "{refused}");
    assert_eq!(met(&db), 1);
    // What the other writer committed stands.
    let there = (db.get(T, b"y", None, v).unwrap()).expect("the child of the other writer");
    assert_eq!(there, CountSum::leaf(2));
    hosts_name_what_their_elements_have(&db, v, &[]);
    over(&*db, v).expect("the batch is applied");
    let again = after(&*db, v);
    assert_eq!(met(&db), 1);
    hosts_name_what_their_elements_have(&db, v, &[]);
    close(db);

    let dir = tempfile::tempdir().expect("a directory");
    let db = writer(dir.path());
    trees(&*db, v);
    child(&*db, v);
    over(&*db, v).expect("the batch is applied");
    let with_no_race = after(&*db, v);
    assert_eq!(met(&db), 0);
    close(db);
    assert_eq!(again, with_no_race);

    #[cfg(feature = "rocksdb_storage")]
    {
        let dir = tempfile::tempdir().expect("a directory");
        let db = crate::GroveDb::<crate::RocksDbEngine>::open_with_engine(dir.path());
        let db = db.expect("a database on RocksDB");
        trees(&db, v);
        child(&db, v);
        over(&db, v).expect("the batch is applied");
        assert_eq!(again, after(&db, v));
    }
}
