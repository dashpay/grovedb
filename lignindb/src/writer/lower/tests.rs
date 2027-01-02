//! The reader of the new pages, held to a forest that was written to
//! pages in memory by the maker.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    ops::Bound,
};

use lignin_format::{
    v2::{
        rows::{Column, Columns, NamespaceEntry, Row},
        spine::{
            Heights, Hosting, Link, Node as SpineNode, SpineBuilder, Value, ValueKind,
            INLINE_VALUE_MAX, SHORT_FEATURE,
        },
        Counter, Epoch, FlatBranch, Generation, Hash, Identity, Image, NodePlace, PageKind,
        PageNumber, Place, Slot,
    },
    CommitVersion,
};
use lignin_store::v2::{Error as StoreError, Pages};
use lignin_tree::layer::Below;
use lignin_tree::maker::{
    forest::{BaseRow, Forest, MerkId, NodeId},
    group::{EntryBy, Group, Named, RootBy, RowBy},
    lay_out,
    mem::MemStore,
};

use super::{Hosted, Lower, LowerError, Made};

/// The hash that the test's maker of hashes gives a value.
pub(in crate::writer) const MADE: Hash = [0xEE; 32];

/// Makes hashes that say they were made, and counts the calls.
#[derive(Default)]
pub(in crate::writer) struct Marked {
    pub(in crate::writer) values: Cell<usize>,
}

impl Made for Marked {
    fn value_hash(&self, _: &[u8]) -> Hash {
        self.values.set(self.values.get() + 1);
        MADE
    }

    fn kv_hash(&self, key: &[u8], value_hash: &Hash) -> Hash {
        let mut hash = *value_hash;
        hash[0] ^= key.len() as u8;
        hash[31] ^= 0x5A;
        hash
    }
}

/// A sequence of numbers from a seed, the same on every machine.
pub(in crate::writer) struct Seeded(pub(in crate::writer) u64);

impl Seeded {
    pub(in crate::writer) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(in crate::writer) fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

pub(in crate::writer) const BASE: u64 = 1 << 39;
pub(in crate::writer) const ZERO: [u8; 32] = [0; 32];

fn base_row() -> BaseRow {
    let row = Row::Namespace {
        prefix: &ZERO,
        generation: Generation::new(BASE).unwrap(),
    };
    BaseRow {
        key: row.key().unwrap(),
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
    }
}

/// A group of a forest with flat rows beside it.
struct WithRows<'a, G> {
    group: &'a G,
    rows: &'a [(Vec<u8>, Option<Vec<u8>>)],
}

impl<G: Group> Group for WithRows<'_, G> {
    fn covers(&self) -> CommitVersion {
        self.group.covers()
    }

    fn counter(&self) -> Counter {
        self.group.counter()
    }

    fn entry(&self, identity: Identity) -> Option<EntryBy<'_>> {
        self.group.entry(identity)
    }

    fn entries(&self) -> impl Iterator<Item = EntryBy<'_>> + '_ {
        self.group.entries()
    }

    fn roots(&self) -> impl Iterator<Item = RootBy<'_>> + '_ {
        self.group.roots()
    }

    fn rows(&self) -> impl Iterator<Item = RowBy<'_>> + '_ {
        (self.rows.iter()).map(|(key, value)| RowBy {
            key,
            value: value.as_deref(),
        })
    }
}

/// A forest, the pages it was written to, and what its Merks hold by
/// key.
pub(in crate::writer) struct Written {
    pub(in crate::writer) forest: Forest,
    pub(in crate::writer) store: MemStore,
    pub(in crate::writer) groups: u64,
    /// The values by Merk and key, and whether the record keeps the
    /// hash of the value.
    pub(in crate::writer) model: BTreeMap<(usize, Vec<u8>), (Vec<u8>, bool)>,
    pub(in crate::writer) merks: Vec<MerkId>,
    /// How many hosted Merks were read as the sealing of a group reads
    /// them.
    hosts_said: Cell<usize>,
}

impl Written {
    pub(in crate::writer) fn new() -> Self {
        let forest = Forest::new(Generation::new(BASE).unwrap(), base_row());
        let merks = vec![forest.base()];
        Self {
            forest,
            store: MemStore::new(),
            groups: 0,
            model: BTreeMap::new(),
            merks,
            hosts_said: Cell::new(0),
        }
    }

    pub(in crate::writer) fn put(
        &mut self,
        merk: usize,
        key: &[u8],
        value: &[u8],
        keeps: bool,
    ) -> NodeId {
        let kind = ValueKind([
            value.first().copied().unwrap_or(0),
            value.get(1).copied().unwrap_or(0),
        ]);
        // A value outside its record keeps its hash, and a record that
        // kept the hash of its value keeps it when the node is put again.
        let kept = (self.model.get(&(merk, key.to_vec()))).is_some_and(|(_, kept)| *kept);
        let keeps = keeps || value.len() > INLINE_VALUE_MAX;
        let node = self.forest.put(self.merks[merk], key, value, kind, keeps);
        let keeps = keeps || kept;
        self.model
            .insert((merk, key.to_vec()), (value.to_vec(), keeps));
        node
    }

    pub(in crate::writer) fn remove(&mut self, merk: usize, key: &[u8]) {
        assert!(self.forest.remove(self.merks[merk], key));
        self.model.remove(&(merk, key.to_vec()));
    }

    pub(in crate::writer) fn host(&mut self, node: NodeId, tree_type: u8) -> usize {
        let merk = self.forest.host(node, tree_type);
        self.merks.push(merk);
        self.merks.len() - 1
    }

    pub(in crate::writer) fn write_back(&mut self, rows: &[(Vec<u8>, Option<Vec<u8>>)]) {
        self.groups += 1;
        let covers = CommitVersion::new(self.groups).unwrap();
        let made = {
            let group = self.forest.group(covers);
            let group = WithRows {
                group: &group,
                rows,
            };
            let layout = lay_out(&self.store, self.store.flat_root(), &group).unwrap();
            let written = layout.write(&mut self.store).unwrap();
            written.name_top(&self.store).unwrap()
        };
        self.store.carry_out(made.back()).unwrap();
        self.forest.taken(&made);
    }

    /// Holds every node of every Merk, as the reader shows it by its
    /// place and by its key, to the forest and to the model.
    fn hold(&self) -> usize {
        let marked = Marked::default();
        let lower = Lower::new(&self.store, &marked);
        let forest = &self.forest;
        let (mut made, mut hosts_said) = (0, 0);
        for ((merk, key), (value, keeps)) in &self.model {
            let id = self.merks[*merk];
            let node = forest.find(id, key).expect("a node of the model");
            let place = forest.place(node).expect("a place after a write-back");
            let identity = forest.identity(node);
            let shown = (lower.at(place, identity, true).unwrap()).expect("the node at its place");
            assert_eq!(shown.identity, identity);
            assert_eq!(shown.place, place);
            assert_eq!(&*shown.key, key.as_slice());
            assert_eq!(shown.value.as_deref(), Some(value.as_slice()));
            assert_eq!(shown.value_len as usize, value.len());
            assert_eq!(shown.value_hash == MADE, !keeps, "{key:02x?}");
            made += usize::from(!keeps);
            let mut kv = shown.value_hash;
            kv[0] ^= key.len() as u8;
            kv[31] ^= 0x5A;
            assert_eq!(shown.kv_hash, kv);
            let children = forest.children(node);
            for (child, link) in children.into_iter().zip([&shown.left, &shown.right]) {
                match (child, link) {
                    (None, None) => {}
                    (Some(child), Some(link)) => {
                        assert_eq!(link.identity, forest.identity(child));
                        assert_eq!(Some(link.place), forest.place(child));
                        assert_eq!(&*link.key, forest.key(child));
                    }
                    other => panic!("a child of {key:02x?}: {other:?}"),
                }
            }
            match (&shown.hosted, forest.hosts(node)) {
                (Hosted::Nothing, 0) => {}
                (Hosted::Merks(merks), count) => {
                    assert_eq!(merks.len(), count);
                    // As the sealing of a group reads them: each with
                    // its root by identity and place.
                    let said = Below::hosted(&lower, identity, place).unwrap();
                    assert_eq!(said.len(), count);
                    for (position, hosted) in merks.iter().enumerate() {
                        let below = forest.hosted(node, position).unwrap();
                        let root = forest.root(below);
                        assert_eq!(hosted.root, root.and_then(|root| forest.place(root)));
                        let named = root.map(|root| Named {
                            identity: forest.identity(root),
                            at: forest.place(root),
                        });
                        assert_eq!(said[position].root, named);
                        assert_eq!(said[position].generation, hosted.generation);
                        assert_eq!(said[position].tree_type, hosted.tree_type);
                        assert_eq!(said[position].unlinked, hosted.unlinked);
                        hosts_said += 1;
                    }
                }
                other => panic!("what {key:02x?} hosts: {other:?}"),
            }
            // By its key from the root of its Merk, with no value asked.
            let root = forest.root(id).and_then(|root| forest.place(root)).unwrap();
            let mut found = lower
                .find(root, key, false)
                .unwrap()
                .expect("the node by its key");
            assert_eq!(found.value, None);
            found.value = shown.value.clone();
            assert_eq!(found, shown);
            assert_eq!(lower.value(place, identity).unwrap(), *value);
            assert_eq!(lower.identity_at(place).unwrap(), identity);
            // A place that names another node is a hint that does not
            // hold.
            let other = Identity::new(identity.get() + 1_000_000).unwrap();
            assert_eq!(lower.at(place, other, false).unwrap(), None);
        }
        // Every hash that the pages do not keep was made once a read.
        assert_eq!(marked.values.get(), 2 * made);
        // A place that does not hold is no host's.
        let nowhere = NodePlace::new(PageNumber::new(4_000_000).unwrap(), Slot::new(0).unwrap());
        let anyone = Identity::new(1).unwrap();
        assert_eq!(lower.hosted_at(nowhere, anyone).unwrap(), None);
        assert!(Below::hosted(&lower, anyone, nowhere).is_err());
        assert_eq!(
            Below::moved(&lower, anyone),
            Pages::moved(&self.store, anyone)
        );
        self.hosts_said.set(self.hosts_said.get() + hosts_said);
        self.model.len()
    }

    /// Holds the nearest key of each Merk, from every key of it and
    /// from keys between, on both sides and with both kinds of bound,
    /// to the model.
    fn hold_beside(&self) {
        let marked = Marked::default();
        let lower = Lower::new(&self.store, &marked);
        for (merk, id) in self.merks.iter().enumerate() {
            let keys: Vec<&Vec<u8>> = (self.model.keys())
                .filter(|(of, _)| *of == merk)
                .map(|(_, key)| key)
                .collect();
            let Some(root) = self.forest.root(*id) else {
                assert!(keys.is_empty());
                continue;
            };
            let root = self.forest.place(root).unwrap();
            let nearest = |from: Bound<&[u8]>, back: bool| -> Option<Vec<u8>> {
                let within = |key: &&&Vec<u8>| match (from, back) {
                    (Bound::Unbounded, _) => true,
                    (Bound::Included(from), false) => key.as_slice() >= from,
                    (Bound::Excluded(from), false) => key.as_slice() > from,
                    (Bound::Included(from), true) => key.as_slice() <= from,
                    (Bound::Excluded(from), true) => key.as_slice() < from,
                };
                match back {
                    false => keys.iter().find(within).map(|key| (**key).clone()),
                    true => keys.iter().rev().find(within).map(|key| (**key).clone()),
                }
            };
            for back in [false, true] {
                let none = lower.beside(root, Bound::Unbounded, back).unwrap();
                assert_eq!(none, nearest(Bound::Unbounded, back));
                for key in &keys {
                    let mut between = (**key).clone();
                    between.push(0);
                    for probe in [key.as_slice(), between.as_slice()] {
                        for bound in [Bound::Included(probe), Bound::Excluded(probe)] {
                            let shown = lower.beside(root, bound, back).unwrap();
                            assert_eq!(shown, nearest(bound, back), "{probe:02x?} {back}");
                        }
                    }
                }
            }
        }
    }
}

fn value_of(random: &mut Seeded) -> Vec<u8> {
    let len = match random.below(20) {
        0 => 0,
        1..=9 => 1 + random.below(INLINE_VALUE_MAX as u64) as usize,
        10 => INLINE_VALUE_MAX,
        11 => INLINE_VALUE_MAX + 1,
        12..=17 => 200 + random.below(900) as usize,
        18 => 4_000 + random.below(9_000) as usize,
        _ => 30_000 + random.below(40_000) as usize,
    };
    (0..len).map(|at| (at as u64 ^ random.0) as u8).collect()
}

#[test]
fn every_node_of_a_forest_is_read_by_its_place_and_by_its_key() {
    for seed in 1..=6u64 {
        let mut random = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut written = Written::new();
        let mut hosts: Vec<(usize, Vec<u8>)> = Vec::new();
        for round in 0..4 {
            for _ in 0..160 {
                let merk = random.below(written.merks.len() as u64) as usize;
                let len = 1 + random.below(40) as usize;
                let key: Vec<u8> = (0..len).map(|_| random.below(7) as u8 + b'a').collect();
                // A key that hosts keeps its value: the forest takes a
                // hosted Merk away with a node that is put again as
                // one that hosts nothing only where it is removed.
                if hosts.contains(&(merk, key.clone())) {
                    continue;
                }
                let value = value_of(&mut random);
                let keeps = random.below(3) == 0;
                let node = written.put(merk, &key, &value, keeps);
                if random.below(12) == 0 && written.merks.len() < 14 {
                    for _ in 0..1 + random.below(3) {
                        written.host(node, 2);
                    }
                    hosts.push((merk, key));
                }
            }
            if round > 0 {
                let keys: Vec<(usize, Vec<u8>)> = written.model.keys().cloned().collect();
                for (merk, key) in keys {
                    if random.below(9) == 0 && !hosts.contains(&(merk, key.clone())) {
                        written.remove(merk, &key);
                    }
                }
            }
            written.write_back(&[]);
            assert!(written.hold() > 100 * (round + 1) / 2, "seed {seed}");
            written.hold_beside();
        }
        assert!(
            written.hosts_said.get() > 8,
            "hosted Merks said: seed {seed}"
        );
        // Every kind of value was among them.
        let lens: Vec<usize> = written
            .model
            .values()
            .map(|(value, _)| value.len())
            .collect();
        assert!(lens.contains(&0));
        assert!(lens.iter().any(|len| *len > 30_000));
        assert!(lens.iter().any(|len| (200..1_200).contains(len)));
        assert!(written.merks.len() > 3, "seed {seed}");
    }
}

fn record_key(column: Column, prefix: &[u8; 32], generation: u64, key: &[u8]) -> Vec<u8> {
    let row = Row::Record {
        column,
        prefix,
        generation: Generation::new(generation).unwrap(),
        key,
    };
    row.key().unwrap()
}

#[test]
fn the_rows_of_the_flat_tree_are_read_by_key_and_from_either_side() {
    for seed in 1..=4u64 {
        let mut random = Seeded(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        let mut written = Written::new();
        written.put(0, b"root", b"value", true);
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let prefixes: Vec<[u8; 32]> = (0..9u8).map(|at| [at.wrapping_mul(29) | 1; 32]).collect();
        for round in 0..3 {
            let mut rows: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
            for _ in 0..2_500 {
                let prefix = &prefixes[random.below(prefixes.len() as u64) as usize];
                let column = Column::RECORDS[random.below(4) as usize];
                let len = random.below(30) as usize;
                let own: Vec<u8> = (0..len).map(|_| random.below(5) as u8).collect();
                let key = record_key(column, prefix, 7 + u64::from(prefix[0]), &own);
                let value = match random.below(40) {
                    0 => (0..9_000 + random.below(30_000))
                        .map(|at| at as u8)
                        .collect(),
                    _ => (0..random.below(300))
                        .map(|at| (at ^ random.0) as u8)
                        .collect(),
                };
                rows.insert(key, Some(value));
            }
            if round > 0 {
                for key in model.keys() {
                    if random.below(5) == 0 {
                        rows.insert(key.clone(), None);
                    }
                }
            }
            // The entry of a namespace that an element hosts and that
            // holds flat records is a row like any other.
            for prefix in &prefixes[..4] {
                let row = Row::Namespace {
                    prefix,
                    generation: Generation::new(7 + u64::from(prefix[0])).unwrap(),
                };
                let entry = NamespaceEntry {
                    tree_type: 5,
                    columns: Columns::NONE.with(Column::Data).unwrap(),
                    unlinked: false,
                    unhosted: None,
                };
                let mut value = Vec::new();
                entry.write(&mut value).unwrap();
                rows.insert(row.key().unwrap(), Some(value));
            }
            let rows: Vec<(Vec<u8>, Option<Vec<u8>>)> = rows.into_iter().collect();
            for (key, value) in &rows {
                match value {
                    Some(value) => model.insert(key.clone(), value.clone()),
                    None => model.remove(key),
                };
            }
            written.put(0, b"root", &[round as u8], true);
            written.write_back(&rows);
            // The root Merk's row is the maker's, and is in the tree.
            let mut all = model.clone();
            let marked = Marked::default();
            let lower = Lower::new(&written.store, &marked);
            let root = written.store.flat_root();
            let base = base_row().key;
            let base_value = lower
                .row(root, &base)
                .unwrap()
                .expect("the root Merk's row");
            all.insert(base, base_value);
            let keys: Vec<&Vec<u8>> = all.keys().collect();
            for (key, value) in &all {
                assert_eq!(lower.row(root, key).unwrap().as_ref(), Some(value));
            }
            for (key, value) in &rows {
                if value.is_none() {
                    assert_eq!(lower.row(root, key).unwrap(), None);
                }
            }
            let nearest = |from: Bound<&[u8]>, back: bool| -> Option<&Vec<u8>> {
                let within = |key: &&&Vec<u8>| match (from, back) {
                    (Bound::Unbounded, _) => true,
                    (Bound::Included(from), false) => key.as_slice() >= from,
                    (Bound::Excluded(from), false) => key.as_slice() > from,
                    (Bound::Included(from), true) => key.as_slice() <= from,
                    (Bound::Excluded(from), true) => key.as_slice() < from,
                };
                match back {
                    false => keys.iter().find(within).copied(),
                    true => keys.iter().rev().find(within).copied(),
                }
            };
            for back in [false, true] {
                let shown = lower
                    .row_beside(root, Bound::Unbounded, back, true)
                    .unwrap();
                let expected = nearest(Bound::Unbounded, back).unwrap();
                assert_eq!(shown, Some((expected.clone(), Some(all[expected].clone()))));
                for key in &keys {
                    let mut between = (**key).clone();
                    between.push(0);
                    let mut before = (**key).clone();
                    before.pop();
                    for probe in [key.as_slice(), between.as_slice(), before.as_slice()] {
                        for bound in [Bound::Included(probe), Bound::Excluded(probe)] {
                            let shown = lower.row_beside(root, bound, back, false).unwrap();
                            let expected = nearest(bound, back).map(|key| (key.clone(), None));
                            assert_eq!(shown, expected, "{probe:02x?} {bound:?} {back}");
                        }
                    }
                }
            }
            // The namespaces: the root Merk's by the zero prefix, with
            // its root's place; a hosted one that holds flat records;
            // and none where the tree holds none under the prefix.
            let (generation, entry) = lower.namespace(root, &ZERO).unwrap().unwrap();
            assert_eq!(generation.get(), BASE);
            let base_root = written.forest.root(written.forest.base()).unwrap();
            let unhosted = entry.unhosted.expect("no element hosts the root Merk");
            assert_eq!(unhosted.root, written.forest.place(base_root));
            for (at, prefix) in prefixes.iter().enumerate() {
                let found = lower.namespace(root, prefix).unwrap();
                match at < 4 {
                    true => {
                        let (generation, entry) = found.unwrap();
                        assert_eq!(generation.get(), 7 + u64::from(prefix[0]));
                        assert_eq!((entry.tree_type, entry.unhosted), (5, None));
                    }
                    false => assert_eq!(found, None),
                }
            }
            assert!(all.len() > 300, "seed {seed}");
            if round == 2 {
                let top = written.store.page(root.unwrap()).unwrap();
                let level = FlatBranch::from_opened(top).unwrap().level();
                assert!(
                    level >= 2,
                    "seed {seed}: a tree of {level} levels of branches"
                );
            }
        }
    }
}

#[test]
fn a_value_whose_pages_are_named_by_index_pages_is_read_whole() {
    let mut written = Written::new();
    // More long pages than the entry of the value lists by itself.
    let len = 5 * 1024 * 1024 + 123;
    let long: Vec<u8> = (0..len).map(|at| (at % 251) as u8).collect();
    let node = written.put(0, b"long", &long, true);
    written.put(0, b"short", b"beside it", false);
    let key = record_key(Column::Aux, &[9; 32], 12, b"flat");
    written.write_back(&[(key.clone(), Some(long.clone()))]);
    assert!(written.store.count_of(PageKind::LongIndex) >= 2);
    let marked = Marked::default();
    let lower = Lower::new(&written.store, &marked);
    let place = written.forest.place(node).unwrap();
    let value = lower.value(place, written.forest.identity(node)).unwrap();
    assert!(value == long);
    let row = lower.row(written.store.flat_root(), &key).unwrap().unwrap();
    assert!(row == long);
    assert_eq!(written.hold(), 2);
}

#[test]
fn a_store_with_no_flat_tree_has_no_row() {
    let store = MemStore::new();
    let marked = Marked::default();
    let lower = Lower::new(&store, &marked);
    assert_eq!(lower.row(None, b"\x01key").unwrap(), None);
    let beside = lower.row_beside(None, Bound::Unbounded, false, true);
    assert_eq!(beside.unwrap(), None);
    assert_eq!(lower.namespace(None, &ZERO).unwrap(), None);
}

#[test]
fn a_place_that_names_no_record_of_the_node_is_a_hint_that_does_not_hold() {
    let mut written = Written::new();
    let long = vec![7; 900];
    let node = written.put(0, b"key", &long, true);
    written.write_back(&[]);
    let marked = Marked::default();
    let lower = Lower::new(&written.store, &marked);
    let place = written.forest.place(node).unwrap();
    let identity = written.forest.identity(node);
    assert!(lower.at(place, identity, false).unwrap().is_some());
    // A slot with no record, a page that the state has not, and a page
    // of another kind.
    let empty = NodePlace::new(place.page(), Slot::new(200).unwrap());
    assert_eq!(lower.at(empty, identity, false).unwrap(), None);
    let far = NodePlace::new(PageNumber::new(900_000).unwrap(), place.slot());
    assert_eq!(lower.at(far, identity, false).unwrap(), None);
    let values = (written.store.numbers())
        .find(|page| {
            written.store.page(*page).unwrap()[0] != written.store.page(place.page()).unwrap()[0]
        })
        .expect("a page of another kind");
    let other = NodePlace::new(values, place.slot());
    assert_eq!(lower.at(other, identity, false).unwrap(), None);
}

/// Pages that a test made by hand.
#[derive(Default)]
struct ByHand(HashMap<PageNumber, Box<Image>>);

impl Pages for ByHand {
    type Pin<'a> = &'a Image;

    fn epoch(&self) -> Epoch {
        Epoch::new(1)
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        (self.0.get(&page))
            .map(|image| &**image)
            .ok_or(StoreError::NoPage { page })
    }

    fn moved(&self, _: Identity) -> Option<NodePlace> {
        None
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.0.keys().copied()
    }
}

#[test]
fn a_way_by_key_through_links_that_lead_in_a_round_ends() {
    // Two records in two pages, each the left child of the other: every
    // record is in its form, and a search for a key below both never
    // comes to a record with no child on its side.
    let hash = [3; 32];
    let number = |raw| PageNumber::new(raw).unwrap();
    let slot = Slot::new(0).unwrap();
    let mut pages = ByHand::default();
    for (own, other, key) in [(1, 2, &b"m"[..]), (2, 1, &b"t"[..])] {
        let node = SpineNode {
            identity: Identity::new(u64::from(own)).unwrap(),
            key,
            left: Some(Link {
                child: NodePlace::new(number(other), slot),
                heights: Heights { left: 1, right: 0 },
                key_len: 1,
                hash: &hash,
                aggregate: SHORT_FEATURE,
            }),
            right: None,
            feature: SHORT_FEATURE,
            value_hash: None,
            hosting: Hosting::Nothing,
            value: Value::Inline(b"v"),
        };
        let mut builder = SpineBuilder::new(number(own));
        builder.push(slot, &node).unwrap();
        let image = builder.finish(Place::new(1, own).unwrap()).unwrap();
        pages.0.insert(number(own), Box::new(image));
    }
    let marked = Marked::default();
    let lower = Lower::new(&pages, &marked);
    let root = NodePlace::new(number(1), slot);
    assert!(matches!(
        lower.find(root, b"a", false),
        Err(LowerError::TooDeep)
    ));
    let nearest = lower.beside(root, Bound::Unbounded, false);
    assert!(matches!(nearest, Err(LowerError::TooDeep)));
    // A key above both ends at a record with no child on its side, and
    // the key of the record the way begins at is found: both ways end.
    assert_eq!(lower.find(root, b"z", false).unwrap(), None);
    let found = lower.find(root, b"m", false).unwrap().unwrap();
    assert_eq!((&*found.key, found.identity.get()), (&b"m"[..], 1));
    assert_eq!(found.left.map(|child| child.identity.get()), Some(2));
}
