//! The operations of the model made through the writer's surface.
//!
//! The model ([`super`]) shows that what a commit is to state is
//! enough for the fold. Here its operations are made by the writer
//! itself: each is one batch of one transaction of a session over a
//! page store in memory, and the commits are handed over wherever the
//! history of the model hands them over. Behind each commit the fold
//! over the groups that the writer stated is held to the map of the
//! model; behind each hand-over the pages are. So a statement that the
//! writer leaves out, or makes of something stale, shows as a Merk of
//! the map that the fold or the pages have not.
//!
//! An operation of the model says what changes, and not which nodes a
//! batch writes for it. Where the model leaves that open, a history is
//! made in each way: a Merk is entered, cleared or moved away under a
//! node that its batch writes, and under one that it does not write
//! ([`drive`], `written`).
//!
//! A commit that the writer refuses by one of its names for a history
//! of the model ([`REFUSALS`]) is counted by that name
//! ([`Tally::refused`]), and the history goes on from the state before
//! it: the fold is held to the map there as behind a commit that is
//! taken. A hand-over that is refused by such a name ends its history.
//! A refusal by any other name is a history that is not held.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use lignin_tree::layer::{Below, Counter, Generation, Handle, Record};

use super::{
    below, hashed, node_key, place, step, Element, Key, Op, Path, Plant, Sort, World, G, KEYS,
    PLACES,
};
use crate::{
    txn::{
        Batch, HostPut, Hosted, MerkWrite, NodePut, RecordWrite, RootPut, Subtree, SubtreeWrite,
        Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        over::{row_key, Epoch},
        tests::{link, put},
        Base, Made, MemPages, Session, Staged, Txn, WriterError,
    },
};

/// Makes the two hashes that a page does not keep, with no state.
#[derive(Debug, Clone, Copy, Default)]
struct Plain;

impl Made for Plain {
    fn value_hash(&self, value: &[u8]) -> [u8; 32] {
        [value.len() as u8; 32]
    }

    fn kv_hash(&self, key: &[u8], value_hash: &[u8; 32]) -> [u8; 32] {
        let mut hash = *value_hash;
        hash[0] ^= key.len() as u8;
        hash
    }

    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        Ok([b"the node ", &*record.key, b" with ", value].concat())
    }
}

/// The prefix of the Merk at `path`: the base Merk's for the empty
/// path.
fn prefix(path: &[Key]) -> Subtree {
    let mut bytes = [0; 32];
    bytes[0] = 0xD0;
    bytes[1] = path.len() as u8;
    for (at, key) in path.iter().enumerate() {
        bytes[2 + at] = key + 1;
    }
    Subtree::new(bytes)
}

fn key_of(key: Key) -> [u8; 1] {
    [b'a' + key]
}

fn other(key: Key) -> Key {
    KEYS[usize::from(key == KEYS[0])]
}

/// How the batch of an operation writes the node that hosts the Merk
/// it enters, clears, moves away or writes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Not at all.
    Unwritten,
    /// With the Merks that it hosts said.
    Said,
    /// As a node that keeps what it hosts, with another hash.
    Keeps,
}

/// The way of the operation at `at` of a history: its bit in the low
/// half of `written` says that the host is written, and its bit in the
/// high half that the host is put as a node that keeps what it hosts.
fn way(written: u64, at: usize) -> Way {
    match (written >> at & 1 == 1, written >> (at + 32) & 1 == 1) {
        (false, _) => Way::Unwritten,
        (true, false) => Way::Said,
        (true, true) => Way::Keeps,
    }
}

/// What a node that is put says of what it hosts.
#[derive(Debug, Clone)]
enum Hosts {
    Keep,
    These(Vec<Subtree>),
}

/// A node that a batch puts.
#[derive(Debug, Clone)]
struct Put {
    key: [u8; 1],
    hash: [u8; 32],
    value: Vec<u8>,
    /// Its one child, with whether it is the left one.
    child: Option<([u8; 1], [u8; 32], bool)>,
    hosts: Hosts,
}

/// The change set of one Merk.
#[derive(Debug, Clone)]
struct Change {
    subtree: Subtree,
    puts: Vec<Put>,
    removed: Vec<[u8; 1]>,
    /// The root that is stated, or `None` where it is kept.
    root: Option<Option<[u8; 1]>>,
}

/// What a batch says of a subtree.
#[derive(Debug, Clone)]
enum Sub {
    Enter {
        subtree: Subtree,
        above: Subtree,
        key: [u8; 1],
        position: u8,
    },
    Drop(Subtree),
    Clear(Subtree),
    Move {
        from: Subtree,
        to: Subtree,
        above: Subtree,
        key: [u8; 1],
        position: u8,
        read: Option<Handle>,
        below: Vec<(Subtree, Subtree)>,
    },
}

/// One batch.
#[derive(Debug, Clone, Default)]
struct Written {
    changes: Vec<Change>,
    subs: Vec<Sub>,
    records: Vec<(Unit, [u8; 1], Vec<u8>)>,
    /// The batch is not tight: a change set of it puts a node and
    /// leaves it with nothing over it, as a storage batch does that
    /// keeps a put over a later delete of its key.
    loose: bool,
}

/// The node that `spec` is, as a batch puts it.
fn node_of(spec: &Put) -> NodePut<'_> {
    let mut node = put(&spec.key, &spec.hash, ValuePut::Value(&spec.value), None);
    if let Some((key, hash, left)) = &spec.child {
        match left {
            true => node.left = link(key, hash),
            false => node.right = link(key, hash),
        }
    }
    node.hosted = match &spec.hosts {
        Hosts::Keep => Hosted::Keep,
        Hosts::These(of) => Hosted::Set(of),
    };
    node
}

fn apply(txn: &Txn<'_>, pages: &Arc<dyn Epoch>, written: &Written) -> Result<(), WriterError> {
    let nodes: Vec<Vec<NodePut<'_>>> = (written.changes.iter())
        .map(|change| change.puts.iter().map(node_of).collect())
        .collect();
    let removed: Vec<Vec<&[u8]>> = (written.changes.iter())
        .map(|change| change.removed.iter().map(|key| &key[..]).collect())
        .collect();
    let merks: Vec<MerkWrite<'_>> = (written.changes.iter().enumerate())
        .map(|(at, change)| MerkWrite {
            subtree: change.subtree,
            nodes: &nodes[at],
            removed: &removed[at],
            root: match &change.root {
                None => RootPut::Keep,
                Some(root) => RootPut::Set(root.as_ref().map(|key| &key[..])),
            },
            anchored: false,
            whole: false,
        })
        .collect();
    let subtrees: Vec<SubtreeWrite<'_>> = (written.subs.iter())
        .map(|sub| match sub {
            Sub::Enter {
                subtree,
                above,
                key,
                position,
            } => SubtreeWrite::EnterIfAbsent {
                subtree: *subtree,
                tree_type: &[0],
                host: Some(HostPut {
                    subtree: *above,
                    key,
                    position: *position,
                }),
            },
            Sub::Drop(subtree) => SubtreeWrite::Drop { subtree: *subtree },
            Sub::Clear(subtree) => SubtreeWrite::Clear { subtree: *subtree },
            Sub::Move {
                from,
                to,
                above,
                key,
                position,
                read,
                below,
            } => SubtreeWrite::Move {
                from: *from,
                to: *to,
                host: HostPut {
                    subtree: *above,
                    key,
                    position: *position,
                },
                read: read.map(Handle::carried),
                below,
            },
        })
        .collect();
    let records: Vec<RecordWrite<'_>> = (written.records.iter())
        .map(|(unit, key, value)| RecordWrite::Put {
            unit: *unit,
            key,
            value,
        })
        .collect();
    let batch = Batch {
        merks: &merks,
        subtrees: &subtrees,
        records: &records,
    };
    let staged = Staged {
        tight: !written.loose,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&batch, &staged, &**pages).map(|_| ())
}

/// The root of a Merk and the hash of each of its nodes, as the
/// batches of a history left them.
#[derive(Debug, Clone, Default)]
struct Shape {
    root: Option<Key>,
    hash: BTreeMap<Key, [u8; 32]>,
    /// The number of the last move of the root, among the moves of
    /// every root of the store.
    moved: u32,
}

impl Shape {
    /// A Merk with no node, made at the move `moves` of the store.
    fn new(moves: &mut u32) -> Self {
        let mut shape = Self::default();
        shape.rooted(Some(0), moves);
        shape.root = None;
        shape
    }

    fn rooted(&mut self, root: Option<Key>, moves: &mut u32) {
        if self.root != root {
            *moves += 1;
            self.moved = *moves;
        }
        self.root = root;
    }
}

/// What the put of a host says of the Merks at `under`, which are
/// those of one node in the order of their places: each at its place,
/// which is the position that it was entered with. Where a place
/// before one of them holds none, no list says them, and the put keeps
/// what the node hosts: the commit states the node then, or refuses.
fn by_place(under: &[Path], named: impl Fn(&Path) -> Subtree) -> Hosts {
    let at_its_place = |(at, merk): (usize, &Path)| {
        (merk.last()).is_some_and(|last| usize::from(place(*last)) == at)
    };
    if under.iter().enumerate().all(at_its_place) {
        Hosts::These(under.iter().map(named).collect())
    } else {
        Hosts::Keep
    }
}

/// The store that the writer is over.
struct Real {
    pages: MemPages<Plain>,
    session: Session,
    /// By the generation that the model gives a Merk.
    shapes: BTreeMap<G, Shape>,
    hashes: u8,
    /// How many moves of a root the batches made.
    moves: u32,
    /// Every path that the map had a Merk under.
    used: BTreeSet<Path>,
}

/// What the driver keeps of the store beside the writer.
type Books = (BTreeMap<G, Shape>, u8, BTreeSet<Path>);

/// The name of a refusal: what it is, with no number of a node or of a
/// Merk in it.
fn named(error: &WriterError) -> String {
    let said = format!("{error:?}");
    let plain: String = said
        .chars()
        .map(|said| if said.is_ascii_digit() { '#' } else { said })
        .collect();
    let mut plain = plain.replace("##", "#");
    while plain.contains("##") {
        plain = plain.replace("##", "#");
    }
    plain
}

impl Real {
    /// What the driver keeps of the store, to put back behind a commit
    /// that the writer refuses.
    fn books(&self) -> Books {
        (self.shapes.clone(), self.hashes, self.used.clone())
    }

    fn put_back(&mut self, (shapes, hashes, used): Books) {
        self.shapes = shapes;
        self.hashes = hashes;
        self.used = used;
    }

    fn new() -> Result<Self, WriterError> {
        let pages = MemPages::new(Plain);
        let session = Session::after(Counter::NONE).over_empty_pages(pages.epoch());
        let real = Self {
            pages,
            session: session.with_base(prefix(&[])).held_under_every_prefix(),
            shapes: BTreeMap::from([(super::BASE, Shape::default())]),
            hashes: 0,
            moves: 0,
            used: BTreeSet::from([Path::new()]),
        };
        let txn = real.session.begin();
        let enter = [SubtreeWrite::EnterIfAbsent {
            subtree: prefix(&[]),
            tree_type: &[0],
            host: None,
        }];
        let batch = Batch {
            subtrees: &enter,
            ..Batch::default()
        };
        let view = txn.pin();
        let pages = view.under().pages().expect("a view over pages");
        txn.apply(&batch, &Staged::at(txn.stamp()), &**pages)?;
        txn.commit()?;
        Ok(real)
    }

    fn hash(&mut self) -> [u8; 32] {
        self.hashes = self.hashes % 250 + 1;
        [self.hashes; 32]
    }

    /// The node under `key` of the Merk at `path`, as a batch puts it:
    /// with the child that it links, and with what it hosts where
    /// `hosts` does not say it otherwise.
    fn spec(&self, world: &World, path: &[Key], key: Key, hosts: Option<Hosts>) -> Put {
        let merk = &world.truth[path];
        let node = &merk.nodes[&key];
        let shape = &self.shapes[&merk.merk];
        // The element of a tree has the root of each Merk that it
        // hosts in its value (`tree-layout.md` C3), so a write of a
        // host that changes its hashes alone moves no root, and the
        // writer states none for it. Here the value says the last move
        // of each root by its number: the next write of the host after
        // a move has another value, also where the batch of the move
        // left the host unwritten and a later one brought the old root
        // back, or where the Merk was cleared between.
        let roots = |name: &str| {
            let under = world.under(path, key);
            let hosted = under.iter().filter(|at| world.truth[*at].hosted);
            let moved = hosted.filter_map(|at| {
                let shape = self.shapes.get(&world.truth[at].merk)?;
                Some((at.last().copied(), shape.moved))
            });
            format!("{name} {:?}", moved.collect::<Vec<_>>()).into_bytes()
        };
        let value = match node.element {
            Element::Item(version) => format!("item {version}").into_bytes(),
            Element::Tree(Sort::Nodes) => roots("a tree"),
            Element::Tree(Sort::Records) => roots("a tree of records"),
        };
        let linked = |key: &Key| merk.nodes.get(key).is_some_and(|node| !node.unlinked);
        let child = (shape.root == Some(key) && linked(&other(key))).then(|| {
            (
                key_of(other(key)),
                shape.hash[&other(key)],
                other(key) < key,
            )
        });
        let hosts = hosts.unwrap_or_else(|| match node.element {
            Element::Item(_) => Hosts::Keep,
            Element::Tree(_) => {
                let under = world.under(path, key).into_iter();
                let hosted: Vec<Path> = under.filter(|at| world.truth[at].hosted).collect();
                by_place(&hosted, |at| prefix(at))
            }
        });
        Put {
            key: key_of(key),
            hash: shape.hash[&key],
            value,
            child,
            hosts,
        }
    }

    /// The Merk at `path` with every node that a node links or that is
    /// its root, and its root.
    fn whole(&self, world: &World, path: &[Key]) -> Change {
        let merk = &world.truth[path];
        let shape = &self.shapes[&merk.merk];
        let linked = merk.nodes.iter().filter(|(_, node)| !node.unlinked);
        Change {
            subtree: prefix(path),
            puts: linked
                .map(|(key, _)| self.spec(world, path, *key, None))
                .collect(),
            removed: Vec::new(),
            root: Some(shape.root.map(key_of)),
        }
    }

    /// One node of the Merk at `path`, with its root kept.
    fn only(&self, world: &World, path: &[Key], key: Key, hosts: Hosts) -> Change {
        Change {
            subtree: prefix(path),
            puts: vec![self.spec(world, path, key, Some(hosts))],
            removed: Vec::new(),
            root: None,
        }
    }

    /// The hashes that go up from the Merk at `path`: the node that
    /// hosts it gets another hash, and so on up; each Merk on the way
    /// is written whole.
    fn up(&mut self, world: &World, path: &[Key], way: Way) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut at = path.to_vec();
        while let Some((last, above)) = at.split_last().map(|(last, above)| (*last, above.to_vec()))
        {
            if !world.truth.get(&at).is_some_and(|merk| merk.hosted) {
                break;
            }
            let key = node_key(last);
            self.rehash(world, &above, key);
            let mut whole = self.whole(world, &above);
            if way == Way::Keeps {
                for put in &mut whole.puts {
                    if put.key == key_of(key) {
                        put.hosts = Hosts::Keep;
                    }
                }
            }
            changes.push(whole);
            at = above;
        }
        changes
    }

    /// Another hash for the node under `key` of the Merk at `path`.
    fn rehash(&mut self, world: &World, path: &[Key], key: Key) {
        let hash = self.hash();
        let merk = world.truth[path].merk;
        let shape = self.shapes.get_mut(&merk).expect("a Merk that stands");
        shape.hash.insert(key, hash);
    }

    /// The put of the node that hosts a Merk which its batch enters or
    /// clears, in the way of the batch.
    fn host_put(&mut self, world: &World, path: &[Key], key: Key, way: Way) -> Option<Change> {
        match way {
            Way::Unwritten => None,
            Way::Said => {
                let hosts = self.spec(world, path, key, None).hosts;
                Some(self.only(world, path, key, hosts))
            }
            Way::Keeps => {
                self.rehash(world, path, key);
                Some(self.only(world, path, key, Hosts::Keep))
            }
        }
    }

    /// The batch that makes `op`, which takes the model from `before`
    /// to `after`. `host` says what the batch writes beside what the
    /// operation names: whether a batch that enters a Merk, clears
    /// one, or moves one away from a node that stays, writes that
    /// node; whether a tree that is put again says what it hosts; and
    /// whether the hashes go up, so that the node which hosts the Merk
    /// that the batch writes into is written, and every node above it.
    fn batch(&mut self, op: &Op, before: &World, after: &World, way: Way) -> Written {
        let mut written = Written::default();
        let host = way != Way::Unwritten;
        match op {
            Op::Make(path, key, _) => {
                let hash = self.hash();
                let shape = self
                    .shapes
                    .get_mut(&after.truth[path].merk)
                    .expect("a Merk");
                shape.hash.insert(*key, hash);
                shape.rooted(Some(*key), &mut self.moves);
                written.changes.push(self.whole(after, path));
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::Enter(at) => {
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                let made = Shape::new(&mut self.moves);
                self.shapes.insert(after.truth[at].merk, made);
                written.subs.push(Sub::Enter {
                    subtree: prefix(at),
                    above: prefix(path),
                    key: key_of(key),
                    position: place(*last),
                });
                written.changes.extend(self.host_put(after, path, key, way));
            }
            Op::Write(path, key, alone) => {
                let merk = after.truth[path].merk;
                let made = !before.truth[path].nodes.contains_key(key);
                if *alone {
                    written
                        .changes
                        .push(self.only(after, path, *key, Hosts::Keep));
                } else {
                    let hash = self.hash();
                    let shape = self.shapes.get_mut(&merk).expect("a Merk");
                    shape.hash.insert(*key, hash);
                    if made {
                        shape.rooted(Some(*key), &mut self.moves);
                    }
                    written.changes.push(self.whole(after, path));
                    if host {
                        written.changes.extend(self.up(after, path, way));
                    }
                }
            }
            Op::Unlinked(path, key) => {
                let hash = self.hash();
                let shape = self
                    .shapes
                    .get_mut(&after.truth[path].merk)
                    .expect("a Merk");
                shape.hash.insert(*key, hash);
                written
                    .changes
                    .push(self.only(after, path, *key, Hosts::Keep));
            }
            Op::Unlink(path, key, put) => {
                let merk = after.truth[path].merk;
                // The node as the last batch that wrote it put it: it
                // links the other node where it was the root.
                let as_it_was = self.spec(before, path, *key, Some(Hosts::Keep));
                let over = other(*key);
                let linked =
                    (after.truth[path].nodes.get(&over)).is_some_and(|node| !node.unlinked);
                let hash = self.hash();
                let shape = self.shapes.get_mut(&merk).expect("a Merk");
                if linked {
                    shape.hash.insert(over, hash);
                }
                if shape.root == Some(*key) {
                    shape.rooted(linked.then_some(over), &mut self.moves);
                }
                let mut whole = self.whole(after, path);
                if *put {
                    whole.puts.push(as_it_was);
                }
                written.changes.push(whole);
                written.loose = true;
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::ItemOver(path, key) => {
                for at in before.under(path, *key) {
                    written.subs.push(Sub::Drop(prefix(&at)));
                }
                let hash = self.hash();
                let shape = self
                    .shapes
                    .get_mut(&after.truth[path].merk)
                    .expect("a Merk");
                shape.hash.insert(*key, hash);
                let mut whole = self.whole(after, path);
                for put in &mut whole.puts {
                    if put.key == key_of(*key) {
                        put.hosts = Hosts::These(Vec::new());
                    }
                }
                written.changes.push(whole);
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::RecordOver(path, key) => {
                let unit = Unit::data(prefix(path));
                written
                    .records
                    .push((unit, key_of(*key), b"a record".to_vec()));
                self.gone(after, path, *key);
                // The record takes the node. Where it is an item and
                // no other node of the Merk is linked, the record alone
                // says so; else the Merk is written, and the change set
                // removes the node: one that leaves a node with no link
                // to it, above a host, is no batch.
                let tree = matches!(before.truth[path].nodes[key].element, Element::Tree(_));
                let others = after.truth[path].nodes.values().any(|node| !node.unlinked);
                if host || others || tree {
                    let mut whole = self.whole(after, path);
                    whole.removed.push(key_of(*key));
                    written.changes.push(whole);
                }
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::Remove(path, key, drop) => {
                for at in before.under(path, *key) {
                    if *drop {
                        written.subs.push(Sub::Drop(prefix(&at)));
                    }
                }
                self.gone(after, path, *key);
                let mut whole = self.whole(after, path);
                whole.removed.push(key_of(*key));
                written.changes.push(whole);
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::DropByPrefix(at) => written.subs.push(Sub::Drop(prefix(at))),
            Op::PutAgain(path, key) => {
                let hash = self.hash();
                let shape = self
                    .shapes
                    .get_mut(&after.truth[path].merk)
                    .expect("a Merk");
                shape.hash.insert(*key, hash);
                let hosts = match way {
                    Way::Said => self.spec(after, path, *key, None).hosts,
                    Way::Unwritten | Way::Keeps => Hosts::Keep,
                };
                written.changes.push(self.only(after, path, *key, hosts));
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::Move(path, key, leaves) => {
                let to_key = other(*key);
                let froms = before.under(path, *key);
                let depth = path.len();
                let to_of = |from: &Path| below(path, step(to_key, place(from[depth])));
                let hash = self.hash();
                let shape = self
                    .shapes
                    .get_mut(&after.truth[path].merk)
                    .expect("a Merk");
                shape.hash.insert(to_key, hash);
                shape.rooted(Some(to_key), &mut self.moves);
                if !*leaves {
                    shape.hash.remove(key);
                }
                let hosts = by_place(&froms, |from| prefix(&to_of(from)));
                let mut change = self.only(after, path, to_key, hosts);
                change.root = Some(Some(key_of(to_key)));
                match (*leaves, host) {
                    (false, _) => change.removed.push(key_of(*key)),
                    (true, true) => {
                        change
                            .puts
                            .push(self.spec(after, path, *key, Some(Hosts::Keep)));
                    }
                    (true, false) => {}
                }
                written.changes.push(change);
                // Each Merk of the node goes with it, to its place
                // under the other key.
                for from in &froms {
                    let to = to_of(from);
                    let read = self.handle(before, path, *key);
                    let under = |at: &&Path| at.len() > from.len() && at[..from.len()] == from[..];
                    let carried = |at: &Path| -> Path {
                        to.iter().chain(&at[from.len()..]).copied().collect()
                    };
                    let pairs = before.truth.keys().filter(under);
                    written.subs.push(Sub::Move {
                        from: prefix(from),
                        to: prefix(&to),
                        above: prefix(path),
                        key: key_of(to_key),
                        position: place(from[depth]),
                        read,
                        below: pairs.map(|at| (prefix(at), prefix(&carried(at)))).collect(),
                    });
                }
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::Clear(at) => {
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                let made = Shape::new(&mut self.moves);
                self.shapes.insert(after.truth[at].merk, made);
                written.subs.push(Sub::Clear(prefix(at)));
                written.changes.extend(self.host_put(after, path, key, way));
            }
            Op::Leave(at) => {
                // The Merk is dropped, and its host is put with the
                // rest said.
                let (last, path) = at.split_last().expect("a tree under a key");
                let key = node_key(*last);
                written.subs.push(Sub::Drop(prefix(at)));
                written
                    .changes
                    .extend(self.host_put(after, path, key, Way::Said));
                if host {
                    written.changes.extend(self.up(after, path, way));
                }
            }
            Op::RollBack => {}
        }
        written
    }

    /// The handle of the node under `key` of the Merk at `path`, as a
    /// read of the newest view finds it: in the layer, else in the
    /// pages.
    fn handle(&self, world: &World, path: &[Key], key: Key) -> Option<Handle> {
        let view = self.session.view();
        let standing = view.subtrees.stands.get(prefix(path).as_bytes());
        let standing = standing.and_then(|merk| merk.as_ref())?;
        if let Some(noted) = view.nodes.noted(standing.generation, &key_of(key)) {
            return noted.map(|identity| Handle {
                identity,
                place: None,
            });
        }
        let _ = world;
        let pages = view.under().pages()?;
        let found = Base::find(&**pages, standing.pages?, &key_of(key)).ok()??;
        Some(Handle {
            identity: found.0,
            place: found.1.cell,
        })
    }

    /// The node under `key` of the Merk at `path` is gone: the other,
    /// where one is, is the root.
    fn gone(&mut self, after: &World, path: &[Key], key: Key) {
        let merk = &after.truth[path];
        let shape = self.shapes.get_mut(&merk.merk).expect("a Merk");
        shape.hash.remove(&key);
        if shape.root == Some(key) {
            let stays = merk
                .nodes
                .get(&other(key))
                .is_some_and(|node| !node.unlinked);
            shape.rooted(stays.then(|| other(key)), &mut self.moves);
        }
    }

    /// Makes `op` by one transaction.
    fn make(
        &mut self,
        op: &Op,
        before: &World,
        after: &World,
        way: Way,
    ) -> Result<(), WriterError> {
        let written = self.batch(op, before, after, way);
        self.used.extend(after.truth.keys().cloned());
        let txn = self.session.begin();
        let view = txn.pin();
        let pages = Arc::clone(view.under().pages().expect("a view over pages"));
        if matches!(op, Op::RollBack) {
            // A write that is taken back: an item under a key of the
            // base Merk that the model does not use.
            let hash = [251; 32];
            let node = put(b"z", &hash, ValuePut::Value(b"taken back"), None);
            let merk = MerkWrite {
                subtree: prefix(&[]),
                nodes: std::slice::from_ref(&node),
                removed: &[],
                root: RootPut::Keep,
                anchored: false,
                whole: false,
            };
            let batch = Batch {
                merks: std::slice::from_ref(&merk),
                ..Batch::default()
            };
            txn.apply(&batch, &Staged::at(txn.stamp()), &*pages)?;
            return txn.rollback();
        }
        apply(&txn, &pages, &written)?;
        txn.commit().map(|_| ())
    }

    /// The generation that the view has under each path of the map.
    fn generations(&self, world: &World) -> Result<BTreeMap<Path, Generation>, String> {
        let view = self.session.view();
        let mut real = BTreeMap::new();
        for path in world.truth.keys() {
            match view.subtrees.stands.get(prefix(path).as_bytes()) {
                Some(Some(merk)) => real.insert(path.clone(), merk.generation),
                None if path.is_empty() => continue,
                other => {
                    return Err(format!(
                        "the map has a Merk at {path:?}, and the view has {:?} under its prefix",
                        other.map(|merk| merk.as_ref().map(|merk| merk.generation))
                    ))
                }
            };
        }
        Ok(real)
    }

    /// The fold over the groups that the writer stated since the last
    /// hand-over, held to the map: a Merk that they name stands by the
    /// fold exactly where the map has it.
    fn folded_to_the_map(&self, world: &World) -> Result<(), String> {
        let real = self.generations(world)?;
        let standing: BTreeSet<Generation> = real.values().copied().collect();
        let (stood, roots) = self.session.folded_now()?;
        for (merk, stands) in stood {
            if stands != standing.contains(&merk) {
                let at = real
                    .iter()
                    .find(|(_, of)| **of == merk)
                    .map(|(path, _)| path);
                return Err(format!(
                    "the fold says {} of the Merk {merk:?}, and the map has it at {at:?}",
                    if stands {
                        "that it stands"
                    } else {
                        "that it stands no more"
                    }
                ));
            }
        }
        // The root that the newest record of a host states of a Merk
        // is the root that the batches left it.
        let view = self.session.view();
        for (path, generation) in &real {
            let Some(stated) = roots.get(generation) else {
                continue;
            };
            let shape = &self.shapes[&world.truth[path].merk];
            let root = match shape.root {
                None => None,
                Some(key) => match view.nodes.noted(*generation, &key_of(key)) {
                    Some(noted) => noted,
                    None => {
                        let standing = view.subtrees.stands.get(prefix(path).as_bytes());
                        let under = standing.and_then(|merk| merk.as_ref()?.pages);
                        let pages = view.under().pages().ok_or("no pages under the view")?;
                        let found = match under {
                            Some(under) => Base::find(&**pages, under, &key_of(key))?,
                            None => None,
                        };
                        found.map(|(identity, _)| identity)
                    }
                },
            };
            if *stated != root {
                return Err(format!(
                    "the newest record of the host of the Merk at {path:?} states the root \
                     {stated:?}, and its root is {root:?}"
                ));
            }
        }
        Ok(())
    }

    /// The pages behind a hand-over, held to the map: every Merk of
    /// the map is entered under its prefix, with its nodes under their
    /// keys, its records, and the Merks that its nodes host; and
    /// nothing is entered under a prefix that the map has no Merk at.
    fn pages_to_the_map(&self, world: &World) -> Result<(), String> {
        let read = |why: String| format!("a read of the pages: {why}");
        let view = self.session.view();
        let pages = view.under().pages().ok_or("no pages under the view")?;
        let mut generations: BTreeMap<&Path, Generation> = BTreeMap::new();
        for path in world.truth.keys() {
            let entry = Base::entry(&**pages, prefix(path)).map_err(read)?;
            let named = entry.and_then(|entry| entry.merk);
            let Some(named) = named else {
                return Err(format!("the pages have no Merk entered at {path:?}"));
            };
            generations.insert(path, named.generation);
        }
        for (path, merk) in &world.truth {
            let subtree = prefix(path);
            let generation = generations[path];
            for key in KEYS {
                let found = Base::find(&**pages, subtree, &key_of(key)).map_err(read)?;
                let node = merk.nodes.get(&key);
                match (node, &found) {
                    (Some(node), Some(_)) if !node.unlinked => {}
                    (None, None) => {}
                    (Some(node), None) if node.unlinked => {
                        let row = row_key(Unit::data(subtree), generation, &key_of(key));
                        let row = row.map_err(|error| read(format!("{error:?}")))?;
                        if self.pages.row(&row).is_none() {
                            return Err(format!(
                                "the pages have no row of the record that no node links, under \
                                 {key} at {path:?}"
                            ));
                        }
                    }
                    (node, found) => {
                        return Err(format!(
                            "under {key} at {path:?} the map has {:?} and the pages {}",
                            node.map(|node| node.element),
                            if found.is_some() { "a node" } else { "no node" }
                        ));
                    }
                }
                // What the node hosts.
                if let (Some(node), Some((identity, record))) = (node, &found) {
                    let hosted = match record.cell {
                        Some(at) => Below::hosted(&**pages, *identity, at).map_err(read)?,
                        None => Vec::new(),
                    };
                    let under = world.under(path, key);
                    let stands = under.iter().filter(|at| world.truth[*at].hosted);
                    let expected: Vec<Generation> = stands.map(|at| generations[at]).collect();
                    let hosted: Vec<Generation> =
                        hosted.iter().map(|merk| merk.generation).collect();
                    if hosted != expected && !node.unlinked {
                        return Err(format!(
                            "the node under {key} at {path:?} hosts {hosted:?} in the pages, and \
                             the map has {expected:?} under it"
                        ));
                    }
                }
            }
            for key in &merk.records {
                let unit = Unit::data(subtree);
                let record = Base::record(&**pages, unit, &key_of(*key)).map_err(read)?;
                if record.is_none() {
                    return Err(format!("the pages have no record under {key} at {path:?}"));
                }
            }
            // And no other: a row that was left under the prefix, of
            // this Merk or of one that stood there, is a record that
            // the map has not.
            for key in KEYS {
                let unlinked = merk.nodes.get(&key).is_some_and(|node| node.unlinked);
                if merk.records.contains(&key) || unlinked {
                    continue;
                }
                let unit = Unit::data(subtree);
                let record = Base::record(&**pages, unit, &key_of(key)).map_err(read)?;
                if record.is_some() {
                    return Err(format!(
                        "the pages have a record under {key} at {path:?}, where the map has none"
                    ));
                }
            }
        }
        for path in &self.used {
            if world.truth.contains_key(path) {
                continue;
            }
            let entry = Base::entry(&**pages, prefix(path)).map_err(read)?;
            if entry.is_some() {
                return Err(format!(
                    "the pages have a Merk entered at {path:?}, where the map has none"
                ));
            }
        }
        Ok(())
    }
}

/// The store that a history starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Start {
    pub(super) levels: usize,
    /// Whether it is the filled store of the model, in the pages.
    pub(super) filled: bool,
    /// Whether its nodes host up to [`PLACES`] Merks.
    pub(super) wide: bool,
}

impl Start {
    /// The operations that fill it, as [`super::filled`] has them.
    fn ops(self) -> Vec<Op> {
        if !self.filled {
            return Vec::new();
        }
        if self.wide {
            return super::wide_ops();
        }
        let mut ops = vec![
            Op::Make(vec![], 0, Sort::Nodes),
            Op::Enter(vec![0]),
            Op::Make(vec![0], 0, Sort::Records),
            Op::Enter(vec![0, 0]),
            Op::Write(vec![0, 0], 0, false),
            Op::Write(vec![0], 1, false),
        ];
        if self.levels > 2 {
            ops.push(Op::Make(vec![0, 0], 1, Sort::Nodes));
            ops.push(Op::Enter(vec![0, 0, 1]));
            ops.push(Op::Write(vec![0, 0, 1], 0, false));
        }
        ops
    }

    fn world(self) -> World {
        match (self.filled, self.wide) {
            (true, false) => super::filled(self.levels),
            (true, true) => super::wide(),
            (false, _) => self.empty(),
        }
    }

    /// The store with nothing in it.
    fn empty(self) -> World {
        let places = if self.wide { PLACES } else { 1 };
        World::new(self.levels).with_places(places)
    }
}

/// The operations of a history, each handed over or not.
pub(super) type History = Vec<(Op, bool)>;

/// What was made through the writer.
#[derive(Debug, Clone, Default)]
pub(super) struct Tally {
    pub(super) histories: usize,
    pub(super) commits: usize,
    pub(super) hand_overs: usize,
    /// The histories that the writer refused, by the name of the
    /// refusal and what refused: a batch, a commit or a hand-over.
    /// Each with the first history that was refused so.
    pub(super) refused: BTreeMap<String, (usize, History, u64)>,
    /// The histories that ended before an operation in a Merk that no
    /// element hosts, or below one: the writer takes a read of such a
    /// Merk and its drop by its prefix, and has no pages yet for what
    /// is written into it behind its hand-over.
    pub(super) unhosted: usize,
    /// The histories that ended behind a commit which took a tree
    /// above a Merk that no element hosts: the views have that Merk
    /// standing no more from there on, and the model has it standing
    /// by its entry.
    pub(super) above_unhosted: usize,
    /// The operations that were made behind a commit which the writer
    /// refused by name, from the state before that commit.
    pub(super) behind: usize,
    /// The operations that the writer refused where their batch wrote
    /// some of the hosts and took where it wrote others: the search
    /// goes on behind the commit that was taken.
    pub(super) either: usize,
    /// The drawn histories that went to their end with no commit and
    /// no hand-over refused.
    pub(super) whole: usize,
    /// The commits that put a node as it was and left it with nothing
    /// over it.
    pub(super) left: usize,
}

/// The refusals that the writer answers a history of the model with,
/// each by words of its name: two at the commit for a Merk that no
/// element hosts; the hand-over's for a node that is stated alone in
/// a Merk whose host a flat record takes, or a removal with no drop;
/// and two at the commit for a node whose Merks would not lie at the
/// places that its record names them by, which is the first places
/// with none empty between.
const REFUSALS: [&str; 5] = [
    "is hosted by no element, and a move brought it",
    "is dropped or cleared, and no element hosts that Merk",
    "is not found, no element hosts it",
    "lies before one that the node hosts still",
    "at a place with nothing before it, and its batch does not say what the node hosts",
];

impl Tally {
    /// Counts a refusal by `name`. A refusal by another name than
    /// those of [`REFUSALS`] is a history that is not held: the
    /// maker's words for a group that it does not take are no answer
    /// of the writer.
    fn refuse(&mut self, name: String, history: &[(Op, bool)], written: u64) -> Result<(), String> {
        if !REFUSALS.iter().any(|known| name.contains(known)) {
            return Err(format!("refused by no name of the writer's: {name}"));
        }
        let known = self.refused.entry(name.chars().take(126).collect());
        known.or_insert_with(|| (0, history.to_vec(), written)).0 += 1;
        Ok(())
    }
}

/// Whether `op` writes in a Merk of `world` that no element hosts and
/// that is not the base Merk, or below such a Merk.
fn in_unhosted(world: &World, op: &Op) -> bool {
    let within = |written: &Path| {
        let unhosted = (world.truth.iter()).filter(|(at, merk)| !merk.hosted && !at.is_empty());
        (unhosted.map(|(at, _)| at))
            .any(|at| written.len() >= at.len() && written[..at.len()] == at[..])
    };
    match op {
        Op::Make(path, ..)
        | Op::Write(path, ..)
        | Op::Unlinked(path, _)
        | Op::Unlink(path, ..)
        | Op::ItemOver(path, _)
        | Op::RecordOver(path, _)
        | Op::Remove(path, ..)
        | Op::PutAgain(path, _)
        | Op::Move(path, ..)
        | Op::Enter(path)
        | Op::Clear(path) => within(path),
        Op::DropByPrefix(_) | Op::Leave(_) | Op::RollBack => false,
    }
}

/// Whether `op` takes a tree of `world` above a Merk that no element
/// hosts: by a drop or a clear of the tree, or by the removal of its
/// host with no drop where the tree holds nothing and leaves with it.
fn above_unhosted(world: &World, op: &Op) -> bool {
    let taken: Vec<Path> = match op {
        Op::ItemOver(path, key) | Op::Remove(path, key, true) => world.under(path, *key),
        Op::Remove(path, key, false) => {
            let under = world.under(path, *key).into_iter();
            under.filter(|at| !world.holds(at)).collect()
        }
        Op::Clear(at) | Op::DropByPrefix(at) | Op::Leave(at) => vec![at.clone()],
        _ => return false,
    };
    let unhosted = || (world.truth.iter()).filter(|(_, merk)| !merk.hosted);
    taken.iter().any(|taken| {
        world.truth.contains_key(taken)
            && (unhosted().map(|(at, _)| at))
                .any(|at| at.len() > taken.len() && at[..taken.len()] == taken[..])
    })
}

/// How a history went.
enum Went {
    Held,
    /// The writer refused a commit of it by name, and the history went
    /// on from the state before that commit: whether the commit was
    /// that of the last operation.
    Behind(bool),
    /// The writer refused a hand-over of it by name: nothing follows.
    Refused,
    /// It ended where the model and the views of the writer differ
    /// from there on.
    Ended,
}

/// Makes `history` through the writer, from `start`: each operation by
/// one transaction, with a hand-over behind those that the history
/// hands over. The bit of `written` at the place of an operation says
/// whether its batch writes the node that hosts the Merk it enters,
/// clears or moves away. `Err` says where the fold or the pages are
/// not held to the map of the model.
fn drive(
    start: Start,
    history: &[(Op, bool)],
    written: u64,
    tally: &mut Tally,
) -> Result<Went, String> {
    let mut real = Real::new().map_err(|error| format!("a store: {error:?}"))?;
    let mut world = start.empty();
    let fill = start.ops();
    let filled = fill.len();
    let fill = fill.into_iter().map(|op| (op, false));
    let steps: Vec<(Op, bool)> = fill.chain(history.iter().cloned()).collect();
    tally.histories += 1;
    // The place of the last operation whose commit the writer refused.
    let mut refused = None;
    for (at, (op, handed)) in steps.iter().enumerate() {
        let host = match at < filled {
            true => Way::Said,
            false => way(written, at - filled),
        };
        // Behind a refused commit the history goes on from the state
        // before it: an operation that the model does not take from
        // there is left out.
        if refused.is_some() {
            if !world.ops(Plant::Nothing).contains(op) {
                continue;
            }
            tally.behind += 1;
        }
        if in_unhosted(&world, op) {
            tally.unhosted += 1;
            return Ok(Went::Ended);
        }
        let above = above_unhosted(&world, op);
        let before = world.clone();
        let books = real.books();
        world.apply(op, Plant::Nothing);
        let said = |why: String| {
            format!(
                "behind the operation {} ({op:?}): {why}",
                at + 1 - filled.min(at + 1)
            )
        };
        if let Err(error) = real.make(op, &before, &world, host) {
            let what = if matches!(error, WriterError::Batch(_)) {
                "a batch"
            } else {
                "a commit"
            };
            let done = &history[..(at + 1).saturating_sub(filled)];
            tally.refuse(format!("{what}: {}", named(&error)), done, written)?;
            // A commit that is refused publishes nothing and leaves
            // its transaction empty. The fold is as it was, and the
            // history goes on from there, with no hand-over of this
            // operation.
            real.put_back(books);
            world = before;
            refused = Some(at);
            real.folded_to_the_map(&world)
                .map_err(|why| said(format!("its commit is refused, and {why}")))?;
            continue;
        }
        tally.commits += 1;
        tally.left += usize::from(matches!(op, Op::Unlink(.., true)));
        if above {
            // The commit is taken where the pages have the Merk as one
            // that no element hosts. Its hand-over is made, and the
            // history ends.
            if *handed && let Err(error) = real.pages.hand_over(&real.session) {
                let done = &history[..(at + 1).saturating_sub(filled)];
                tally.refuse(format!("a hand-over: {}", named(&error)), done, written)?;
                return Ok(Went::Refused);
            }
            tally.above_unhosted += 1;
            return Ok(Went::Ended);
        }
        real.folded_to_the_map(&world).map_err(said)?;
        if *handed || at + 1 == filled {
            world
                .hand_over(Plant::Nothing)
                .map_err(|why| format!("the model: {why}"))?;
            if let Err(error) = real.pages.hand_over(&real.session) {
                let done = &history[..(at + 1).saturating_sub(filled)];
                tally.refuse(format!("a hand-over: {}", named(&error)), done, written)?;
                return Ok(Went::Refused);
            }
            tally.hand_overs += 1;
            real.pages_to_the_map(&world).map_err(said)?;
        }
    }
    Ok(match refused {
        Some(at) => Went::Behind(at + 1 == steps.len()),
        None => Went::Held,
    })
}

/// A history that is not held, with the nodes that its batches wrote
/// and why.
pub(super) type NotHeld = (History, u64, String);

/// The histories that are not held, by the kind of what is not held:
/// the count of each kind and its first history.
#[derive(Debug)]
pub(super) struct Finds {
    /// The search ends at this many histories.
    until: usize,
    count: usize,
    kinds: BTreeMap<String, (usize, NotHeld)>,
}

impl Finds {
    pub(super) fn until(until: usize) -> Self {
        Self {
            until,
            count: 0,
            kinds: BTreeMap::new(),
        }
    }

    /// The kind of what is not held: its words behind the operation,
    /// with every number left open.
    fn kind(why: &str) -> String {
        let what = why.split_once("): ").map_or(why, |(_, what)| what);
        let mut kind = String::new();
        for letter in what.chars() {
            let letter = if letter.is_ascii_digit() { '#' } else { letter };
            if letter != '#' || !kind.ends_with('#') {
                kind.push(letter);
            }
        }
        kind
    }

    /// Takes a history that is not held. Whether the search ends.
    fn take(&mut self, history: &[(Op, bool)], written: u64, why: String) -> bool {
        self.count += 1;
        let kind = self.kinds.entry(Self::kind(&why));
        kind.or_insert_with(|| (0, (history.to_vec(), written, why)))
            .0 += 1;
        self.count >= self.until
    }

    /// Each kind with a shorter history of it in the place of its
    /// first ([`shrunk`]), and what `said` says of that first.
    fn shorter(&mut self, start: Start, said: &dyn Fn(&NotHeld) -> String) {
        for (kind, (_, first)) in &mut self.kinds {
            let from = said(first);
            *first = shrunk(start, first, kind);
            first.2 += &from;
        }
    }

    pub(super) fn first(self) -> Option<NotHeld> {
        self.kinds.into_values().map(|(_, found)| found).next()
    }

    fn shown(&self) -> String {
        let kinds = self.kinds.iter().map(|(kind, (count, first))| {
            format!(
                "{count} histories: {kind}\n  the first:\n  {}",
                shown(first).replace('\n', "\n  ")
            )
        });
        kinds.collect::<Vec<_>>().join("\n")
    }
}

/// [`drive`], with a check of the writer or of the maker that fails
/// taken as a history that is not held, by the words of the check.
fn driven(
    start: Start,
    history: &[(Op, bool)],
    written: u64,
    tally: &mut Tally,
) -> Result<Went, String> {
    let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drive(start, history, written, tally)
    }));
    went.unwrap_or_else(|check| {
        let said = check.downcast_ref::<String>().map(String::as_str);
        let said = said.or_else(|| check.downcast_ref::<&str>().copied());
        Err(format!(
            "a check fails: {}",
            said.unwrap_or("with no words")
        ))
    })
}

/// A search of the histories of the model, made through the writer.
struct Search<'a> {
    start: Start,
    ways: &'a dyn Fn(bool, usize) -> Vec<u64>,
    tally: &'a mut Tally,
    finds: &'a mut Finds,
    /// The stores of the model that were come to, each with the most
    /// operations that were left then; apart, those that were come to
    /// behind a commit which the writer refused.
    seen: BTreeMap<(u64, u64, bool), usize>,
    /// Whether the writer refused a commit of the history so far.
    behind: bool,
    history: Vec<(Op, bool)>,
}

impl Search<'_> {
    /// Goes on from `world` for `left` operations. Whether the search
    /// ends.
    fn go(&mut self, world: &World, left: usize) -> bool {
        if left == 0 {
            return false;
        }
        for op in world.ops(Plant::Nothing) {
            let mut next = world.clone();
            next.apply(&op, Plant::Nothing);
            for handed in [false, true] {
                let mut next = next.clone();
                self.history.push((op.clone(), handed));
                if handed {
                    next.hand_over(Plant::Nothing).expect("the model holds");
                }
                let (mut follows, mut refused) = (false, false);
                for written in (self.ways)(self.start.wide, self.history.len()) {
                    match driven(self.start, &self.history, written, self.tally) {
                        Ok(Went::Held | Went::Behind(false)) => follows = true,
                        Ok(Went::Behind(true)) => refused = true,
                        Ok(Went::Refused | Went::Ended) => {}
                        Err(why) => {
                            if self.finds.take(&self.history, written, why) {
                                return true;
                            }
                        }
                    }
                }
                // Behind a commit that the writer refused, the search
                // goes on from the store before it.
                let (from, behind) = match (follows, refused) {
                    (true, either) => {
                        self.tally.either += usize::from(either);
                        (Some(&next), self.behind)
                    }
                    (false, true) => (Some(world), true),
                    (false, false) => (None, false),
                };
                if let Some(from) = from {
                    let told = hashed(&from.told());
                    let told = (told.0, told.1, behind);
                    let known = self.seen.get(&told).is_some_and(|had| *had >= left - 1);
                    if !known {
                        self.seen.insert(told, left - 1);
                        let before = std::mem::replace(&mut self.behind, behind);
                        let ends = self.go(from, left - 1);
                        self.behind = before;
                        if ends {
                            return true;
                        }
                    }
                }
                self.history.pop();
            }
        }
        false
    }
}

/// Every history of the model of up to `most` operations from `start`,
/// made through the writer in each way of `ways`: those that are not
/// held go to `finds`. A store of the model that was come to with as
/// many operations left is gone on from once.
pub(super) fn every(
    start: Start,
    most: usize,
    ways: &dyn Fn(bool, usize) -> Vec<u64>,
    tally: &mut Tally,
    finds: &mut Finds,
) {
    let mut search = Search {
        start,
        ways,
        tally,
        finds,
        seen: BTreeMap::new(),
        behind: false,
        history: Vec::new(),
    };
    search.go(&start.world(), most);
}

/// How a history goes, for the search of a shorter one: `None` where
/// it is held or ends, else the kind of what is not held or the name
/// of its refusal, and the words.
fn goes(start: Start, history: &[(Op, bool)], written: u64) -> Option<(String, String)> {
    let mut tally = Tally::default();
    match driven(start, history, written, &mut tally) {
        Ok(Went::Refused | Went::Behind(_)) => tally
            .refused
            .into_keys()
            .next()
            .map(|name| (name, String::new())),
        Ok(Went::Held | Went::Ended) => None,
        Err(why) => Some((Finds::kind(&why), why)),
    }
}

/// Whether the model takes `history` from `start`.
fn taken(start: Start, history: &[(Op, bool)]) -> bool {
    let mut world = start.world();
    history.iter().all(|(op, handed)| {
        if !world.ops(Plant::Nothing).contains(op) {
            return false;
        }
        world.apply(op, Plant::Nothing);
        match handed {
            true => world.hand_over(Plant::Nothing).is_ok(),
            false => world.tried(Plant::Nothing).is_ok(),
        }
    })
}

/// A shorter history that goes as `found` goes, by `kind`: with
/// operations left out at the end and within, with hand-overs left
/// out, and with the hosts written wherever it goes the same with
/// them, for as long as the model takes it.
fn shrunk(start: Start, found: &NotHeld, kind: &str) -> NotHeld {
    let (mut history, mut written) = (found.0.clone(), found.1);
    let same = |history: &[(Op, bool)], written: u64| {
        let goes = || goes(start, history, written).is_some_and(|(goes, _)| goes == kind);
        !history.is_empty() && taken(start, history) && goes()
    };
    if !same(&history, written) {
        return found.clone();
    }
    let without = |written: u64, at: usize| {
        let cut = |half: u64| (half & ((1 << at) - 1)) | (half >> (at + 1) << at);
        cut(written & 0xFFFF_FFFF) | cut(written >> 32) << 32
    };
    loop {
        let mut less = false;
        if let Some(len) = (1..history.len()).find(|len| same(&history[..*len], written)) {
            history.truncate(len);
            less = true;
        }
        let mut at = 0;
        while at < history.len() {
            let mut tried = history.clone();
            tried.remove(at);
            let hosts = without(written, at);
            match same(&tried, hosts) {
                true => (history, written, less) = (tried, hosts, true),
                false => at += 1,
            }
        }
        for at in 0..history.len() {
            if history[at].1 {
                history[at].1 = false;
                match same(&history, written) {
                    true => less = true,
                    false => history[at].1 = true,
                }
            }
            if written >> at & 1 == 0 && same(&history, written | 1 << at) {
                written |= 1 << at;
                less = true;
            }
        }
        if !less {
            break;
        }
    }
    let of_history = (1u64 << history.len()) - 1;
    written &= of_history | of_history << 32;
    let why = goes(start, &history, written).map_or_else(String::new, |(_, why)| why);
    (history, written, why)
}

fn shown(found: &NotHeld) -> String {
    let steps: Vec<String> = (found.0.iter().enumerate())
        .map(|(at, (op, handed))| {
            let host = match way(found.1, at) {
                Way::Unwritten => "the host not written",
                Way::Said => "the host written",
                Way::Keeps => "the host put as one that keeps",
            };
            format!(
                "{op:?}, {host}{}",
                if *handed { ", handed over" } else { "" }
            )
        })
        .collect();
    format!("{}\n  {}", steps.join("\n  "), found.2)
}

/// Each way of writing the hosts of a history of `len` operations:
/// every host, none, and every second one from either end. In a wide
/// store also: every host as a node that keeps what it hosts, every
/// second one so and the others not written, and every second one so
/// and the others with their Merks said.
fn four_ways(wide: bool, _len: usize) -> Vec<u64> {
    let mut ways = vec![0, 0xFFFF_FFFF, 0x5555_5555, 0xAAAA_AAAA];
    if wide {
        ways.extend([
            0xFFFF_FFFF_FFFF_FFFF,
            0x5555_5555_5555_5555,
            0xAAAA_AAAA_FFFF_FFFF,
        ]);
    }
    ways
}

/// Every way: each operation with its host written and not, and in a
/// wide store each written host with its Merks said and as a node that
/// keeps what it hosts.
fn every_way(wide: bool, len: usize) -> Vec<u64> {
    let written = 0..1u64 << len;
    if !wide {
        return written.collect();
    }
    let keeps = |written: u64| (0..1u64 << len).filter(move |keeps| keeps & !written == 0);
    written
        .flat_map(|written| keeps(written).map(move |keeps| written | keeps << 32))
        .collect()
}

/// What a tally counted, in a line, and its refusals by name, each
/// with a shorter history that is refused so.
fn told(start: Start, tally: &Tally) -> String {
    let mut told = format!(
        "{} histories, {} commits, {} of them of a node that is put as it was with nothing over \
         it, {} hand-overs, {} before a write in a Merk that no element hosts, {} behind a tree \
         taken above one, {} operations behind a refused commit, {} refused and taken by the \
         hosts written",
        tally.histories,
        tally.commits,
        tally.left,
        tally.hand_overs,
        tally.unhosted,
        tally.above_unhosted,
        tally.behind,
        tally.either
    );
    for (refusal, (count, history, written)) in &tally.refused {
        let first = (history.clone(), *written, String::new());
        let first = shown(&shrunk(start, &first, refusal)).replace('\n', "\n    ");
        told += &format!("\n  refused {count} times: {refusal}\n    as in:\n    {first}");
    }
    told
}

/// Every history of up to so many operations from each store of
/// `starts`, in each way of `ways`: none is not held.
fn holds(starts: &[(&str, Start, usize)], ways: &dyn Fn(bool, usize) -> Vec<u64>) {
    let mut not_held = Vec::new();
    for (named, start, most) in starts {
        let began = std::time::Instant::now();
        let mut tally = Tally::default();
        let mut finds = Finds::until(usize::MAX);
        every(*start, *most, ways, &mut tally, &mut finds);
        let told = told(*start, &tally);
        println!(
            "from a store that holds {named}, up to {most} operations: {told}, {:?}",
            began.elapsed()
        );
        finds.shorter(*start, &|_| String::new());
        if finds.count > 0 {
            not_held.push(format!(
                "from a store that holds {named}:\n{}",
                finds.shown()
            ));
        }
    }
    assert!(not_held.is_empty(), "not held:\n{}", not_held.join("\n"));
}

/// With `fault` planted, a history of up to `most` operations from
/// `start` is not held.
fn found(fault: Fault, start: Start, most: usize) {
    let began = std::time::Instant::now();
    plant(Some(fault));
    let mut tally = Tally::default();
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (1..=most).find_map(|most| {
            let mut finds = Finds::until(1);
            every(start, most, &four_ways, &mut tally, &mut finds);
            finds.first()
        })
    }));
    plant(None);
    match found {
        Ok(Some(found)) => println!(
            "{fault:?}, {} operations, {:?}:\n  {}",
            found.0.len(),
            began.elapsed(),
            shown(&found)
        ),
        // A check of the writer itself came first.
        Err(_) => println!(
            "{fault:?}: a check of the writer fails, {:?}",
            began.elapsed()
        ),
        Ok(None) => panic!("{fault:?}: no history of up to {most} operations shows the rule out"),
    }
}

/// A history of `len` operations that `seed` draws: at each step one
/// of the operations that the model takes then, handed over or not,
/// with its hosts written or not.
fn drawn(start: Start, seed: u64, len: usize) -> (Vec<(Op, bool)>, u64) {
    let mut state = (seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let mut world = start.world();
    let mut history = Vec::with_capacity(len);
    let mut written = 0;
    for at in 0..len {
        let ops = world.ops(Plant::Nothing);
        let op = ops[next(ops.len())].clone();
        let handed = next(3) == 0;
        if next(2) == 0 {
            written |= 1 << at;
            if start.wide && next(2) == 0 {
                written |= 1 << (at + 32);
            }
        }
        // The history is drawn as far as it is made ([`drive`]): to an
        // operation in a Merk that no element hosts. Behind it the
        // model and the views differ, and the model has two Merks at
        // one path where a move brings a Merk to the prefix of one
        // that no element hosts.
        if in_unhosted(&world, &op) {
            history.push((op, handed));
            break;
        }
        // An operation that takes a tree above a Merk which no element
        // hosts: where the writer refuses its commit, the history goes
        // on from the state before it, and so it is drawn on from
        // there; where the writer takes it, the history ends.
        if above_unhosted(&world, &op) {
            history.push((op, handed));
            continue;
        }
        world.apply(&op, Plant::Nothing);
        let went = match handed {
            true => world.hand_over(Plant::Nothing),
            false => world.tried(Plant::Nothing).map(|_| ()),
        };
        went.expect("the model holds its own histories");
        history.push((op, handed));
    }
    (history, written)
}

/// `seeds` drawn histories of `len` operations from each store of
/// `starts`: none is not held.
fn holds_drawn(starts: &[(&str, Start)], seeds: std::ops::Range<u64>, len: usize) {
    let mut not_held = Vec::new();
    for (named, start) in starts {
        let began = std::time::Instant::now();
        let mut tally = Tally::default();
        let mut finds = Finds::until(usize::MAX);
        let mut seed_of: Vec<(History, u64, u64)> = Vec::new();
        for seed in seeds.clone() {
            let (history, written) = drawn(*start, seed, len);
            match driven(*start, &history, written, &mut tally) {
                Ok(Went::Held) => tally.whole += 1,
                Ok(Went::Behind(_) | Went::Refused | Went::Ended) => {}
                Err(why) => {
                    seed_of.push((history.clone(), written, seed));
                    finds.take(&history, written, why);
                }
            }
        }
        finds.shorter(*start, &|(history, written, _)| {
            let drawn =
                |(drawn, hosts, _): &&(History, u64, u64)| drawn == history && hosts == written;
            let seed = seed_of.iter().find(drawn).map(|(.., seed)| seed);
            seed.map_or_else(String::new, |seed| {
                format!("\n  (shorter than the seed {seed})")
            })
        });
        let told = told(*start, &tally);
        println!(
            "from a store that holds {named}, the drawn histories of the seeds {seeds:?}, of {len} \
             operations: {told}, {} to their end with nothing refused, {:?}",
            tally.whole,
            began.elapsed()
        );
        if finds.count > 0 {
            not_held.push(format!(
                "from a store that holds {named}:\n{}",
                finds.shown()
            ));
        }
    }
    assert!(not_held.is_empty(), "not held:\n{}", not_held.join("\n"));
}

const NOTHING: Start = Start {
    levels: 2,
    filled: false,
    wide: false,
};
const FILLED: Start = Start {
    levels: 2,
    filled: true,
    wide: false,
};
/// A store whose nodes host up to three Merks, with nothing in it.
const WIDE_NOTHING: Start = Start {
    levels: 2,
    filled: false,
    wide: true,
};
/// The wide store of the model ([`super::wide`]): a node that hosts
/// three Merks, and a tree that keeps flat records.
const WIDE: Start = Start {
    levels: 2,
    filled: true,
    wide: true,
};

/// The short histories of the model, each made through the writer in
/// four ways of writing its hosts.
#[test]
fn the_writer_holds_every_short_history_of_the_model() {
    holds(
        &[("nothing", NOTHING, 3), ("something", FILLED, 2)],
        &four_ways,
    );
}

/// What a commit states of a node that it does not write, taken out
/// one at a time: a history of the model shows each.
#[test]
fn each_statement_of_a_node_that_a_batch_does_not_write_is_found_through_the_writer() {
    found(Fault::OldHostUnstated, FILLED, 2);
    found(Fault::EnteredMerkUnstated, NOTHING, 3);
    found(Fault::RootOfTheCellStated, FILLED, 3);
}

/// The histories that the long search and the drawn histories showed
/// a rule missing by, each from the store it was found from: each is
/// held, and with its rule out it is not. Two of the rules are shown
/// out by the maker, which refuses the group that the hand-over gives
/// it then: two records name one node.
#[test]
fn the_histories_that_showed_a_rule_missing_are_held() {
    let deep = Start {
        levels: 3,
        filled: true,
        wide: false,
    };
    let found: Vec<(Fault, Start, History, u64)> = vec![
        // A Merk is dropped, and a later commit puts the node that
        // hosted it as one that keeps what it hosts.
        (
            Fault::DroppedMerkNamedStill,
            FILLED,
            vec![
                (Op::Remove(vec![0], 1, true), false),
                (Op::ItemOver(vec![], 0), false),
                (Op::Write(vec![], 0, false), true),
            ],
            0,
        ),
        // A Merk that a clear left gets a node, under a host that no
        // batch writes, and the Merk above its host is dropped.
        (
            Fault::BelowADropByTheGroupAlone,
            FILLED,
            vec![
                (Op::Clear(vec![0, 0]), false),
                (Op::Write(vec![0, 0], 0, false), false),
                (Op::ItemOver(vec![], 0), true),
            ],
            0,
        ),
        // A Merk is dropped with a new root, under a node that a
        // commit puts as one that hosts nothing, and a Merk above is
        // cleared: the drop of that one takes the node as its page
        // has it.
        (
            Fault::DropBesideTheRecordThatNamesIt,
            deep,
            vec![
                (Op::Write(vec![0, 0, 1], 1, false), false),
                (Op::ItemOver(vec![0, 0], 1), false),
                (Op::Clear(vec![0]), false),
                (Op::Write(vec![0], 0, false), true),
            ],
            0b1111,
        ),
        // What the commits state of a Merk whose drop is withheld so
        // leaves the group with the drop.
        (
            Fault::UnderNothingStays,
            deep,
            vec![
                (Op::Write(vec![0, 0, 1], 1, false), false),
                (Op::ItemOver(vec![0, 0], 1), false),
                (Op::Clear(vec![0]), false),
                (Op::Write(vec![0], 0, false), true),
            ],
            0b1111,
        ),
        // A Merk is moved with the tree above it, and that tree with
        // the one above: the record of its host names it by the prefix
        // of before the second move. A batch then writes below it and
        // nothing above, and the commit states that record as it is
        // committed, with the root of the Merk.
        (
            Fault::RootByThePrefixOfTheRecord,
            deep,
            vec![
                (Op::Remove(vec![0], 1, true), false),
                (Op::Move(vec![0], 0, false), false),
                (Op::Move(vec![], 0, false), false),
                (Op::Write(vec![1, 1, 1], 0, false), false),
            ],
            0b0111,
        ),
        // The root of a Merk is removed with what it hosted, and a
        // Merk above is dropped.
        (
            Fault::RemovedBelowADropLeaves,
            deep,
            vec![
                (Op::Remove(vec![0, 0], 1, true), false),
                (Op::ItemOver(vec![], 0), true),
            ],
            0b01,
        ),
        // A Merk is moved away with the Merk above it, gets a flat
        // record there, and is moved back.
        (
            Fault::RowsOfAMoveBackLeft,
            FILLED,
            vec![
                (Op::Move(vec![], 0, false), false),
                (Op::RecordOver(vec![1, 0], 0), false),
                (Op::Move(vec![], 1, false), true),
            ],
            0b010,
        ),
        // A node is written into a Merk under a host that its batch
        // does not write, and the Merk above is cleared: nothing of
        // the group leads to the entries of the Merk below.
        (
            Fault::UnreachedBelowADropStays,
            FILLED,
            vec![
                (Op::Write(vec![0, 0], 1, false), false),
                (Op::Clear(vec![0]), true),
            ],
            0b10,
        ),
        // The one node of a Merk is put as it was and is its root no
        // more, and the node that hosts the Merk is removed with no
        // drop: the Merk holds a record, and stands by its entry. No
        // commit notes a node that is put as it was, and the commit
        // that lets the Merk go asks the pages.
        (
            Fault::NodeOfThePagesUnasked,
            FILLED,
            vec![
                (Op::Unlink(vec![0, 0], 0, true), false),
                (Op::Remove(vec![0], 0, false), false),
            ],
            0b11,
        ),
        // A node of the pages is left with nothing over it by a change
        // set that does not name it, the node over it is removed, and
        // the node that hosts the Merk is removed with no drop: the
        // Merk has no root and holds a record, and stands by its
        // entry.
        (
            Fault::NodeOfThePagesUnasked,
            FILLED,
            vec![
                (Op::Write(vec![0, 0], 1, false), true),
                (Op::Unlink(vec![0, 0], 0, false), false),
                (Op::Remove(vec![0, 0], 1, true), false),
                (Op::Remove(vec![0], 0, false), false),
            ],
            0b1111,
        ),
        // The same node, and a tree above its Merk is dropped by a
        // later commit of the group: the record of its host is given
        // with no root of the Merk, and the record of the node in the
        // pages is stated removed.
        (
            Fault::UnreachedOfAHostedMerkLeft,
            FILLED,
            vec![
                (Op::Unlink(vec![0, 0], 0, true), false),
                (Op::ItemOver(vec![], 0), true),
            ],
            0b11,
        ),
        // The same history by the other rule that it needs: the
        // statement of the node is taken back where its Merk stands
        // no more, the record of its host is given with no root of
        // the Merk, and the node is a record of the pages that no
        // root reaches, whatever the layer holds of it.
        (
            Fault::UnlinkedAsItWasLeft,
            FILLED,
            vec![
                (Op::Unlink(vec![0, 0], 0, true), false),
                (Op::ItemOver(vec![], 0), true),
            ],
            0b11,
        ),
        // The root of a Merk is put as it was and left with nothing
        // over it, where the node that hosts the Merk is not written,
        // and a tree above is dropped by a later commit of the group:
        // nothing of the group leads to the Merk, its entries leave,
        // and the record of its host in the pages names the root that
        // the pages have.
        (
            Fault::LeftMerkLookedThroughAsThePagesTakeIt,
            deep,
            vec![
                (Op::ItemOver(vec![0, 0], 1), false),
                (Op::Unlink(vec![0, 0], 1, true), false),
                (Op::ItemOver(vec![], 0), true),
            ],
            0b101,
        ),
        // A tree that keeps flat records is moved, gets a flat record
        // where it lies then, and is moved back; the node it was moved
        // from stays and a Merk is entered under it.
        (
            Fault::RowsLeftWhereAnotherMerkStands,
            NOTHING,
            vec![
                (Op::Make(vec![], 1, Sort::Records), false),
                (Op::Enter(vec![1]), false),
                (Op::Write(vec![], 0, false), false),
                (Op::Write(vec![1], 0, false), false),
                (Op::Remove(vec![], 0, true), true),
                (Op::Move(vec![], 1, false), false),
                (Op::RecordOver(vec![0], 0), false),
                (Op::Move(vec![], 0, true), false),
                (Op::Enter(vec![0]), false),
                (Op::Write(vec![0], 1, false), true),
            ],
            0b11_1111_1111,
        ),
    ];
    let by_the_maker = [
        Fault::DropBesideTheRecordThatNamesIt,
        Fault::RemovedBelowADropLeaves,
    ];
    for (fault, start, history, written) in found {
        assert!(taken(start, &history), "{fault:?}: the model takes it");
        assert_eq!(goes(start, &history, written), None, "{fault:?}");
        plant(Some(fault));
        let without = goes(start, &history, written);
        plant(None);
        let (_, why) = without.unwrap_or_else(|| panic!("{fault:?}: held without the rule"));
        if by_the_maker.contains(&fault) {
            // The words of the maker's refusal of a node: those of a
            // Merk that is named twice end alike.
            let words = "no group: node # is named twice";
            assert!(why.contains(words), "{fault:?}: {why}");
        }
    }
}

/// A Merk that no element hosts has its entry among the namespaces
/// under the prefix that the pages have it under. A move that would
/// carry such a Merk, and a record that takes the host of a Merk which
/// a move brought since the pages, are refused at the commit by name:
/// taken, no hand-over could state them. Behind a hand-over of the
/// move the record is taken.
#[test]
fn a_move_that_leaves_a_merk_with_no_host_under_another_prefix_is_refused_at_the_commit() {
    let deep = Start {
        levels: 3,
        filled: true,
        wide: false,
    };
    let named = "is hosted by no element, and a move brought it";
    let carried = [
        (Op::RecordOver(vec![0, 0], 1), true),
        (Op::Move(vec![], 0, false), false),
    ];
    let taken = [
        (Op::Move(vec![], 0, false), false),
        (Op::RecordOver(vec![1, 0], 1), false),
    ];
    for history in [&carried, &taken] {
        let refused = goes(deep, history, 0b11).map(|(refused, _)| refused);
        assert!(
            refused
                .as_deref()
                .is_some_and(|refused| refused.contains(named)),
            "{refused:?}"
        );
        plant(Some(Fault::MerkWithNoHostMoved));
        let without = goes(deep, history, 0b11).map(|(refused, _)| refused);
        plant(None);
        assert!(
            !without
                .as_deref()
                .is_some_and(|refused| refused.contains(named)),
            "{without:?}"
        );
    }
    let handed_over = [
        (Op::Move(vec![], 0, false), true),
        (Op::RecordOver(vec![1, 0], 1), true),
    ];
    assert_eq!(goes(deep, &handed_over, 0b11), None);
}

/// The pages name a Merk that no element hosts under the node that
/// hosted it, until a hand-over makes pages of the commit that let it
/// go. A commit before that which drops or clears a tree above the
/// Merk is refused at the commit by name: the drop of the tree would
/// take the Merk through that page. Behind the hand-over the drop is
/// taken.
#[test]
fn a_tree_above_a_merk_with_no_host_is_dropped_only_behind_the_hand_over_of_its_letting_go() {
    let deep = Start {
        levels: 3,
        filled: true,
        wide: false,
    };
    let named = "a tree above the Merk under";
    let let_go = (Op::RecordOver(vec![0, 0], 1), false);
    let above = [
        Op::ItemOver(vec![], 0),
        Op::Clear(vec![0]),
        Op::Remove(vec![], 0, true),
    ];
    for taken in above {
        let history = [let_go.clone(), (taken.clone(), true)];
        assert!(self::taken(deep, &history), "{taken:?}: the model takes it");
        let refused = goes(deep, &history, 0b11).map(|(refused, _)| refused);
        assert!(
            refused
                .as_deref()
                .is_some_and(|refused| refused.contains(named)),
            "{taken:?}: {refused:?}"
        );
        plant(Some(Fault::TreeAboveAMerkWithNoHostTaken));
        let without = goes(deep, &history, 0b11).map(|(refused, _)| refused);
        plant(None);
        assert!(
            !without
                .as_deref()
                .is_some_and(|refused| refused.contains(named)),
            "{taken:?}: {without:?}"
        );
        let behind = [(let_go.0.clone(), true), (taken.clone(), true)];
        assert_eq!(goes(deep, &behind, 0b11), None, "{taken:?}");
    }
}

/// Longer histories than the search reaches, drawn by a seed: a few
/// here, many in the test that is run by name.
#[test]
fn the_writer_holds_some_drawn_histories_of_the_model() {
    holds_drawn(&[("nothing", NOTHING), ("something", FILLED)], 0..150, 8);
}

/// A number that the environment gives a long test, or `or`.
fn asked(named: &str, or: u64) -> u64 {
    let asked = std::env::var(named).ok();
    asked.and_then(|asked| asked.parse().ok()).unwrap_or(or)
}

/// The stores of the long tests: all three, or the one that
/// `FOLD_DRIVEN_STORE` names by its number, from 0.
fn stores() -> Vec<(&'static str, Start)> {
    let deep = Start {
        levels: 3,
        filled: true,
        wide: false,
    };
    let all = [
        ("nothing", NOTHING),
        ("something", FILLED),
        ("something, three levels", deep),
        ("nothing, wide", WIDE_NOTHING),
        ("a node of three Merks", WIDE),
    ];
    match std::env::var("FOLD_DRIVEN_STORE")
        .ok()
        .and_then(|store| store.parse::<usize>().ok())
    {
        Some(one) => all[one..=one].to_vec(),
        None => all.to_vec(),
    }
}

/// Many drawn histories from each store ([`stores`]): `FOLD_DRIVEN_SEEDS`
/// of them, or twenty thousand, from the seed `FOLD_DRIVEN_FIRST` on,
/// each of `FOLD_DRIVEN_LEN` operations, or twelve.
#[test]
#[ignore = "minutes: drawn histories of the model through the writer"]
fn the_writer_holds_many_drawn_histories_of_the_model() {
    let first = asked("FOLD_DRIVEN_FIRST", 0);
    let seeds = first..first + asked("FOLD_DRIVEN_SEEDS", 20_000);
    holds_drawn(&stores(), seeds, asked("FOLD_DRIVEN_LEN", 12) as usize);
}

/// Every history of up to four operations from nothing and three from
/// the filled stores ([`stores`]), each in every way of writing its
/// hosts. With `FOLD_DRIVEN_FURTHER` they are of one operation more,
/// and with `FOLD_DRIVEN_WAYS` each is made in four ways.
#[test]
#[ignore = "minutes: every history of the model through the writer"]
fn the_writer_holds_every_history_of_the_model_of_up_to_four() {
    let further = usize::from(std::env::var_os("FOLD_DRIVEN_FURTHER").is_some());
    let starts: Vec<(&str, Start, usize)> = (stores().into_iter())
        .map(|(named, start)| (named, start, 3 + usize::from(!start.filled) + further))
        .collect();
    match std::env::var_os("FOLD_DRIVEN_WAYS") {
        Some(_) => holds(&starts, &four_ways),
        None => holds(&starts, &every_way),
    }
}
