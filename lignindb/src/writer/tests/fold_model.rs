//! The fold of the commits of a group ([`fold`]) held to a plain model,
//! over every short history of a small store.
//!
//! The store has two keys under every tree, trees up to [`LEVELS`]
//! deep, and two sorts of tree: one that keeps nodes alone, and one
//! that keeps flat records beside them, where a record takes the node
//! under its key. A node hosts one Merk, or in a wide store up to
//! [`PLACES`], each at a place of its own ([`step`]). The model is a
//! map of the Merks that stand, by their path ([`World::truth`]). Each operation is one commit: it changes
//! the map, and it states what the writer is to state of it
//! ([`World::apply`]), in the entries of the log. A hand-over folds
//! the commits that are outstanding, gives the maker of the model what
//! stays, and holds the pages that come of it to the map
//! ([`World::hand_over`]); every commit is tried, as a build with
//! debug assertions tries it ([`World::tried`]).
//!
//! # What a commit states
//!
//! - **W1.** The nodes that it wrote, each behind the entry of its
//!   Merk: a whole record with the Merks that the node hosts, or that
//!   it is removed.
//! - **W2. The tie.** Of every hosted Merk that it states a node of,
//!   the node that hosts it, behind the entry of that node's Merk, and
//!   so on up to the base Merk or to a Merk that stands by its entry.
//!   A write that changes a hash states these anyway, as the hashes
//!   that go up. One that changes none states them all the same.
//! - **W3. The top that stands no more**, and nothing of what is below
//!   it: the removal of the node that hosted it, or the record of that
//!   node without it; the removal of its entry; and its drop record
//!   where it was committed, also where it holds no node.
//! - **W4.** A flat record that takes the node of a host states the
//!   entry of the Merk, which no element hosts from then on.
//! - **W7.** A drop of a hosted Merk by its prefix alone, which leaves
//!   the record of its host naming it, is no commit.
//!
//! # The rules that are taken out
//!
//! Each [`Plant`] takes one rule out, and the search has to come to a
//! history that shows it ([`each_rule_that_is_taken_out_is_found`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::fold::{fold, Folded, Folding, Named, Said, Stood, Told};

mod driven;

type G = u32;
type N = u32;
type Key = u8;
type Path = Vec<Key>;

/// The keys under a tree.
const KEYS: [Key; 2] = [0, 1];
/// The base Merk.
const BASE: G = 1;
/// The Merks that one node hosts, at most.
const PLACES: u8 = 3;

/// The step of a path to the Merk at `place` under the node `key`:
/// the place and the key in one number. At place 0 it is the key.
fn step(key: Key, place: u8) -> Key {
    place << 4 | key
}

/// The key of the node that hosts the Merk which `step` leads to.
fn node_key(step: Key) -> Key {
    step & 0x0F
}

/// The place of the Merk that `step` leads to, among those of its
/// node.
fn place(step: Key) -> u8 {
    step >> 4
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Sort {
    /// A tree whose data is its nodes.
    Nodes,
    /// A tree that keeps flat records beside its nodes.
    Records,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Element {
    Item(u8),
    Tree(Sort),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Node {
    id: N,
    element: Element,
    /// No node of its Merk links it: the pages keep it as a flat row.
    unlinked: bool,
}

/// A Merk that stands.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Merk {
    merk: G,
    sort: Sort,
    /// Whether an element hosts it. One that no element hosts stands
    /// by its entry.
    hosted: bool,
    nodes: BTreeMap<Key, Node>,
    records: BTreeSet<Key>,
}

/// A node as the pages of the model have it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Paged {
    key: Key,
    element: Element,
    hosts: Vec<G>,
}

/// The pages of the model: the Merks by their generations, with their
/// nodes by identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Pages {
    merks: BTreeMap<G, BTreeMap<N, Paged>>,
    /// The flat rows, by the generation of their Merk.
    rows: BTreeSet<(G, Key)>,
    /// The entries among the namespaces, but the base Merk's.
    entries: BTreeSet<G>,
}

impl Named<G, N> for Pages {
    fn hosted(&self, node: N) -> Option<Vec<G>> {
        let found = self.merks.values().find_map(|nodes| nodes.get(&node));
        found.map(|paged| paged.hosts.clone())
    }

    fn entered(&self, merk: G) -> bool {
        self.entries.contains(&merk)
    }
}

impl Pages {
    /// The Merks that the hosts lead to from `roots`.
    fn reached(&self, roots: impl IntoIterator<Item = G>) -> BTreeSet<G> {
        let mut reached = BTreeSet::new();
        let mut ahead: Vec<G> = roots.into_iter().collect();
        while let Some(merk) = ahead.pop() {
            if reached.insert(merk) {
                let nodes = self.merks.get(&merk).into_iter().flatten();
                ahead.extend(nodes.flat_map(|(_, paged)| paged.hosts.iter().copied()));
            }
        }
        reached
    }
}

/// One commit, as the writer states it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Commit {
    said: Vec<Said<G, N>>,
    /// The flat records that it put, by the generation of their Merk.
    rows: Vec<(G, Key)>,
}

/// A rule that is taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plant {
    /// None: the design as it is.
    Nothing,
    /// W2: a commit that changes no hash states no tie.
    NoTie,
    /// W4: a record over a host states no entry of the Merk.
    NoEntry,
    /// W7: a drop of a hosted Merk by its prefix alone is taken.
    DropAlone,
    /// The entry of a record that no node links stays in the group
    /// for a Merk that stands no more.
    UnlinkedStays,
    /// A Merk that stands no more is named in the node that is under
    /// the key of its host now, in whatever Merk stands under the
    /// prefix now.
    NamedByPrefix,
    /// The way is brought to a node that a commit stated with nothing
    /// over it, in every Merk that the commits name.
    WayForEvery,
    /// A Merk stands where the last view has a Merk under its prefix.
    StandsByPrefix,
    /// A move that leaves the node of the old host states nothing of
    /// that node.
    OldHostUnstated,
    /// A whole record of a node states what its cell in the pages
    /// hosts, also a Merk that a move took from under it since.
    StaleCell,
    /// The removal of a host with no drop of the Merk under it states
    /// nothing of that Merk: no drop record of one that holds
    /// nothing, and no entry of one that holds a node or a record.
    RemovedHostUnsaid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    /// A tree under a key that holds nothing.
    Make(Path, Key, Sort),
    /// The first Merk of a tree that has none.
    Enter(Path),
    /// An item under a key that holds nothing or an item; `true` where
    /// it changes the value of the item and none of its hashes.
    Write(Path, Key, bool),
    /// A record that no node links, in a tree that keeps flat records.
    Unlinked(Path, Key),
    /// The item under a key left with nothing over it, in a tree that
    /// keeps flat records: the node that linked it is written with no
    /// link to it. With `true` the item is put as it was, and no
    /// commit states a node that is put as it was; with `false` the
    /// change set does not name it, and writes the other node.
    Unlink(Path, Key, bool),
    /// An item over a tree.
    ItemOver(Path, Key),
    /// A flat record under the key of a node, which it takes.
    RecordOver(Path, Key),
    /// The node under a key removed; `false` where it hosts a Merk and
    /// the batch does not drop the Merk with it: one that holds
    /// nothing leaves all the same, and one that holds a node or a
    /// record stands on, hosted by no element.
    Remove(Path, Key, bool),
    /// A Merk dropped by its prefix alone.
    DropByPrefix(Path),
    /// The tree under a key moved to the other key; `true` where the
    /// node of the old host stays, as a tree that hosts nothing.
    Move(Path, Key, bool),
    /// The node of a tree written again, whole, with what it hosts.
    PutAgain(Path, Key),
    /// A Merk cleared.
    Clear(Path),
    /// One of several Merks of a node dropped, and the node put with
    /// the rest.
    Leave(Path),
    /// A transaction that is rolled back: it takes a generation and an
    /// identity, and states nothing.
    RollBack,
}

#[derive(Debug, Clone)]
struct World {
    /// The plain model: the Merks that stand, by their path.
    truth: BTreeMap<Path, Merk>,
    /// What the last view has under a path, as the writer's table of
    /// today keeps it: a Merk stays there when one above it leaves.
    /// Read by the plants that decide by prefix.
    view: BTreeMap<Path, Option<G>>,
    /// The path that a Merk was entered under.
    entered: BTreeMap<G, Path>,
    pages: Pages,
    /// The commits since the last hand-over.
    out: Vec<Commit>,
    /// The key and the element of each node, as the newest commit
    /// wrote it.
    wrote: BTreeMap<N, (Key, Element)>,
    unlinked: BTreeSet<N>,
    /// The nodes that an outstanding commit stated with nothing over
    /// them.
    alone: BTreeSet<N>,
    next: (G, N),
    levels: usize,
    /// How many Merks a node hosts at most.
    places: u8,
}

fn below(path: &[Key], key: Key) -> Path {
    path.iter().copied().chain([key]).collect()
}

impl World {
    fn new(levels: usize) -> Self {
        let base = Merk {
            merk: BASE,
            sort: Sort::Nodes,
            hosted: false,
            nodes: BTreeMap::new(),
            records: BTreeSet::new(),
        };
        let mut pages = Pages::default();
        pages.merks.insert(BASE, BTreeMap::new());
        Self {
            truth: BTreeMap::from([(Path::new(), base)]),
            view: BTreeMap::from([(Path::new(), Some(BASE))]),
            entered: BTreeMap::from([(BASE, Path::new())]),
            pages,
            out: Vec::new(),
            wrote: BTreeMap::new(),
            unlinked: BTreeSet::new(),
            alone: BTreeSet::new(),
            next: (BASE + 1, 1),
            levels,
            places: 1,
        }
    }

    /// The same store, with nodes that host up to `places` Merks.
    fn with_places(mut self, places: u8) -> Self {
        self.places = places;
        self
    }

    /// The paths of the Merks that stand under the node `key` of the
    /// Merk at `path`, in the order of their places.
    fn under(&self, path: &[Key], key: Key) -> Vec<Path> {
        let places = (0..PLACES).map(|place| below(path, step(key, place)));
        places.filter(|at| self.truth.contains_key(at)).collect()
    }

    /// Whether the Merk at `at` holds a node or a record.
    fn holds(&self, at: &[Key]) -> bool {
        let merk = &self.truth[at];
        !merk.nodes.is_empty() || !merk.records.is_empty()
    }

    /// The Merks that the node `key` of the Merk at `path` hosts, in
    /// the order of their places.
    fn hosted(&self, path: &[Key], key: Key) -> Vec<G> {
        let hosted = |at: &Path| self.truth.get(at).filter(|merk| merk.hosted);
        let under = self.under(path, key);
        under
            .iter()
            .filter_map(hosted)
            .map(|merk| merk.merk)
            .collect()
    }

    fn merk(&mut self) -> G {
        self.next.0 += 1;
        self.next.0 - 1
    }

    fn node(&mut self) -> N {
        self.next.1 += 1;
        self.next.1 - 1
    }

    /// The operations that the store takes as it stands.
    fn ops(&self, plant: Plant) -> Vec<Op> {
        let mut ops = vec![Op::RollBack];
        for (path, merk) in &self.truth {
            for key in KEYS {
                let under = self.under(path, key);
                let other = KEYS[usize::from(key == KEYS[0])];
                let free = |key: Key| {
                    !merk.nodes.contains_key(&key)
                        && !merk.records.contains(&key)
                        && self.under(path, key).is_empty()
                };
                match merk.nodes.get(&key) {
                    None if free(key) => {
                        if path.len() < self.levels {
                            ops.push(Op::Make(path.clone(), key, Sort::Nodes));
                            ops.push(Op::Make(path.clone(), key, Sort::Records));
                        }
                        ops.push(Op::Write(path.clone(), key, false));
                        if merk.sort == Sort::Records {
                            ops.push(Op::Unlinked(path.clone(), key));
                        }
                    }
                    None => {
                        // A record took the node, or it was removed
                        // with no drop: what it hosted stands by its
                        // entry, and is dropped by its prefix.
                        for at in under {
                            if !self.truth[&at].hosted {
                                ops.push(Op::DropByPrefix(at));
                            }
                        }
                    }
                    Some(node) if node.unlinked => {}
                    Some(Node {
                        element: Element::Item(_),
                        ..
                    }) => {
                        ops.push(Op::Write(path.clone(), key, false));
                        ops.push(Op::Write(path.clone(), key, true));
                        ops.push(Op::Remove(path.clone(), key, true));
                        if merk.sort == Sort::Records {
                            ops.push(Op::RecordOver(path.clone(), key));
                            ops.push(Op::Unlink(path.clone(), key, true));
                            let over = merk.nodes.get(&other);
                            if over.is_some_and(|over| !over.unlinked) {
                                ops.push(Op::Unlink(path.clone(), key, false));
                            }
                        }
                    }
                    Some(Node {
                        element: Element::Tree(_),
                        ..
                    }) => {
                        let stands = !under.is_empty();
                        ops.push(Op::ItemOver(path.clone(), key));
                        ops.push(Op::Remove(path.clone(), key, true));
                        ops.push(Op::PutAgain(path.clone(), key));
                        if free(other) {
                            ops.push(Op::Move(path.clone(), key, false));
                            if stands {
                                ops.push(Op::Move(path.clone(), key, true));
                            }
                        }
                        if merk.sort == Sort::Records {
                            ops.push(Op::RecordOver(path.clone(), key));
                        }
                        if stands {
                            ops.push(Op::Remove(path.clone(), key, false));
                        }
                        for at in &under {
                            if self.truth[at].records.is_empty() {
                                ops.push(Op::Clear(at.clone()));
                            }
                            if plant == Plant::DropAlone {
                                ops.push(Op::DropByPrefix(at.clone()));
                            }
                            if under.len() > 1 {
                                ops.push(Op::Leave(at.clone()));
                            }
                        }
                        // The lowest place under the node that is free.
                        let places = (0..self.places).map(|place| below(path, step(key, place)));
                        if let Some(at) = places.into_iter().find(|at| !under.contains(at)) {
                            ops.push(Op::Enter(at));
                        }
                    }
                }
            }
        }
        ops
    }

    /// Takes out of the model the Merk at `top` and every Merk that
    /// its hosts lead to. A Merk below it that no element hosts stands
    /// on, with what its own hosts lead to. The generations that went.
    fn leave(&mut self, top: &[Key], with_the_top: bool) -> Vec<G> {
        let under = |path: &Path| path.len() >= top.len() && path[..top.len()] == *top;
        let apart: Vec<Path> = (self.truth.iter())
            .filter(|(path, merk)| under(path) && path.len() > top.len() && !merk.hosted)
            .map(|(path, _)| path.clone())
            .collect();
        let stays = |path: &Path| {
            let kept = |apart: &Path| path.len() >= apart.len() && path[..apart.len()] == **apart;
            (!with_the_top && path.len() == top.len()) || apart.iter().any(kept)
        };
        let goes: Vec<Path> = (self.truth.keys())
            .filter(|path| under(path) && !stays(path))
            .cloned()
            .collect();
        let gone = goes.iter().map(|path| self.truth.remove(path));
        gone.flatten().map(|merk| merk.merk).collect()
    }

    /// The node that hosts the Merk at `path`, with the path of its
    /// Merk.
    fn host(&self, path: &[Key]) -> Option<(Path, N)> {
        let (key, above) = path.split_last()?;
        self.truth[path].hosted.then(|| {
            let node = &self.truth[above].nodes[&node_key(*key)];
            (above.to_vec(), node.id)
        })
    }

    /// One commit: the map is changed, and what the writer states of
    /// the change is put behind the outstanding commits.
    fn apply(&mut self, op: &Op, plant: Plant) {
        let mut commit = Commit::default();
        // Whether a hash changed: it goes up through every host then.
        let mut hashes = true;
        match op {
            Op::Make(path, key, sort) => {
                let id = self.node();
                let element = Element::Tree(*sort);
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = Node {
                    id,
                    element,
                    unlinked: false,
                };
                merk.nodes.insert(*key, node);
                self.wrote.insert(id, (*key, element));
                let told = Told::Record(Vec::new());
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: id,
                    told,
                });
            }
            Op::Enter(at) => {
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                let made = self.merk();
                let host = &self.truth[path];
                let node = &host.nodes[&key];
                let Element::Tree(sort) = node.element else {
                    unreachable!("a tree is entered");
                };
                let (above, node) = (host.merk, node.id);
                let merk = Merk {
                    merk: made,
                    sort,
                    hosted: true,
                    nodes: BTreeMap::new(),
                    records: BTreeSet::new(),
                };
                self.truth.insert(at.clone(), merk);
                // The node hosts it at its place among the others.
                commit.said.push(Said::Node {
                    merk: above,
                    node,
                    told: Told::Record(self.hosted(path, key)),
                });
                self.view.insert(at.clone(), Some(made));
                self.entered.insert(made, at.clone());
                hashes = false;
            }
            Op::Write(path, key, alone) => {
                let before = self.truth[path].nodes.get(key).cloned();
                let (id, element) = match before {
                    None => (self.node(), Element::Item(0)),
                    Some(Node {
                        id,
                        element: Element::Item(version),
                        ..
                    }) => (id, Element::Item((version + 1) % 2)),
                    Some(_) => unreachable!("an item is written over an item"),
                };
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = Node {
                    id,
                    element,
                    unlinked: false,
                };
                merk.nodes.insert(*key, node);
                self.wrote.insert(id, (*key, element));
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: id,
                    told: Told::Record(Vec::new()),
                });
                if *alone {
                    self.alone.insert(id);
                    hashes = false;
                }
            }
            Op::Unlinked(path, key) => {
                let id = self.node();
                let element = Element::Item(0);
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = Node {
                    id,
                    element,
                    unlinked: true,
                };
                merk.nodes.insert(*key, node);
                self.wrote.insert(id, (*key, element));
                self.unlinked.insert(id);
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: id,
                    told: Told::Record(Vec::new()),
                });
                hashes = false;
            }
            Op::Unlink(path, key, _) => {
                let other = KEYS[usize::from(*key == KEYS[0])];
                let over = (self.truth[path].nodes.get(&other))
                    .filter(|node| !node.unlinked)
                    .map(|node| node.id);
                let hosted = self.hosted(path, other);
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = merk.nodes.get_mut(key).expect("an item");
                node.unlinked = true;
                self.unlinked.insert(node.id);
                // The other node of the Merk is written, with no link
                // to this one.
                if let Some(over) = over {
                    commit.said.push(Said::Node {
                        merk: merk.merk,
                        node: over,
                        told: Told::Record(hosted),
                    });
                }
            }
            Op::ItemOver(path, key) => {
                for at in self.under(path, *key) {
                    commit.said.push(Said::Dropped(self.truth[&at].merk));
                    self.leave(&at, true);
                    self.view.insert(at, None);
                }
                let element = Element::Item(0);
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = merk.nodes.get_mut(key).expect("a tree");
                node.element = element;
                self.wrote.insert(node.id, (*key, element));
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: node.id,
                    told: Told::Record(Vec::new()),
                });
            }
            Op::RecordOver(path, key) => {
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = merk.nodes.remove(key).expect("a node");
                merk.records.insert(*key);
                commit.rows.push((merk.merk, *key));
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: node.id,
                    told: Told::Removed,
                });
                for at in self.under(path, *key) {
                    let merk = self.truth.get_mut(&at).expect("a Merk that stands");
                    merk.hosted = false;
                    if plant != Plant::NoEntry {
                        commit.said.push(Said::Entry(merk.merk));
                    }
                }
            }
            Op::Remove(path, key, drop) => {
                let unsaid = !*drop && plant == Plant::RemovedHostUnsaid;
                for at in self.under(path, *key) {
                    // With no drop of it, a Merk that holds nothing
                    // leaves all the same, and its drop record is
                    // stated; one that holds a node or a record stands
                    // on by an entry of its own.
                    if *drop || !self.holds(&at) {
                        if !unsaid {
                            commit.said.push(Said::Dropped(self.truth[&at].merk));
                        }
                        self.leave(&at, true);
                        self.view.insert(at, None);
                    } else {
                        let merk = self.truth.get_mut(&at).expect("a Merk that stands");
                        merk.hosted = false;
                        if !unsaid {
                            commit.said.push(Said::Entry(merk.merk));
                        }
                    }
                }
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = merk.nodes.remove(key).expect("a node");
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: node.id,
                    told: Told::Removed,
                });
            }
            Op::DropByPrefix(at) => {
                let merk = &self.truth[at];
                if !merk.hosted {
                    commit.said.push(Said::EntryGone(merk.merk));
                }
                commit.said.push(Said::Dropped(merk.merk));
                self.leave(at, true);
                self.view.insert(at.clone(), None);
                hashes = false;
            }
            Op::PutAgain(path, key) => {
                let merk = &self.truth[path];
                let node = &merk.nodes[key];
                let hosts = match (plant == Plant::StaleCell, self.pages.hosted(node.id)) {
                    (true, Some(cell)) => cell,
                    _ => self.hosted(path, *key),
                };
                commit.said.push(Said::Node {
                    merk: merk.merk,
                    node: node.id,
                    told: Told::Record(hosts),
                });
            }
            Op::Move(path, key, leaves) => {
                let other = KEYS[usize::from(*key == KEYS[0])];
                let hosted = self.hosted(path, *key);
                let depth = path.len();
                let id = self.node();
                let merk = self.truth.get_mut(path).expect("a Merk that stands");
                let node = merk.nodes.remove(key).expect("a tree");
                let moved = Node {
                    id,
                    element: node.element,
                    unlinked: false,
                };
                merk.nodes.insert(other, moved);
                self.wrote.insert(id, (other, node.element));
                // The node of the old host is removed, or stays and
                // is stated as one that hosts nothing.
                let told = match leaves {
                    false => Some(Told::Removed),
                    true => {
                        merk.nodes.insert(*key, node.clone());
                        (plant != Plant::OldHostUnstated).then(|| Told::Record(Vec::new()))
                    }
                };
                let merk = merk.merk;
                if let Some(told) = told {
                    commit.said.push(Said::Node {
                        merk,
                        node: node.id,
                        told,
                    });
                }
                commit.said.push(Said::Node {
                    merk,
                    node: id,
                    told: Told::Record(hosted),
                });
                // What stands under the tree goes with it, under the
                // other key, each Merk of the node at its place.
                let top = path.clone();
                let under = |at: &Path| {
                    at.len() > depth && at[..depth] == top[..] && node_key(at[depth]) == *key
                };
                let carried = |at: &Path| -> Path {
                    let mut to = at.clone();
                    to[depth] = step(other, place(at[depth]));
                    to
                };
                let paths: Vec<Path> = self
                    .truth
                    .keys()
                    .filter(|path| under(path))
                    .cloned()
                    .collect();
                for path in paths {
                    let merk = self.truth.remove(&path).expect("a Merk that stands");
                    self.entered.insert(merk.merk, carried(&path));
                    self.truth.insert(carried(&path), merk);
                }
                let seen: Vec<Path> = self
                    .view
                    .keys()
                    .filter(|path| under(path))
                    .cloned()
                    .collect();
                for path in seen {
                    let had = self.view.insert(path.clone(), None).flatten();
                    if had.is_some_and(|had| self.entered.get(&had) == Some(&carried(&path))) {
                        self.view.insert(carried(&path), had);
                    }
                }
            }
            Op::Clear(at) => {
                let made = self.merk();
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                self.leave(at, false);
                let merk = self.truth.get_mut(at).expect("a Merk that stands");
                let (before, held) = (merk.merk, !merk.nodes.is_empty());
                merk.merk = made;
                merk.nodes.clear();
                let host = &self.truth[path];
                commit.said.push(Said::Node {
                    merk: host.merk,
                    node: host.nodes[&key].id,
                    told: Told::Record(self.hosted(path, key)),
                });
                // Also where it holds no node: commits that are
                // outstanding may have removed its last, and what they
                // say of it is said of a Merk that the group names.
                commit.said.push(Said::Dropped(before));
                self.view.insert(at.clone(), Some(made));
                self.entered.insert(made, at.clone());
                hashes = held;
            }
            Op::Leave(at) => {
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                commit.said.push(Said::Dropped(self.truth[at].merk));
                self.leave(at, true);
                self.view.insert(at.clone(), None);
                let host = &self.truth[path];
                commit.said.push(Said::Node {
                    merk: host.merk,
                    node: host.nodes[&key].id,
                    told: Told::Record(self.hosted(path, key)),
                });
            }
            Op::RollBack => {
                self.merk();
                self.node();
                return;
            }
        }
        // W2: the node that hosts each Merk of which a node is stated,
        // and so on up.
        if hashes || plant != Plant::NoTie {
            let paths: BTreeMap<G, &Path> = self
                .truth
                .iter()
                .map(|(path, merk)| (merk.merk, path))
                .collect();
            let stated = |said: &[Said<G, N>], id: N| {
                let is = |said: &Said<G, N>| matches!(said, Said::Node { node, .. } if *node == id);
                said.iter().any(is)
            };
            let mut at = 0;
            while at < commit.said.len() {
                let merk = match &commit.said[at] {
                    Said::Node { merk, .. } => Some(*merk),
                    _ => None,
                };
                at += 1;
                let Some(path) = merk.and_then(|merk| paths.get(&merk)) else {
                    continue;
                };
                if let Some((above, id)) = self.host(path)
                    && !stated(&commit.said, id)
                {
                    commit.said.push(Said::Node {
                        merk: self.truth[&above].merk,
                        node: id,
                        told: Told::Change,
                    });
                }
            }
        }
        self.out.push(commit);
    }

    /// The outstanding commits, folded, and held to the map: a Merk
    /// that they name stands by the fold exactly where the map has it.
    fn tried(&self, plant: Plant) -> Result<Folded<G, N>, String> {
        let commits: Vec<Vec<Said<G, N>>> =
            self.out.iter().map(|commit| commit.said.clone()).collect();
        let mut folded =
            fold(Some(BASE), &commits, &self.pages).map_err(|fault| format!("{fault:?}"))?;
        // The fold that takes the commits one by one says the same,
        // wherever each commit by itself leaves a group.
        let mut one_by_one = Folding::new();
        if (commits.iter()).all(|said| one_by_one.take(said, &self.pages).is_ok()) {
            let stood = one_by_one.stood(Some(BASE), &self.pages);
            if one_by_one.hosts() != &folded.hosts || stood.as_ref().ok() != Some(&folded.stood) {
                return Err(format!(
                    "the fold of the commits one by one says {:?} and {stood:?}, the fold of all \
                     {:?} and {:?}",
                    one_by_one.hosts(),
                    folded.hosts,
                    folded.stood
                ));
            }
        }
        let standing: BTreeSet<G> = self.truth.values().map(|merk| merk.merk).collect();
        for (merk, stood) in &mut folded.stood {
            let at = self.entered.get(merk);
            let seen = at.and_then(|at| self.view.get(at).copied().flatten());
            // What the view has under the prefix of the Merk answers
            // for it.
            if plant == Plant::StandsByPrefix {
                let dropped = folded.dropped.contains(merk);
                if !dropped && seen.is_some_and(|seen| standing.contains(&seen)) {
                    *stood = Stood::Stands;
                }
            }
        }
        for (merk, stood) in &folded.stood {
            if (*stood == Stood::Stands) != standing.contains(merk) {
                return Err(format!(
                    "the fold says {stood:?} of the Merk {merk}, and the model that it stands: {}",
                    standing.contains(merk)
                ));
            }
        }
        Ok(folded)
    }

    /// The outstanding commits are made into pages, and the pages are
    /// held to the map.
    fn hand_over(&mut self, plant: Plant) -> Result<(), String> {
        let folded = self.tried(plant)?;
        let stood = |merk: G| folded.stood.get(&merk).copied().unwrap_or(Stood::Nothing);
        // What stays of the group: the entries of the Merks that stand
        // and of those under a drop record.
        let mut kept: BTreeMap<N, (G, Told<G>)> = (folded.nodes.iter())
            .filter(|(_, (merk, _))| stood(*merk) != Stood::Nothing)
            .map(|(node, entry)| (*node, entry.clone()))
            .collect();
        if plant == Plant::WayForEvery {
            for (node, (merk, _)) in &folded.nodes {
                let left = stood(*merk) != Stood::Stands && !folded.dropped.contains(merk);
                if self.alone.contains(node) && left {
                    return Err(format!(
                        "the way to the node {node} of the Merk {merk} is not found: nothing \
                         stands there"
                    ));
                }
            }
        }
        if plant == Plant::NamedByPrefix {
            for (merk, stood) in &folded.stood {
                let Some((key, above)) = self.entered.get(merk).and_then(|at| at.split_last())
                else {
                    continue;
                };
                let host = self
                    .truth
                    .get(above)
                    .and_then(|host| Some((host.merk, host.nodes.get(&node_key(*key))?)));
                let left = *stood != Stood::Stands && !folded.dropped.contains(merk);
                if let (true, Some((above, node))) = (left, host) {
                    let hosts = match kept.get(&node.id) {
                        Some((_, Told::Record(hosts))) => hosts.clone(),
                        _ => self.pages.hosted(node.id).unwrap_or_default(),
                    };
                    if matches!(node.element, Element::Tree(_)) && !hosts.contains(merk) {
                        let hosts = hosts.into_iter().chain([*merk]).collect();
                        kept.insert(node.id, (above, Told::Record(hosts)));
                    }
                }
            }
        }
        // A record that no node links is a flat row of a Merk that
        // stands, and leaves the group with one that stands no more.
        let mut rows = Vec::new();
        kept.retain(|node, (merk, told)| {
            if !self.unlinked.contains(node) || *told == Told::Removed {
                return true;
            }
            if stood(*merk) == Stood::Stands {
                rows.push((*merk, self.wrote[node].0));
            }
            stood(*merk) != Stood::Stands && plant == Plant::UnlinkedStays
        });
        // One that the pages have as a node of its Merk is a node of
        // it no more, whether a commit stated it or not: a node that
        // is put as it was is stated by no commit.
        let mut gone: Vec<(G, N)> = Vec::new();
        for merk in self.truth.values() {
            let Some(paged) = self.pages.merks.get(&merk.merk) else {
                continue;
            };
            let unlinked = merk.nodes.iter().filter(|(_, node)| node.unlinked);
            for (key, node) in unlinked.filter(|(_, node)| paged.contains_key(&node.id)) {
                gone.push((merk.merk, node.id));
                rows.push((merk.merk, *key));
            }
        }
        for (merk, node) in gone {
            if let Some(nodes) = self.pages.merks.get_mut(&merk) {
                nodes.remove(&node);
            }
        }
        self.pages.rows.extend(rows);
        // The maker's rule: every entry that is not a removal is
        // reached from a root of the group, through entries alone.
        for (node, (merk, told)) in &kept {
            let mut at = *merk;
            let reached = !self.unlinked.contains(node)
                && loop {
                    let entered = folded.entries.get(&at).copied();
                    let root = at == BASE || folded.dropped.contains(&at);
                    if root || entered.unwrap_or_else(|| self.pages.entered(at)) {
                        break true;
                    }
                    match folded.hosts.get(&at) {
                        Some((above, host)) if kept.contains_key(host) => at = *above,
                        _ => break false,
                    }
                };
            if !reached && *told != Told::Removed {
                return Err(format!(
                    "the entry of the node {node} is reached from no root"
                ));
            }
        }
        for (node, (merk, told)) in &kept {
            let nodes = self.pages.merks.entry(*merk).or_default();
            match told {
                Told::Removed => {
                    nodes.remove(node);
                }
                Told::Change => {
                    if !nodes.contains_key(node) {
                        return Err(format!("the node {node} has no entry and no place"));
                    }
                }
                Told::Record(hosts) => {
                    let (key, element) = self.wrote[node];
                    let paged = Paged {
                        key,
                        element,
                        hosts: hosts.clone(),
                    };
                    nodes.insert(*node, paged);
                    for hosted in hosts {
                        self.pages.merks.entry(*hosted).or_default();
                    }
                }
            }
        }
        for commit in &self.out {
            let stands = |(merk, _): &&(G, Key)| stood(*merk) == Stood::Stands;
            self.pages.rows.extend(commit.rows.iter().filter(stands));
        }
        for (merk, put) in &folded.entries {
            match *put && stood(*merk) == Stood::Stands {
                true => self.pages.entries.insert(*merk),
                false => self.pages.entries.remove(merk),
            };
        }
        // A drop record takes what its Merk leads to in the pages, but
        // for what stands.
        let roots = || [BASE].into_iter().chain(self.pages.entries.iter().copied());
        let live = self.pages.reached(roots());
        let taken = self.pages.reached(folded.dropped.iter().copied());
        for merk in taken.difference(&live) {
            self.pages.merks.remove(merk);
            self.pages.rows.retain(|(of, _)| of != merk);
        }
        let live = self
            .pages
            .reached([BASE].into_iter().chain(self.pages.entries.iter().copied()));
        let rows = &self.pages.rows;
        let holds = |merk: &G, nodes: &mut BTreeMap<N, Paged>| {
            !nodes.is_empty() || rows.iter().any(|(of, _)| of == merk) || live.contains(merk)
        };
        self.pages.merks.retain(holds);
        self.out.clear();
        self.alone.clear();
        self.held_to_the_map(&live)
    }

    /// The pages against the map: every Merk that stands is there by
    /// its generation with its nodes and its rows, the pages lead to
    /// no other, and what they hold beside is of a Merk whose host was
    /// removed with no drop.
    fn held_to_the_map(&self, live: &BTreeSet<G>) -> Result<(), String> {
        let standing: BTreeSet<G> = self.truth.values().map(|merk| merk.merk).collect();
        if *live != standing {
            return Err(format!(
                "the pages lead to {live:?}, and {standing:?} stand"
            ));
        }
        let apart = self
            .truth
            .values()
            .filter(|merk| !merk.hosted && merk.merk != BASE);
        let apart: BTreeSet<G> = apart.map(|merk| merk.merk).collect();
        if self.pages.entries != apart {
            return Err(format!(
                "the entries are {:?}, and {apart:?} stand by one",
                self.pages.entries
            ));
        }
        for (path, merk) in &self.truth {
            let linked = merk.nodes.iter().filter(|(_, node)| !node.unlinked);
            let nodes: BTreeMap<N, Paged> = linked
                .map(|(key, node)| {
                    let paged = Paged {
                        key: *key,
                        element: node.element,
                        hosts: self.hosted(path, *key),
                    };
                    (node.id, paged)
                })
                .collect();
            let paged = self
                .pages
                .merks
                .get(&merk.merk)
                .cloned()
                .unwrap_or_default();
            if paged != nodes {
                return Err(format!(
                    "the Merk at {path:?}: the pages have {paged:?}, the model {nodes:?}"
                ));
            }
            let unlinked = merk.nodes.iter().filter(|(_, node)| node.unlinked);
            let rows: BTreeSet<(G, Key)> = (unlinked.map(|(key, _)| *key))
                .chain(merk.records.iter().copied())
                .map(|key| (merk.merk, key))
                .collect();
            let of = |(of, _): &&(G, Key)| *of == merk.merk;
            let paged: BTreeSet<(G, Key)> = self.pages.rows.iter().filter(of).copied().collect();
            if paged != rows {
                return Err(format!(
                    "the rows of the Merk at {path:?}: {paged:?}, the model {rows:?}"
                ));
            }
        }
        let beside = self
            .pages
            .merks
            .keys()
            .filter(|merk| !standing.contains(merk));
        let rows = self.pages.rows.iter().map(|(merk, _)| merk);
        if let Some(merk) = beside
            .chain(rows.filter(|merk| !standing.contains(merk)))
            .next()
        {
            return Err(format!(
                "the pages keep the Merk {merk}, which nothing leads to"
            ));
        }
        Ok(())
    }

    /// The store as a list of numbers, with its generations and its
    /// identities numbered in their order: two histories that come to
    /// one store come to one list.
    fn told(&self) -> Vec<u32> {
        let commits: Vec<Vec<Said<G, N>>> =
            self.out.iter().map(|commit| commit.said.clone()).collect();
        let folded = fold(Some(BASE), &commits, &self.pages).ok();
        let (mut merks, mut nodes) = (BTreeSet::new(), BTreeSet::new());
        for merk in self.truth.values() {
            merks.insert(merk.merk);
            nodes.extend(merk.nodes.values().map(|node| node.id));
        }
        merks.extend(self.view.values().flatten());
        for (merk, paged) in &self.pages.merks {
            merks.insert(*merk);
            nodes.extend(paged.keys());
            merks.extend(paged.values().flat_map(|paged| paged.hosts.iter()));
        }
        merks.extend(self.pages.rows.iter().map(|(merk, _)| merk));
        for (node, (merk, told)) in folded.iter().flat_map(|folded| &folded.nodes) {
            nodes.insert(*node);
            merks.insert(*merk);
            if let Told::Record(hosts) = told {
                merks.extend(hosts);
            }
        }
        if let Some(folded) = &folded {
            merks.extend(folded.entries.keys());
            merks.extend(&folded.dropped);
        }
        let merks: BTreeMap<G, u32> = merks.into_iter().zip(1..).collect();
        let nodes: BTreeMap<N, u32> = nodes.into_iter().zip(1..).collect();
        let merk = |merk: &G| merks.get(merk).copied().unwrap_or(0);
        let node = |node: &N| nodes.get(node).copied().unwrap_or(0);
        let element = |element: &Element| match element {
            Element::Item(version) => u32::from(*version),
            Element::Tree(Sort::Nodes) => 8,
            Element::Tree(Sort::Records) => 9,
        };
        let mut told = Vec::new();
        for (path, of) in &self.truth {
            told.extend([900, path.len() as u32]);
            told.extend(path.iter().map(|key| u32::from(*key)));
            told.extend([merk(&of.merk), of.sort as u32, u32::from(of.hosted)]);
            for (key, of) in &of.nodes {
                told.extend([
                    u32::from(*key),
                    node(&of.id),
                    element(&of.element),
                    u32::from(of.unlinked),
                ]);
            }
            told.push(901);
            told.extend(of.records.iter().map(|key| u32::from(*key)));
        }
        for (path, seen) in &self.view {
            if let Some(seen) = seen {
                told.extend([902, path.len() as u32]);
                told.extend(path.iter().map(|key| u32::from(*key)));
                told.push(merk(seen));
            }
        }
        for (of, paged) in &self.pages.merks {
            told.extend([903, merk(of)]);
            for (id, paged) in paged {
                told.extend([node(id), u32::from(paged.key), element(&paged.element), 904]);
                told.extend(paged.hosts.iter().map(merk));
            }
        }
        told.push(905);
        told.extend(
            self.pages
                .rows
                .iter()
                .flat_map(|(of, key)| [merk(of), u32::from(*key)]),
        );
        told.push(906);
        told.extend(self.pages.entries.iter().map(merk));
        told.push(u32::from(folded.is_none()) + 908);
        if let Some(folded) = &folded {
            for (id, (of, said)) in &folded.nodes {
                told.extend([node(id), merk(of), u32::from(self.alone.contains(id))]);
                match said {
                    Told::Record(hosts) => {
                        told.push(910);
                        told.extend(hosts.iter().map(merk));
                        let (key, wrote) = self.wrote[id];
                        told.extend([u32::from(key), element(&wrote)]);
                        told.push(u32::from(self.unlinked.contains(id)));
                    }
                    Told::Change => told.push(911),
                    Told::Removed => told.push(912),
                }
            }
            told.push(913);
            told.extend(
                folded
                    .entries
                    .iter()
                    .flat_map(|(of, put)| [merk(of), u32::from(*put)]),
            );
            told.push(914);
            told.extend(folded.dropped.iter().map(merk));
        }
        told.push(915);
        let rows = self.out.iter().flat_map(|commit| &commit.rows);
        let rows: BTreeSet<(u32, u32)> =
            rows.map(|(of, key)| (merk(of), u32::from(*key))).collect();
        told.extend(rows.into_iter().flat_map(|(of, key)| [of, key]));
        told
    }
}

/// A history that fails, with why: its operations, each with whether
/// the commits were handed over behind it.
type Found = (Vec<(Op, bool)>, String);

/// Every history of up to `most` operations from `start`, with a
/// hand-over behind any of its commits and behind none: the first that
/// fails, in the order of their lengths.
fn search(start: &World, plant: Plant, most: usize) -> (Option<Found>, usize) {
    fn go(
        world: &World,
        plant: Plant,
        left: usize,
        history: &mut Vec<(Op, bool)>,
        seen: &mut HashMap<(u64, u64), usize>,
    ) -> Option<Found> {
        if left == 0 {
            return None;
        }
        for op in world.ops(plant) {
            let mut next = world.clone();
            next.apply(&op, plant);
            for handed in [false, true] {
                let mut next = next.clone();
                history.push((op.clone(), handed));
                let went = match handed {
                    true => next.hand_over(plant),
                    false => next.tried(plant).map(|_| ()),
                };
                if let Err(why) = went {
                    return Some((history.clone(), why));
                }
                // A store that was come to with as many operations
                // left is searched no second time.
                let told = hashed(&next.told());
                let known = seen.get(&told).is_some_and(|had| *had >= left - 1);
                if !known {
                    seen.insert(told, left - 1);
                    if let Some(found) = go(&next, plant, left - 1, history, seen) {
                        return Some(found);
                    }
                }
                history.pop();
            }
        }
        None
    }
    let mut stores = 0;
    for most in 1..=most {
        let mut seen = HashMap::new();
        let found = go(start, plant, most, &mut Vec::new(), &mut seen);
        stores = seen.len();
        if found.is_some() {
            return (found, stores);
        }
    }
    (None, stores)
}

/// Two hashes of the list that a store is told as: the search keeps
/// these and not the list.
fn hashed(told: &[u32]) -> (u64, u64) {
    use std::hash::{Hash, Hasher};

    let of = |salt: u8| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (salt, told).hash(&mut hasher);
        hasher.finish()
    };
    (of(0), of(1))
}

/// A store with a tree under the base Merk, a tree that keeps flat
/// records in it, and an item in each of the two; with three levels,
/// a tree with an item in that one too. All of it is in the pages.
fn filled(levels: usize) -> World {
    let mut world = World::new(levels);
    let mut ops = vec![
        Op::Make(vec![], 0, Sort::Nodes),
        Op::Enter(vec![0]),
        Op::Make(vec![0], 0, Sort::Records),
        Op::Enter(vec![0, 0]),
        Op::Write(vec![0, 0], 0, false),
        Op::Write(vec![0], 1, false),
    ];
    if levels > 2 {
        ops.push(Op::Make(vec![0, 0], 1, Sort::Nodes));
        ops.push(Op::Enter(vec![0, 0, 1]));
        ops.push(Op::Write(vec![0, 0, 1], 0, false));
    }
    made(&mut world, &ops);
    world
}

/// The operations that fill the wide store ([`wide`]).
fn wide_ops() -> Vec<Op> {
    vec![
        Op::Make(vec![], 0, Sort::Nodes),
        Op::Enter(vec![0]),
        Op::Enter(vec![step(0, 1)]),
        Op::Enter(vec![step(0, 2)]),
        Op::Write(vec![0], 0, false),
        Op::Write(vec![step(0, 1)], 0, false),
        Op::Write(vec![step(0, 2)], 0, false),
        Op::Make(vec![], 1, Sort::Records),
        Op::Enter(vec![1]),
        Op::Write(vec![1], 0, false),
    ]
}

/// A wide store: its nodes host up to [`PLACES`] Merks. The base Merk
/// holds a tree that hosts three, each with an item, and a tree that
/// keeps flat records, with an item. All of it is in the pages.
fn wide() -> World {
    let mut world = World::new(2).with_places(PLACES);
    made(&mut world, &wide_ops());
    world
}

/// Makes `ops` in `world`, each tried, and hands them over.
fn made(world: &mut World, ops: &[Op]) {
    for op in ops {
        world.apply(op, Plant::Nothing);
        world.tried(Plant::Nothing).expect("the commit is one");
    }
    world
        .hand_over(Plant::Nothing)
        .expect("the pages are the model's");
}

fn shown(found: &Found) -> String {
    let steps: Vec<String> = (found.0.iter())
        .map(|(op, handed)| format!("{op:?}{}", if *handed { ", handed over" } else { "" }))
        .collect();
    format!("{}\n  {}", steps.join("\n  "), found.1)
}

/// The search from each store of `starts`, as far as its count of
/// operations, with no rule taken out: no history fails.
fn holds(starts: &[(&str, World, usize)]) {
    for (named, start, most) in starts {
        let began = std::time::Instant::now();
        let (found, stores) = search(start, Plant::Nothing, *most);
        if let Some(found) = &found {
            panic!("from a store that holds {named}:\n{}", shown(found));
        }
        println!(
            "from a store that holds {named}: {stores} stores, up to {most} operations, {:?}",
            began.elapsed()
        );
    }
}

/// The search with each rule of `plants` taken out, from its store
/// and as far as its count of operations: a history shows each.
fn found(plants: &[(Plant, World, usize)]) {
    for (plant, start, most) in plants {
        let began = std::time::Instant::now();
        let (found, _) = search(start, *plant, *most);
        let found = found.unwrap_or_else(|| panic!("{plant:?}: no history shows the rule out"));
        println!(
            "{plant:?}, {} operations, {:?}:\n  {}",
            found.0.len(),
            began.elapsed(),
            shown(&found)
        );
    }
}

/// From a store that holds nothing and from one that is filled, every
/// short history holds: each commit is tried, and the commits are
/// handed over behind any of them.
#[test]
fn the_fold_holds_every_short_history_to_the_model() {
    holds(&[("nothing", World::new(2), 4), ("something", filled(2), 3)]);
}

/// The same over nodes that host up to three Merks: from a store that
/// holds nothing, and from one with a node that hosts three.
#[test]
fn the_fold_holds_every_short_history_of_a_wide_store_to_the_model() {
    let nothing = World::new(2).with_places(PLACES);
    holds(&[
        ("nothing, wide", nothing, 4),
        ("a node of three Merks", wide(), 2),
    ]);
}

/// Each rule, taken out, is shown by a short history of the search.
#[test]
fn each_rule_that_is_taken_out_is_found() {
    found(&[
        (Plant::NoTie, filled(2), 2),
        (Plant::NoEntry, filled(3), 2),
        (Plant::DropAlone, filled(2), 2),
        (Plant::UnlinkedStays, filled(2), 3),
        (Plant::WayForEvery, filled(2), 3),
        (Plant::OldHostUnstated, filled(2), 3),
        (Plant::StaleCell, filled(2), 3),
        (Plant::RemovedHostUnsaid, filled(2), 3),
    ]);
}

/// The same search over three levels: as far as six operations from
/// a store that holds nothing and five from a filled one, which runs
/// for minutes, or one further where `FOLD_MODEL_FURTHER` is set,
/// which runs for hours.
#[test]
#[ignore = "minutes: the long search of the model"]
fn the_fold_holds_every_history_of_up_to_six_to_the_model() {
    let further = usize::from(std::env::var_os("FOLD_MODEL_FURTHER").is_some());
    holds(&[
        ("nothing", World::new(3), 6 + further),
        ("something", filled(3), 5 + further),
        (
            "nothing, wide",
            World::new(2).with_places(PLACES),
            5 + further,
        ),
        ("a node of three Merks", wide(), 4 + further),
    ]);
}

/// The rules that only a history of five or six operations shows: a
/// Merk that stands no more, and another that is made under its prefix
/// behind it.
#[test]
#[ignore = "minutes: the long search of the model"]
fn each_rule_that_only_a_long_history_shows_is_found() {
    found(&[
        (Plant::NamedByPrefix, filled(2), 6),
        (Plant::StandsByPrefix, filled(2), 6),
    ]);
}

/// The history that GroveDB's library came to: an item in a tree in a
/// tree is in the pages, and is written with no hash; the outer tree
/// is removed with its drop; both trees are made and entered again
/// under the same keys, and an item is written into the inner one.
/// Every commit is tried, and the commits are handed over behind each
/// of the operations in turn and behind the last. With a Merk decided
/// by its prefix, the fold says that the old inner Merk stands from
/// the commit that enters the new one.
#[test]
fn a_merk_whose_prefix_another_takes_behind_a_drop_above_it_holds() {
    let history = [
        Op::Write(vec![0, 0], 0, true),
        Op::Remove(vec![], 0, true),
        Op::Make(vec![], 0, Sort::Nodes),
        Op::Enter(vec![0]),
        Op::Make(vec![0], 0, Sort::Records),
        Op::Enter(vec![0, 0]),
        Op::Write(vec![0, 0], 0, false),
    ];
    for handed in 0..=history.len() {
        let mut world = filled(2);
        for (at, op) in history.iter().enumerate() {
            assert!(world.ops(Plant::Nothing).contains(op), "{op:?}");
            world.apply(op, Plant::Nothing);
            let tried = world.tried(Plant::Nothing);
            tried.unwrap_or_else(|why| panic!("{op:?}: {why}"));
            if at + 1 == handed || at + 1 == history.len() {
                let went = world.hand_over(Plant::Nothing);
                went.unwrap_or_else(|why| panic!("{op:?}, handed over: {why}"));
            }
        }
    }
    let mut world = filled(2);
    let shown = history.iter().enumerate().find_map(|(at, op)| {
        world.apply(op, Plant::StandsByPrefix);
        let tried = world.tried(Plant::StandsByPrefix);
        tried.err().map(|why| (at, why))
    });
    let (at, why) = shown.expect("the rule that is out is shown");
    assert_eq!(at, 5, "{why}");
    assert!(why.contains("the fold says Stands of the Merk 3"), "{why}");
}
