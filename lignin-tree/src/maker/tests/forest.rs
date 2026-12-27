//! The forest in memory that states its changes as a group: what it
//! holds is what the pages hold after every group.

use std::collections::{BTreeMap, HashMap};

use lignin_format::{
    v2::{
        rows::Row,
        spine::{Link, ValueKind},
        Columns, Generation, Identity, PageKind,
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
