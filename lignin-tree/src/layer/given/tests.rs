//! A group of the layer is given to the maker as the forest's own group
//! is: the same forest is written to two stores, to one from its own
//! group and to the other through records of the layer, and after every
//! write-back the two hold the same images.

use std::{collections::HashMap, sync::Arc};

use lignin_format::{
    v2::{
        rows::{Columns, Row},
        spine::{Hosting, SpinePage, SpineRecord, ValueKind, INLINE_VALUE_MAX},
        Generation, Identity, NodePlace, PageNumber, Slot,
    },
    CommitVersion,
};
use lignin_store::v2::Pages;

use super::{Below, GivenError, HostedBelow, RootStated, RowStated, Stated, UnderBelow};
use crate::{
    layer::{
        Brought, Changed, Entry, Group, HostedMerk, Hosts, Key, Link, Part, Record, Root, Side,
        Small, Spare, Value,
    },
    maker::{
        forest::{BaseRow, Forest, MerkId},
        group::{
            Change, EntryBy, Group as MakerGroup, HostingBy, LinkBy, Named, RootKind, ValueBy,
        },
        lay_out,
        mem::MemStore,
        Made,
    },
};

/// A sequence of numbers from a seed, the same on every machine.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

const BASE: u64 = 1 << 39;

fn base_row() -> BaseRow {
    let row = Row::Namespace {
        prefix: &[0; 32],
        generation: Generation::new(BASE).unwrap(),
    };
    BaseRow {
        key: row.key().unwrap(),
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
    }
}

fn record_at(store: &MemStore, at: NodePlace) -> SpineRecord<'_> {
    let image = Pages::page(store, at.page()).expect("the page of a place");
    let page = SpinePage::from_opened(image).expect("a spine page");
    (page.record(at.slot()).expect("a slot")).expect("a record at the place")
}

/// The pages of a store as the epoch that a group is sealed over, with
/// a count of how often the record of a host was read.
struct Epoch<'a> {
    store: &'a MemStore,
    hosts_read: std::cell::Cell<usize>,
}

impl Below for Epoch<'_> {
    type Error = String;

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        Pages::moved(self.store, identity)
    }

    fn hosted(&self, host: Identity, at: NodePlace) -> Result<Vec<HostedBelow>, String> {
        self.hosts_read.set(self.hosts_read.get() + 1);
        let record = record_at(self.store, at);
        assert_eq!(record.identity().unwrap(), host, "the host's own record");
        let Hosting::Merks(merks) = record.hosting().map_err(|error| error.to_string())? else {
            return Ok(Vec::new());
        };
        let hosted = merks.iter().map(|merk| {
            let root = merk.root.map(|at| Named {
                identity: record_at(self.store, at).identity().unwrap(),
                at: Some(at),
            });
            Ok(HostedBelow {
                tree_type: merk.tree_type,
                generation: merk.generation,
                unlinked: merk.unlinked,
                root,
            })
        });
        hosted.collect()
    }

    fn follows(&self, value: &[u8], value_hash: &[u8; 32]) -> bool {
        *value_hash == made_of(value)
    }

    fn goes_without(&self, identity: Identity, at: NodePlace) -> Result<bool, String> {
        let record = record_at(self.store, at);
        assert_eq!(
            record.identity().unwrap(),
            identity,
            "the node's own record"
        );
        Ok(record
            .value_hash()
            .map_err(|error| error.to_string())?
            .is_none())
    }

    fn under(&self, _: &[u8; 32]) -> Result<Option<UnderBelow>, String> {
        Err("the test states every root with its place".to_owned())
    }
}

/// The hash that the test's reader of pages makes of a value alone.
fn made_of(value: &[u8]) -> [u8; 32] {
    let mut hash = [0xEE; 32];
    hash[0] = value.len() as u8;
    hash[1] = value.first().copied().unwrap_or(0);
    hash[2] = value.last().copied().unwrap_or(0);
    hash
}

/// A forest and the two stores it is written to.
struct Twin {
    forest: Forest,
    merks: Vec<MerkId>,
    keys: Vec<(usize, Vec<u8>)>,
    direct: MemStore,
    through: MemStore,
    /// The place of every node in the epoch below, and in the one
    /// before it.
    now: HashMap<Identity, NodePlace>,
    before: HashMap<Identity, NodePlace>,
    groups: u64,
    random: Seeded,
    /// How many places were given as they were one epoch before, how
    /// many roots of hosted Merks were left unsaid, and how many
    /// records of hosts the sealing read.
    stale: usize,
    unsaid: usize,
    hosts_read: usize,
    entries: usize,
    /// How many entries were of a record that goes without the hash of
    /// its value.
    without: usize,
}

impl Twin {
    fn new(seed: u64) -> Self {
        let forest = Forest::new(Generation::new(BASE).unwrap(), base_row());
        let merks = vec![forest.base()];
        Self {
            forest,
            merks,
            keys: Vec::new(),
            direct: MemStore::new(),
            through: MemStore::new(),
            now: HashMap::new(),
            before: HashMap::new(),
            groups: 0,
            random: Seeded(seed),
            stale: 0,
            unsaid: 0,
            hosts_read: 0,
            entries: 0,
            without: 0,
        }
    }

    fn put(&mut self, merk: usize, key: &[u8], value: &[u8]) {
        let kind = ValueKind([
            value.first().copied().unwrap_or(0),
            value.get(1).copied().unwrap_or(0),
        ]);
        // One value in three has a hash that is not made of it alone,
        // and a value that lies outside its record always states its
        // hash.
        let keeps = self.random.below(3) == 0 || value.len() > INLINE_VALUE_MAX;
        self.forest.put(self.merks[merk], key, value, kind, keeps);
        if !self.keys.contains(&(merk, key.to_vec())) {
            self.keys.push((merk, key.to_vec()));
        }
    }

    /// A place as the layer may have it: the node's place in the epoch
    /// below, or the one it had an epoch before.
    fn hint(&mut self, node: Named) -> Option<NodePlace> {
        if self.random.below(2) == 0 {
            return node.at;
        }
        let before = self.before.get(&node.identity).copied();
        self.stale += usize::from(before != node.at);
        before
    }

    fn link(&mut self, link: Option<LinkBy<'_>>) -> Option<Link> {
        let link = link?;
        Some(Link {
            child: Some(link.child.identity),
            hint: self.hint(link.child),
            key: Key::new(&vec![7; usize::from(link.key_len)]),
            side: Side {
                hash: *link.hash,
                heights: (link.heights.left, link.heights.right),
                aggregate: Small::new(link.aggregate),
            },
        })
    }

    /// The entry of the layer that says what `entry` says, and what it
    /// states of the roots of hosted Merks.
    fn entry(&mut self, entry: &EntryBy<'_>, stated: &mut Stated) -> Entry {
        let cell = self.hint(Named {
            identity: entry.identity,
            at: entry.at,
        });
        let blank = |cell| Record {
            key: Key::new(b""),
            feature: Small::new(b""),
            value_hash: [0; 32],
            kv_hash: [0; 32],
            left: None,
            right: None,
            value: Value::Cell,
            value_len: 0,
            cell,
            brought: Brought::default(),
            hosts: Hosts::Cell,
            changed: Changed::default(),
            other_length: false,
            spare: Spare::default(),
        };
        match entry.change {
            Change::Removed => Entry::Removed(Arc::new((Key::new(b""), cell))),
            Change::Hashes {
                left,
                right,
                value_hash,
            } => {
                // The layer holds the whole record of such a node, so
                // the hashes that the group did not change are the
                // page's.
                let page = record_at(&self.through, entry.at.expect("a record below"));
                let side = |stated: Option<&[u8; 32]>, page: Option<[u8; 32]>| {
                    let hash = stated.copied().or(page)?;
                    Some(Link {
                        child: None,
                        hint: None,
                        key: Key::new(b""),
                        side: Side {
                            hash,
                            heights: (0, 0),
                            aggregate: Small::new(b""),
                        },
                    })
                };
                let of_page =
                    |link: Option<lignin_format::v2::spine::Link<'_>>| link.map(|link| *link.hash);
                let mut record = blank(cell);
                record.left = side(left, of_page(page.left().unwrap()));
                record.right = side(right, of_page(page.right().unwrap()));
                // A record below that goes without the hash of its
                // value has the hash that is made of the value, which
                // the layer holds like any other.
                let kept = page.value_hash().unwrap().copied();
                record.value_hash = (value_hash.copied().or(kept)).unwrap_or([0xEE; 32]);
                self.without += usize::from(value_hash.is_none() && kept.is_none());
                Entry::Hashes(Arc::new(record))
            }
            Change::Record(by) => {
                let mut record = blank(cell);
                record.key = Key::new(by.key);
                record.feature = Small::new(by.feature);
                record.value_hash = match (by.value_hash, by.value) {
                    (Some(hash), _) => *hash,
                    (None, ValueBy::Stated(bytes, _)) => made_of(bytes),
                    // The value is the record's below, and so is the
                    // hash that is made of it.
                    (None, ValueBy::Kept) => [0xEE; 32],
                };
                self.without += usize::from(by.value_hash.is_none());
                record.left = self.link(by.left);
                record.right = self.link(by.right);
                record.value = match by.value {
                    ValueBy::Kept => Value::Cell,
                    ValueBy::Stated(bytes, kind) => {
                        assert_eq!(bytes.first().copied().unwrap_or(0), kind.0[0]);
                        Value::Bytes(Arc::from(bytes))
                    }
                };
                record.hosts = match by.hosting {
                    HostingBy::Kept => Hosts::Cell,
                    HostingBy::Nothing => Hosts::these(Vec::new()),
                    HostingBy::Under => unreachable!("the forest makes none"),
                    HostingBy::Merks(merks) => {
                        // What the record of the host has below, where
                        // it has one: a Merk whose root is the same
                        // there is left unsaid one time in two.
                        let below = entry.at.map(|at| {
                            let epoch = Epoch {
                                store: &self.through,
                                hosts_read: Default::default(),
                            };
                            epoch.hosted(entry.identity, at).unwrap()
                        });
                        let mut hosted = Vec::new();
                        for merk in merks {
                            let same = below.as_ref().is_some_and(|below| {
                                below.iter().any(|known| {
                                    known.generation == merk.generation
                                        && known.root == merk.root
                                        && known.tree_type == merk.tree_type
                                        && known.unlinked == merk.unlinked
                                })
                            });
                            let unsaid = same && self.random.below(2) == 0;
                            self.unsaid += usize::from(unsaid);
                            if !unsaid {
                                let root = merk.root.map(|root| Root {
                                    identity: root.identity,
                                    hint: self.hint(root),
                                    key: Key::new(b""),
                                });
                                stated.rooted(merk.generation, root);
                                stated.unlinked(merk.generation, merk.unlinked);
                            }
                            hosted.push(HostedMerk {
                                subtree: [0; 32],
                                generation: merk.generation,
                                tree_type: (!unsaid).then(|| Small::new(&[merk.tree_type])),
                            });
                        }
                        Hosts::these(hosted)
                    }
                };
                Entry::Record(Arc::new(record))
            }
        }
    }

    fn made(store: &mut MemStore, group: &impl MakerGroup) -> Made {
        let layout = lay_out(store, store.flat_root(), group).expect("a layout");
        let written = layout.write(store).expect("the pages are written");
        let made = written.name_top(store).expect("the top is named");
        store
            .carry_out(made.back())
            .expect("the write-back is carried out");
        made
    }

    /// Writes the forest's changes to both stores and holds them equal.
    fn write_back(&mut self) {
        self.groups += 1;
        let covers = CommitVersion::new(self.groups).unwrap();
        let forest = std::mem::replace(
            &mut self.forest,
            Forest::new(Generation::new(BASE).unwrap(), base_row()),
        );
        let own = forest.group(covers);
        // The same group as the layer has it.
        let mut stated = Stated::default();
        let mut part = Part::default();
        for entry in own.entries() {
            let laid = self.entry(&entry, &mut stated);
            part.put(entry.identity, laid);
            stated.node(entry.identity, entry.generation);
            self.entries += 1;
        }
        for root in own.roots() {
            let named = root.root.map(|named| Root {
                identity: named.identity,
                hint: self.hint(named),
                key: Key::new(b""),
            });
            stated.rooted(root.generation, named);
            let row = root.row.map(|row| RowStated {
                key: row.key.into(),
                tree_type: row.tree_type,
                columns: row.columns,
                unlinked: row.unlinked,
            });
            stated.root(
                root.generation,
                RootStated {
                    kind: root.kind,
                    own_value_pages: root.own_value_pages,
                    prefix: None,
                    row,
                },
            );
        }
        stated.commit(covers, own.counter());
        let mut group = Group::default();
        group.lay(part);
        let through = {
            let epoch = Epoch {
                store: &self.through,
                hosts_read: Default::default(),
            };
            let given = stated.seal(&group, &epoch).expect("the group is given");
            self.hosts_read += epoch.hosts_read.get();
            let mut store = std::mem::replace(&mut self.through, MemStore::new());
            // The store is read while the group is laid out, and the
            // group borrows no store: the epoch's reads are done.
            let made = Self::made(&mut store, &given);
            self.through = store;
            made
        };
        let direct = Self::made(&mut self.direct, &own);
        drop(own);
        self.forest = forest;
        self.forest.taken(&direct);
        assert_eq!(
            format!("{:?}", direct.back().moved_nodes()),
            format!("{:?}", through.back().moved_nodes()),
            "the nodes that were given a place, group {}",
            self.groups
        );
        let numbers: Vec<_> = Pages::numbers(&self.direct).collect();
        assert_eq!(numbers, Pages::numbers(&self.through).collect::<Vec<_>>());
        for number in numbers {
            let (one, other) = (
                Pages::page(&self.direct, number).unwrap(),
                Pages::page(&self.through, number).unwrap(),
            );
            assert!(
                one[..] == other[..],
                "page {number:?} after group {}",
                self.groups
            );
        }
        self.before = self.now.clone();
        for moved in direct.back().moved_nodes() {
            self.now.insert(moved.identity, moved.place);
        }
    }
}

fn key_of(random: &mut Seeded) -> Vec<u8> {
    let len = 1 + random.below(24) as usize;
    (0..len).map(|_| b'a' + random.below(20) as u8).collect()
}

fn value_of(random: &mut Seeded) -> Vec<u8> {
    let len = match random.below(12) {
        0 => 200 + random.below(3_000) as usize,
        1 => 0,
        _ => 1 + random.below(120) as usize,
    };
    (0..len)
        .map(|at| (at as u8) ^ random.below(250) as u8)
        .collect()
}

#[test]
fn a_group_of_the_layer_gives_the_maker_the_pages_that_the_forests_own_group_gives() {
    let mut twins = 0;
    let (mut stale, mut unsaid, mut hosts_read, mut entries, mut without) = (0, 0, 0, 0, 0);
    for seed in 1..=6u64 {
        let mut twin = Twin::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for round in 0..40 {
            let writes = 1 + twin.random.below(if round == 0 { 300 } else { 40 });
            for _ in 0..writes {
                let merk = twin.random.below(twin.merks.len() as u64) as usize;
                match twin.random.below(10) {
                    // A node of the Merk hosts another: a new node, or
                    // one that hosts already, up to three.
                    0 if twin.merks.len() < 16 => {
                        let hosting = (twin.keys.iter())
                            .find(|(of, key)| {
                                let node = twin.forest.find(twin.merks[*of], key);
                                node.is_some_and(|node| twin.forest.hosts(node) != 0)
                            })
                            .cloned();
                        let (merk, key) = match hosting {
                            Some(host) if twin.random.below(2) == 0 => host,
                            _ => (merk, key_of(&mut twin.random)),
                        };
                        let value = value_of(&mut twin.random);
                        twin.put(merk, &key, &value);
                        let node = twin.forest.find(twin.merks[merk], &key).unwrap();
                        if twin.forest.hosts(node) < 3 {
                            let hosted = twin.forest.host(node, 5);
                            twin.merks.push(hosted);
                        }
                    }
                    1 | 2 if !twin.keys.is_empty() => {
                        let at = twin.random.below(twin.keys.len() as u64) as usize;
                        let (merk, key) = twin.keys[at].clone();
                        let id = twin.merks[merk];
                        let hosts = (twin.forest.find(id, &key))
                            .is_some_and(|node| twin.forest.hosts(node) != 0);
                        // A host stays: the Merks under it are written
                        // to by their place in the test's list.
                        if !hosts && twin.forest.remove(id, &key) {
                            twin.keys.swap_remove(at);
                        }
                    }
                    3 | 4 if !twin.keys.is_empty() => {
                        let at = twin.random.below(twin.keys.len() as u64) as usize;
                        let (merk, key) = twin.keys[at].clone();
                        let value = value_of(&mut twin.random);
                        twin.put(merk, &key, &value);
                    }
                    _ => {
                        let key = key_of(&mut twin.random);
                        let value = value_of(&mut twin.random);
                        twin.put(merk, &key, &value);
                    }
                }
            }
            twin.write_back();
        }
        twins += 1;
        stale += twin.stale;
        unsaid += twin.unsaid;
        hosts_read += twin.hosts_read;
        entries += twin.entries;
        without += twin.without;
        assert!(
            twin.merks.len() > 4,
            "Merks that nodes host: {}",
            twin.merks.len()
        );
    }
    assert_eq!(twins, 6);
    // What the test rests on is there: places that were one epoch old,
    // roots that only the record below said, and entries enough.
    assert!(
        stale > 500,
        "places given as they were an epoch before: {stale}"
    );
    assert!(unsaid > 20, "roots of hosted Merks left unsaid: {unsaid}");
    assert!(
        hosts_read > 20,
        "records of hosts read at the sealing: {hosts_read}"
    );
    assert!(entries > 5_000, "entries: {entries}");
    assert!(
        without > 1_000,
        "entries of records that go without a hash: {without}"
    );
}

#[test]
fn a_group_that_cannot_be_given_is_refused_by_name() {
    let identity = |n: u64| Identity::new(n).unwrap();
    let generation = Generation::new(BASE).unwrap();
    let store = MemStore::new();
    let epoch = Epoch {
        store: &store,
        hosts_read: Default::default(),
    };
    let record = |left: Option<Link>, value: Value| Record {
        key: Key::new(b"k"),
        feature: Small::new(b""),
        value_hash: [1; 32],
        kv_hash: [2; 32],
        left,
        right: None,
        value,
        value_len: 1,
        cell: None,
        brought: Brought::default(),
        hosts: Hosts::Cell,
        changed: Changed::default(),
        other_length: false,
        spare: Spare::default(),
    };
    let link = |child: Option<Identity>| Link {
        child,
        hint: None,
        key: Key::new(b"c"),
        side: Side {
            hash: [3; 32],
            heights: (0, 0),
            aggregate: Small::new(b""),
        },
    };
    let bytes = || Value::Bytes(Arc::from(&b"v"[..]));
    let seal = |entries: Vec<(u64, Entry)>, named: &[u64], commit: bool, covered: Option<u64>| {
        let mut stated = Stated::default();
        if let Some(covered) = covered {
            stated.over(crate::layer::Counter::at(identity(covered)));
        }
        // The root Merk, with no node: what names it is stated, so that
        // the epoch below is not asked for it.
        let base = Generation::new(BASE + 1).unwrap();
        let of = Row::Namespace {
            prefix: &[0; 32],
            generation: base,
        };
        stated.rooted(base, None);
        stated.root(
            base,
            RootStated {
                kind: RootKind::Base,
                own_value_pages: false,
                prefix: None,
                row: Some(RowStated {
                    key: of.key().unwrap().into(),
                    tree_type: 0,
                    columns: Columns::default(),
                    unlinked: false,
                }),
            },
        );
        let mut part = Part::default();
        for (node, entry) in entries {
            part.put(identity(node), entry);
        }
        for node in named {
            stated.node(identity(*node), generation);
        }
        if commit {
            stated.commit(CommitVersion::new(1).unwrap(), crate::layer::Counter::NONE);
        }
        let mut group = Group::default();
        group.lay(part);
        stated.seal(&group, &epoch).map(|given| given.len())
    };
    let sealed = |entries, named: &[u64], commit| seal(entries, named, commit, None);
    let whole = |record: Record| Entry::Record(Arc::new(record));
    assert_eq!(sealed(Vec::new(), &[], false), Err(GivenError::NoCommit));
    // A group whose commits say nothing of the root Merk, over an epoch
    // that does not know it either.
    let mut unbased = Stated::default();
    unbased.commit(CommitVersion::new(1).unwrap(), crate::layer::Counter::NONE);
    let nothing = Group::default();
    assert_eq!(
        unbased.seal(&nothing, &epoch).map(|given| given.len()),
        Err(GivenError::NoBase)
    );
    unbased.based([0; 32]);
    assert_eq!(
        unbased.seal(&nothing, &epoch).map(|given| given.len()),
        Err(GivenError::Below(
            "the test states every root with its place".into()
        ))
    );
    assert_eq!(
        sealed(Vec::new(), &[4], true),
        Err(GivenError::NoEntry(identity(4)))
    );
    let by_key = whole(record(Some(link(None)), bytes()));
    assert_eq!(
        sealed(vec![(4, by_key)], &[4], true),
        Err(GivenError::Unnamed(identity(4)))
    );
    let no_place = whole(record(Some(link(Some(identity(9)))), bytes()));
    assert_eq!(
        sealed(vec![(4, no_place)], &[4], true),
        Err(GivenError::NoPlace(identity(9)))
    );
    let kept = whole(record(None, Value::Cell));
    assert_eq!(
        sealed(vec![(4, kept)], &[4], true),
        Err(GivenError::NoRecordBelow(identity(4)))
    );
    let hashes = Entry::Hashes(Arc::new(record(None, bytes())));
    assert_eq!(
        sealed(vec![(4, hashes)], &[4], true),
        Err(GivenError::NoRecordBelow(identity(4)))
    );
    // A node that the group made and removed is no entry, and a child
    // with an entry needs no place.
    let gone = Entry::Removed(Arc::new((Key::new(b"g"), None)));
    let parent = whole(record(Some(link(Some(identity(5)))), bytes()));
    let child = whole(record(None, bytes()));
    assert_eq!(
        sealed(vec![(4, parent), (5, child), (6, gone)], &[4, 5, 6], true),
        Ok(2)
    );
    // A node that the epoch below covers has its record there: its
    // removal goes by its place, and is refused with none.
    let gone = || Entry::Removed(Arc::new((Key::new(b"g"), None)));
    let parent = || whole(record(Some(link(Some(identity(5)))), bytes()));
    let child = || whole(record(None, bytes()));
    let entries = || vec![(4, parent()), (5, child()), (6, gone())];
    assert_eq!(
        seal(entries(), &[4, 5, 6], true, Some(6)),
        Err(GivenError::NoPlace(identity(6)))
    );
    assert_eq!(seal(entries(), &[4, 5, 6], true, Some(5)), Ok(2));
    // A child that the layer holds an entry of which no commit named:
    // that entry changed nothing of the record of its page, and says
    // where the record lies.
    let place = NodePlace::new(PageNumber::new(3).unwrap(), Slot::new(1).unwrap());
    let unnamed = || {
        Entry::Hashes(Arc::new(Record {
            cell: Some(place),
            ..record(None, Value::Cell)
        }))
    };
    assert_eq!(
        sealed(vec![(4, parent()), (5, unnamed())], &[4], true),
        Ok(1)
    );
    let nowhere = Entry::Hashes(Arc::new(record(None, Value::Cell)));
    assert_eq!(
        sealed(vec![(4, parent()), (5, nowhere)], &[4], true),
        Err(GivenError::NoPlace(identity(5)))
    );
}
