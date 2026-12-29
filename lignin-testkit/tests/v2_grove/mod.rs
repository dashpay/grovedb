//! What the tests of the walk over the hosts and of the fringe share
//! (`v2_hosts.rs`, `v2_fringe.rs`): a grove on RocksDB with subtrees of
//! several kinds, the pages that the bulk builder makes of a grove, pages
//! that note what they are asked for, and a reading of the grove on
//! RocksDB that is none of the reader's, with RocksDB's own cursor
//! stepped off the keys of a subtree.

// Each of the two tests uses a part of this.
#![allow(dead_code)]

use std::{cell::RefCell, collections::BTreeMap, ops::Bound};

use grovedb::{
    element::indexed::IndexAxis, engine::lignin::hosted_by_element, Element, GroveDb,
    RocksDbEngine, Transaction,
};
use grovedb_merk::tree::{kv::ValueDefinedCostType, TreeNode};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, RawIterator, Storage, StorageContext};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::rows::Column;
use lignin_store::v2::{Epoch, Error as StoreError, Identity, Image, NodePlace, PageNumber, Pages};
use lignin_testkit::maker::feed::{feed, Fed, ROOT};
use lignin_tree::maker::{check, mem::MemStore, BulkParams, FlatBulk};

type NoCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

/// The nodes of a Merk in the order of their keys: each key with its
/// value.
pub type Nodes = Vec<(Vec<u8>, Vec<u8>)>;

pub fn latest() -> &'static GroveVersion {
    GroveVersion::latest()
}

/// A grove on RocksDB with nothing in it.
pub fn empty() -> (tempfile::TempDir, GroveDb<RocksDbEngine>) {
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<RocksDbEngine>::open_with_engine(dir.path()).expect("a grove on RocksDB");
    (dir, db)
}

pub fn put(db: &GroveDb<RocksDbEngine>, path: &[Vec<u8>], key: &[u8], element: Element) {
    let put = db.insert(path, key, element, None, None, latest());
    put.unwrap().expect("the element is put");
}

pub fn item(salt: usize) -> Element {
    Element::new_item(vec![salt as u8; 8 + salt % 5])
}

pub fn path(segments: &[&[u8]]) -> Vec<Vec<u8>> {
    segments.iter().map(|segment| segment.to_vec()).collect()
}

/// The key of 255 bytes, the longest.
pub fn longest() -> Vec<u8> {
    vec![b'k'; 255]
}

/// A grove with trees four deep, among many items and among few, with a
/// tree of each of several kinds, a tree with no node, a tree that keeps
/// flat records, an indexed tree with three secondaries, a tree under
/// the longest key, and an aux record.
pub fn grove() -> (tempfile::TempDir, GroveDb<RocksDbEngine>) {
    let (dir, db) = empty();
    let v = latest();
    for at in 0..40 {
        put(&db, &[], format!("i-{at:02}").as_bytes(), item(at));
    }
    for name in [&b"deep"[..], b"nil", b"p", b"wide"] {
        put(&db, &[], name, Element::empty_tree());
    }
    put(&db, &[], &longest(), Element::empty_tree());
    put(&db, &path(&[&longest()]), b"in", item(1));
    put(&db, &[], b"sums", Element::empty_sum_tree());
    for at in 1..=5_i64 {
        let name = format!("s-{at}");
        put(
            &db,
            &path(&[b"sums"]),
            name.as_bytes(),
            Element::new_sum_item(at),
        );
    }
    // Trees below trees, each among items.
    let deep = path(&[b"deep"]);
    for at in 0..60 {
        put(&db, &deep, format!("d-{at:02}").as_bytes(), item(at));
    }
    put(&db, &deep, b"count", Element::empty_count_tree());
    put(&db, &path(&[b"deep", b"count"]), b"one", item(3));
    put(&db, &deep, b"mid", Element::empty_tree());
    let mid = path(&[b"deep", b"mid"]);
    for at in 0..10 {
        put(&db, &mid, format!("m-{at}").as_bytes(), item(at));
    }
    put(&db, &mid, b"low", Element::empty_tree());
    put(&db, &mid, b"other", Element::empty_tree());
    put(&db, &path(&[b"deep", b"mid", b"other"]), b"o", item(2));
    let low = path(&[b"deep", b"mid", b"low"]);
    put(&db, &low, b"leaf", Element::empty_tree());
    put(&db, &low, b"none", Element::empty_tree());
    put(&db, &low, b"x", item(4));
    let leaf = path(&[b"deep", b"mid", b"low", b"leaf"]);
    put(&db, &leaf, b"1", item(5));
    put(&db, &leaf, b"2", item(6));
    // Few hosts among many items.
    let wide = path(&[b"wide"]);
    for at in 0..300 {
        let name = format!("w-{at:03}");
        match at % 60 {
            7 => {
                put(&db, &wide, name.as_bytes(), Element::empty_tree());
                put(&db, &path(&[b"wide", name.as_bytes()]), b"in", item(at));
            }
            _ => put(&db, &wide, name.as_bytes(), item(at)),
        }
    }
    // A tree that keeps flat records.
    let p = path(&[b"p"]);
    put(&db, &p, b"flat", Element::empty_mmr_tree());
    for at in 0..6_u8 {
        (db.mmr_tree_append(p.as_slice(), b"flat", vec![at; 24], None, v))
            .unwrap()
            .expect("an append");
    }
    // An indexed tree with three secondaries.
    let axes = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg];
    let axes = axes.into_iter().map(|axis| (axis.tag(), None)).collect();
    let indexed = Element::empty_provable_count_provable_sum_indexed_tree(axes).expect("the axes");
    put(&db, &p, b"idx", indexed);
    let idx = path(&[b"p", b"idx"]);
    for at in 0..12_usize {
        let row = Element::new_item_with_sum_item(vec![at as u8; 4 + at], (at as i64 * 37) % 101);
        let name = format!("row{at:02}");
        let inserted = db.insert_into_provable_count_provable_sum_indexed_tree(
            idx.as_slice(),
            name.as_bytes(),
            row,
            None,
            v,
        );
        inserted.unwrap().expect("a row of the indexed tree");
    }
    (db.put_aux(b"x", &[7; 30], None, None))
        .unwrap()
        .expect("an aux record");
    (dir, db)
}

/// Writes one data record into the store of `db` beside GroveDB, under
/// `prefix`: where no element leads to that prefix, a record that no
/// element leads to.
pub fn beside_the_grove(db: &GroveDb<RocksDbEngine>, prefix: [u8; 32], key: &[u8], value: &[u8]) {
    let storage = db.raw_storage();
    let transaction = storage.start_transaction();
    {
        let context = storage
            .get_immediate_storage_context_by_subtree_prefix(prefix, &transaction)
            .value;
        let written = context.put(key, value, None, None);
        written.unwrap().expect("a raw write");
    }
    let committed = storage.commit_transaction(transaction);
    committed.unwrap().expect("a raw commit");
}

pub fn fed_whole(db: &GroveDb<RocksDbEngine>, version: &GroveVersion) -> (MemStore, Fed) {
    let mut store = MemStore::new();
    let fed = feed(db, version, &mut store, BulkParams::DEFAULT, 90, None);
    (store, fed.expect("the grove is fed"))
}

/// The pages of `db` as the feeder makes them with the rows of a fringe
/// each of whose ends keeps `length` prefixes.
pub fn fed_with_a_fringe(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    length: usize,
) -> (MemStore, Fed) {
    let mut store = MemStore::new();
    let fed = feed(
        db,
        version,
        &mut store,
        BulkParams::DEFAULT,
        90,
        Some(length),
    );
    (store, fed.expect("the grove is fed"))
}

/// The rows of the flat tree of `store` under `root`, with `more` among
/// them, as a flat tree of their own in the same store: its root.
pub fn with_rows(
    store: &mut MemStore,
    root: Option<PageNumber>,
    more: Vec<(Vec<u8>, Vec<u8>)>,
) -> Option<PageNumber> {
    let mut rows: BTreeMap<Vec<u8>, Vec<u8>> = more.into_iter().collect();
    if let Some(root) = root {
        let mut walk = check::Walk::new(&*store);
        let walked = walk.flat(root, &mut |key, value| {
            rows.entry(key.to_vec()).or_insert_with(|| value.to_vec());
        });
        walked.expect("the flat tree is walked");
    }
    let mut bulk = FlatBulk::new(90);
    for (key, value) in &rows {
        (bulk.push(store, key, value)).expect("rows in the order of their keys");
    }
    let (root, _) = bulk.finish(store).expect("a tree");
    root
}

/// How many records lie beyond `prefix` on a line whose prefixes hold
/// `records`, counted up to `limit`: behind it, or with `back` before it.
pub fn by_hand(
    records: &BTreeMap<[u8; 32], u64>,
    prefix: &[u8; 32],
    back: bool,
    limit: usize,
) -> usize {
    let beyond: u64 = match back {
        true => records.range(..*prefix).map(|(_, records)| records).sum(),
        false => {
            let behind = (Bound::Excluded(*prefix), Bound::Unbounded);
            records.range(behind).map(|(_, records)| records).sum()
        }
    };
    usize::try_from(beyond).map_or(limit, |beyond| beyond.min(limit))
}

/// The rows of the fringe in the flat tree of `store` under `root`.
pub fn fringe_rows(store: &MemStore, root: Option<PageNumber>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rows = Vec::new();
    if let Some(root) = root {
        let mut walk = check::Walk::new(store);
        let walked = walk.flat(root, &mut |key, value| {
            if key.first() == Some(&Column::Fringe.code()) {
                rows.push((key.to_vec(), value.to_vec()));
            }
        });
        walked.expect("the flat tree is walked");
    }
    rows
}

/// Asks RocksDB's own cursor of `column` for the subtree under `prefix`
/// by round trips: `ask` is given what says whether the cursor, set at
/// the last key of the subtree, or with `back` at the first, comes back
/// to that key after a number of steps off the subtree's keys and as
/// many back. `None` for a subtree with no record in the column, whose
/// cursor has no key to begin at.
///
/// The cursor is the one that the storage gives a subtree: the iterator
/// of the whole column, which shows a record of another subtree as no
/// record. A cursor that has stepped past the end of its column takes
/// no further step, so it comes back exactly where that many records
/// lie beyond the subtree's keys.
fn round_trips<T>(
    db: &GroveDb<RocksDbEngine>,
    column: Column,
    prefix: [u8; 32],
    back: bool,
    ask: impl FnOnce(&dyn Fn(u64) -> bool) -> T,
) -> Option<T> {
    let transaction = db.start_transaction();
    let storage = db.raw_storage();
    let context = storage
        .get_transactional_storage_context_by_subtree_prefix(prefix, None, &transaction)
        .unwrap();
    let cursor = || {
        let mut cursor = match column {
            Column::Data => context.raw_iter(),
            Column::Aux => context.raw_iter_aux(),
            other => panic!("no cursor of {other:?} is stepped here"),
        };
        match back {
            true => cursor.seek_to_first().unwrap(),
            false => cursor.seek_to_last().unwrap(),
        }
        cursor
    };
    let began_at = cursor().key().unwrap().map(<[u8]>::to_vec)?;
    let comes_back = |steps: u64| {
        let mut cursor = cursor();
        for outwards in [true, false] {
            for _ in 0..steps {
                match outwards == back {
                    true => cursor.prev().unwrap(),
                    false => cursor.next().unwrap(),
                }
            }
        }
        cursor.key().unwrap() == Some(&began_at[..])
    };
    assert!(comes_back(0));
    Some(ask(&comes_back))
}

/// How many records RocksDB's own cursor of `column` passes beyond the
/// keys of the subtree under `prefix` before it comes to the end of the
/// column: behind them, or with `back` before them ([`round_trips`]).
/// The most steps that come back are found by doubling and then by
/// halving.
pub fn stepped(
    db: &GroveDb<RocksDbEngine>,
    column: Column,
    prefix: [u8; 32],
    back: bool,
) -> Option<u64> {
    round_trips(db, column, prefix, back, |comes_back| {
        let (mut most, mut too_many) = (0, 1);
        while comes_back(too_many) {
            most = too_many;
            too_many *= 2;
        }
        while too_many - most > 1 {
            let between = most + (too_many - most) / 2;
            match comes_back(between) {
                true => most = between,
                false => too_many = between,
            }
        }
        most
    })
}

/// Whether RocksDB's own cursor of `column` passes `records` records
/// beyond the keys of the subtree under `prefix`, and no more: it comes
/// back from that many steps, and from one more it does not
/// ([`round_trips`]).
pub fn passes(
    db: &GroveDb<RocksDbEngine>,
    column: Column,
    prefix: [u8; 32],
    back: bool,
    records: u64,
) -> Option<bool> {
    round_trips(db, column, prefix, back, |comes_back| {
        comes_back(records) && !comes_back(records + 1)
    })
}

/// The pages of a store in memory, which note each page that they are
/// asked for.
pub struct Asked<'s> {
    pages: &'s MemStore,
    /// The pages that were asked for, in their order.
    pub asked: RefCell<Vec<PageNumber>>,
}

impl<'s> Asked<'s> {
    pub fn of(pages: &'s MemStore) -> Self {
        Self {
            pages,
            asked: RefCell::default(),
        }
    }
}

impl Pages for Asked<'_> {
    type Pin<'a>
        = &'a Image
    where
        Self: 'a;

    fn epoch(&self) -> Epoch {
        self.pages.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        self.asked.borrow_mut().push(page);
        self.pages.page(page)
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.pages.numbers()
    }
}

/// A subtree as the grove on RocksDB has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtree {
    pub path: Vec<Vec<u8>>,
    pub position: usize,
    pub prefix: [u8; 32],
    pub tree_type: u8,
    pub has_node: bool,
}

/// A grove on RocksDB, as the other reading of what the pages hold.
#[derive(Debug, Default)]
pub struct Grove {
    /// The subtrees, in the order a walk comes to them.
    pub subtrees: Vec<Subtree>,
    /// The nodes of every Merk that the links lead to.
    pub nodes: u64,
    /// Those of each Merk, under its prefix.
    pub merks: BTreeMap<[u8; 32], Nodes>,
    /// How many records RocksDB's cursor of the data column passes under
    /// each prefix that an element leads to and that has one, the root
    /// Merk's among them.
    pub data: BTreeMap<[u8; 32], u64>,
    /// The same of the aux column.
    pub aux: BTreeMap<[u8; 32], u64>,
}

/// The source of a grove while it is read.
struct Source<'a> {
    db: &'a GroveDb<RocksDbEngine>,
    transaction: &'a Transaction<'a, RocksDbEngine>,
    version: &'a GroveVersion,
    grove: Grove,
}

impl Source<'_> {
    /// The nodes of the Merk under `prefix` whose root is under
    /// `root_key`, along its links, in the order of the keys: each key
    /// with its value.
    fn nodes_of(&self, prefix: [u8; 32], root_key: Vec<u8>) -> Nodes {
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, self.transaction)
            .unwrap();
        let fetch = |key: Vec<u8>| {
            let record = context.get(&key).unwrap().expect("a read");
            let record = record.expect("a node under a key that is named");
            TreeNode::decode_raw(&record, key, None::<NoCost>, self.version).expect("a node")
        };
        let (mut nodes, mut stack) = (Vec::new(), Vec::new());
        let mut down = Some(root_key);
        loop {
            while let Some(key) = down.take() {
                let tree = fetch(key);
                down = tree.link(true).map(|link| link.key().to_vec());
                stack.push(tree);
            }
            let Some(tree) = stack.pop() else {
                break;
            };
            nodes.push((tree.key().to_vec(), tree.value_as_slice().to_vec()));
            down = tree.link(false).map(|link| link.key().to_vec());
        }
        nodes
    }

    /// Counts the records that RocksDB's cursors pass under `prefix`.
    fn count(&mut self, prefix: [u8; 32]) {
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, self.transaction)
            .unwrap();
        let lines = [
            (&mut self.grove.data, context.raw_iter()),
            (&mut self.grove.aux, context.raw_iter_aux()),
        ];
        for (line, mut cursor) in lines {
            cursor.seek_to_first().unwrap();
            let mut records = 0;
            while cursor.valid().unwrap() {
                records += 1;
                cursor.next().unwrap();
            }
            if records > 0 {
                line.insert(prefix, records);
            }
        }
    }

    /// Reads the Merk at `path` and every subtree below it.
    fn merk(&mut self, prefix: [u8; 32], root_key: Vec<u8>, path: &mut Vec<Vec<u8>>) {
        let nodes = self.nodes_of(prefix, root_key);
        self.grove.nodes += nodes.len() as u64;
        self.grove.merks.insert(prefix, nodes.clone());
        for (key, value) in nodes {
            path.push(key);
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let hosted = hosted_by_element(&value, own).expect("an element");
            let mut down = Vec::new();
            for (position, below) in hosted.into_iter().enumerate() {
                // A tree of flat records has no Merk, and a Merk whose
                // element names no root has no node.
                let root_key = match below.tree_type.uses_non_merk_data_storage() {
                    true => None,
                    false => below.root_key,
                };
                self.count(below.prefix);
                self.grove.subtrees.push(Subtree {
                    path: path.clone(),
                    position,
                    prefix: below.prefix,
                    tree_type: below.tree_type.discriminant(),
                    has_node: root_key.is_some(),
                });
                down.extend(root_key.map(|root_key| (below.prefix, root_key)));
            }
            for (prefix, root_key) in down {
                self.merk(prefix, root_key, path);
            }
            path.pop();
        }
    }
}

/// What `db` holds: its subtrees in the order a walk comes to them, how
/// many nodes its Merks have, and the records under each prefix.
pub fn source(db: &GroveDb<RocksDbEngine>, version: &GroveVersion) -> Grove {
    let transaction = db.start_transaction();
    let mut source = Source {
        db,
        transaction: &transaction,
        version,
        grove: Grove::default(),
    };
    source.count(ROOT);
    let root_key = {
        let storage = db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(ROOT, None, &transaction)
            .unwrap();
        context.get_root(b"r").unwrap().expect("a read")
    };
    if let Some(root_key) = root_key {
        source.merk(ROOT, root_key, &mut Vec::new());
    }
    source.grove
}

/// Rows of a flat tree: each key with its value.
pub type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// The rows of `count` namespaces that no element leads to, each with
/// one record on the aux line, and their prefixes in order. They lie
/// behind the root Merk's and before any prefix that is the hash of a
/// path, so with more of them than one pass over the entries of a state
/// reads, a later pass reads the last of them and every entry behind.
pub fn namespaces_of_an_aux_record(count: usize) -> (Vec<[u8; 32]>, Rows) {
    use lignin_format::v2::{flat, rows, Generation};
    assert!(count < 1 << 16);
    let (namespaces, aux) = (rows::Column::Namespaces, rows::Column::Aux);
    let generation = Generation::new(1 << 30).expect("a generation");
    let entry = rows::NamespaceEntry {
        tree_type: grovedb::engine::lignin::NO_TREE_TYPE,
        columns: (rows::Columns::NONE.with(aux)).expect("a column of records"),
        unlinked: false,
        unhosted: None,
    };
    let mut said = Vec::new();
    entry.write(&mut said).expect("an entry");
    let (mut prefixes, mut made) = (Vec::new(), Vec::new());
    for at in 0..count as u64 {
        let mut prefix = [0x55; 32];
        prefix[..8].copy_from_slice(&((at + 1) << 16).to_be_bytes());
        let named = flat::name_head(namespaces.code(), &prefix, generation);
        made.push((named.to_vec(), said.clone()));
        let mut record = flat::name_head(aux.code(), &prefix, generation).to_vec();
        record.extend_from_slice(b"aux");
        made.push((record, b"a record".to_vec()));
        prefixes.push(prefix);
    }
    (prefixes, made)
}
