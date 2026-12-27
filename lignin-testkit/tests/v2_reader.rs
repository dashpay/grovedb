//! The lower half of the reader on the pages of the new store
//! (`grovedb_merk::store::lignin::reader::Spine`), held to the grove on
//! RocksDB that the pages were made from.
//!
//! The grove is fed to the bulk builder (`lignin_testkit::maker::feed`),
//! into a store in memory, and every Merk of it is then read through the
//! lower half alone: by key, by a walk of its keys in both orders and
//! over parts of them, and from the record of its host. The hashes that
//! the lower half answers with are held to the grove's root hash.
//!
//! The lower half is then put under the reader of a grove on LigninDB
//! that holds the same state (`LigninEngine::read_from_epoch`): the grove
//! on RocksDB is fed to the making of a store of pages, and a view of
//! that store is joined to the engine of the other grove. A read is then
//! made through Merk's path and through the reader on the pages of the
//! new store, and the two have to answer alike and to be charged alike:
//!
//! 1. on the groves of the golden corpus, with every read of their
//!    traces, each with no transaction and in a snapshot, and with its
//!    proof where GroveDB proves the read, on every grove version;
//! 2. on a grove with an element of every kind, on every grove version,
//!    where the reader on today's pages is held to the same answers.
//!
//! Three last tests hold which reads are made from a view that is
//! joined: those of a snapshot of the pages of the commit that the view
//! holds, with the reader on, and no other; none of an engine on the
//! writer that keeps nothing; and that each read of a run beside a thread
//! which joins a view and takes it away is of one of the two stores.

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fmt::Debug,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use grovedb::{
    engine::lignin::reader::ReaderCounts, query_result_type::QueryResultType,
    reference_path::ReferencePathType, Element, Engine, GroveDb, LigninEngine, PathQuery, Query,
    QueryItem, RocksDbEngine, SizedQuery, TransactionArg,
};
use grovedb_costs::{CostResult, OperationCost};
use grovedb_merk::{
    store::lignin::reader::{
        HashOf, Lower, Record, Span, Spine, SpineNode, Stop, BESIDE, FLAT_RECORDS, NOT_HOSTED,
        NO_BASE, UNLINKED,
    },
    tree::{
        hash::{kv_digest_to_kv_hash, node_hash, NULL_HASH},
        AggregateData,
    },
    TreeFeatureType, TreeType,
};
use grovedb_storage::{prefix::build_prefix, Storage, StorageContext};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_format::{
    v2::{
        flat,
        rows::{Column, Columns, NamespaceEntry, Unhosted},
        Generation, PageKind,
    },
    CommitVersion,
};
use lignin_io::StdVfs;
use lignin_store::v2::{
    Epoch, Error as StoreError, First, Identity, Image, NodePlace, Options, PageNumber, Pages, Pin,
    Store, View, TOP_LEVELS,
};
use lignin_testkit::{
    golden::{
        plan,
        run::{provable, Runner, STACK_BYTES},
        step::Step,
    },
    maker::feed::feed,
    workload::{apply, Op, StreamEngine, TransactionOp, Transactions},
};
use lignin_tree::maker::{check::top, mem::MemStore, BulkParams, FlatBulk};
use lignindb::epoch::EpochView;

fn version() -> &'static GroveVersion {
    GroveVersion::latest()
}

/// A grove on RocksDB with nothing in it.
fn empty() -> (tempfile::TempDir, GroveDb<RocksDbEngine>) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<RocksDbEngine>::open_with_engine(dir.path()).expect("a grove on RocksDB");
    (dir, db)
}

fn put<E: Engine>(db: &GroveDb<E>, path: &[Vec<u8>], key: &[u8], element: Element) {
    let put = db.insert(path, key, element, None, None, version());
    put.unwrap().expect("the element is put");
}

/// An item of `len` bytes that no other `salt` gives.
fn item(len: usize, salt: u8) -> Element {
    let bytes = (0..len).map(|at| (at as u8).wrapping_mul(31).wrapping_add(salt));
    Element::new_item(bytes.collect())
}

/// The value that the grove keeps under `key` at `path`.
fn kept(db: &GroveDb<RocksDbEngine>, path: &[Vec<u8>], key: &[u8]) -> Vec<u8> {
    let element = db.get_raw(path.into(), key, None, version()).unwrap();
    let element = element.expect("the element is there");
    element
        .serialize(version())
        .expect("an element has its bytes")
}

/// The rows that a walk showed: each key, with its value where the walk
/// gave one.
type Rows = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// What a walk of `span` over the keys of `merk` shows, and whether it
/// ended by itself.
fn walked<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    path: &[Vec<u8>],
    span: Span<'_>,
) -> (Rows, bool) {
    let mut keys = lower.keys(Some(merk), path).expect("a walk begins");
    let mut seen = Vec::new();
    let ended = lower.values(&mut keys, span, &mut |record, value| {
        if let Some(value) = value {
            assert_eq!(record.value_len() as usize, value.len());
        }
        seen.push((record.key().to_vec(), value.map(<[u8]>::to_vec)));
        Ok(true)
    });
    (seen, ended.expect("the walk"))
}

/// Holds the Merk `merk` at `path`, whose keys are `keys` in their order,
/// to the grove: by key, by a walk in each order, and by walks of a part.
fn hold<L: Lower>(
    db: &GroveDb<RocksDbEngine>,
    lower: &mut L,
    merk: &L::Merk,
    path: &[Vec<u8>],
    keys: &[Vec<u8>],
) {
    let rows: Vec<(Vec<u8>, Option<Vec<u8>>)> = (keys.iter())
        .map(|key| (key.clone(), Some(kept(db, path, key))))
        .collect();
    // By key, and a key that is not there.
    for (key, value) in &rows {
        let record = lower.find(merk, path, key).expect("a read by key");
        let record = record.unwrap_or_else(|| panic!("no record under {key:?} at {path:?}"));
        assert_eq!(record.key(), key.as_slice());
        // Merk's record of a node holds its value and two hashes, and
        // not its key.
        let len = record.record_len().expect("a length");
        assert!(len > record.value_len() as usize + 64);
        let read = lower.value(merk, &record).expect("a value").to_vec();
        assert_eq!(Some(read), *value, "{key:?} at {path:?}");
        // The kv hash, which no record keeps, is the one Merk makes of
        // the key and the hash of the value.
        let value_hash = lower.hash(merk, &record, HashOf::Value).expect("a hash");
        let kv_hash = lower.hash(merk, &record, HashOf::KeyValue).expect("a hash");
        assert_eq!(kv_hash, kv_digest_to_kv_hash(key, &value_hash).unwrap());
        let by_place = match record.child(true) {
            Some(link) => lower.record(merk, &link).expect("a record by its place"),
            None => continue,
        };
        let grovedb_merk::store::lignin::reader::Answer::Record(child) = by_place else {
            panic!("a child is gone");
        };
        assert!(child.key() < key.as_slice());
    }
    assert!(lower
        .find(merk, path, b"\xff no such key")
        .expect("a read")
        .is_none());
    // Every key, in each order.
    let all = |ascending| Span {
        from: None,
        to: None,
        ascending,
    };
    assert_eq!(walked(lower, merk, path, all(true)), (rows.clone(), true));
    let mut back = rows.clone();
    back.reverse();
    assert_eq!(walked(lower, merk, path, all(false)), (back, true));
    // A part of them: from a key to a key, and the record past the end
    // with no value.
    if rows.len() < 4 {
        return;
    }
    let (first, last) = (rows.len() / 4, rows.len() - rows.len() / 4);
    let span = Span {
        from: Some(&rows[first].0),
        to: Some(&rows[last - 1].0),
        ascending: true,
    };
    let mut part = rows[first..last].to_vec();
    part.push((rows[last].0.clone(), None));
    assert_eq!(walked(lower, merk, path, span), (part, false));
    let span = Span {
        from: Some(&rows[last - 1].0),
        to: Some(&rows[first].0),
        ascending: false,
    };
    let mut part = rows[first..last].to_vec();
    part.reverse();
    part.push((rows[first - 1].0.clone(), None));
    assert_eq!(walked(lower, merk, path, span), (part, false));
    // From between two keys.
    let mut between = rows[first].0.clone();
    between.push(0);
    let span = Span {
        from: Some(&between),
        to: None,
        ascending: true,
    };
    assert_eq!(
        walked(lower, merk, path, span),
        (rows[first + 1..].to_vec(), true)
    );
}

fn key(number: u32) -> Vec<u8> {
    format!("key-{number:05}").into_bytes()
}

#[test]
fn a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it() {
    let (_dir, db) = empty();
    // The root Merk: items in and outside their records, and trees.
    put(&db, &[], b"a", item(20, 1));
    put(&db, &[], b"b", item(300, 2));
    put(&db, &[], b"docs", Element::empty_tree());
    put(&db, &[], b"few", Element::empty_tree());
    put(&db, &[], b"mixed", Element::empty_tree());
    put(&db, &[], b"nil", Element::empty_tree());
    put(&db, &[], b"sums", Element::empty_sum_tree());
    // A Merk whose values all lie in value pages of its own, over many
    // pages; a small one; one with values of every place.
    let docs = [b"docs".to_vec()];
    let documents: Vec<Vec<u8>> = (0..400).map(key).collect();
    for (at, name) in documents.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    let few = [b"few".to_vec()];
    for (at, name) in [b"x", b"y", b"z"].iter().enumerate() {
        put(&db, &few, *name, item(150 + at, 9));
    }
    let mixed = [b"mixed".to_vec()];
    let mut of_mixed: Vec<Vec<u8>> = (0..300).map(key).collect();
    for (at, name) in of_mixed.iter().enumerate() {
        put(
            &db,
            &mixed,
            name,
            item([8, 128, 129, 600][at % 4], at as u8),
        );
    }
    // Values that are longer than a page: one whose pages its entry
    // lists, and one whose pages index pages list.
    for (name, len) in [(&b"long-a"[..], 9_000), (b"long-b", 4_300_000)] {
        put(&db, &mixed, name, item(len, 7));
        of_mixed.push(name.to_vec());
    }
    // Keys at the lengths where the varint of a key's length grows, and
    // the longest key.
    for len in [127, 128, 255] {
        let name = vec![b'k'; len];
        put(&db, &mixed, &name, item(40, len as u8));
        of_mixed.push(name);
    }
    of_mixed.sort();
    let sums = [b"sums".to_vec()];
    for at in 1..=5_i64 {
        put(&db, &sums, &key(at as u32), Element::new_sum_item(at));
    }

    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    let mut lower = Spine::new(&store, fed.flat_root);
    assert!(lower.reads_one_state());

    let base = lower.base().expect("the root Merk");
    let root_keys: Vec<Vec<u8>> = [&b"a"[..], b"b", b"docs", b"few", b"mixed", b"nil", b"sums"]
        .iter()
        .map(|name| name.to_vec())
        .collect();
    hold(&db, &mut lower, &base, &[], &root_keys);

    // Each Merk from the record of its host.
    let hosted = |lower: &mut Spine<'_, MemStore>, name: &[u8]| {
        let host = lower.find(&base, &[] as &[Vec<u8>], name).expect("a read");
        let host = host.expect("the host");
        lower
            .hosted(&host, 0, &[name.to_vec()])
            .expect("the Merk of a host")
    };
    let merk = hosted(&mut lower, b"docs");
    hold(&db, &mut lower, &merk, &docs, &documents);
    let merk = hosted(&mut lower, b"few");
    hold(
        &db,
        &mut lower,
        &merk,
        &few,
        &[b"x".to_vec(), b"y".to_vec(), b"z".to_vec()],
    );
    let merk = hosted(&mut lower, b"mixed");
    hold(&db, &mut lower, &merk, &mixed, &of_mixed);
    let merk = hosted(&mut lower, b"nil");
    assert!(lower.root(&merk).expect("a root").is_none());
    hold(&db, &mut lower, &merk, &[b"nil".to_vec()], &[]);
    // A host that hosts nothing at a position names a Merk with no node
    // there: an item, which hosts nothing, and a tree at a second
    // position, which it does not have.
    for (name, position) in [(&b"a"[..], 0), (b"nil", 1), (b"docs", 1)] {
        let host = lower.find(&base, &[] as &[Vec<u8>], name).expect("a read");
        let host = host.expect("the host");
        let merk = lower.hosted(&host, position, &[name.to_vec()]);
        let merk = merk.expect("a Merk with no node");
        assert!(lower.root(&merk).expect("a root").is_none(), "{name:?}");
        hold(&db, &mut lower, &merk, &[name.to_vec()], &[]);
    }

    // A tree that sums: the feature of its root and the aggregates of
    // its links are those of the five items.
    let merk = hosted(&mut lower, b"sums");
    let names: Vec<Vec<u8>> = (1..=5).map(key).collect();
    hold(&db, &mut lower, &merk, &sums, &names);
    let root = lower
        .root(&merk)
        .expect("a root")
        .expect("the tree has nodes");
    let grovedb_merk::store::lignin::reader::Answer::Record(top) =
        lower.record(&merk, &root).expect("the root's record")
    else {
        panic!("the root is gone");
    };
    assert!(!top.is_plain());
    let TreeFeatureType::SummedMerkNode(own) = top.feature().expect("a feature") else {
        panic!("the root of a sum tree has another feature");
    };
    let below = |left| match top.child_aggregate(left).expect("an aggregate") {
        Some(AggregateData::Sum(sum)) => sum,
        None => 0,
        other => panic!("{other:?}"),
    };
    assert_eq!(own + below(true) + below(false), 15);

    // The hashes: those of the root Merk's root give the grove's root
    // hash.
    let root = lower
        .root(&base)
        .expect("a root")
        .expect("the root Merk has nodes");
    let grovedb_merk::store::lignin::reader::Answer::Record(top) =
        lower.record(&base, &root).expect("the root's record")
    else {
        panic!("the root is gone");
    };
    assert!(top.is_plain());
    let mut hash = |of| lower.hash(&base, &top, of).expect("a hash");
    let child = |hash: &mut dyn FnMut(HashOf) -> [u8; 32], left| match top.has_child(left) {
        true => hash(HashOf::Child { left }),
        false => NULL_HASH,
    };
    let (left, right) = (child(&mut hash, true), child(&mut hash, false));
    let made = node_hash(&hash(HashOf::KeyValue), &left, &right).unwrap();
    let grove = db.root_hash(None, version()).unwrap().expect("a root hash");
    assert_eq!(made, grove);
}

/// The pages of a store in memory, which notes each page that it is asked
/// for, and can answer for one page with the image of another.
struct Counted<'s> {
    pages: &'s MemStore,
    asked: RefCell<Vec<PageNumber>>,
    shown: Cell<Option<(PageNumber, PageNumber)>>,
}

impl<'s> Counted<'s> {
    fn of(pages: &'s MemStore) -> Self {
        Self {
            pages,
            asked: RefCell::default(),
            shown: Cell::default(),
        }
    }

    /// From now on the page `of` is answered with the image of `instead`.
    fn show(&self, of: PageNumber, instead: PageNumber) {
        self.shown.set(Some((of, instead)));
    }

    /// The pages that were asked for since the last call, in their order.
    fn take(&self) -> Vec<PageNumber> {
        self.asked.take()
    }
}

impl Pages for Counted<'_> {
    type Pin<'a>
        = &'a Image
    where
        Self: 'a;

    fn epoch(&self) -> Epoch {
        self.pages.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        self.asked.borrow_mut().push(page);
        match self.shown.get() {
            Some((of, instead)) if of == page => self.pages.page(instead),
            _ => self.pages.page(page),
        }
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.pages.numbers()
    }
}

/// One pin a page. A read by key asks the store for a page where its way
/// leaves the page it is in, and for no page twice; the page of the last
/// record stays held, so a record of that page is read with no page asked
/// for; and a walk of the keys of a Merk asks for a page where it enters
/// it from another page, in either order.
#[test]
fn a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let names: Vec<Vec<u8>> = (0..600).map(key).collect();
    for (at, name) in names.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    let counted = Counted::of(&store);
    let mut lower = Spine::new(&counted, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
    let host = host.expect("a read").expect("the host");
    let merk = lower.hosted(&host, 0, &docs).expect("the Merk of a host");
    let mut held = counted.take().last().copied();

    let (mut asked_by_key, mut by_place_in_the_page, mut by_place_elsewhere) = (0, 0, 0);
    for name in &names {
        let record = lower.find(&merk, &docs, name).expect("a read");
        let record = record.expect("the record");
        let asked = counted.take();
        let distinct: BTreeSet<_> = asked.iter().copied().collect();
        assert_eq!(asked.len(), distinct.len(), "{name:?}: {asked:?}");
        assert!(asked.first() != held.as_ref(), "{name:?}: {asked:?}");
        asked_by_key += asked.len();
        held = asked.last().copied().or(held);
        // A child by its place: one page where the child lies in another
        // page than the one that is held, and none where it lies in it.
        for left in [true, false] {
            let Some(link) = record.child(left) else {
                continue;
            };
            lower.record(&merk, &link).expect("a record by its place");
            let asked = counted.take();
            match Some(link.page()) == held {
                true => {
                    assert_eq!(asked, [], "{name:?}");
                    by_place_in_the_page += 1;
                }
                false => {
                    assert_eq!(asked, [link.page()], "{name:?}");
                    by_place_elsewhere += 1;
                }
            }
            held = Some(link.page());
        }
    }
    // The Merk lies in more pages than one, and most children lie in the
    // page of their parent.
    assert!(asked_by_key > names.len() / 2, "{asked_by_key}");
    assert!(by_place_elsewhere > 0, "{by_place_elsewhere}");
    assert!(
        by_place_in_the_page > 4 * by_place_elsewhere,
        "{by_place_in_the_page} and {by_place_elsewhere}"
    );

    for ascending in [true, false] {
        let span = Span {
            from: None,
            to: None,
            ascending,
        };
        let (seen, ended) = walked(&mut lower, &merk, &docs, span);
        assert_eq!((seen.len(), ended), (names.len(), true));
        let asked = counted.take();
        let distinct: BTreeSet<_> = asked.iter().copied().collect();
        // A page is asked for where the walk enters it from another, and
        // not where it is the page that was asked for last: no page twice
        // in a row, and few pages a second time.
        assert!(asked.windows(2).all(|two| two[0] != two[1]), "{asked:?}");
        assert!(
            asked.len() <= distinct.len() + distinct.len() / 3,
            "ascending: {ascending}: {} pages asked for, {} of them distinct",
            asked.len(),
            distinct.len()
        );
        // Spine pages and value pages of the Merk's own, and no other.
        let of_kind = |kind: u8| {
            let of_kind = asked
                .iter()
                .filter(|page| store.page(**page).unwrap()[0] == kind);
            of_kind.count()
        };
        let spine = of_kind(PageKind::Spine.code());
        let values = of_kind(PageKind::ValueOwn.code());
        assert_eq!(spine + values, asked.len());
        assert!(
            spine > 4 && values >= names.len() / 9,
            "{spine} and {values}"
        );
    }
}

/// A grove with nothing in it has a root Merk with no node, which is
/// read as one: no record under a key, and no key in a walk. A store
/// whose flat tree names no root Merk is left to Merk's path, by the rule
/// that today's lower half has for it.
#[test]
fn a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on() {
    let (_dir, db) = empty();
    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    let mut lower = Spine::new(&store, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    assert!(lower.root(&base).expect("a root").is_none());
    let found = lower
        .find(&base, &[] as &[Vec<u8>], b"key")
        .expect("a read");
    assert!(found.is_none());
    let all = Span {
        from: None,
        to: None,
        ascending: true,
    };
    assert_eq!(walked(&mut lower, &base, &[], all), (Vec::new(), true));
    assert_eq!(lower.base_root_key().expect("a read"), None);

    let nothing = MemStore::new();
    let mut lower = Spine::new(&nothing, None);
    assert!(matches!(lower.base(), Err(Stop::Passed(rule)) if rule == NO_BASE));
    assert!(matches!(lower.base_root_key(), Err(Stop::Passed(rule)) if rule == NO_BASE));
}

/// What does not read fails the read, and the read is not passed on: a
/// link that leads to a page of another kind, and a value page that
/// holds no value of the node that names it.
#[test]
fn a_page_of_another_kind_and_a_value_page_of_other_nodes_fail_the_read() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let names: Vec<Vec<u8>> = (0..600).map(key).collect();
    for (at, name) in names.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    let counted = Counted::of(&store);
    let mut lower = Spine::new(&counted, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
    let host = host.expect("a read").expect("the host");
    let merk = lower.hosted(&host, 0, &docs).expect("the Merk of a host");
    counted.take();

    // The spine page a read by key ends in and the value page of its
    // value, of each key whose read asked for both.
    let mut met = Vec::new();
    for name in &names {
        let record = lower.find(&merk, &docs, name).expect("a read");
        let record = record.expect("the record");
        let way = counted.take();
        lower.value(&merk, &record).expect("a value");
        let asked = counted.take();
        if let (Some(spine), [value]) = (way.last(), asked.as_slice()) {
            met.push((name, *spine, *value));
        }
    }
    let &(name, spine, value) = met.first().expect("a read that asked for both");
    let &(_, _, of_others) = met.last().expect("a read that asked for both");
    assert_ne!(value, of_others);

    counted.show(spine, value);
    let mut lower = Spine::new(&counted, fed.flat_root);
    let read = lower.find(&merk, &docs, name);
    assert!(matches!(read, Err(Stop::Failed(_))), "{read:?}");

    counted.show(value, of_others);
    let mut lower = Spine::new(&counted, fed.flat_root);
    let record = lower.find(&merk, &docs, name).expect("a read");
    let record = record.expect("the record");
    let read = lower.value(&merk, &record);
    assert!(matches!(read, Err(Stop::Failed(_))), "{read:?}");
}

/// Writes a record into the data records of the namespace under `path`,
/// beside GroveDB: under `key`, the bytes of the record under `like`.
fn planted(db: &GroveDb<RocksDbEngine>, path: &[Vec<u8>], key: &[u8], like: &[u8]) {
    let prefix = build_prefix(path.into()).value;
    let storage = db.engine().storage();
    let transaction = storage.start_transaction();
    {
        let context = storage
            .get_immediate_storage_context_by_subtree_prefix(prefix, &transaction)
            .value;
        let record = context.get(like).unwrap().expect("a raw read");
        let record = record.expect("the record is there");
        let written = context.put(key, &record, None, None);
        written.unwrap().expect("a raw write");
    }
    let committed = storage.commit_transaction(transaction);
    committed.unwrap().expect("a raw commit");
}

/// A Merk that holds a record which no node links is read by key where
/// its tree has the key. A miss by key in it and a walk of it are passed
/// on, since Merk's path shows that record there; so in a Merk that an
/// element hosts, by the word of its host, and in the root Merk, by the
/// entry of its namespace. A Merk that holds no such record answers both.
#[test]
fn a_miss_and_a_walk_in_a_merk_with_a_record_that_no_node_links_are_passed_on() {
    let (_dir, db) = empty();
    put(&db, &[], b"e", Element::empty_tree());
    put(&db, &[], b"f", Element::empty_tree());
    let (e, f) = ([b"e".to_vec()], [b"f".to_vec()]);
    for name in [&b"one"[..], b"three", b"two"] {
        put(&db, &e, name, item(20, 1));
        put(&db, &f, name, item(20, 2));
    }
    let all = Span {
        from: None,
        to: None,
        ascending: true,
    };
    let passed = |read: Result<(), Stop>| match read {
        Err(Stop::Passed(rule)) => Some(rule),
        _ => None,
    };

    planted(&db, &e, b"ghost", b"one");
    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    assert_eq!(fed.counts.unlinked, 1);
    let mut lower = Spine::new(&store, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    let hosted = |lower: &mut Spine<'_, MemStore>, name: &[u8]| {
        let host = lower.find(&base, &[] as &[Vec<u8>], name).expect("a read");
        let host = host.expect("the host");
        lower
            .hosted(&host, 0, &[name.to_vec()])
            .expect("the Merk of a host")
    };
    let (with, without) = (hosted(&mut lower, b"e"), hosted(&mut lower, b"f"));

    let found = lower.find(&with, &e, b"two").expect("a read");
    let found = found.expect("the node");
    assert_eq!(found.key(), b"two");
    let value = lower.value(&with, &found).expect("a value").to_vec();
    assert_eq!(value, kept(&db, &e, b"two"));
    for key in [&b"ghost"[..], b"none"] {
        let read = lower.find(&with, &e, key).map(drop);
        assert_eq!(passed(read), Some(UNLINKED));
    }
    let walk = lower.keys(Some(&with), &e).map(drop);
    assert_eq!(passed(walk), Some(UNLINKED));

    let missed = lower.find(&without, &f, b"ghost").expect("a read");
    assert!(missed.is_none());
    let (rows, ended) = walked(&mut lower, &without, &f, all);
    assert_eq!((rows.len(), ended), (3, true));
    // The root Merk holds none: a miss in it is a miss.
    let missed = lower.find(&base, &[] as &[Vec<u8>], b"none");
    assert!(missed.expect("a read").is_none());

    // The same in the root Merk.
    planted(&db, &[], b"ghost", b"e");
    let mut store = MemStore::new();
    let fed = feed(&db, version(), &mut store, BulkParams::DEFAULT, 90).expect("the grove is fed");
    assert_eq!(fed.counts.unlinked, 2);
    let mut lower = Spine::new(&store, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    let found = lower.find(&base, &[] as &[Vec<u8>], b"f");
    assert!(found.expect("a read").is_some());
    let read = lower.find(&base, &[] as &[Vec<u8>], b"none").map(drop);
    assert_eq!(passed(read), Some(UNLINKED));
    let walk = lower.keys(Some(&base), &[] as &[Vec<u8>]).map(drop);
    assert_eq!(passed(walk), Some(UNLINKED));
}

/// The pages of a store in memory whose flat tree holds nothing but the
/// entries of the namespaces under `prefixes`, and the root of that tree.
fn namespaces(prefixes: &[([u8; 32], NamespaceEntry)]) -> (MemStore, Option<PageNumber>) {
    let mut rows = BTreeMap::new();
    for (prefix, entry) in prefixes {
        let mut value = Vec::new();
        entry.write(&mut value).expect("an entry");
        let name = flat::name_head(Column::Namespaces.code(), prefix, Generation::MIN);
        rows.insert(name.to_vec(), value);
    }
    let mut store = MemStore::new();
    let mut bulk = FlatBulk::new(90);
    for (key, value) in &rows {
        bulk.push(&mut store, key, value).expect("a row");
    }
    let (root, _) = bulk.finish(&mut store).expect("the flat tree");
    (store, root)
}

/// What Merk's path shows and the lower half does not read is passed on
/// under a name. A namespace that no element hosts: the path to it leads
/// down no element, and Merk's path opens what lies under its prefix. A
/// path with no namespace holds nothing, whichever side of a namespace
/// its prefix lies on. A root tree that keeps flat records. And what
/// lies beside the keys of a Merk.
#[test]
fn a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on() {
    let passed = |read: Result<(), Stop>| match read {
        Err(Stop::Passed(rule)) => Some(rule),
        _ => None,
    };
    let root = [0; 32];
    let alone = NamespaceEntry {
        tree_type: TreeType::NormalTree.discriminant(),
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(Unhosted::default()),
    };
    let lost = [b"lost".to_vec()];
    let under_lost = build_prefix(lost.as_slice().into()).value;
    let (store, flat_root) = namespaces(&[(root, alone), (under_lost, alone)]);
    let mut lower = Spine::new(&store, flat_root);
    let base = lower.base().expect("the root Merk");
    assert!(lower.root(&base).expect("a root").is_none());

    assert_eq!(passed(lower.none_at(&lost)), Some(NOT_HOSTED));
    assert_eq!(passed(lower.keys(None, &lost).map(drop)), Some(NOT_HOSTED));
    let (mut below, mut above) = (0, 0);
    for number in 0..16 {
        let other = [format!("other {number}").into_bytes()];
        match build_prefix(other.as_slice().into()).value < under_lost {
            true => below += 1,
            false => above += 1,
        }
        assert_eq!(passed(lower.none_at(&other)), None);
        lower.none_at(&other).expect("no namespace is there");
        let mut keys = lower.keys(None, &other).expect("a walk begins");
        let all = Span {
            from: None,
            to: None,
            ascending: true,
        };
        let ended = lower.values(&mut keys, all, &mut |_, _| panic!("a row of nothing"));
        assert!(ended.expect("the walk"));
        let beside = lower.beside(&mut keys, true, 1).map(drop);
        assert_eq!(passed(beside), Some(BESIDE));
    }
    assert!(below > 0 && above > 0, "{below} below, {above} above");

    let flat_records = NamespaceEntry {
        tree_type: TreeType::MmrTree.discriminant(),
        ..alone
    };
    let (store, flat_root) = namespaces(&[(root, flat_records)]);
    let mut lower = Spine::new(&store, flat_root);
    assert_eq!(passed(lower.base().map(drop)), Some(FLAT_RECORDS));
}

/// What a record that is handed out takes in memory: a pin of its page
/// and what one reading of the record gave. A range hands one out for
/// every row.
#[test]
fn a_record_that_is_handed_out_keeps_its_size() {
    assert_eq!(size_of::<SpineNode<Pin<'static>>>(), 56);
    assert_eq!(size_of::<SpineNode<&Image>>(), 48);
}

/// A grove on LigninDB.
type OnLignin = GroveDb<LigninEngine>;

/// One trace of the corpus: its grove version, its name and its
/// operations.
struct Trace {
    version: &'static GroveVersion,
    name: String,
    ops: Vec<Op>,
}

fn corpus() -> Vec<Trace> {
    let planned = GROVE_VERSIONS.iter().flat_map(plan::standard);
    let traces = planned.map(|planned| {
        let spec = planned.spec;
        let ops = (spec.segments.iter())
            .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
            .collect();
        Trace {
            version: spec.grove_version,
            name: spec.name,
            ops,
        }
    });
    traces.collect()
}

/// Applies the trace to `db`, one transaction a block. What an operation
/// answers is no matter here: the two groves that take a trace are held
/// to one root hash afterwards.
fn applied<E: StreamEngine>(db: &GroveDb<E>, trace: &Trace) {
    let mut transactions = Transactions::new(db);
    for op in &trace.ops {
        drop(transactions.apply(op, trace.version));
    }
}

/// The reads of a trace, each as a read of its own, and whether GroveDB
/// proves it.
fn reads_of(ops: &[Op]) -> Vec<(Op, bool)> {
    let reads = ops.iter().filter_map(|op| match op {
        Op::Read(read)
        | Op::Transaction(TransactionOp::SnapshotRead(read) | TransactionOp::BlockRead(read)) => {
            Some((Op::Read(read.clone()), provable(read).is_some()))
        }
        _ => None,
    });
    reads.collect()
}

/// A store of pages in `dir` that holds what `db` has committed: the
/// grove fed to the making of the store, and the store opened again. Its
/// view keeps the top of the spine where `keep_top` says so, as a store
/// in use does, and takes every page from the pool otherwise.
fn store_of(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    dir: &Path,
    keep_top: bool,
) -> (Store, View) {
    let disk = || Arc::new(StdVfs);
    // A small pool: many stores are open at once here.
    let options = Options {
        pool_bytes: 4 << 20,
        ..Options::default()
    };
    let mut making = Store::make(disk(), dir, options).expect("a making");
    let params = BulkParams {
        fill: 90,
        budget: usize::MAX,
    };
    let fed = feed(db, version, &mut making, params, 90).expect("the grove is fed");
    let first = First {
        covers: CommitVersion::EMPTY,
        counter: fed.counter,
        flat_root: fed.flat_root,
    };
    drop(making.finish(first).expect("the store is made"));
    let store = Store::open(disk(), dir, options).expect("the store opens");
    let view = match fed.root.root {
        Some(root) if keep_top => {
            let kept = top(&store.view(), root, TOP_LEVELS).expect("the top reads");
            store.keep_top(&kept).expect("the top is kept")
        }
        _ => store.view(),
    };
    (store, view)
}

/// The root hash of a grove.
fn root_of<E: Engine>(db: &GroveDb<E>, version: &GroveVersion) -> [u8; 32] {
    db.root_hash(None, version).unwrap().expect("a root hash")
}

/// One answer as it prints, with its cost.
type Seen = (String, OperationCost);

fn seen<T: Debug, E: Debug>(read: CostResult<T, E>) -> Seen {
    (format!("{:?}", read.value), read.cost)
}

/// What one read answered: with no transaction and in a snapshot, and,
/// for a read that GroveDB proves, as a step of a trace, which holds its
/// proof.
type Answered = ([Seen; 2], Option<Step>);

/// What the reads of a trace answer on `db`, as its engine reads now.
fn answered(db: &OnLignin, version: &GroveVersion, reads: &[(Op, bool)]) -> Vec<Answered> {
    let mut runner = Runner::new(db, version).expect("a runner");
    let snapshot = db.start_snapshot_read_transaction();
    let answered = reads.iter().map(|(read, proved)| {
        let seen = [
            seen(apply(db, read, None, version)),
            seen(apply(db, read, Some(&snapshot), version)),
        ];
        let step = proved.then(|| runner.step(read).expect("a step").step);
        (seen, step)
    });
    let answered: Vec<Answered> = answered.collect();
    answered
}

/// What the reader of `engine` counted since it counted `before`.
fn since(engine: &LigninEngine, before: &ReaderCounts) -> ReaderCounts {
    let mut now = engine.reader_counts();
    now.served -= before.served;
    now.queries -= before.queries;
    now.proofs -= before.proofs;
    for (rule, passed) in &before.passed {
        *now.passed.get_mut(rule).expect("a count stays") -= passed;
    }
    now.passed.retain(|_, passed| *passed > 0);
    now
}

fn add(total: &mut ReaderCounts, counts: &ReaderCounts) {
    total.served += counts.served;
    total.queries += counts.queries;
    total.proofs += counts.proofs;
    for (rule, passed) in &counts.passed {
        *total.passed.entry(rule).or_default() += passed;
    }
}

/// What the reads of one trace came to.
#[derive(Debug, Default)]
struct Came {
    reads: u64,
    proofs: u64,
    /// What the reader counted while the view of the new store was
    /// joined.
    reader: ReaderCounts,
    /// The images that its reads brought in from the files of that store.
    brought_in: u64,
}

/// Applies the trace to a grove on RocksDB and to one on LigninDB, makes
/// a store of pages of the first, and makes every read of the trace on
/// the second: through Merk's path, and through the reader with a view of
/// that store joined.
fn compared(trace: &Trace, keep_top: bool) -> Came {
    let version = trace.version;
    let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
    let rocks =
        GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
    let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
    applied(&rocks, trace);
    applied(&lignin, trace);
    assert_eq!(
        root_of(&lignin, version),
        root_of(&rocks, version),
        "the two groves hold one state"
    );
    let (store, view) = store_of(&rocks, version, dirs[2].path(), keep_top);
    drop(rocks);
    let at_open = store.stats().brought_in;
    let engine = lignin.engine();
    let reads = reads_of(&trace.ops);

    engine.read_with_the_reader(false);
    let through_merk = answered(&lignin, version, &reads);
    engine.read_with_the_reader(true);
    let holds = engine.database().version();
    engine.read_from_epoch(Some(EpochView::new(view, holds)));
    let before = engine.reader_counts();
    let on_the_epoch = answered(&lignin, version, &reads);
    let reader = since(engine, &before);
    engine.read_from_epoch(None);

    for (at, (read, _)) in reads.iter().enumerate() {
        assert_eq!(
            on_the_epoch[at], through_merk[at],
            "read {at}, with no transaction, in a snapshot and with its proof: {read:?}"
        );
    }
    let proofs = reads.iter().filter(|(_, proved)| *proved);
    Came {
        reads: reads.len() as u64,
        proofs: proofs.count() as u64,
        reader,
        brought_in: store.stats().brought_in - at_open,
    }
}

#[test]
fn the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk() {
    let traces = corpus();
    assert!(traces.len() >= GROVE_VERSIONS.len());
    let next = AtomicUsize::new(0);
    let ended = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(trace) = traces.get(at) else {
                    break;
                };
                let came = std::thread::scope(|inner| {
                    std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(inner, || compared(trace, at.is_multiple_of(2)))
                        .expect("a thread")
                        .join()
                });
                let came = came.map_err(|panic| {
                    let message = (panic.downcast_ref::<String>().cloned())
                        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string));
                    message.unwrap_or_default()
                });
                ended.lock().expect("no worker panics").push((at, came));
            });
        }
    });
    let ended = ended.into_inner().expect("no worker panics");
    assert_eq!(ended.len(), traces.len());
    let mut all = Came::default();
    let mut versions = BTreeSet::new();
    let mut read_nothing_of_the_store = Vec::new();
    for (at, came) in ended {
        let name = &traces[at].name;
        let version = traces[at].version.protocol_version;
        let came = came.unwrap_or_else(|what| panic!("{name} on grove version {version}: {what}"));
        if came.reader.served > 0 {
            versions.insert(version);
            if came.brought_in == 0 {
                read_nothing_of_the_store.push(format!("{name} on grove version {version}"));
            }
        }
        all.reads += came.reads;
        all.proofs += came.proofs;
        add(&mut all.reader, &came.reader);
        all.brought_in += came.brought_in;
    }
    println!("the corpus, {} traces: {all:?}", traces.len());
    // A trace whose reads the reader answered with the store joined read
    // pages of that store.
    assert!(
        read_nothing_of_the_store.is_empty(),
        "{read_nothing_of_the_store:?}"
    );
    // The reader answered reads of each kind on the pages of the new
    // store, on every grove version, and passed few of them on. Among
    // those are the reads of a cursor that left the keys of its Merk,
    // which this lower half has a rule of its own for.
    assert_eq!(versions.len(), GROVE_VERSIONS.len());
    let reader = &all.reader;
    assert!(all.reads > 10_000 && all.proofs > 1_000, "{all:?}");
    assert!(reader.queries > 1_000 && reader.proofs > 1_000, "{all:?}");
    assert!(reader.passed.contains_key(BESIDE.0), "{all:?}");
    // No other rule of the lower half's own is met: every grove of the
    // corpus has a root Merk, and none holds a namespace that no element
    // hosts or a record that no node links.
    for rule in [NO_BASE, NOT_HOSTED, UNLINKED] {
        assert!(!reader.passed.contains_key(rule.0), "{all:?}");
    }
    assert!(reader.served > 20 * reader.passed_on(), "{all:?}");
}

/// An element of every kind, with flags and without, and each of them in
/// each wrapper that takes it.
fn every_kind() -> Vec<Element> {
    let to = ReferencePathType::AbsolutePathReference(vec![b"tree".to_vec(), vec![1]]);
    let item = || b"an item".to_vec();
    let mut kinds = Vec::new();
    for flags in [None, Some(vec![1, 2, 3])] {
        let flags = || flags.clone();
        kinds.extend([
            Element::new_item_with_flags(item(), flags()),
            Element::new_item_with_flags(vec![7; 400], flags()),
            Element::new_sum_item_with_flags(5, flags()),
            Element::new_item_with_sum_item_with_flags(item(), 5, flags()),
            Element::new_item_allowing_bidirectional_references_with_flags(item(), flags()),
            Element::new_sum_item_allowing_bidirectional_references_with_flags(5, flags()),
            Element::new_item_with_sum_item_allowing_bidirectional_references_with_flags(
                item(),
                5,
                flags(),
            ),
            Element::new_reference_with_flags(to.clone(), flags()),
            Element::new_reference_with_sum_item_with_flags(to.clone(), 5, flags()),
            Element::new_bidirectional_reference_with_options(to.clone(), None, false, flags()),
            Element::empty_tree_with_flags(flags()),
            Element::empty_sum_tree_with_flags(flags()),
            Element::empty_big_sum_tree_with_flags(flags()),
            Element::empty_count_tree_with_flags(flags()),
            Element::empty_count_sum_tree_with_flags(flags()),
            Element::empty_provable_count_tree_with_flags(flags()),
            Element::empty_provable_count_sum_tree_with_flags(flags()),
            Element::empty_provable_sum_tree_with_flags(flags()),
            Element::empty_provable_count_provable_sum_tree_with_flags(flags()),
            Element::empty_count_big_sum_tree_with_flags(flags()),
            Element::empty_provable_big_sum_tree_with_flags(flags()),
            Element::empty_provable_count_provable_big_sum_tree_with_flags(flags()),
            Element::empty_provable_sum_indexed_tree_with_flags(flags()),
            Element::empty_provable_count_indexed_tree_with_flags(flags()),
            Element::empty_mmr_tree_with_flags(flags()),
            Element::empty_dense_tree_with_flags(3, flags()),
        ]);
        kinds.extend(Element::empty_bulk_append_tree_with_flags(3, flags()));
        kinds.extend(Element::empty_commitment_tree_with_flags(3, flags()));
    }
    for element in kinds.clone() {
        kinds.extend(Element::new_non_counted(element.clone()));
        kinds.extend(Element::new_not_summed(element.clone()));
        kinds.extend(Element::new_not_counted_or_summed(element));
    }
    kinds
}

/// The point reads of `GroveDb` at one place.
fn point_reads(
    db: &OnLignin,
    path: &[Vec<u8>],
    key: &[u8],
    transaction: TransactionArg<'_, '_, LigninEngine>,
    v: &GroveVersion,
) -> Vec<(&'static str, Seen)> {
    let path: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
    let path = path.as_slice();
    let mut qualified = path.to_vec();
    qualified.push(key);
    vec![
        ("get", seen(db.get(path, key, transaction, v))),
        (
            "get, no cache",
            seen(db.get_caching_optional(path.into(), key, false, transaction, v)),
        ),
        (
            "get_raw",
            seen(db.get_raw(path.into(), key, transaction, v)),
        ),
        (
            "get_raw, no cache",
            seen(db.get_raw_caching_optional(path.into(), key, false, transaction, v)),
        ),
        (
            "get_raw_optional",
            seen(db.get_raw_optional(path.into(), key, transaction, v)),
        ),
        ("has_raw", seen(db.has_raw(path, key, transaction, v))),
        (
            "follow_reference",
            seen(db.follow_reference(qualified.as_slice().into(), true, transaction, v)),
        ),
    ]
}

/// Every key of the Merk at `path` in one order.
fn whole(path: &[Vec<u8>], ascending: bool) -> PathQuery {
    let query = Query::new_single_query_item_with_direction(QueryItem::RangeFull(..), ascending);
    PathQuery::new(path.to_vec(), SizedQuery::new(query, None, None))
}

/// The rows of the whole Merk at `path` in one order: as stored, with
/// references followed, and the proof of them.
fn rows_and_proof(db: &OnLignin, path: &[Vec<u8>], ascending: bool, v: &GroveVersion) -> [Seen; 3] {
    let query = whole(path, ascending);
    let trios = QueryResultType::QueryPathKeyElementTrioResultType;
    [
        seen(db.query_raw(&query, true, true, true, trios, None, v)),
        seen(db.query(&query, true, true, true, trios, None, v)),
        seen(db.prove_query(&query, None, v)),
    ]
}

/// Makes `read` on `db` through Merk's path, through the reader on
/// today's pages and through the reader on the pages of `epoch`, and
/// holds the three equal.
fn alike<T: PartialEq + Debug>(db: &OnLignin, epoch: &EpochView, what: &str, read: impl Fn() -> T) {
    let engine = db.engine();
    engine.read_from_epoch(None);
    engine.read_with_the_reader(false);
    let through_merk = read();
    engine.read_with_the_reader(true);
    let on_pages = read();
    engine.read_from_epoch(Some(epoch.clone()));
    let on_the_epoch = read();
    engine.read_from_epoch(None);
    assert_eq!(
        on_pages, through_merk,
        "{what}, through the reader on today's pages"
    );
    assert_eq!(
        on_the_epoch, through_merk,
        "{what}, through the reader on the pages of the new store"
    );
}

/// A read of an element of every kind, and through it, on every grove
/// version. Trees of the kinds that sum and count hold an element of
/// every kind that they take, under short keys and long ones. Each
/// element is read, and read through, as the host of the Merk that the
/// read asks for; the keys of each tree are read in both orders, as
/// stored, with references followed and with their proof.
#[test]
fn an_element_of_every_kind_is_read_from_the_pages_of_the_new_store_as_through_merk() {
    let parents: [(&[u8], Element); 6] = [
        (b"tree", Element::empty_tree()),
        (b"sums", Element::empty_sum_tree()),
        (b"counts", Element::empty_count_tree()),
        (b"count sums", Element::empty_count_sum_tree()),
        (b"provable counts", Element::empty_provable_count_tree()),
        (b"provable sums", Element::empty_provable_sum_tree()),
    ];
    let kinds = every_kind();
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
        let rocks =
            GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
        let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
        // The same element into both groves, where GroveDB takes it.
        let both = |path: &[&[u8]], key: &[u8], element: &Element| {
            let taken = rocks.insert(path, key, element.clone(), None, None, v);
            let as_well = lignin.insert(path, key, element.clone(), None, None, v);
            let (taken, as_well) = (taken.unwrap().is_ok(), as_well.unwrap().is_ok());
            assert_eq!(taken, as_well, "{element:?} under {key:?} at {path:?}");
            taken
        };
        let mut trees: Vec<Vec<Vec<u8>>> = vec![Vec::new()];
        let mut places: Vec<(Vec<Vec<u8>>, Vec<u8>)> = Vec::new();
        let mut taken_kinds = BTreeSet::new();
        for (name, parent) in &parents {
            if !both(&[], name, parent) {
                continue;
            }
            trees.push(vec![name.to_vec()]);
            for (kind, element) in kinds.iter().enumerate() {
                // A key of one byte, and one long enough that the length
                // of the key takes two bytes where it is counted.
                let key = match kind % 3 {
                    0 => [vec![b'k'; 130], vec![kind as u8]].concat(),
                    _ => vec![kind as u8],
                };
                if both(&[name], &key, element) {
                    places.push((vec![name.to_vec()], key));
                    taken_kinds.insert(kind);
                }
            }
        }
        assert_eq!(root_of(&lignin, v), root_of(&rocks, v));
        let (store, view) = store_of(&rocks, v, dirs[2].path(), number % 2 == 0);
        drop(rocks);
        let at_open = store.stats().brought_in;
        let engine = lignin.engine();
        let epoch = EpochView::new(view, engine.database().version());

        for (path, key) in &places {
            let what = format!("the element under {key:?} at {path:?}");
            alike(&lignin, &epoch, &what, || {
                point_reads(&lignin, path, key, None, v)
            });
            let mut through = path.clone();
            through.push(key.clone());
            let what = format!("a read through the element under {key:?} at {path:?}");
            alike(&lignin, &epoch, &what, || {
                point_reads(&lignin, &through, b"under", None, v)
            });
        }
        let snapshot = lignin.start_snapshot_read_transaction();
        for (path, key) in places.iter().step_by(3) {
            let what = format!("the element under {key:?} at {path:?}, in a snapshot");
            alike(&lignin, &epoch, &what, || {
                point_reads(&lignin, path, key, Some(&snapshot), v)
            });
        }
        drop(snapshot);
        for path in &trees {
            for ascending in [true, false] {
                let what = format!("the keys of the tree at {path:?}, ascending: {ascending}");
                alike(&lignin, &epoch, &what, || {
                    rows_and_proof(&lignin, path, ascending, v)
                });
            }
        }

        let counts = engine.reader_counts();
        println!(
            "grove version {}: {} of {} kinds were taken, at {} places; the reader answered {} \
             reads and passed on {}: {:?}",
            number + 1,
            taken_kinds.len(),
            kinds.len(),
            places.len(),
            counts.served,
            counts.passed_on(),
            counts.passed,
        );
        assert!(store.stats().brought_in > at_open);
        assert!(
            taken_kinds.len() * 5 >= kinds.len() * 2,
            "grove version {}: {} of {} kinds were taken",
            number + 1,
            taken_kinds.len(),
            kinds.len()
        );
        assert!(counts.served > 4 * counts.passed_on(), "{counts:?}");
    }
}

/// An item of the bytes of `text`.
fn text(text: &str) -> Element {
    Element::new_item(text.as_bytes().to_vec())
}

/// The text of an item.
fn words(element: Element) -> String {
    match element {
        Element::Item(bytes, _) => String::from_utf8(bytes).expect("a text"),
        other => panic!("{other:?}"),
    }
}

/// A grove on LigninDB and a store of pages that hold another item under
/// one key, on purpose: a read says by its answer which of the two it was
/// made from. Under `tree`, `key` is the item, "of the store" in the
/// grove and "of the epoch" in the pages, and `to the key` a reference to
/// it. Returns the grove, and the store with a view of it.
fn apart() -> ([tempfile::TempDir; 3], OnLignin, Store, View) {
    let v = version();
    let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
    let rocks =
        GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
    let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
    let to = ReferencePathType::AbsolutePathReference(vec![b"tree".to_vec(), b"key".to_vec()]);
    let under = [b"tree".to_vec()];
    put(&rocks, &[], b"tree", Element::empty_tree());
    put(&lignin, &[], b"tree", Element::empty_tree());
    put(&rocks, &under, b"key", text("of the epoch"));
    put(&lignin, &under, b"key", text("of the store"));
    put(
        &rocks,
        &under,
        b"to the key",
        Element::new_reference(to.clone()),
    );
    put(&lignin, &under, b"to the key", Element::new_reference(to));
    let (store, view) = store_of(&rocks, v, dirs[2].path(), true);
    (dirs, lignin, store, view)
}

/// The item under `key` as a proof of it shows it: a proof takes no
/// transaction and is of the latest commit.
fn proved(db: &OnLignin) -> String {
    let v = version();
    let query = PathQuery::new_single_key(vec![b"tree".to_vec()], b"key".to_vec());
    let proof = db.prove_query(&query, None, v).unwrap().expect("a proof");
    let (_, rows) = GroveDb::verify_query(&proof, &query, v).expect("the proof holds");
    match rows.as_slice() {
        [(_, _, Some(element))] => words(element.clone()),
        other => panic!("{other:?}"),
    }
}

/// Which reads are made from a view that is joined. The grove on
/// LigninDB and the store of pages hold another item under one key here
/// ([`apart`]).
#[test]
fn a_view_is_read_by_a_snapshot_of_the_commit_it_holds_and_by_no_other_read() {
    let v = version();
    let (_dirs, lignin, _store, view) = apart();
    let under = [b"tree".to_vec()];

    let engine = lignin.engine();
    // The item by its key, and the items that the keys of the tree lead
    // to, the reference followed: a loop over the rows of a query.
    let read = |transaction: TransactionArg<'_, '_, LigninEngine>| {
        let path: &[&[u8]] = &[b"tree"];
        let item = lignin.get(path, b"key", transaction, v);
        let item = words(item.unwrap().expect("the item"));
        let elements = QueryResultType::QueryElementResultType;
        let rows = lignin.query(
            &whole(&under, true),
            true,
            true,
            true,
            elements,
            transaction,
            v,
        );
        let (rows, _) = rows.unwrap().expect("the rows");
        let rows: Vec<String> = rows.to_elements().into_iter().map(words).collect();
        assert_eq!(rows, [item.clone(), item.clone()]);
        item
    };
    engine.read_with_the_reader(true);
    // Nothing is joined to a new engine.
    assert_eq!(read(None), "of the store");
    assert_eq!(proved(&lignin), "of the store");

    let first = engine.database().version();
    engine.read_from_epoch(Some(EpochView::new(view.clone(), first)));
    // A read with no transaction is one of the latest commit, and so are
    // that of a snapshot which begins now and a proof.
    assert_eq!(read(None), "of the epoch");
    let held = lignin.start_snapshot_read_transaction();
    assert_eq!(read(Some(&held)), "of the epoch");
    assert_eq!(proved(&lignin), "of the epoch");
    // A write transaction reads as before, and so does a scope of it.
    let writing = lignin.start_transaction();
    assert_eq!(read(Some(&writing)), "of the store");
    let scope = engine.open_write_scope(&writing).expect("a scope");
    let through = LigninEngine::scope_transaction(&scope);
    assert_eq!(read(Some(through)), "of the store");
    (engine.rollback_write_scope(scope)).expect("the scope is given up");
    drop(writing);
    // With the reader off, a read goes through Merk, on the engine's own
    // store.
    engine.read_with_the_reader(false);
    assert_eq!(read(None), "of the store");
    assert_eq!(read(Some(&held)), "of the store");
    assert_eq!(proved(&lignin), "of the store");
    engine.read_with_the_reader(true);
    assert_eq!(read(Some(&held)), "of the epoch");

    // After a commit the view holds the commit before the latest: a read
    // of the latest is made from the engine's store, and the snapshot
    // that is held reads the commit of the view as before.
    put(&lignin, &[], b"later", text("later"));
    let second = engine.database().version();
    assert_ne!(second, first);
    assert_eq!(read(None), "of the store");
    assert_eq!(read(Some(&held)), "of the epoch");
    assert_eq!(proved(&lignin), "of the store");
    // A view that holds the latest commit.
    engine.read_from_epoch(Some(EpochView::new(view, second)));
    assert_eq!(read(None), "of the epoch");
    assert_eq!(read(Some(&held)), "of the store");
    assert_eq!(proved(&lignin), "of the epoch");
    // The view is taken away.
    engine.read_from_epoch(None);
    assert_eq!(read(None), "of the store");
    assert_eq!(read(Some(&held)), "of the store");
    assert_eq!(proved(&lignin), "of the store");
}

/// The other kind of snapshot. An engine on the writer that keeps
/// nothing reads its committed state by key, through its layer over the
/// pages: a snapshot of it is none of the pages, and is given no view
/// that is joined, whichever commit the view says it holds. The same
/// database, opened as it is by default, reads the view.
#[test]
fn a_snapshot_on_the_writer_that_keeps_nothing_is_given_no_joined_view() {
    let v = version();
    let (dirs, lignin, _store, view) = apart();
    let path: &[&[u8]] = &[b"tree"];
    let by_key = |db: &OnLignin, transaction: TransactionArg<'_, '_, LigninEngine>| {
        words(
            db.get(path, b"key", transaction, v)
                .unwrap()
                .expect("the item"),
        )
    };
    // A snapshot of the pages, with the view joined.
    let holds = lignin.engine().database().version();
    lignin.engine().read_with_the_reader(true);
    (lignin.engine()).read_from_epoch(Some(EpochView::new(view.clone(), holds)));
    assert_eq!(by_key(&lignin, None), "of the epoch");
    drop(lignin);

    let engine = LigninEngine::open_keeping_nothing(dirs[1].path(), &lignindb::Options::default());
    let unkept: OnLignin = GroveDb::from_engine(engine.expect("the database opens"));
    let engine = unkept.engine();
    engine.read_with_the_reader(true);
    assert_eq!(engine.database().version(), holds);
    engine.read_from_epoch(Some(EpochView::new(view.clone(), holds)));
    // With no transaction, in a snapshot, and by a proof.
    assert_eq!(by_key(&unkept, None), "of the store");
    let held = unkept.start_snapshot_read_transaction();
    assert_eq!(by_key(&unkept, Some(&held)), "of the store");
    assert_eq!(proved(&unkept), "of the store");
    drop(held);
    // What the writer takes is read, and the item as before.
    put(&unkept, &[b"tree".to_vec()], b"later", text("later"));
    let later = unkept.get(path, b"later", None, v).unwrap();
    assert_eq!(words(later.expect("the item")), "later");
    assert_eq!(by_key(&unkept, None), "of the store");
    let held = unkept.start_snapshot_read_transaction();
    assert_eq!(by_key(&unkept, Some(&held)), "of the store");
}

/// Sets its flag when it goes, also where the test fails on its way.
struct Ended<'f>(&'f AtomicBool);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// A run of reads beside a thread that joins a view and takes it away, as
/// often as it gets to. Each read answers from the view or from the
/// engine's own store. Which of the two is the turn of the threads and is
/// not held, and neither is how a read and a join overlap: the run goes
/// on until 300 rounds of reads are made and the view was joined or taken
/// away a hundred times by then. The two rows of a query can be of both
/// stores, since the query chooses for its rows and the loop that follows
/// a reference for its own reads.
#[test]
fn reads_beside_a_view_that_is_joined_and_taken_away_are_each_of_one_store() {
    let v = version();
    let (_dirs, lignin, _store, view) = apart();
    let under = [b"tree".to_vec()];
    let engine = lignin.engine();
    engine.read_with_the_reader(true);
    let holds = engine.database().version();
    let either = |item: &str| item == "of the store" || item == "of the epoch";
    let done = AtomicBool::new(false);
    let joins = AtomicUsize::new(0);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let joined = joins.load(Ordering::Relaxed).is_multiple_of(2);
                engine.read_from_epoch(joined.then(|| EpochView::new(view.clone(), holds)));
                joins.fetch_add(1, Ordering::Relaxed);
            }
        });
        // The other thread ends with this one, also where a read fails.
        let _ended = Ended(&done);
        let path: &[&[u8]] = &[b"tree"];
        let mut rounds = 0;
        while rounds < 300 || joins.load(Ordering::Relaxed) < 100 {
            let joins = joins.load(Ordering::Relaxed);
            assert!(rounds < 100_000, "{joins} joins in {rounds} rounds");
            rounds += 1;
            let item = lignin.get(path, b"key", None, v);
            let item = words(item.unwrap().expect("the item"));
            assert!(either(&item), "{item}");
            let elements = QueryResultType::QueryElementResultType;
            let rows = lignin.query(&whole(&under, true), true, true, true, elements, None, v);
            let (rows, _) = rows.unwrap().expect("the rows");
            let rows: Vec<String> = rows.to_elements().into_iter().map(words).collect();
            assert!(
                rows.len() == 2 && rows.iter().all(|row| either(row)),
                "{rows:?}"
            );
            assert!(either(&proved(&lignin)));
        }
    });
    engine.read_from_epoch(None);
    assert_eq!(proved(&lignin), "of the store");
}
