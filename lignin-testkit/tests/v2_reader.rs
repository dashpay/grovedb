//! The lower half of the reader on the pages of the new store
//! (`grovedb_merk::store::lignin::reader::Spine`), held to the grove on
//! RocksDB that the pages were made from.
//!
//! The grove is fed to the bulk builder (`lignin_testkit::maker::feed`),
//! into a store in memory, and every Merk of it is then read through the
//! lower half alone: by key, by a walk of its keys in both orders and
//! over parts of them, and from the record of its host. The hashes that
//! the lower half answers with are held to the grove's root hash.

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
};

use grovedb::{Element, Engine, GroveDb, RocksDbEngine};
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
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    flat,
    rows::{Column, Columns, NamespaceEntry, Unhosted},
    Generation,
};
use lignin_store::v2::{
    Epoch, Error as StoreError, Identity, Image, NodePlace, PageNumber, Pages, Pin,
};
use lignin_testkit::maker::feed::feed;
use lignin_tree::maker::{mem::MemStore, BulkParams, FlatBulk};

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
        let (spine, values) = (of_kind(16), of_kind(17));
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
