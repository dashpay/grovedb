//! The forest in memory that states its changes as a group: what it
//! holds is what the pages hold after every group.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use lignin_format::{
    v2::{
        rows::Row,
        spine::{Lengths, Link, Value, ValueKind, SHORT_FEATURE},
        value::ValuePage,
        Columns, Generation, Identity, MerkLen, PageKind, PageNumber, Slot, SpinePage,
    },
    CommitVersion,
};

use lignin_store::v2::Pages;

use super::model::Rng;
use crate::maker::{
    check::{Seen, Walk},
    forest::{BaseRow, Forest, MerkId, Shape},
    group::Group,
    lay_out, lay_out_relaying,
    mem::MemStore,
    Made, Pass,
};

const BASE: u64 = 1 << 39;

fn base_row() -> BaseRow {
    let row = Row::Namespace {
        prefix: &[0xee; 32],
        generation: Generation::new(BASE).unwrap(),
    };
    BaseRow {
        key: row.key().unwrap(),
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
    }
}

/// The nodes of the model: under the key of the node that hosts their
/// Merk, or under no key for the root Merk, each key with its value.
pub(super) type Model = BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, Vec<u8>>>;

/// What the pages hold, as a model: every record under the key of the
/// node that hosts its Merk, with its value; and of every record how
/// many pages the way to it passes.
pub(super) fn read(store: &MemStore, made: &Made) -> (Model, Vec<Way>) {
    let mut model = Model::new();
    let base = made.roots()[0];
    let Some(root) = base.root else {
        return (model, Vec::new());
    };
    let mut keys: HashMap<Identity, Vec<u8>> = HashMap::new();
    let mut seen: Vec<(Option<Identity>, Vec<u8>, Vec<u8>)> = Vec::new();
    let mut ways = Vec::new();
    let mut walk = Walk::new(store);
    walk.merk(root, base.own_value_pages, &mut |record: &Seen<'_>| {
        keys.insert(record.node.identity, record.node.key.to_vec());
        seen.push((
            record.host.map(|(host, _)| host),
            record.node.key.to_vec(),
            record.value.to_vec(),
        ));
        ways.push(Way {
            page: record.place.page(),
            pages: record.pages,
        });
    })
    .expect("the pages are ones a reader may rely on");
    assert_eq!(walk.unnamed_values(), 0);
    // Every page of the store is named: by a record, or in the flat tree.
    if let Some(flat_root) = store.flat_root() {
        (walk.flat(flat_root, &mut |_, _| {})).expect("the flat tree reads");
    }
    let lost = walk.lost(store.numbers());
    assert!(lost.is_empty(), "pages that nothing names: {lost:?}");
    for (host, key, value) in seen {
        let under = host.map_or(Vec::new(), |host| keys[&host].clone());
        assert!(model.entry(under).or_default().insert(key, value).is_none());
    }
    (model, ways)
}

/// The page of a record, and how many pages the way to it passes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Way {
    pub page: lignin_format::v2::PageNumber,
    pub pages: u32,
}

/// A forest with a model of what it holds and a store of its pages,
/// which random changes go to.
pub(super) struct Bench {
    pub store: MemStore,
    pub forest: Forest,
    pub rng: Rng,
    /// The groups that were written back.
    pub groups: u64,
    model: Model,
    /// The Merk that each host hosts, by the host's key.
    hosts: BTreeMap<Vec<u8>, MerkId>,
    /// A key is of two bytes, each below one of these.
    spread: (u64, u64),
}

impl Bench {
    pub fn new(seed: u64, spread: (u64, u64)) -> Self {
        Self {
            store: MemStore::new(),
            forest: Forest::new(Generation::new(BASE).unwrap(), base_row()),
            rng: Rng::new(seed),
            groups: 0,
            model: Model::new(),
            hosts: BTreeMap::new(),
            spread,
        }
    }

    fn key(&mut self) -> Vec<u8> {
        let (high, low) = self.spread;
        vec![b'k', self.rng.below(high) as u8, self.rng.below(low) as u8]
    }

    fn value(&mut self) -> Vec<u8> {
        let len = match self.rng.below(4) {
            0 => 150 + self.rng.below(700),
            _ => 1 + self.rng.below(100),
        };
        self.rng.bytes(len as usize)
    }

    /// One change of the forest and the model: a node comes, gets
    /// another value or goes, in the root Merk or in a Merk that a node
    /// of it hosts; or a node of the root Merk gets a Merk to host.
    pub fn change(&mut self) {
        let kind = ValueKind([0, 0]);
        let under = match self.rng.below(3) {
            0 if !self.hosts.is_empty() => {
                let at = self.rng.below(self.hosts.len() as u64) as usize;
                self.hosts.keys().nth(at).cloned()
            }
            _ => None,
        };
        let merk = match &under {
            Some(host) => self.hosts[host],
            None => self.forest.base(),
        };
        let held = (self.model.entry(under.clone().unwrap_or_default())).or_default();
        match self.rng.below(10) {
            // A node goes, and with a host what it hosts.
            0..=2 => {
                let at = self.rng.below(held.len() as u64) as usize;
                let Some(gone) = held.keys().nth(at).cloned() else {
                    return;
                };
                assert!(self.forest.remove(merk, &gone));
                held.remove(&gone);
                if under.is_none() && self.hosts.remove(&gone).is_some() {
                    self.model.remove(&gone);
                }
            }
            // A node of the root Merk gets a Merk to host.
            3 if under.is_none() => {
                let host = [&b"h"[..], &self.key()].concat();
                if self.hosts.contains_key(&host) {
                    return;
                }
                let bytes = self.value();
                let node = self.forest.put(merk, &host, &bytes, kind, true);
                (self.model.entry(Vec::new()).or_default()).insert(host.clone(), bytes);
                self.hosts.insert(host, self.forest.host(node, 3));
            }
            // A node comes, or one that is there gets another value.
            _ => {
                let key = self.key();
                let bytes = self.value();
                self.forest.put(merk, &key, &bytes, kind, true);
                (self.model.entry(under.unwrap_or_default()).or_default()).insert(key, bytes);
            }
        }
    }

    /// A node of the root Merk goes, and with a host what it hosts.
    pub fn take_away(&mut self) {
        let held = self.model.entry(Vec::new()).or_default();
        let at = self.rng.below(held.len() as u64) as usize;
        let Some(gone) = held.keys().nth(at).cloned() else {
            return;
        };
        assert!(self.forest.remove(self.forest.base(), &gone));
        held.remove(&gone);
        if self.hosts.remove(&gone).is_some() {
            self.model.remove(&gone);
        }
    }

    /// Makes the forest's group over the store, with the next `count`
    /// pages of a pass where one is given, carries it out, and gives the
    /// forest and the pass what was made.
    pub fn write_back(&mut self, pass: Option<(&mut Pass, u32)>) -> Made {
        assert!(self.forest.is_balanced());
        self.groups += 1;
        let covers = CommitVersion::new(self.groups).unwrap();
        let made = {
            let group = self.forest.group(covers);
            let store = &self.store;
            let layout = match &pass {
                None => lay_out(store, store.flat_root(), &group),
                Some((pass, count)) => {
                    lay_out_relaying(store, store.flat_root(), &group, pass, *count)
                }
            };
            let layout = layout.unwrap_or_else(|error| {
                panic!("group {covers:?} of {} entries: {error}", group.len())
            });
            let written = layout.write(&mut self.store).unwrap();
            written.name_top(&self.store).unwrap()
        };
        self.store.carry_out(made.back()).unwrap();
        self.forest.taken(&made);
        if let Some((pass, _)) = pass {
            pass.taken(&made);
        }
        made
    }

    /// Holds the pages to the model, and a forest that is read from
    /// them to the forest: the same nodes, links, places and Merks. It
    /// gives the ways to the records.
    pub fn holds(&mut self, made: &Made, what: &str) -> Vec<Way> {
        self.model
            .retain(|under, within| !within.is_empty() || under.is_empty());
        let (mut held, ways) = read(&self.store, made);
        held.entry(Vec::new()).or_default();
        self.model.entry(Vec::new()).or_default();
        assert_eq!(held, self.model, "{what}");
        let base = made.roots()[0];
        let covers = CommitVersion::new(self.groups).unwrap();
        let again = Forest::from_pages(
            &self.store,
            base.root,
            base.own_value_pages,
            Generation::new(BASE).unwrap(),
            base_row(),
            self.forest.group(covers).counter(),
        )
        .unwrap();
        let (one, other) = (again.shape(), self.forest.shape());
        let differs = one.iter().zip(&other).find(|(one, other)| one != other);
        assert_eq!(differs, None, "{what}");
        assert_eq!(one.len(), other.len());
        assert_eq!(again.len(), self.forest.len());
        ways
    }
}

#[test]
fn what_a_forest_holds_is_what_the_pages_hold_after_every_group() {
    for seed in 0..6u64 {
        let mut bench = Bench::new(seed + 40, (40, 6));
        for group in 1..=30u64 {
            for _ in 0..1 + bench.rng.below(40) {
                bench.change();
            }
            let made = bench.write_back(None);
            bench.holds(&made, &format!("seed {seed}, group {group}"));
        }
        assert!(bench.forest.len() > 20, "{}", bench.forest.len());
    }
}

#[test]
fn a_merk_that_loses_its_last_node_and_then_its_host_in_one_group_has_ended() {
    let kind = ValueKind([0, 0]);
    let mut bench = Bench::new(1, (40, 6));
    let base = bench.forest.base();
    // A host with a Merk of one node, whose value lies outside its
    // record, and a node beside the host.
    let host = bench.forest.put(base, b"host", b"a tree", kind, true);
    let merk = bench.forest.host(host, 3);
    bench.forest.put(merk, b"within", &[7; 300], kind, true);
    bench.forest.put(base, b"beside", b"stays", kind, true);
    let made = bench.write_back(None);
    let (held, _) = read(&bench.store, &made);
    assert_eq!(held[&b"host"[..]][&b"within"[..]], vec![7; 300]);
    // The node goes, and then the host: the group removes a node of a
    // Merk that no record names any more, and names the Merk as ended.
    assert!(bench.forest.remove(merk, b"within"));
    assert!(bench.forest.remove(base, b"host"));
    let made = bench.write_back(None);
    let (held, _) = read(&bench.store, &made);
    assert_eq!(held.len(), 1);
    assert_eq!(held[&b""[..]].keys().collect::<Vec<_>>(), [b"beside"]);
    assert_eq!(made.roots().len(), 2);
    assert_eq!(made.roots()[1].root, None);
    // The value's page went with it.
    assert_eq!(made.report().value_given_up, 1);
}

#[test]
fn a_forest_says_where_each_node_hangs_and_gives_a_new_node_the_shape_it_is_told() {
    let kind = ValueKind([0, 0]);
    let mut bench = Bench::new(2, (40, 6));
    let forest = &mut bench.forest;
    let base = forest.base();
    let counter = forest.counter();
    // Three nodes of the root Merk, the one in the middle at the root;
    // it hosts a Merk of one node. The last is given a feature and the
    // aggregate that a link to it states.
    let b = forest.put(base, b"b", b"one", kind, true);
    let a = forest.put(base, b"a", b"two", kind, true);
    let shape = Shape {
        feature: &[7, 1, 2, 3],
        aggregate: &[9; 5],
    };
    let c = forest.put_shaped(base, b"c", b"three", kind, true, shape);
    let merk = forest.host(b, 3);
    let x = forest.put(merk, b"x", b"four", kind, true);
    assert_ne!(forest.counter(), counter);
    assert_eq!(forest.root(base), Some(b));
    assert_eq!(forest.children(b), [Some(a), Some(c)]);
    assert_eq!(forest.children(a), [None, None]);
    assert_eq!(
        (forest.above(a), forest.above(c), forest.above(b)),
        (Some(b), Some(b), None)
    );
    assert_eq!((forest.hosts(b), forest.hosts(a)), (1, 0));
    assert_eq!((forest.merk_of(a), forest.merk_of(x)), (base, merk));
    assert_eq!(
        (forest.host_of(merk), forest.host_of(base)),
        (Some(b), None)
    );
    assert_eq!(forest.node_of(forest.identity(x)), Some(x));
    assert_eq!((forest.key(c), forest.place(c)), (&b"c"[..], None));
    // A value that was given is the forest's until the group is taken.
    assert_eq!(forest.stated(c), Some(&b"three"[..]));
    let made = bench.write_back(None);
    let forest = &bench.forest;
    assert!(forest.place(c).is_some() && !forest.base_own());
    assert_eq!(forest.stated(c), None);
    // The pages have the record with its feature, and the link to it
    // with the aggregate; a node that was told nothing has the short
    // ones.
    let root = made.roots()[0].root.unwrap();
    let mut seen = Vec::new();
    Walk::new(&bench.store)
        .merk(root, false, &mut |record: &Seen<'_>| {
            let aggregate = |link: Option<Link<'_>>| link.map(|link| link.aggregate.to_vec());
            seen.push((
                record.node.key.to_vec(),
                record.node.feature.to_vec(),
                aggregate(record.node.left),
                aggregate(record.node.right),
            ));
        })
        .unwrap();
    seen.sort();
    let short = || Some(vec![0]);
    assert_eq!(
        seen,
        [
            (b"a".to_vec(), vec![0], None, None),
            (b"b".to_vec(), vec![0], short(), Some(vec![9; 5])),
            (b"c".to_vec(), vec![7, 1, 2, 3], None, None),
            (b"x".to_vec(), vec![0], None, None),
        ]
    );
}

#[test]
fn a_host_that_goes_takes_the_merks_under_its_merk_with_it() {
    let kind = ValueKind([0, 0]);
    let mut bench = Bench::new(4, (40, 6));
    let forest = &mut bench.forest;
    let base = forest.base();
    // A host whose Merk holds a host, whose Merk holds a hundred and
    // twenty nodes: at each level values that lie outside their records.
    let outer = forest.put(base, b"outer", b"a tree", kind, true);
    let first = forest.host(outer, 3);
    forest.put(first, b"a", &[1; 300], kind, true);
    let inner = forest.put(first, b"inner", b"a tree", kind, true);
    let second = forest.host(inner, 3);
    for at in 0u8..120 {
        forest.put(second, &[b'k', at], &[at; 200], kind, true);
    }
    forest.put(base, b"stays", b"here", kind, true);
    let made = bench.write_back(None);
    let (held, _) = read(&bench.store, &made);
    assert_eq!(
        (held[&b"outer"[..]].len(), held[&b"inner"[..]].len()),
        (2, 120)
    );
    let values = |bench: &Bench| {
        bench.store.count_of(PageKind::ValueOwn) + bench.store.count_of(PageKind::ValueShared)
    };
    assert!(values(&bench) >= 3 && bench.store.count_of(PageKind::Spine) >= 2);
    // The outer host goes. Both Merks have ended and are named so, the
    // one under the other too; no page of their records or of their
    // values stays, and none is left that nothing names.
    assert!(bench.forest.remove(base, b"outer"));
    let made = bench.write_back(None);
    let (held, _) = read(&bench.store, &made);
    assert_eq!(held.len(), 1);
    assert_eq!(held[&b""[..]].keys().collect::<Vec<_>>(), [b"stays"]);
    assert_eq!(made.roots().len(), 3);
    assert!(made.roots()[1..].iter().all(|root| root.root.is_none()));
    assert_eq!(
        (values(&bench), bench.store.count_of(PageKind::Spine)),
        (0, 1)
    );
}

impl Bench {
    /// Puts `value` under `key` in the root Merk, in the forest and in
    /// the model. A new node is linked with `aggregate` where one is
    /// given.
    fn put_base(&mut self, key: &[u8], value: &[u8], aggregate: Option<&[u8]>) {
        let (base, kind) = (self.forest.base(), ValueKind([0, 0]));
        match aggregate {
            None => self.forest.put(base, key, value, kind, true),
            Some(aggregate) => {
                let shape = Shape {
                    feature: SHORT_FEATURE,
                    aggregate,
                };
                self.forest.put_shaped(base, key, value, kind, true, shape)
            }
        };
        (self.model.entry(Vec::new()).or_default()).insert(key.to_vec(), value.to_vec());
    }

    /// Takes the node under `key` out of the root Merk, in the forest
    /// and in the model.
    fn remove_base(&mut self, key: &[u8]) {
        assert!(self.forest.remove(self.forest.base(), key));
        self.model.entry(Vec::new()).or_default().remove(key);
    }
}

/// Of every node of the root Merk that has a record in the pages and
/// whose value lies outside it, by its key: the page of the value, the
/// length of Merk's record that the value's entry states, and the one
/// that the record states.
fn outside(bench: &Bench) -> BTreeMap<Vec<u8>, (PageNumber, MerkLen, MerkLen)> {
    let base = bench.forest.base();
    let mut found = BTreeMap::new();
    for key in bench.model[&Vec::new()].keys() {
        let node = bench.forest.find(base, key).expect("the node");
        let Some(place) = bench.forest.place(node) else {
            continue;
        };
        let page = SpinePage::from_opened(bench.store.page(place.page()).unwrap()).unwrap();
        let record = page.node(place.slot()).unwrap().expect("the record");
        let Value::Outside { page: at, .. } = record.value else {
            continue;
        };
        let values = ValuePage::from_opened(bench.store.page(at).unwrap()).unwrap();
        let (_, entry) = values.find(record.identity).unwrap().expect("the entry");
        let stated = MerkLen::of(record.lengths().merk_record_len());
        found.insert(key.clone(), (at, entry.merk_len, stated));
    }
    found
}

/// Writes back a group that gives no value a place outside its record
/// and takes none away, and holds the pages to the model. Every entry
/// then states the length that its record states. And every value page
/// that was made was made for a length alone: the pages of the values
/// that stayed under records of another length, each once. It gives the
/// keys of those values.
fn made_for_lengths(bench: &mut Bench, what: &str) -> Vec<Vec<u8>> {
    let before = outside(bench);
    let made = bench.write_back(None);
    bench.holds(&made, what);
    let after = outside(bench);
    for (key, (_, entry, record)) in &after {
        assert_eq!(entry, record, "{what}: the entry of {key:?}");
    }
    let restated: Vec<(&Vec<u8>, PageNumber)> = before
        .iter()
        .filter(|(key, (page, _, record))| {
            (after.get(*key)).is_some_and(|now| now.0 == *page && now.2 != *record)
        })
        .map(|(key, (page, ..))| (key, *page))
        .collect();
    let pages: BTreeSet<PageNumber> = restated.iter().map(|&(_, page)| page).collect();
    let report = made.report();
    assert_eq!(
        (report.value_for_length, report.value_made),
        (pages.len() as u64, pages.len() as u64),
        "{what}"
    );
    assert_eq!((report.value_new, report.long_made), (0, 0), "{what}");
    restated.into_iter().map(|(key, _)| key.clone()).collect()
}

#[test]
fn a_value_that_stays_under_a_record_of_another_length_has_its_page_made_again() {
    let mut bench = Bench::new(4, (1, 1));
    let key = |at: u8| vec![b'k', at];
    let short = [1u8; 20];
    // Six nodes whose values lie outside their records, under a root
    // whose value lies in its record: [40] over [20] and [60], and the
    // four others under those.
    for at in [40u8, 20, 60, 10, 30, 50, 70] {
        match at {
            40 => bench.put_base(&key(at), &short, None),
            _ => bench.put_base(&key(at), &[at; 600], None),
        }
    }
    let made = bench.write_back(None);
    bench.holds(&made, "six values");
    let stand = outside(&bench);
    assert_eq!(stand.len(), 6);
    assert!(stand.values().all(|(_, entry, record)| entry == record));
    // A node comes under a leaf: the leaf's record links a child. The
    // records above it change too, and are as long as they were.
    bench.put_base(&[b'k', 11], &short, None);
    assert_eq!(made_for_lengths(&mut bench, "a child comes"), [key(10)]);
    // A page that is made again for more than a length is not counted:
    // a node comes under another leaf, and a value of the page that the
    // leaf's value lies in is replaced by one as long.
    assert_eq!(stand[&key(70)].0, stand[&key(50)].0);
    bench.put_base(&[b'k', 71], &short, None);
    bench.put_base(&key(50), &[51; 600], None);
    let (before, made) = (outside(&bench), bench.write_back(None));
    bench.holds(&made, "a child comes and a value is replaced");
    let after = outside(&bench);
    assert!(after.values().all(|(_, entry, record)| entry == record));
    assert_ne!(after[&key(70)].2, before[&key(70)].2);
    let report = made.report();
    assert_eq!((report.value_for_length, report.value_made), (0, 1));
    // A child whose key is longer takes its place.
    bench.remove_base(&[b'k', 11]);
    bench.put_base(&[b'k', 11, 0], &short, None);
    assert_eq!(made_for_lengths(&mut bench, "a longer key"), [key(10)]);
    // The same child, and the link to it states a longer aggregate.
    bench.remove_base(&[b'k', 11, 0]);
    bench.put_base(&[b'k', 11, 0], &short, Some(&[9; 9]));
    assert_eq!(
        made_for_lengths(&mut bench, "a longer aggregate"),
        [key(10)]
    );
    // A rotation: a node comes under that child, and the child goes
    // above the leaf. The leaf links nothing any more, and the record
    // above links a child with a longer key and a longer aggregate.
    bench.put_base(&[b'k', 12], &short, None);
    let above = bench.forest.find(bench.forest.base(), &[b'k', 11, 0]);
    let leaf = bench.forest.find(bench.forest.base(), &key(10)).unwrap();
    assert_eq!(bench.forest.above(leaf), above);
    assert_eq!(
        made_for_lengths(&mut bench, "a rotation"),
        [key(10), key(20)]
    );
    // A delete that lifts a node: the root goes, and a node from under
    // it takes its place with its value, which lies outside its record.
    // That one links two children now, and the record that linked it
    // one fewer.
    bench.remove_base(&key(40));
    let root = bench.forest.root(bench.forest.base()).unwrap();
    let lifted = bench.forest.key(root).to_vec();
    assert!(stand.contains_key(&lifted));
    let restated = made_for_lengths(&mut bench, "a node is lifted");
    assert!(restated.contains(&lifted) && restated.len() >= 2);
    // A group that changes records and no length makes no value page: a
    // value in a record gets other bytes of the same length.
    bench.put_base(&[b'k', 12], &[2; 20], None);
    assert_eq!(
        made_for_lengths(&mut bench, "no length"),
        [] as [Vec<u8>; 0]
    );
}

#[test]
fn an_entry_states_what_its_record_states_on_both_sides_of_the_longest_length_two_bytes_hold() {
    let mut bench = Bench::new(5, (1, 1));
    let node = vec![b'k', 5];
    // The length of Merk's record of a node that links one child whose
    // key has `key` bytes, by a link that states an aggregate of one
    // byte.
    let with_child = |value: usize, key: usize| {
        let lengths = Lengths {
            links: 1,
            child_keys: key,
            aggregates: 1,
            feature: SHORT_FEATURE.len(),
            value,
        };
        lengths.merk_record_len()
    };
    // A value with which the record has 65,534 bytes when the node links
    // a child whose key has two bytes: the longest length that two
    // bytes hold.
    let value = 65_534 - with_child(0, 2) as usize;
    assert_eq!(with_child(value, 2), 65_534);
    bench.put_base(&node, &vec![7; value], None);
    let made = bench.write_back(None);
    bench.holds(&made, "a long value");
    let stated = |bench: &Bench| outside(bench)[&node].1;
    assert!(stated(&bench).get().is_some_and(|len| len < 65_534));
    // The child comes, and others take its place: keys of two, three,
    // four and two bytes. The entry is made again where the two bytes
    // are others, and not from the bytes that stand for every longer
    // record to the same.
    let child = |len: usize| [&[b'k', 6][..], &[0u8; 2][..len - 2]].concat();
    let mut before: Option<Vec<u8>> = None;
    for (len, restated, states) in [
        (2, true, Some(65_534)),
        (3, true, None),
        (4, false, None),
        (2, true, Some(65_534)),
    ] {
        if let Some(before) = before.take() {
            bench.remove_base(&before);
        }
        bench.put_base(&child(len), b"in its record", Some(&[1]));
        before = Some(child(len));
        let what = format!("a child with a key of {len} bytes");
        let made = made_for_lengths(&mut bench, &what);
        assert_eq!(made, if restated { vec![node.clone()] } else { vec![] });
        assert_eq!(stated(&bench).get(), states, "{what}");
        assert_eq!(stated(&bench) == MerkLen::BY_ARITHMETIC, states.is_none());
    }
}

/// The key of the `at`th of `count` nodes that come in one group: in
/// the order of the keys, or in an order that goes through them by a
/// stride that has no divisor in common with their count.
fn layer_key(at: u32, count: u32, shuffled: bool) -> [u8; 4] {
    match shuffled {
        true => ((at * 7919 + 13) % count).to_be_bytes(),
        false => at.to_be_bytes(),
    }
}

impl Bench {
    /// Gives the root Merk a node that hosts a Merk, in the forest and
    /// in the model, and gives the key of the host.
    fn host_base(&mut self) -> Vec<u8> {
        self.host_base_at(b"host");
        b"host".to_vec()
    }

    /// Gives the root Merk a node under `host` that hosts a Merk, in
    /// the forest and in the model.
    fn host_base_at(&mut self, host: &[u8]) {
        let (base, kind) = (self.forest.base(), ValueKind([0, 0]));
        let node = self.forest.put(base, host, &[1; 20], kind, true);
        (self.model.entry(Vec::new()).or_default()).insert(host.to_vec(), vec![1; 20]);
        (self.hosts).insert(host.to_vec(), self.forest.host(node, 3));
    }

    /// Puts `value` under `key` in the Merk that the node under `host`
    /// hosts, in the forest and in the model.
    fn put_hosted(&mut self, host: &[u8], key: &[u8], value: &[u8]) {
        let merk = self.hosts[host];
        (self.forest).put(merk, key, value, ValueKind([0, 0]), true);
        (self.model.entry(host.to_vec()).or_default()).insert(key.to_vec(), value.to_vec());
    }
}

#[test]
fn a_group_that_makes_a_long_layer_looks_at_a_record_a_few_times_for_each_halving_of_its_page() {
    // Thousands of nodes come into one Merk in one group. Every record
    // of them begins in one page, that of the record that names the
    // first: the root Merk's first page, or the page of the host. That
    // page is cut until no page holds more than it may, and each cut
    // takes the subtree nearest to half of the page into a new page. The
    // layout counts the records it looks at for it: each record of a
    // page that is cut a few times. So the count is a few times the
    // records for each time that the pages are halved, and not what the
    // square of the records gives.
    for (count, shuffled, hosted) in [
        (4_096u32, false, false),
        (4_096, true, true),
        (16_384, false, true),
    ] {
        let mut bench = Bench::new(7, (1, 1));
        let host = hosted.then(|| {
            let host = bench.host_base();
            let made = bench.write_back(None);
            bench.holds(&made, "the host");
            host
        });
        for at in 0..count {
            let key = layer_key(at, count, shuffled);
            match &host {
                Some(host) => bench.put_hosted(host, &key, &[7; 20]),
                None => bench.put_base(&key, &[7; 20], None),
            }
        }
        let made = bench.write_back(None);
        let report = made.report();
        let what = format!("{count} records, {report:?}");
        // Every new page came by a cut, but the first of a store with no
        // page.
        assert_eq!(report.new, report.split + u64::from(!hosted), "{what}");
        assert!(report.split >= u64::from(count) / 64, "{what}");
        let halvings = u64::from(report.new.ilog2()) + 1;
        assert!(report.looked >= u64::from(count), "{what}");
        assert!(report.looked <= 4 * u64::from(count) * halvings, "{what}");
        bench.holds(&made, "the long layer");
        // The next group meets pages like any others: a node more looks
        // at no more records than two pages hold.
        match &host {
            Some(host) => bench.put_hosted(host, &[0xff; 4], &[7; 20]),
            None => bench.put_base(&[0xff; 4], &[7; 20], None),
        }
        let made = bench.write_back(None);
        assert!(made.report().looked <= 1024, "{:?}", made.report());
        bench.holds(&made, "a node more");
    }
}

/// What a write-back names: the commit it covers, the counter, the
/// images with their places, the nodes that moved, the pages that are
/// given up, the top pages, the root of the flat tree and the roots.
/// Two write-backs over the same pages that name the same leave the
/// same store.
pub(super) fn pages_named(made: &Made) -> impl PartialEq + std::fmt::Debug {
    let back = made.back();
    let images: Vec<_> = (back.images())
        .map(|((page, place), image)| (page, place, image[..].to_vec()))
        .collect();
    let moved: Vec<_> = (back.moved_nodes().iter())
        .map(|moved| (moved.identity, moved.place))
        .collect();
    (
        (back.covers(), back.counter()),
        images,
        moved,
        back.given_up().to_vec(),
        back.top_pages().to_vec(),
        back.flat_root(),
        made.roots().to_vec(),
    )
}

#[test]
fn a_pass_stands_still_before_a_page_that_one_group_filled_and_the_layout_is_the_one_with_no_pass()
{
    // One group brings thousands of nodes into one Merk, and a pass of
    // the relayout would begin with it. Every record of them lies in
    // one page, the one that the layout is about to cut, and so does
    // the root that the pass begins with: the pass takes nothing out of
    // that page and does not begin. So the layout is the one that is
    // made with no pass beside it, page for page and look for look. The
    // layout after it meets pages like any others: the pass begins and
    // takes every record.
    for hosted in [true, false] {
        let count = 4_096u32;
        let mut benches = [Bench::new(7, (1, 1)), Bench::new(7, (1, 1))];
        for bench in &mut benches {
            let host = hosted.then(|| {
                let host = bench.host_base();
                let made = bench.write_back(None);
                bench.holds(&made, "the host");
                host
            });
            for at in 0..count {
                let key = layer_key(at, count, true);
                match &host {
                    Some(host) => bench.put_hosted(host, &key, &[7; 20]),
                    None => bench.put_base(&key, &[7; 20], None),
                }
            }
        }
        let [with, without] = &mut benches;
        let mut pass = Pass::new();
        let alone = without.write_back(None);
        let made = with.write_back(Some((&mut pass, 200)));
        let report = made.report();
        let what = format!("hosted: {hosted}, {report:?}");
        assert_eq!(
            (report.relay_stood, report.relaid, report.relay_moved),
            (1, 0, 0),
            "{what}"
        );
        assert_eq!(
            (pass.begun(), pass.pages(), pass.held(), pass.waiting()),
            (0, 0, 0, 0),
            "{what}"
        );
        assert!(pages_named(&made) == pages_named(&alone), "{what}");
        let mut counted = alone.report();
        counted.relay_stood = 1;
        assert_eq!(report, counted);
        // By the count of the work: what the layout of a long layer
        // looks at with no pass.
        let halvings = u64::from(report.new.ilog2()) + 1;
        assert!(report.looked <= 4 * u64::from(count) * halvings, "{what}");
        with.holds(&made, "a long layer and a pass");
        let made = with.write_back(Some((&mut pass, 100_000)));
        let ways = with.holds(&made, "the pass after a long layer");
        let report = made.report();
        assert_eq!(
            (report.relay_stood, report.relay_moved),
            (0, ways.len() as u64),
            "{report:?}"
        );
        assert_eq!((pass.begun(), pass.waiting()), (1, 0));
        assert!(ways.iter().all(|way| pass.holds(way.page)));
    }
}

#[test]
fn a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after()
{
    // A root Merk of some pages with a host far from its root, written
    // back. Then one group brings a long layer into the Merk that the
    // host hosts: its records lie in the page of the host. A pass that
    // begins with this layout takes records of the root Merk from the
    // top, until the next that waits lies in that page: there it ends
    // the page that it fills and makes no more.
    let (base, count) = (600u32, 4_000u32);
    let mut bench = Bench::new(7, (1, 1));
    for at in 0..base {
        bench.put_base(&layer_key(at, base, true), &[7; 20], None);
    }
    let host = bench.host_base();
    let made = bench.write_back(None);
    bench.holds(&made, "the root Merk");
    for at in 0..count {
        bench.put_hosted(&host, &layer_key(at, count, true), &[7; 20]);
    }
    let mut pass = Pass::new();
    let made = bench.write_back(Some((&mut pass, 100)));
    let report = made.report();
    let mut summed = report;
    assert_eq!(report.relay_stood, 1, "{report:?}");
    assert!((1..100).contains(&report.relaid), "{report:?}");
    // No record of the long layer went with the pass: what it took is
    // of the root Merk.
    assert!(
        (1..=u64::from(base) + 1).contains(&report.relay_moved),
        "{report:?}"
    );
    assert_eq!((pass.begun(), pass.pages()), (1, report.relaid));
    assert!(pass.waiting() > 0);
    let halvings = u64::from(report.new.ilog2()) + 1;
    let all = u64::from(base + count) + 1;
    assert!(report.looked <= 4 * all * halvings, "{report:?}");
    let ways = bench.holds(&made, "a pass that stood still");
    // The pages that the pass holds are there, each once, and no page
    // waits twice.
    let there = |pass: &Pass, ways: &[Way]| {
        let held: BTreeSet<_> = (ways.iter())
            .filter(|way| pass.holds(way.page))
            .map(|way| way.page)
            .collect();
        assert_eq!(held.len(), pass.held());
        let queued = pass.queued();
        let once: BTreeSet<_> = queued.iter().copied().collect();
        assert_eq!(once.len(), queued.len(), "{queued:?}");
    };
    there(&pass, &ways);
    // Two groups more, each with a node beside the host that hosts a
    // Merk with a long layer: the pass comes to the page of that node
    // and stands still again, the same pass.
    for beside in [&b"hosu"[..], b"hosv"] {
        bench.host_base_at(beside);
        for at in 0..count {
            bench.put_hosted(beside, &layer_key(at, count, true), &[7; 20]);
        }
        let made = bench.write_back(Some((&mut pass, 100)));
        let report = made.report();
        summed.add(&report);
        assert_eq!((report.relay_stood, pass.begun()), (1, 1), "{report:?}");
        let ways = bench.holds(&made, "a pass that stood still again");
        there(&pass, &ways);
    }
    assert_eq!(summed.relay_stood, 3);
    // The layout after it holds no such page: the same pass goes on and
    // makes the pages that it is given, and then comes to its end. The
    // pass after it, which begins in the layout where that one ends,
    // takes every record.
    let made = bench.write_back(Some((&mut pass, 5)));
    let report = made.report();
    assert_eq!(
        (report.relay_stood, report.relaid, pass.begun()),
        (0, 5, 1),
        "{report:?}"
    );
    let ways = bench.holds(&made, "the pass goes on");
    there(&pass, &ways);
    let made = bench.write_back(Some((&mut pass, 100_000)));
    let ways = bench.holds(&made, "the pass at its end");
    assert_eq!(made.report().relay_stood, 0);
    assert_eq!((pass.begun(), pass.waiting()), (2, 0));
    assert!(ways.iter().all(|way| pass.holds(way.page)));
    assert_eq!(pass.held() as u64, bench.store.count_of(PageKind::Spine));
}

#[test]
fn a_pass_that_stood_still_through_several_layouts_takes_every_record_after_them_as_one_that_never_stood(
) {
    // The root Merk's root hosts a Merk. Each of three groups brings a
    // long layer into the page of that root: the first into the Merk it
    // hosts, the others each with a node that the root names and the
    // Merk which that node hosts. One forest is laid out with a pass,
    // which stands still in all three layouts and holds nothing after
    // any of them; its twin is laid out with no pass. Then a pass takes
    // both: the same pages and the same pass.
    let count = 2_500u32;
    let hosts = [&b"m"[..], b"t", b"c"];
    let mut benches = [Bench::new(7, (1, 1)), Bench::new(7, (1, 1))];
    for bench in &mut benches {
        bench.host_base_at(hosts[0]);
        let made = bench.write_back(None);
        bench.holds(&made, "the root");
    }
    let [with, without] = &mut benches;
    let (mut pass, mut twin) = (Pass::new(), Pass::new());
    for (round, host) in hosts.into_iter().enumerate() {
        for bench in [&mut *with, &mut *without] {
            if round > 0 {
                bench.host_base_at(host);
            }
            for at in 0..count {
                bench.put_hosted(host, &layer_key(at, count, true), &[7; 20]);
            }
        }
        let alone = without.write_back(None);
        let made = with.write_back(Some((&mut pass, 50)));
        let report = made.report();
        assert_eq!(
            (report.relay_stood, report.relaid, report.relay_moved),
            (1, 0, 0),
            "round {round}: {report:?}"
        );
        assert!(pages_named(&made) == pages_named(&alone), "round {round}");
        assert_eq!(pass, Pass::new(), "round {round}");
        with.holds(&made, "a pass that stands still again");
    }
    let alone = without.write_back(Some((&mut twin, 100_000)));
    let made = with.write_back(Some((&mut pass, 100_000)));
    assert_eq!(made.report().relay_stood, 0);
    assert!(pages_named(&made) == pages_named(&alone));
    assert_eq!(made.report(), alone.report());
    assert_eq!(pass, twin);
    let ways = with.holds(&made, "the pass after them");
    assert_eq!(made.report().relay_moved, ways.len() as u64);
    assert!(ways.iter().all(|way| pass.holds(way.page)));
    assert_eq!((pass.begun(), pass.waiting()), (1, 0));
    assert_eq!(pass.held() as u64, with.store.count_of(PageKind::Spine));
}

#[test]
fn a_pass_that_stands_still_makes_no_page_more_though_records_wait_under_the_page_before() {
    // A root Merk of 600 nodes, one of them a host, that one whole pass
    // relaid; the pass after it has made its first page. Then one group
    // brings a long layer into the Merk of the host. The page of the
    // host hangs from a record that the pass takes into the page it
    // fills next, and with the child of that record the pass stands
    // still: it ends that page and makes no other in this layout, though
    // it was given a hundred and records wait under its first page. The
    // twin, which gets no long layer, makes pages of them.
    let (base, count) = (600u32, 2_500u32);
    let host = layer_key(350, base, true);
    let mut benches = [Bench::new(7, (1, 1)), Bench::new(7, (1, 1))];
    let mut passes = [Pass::new(), Pass::new()];
    for (bench, pass) in benches.iter_mut().zip(&mut passes) {
        for at in 0..base {
            let key = layer_key(at, base, true);
            match key == host {
                true => bench.host_base_at(&key),
                false => bench.put_base(&key, &[7; 20], None),
            }
        }
        bench.write_back(None);
        bench.write_back(Some((&mut *pass, 100_000)));
        let made = bench.write_back(Some((&mut *pass, 1)));
        bench.holds(&made, "a pass, and the first page of the next");
        assert_eq!((pass.begun(), pass.waiting()), (2, 1));
    }
    let [with, without] = &mut benches;
    let [pass, twin] = &mut passes;
    // The nodes of the root Merk by the pages of their records: the
    // one page of the pass, and the nodes whose records lie in the
    // page of the host, which the group fills.
    let root_merk = with.forest.base();
    let keys: Vec<Vec<u8>> = (0..base)
        .map(|at| layer_key(at, base, true).to_vec())
        .collect();
    let page_of = |bench: &Bench, key: &[u8]| {
        let node = bench.forest.find(root_merk, key).expect("a node");
        bench.forest.place(node).expect("a place").page()
    };
    let below = |bench: &Bench, key: &[u8]| -> Vec<Vec<u8>> {
        let node = bench.forest.find(root_merk, key).expect("a node");
        (bench.forest.children(node).into_iter().flatten())
            .map(|child| bench.forest.key(child).to_vec())
            .collect()
    };
    let first = pass.queued();
    assert_eq!(first.len(), 1);
    let filled = page_of(with, &host);
    let crowded: BTreeSet<Vec<u8>> = (keys.iter())
        .filter(|key| page_of(with, key) == filled)
        .cloned()
        .collect();
    for at in 0..count {
        with.put_hosted(&host, &layer_key(at, count, true), &[7; 20]);
    }
    let alone = without.write_back(Some((&mut *twin, 100)));
    let made = with.write_back(Some((&mut *pass, 100)));
    let (free, report) = (alone.report(), made.report());
    assert_eq!(free.relay_stood, 0);
    assert!(free.relaid > 2, "{free:?}");
    assert_eq!((report.relay_stood, report.relaid), (1, 1), "{report:?}");
    // The first page and the page that it ended both wait, in that
    // order.
    let queued = pass.queued();
    assert_eq!((pass.begun(), queued.len()), (2, 2));
    assert_eq!(queued[0], first[0]);
    with.holds(&made, "a pass that ended the page it filled");
    // What this test rests on, said of the pages: a record of the
    // page that was ended names one that lay in the page which the
    // group filled, and that one is in no page of the pass. And a
    // record of the first page still names one that waits and lay
    // in another page: the pass had a record to take when it ended
    // its page, and made no page for it.
    let waits_under = |page, crowd: bool| {
        (keys.iter())
            .filter(|key| page_of(with, key) == page)
            .flat_map(|key| below(with, key))
            .any(|child| !pass.holds(page_of(with, &child)) && crowded.contains(&child) == crowd)
    };
    assert!(waits_under(queued[1], true));
    assert!(waits_under(queued[0], false));
}

#[test]
fn a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more(
) {
    // The page of the host holds its record and those of the nodes that
    // come into the Merk it hosts in one group; the pass begins with
    // the host, which is the root of the root Merk.
    for over in [0u32, 1] {
        let mut bench = Bench::new(7, (1, 1));
        let host = bench.host_base();
        let made = bench.write_back(None);
        bench.holds(&made, "the host");
        let count = 8 * Slot::PER_PAGE as u32 - 1 + over;
        for at in 0..count {
            bench.put_hosted(&host, &layer_key(at, count, true), &[7; 20]);
        }
        let mut pass = Pass::new();
        let made = bench.write_back(Some((&mut pass, 3)));
        let report = made.report();
        let stood = u64::from(over);
        assert_eq!(
            (report.relay_stood, report.relaid, pass.begun()),
            (stood, 3 * (1 - stood), 1 - stood),
            "{count} nodes, {report:?}"
        );
        bench.holds(&made, "a page at the bound");
    }
}

/// One group of new nodes in a hosted Merk, laid out and written back,
/// for whoever measures it: the variable `LAYER` holds the count of the
/// nodes, `key` or `shuffled` for their order, what each is (`items`
/// with a value of 20 bytes in its record, `values` with one of 441
/// bytes outside it, `trees`: a node that hosts a Merk with no node),
/// and `full` or `puts`: with `puts` the run ends before the group is
/// laid out, so that the two runs differ by the write-back. A number
/// behind them is how many pages a pass of the relayout, which begins
/// with this group, makes with it. Without the variable it does
/// nothing.
#[test]
#[ignore = "a run for a measurement: it needs the variable LAYER"]
fn a_long_layer_as_the_variable_asks_is_written_back() {
    let Ok(spec) = std::env::var("LAYER") else {
        return;
    };
    let mut parts = spec.split_whitespace();
    let mut part = || {
        parts
            .next()
            .expect("LAYER: count, order, what, full or puts")
    };
    let count: u32 = part().parse().expect("a count");
    let shuffled = part() == "shuffled";
    let what = part().to_string();
    let full = part() == "full";
    let relay: u32 = parts
        .next()
        .map_or(0, |pages| pages.parse().expect("pages of a pass"));
    let kind = ValueKind([0, 0]);
    let mut bench = Bench::new(7, (1, 1));
    let host = bench.host_base();
    bench.write_back(None);
    let merk = bench.hosts[&host];
    let value = match what.as_str() {
        "values" => vec![7u8; 441],
        _ => vec![7u8; 20],
    };
    for at in 0..count {
        let key = layer_key(at, count, shuffled);
        let node = bench.forest.put(merk, &key, &value, kind, true);
        if what == "trees" {
            bench.forest.host(node, 3);
        }
    }
    if !full {
        println!("LAYER {spec}: puts only");
        return;
    }
    let began = std::time::Instant::now();
    let mut pass = Pass::new();
    let made = match relay {
        0 => bench.write_back(None),
        pages => bench.write_back(Some((&mut pass, pages))),
    };
    println!(
        "LAYER {spec}: seconds={:.3} {:?}",
        began.elapsed().as_secs_f64(),
        made.report()
    );
}
