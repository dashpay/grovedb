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
    time::Instant,
};

use grovedb::{
    engine::lignin::reader::{hosts::GroveNames, ReaderCounts},
    query_result_type::QueryResultType,
    reference_path::ReferencePathType,
    Element, Engine, GroveDb, LigninEngine, PathQuery, Query, QueryItem, RocksDbEngine, SizedQuery,
    TransactionArg,
};
use grovedb_costs::{CostResult, OperationCost};
use grovedb_merk::{
    store::lignin::reader::{
        HashOf, Lower, Record, Span, Spine, SpineNode, Stop, FLAT_RECORDS, NOT_HOSTED, NO_BASE,
        UNLINKED,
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
        spine::{
            Heights, HostedMerk, HostedMerks, Hosting, Link, Node, SpineBuilder, SpinePage, Value,
            DEEPEST, SHORT_FEATURE,
        },
        value::{ValueBuilder, ValuePage},
        FlatBranchBuilder, Generation, PageKind, Slot, PAGE_SIZE,
    },
    Checksum, CommitVersion,
};
use lignin_io::StdVfs;
use lignin_store::v2::{
    Epoch, Error as StoreError, First, Identity, Image, Load, NodePlace, Options, PageNumber,
    Pages, Pin, Places, Store, View, TOP_LEVELS,
};
use lignin_testkit::{
    golden::{
        plan,
        record::TraceSpec,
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

/// What a walk of `span` over the keys of `merk` shows: its rows, the
/// length of Merk's record that each row states, and whether the walk
/// ended by itself.
fn shown<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    path: &[Vec<u8>],
    span: Span<'_>,
) -> (Rows, Vec<usize>, bool) {
    let mut keys = lower.keys(Some(merk), path).expect("a walk begins");
    let (mut seen, mut lengths) = (Vec::new(), Vec::new());
    let ended = lower.values(&mut keys, span, &mut |row| {
        seen.push((row.key.to_vec(), row.value.map(<[u8]>::to_vec)));
        lengths.push(row.record_len);
        Ok(true)
    });
    (seen, lengths, ended.expect("the walk"))
}

/// The rows that a walk of `span` over the keys of `merk` shows, and
/// whether it ended by itself.
fn walked<L: Lower>(
    lower: &mut L,
    merk: &L::Merk,
    path: &[Vec<u8>],
    span: Span<'_>,
) -> (Rows, bool) {
    let (seen, _, ended) = shown(lower, merk, path, span);
    (seen, ended)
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
    // A row states the length of Merk's record of its node as the node's
    // record states it, in each order.
    for ascending in [true, false] {
        let (seen, lengths, _) = shown(lower, merk, path, all(ascending));
        assert_eq!(seen.len(), lengths.len());
        for ((key, value), stated) in seen.iter().zip(lengths) {
            let record = lower.find(merk, path, key).expect("a read by key");
            let record = record.unwrap_or_else(|| panic!("no record under {key:?} at {path:?}"));
            assert_eq!(
                value.as_ref().map(Vec::len),
                Some(record.value_len() as usize)
            );
            let record_len = record.record_len().expect("a length");
            assert_eq!(stated, record_len, "{key:?} at {path:?}");
        }
    }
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
    // The row past the end has no value and states no length.
    let (_, lengths, _) = shown(lower, merk, path, span);
    assert_eq!(lengths.last(), Some(&0));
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
    let mut documents: Vec<Vec<u8>> = (0..400).map(key).collect();
    for (at, name) in documents.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    // Among them a value that is longer than a page, and one whose record
    // of Merk is longer than the two bytes of an entry state: its entry
    // sends a reader to the record for the length.
    for (name, len) in [(&b"long"[..], 9_000), (b"longer", 70_000)] {
        put(&db, &docs, name, item(len, 5));
        documents.push(name.to_vec());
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
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    let counted = Counted::of(&store);
    let mut lower = Spine::new(&counted, fed.flat_root);
    assert!(lower.reads_one_state());
    // Two entries of the store's value pages do not state the length of
    // Merk's record: the value of 70,000 bytes among the documents, and
    // the one of 4,300,000 in the Merk whose rows are read through the
    // spine.
    let mut by_the_record: Vec<Vec<u8>> = (store.numbers())
        .filter(|page| store.page(*page).unwrap()[0] == PageKind::ValueOwn.code())
        .flat_map(|page| {
            let page = ValuePage::from_opened(store.page(page).unwrap()).expect("a value page");
            let entries: Vec<_> = page
                .entries()
                .map(|entry| entry.expect("an entry"))
                .collect();
            entries
        })
        .filter(|entry| entry.merk_len.get().is_none())
        .map(|entry| entry.key.to_vec())
        .collect();
    by_the_record.sort();
    assert_eq!(by_the_record, [b"long-b".to_vec(), b"longer".to_vec()]);

    let base = lower.base().expect("the root Merk");
    let root_keys: Vec<Vec<u8>> = [&b"a"[..], b"b", b"docs", b"few", b"mixed", b"nil", b"sums"]
        .iter()
        .map(|name| name.to_vec())
        .collect();
    hold(&db, &mut lower, &base, &[], &root_keys);

    // Each Merk from the record of its host.
    let hosted = |lower: &mut Spine<'_, Counted<'_>>, name: &[u8]| {
        let host = lower.find(&base, &[] as &[Vec<u8>], name).expect("a read");
        let host = host.expect("the host");
        lower
            .hosted(&host, 0, &[name.to_vec()])
            .expect("the Merk of a host")
    };
    let merk = hosted(&mut lower, b"docs");
    assert!(merk.rows_from_value_pages());
    hold(&db, &mut lower, &merk, &docs, &documents);
    // The rows of that Merk come from its value pages: of the spine a
    // walk asks for the way to its first row and for the way to the one
    // node whose entry does not state the length, and for no record of
    // another row.
    let mut ways = 0;
    for name in [&documents[0], &b"longer".to_vec()] {
        let mut by_key = Spine::new(&counted, fed.flat_root);
        counted.take();
        by_key.find(&merk, &docs, name).expect("a read by key");
        ways += counted.take().len();
    }
    let mut walk = Spine::new(&counted, fed.flat_root);
    let whole = Span {
        from: None,
        to: None,
        ascending: true,
    };
    let (seen, ended) = walked(&mut walk, &merk, &docs, whole);
    assert_eq!((seen.len(), ended), (documents.len(), true));
    let is_spine = |page: &PageNumber| store.page(*page).unwrap()[0] == PageKind::Spine.code();
    let spine = counted.take().iter().filter(|page| is_spine(page)).count();
    let all_spine = store.numbers().filter(|page| is_spine(page)).count();
    assert!(
        spine <= ways && ways < all_spine / 2,
        "{spine}, {ways}, {all_spine}"
    );
    let merk = hosted(&mut lower, b"few");
    assert!(!merk.rows_from_value_pages());
    hold(
        &db,
        &mut lower,
        &merk,
        &few,
        &[b"x".to_vec(), b"y".to_vec(), b"z".to_vec()],
    );
    let merk = hosted(&mut lower, b"mixed");
    assert!(!merk.rows_from_value_pages());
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
/// for, can answer for one page with the image of another, and can say
/// that it is another state of the table.
struct Counted<'s> {
    pages: &'s MemStore,
    asked: RefCell<Vec<PageNumber>>,
    shown: Cell<Option<(PageNumber, PageNumber)>>,
    as_of: Cell<Option<Epoch>>,
}

impl<'s> Counted<'s> {
    fn of(pages: &'s MemStore) -> Self {
        Self {
            pages,
            asked: RefCell::default(),
            shown: Cell::default(),
            as_of: Cell::default(),
        }
    }

    /// From now on the pages say that they are of the state `epoch`.
    fn as_of(&self, epoch: Epoch) {
        self.as_of.set(Some(epoch));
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
        self.as_of.get().unwrap_or_else(|| self.pages.epoch())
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
/// for; and a walk of the keys of a Merk through the spine asks for a
/// page where it enters it from another page, in either order. A walk of
/// a Merk whose values all lie in value pages of its own asks for the
/// spine pages on the way to its first row, and then for the value pages
/// of its rows, each once.
#[test]
fn a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    put(&db, &[], b"nearly", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let names: Vec<Vec<u8>> = (0..600).map(key).collect();
    for (at, name) in names.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    // The same values, and one that lies in its record: the rows of this
    // Merk are read through the spine.
    let nearly = [b"nearly".to_vec()];
    let mut others = names.clone();
    for (at, name) in others.iter().enumerate() {
        put(&db, &nearly, name, item(441, at as u8));
    }
    put(&db, &nearly, b"short", item(20, 1));
    others.push(b"short".to_vec());
    let mut store = MemStore::new();
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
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

    // Through the spine: the Merk that holds one value in its record.
    let host = lower.find(&base, &[] as &[Vec<u8>], b"nearly");
    let host = host.expect("a read").expect("the host");
    let through = lower.hosted(&host, 0, &nearly).expect("the Merk of a host");
    assert!(!through.rows_from_value_pages() && merk.rows_from_value_pages());
    counted.take();
    for ascending in [true, false] {
        let span = Span {
            from: None,
            to: None,
            ascending,
        };
        let (seen, ended) = walked(&mut lower, &through, &nearly, span);
        assert_eq!((seen.len(), ended), (others.len(), true));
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

    // From the value pages: the Merk whose values all lie in pages of its
    // own. Each walk is made by a lower half that holds no page, and its
    // spine pages are those of a read of its first key by such a lower
    // half. A walk backward that comes to the Merk's first value page
    // reads the spine once more, for the way to the first key: a page
    // that states no page before it may have one (the value page's V5).
    let is_spine = |page: &PageNumber| store.page(*page).unwrap()[0] == PageKind::Spine.code();
    let way_of = |name: &Vec<u8>, held: Option<PageNumber>| {
        let mut by_key = Spine::new(&counted, fed.flat_root);
        by_key.find(&merk, &docs, name).expect("a read by key");
        let way = counted.take();
        assert!(way.iter().all(is_spine), "{way:?}");
        // A lower half that holds the first page of the way asks for it no
        // more.
        let skip = usize::from(way.first().copied() == held && held.is_some());
        way[skip..].to_vec()
    };
    let pages_of = |from: &Vec<u8>, span: Span<'_>, rows: usize, through: bool| {
        let mut way = way_of(from, None);
        if !span.ascending && through {
            way.extend(way_of(&names[0], way.last().copied()));
        }
        let mut walk = Spine::new(&counted, fed.flat_root);
        let (seen, ended) = walked(&mut walk, &merk, &docs, span);
        assert_eq!((seen.len(), ended), (rows, through), "{span:?}");
        let (spine, values): (Vec<_>, Vec<_>) = counted.take().into_iter().partition(is_spine);
        assert_eq!(spine, way, "{span:?}");
        let own = |page: &PageNumber| store.page(*page).unwrap()[0] == PageKind::ValueOwn.code();
        assert!(values.iter().all(own), "{span:?}: {values:?}");
        let distinct: BTreeSet<_> = values.iter().copied().collect();
        assert_eq!(values.len(), distinct.len(), "{span:?}: {values:?}");
        distinct
    };
    let last = names.len() - 1;
    let whole = |ascending| Span {
        from: None,
        to: None,
        ascending,
    };
    let forward = pages_of(&names[0], whole(true), names.len(), true);
    let back = pages_of(&names[last], whole(false), names.len(), true);
    assert_eq!(forward, back);
    assert!(forward.len() >= names.len() / 9, "{}", forward.len());
    // A hundred rows of it and the row past their end: the value pages
    // that hold them.
    let most = 101 / (names.len() / forward.len()) + 2;
    for (from, to, ascending) in [(100, 199, true), (199, 100, false)] {
        let span = Span {
            from: Some(&names[from]),
            to: Some(&names[to]),
            ascending,
        };
        let part = pages_of(&names[from], span, 101, false);
        assert!(
            part.len() <= most && part.len() >= 101 / 9,
            "{}",
            part.len()
        );
        assert!(part.is_subset(&forward));
    }
}

/// Writes the value page `page` of a Merk's own again, with `before` as
/// its hint at the page before.
fn hinted(store: &mut MemStore, page: PageNumber, before: Option<PageNumber>) {
    let image: Image = *store.get(page).expect("the page").1;
    let read = ValuePage::from_opened(&image).expect("a value page");
    let mut builder = ValueBuilder::own(page, read.next(), before).expect("a builder");
    for entry in read.entries() {
        builder
            .push(&entry.expect("an entry"))
            .expect("the entry has room");
    }
    store.give_up(page).expect("the page leaves the table");
    assert_eq!(store.number().expect("a number"), page);
    let place = store.place().expect("a place");
    let image = builder.finish(place).expect("a page");
    store
        .write(page, place, &image)
        .expect("the page is written");
}

/// A descending walk of a Merk whose values all lie in value pages of its
/// own finds the page before a page where the hint at it does not hold
/// (`v2-value-page.md`, V5): where a page states none; where it names the
/// page before the page before, as after one split; where it names a page
/// of the Merk further back or further on, a page of another kind, or a
/// number that the state has no page of. The rows are those of the grove,
/// and the spine is read where the hint and the next page of the hinted
/// page lead nowhere.
#[test]
fn a_walk_goes_back_through_value_pages_whose_hints_do_not_hold() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let names: Vec<Vec<u8>> = (0..300).map(key).collect();
    for (at, name) in names.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    let mut store = MemStore::new();
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    let rows: Rows = (names.iter())
        .map(|name| (name.clone(), Some(kept(&db, &docs, name))))
        .collect();
    let mut back = rows.clone();
    back.reverse();

    // The Merk's value pages in the order of its keys, as the builder
    // linked them: every hint holds.
    let links = |store: &MemStore, page: PageNumber| {
        let page = ValuePage::from_opened(store.page(page).unwrap()).expect("a value page");
        (page.before(), page.next())
    };
    let own: Vec<PageNumber> = (store.numbers())
        .filter(|page| store.page(*page).unwrap()[0] == PageKind::ValueOwn.code())
        .collect();
    let first = own.iter().find(|page| links(&store, **page).0.is_none());
    let mut chain = vec![*first.expect("a first page")];
    while let Some(next) = links(&store, chain[chain.len() - 1]).1 {
        assert_eq!(links(&store, next).0, chain.last().copied());
        chain.push(next);
    }
    assert_eq!(chain.len(), own.len());
    assert!(chain.len() > 31, "{}", chain.len());

    let spine =
        (store.numbers()).find(|page| store.page(*page).unwrap()[0] == PageKind::Spine.code());
    let none = store.numbers().map(PageNumber::get).max().expect("a page") + 1_000;
    let none = PageNumber::new(none).expect("a number");
    // The page whose hint is changed, the hint, and whether the page
    // before is then found with no read of the spine.
    let hints = [
        (4, None, false),
        (8, Some(chain[6]), true),
        (12, Some(chain[9]), false),
        (16, spine, false),
        (20, Some(none), false),
        (24, Some(chain[30]), false),
    ];
    for (at, before, _) in hints {
        hinted(&mut store, chain[at], before);
    }
    let through_the_spine = hints.iter().filter(|(_, _, found)| !found).count();

    let counted = Counted::of(&store);
    let mut lower = Spine::new(&counted, fed.flat_root);
    let base = lower.base().expect("the root Merk");
    let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
    let host = host.expect("a read").expect("the host");
    let merk = lower.hosted(&host, 0, &docs).expect("the Merk of a host");
    assert!(merk.rows_from_value_pages());
    let whole = |ascending| Span {
        from: None,
        to: None,
        ascending,
    };
    let is_spine = |page: &PageNumber| {
        let image = store.page(*page);
        image.is_ok_and(|image| image[0] == PageKind::Spine.code())
    };

    // Forward no hint is read.
    counted.take();
    assert_eq!(
        walked(&mut lower, &merk, &docs, whole(true)),
        (rows.clone(), true)
    );
    let forward = counted.take().iter().filter(|page| is_spine(page)).count();
    // Backward the spine is read for the way to the last row, and again
    // for each page whose hint leads nowhere.
    assert_eq!(
        walked(&mut lower, &merk, &docs, whole(false)),
        (back.clone(), true)
    );
    let asked = counted.take();
    let backward = asked.iter().filter(|page| is_spine(page)).count();
    assert!(
        backward >= forward.min(1) + through_the_spine,
        "{backward} spine pages back and {forward} forward"
    );
    // The page before the page before was asked for as the hint, and then
    // as the page of its rows.
    let twice = asked.iter().filter(|page| **page == chain[6]).count();
    assert_eq!(twice, 2);

    // A part of the Merk, backward, over every changed hint.
    let (from, to) = (names.len() - 20, 10);
    let span = Span {
        from: Some(&names[from]),
        to: Some(&names[to]),
        ascending: false,
    };
    let mut part = rows[to..=from].to_vec();
    part.reverse();
    part.push((names[to - 1].clone(), None));
    assert_eq!(walked(&mut lower, &merk, &docs, span), (part, false));
}

/// The value pages of the one Merk of `store` that has pages of its own,
/// in the order of its keys, and the keys that each holds.
fn own_pages(store: &MemStore) -> Vec<(PageNumber, Vec<Vec<u8>>)> {
    let read = |page: PageNumber| {
        ValuePage::from_opened(store.page(page).expect("a page")).expect("a value page")
    };
    let own: Vec<PageNumber> = (store.numbers())
        .filter(|page| store.page(*page).unwrap()[0] == PageKind::ValueOwn.code())
        .collect();
    let nexts: BTreeSet<PageNumber> = own.iter().filter_map(|page| read(*page).next()).collect();
    let mut firsts = own.iter().filter(|page| !nexts.contains(page));
    let (Some(first), None) = (firsts.next(), firsts.next()) else {
        panic!("the store holds the value pages of more Merks than one");
    };
    let mut chain = Vec::new();
    let mut at = Some(*first);
    while let Some(page) = at {
        let of_page = read(page);
        let keys = (of_page.entries()).map(|entry| entry.expect("an entry").key.to_vec());
        chain.push((page, keys.collect()));
        at = of_page.next();
    }
    assert_eq!(chain.len(), own.len());
    chain
}

/// One pass of a walk: the keys of the rows from `from` on in the order
/// `ascending`, `most` of them at most, and whether the walk went
/// through.
fn pass<L: Lower>(
    lower: &mut L,
    keys: &mut L::Keys,
    from: &[u8],
    ascending: bool,
    most: usize,
) -> Result<(Vec<Vec<u8>>, bool), Stop> {
    let span = Span {
        from: Some(from),
        to: None,
        ascending,
    };
    let mut seen = Vec::new();
    let through = lower.values(keys, span, &mut |row| {
        seen.push(row.key.to_vec());
        Ok(seen.len() < most)
    })?;
    Ok((seen, through))
}

/// A range that is read in passes, each from the last row of the pass
/// before, goes on in the value pages where that pass ended: the spine is
/// read for the first pass and for no later one, in both orders; also
/// where a pass ends on the last row of a value page, and on the last row
/// of the Merk in its order, behind which nothing is read forward, and
/// backward the spine alone, which says that no page lies before the
/// first. The place is dropped, and the pass begins with the read by key,
/// where the pass begins at another key, where the pages are of another
/// state, and where the page of the place is another image; it holds
/// where the lower half let go of that page and is given the same image
/// again.
#[test]
fn a_range_that_is_read_in_passes_goes_on_where_the_pass_before_ended() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let names: Vec<Vec<u8>> = (0..600).map(key).collect();
    for (at, name) in names.iter().enumerate() {
        put(&db, &docs, name, item(441, at as u8));
    }
    let mut store = MemStore::new();
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    let counted = Counted::of(&store);
    let merk = {
        let mut lower = Spine::new(&counted, fed.flat_root);
        let base = lower.base().expect("the root Merk");
        let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
        let host = host.expect("a read").expect("the host");
        lower.hosted(&host, 0, &docs).expect("the Merk of a host")
    };
    assert!(merk.rows_from_value_pages());
    let spine_asked = || {
        let asked = counted.take();
        let spine = |page: &&PageNumber| {
            let image = store.page(**page);
            image.is_ok_and(|image| image[0] == PageKind::Spine.code())
        };
        asked.iter().filter(spine).count()
    };
    // The rows from the row at `at` on, `rows` of them at most.
    let rows_from = |at: usize, ascending: bool, rows: usize| -> Vec<Vec<u8>> {
        (0..rows)
            .filter_map(|step| match ascending {
                true => names.get(at + step),
                false => at.checked_sub(step).map(|at| &names[at]),
            })
            .cloned()
            .collect()
    };

    // Passes of 8, 32 and 128 rows, as a range reads them.
    for ascending in [true, false] {
        let mut lower = Spine::new(&counted, fed.flat_root);
        let mut keys = lower.keys(Some(&merk), &docs).expect("a walk begins");
        let mut at = if ascending { 100 } else { 400 };
        for (number, most) in [8, 32, 128].into_iter().enumerate() {
            counted.take();
            // The pass shows the row it begins at, and `most` behind it.
            let read = pass(&mut lower, &mut keys, &names[at], ascending, most + 1);
            let expected = (rows_from(at, ascending, most + 1), false);
            assert_eq!(read.expect("a pass"), expected, "pass {number}");
            let spine = spine_asked();
            assert_eq!(
                spine == 0,
                number > 0,
                "pass {number}, ascending: {ascending}: {spine} spine pages"
            );
            at = if ascending { at + most } else { at - most };
        }
    }

    // A pass that ends on the last row of a value page in its order, and
    // on the last row of the Merk.
    let chain = own_pages(&store);
    let middle = &chain[chain.len() / 2].1;
    let index_of = |name: &Vec<u8>| names.binary_search(name).expect("a key of the Merk");
    let ends = [
        (index_of(middle.last().expect("an entry")), true),
        (index_of(middle.first().expect("an entry")), false),
        (names.len() - 1, true),
        (0, false),
    ];
    for (end, ascending) in ends {
        let mut lower = Spine::new(&counted, fed.flat_root);
        let mut keys = lower.keys(Some(&merk), &docs).expect("a walk begins");
        let begin = if ascending { end - 5 } else { end + 5 };
        let read = pass(&mut lower, &mut keys, &names[begin], ascending, 6);
        let (seen, through) = read.expect("a pass");
        assert_eq!((seen.last(), through), (Some(&names[end]), false));
        counted.take();
        let read = pass(&mut lower, &mut keys, &names[end], ascending, 4);
        let behind = rows_from(end, ascending, 4);
        let ended = behind.len() < 4;
        assert_eq!(ended, end == 0 || end == names.len() - 1);
        assert_eq!(read.expect("a pass"), (behind, ended), "{end}, {ascending}");
        // Behind the last row of the Merk nothing is read. Before its
        // first row the spine says that no page lies before the first.
        let spine = spine_asked();
        assert_eq!(
            spine > 0,
            end == 0,
            "{end}, {ascending}: {spine} spine pages"
        );
    }

    // The place is dropped where the pass begins at another key than the
    // pass before ended at.
    let mut lower = Spine::new(&counted, fed.flat_root);
    let mut keys = lower.keys(Some(&merk), &docs).expect("a walk begins");
    pass(&mut lower, &mut keys, &names[100], true, 9).expect("a pass");
    counted.take();
    let read = pass(&mut lower, &mut keys, &names[300], true, 9);
    assert_eq!(read.expect("a pass"), (rows_from(300, true, 9), false));
    assert!(spine_asked() > 0);
    // It holds where the lower half let go of the value page, for the
    // value of another node, and is given the same image again: the pass
    // asks for that page and for no page of the spine.
    let other = lower.find(&merk, &docs, &names[500]).expect("a read");
    lower
        .value(&merk, &other.expect("the record"))
        .expect("a value");
    counted.take();
    let read = pass(&mut lower, &mut keys, &names[308], true, 9);
    assert_eq!(read.expect("a pass"), (rows_from(308, true, 9), false));
    assert_eq!(spine_asked(), 0);
    // It is dropped where the pages are of another state of the table.
    let later = counted.epoch().next().expect("an epoch");
    counted.as_of(later);
    let read = pass(&mut lower, &mut keys, &names[316], true, 9);
    assert_eq!(read.expect("a pass"), (rows_from(316, true, 9), false));
    assert!(spine_asked() > 0);
    // And where the page of the place is another image: the store
    // answers for it with another value page of the Merk, once the lower
    // half let go of it. The pass begins with the read by key, which
    // comes to the page that the record names and finds no value of the
    // node in it, as a walk that is begun anew does.
    let holds = |name: &Vec<u8>| {
        let page = chain.iter().find(|(_, keys)| keys.contains(name));
        page.expect("a page of the key").0
    };
    let (place, another) = (holds(&names[324]), holds(&names[40]));
    assert_ne!(place, another);
    let other = lower.find(&merk, &docs, &names[500]).expect("a read");
    lower
        .value(&merk, &other.expect("the record"))
        .expect("a value");
    counted.show(place, another);
    counted.take();
    let read = pass(&mut lower, &mut keys, &names[324], true, 9);
    assert!(matches!(read, Err(Stop::Failed(_))), "{read:?}");
    assert!(spine_asked() > 0);
    let mut anew = Spine::new(&counted, fed.flat_root);
    let mut keys = anew.keys(Some(&merk), &docs).expect("a walk begins");
    let read = pass(&mut anew, &mut keys, &names[324], true, 9);
    assert!(matches!(read, Err(Stop::Failed(_))), "{read:?}");
}

/// A grove with nothing in it has a root Merk with no node, which is
/// read as one: no record under a key, and no key in a walk. A store
/// whose flat tree names no root Merk is left to Merk's path, by the rule
/// that today's lower half has for it.
#[test]
fn a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on() {
    let (_dir, db) = empty();
    let mut store = MemStore::new();
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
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
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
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

/// Writes the value page `page` of `store` again with the entry under
/// `key` put under `renamed`, and answers the length of Merk's record
/// that the entry states.
fn put_under(store: &mut MemStore, page: PageNumber, key: &[u8], renamed: &[u8]) -> Option<u64> {
    let image: Image = *store.get(page).expect("the page").1;
    let read = ValuePage::from_opened(&image).expect("a value page");
    let mut builder = ValueBuilder::own(page, read.next(), read.before()).expect("a builder");
    let mut stated = None;
    for entry in read.entries() {
        let mut entry = entry.expect("an entry");
        if entry.key == key {
            stated = entry.merk_len.get();
            entry.key = renamed;
        }
        builder.push(&entry).expect("the entry has room");
    }
    store.give_up(page).expect("the page leaves the table");
    assert_eq!(store.number().expect("a number"), page);
    let place = store.place().expect("a place");
    let image = builder.finish(place).expect("a page");
    store
        .write(page, place, &image)
        .expect("the page is written");
    stated
}

/// The spine page of `store` that holds the record under the key `host`.
fn page_of_host(store: &MemStore, host: &[u8]) -> PageNumber {
    (store.numbers())
        .filter(|page| store.page(*page).expect("a page")[0] == PageKind::Spine.code())
        .find(|page| {
            let image = store.page(*page).expect("a page");
            let page = SpinePage::from_opened(image).expect("a spine page");
            let mut nodes = page.nodes();
            nodes.any(|node| node.expect("a node").1.key == host)
        })
        .expect("the page of the host's record")
}

/// Writes the spine page of `store` that holds the record under `host`
/// again, with what the record says of the Merk it hosts changed by
/// `change`.
fn host_says(store: &mut MemStore, host: &[u8], change: impl Fn(&mut HostedMerk)) {
    let page = page_of_host(store, host);
    let image: Image = *store.get(page).expect("the page").1;
    let read = SpinePage::from_opened(&image).expect("a spine page");
    let mut builder = SpineBuilder::new(page);
    let mut said = false;
    for node in read.nodes() {
        let (slot, mut node) = node.expect("a node");
        let merks;
        if node.key == host {
            let Hosting::Merks(hosted) = node.hosting else {
                panic!("the node hosts no Merk");
            };
            let mut merk = hosted.get(0).expect("a Merk");
            change(&mut merk);
            merks = [merk];
            node.hosting = Hosting::Merks(HostedMerks::new(&merks).expect("one Merk"));
            said = true;
        }
        builder.push(slot, &node).expect("the node has room");
    }
    assert!(said, "no record under the host's key");
    store.give_up(page).expect("the page leaves the table");
    assert_eq!(store.number().expect("a number"), page);
    let place = store.place().expect("a place");
    let image = builder.finish(place).expect("a page");
    store
        .write(page, place, &image)
        .expect("the page is written");
}

/// What a walk of the whole Merk under `name` in the root Merk answers,
/// in one order: how many rows it showed and whether it ended by itself.
/// The Merk is one whose rows are read from its value pages.
fn all_rows(
    pages: &Counted<'_>,
    flat_root: Option<PageNumber>,
    name: &[u8],
    ascending: bool,
) -> Result<(usize, bool), Stop> {
    let path = [name.to_vec()];
    let mut lower = Spine::new(pages, flat_root);
    let base = lower.base().expect("the root Merk");
    let host = lower.find(&base, &[] as &[Vec<u8>], name);
    let host = host.expect("a read").expect("the host");
    let merk = lower.hosted(&host, 0, &path).expect("the Merk of a host");
    assert!(merk.rows_from_value_pages());
    let mut keys = lower.keys(Some(&merk), &path).expect("a walk begins");
    let span = Span {
        from: None,
        to: None,
        ascending,
    };
    let mut rows = 0;
    let ended = lower.values(&mut keys, span, &mut |_| {
        rows += 1;
        Ok(true)
    });
    ended.map(|ended| (rows, ended))
}

/// Holds that `read` failed with an error that says `words`.
fn failed_with(read: Result<(usize, bool), Stop>, words: &str) {
    match read {
        Err(Stop::Failed(error)) => assert!(error.to_string().contains(words), "{error}"),
        other => panic!("the walk did not fail: {other:?}"),
    }
}

/// A walk from the value pages shows no row and ends by itself where its
/// span holds no node of the Merk. It fails the read, and is not passed
/// on, at what the value pages of a Merk whose values all lie in pages of
/// its own cannot hold: a page that the walk comes to whose first key
/// does not lie behind the last key of the page it left; an entry that
/// states no length under a key that the Merk has no node of; and, where
/// the record of a host says so of a Merk that is none such, a value that
/// lies in its record and a value in a shared page.
#[test]
fn a_walk_from_the_value_pages_fails_at_what_a_merk_of_its_own_pages_cannot_hold() {
    let (_dir, db) = empty();
    put(&db, &[], b"docs", Element::empty_tree());
    put(&db, &[], b"mixed", Element::empty_tree());
    let docs = [b"docs".to_vec()];
    let mixed = [b"mixed".to_vec()];
    for at in 0..80 {
        put(&db, &docs, &key(at), item(441, at as u8));
    }
    put(&db, &docs, b"longest", item(70_000, 3));
    // A Merk of three nodes: the value of the first lies in its record,
    // those of the others in a shared page.
    put(&db, &mixed, b"a", item(40, 1));
    put(&db, &mixed, b"b", item(441, 2));
    put(&db, &mixed, b"c", item(441, 3));
    let mut store = MemStore::new();
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    let chain = own_pages(&store);
    assert!(chain.len() > 3, "{} value pages", chain.len());

    let counted = Counted::of(&store);
    for ascending in [true, false] {
        let read = all_rows(&counted, fed.flat_root, b"docs", ascending);
        assert_eq!(read.expect("a walk"), (81, true));
    }
    // A span with no node of the Merk: behind its last key forward, and
    // before its first key backward.
    {
        let mut lower = Spine::new(&counted, fed.flat_root);
        let base = lower.base().expect("the root Merk");
        let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
        let host = host.expect("a read").expect("the host");
        let merk = lower.hosted(&host, 0, &docs).expect("the Merk of a host");
        let mut keys = lower.keys(Some(&merk), &docs).expect("a walk begins");
        for (from, ascending) in [(&b"zzz"[..], true), (&b"a"[..], false)] {
            let none = pass(&mut lower, &mut keys, from, ascending, 8).expect("a pass");
            assert_eq!(
                none,
                (Vec::new(), true),
                "from {from:?}, ascending {ascending}"
            );
        }
    }

    // The third page of the Merk is answered with the image of the first:
    // the walk comes to it from the second, whose keys lie behind its own.
    counted.show(chain[2].0, chain[0].0);
    let read = all_rows(&counted, fed.flat_root, b"docs", true);
    failed_with(read, "not in the order of its keys");
    drop(counted);

    // The entry of the longest value states no length, so the walk asks
    // the Merk for the node under its key: it is put under a key that the
    // Merk has no node of.
    let (of_longest, _) = (chain.iter())
        .find(|(_, keys)| keys.iter().any(|key| key == b"longest"))
        .expect("the page of the longest value");
    assert_eq!(
        put_under(&mut store, *of_longest, b"longest", b"longest!"),
        None
    );
    let counted = Counted::of(&store);
    let read = all_rows(&counted, fed.flat_root, b"docs", true);
    failed_with(read, "a key that its Merk has no node of");
    drop(counted);

    // The record that hosts the Merk of three nodes is made to say that
    // all its values lie in value pages of its own. Forward the walk
    // begins at the value in its record, backward at one in the shared
    // page.
    host_says(&mut store, b"mixed", |merk| {
        assert!(!merk.own_value_pages);
        merk.own_value_pages = true;
    });
    let counted = Counted::of(&store);
    let read = all_rows(&counted, fed.flat_root, b"mixed", true);
    failed_with(read, "a value lies in its record");
    let read = all_rows(&counted, fed.flat_root, b"mixed", false);
    failed_with(read, "lies in a shared page");
}

/// Writes a Merk that is one way down into `store`, and answers the place
/// of its root: each of its `nodes` nodes hangs from the one before on
/// the right, the keys ascending, and with `round` the last names the
/// first as its child on the right. A link states what hangs under its
/// child, so the link of the root of 257 nodes states 255, the most that
/// a link can state; a longer way states 255 where more hangs there. The
/// records lie 32 to a page.
fn one_way_down(store: &mut MemStore, nodes: usize, round: bool) -> NodePlace {
    const A_PAGE: usize = 32;
    let numbers: Vec<PageNumber> = (0..nodes.div_ceil(A_PAGE))
        .map(|_| store.number().expect("a number"))
        .collect();
    let place_of = |at: usize| {
        let slot = Slot::new(at % A_PAGE).expect("a slot");
        NodePlace::new(numbers[at / A_PAGE], slot)
    };
    let keys: Vec<Vec<u8>> = (0..nodes as u32).map(key).collect();
    let value = item(8, 1)
        .serialize(version())
        .expect("an item has its bytes");
    let hash = [7; 32];
    for (page, number) in numbers.iter().enumerate() {
        let mut builder = SpineBuilder::new(*number);
        for at in (page * A_PAGE..nodes).take(A_PAGE) {
            let below = match (at + 1 == nodes, round) {
                (false, _) => Some(at + 1),
                (true, true) => Some(0),
                (true, false) => None,
            };
            // What hangs under the right side of the child: the nodes
            // below it on the way, and nothing true where the way goes
            // round.
            let under = u8::try_from(nodes.saturating_sub(at + 2)).unwrap_or(u8::MAX);
            let right = below.map(|below| Link {
                child: place_of(below),
                heights: Heights {
                    left: 0,
                    right: under,
                },
                key_len: keys[below].len() as u8,
                hash: &hash,
                aggregate: SHORT_FEATURE,
            });
            let node = Node {
                identity: Identity::new((1 << 32) + at as u64).expect("an identity"),
                key: &keys[at],
                left: None,
                right,
                feature: SHORT_FEATURE,
                value_hash: None,
                hosting: Hosting::Nothing,
                value: Value::Inline(&value),
            };
            let slot = Slot::new(at % A_PAGE).expect("a slot");
            builder.push(slot, &node).expect("the record has room");
        }
        let place = store.place().expect("a place");
        let image = builder.finish(place).expect("a page");
        store
            .write(*number, place, &image)
            .expect("the page is written");
    }
    place_of(0)
}

/// Writes a record into `store` that names its own slot as its child on
/// the right, and answers its place. No builder of a page writes such a
/// record: the image is the one of a record that names the slot beside
/// it, with the one byte changed that says which slot, and its checksum
/// made again.
fn names_itself(store: &mut MemStore) -> NodePlace {
    let number = store.number().expect("a number");
    let place = store.place().expect("a place");
    let slot = |at: usize| Slot::new(at).expect("a slot");
    let keys = [key(0), key(1), key(2)];
    let value = item(8, 1)
        .serialize(version())
        .expect("an item has its bytes");
    let hash = [7; 32];
    let naming = |named: usize| {
        let mut builder = SpineBuilder::new(number);
        for (at, key) in keys.iter().enumerate() {
            let right = (at == 0).then(|| Link {
                child: NodePlace::new(number, slot(named)),
                heights: Heights { left: 0, right: 0 },
                key_len: key.len() as u8,
                hash: &hash,
                aggregate: SHORT_FEATURE,
            });
            let node = Node {
                identity: Identity::new((2 << 32) + at as u64).expect("an identity"),
                key,
                left: None,
                right,
                feature: SHORT_FEATURE,
                value_hash: None,
                hosting: Hosting::Nothing,
                value: Value::Inline(&value),
            };
            builder.push(slot(at), &node).expect("the record has room");
        }
        builder.finish(place).expect("a page")
    };
    let (mut image, other) = (naming(1), naming(2));
    let body = PAGE_SIZE - 4;
    let differ: Vec<usize> = (0..body).filter(|&at| image[at] != other[at]).collect();
    let [at] = differ[..] else {
        panic!("the slot that a link names is one byte: {differ:?}");
    };
    image[at] = slot(0).encode();
    let checksum = Checksum::of(&[&place.encode(), &image[..body]]);
    image[body..].copy_from_slice(&checksum.encode());
    store
        .write(number, place, &image)
        .expect("the page is written");
    NodePlace::new(number, slot(0))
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

/// What the lower half answers on a Merk that is one way down
/// ([`one_way_down`]), which the element under `deep` of `store` is made
/// to host, on a thread with the stack of an ordinary thread: a read by
/// a key behind every key, the walk of the whole Merk in each order, each
/// as it prints, and the bytes of stack between the call of a walk and
/// its lowest row. With `of_its_own` the host's record says that the
/// values of the Merk lie in value pages of its own, so that a walk
/// searches its first row.
fn down_the_way(
    store: &MemStore,
    flat_root: Option<PageNumber>,
    nodes: usize,
    of_its_own: bool,
) -> ([String; 3], usize) {
    let walked = || {
        let top = 0;
        let path = [b"deep".to_vec()];
        let mut lower = Spine::new(store, flat_root);
        let base = lower.base().expect("the root Merk");
        let host = lower.find(&base, &[] as &[Vec<u8>], b"deep");
        let host = host.expect("a read").expect("the host");
        let merk = lower.hosted(&host, 0, &path).expect("the Merk of a host");
        assert_eq!(merk.rows_from_value_pages(), of_its_own);
        let shown = |read: Result<String, Stop>| match read {
            Ok(answer) => answer,
            Err(Stop::Failed(error)) => format!("failed: {error}"),
            Err(Stop::Passed(rule)) => format!("passed on: {rule}"),
        };
        let behind = key(nodes as u32);
        let found = lower.find(&merk, &path, &behind);
        let by_key = shown(found.map(|found| format!("found: {}", found.is_some())));
        let mut lowest = on_the_stack(&top);
        let mut walk = |ascending: bool| {
            let span = Span {
                from: None,
                to: None,
                ascending,
            };
            let mut keys = lower.keys(Some(&merk), &path).expect("a walk begins");
            let mut rows = 0;
            let ended = lower.values(&mut keys, span, &mut |_| {
                let here = 0;
                lowest = lowest.min(on_the_stack(&here));
                rows += 1;
                Ok(true)
            });
            shown(ended.map(|ended| format!("{rows} rows, ended: {ended}")))
        };
        let (forward, backward) = (walk(true), walk(false));
        ([by_key, forward, backward], on_the_stack(&top) - lowest)
    };
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(ORDINARY_STACK);
        let thread = thread.spawn_scoped(scope, walked).expect("a thread");
        thread.join().expect("the walks overflowed no stack")
    })
}

/// No walk of the lower half goes deeper than a Merk can be
/// (`lignin_format::v2::spine::DEEPEST`), and each goes that deep on the
/// stack of an ordinary thread, with room left for its callers. A Merk
/// that is one way down, its last node the 257th on the way, is read by
/// key and walked through the spine in both orders. One of a record more
/// is still read by key,
/// whose way comes to few pages, and its walks fail the read. Where the
/// last node names the first as its child, the links lead in a round:
/// the read by key, the walks through the spine, and the search of a
/// walk's first row all fail the read, whether the round lies in one
/// page or goes through several, and none goes on until the stack is
/// used up. A record that names its own slot, in an image made by hand,
/// fails them alike. A flat tree whose branches name each other fails
/// the read of the root Merk.
#[test]
fn no_walk_goes_deeper_than_a_merk_is_and_links_that_lead_in_a_round_fail_the_read() {
    // Whether a read failed because its way led deeper than a Merk is.
    let too_deep = |answer: &str| {
        answer.starts_with("failed: ")
            && answer.ends_with("the links of a Merk lead deeper than a Merk is")
    };
    let (_dir, db) = empty();
    put(&db, &[], b"deep", Element::empty_tree());
    put(&db, &[b"deep".to_vec()], b"one", item(8, 0));
    let mut fed_to = MemStore::new();
    let fed =
        feed(&db, version(), &mut fed_to, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    // A store whose element `deep` hosts a Merk that is one way down.
    let with = |nodes: usize, round: bool, of_its_own: bool| {
        let mut store = fed_to.clone();
        let root = one_way_down(&mut store, nodes, round);
        host_says(&mut store, b"deep", |merk| {
            merk.root = Some(root);
            merk.own_value_pages = of_its_own;
        });
        store
    };

    let store = with(DEEPEST, false, false);
    let (answers, full) = down_the_way(&store, fed.flat_root, DEEPEST, false);
    let whole = format!("{DEEPEST} rows, ended: true");
    assert_eq!(answers, ["found: false".to_string(), whole.clone(), whole]);
    println!("the walk through the spine: {DEEPEST} records deep on {full} bytes of stack");
    assert!(leaves_room(full), "{full} bytes");
    // Whether a walk that failed went as deep as that one and no deeper:
    // to within the frames of two records.
    let as_deep = |stack: usize| stack.abs_diff(full) <= 2 * full / DEEPEST;

    let store = with(DEEPEST + 1, false, false);
    let (answers, stack) = down_the_way(&store, fed.flat_root, DEEPEST + 1, false);
    let [by_key, forward, backward] = &answers;
    assert_eq!(by_key, "found: false");
    assert!(too_deep(forward) && too_deep(backward), "{answers:?}");
    assert!(as_deep(stack), "{stack} bytes for {full}");

    // A round of two nodes lies in one page, one of forty in two, and
    // one of 257 in nine.
    for nodes in [2, 40, DEEPEST] {
        let within_a_page = nodes <= 32;
        let store = with(nodes, true, false);
        let (answers, stack) = down_the_way(&store, fed.flat_root, nodes, false);
        let [by_key, forward, backward] = &answers;
        match within_a_page {
            true => assert!(
                by_key.contains("lead back to a record already passed"),
                "{by_key}"
            ),
            false => assert!(too_deep(by_key), "{nodes} nodes: {by_key}"),
        }
        assert!(
            too_deep(forward) && too_deep(backward),
            "{nodes} nodes: {answers:?}"
        );
        assert!(
            as_deep(stack),
            "a round of {nodes}: {stack} bytes for {full}"
        );

        // The search of a walk's first row, which a walk from the value
        // pages makes: backward it goes to the right for ever.
        let store = with(nodes, true, true);
        let (answers, _) = down_the_way(&store, fed.flat_root, nodes, true);
        let backward = &answers[2];
        match within_a_page {
            true => assert!(
                backward.contains("the links of a spine page go round"),
                "{backward}"
            ),
            false => assert!(too_deep(backward), "{nodes} nodes: {backward}"),
        }
    }

    // A record that names its own slot is the round of one record. No
    // builder of a page writes it: it lies in an image made by hand.
    let mut store = fed_to.clone();
    let root = names_itself(&mut store);
    host_says(&mut store, b"deep", |merk| {
        merk.root = Some(root);
        merk.own_value_pages = false;
    });
    let (answers, stack) = down_the_way(&store, fed.flat_root, 3, false);
    let [by_key, forward, backward] = &answers;
    assert!(
        by_key.contains("lead back to a record already passed"),
        "{by_key}"
    );
    assert!(too_deep(forward) && too_deep(backward), "{answers:?}");
    assert!(as_deep(stack), "{stack} bytes for {full}");
    // The search of a walk's first row over the same record. Forward it
    // ends at the record, whose value is none of a value page.
    host_says(&mut store, b"deep", |merk| merk.own_value_pages = true);
    let (answers, _) = down_the_way(&store, fed.flat_root, 3, true);
    let [_, forward, backward] = &answers;
    assert!(forward.contains("a value lies in its record"), "{forward}");
    assert!(
        backward.contains("the links of a spine page go round"),
        "{backward}"
    );

    // Two branches of the flat tree, each the child of the other.
    let mut store = MemStore::new();
    let numbers = [(); 2].map(|()| store.number().expect("a number"));
    for (at, level) in [(0, 2), (1, 1)] {
        let (own, other) = (numbers[at], numbers[1 - at]);
        let mut branch = FlatBranchBuilder::new(own, level, &[], other).expect("a branch");
        branch.push(&[0x80], other).expect("a separator");
        let place = store.place().expect("a place");
        let image = branch.finish(place).expect("a page");
        store
            .write(own, place, &image)
            .expect("the page is written");
    }
    let mut lower = Spine::new(&store, Some(numbers[0]));
    match lower.base() {
        Err(Stop::Failed(error)) => assert!(
            (error.to_string()).contains("is not below the branch that names it"),
            "{error}"
        ),
        other => panic!("the root Merk of a flat tree that goes round: {other:?}"),
    }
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
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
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
    let fed =
        feed(&db, version(), &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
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
/// its prefix lies on. A root tree that keeps flat records.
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
        let ended = lower.values(&mut keys, all, &mut |_| panic!("a row of nothing"));
        assert!(ended.expect("the walk"));
        // No namespace of this store has a record: none lies beside.
        for back in [false, true] {
            let mut own = || Ok(build_prefix(other.as_slice().into()).value);
            let beside = lower.beside(&mut keys, back, 1, &mut own, &mut GroveNames);
            assert_eq!(beside.expect("a count"), 0);
        }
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

/// One trace of the corpus: its grove version, its name and what gives
/// its operations.
struct Trace {
    version: &'static GroveVersion,
    name: String,
    spec: TraceSpec,
}

fn corpus() -> Vec<Trace> {
    let planned = GROVE_VERSIONS.iter().flat_map(plan::standard);
    let traces = planned.map(|planned| Trace {
        version: planned.spec.grove_version,
        name: planned.spec.name.clone(),
        spec: planned.spec,
    });
    traces.collect()
}

/// The operations of a trace: those of its streams, one stream behind
/// the other, each from the seed of the trace.
fn ops_of(trace: &Trace) -> Vec<Op> {
    let spec = &trace.spec;
    (spec.segments.iter())
        .flat_map(|segment| segment.source.ops(spec.seed).collect::<Vec<_>>())
        .collect()
}

/// The operations of each trace, in the order of the traces, made by
/// `workers` threads, and the milliseconds that those spent on them.
fn made_by(traces: &[Trace], workers: usize) -> (Vec<Vec<Op>>, u64) {
    let next = AtomicUsize::new(0);
    let made = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(trace) = traces.get(at) else {
                    break;
                };
                let mut clock = Instant::now();
                let ops = ops_of(trace);
                let spent = lap(&mut clock);
                made.lock()
                    .expect("no worker panics")
                    .push((at, ops, spent));
            });
        }
    });
    let mut made = made.into_inner().expect("no worker panics");
    made.sort_by_key(|(at, ..)| *at);
    assert!((made.iter().map(|(at, ..)| *at)).eq(0..traces.len()));
    let spent = made.iter().map(|(.., spent)| *spent).sum();
    (made.into_iter().map(|(_, ops, _)| ops).collect(), spent)
}

/// Applies the operations of a trace to `db`, one transaction a block.
/// What an operation answers is no matter here: the two groves that take
/// a trace are held to one root hash afterwards.
fn applied<E: StreamEngine>(db: &GroveDb<E>, version: &GroveVersion, ops: &[Op]) {
    let mut transactions = Transactions::new(db);
    for op in ops {
        drop(transactions.apply(op, version));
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
    // A fringe of four prefixes an end: a count beside a subtree is
    // answered from the rows that the making wrote, and past them from
    // the records.
    let fed = feed(db, version, &mut making, params, 90, Some(4)).expect("the grove is fed");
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

/// The milliseconds that the threads of the traces spent, by what they
/// did: what the time of the test is made of.
#[derive(Debug, Default, Clone, Copy)]
struct Spent {
    /// The operations of every trace made, before any is applied.
    ops: u64,
    /// The grove on RocksDB made of them, and the one on LigninDB.
    on_rocksdb: u64,
    on_lignindb: u64,
    /// The store of pages made of the grove on RocksDB, and opened.
    store: u64,
    /// The reads through Merk's path, and those through the reader.
    through_merk: u64,
    on_the_epoch: u64,
}

fn lap(since: &mut Instant) -> u64 {
    let spent = since.elapsed().as_millis() as u64;
    *since = Instant::now();
    spent
}

/// What the reads of one trace came to.
#[derive(Debug, Default)]
struct Came {
    /// The operations of the trace, which each of its two groves took.
    ops: u64,
    reads: u64,
    proofs: u64,
    /// What the reader counted while the view of the new store was
    /// joined.
    reader: ReaderCounts,
    /// The images that its reads brought in from the files of that store.
    brought_in: u64,
    spent: Spent,
}

/// Applies `ops`, the operations of the trace, to a grove on RocksDB and
/// to one on LigninDB, makes a store of pages of the first, and makes
/// every read of the trace on the second: through Merk's path, and
/// through the reader with a view of that store joined.
fn compared(trace: &Trace, ops: &[Op], keep_top: bool) -> Came {
    let version = trace.version;
    let mut spent = Spent::default();
    let mut clock = Instant::now();
    let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
    let rocks =
        GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
    let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
    applied(&rocks, version, ops);
    spent.on_rocksdb = lap(&mut clock);
    applied(&lignin, version, ops);
    spent.on_lignindb = lap(&mut clock);
    assert_eq!(
        root_of(&lignin, version),
        root_of(&rocks, version),
        "the two groves hold one state"
    );
    let (store, view) = store_of(&rocks, version, dirs[2].path(), keep_top);
    drop(rocks);
    spent.store = lap(&mut clock);
    let at_open = store.stats().brought_in;
    let engine = lignin.engine();
    let reads = reads_of(ops);

    engine.read_with_the_reader(false);
    let through_merk = answered(&lignin, version, &reads);
    spent.through_merk = lap(&mut clock);
    engine.read_with_the_reader(true);
    let holds = engine.database().version();
    engine.read_from_epoch(Some(EpochView::new(view, holds)));
    let before = engine.reader_counts();
    let on_the_epoch = answered(&lignin, version, &reads);
    let reader = since(engine, &before);
    engine.read_from_epoch(None);
    spent.on_the_epoch = lap(&mut clock);

    for (at, (read, _)) in reads.iter().enumerate() {
        assert_eq!(
            on_the_epoch[at], through_merk[at],
            "read {at}, with no transaction, in a snapshot and with its proof: {read:?}"
        );
    }
    let proofs = reads.iter().filter(|(_, proved)| *proved);
    Came {
        ops: ops.len() as u64,
        reads: reads.len() as u64,
        proofs: proofs.count() as u64,
        reader,
        brought_in: store.stats().brought_in - at_open,
        spent,
    }
}

#[test]
fn the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk() {
    let traces = corpus();
    assert!(traces.len() >= GROVE_VERSIONS.len());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    // The workers make the operations of every trace first, which takes
    // them seconds, and then take the traces of the most operations
    // first. The groves of a trace that applies every workload take many
    // times as long to make and to read as any other's, and those of a
    // few workloads several times as long as the rest: begun in its
    // turn, such a trace would end long after the others, on one core.
    // The index of a trace, which says whether its view keeps the top,
    // stays the one of the plan.
    let (made, making) = made_by(&traces, workers);
    let mut order: Vec<usize> = (0..traces.len()).collect();
    order.sort_by_key(|at| std::cmp::Reverse(made[*at].len()));
    let next = AtomicUsize::new(0);
    let ended = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let turn = next.fetch_add(1, Ordering::Relaxed);
                let Some(&at) = order.get(turn) else {
                    break;
                };
                let (trace, ops) = (&traces[at], &made[at]);
                let came = std::thread::scope(|inner| {
                    std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(inner, || compared(trace, ops, at.is_multiple_of(2)))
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
    let mut ended = ended.into_inner().expect("no worker panics");
    // Each trace of the plan was taken once, in whatever order.
    ended.sort_by_key(|(at, _)| *at);
    assert!(
        (ended.iter().map(|(at, _)| *at)).eq(0..traces.len()),
        "{} traces ended, of {}",
        ended.len(),
        traces.len()
    );
    let mut all = Came::default();
    all.spent.ops = making;
    let mut versions = BTreeSet::new();
    let mut seeds = BTreeSet::new();
    let mut read_nothing_of_the_store = Vec::new();
    for (at, came) in ended {
        let name = &traces[at].name;
        let version = traces[at].version.protocol_version;
        let came = came.unwrap_or_else(|what| panic!("{name} on grove version {version}: {what}"));
        seeds.insert(traces[at].spec.seed);
        if came.reader.served > 0 {
            versions.insert(version);
            if came.brought_in == 0 {
                read_nothing_of_the_store.push(format!("{name} on grove version {version}"));
            }
        }
        all.ops += came.ops;
        all.reads += came.reads;
        all.proofs += came.proofs;
        add(&mut all.reader, &came.reader);
        all.brought_in += came.brought_in;
        all.spent.on_rocksdb += came.spent.on_rocksdb;
        all.spent.on_lignindb += came.spent.on_lignindb;
        all.spent.store += came.spent.store;
        all.spent.through_merk += came.spent.through_merk;
        all.spent.on_the_epoch += came.spent.on_the_epoch;
    }
    println!(
        "the corpus, {} traces of {} seeds: {all:?}",
        traces.len(),
        seeds.len()
    );
    // A trace whose reads the reader answered with the store joined read
    // pages of that store.
    assert!(
        read_nothing_of_the_store.is_empty(),
        "{read_nothing_of_the_store:?}"
    );
    // The reader answered reads of each kind on the pages of the new
    // store, on every grove version, and passed few of them on. The
    // reads of a cursor that left the keys of its Merk are not among
    // those: the lower half answers what lies beside a subtree.
    assert_eq!(versions.len(), GROVE_VERSIONS.len());
    let reader = &all.reader;
    assert!(all.reads > 10_000 && all.proofs > 1_000, "{all:?}");
    assert!(reader.queries > 1_000 && reader.proofs > 1_000, "{all:?}");
    assert!(
        !(reader.passed.keys()).any(|rule| rule.contains("left the keys of its Merk")),
        "{all:?}"
    );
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

/// A range over a Merk whose values all lie in value pages of its own is
/// answered and charged from the pages of the new store as through Merk,
/// on every grove version: the whole Merk in each order, as stored, with
/// references followed and with its proof, and parts of it under limits
/// and offsets. Its rows are read from the entries of the value pages;
/// among them are values under keys of one byte and of 127, 128 and 255,
/// a value that is longer than a page, one of 60,000 bytes whose entry
/// states the length of Merk's record, and one whose entry does not.
#[test]
fn a_range_of_a_merk_with_value_pages_of_its_own_is_charged_as_through_merk() {
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
        let rocks =
            GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
        let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
        let both = |path: &[&[u8]], key: &[u8], element: Element| {
            let taken = rocks.insert(path, key, element.clone(), None, None, v);
            taken.unwrap().expect("the element is put on RocksDB");
            let taken = lignin.insert(path, key, element, None, None, v);
            taken.unwrap().expect("the element is put on LigninDB");
        };
        both(&[], b"docs", Element::empty_tree());
        let mut names: Vec<Vec<u8>> = (0..60).map(key).collect();
        for (at, name) in names.iter().enumerate() {
            both(&[b"docs"], name, item(200 + 5 * at, at as u8));
        }
        let others: [(Vec<u8>, usize); 7] = [
            (vec![b'a'], 150),
            (vec![b'k'; 127], 300),
            (vec![b'k'; 128], 300),
            (vec![b'z'; 255], 129),
            (b"long".to_vec(), 9_000),
            (b"longer".to_vec(), 60_000),
            (b"longest".to_vec(), 70_000),
        ];
        for (name, len) in others {
            both(&[b"docs"], &name, item(len, 3));
            names.push(name);
        }
        names.sort();
        assert_eq!(root_of(&lignin, v), root_of(&rocks, v));
        let (store, view) = store_of(&rocks, v, dirs[2].path(), number % 2 == 0);
        drop(rocks);

        // The store keeps what the test is of: the rows of the Merk come
        // from its value pages, and one of its entries does not state the
        // length.
        let docs = vec![b"docs".to_vec()];
        let probe = store.view();
        let mut lower = Spine::new(&probe, view.table().head().flat_root);
        let base = lower.base().expect("the root Merk");
        let host = lower.find(&base, &[] as &[Vec<u8>], b"docs");
        let host = host.expect("a read").expect("the host");
        let merk = lower.hosted(&host, 0, &docs).expect("the Merk of a host");
        assert!(merk.rows_from_value_pages());
        drop(lower);
        let by_the_record = (probe.numbers())
            .filter_map(|page| probe.page(page).ok())
            .filter(|pin| pin[0] == PageKind::ValueOwn.code())
            .flat_map(|pin| {
                let page = ValuePage::from_opened(&pin).expect("a value page");
                let entries: Vec<_> = (page.entries())
                    .map(|entry| entry.expect("an entry"))
                    .map(|entry| (entry.key.to_vec(), entry.merk_len.get()))
                    .collect();
                entries
            })
            .filter(|(_, stated)| stated.is_none())
            .map(|(key, _)| key);
        assert_eq!(by_the_record.collect::<Vec<_>>(), [b"longest".to_vec()]);
        drop(probe);

        let engine = lignin.engine();
        let epoch = EpochView::new(view, engine.database().version());
        let before = engine.reader_counts();
        let trios = QueryResultType::QueryPathKeyElementTrioResultType;
        for ascending in [true, false] {
            let what = format!("the documents, ascending: {ascending}");
            alike(&lignin, &epoch, &what, || {
                rows_and_proof(&lignin, &docs, ascending, v)
            });
            let parts = [
                (QueryItem::RangeFrom(key(30)..), Some(10), None),
                (QueryItem::RangeAfter(key(57)..), None, Some(2)),
                (QueryItem::Range(b"k".to_vec()..b"lz".to_vec()), None, None),
                (
                    QueryItem::RangeInclusive(key(3)..=b"longest".to_vec()),
                    Some(70),
                    Some(1),
                ),
                (QueryItem::RangeTo(..b"longer".to_vec()), Some(5), Some(58)),
            ];
            for (item, limit, offset) in parts {
                let what =
                    format!("{item:?} with {limit:?} and {offset:?}, ascending: {ascending}");
                let query = Query::new_single_query_item_with_direction(item, ascending);
                let query = PathQuery::new(docs.clone(), SizedQuery::new(query, limit, offset));
                alike(&lignin, &epoch, &what, || {
                    seen(lignin.query_raw(&query, true, true, true, trios, None, v))
                });
            }
        }
        let counts = since(engine, &before);
        println!(
            "grove version {}: the reader answered {} reads and passed on {}: {:?}",
            number + 1,
            counts.served,
            counts.passed_on(),
            counts.passed,
        );
        assert!(counts.served > 0 && counts.passed_on() == 0, "{counts:?}");
    }
}

/// A descending read of a range whose end lies past the last key of its
/// tree seeks to the end and steps back, from no key. RocksDB's cursor
/// then stands on a record of another subtree, if the line has one
/// behind the tree's own, and comes back to the tree's last key; with no
/// record behind, it stands nowhere and the read answers no row
/// (`flat-store.md`, "A step from no key"). So the read answers the rows
/// of every tree but the one whose prefix is the last of the line.
///
/// On every grove version, each tree of a grove is read so through
/// Merk's path, through the reader on today's pages and through the
/// reader on the pages of the new store, which counts what lies beside
/// the tree by the prefix that the upper half makes of the read's path;
/// the three answer and are charged alike, and the rows are those that
/// RocksDB answers. No read is passed on.
#[test]
fn a_descending_range_from_past_the_last_key_answers_as_rocksdb_s_cursor_steps() {
    let trees: Vec<Vec<u8>> = (0..9).map(|at| format!("tree {at}").into_bytes()).collect();
    let trios = QueryResultType::QueryPathKeyElementTrioResultType;
    for (number, v) in GROVE_VERSIONS.iter().enumerate() {
        let dirs = [(); 3].map(|()| tempfile::tempdir().expect("a directory"));
        let rocks =
            GroveDb::<RocksDbEngine>::open_with_engine(dirs[0].path()).expect("a grove on RocksDB");
        let lignin = OnLignin::open_with_engine(dirs[1].path()).expect("a grove on LigninDB");
        let both = |path: &[&[u8]], key: &[u8], element: Element| {
            let taken = rocks.insert(path, key, element.clone(), None, None, v);
            taken.unwrap().expect("the element is put on RocksDB");
            let taken = lignin.insert(path, key, element, None, None, v);
            taken.unwrap().expect("the element is put on LigninDB");
        };
        for (at, tree) in trees.iter().enumerate() {
            both(&[], tree, Element::empty_tree());
            for name in [b"a", b"b", b"c"] {
                both(&[tree], name, item(20 + at, name[0]));
            }
        }
        assert_eq!(root_of(&lignin, v), root_of(&rocks, v));
        let (_store, view) = store_of(&rocks, v, dirs[2].path(), number % 2 == 0);
        // The tree whose prefix is the last of the data line. The root
        // Merk's prefix is the lowest there is.
        let prefix_of = |tree: &Vec<u8>| build_prefix([tree.clone()].as_slice().into()).value;
        let last = trees.iter().max_by_key(|tree| prefix_of(tree));
        let last = last.expect("a tree");

        let engine = lignin.engine();
        let epoch = EpochView::new(view, engine.database().version());
        let before = engine.reader_counts();
        let rows = |query: &PathQuery, on_rocksdb: bool| {
            let read = match on_rocksdb {
                true => rocks.query_raw(query, true, true, true, trios, None, v),
                false => lignin.query_raw(query, true, true, true, trios, None, v),
            };
            read.unwrap().expect("a query").0.len()
        };
        let past = b"zzz".to_vec();
        for tree in &trees {
            let ranges = [
                QueryItem::RangeTo(..past.clone()),
                QueryItem::Range(b"a".to_vec()..past.clone()),
                QueryItem::RangeAfterTo(b"a".to_vec()..past.clone()),
            ];
            for (range, all) in ranges.into_iter().zip([3, 3, 2]) {
                let what = format!(
                    "{range:?} descending in {:?}",
                    String::from_utf8_lossy(tree)
                );
                let query = Query::new_single_query_item_with_direction(range, false);
                let query = PathQuery::new(vec![tree.clone()], SizedQuery::new(query, None, None));
                alike(&lignin, &epoch, &what, || {
                    seen(lignin.query_raw(&query, true, true, true, trios, None, v))
                });
                // The rows: none in the last tree of the line, and all
                // of the range in every other, as RocksDB answers.
                let expected = match tree == last {
                    true => 0,
                    false => all,
                };
                assert_eq!(rows(&query, true), expected, "on RocksDB: {what}");
                engine.read_from_epoch(Some(epoch.clone()));
                let on_the_epoch = rows(&query, false);
                engine.read_from_epoch(None);
                assert_eq!(
                    on_the_epoch, expected,
                    "on the pages of the new store: {what}"
                );
            }
        }
        let counts = since(engine, &before);
        assert!(counts.served > 0 && counts.passed_on() == 0, "{counts:?}");
    }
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
/// pages that it made: a snapshot of it is none of the engine's own
/// store, and is given no view that is joined, whichever commit the
/// view says it holds. An engine that is opened as it is by default
/// reads the view. The writer is opened over no store, and the grove of
/// [`apart`] is written through it and made pages.
#[test]
fn a_snapshot_on_the_writer_that_keeps_nothing_is_given_no_joined_view() {
    let v = version();
    let (_dirs, lignin, _store, view) = apart();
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

    let fresh = tempfile::tempdir().expect("a directory");
    let engine = LigninEngine::open_keeping_nothing(fresh.path(), &lignindb::Options::default());
    let unkept: OnLignin = GroveDb::from_engine(engine.expect("the database opens"));
    // The size of the groups at which this test's writer hands its
    // commits over by itself: none of its commits reaches it.
    unkept.engine().unkept_hand_over_at(4096);
    let to = ReferencePathType::AbsolutePathReference(vec![b"tree".to_vec(), b"key".to_vec()]);
    put(&unkept, &[], b"tree", Element::empty_tree());
    put(&unkept, &[b"tree".to_vec()], b"key", text("of the store"));
    put(
        &unkept,
        &[b"tree".to_vec()],
        b"to the key",
        Element::new_reference(to),
    );
    let engine = unkept.engine();
    let handed = engine.unkept_hand_over();
    let handed = handed.expect("the engine writes through the writer");
    assert!(handed.expect("a hand-over"), "pages are made of the grove");
    engine.read_with_the_reader(true);
    // The view is joined as one of the commit that the engine's own
    // database stands at: a snapshot of that database would read it.
    let holds = engine.database().version();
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
