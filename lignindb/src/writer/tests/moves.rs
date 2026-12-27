//! The writer held to a map by prefix and key, under moves of subtrees.
//!
//! The Merk under `X` holds the elements of trees, each under one of a
//! few keys, and a tree can hold another under its node `s`. The prefix
//! of a tree follows from the keys above it, as GroveDB's follows from
//! the path, so a tree that is moved to another key goes to another
//! prefix, and the tree under it with it. A map says which nodes and
//! which flat records of the auxiliary column each tree holds; the root
//! of a tree is its least key. Transactions of one session make trees,
//! put and remove nodes, write a node again with its value kept, put
//! and remove flat records, write the element of a tree again and
//! leave the Merks it hosts as they are, move a tree to a key that
//! holds none, let two trees change places, move a tree onto a key
//! that holds one, which is dropped, drop a tree, write a node by a
//! batch that is not tight and puts no element above, and commit. A
//! write of a tree states its root and puts the elements above it,
//! each naming the Merk it hosts, as a write of GroveDB does.
//!
//! Three kinds of mark take writes back: a savepoint, an undo scope,
//! and a write scope, through which every call is made while it is
//! open. Each is set, and rolled back or left, at any step, so a
//! rollback takes back the writes under a prefix that a move brought a
//! tree to, or the move itself, and the history goes on writing.
//!
//! After every step, a rollback as a write, each prefix is held to the
//! map: the nodes by the cursor and by a read of each key, the flat
//! records by a read of each key, the entry of the subtree with its
//! host and its root, and the root that the record of its host states.
//! A commit is taken where the record of every host says the mark of
//! its Merk, and waits where one does not.
//!
//! What a history reaches is left to its seed. The test counts, over
//! all its histories, what a tree met while it stood where a move of
//! each kind had brought it, and how often a rollback took a move of
//! each kind back and a write followed, and fails where a count is
//! under a floor.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    panic::{catch_unwind, AssertUnwindSafe},
};

use lignin_tree::{
    layer::{cell_of, HostedRoot},
    node::NodeHandle,
};

use super::{cursors::Shown, looks::pages, put, Pages, X};
use crate::{
    txn::{
        Batch, Column, HostPut, Hosted, MerkWrite, NodePut, RecordWrite, RootPut, Subtree,
        SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Entered, Flat, Read, Scope, Session, Staged, Txn, WriterError,
    },
};

/// The keys of `X` that a tree can hang under.
const HOSTS: [&[u8]; 3] = [b"ka", b"kb", b"kc"];
/// The key of the node of a tree that hosts the tree under it.
const INNER: &[u8] = b"s";
/// The keys of the other nodes of a tree.
const NODES: [&[u8]; 3] = [b"n0", b"n1", b"n2"];
/// The keys of the flat records of a tree, in its auxiliary column.
const AUX: [&[u8]; 2] = [b"a0", b"a1"];

/// The kinds of a move, each a bit: of a tree that the transaction
/// wrote into before, of one that it had not written, of a tree with a
/// tree under it, of two trees that change places, and onto a key that
/// held a tree.
const OWN: u8 = 1;
const COMMITTED: u8 = 2;
const WITH_UNDER: u8 = 4;
const SWAP: u8 = 8;
const ONTO: u8 = 16;
const KINDS: [(u8, &str); 5] = [
    (OWN, "a tree that the transaction wrote"),
    (COMMITTED, "a tree that it had not written"),
    (WITH_UNDER, "a tree with a tree under it"),
    (SWAP, "two trees that change places"),
    (ONTO, "onto a key that held a tree"),
];

/// What is counted of a move. The first six are what a tree meets
/// while it stands where the move brought it: a tree that is dropped,
/// or moved again, is counted for what it met until then. The last
/// four are of the move itself, whatever became of its tree.
#[derive(Debug, Clone, Copy)]
enum After {
    /// The transaction of the move writes under the prefix of the
    /// tree, or of the tree under it.
    Write,
    /// That transaction commits.
    Commit,
    /// The transaction after that commit writes under the prefix.
    WriteAfterTheCommit,
    /// The transaction of the move rolls back to a savepoint that it
    /// set while the tree stood there.
    Savepoint,
    /// It rolls back an undo scope that it opened while the tree stood
    /// there.
    UndoScope,
    /// It rolls back a write scope that it opened while the tree stood
    /// there.
    WriteScope,
    /// A rollback to a savepoint that was set before the move takes
    /// the move back.
    BackBySavepoint,
    /// The same by the rollback of an undo scope.
    BackByUndoScope,
    /// The same by the rollback of a write scope.
    BackByWriteScope,
    /// The first write of a node after a rollback took the move back.
    WriteAfterBack,
}

/// Everything that is counted of a move, in the order of the counts.
const AFTER: [After; 10] = [
    After::Write,
    After::Commit,
    After::WriteAfterTheCommit,
    After::Savepoint,
    After::UndoScope,
    After::WriteScope,
    After::BackBySavepoint,
    After::BackByUndoScope,
    After::BackByWriteScope,
    After::WriteAfterBack,
];

/// The counts, by the kind of the move and then by what is counted.
type Reached = [[u32; AFTER.len()]; KINDS.len()];

/// Counts `after` for a move of the kinds `kinds`.
fn reach(reached: &mut Reached, kinds: u8, after: After) {
    for (kind, (bit, _)) in KINDS.iter().enumerate() {
        if kinds & bit != 0 {
            reached[kind][after as usize] += 1;
        }
    }
}

/// The prefix of the tree under the host key of index `host`.
fn outer(host: usize) -> Subtree {
    Subtree::new([20 + host as u8; 32])
}

/// The prefix of the tree under the node `s` of that tree.
fn inner(host: usize) -> Subtree {
    Subtree::new([40 + host as u8; 32])
}

/// The prefixes of the trees, each as the list of the Merks that its
/// element hosts.
struct Names {
    outers: [[Subtree; 1]; HOSTS.len()],
    inners: [[Subtree; 1]; HOSTS.len()],
}

impl Names {
    fn new() -> Self {
        Self {
            outers: std::array::from_fn(|host| [outer(host)]),
            inners: std::array::from_fn(|host| [inner(host)]),
        }
    }
}

/// What a Merk holds: the keys of its nodes, and those of its flat
/// records. And whether a batch that was not tight was applied to it,
/// so that it may hold a record which its tree does not reach, and
/// whether no put of its host has said so since.
#[derive(Debug, Clone, Default)]
struct Held {
    nodes: BTreeSet<Vec<u8>>,
    aux: BTreeSet<Vec<u8>>,
    marked: bool,
    unsaid: bool,
}

impl Held {
    /// The key of the root: the least.
    fn root(&self) -> Option<&[u8]> {
        self.nodes.first().map(Vec::as_slice)
    }
}

/// A tree: its Merk, and that of the tree under its node `s`, where it
/// has one.
#[derive(Debug, Clone, Default)]
struct Tree {
    own: Held,
    under: Option<Held>,
    /// Whether the node that hosts it was written by the transaction
    /// that is open.
    host_is_own: bool,
    /// Whether that transaction wrote into it, or into the tree under
    /// it.
    written: bool,
    /// The kinds of the move by which that transaction brought it
    /// where it is, and of one that a commit took.
    moved: u8,
    moved_before: u8,
}

impl Tree {
    /// The transaction puts the element of the tree, and with `inner`
    /// the node `s` that hosts the tree under it: the record of each
    /// says the mark of the Merk it hosts.
    fn put_above(&mut self, inner: bool) {
        self.host_is_own = true;
        self.own.unsaid = false;
        if let Some(under) = self.under.as_mut().filter(|_| inner) {
            under.unsaid = false;
        }
    }

    /// Whether the mark of one of its Merks waits for a put of the
    /// host.
    fn waits(&self) -> bool {
        self.own.unsaid || self.under.as_ref().is_some_and(|under| under.unsaid)
    }

    /// The transaction writes under the prefix of the tree, or of the
    /// tree under it: counted for the move that brought it there.
    fn written_under(&mut self, reached: &mut Reached) {
        reach(reached, self.moved, After::Write);
        reach(reached, self.moved_before, After::WriteAfterTheCommit);
        self.written = true;
    }

    /// The kinds of a move of the tree as it is, beside `kinds`.
    fn moving(&mut self, kinds: u8) -> u8 {
        let wrote = match self.written {
            true => OWN,
            false => COMMITTED,
        };
        let under = match self.under {
            Some(_) => WITH_UNDER,
            None => 0,
        };
        self.moved = kinds | wrote | under;
        self.moved_before = 0;
        self.moved
    }
}

/// The trees by the index of their host key.
type Map = BTreeMap<usize, Tree>;

/// A mark: the map as it was, and how many moves the transaction had
/// made.
type Mark = (Map, usize);

/// The change set of one Merk.
struct Change<'a> {
    subtree: Subtree,
    nodes: Vec<NodePut<'a>>,
    removed: Vec<&'a [u8]>,
    root: RootPut<'a>,
}

fn host_put<'a>(key: &'a [u8], hosted: &'a [Subtree]) -> NodePut<'a> {
    NodePut {
        hosted: Hosted::Set(hosted),
        ..put(key, &[3; 32], ValuePut::Value(b"tree"), None)
    }
}

fn at_host(host: usize) -> HostPut<'static> {
    HostPut {
        subtree: X,
        key: HOSTS[host],
        position: 0,
    }
}

/// The change set of `X` that puts the elements of the trees under
/// the host keys `put`, each naming its Merk, and removes those under
/// the host keys `gone`.
fn elements<'a>(names: &'a Names, put: &[usize], gone: &[usize]) -> Change<'a> {
    Change {
        subtree: X,
        nodes: (put.iter())
            .map(|host| host_put(HOSTS[*host], &names.outers[*host]))
            .collect(),
        removed: gone.iter().map(|host| HOSTS[*host]).collect(),
        root: RootPut::Keep,
    }
}

/// The change sets of a write of the tree under the host key `host`,
/// which is `tree` once the write is made: `nodes` and `removed` in
/// its Merk, or with `into_inner` in that of the tree under it, each
/// Merk with the root it has then, and the elements above put again.
fn chain<'a>(
    names: &'a Names,
    tree: &'a Tree,
    host: usize,
    into_inner: bool,
    nodes: Vec<NodePut<'a>>,
    removed: Vec<&'a [u8]>,
) -> Vec<Change<'a>> {
    let element = elements(names, &[host], &[]);
    let root = RootPut::Set(tree.own.root());
    match (into_inner, &tree.under) {
        (true, Some(under)) => vec![
            element,
            Change {
                subtree: outer(host),
                nodes: vec![host_put(INNER, &names.inners[host])],
                removed: Vec::new(),
                root,
            },
            Change {
                subtree: inner(host),
                nodes,
                removed,
                root: RootPut::Set(under.root()),
            },
        ],
        _ => vec![
            element,
            Change {
                subtree: outer(host),
                nodes,
                removed,
                root,
            },
        ],
    }
}

/// Applies the subtree writes, the change sets and the records as one
/// batch whose handles saw the transaction as it is, each of its Merks
/// one change set of one handle.
fn apply(
    txn: &Txn<'_>,
    pages: &Pages,
    subtrees: &[SubtreeWrite<'_>],
    changes: &[Change<'_>],
    records: &[RecordWrite<'_>],
) -> Result<(), WriterError> {
    apply_as(txn, pages, subtrees, changes, records, true)
}

/// Applies the subtree writes, the change sets and the records as one
/// batch whose handles saw the transaction as it is: with `tight`,
/// each of its Merks is one change set of one handle.
fn apply_as(
    txn: &Txn<'_>,
    pages: &Pages,
    subtrees: &[SubtreeWrite<'_>],
    changes: &[Change<'_>],
    records: &[RecordWrite<'_>],
    tight: bool,
) -> Result<(), WriterError> {
    let merks: Vec<MerkWrite<'_>> = (changes.iter())
        .map(|change| MerkWrite {
            subtree: change.subtree,
            nodes: &change.nodes,
            removed: &change.removed,
            root: change.root,
            anchored: false,
            whole: false,
        })
        .collect();
    let batch = Batch {
        records,
        merks: &merks,
        subtrees,
    };
    let staged = Staged {
        tight,
        ..Staged::at(txn.stamp())
    };
    txn.apply(&batch, &staged, pages).map(drop)
}

/// The handle of the node under `key` of `subtree`, as a read of the
/// transaction gives it: what a write that keeps the node's value, and a
/// move of the tree it hosts, name the read by.
fn handle(txn: &Txn<'_>, pages: &Pages, subtree: Subtree, key: &[u8]) -> Option<NodeHandle> {
    match txn.read(&Shown(pages), subtree, None, key, None, false) {
        Ok((_, Read::Entry(identity, record))) => record
            .cell
            .or_else(|| cell_of(identity).map(NodeHandle::of_no_cell)),
        Ok((_, Read::Page(record))) => record.cell,
        Ok((_, Read::None)) | Err(_) => None,
    }
}

/// The handle that a move of the tree under the host key of index
/// `host` names: of the read of the node that hosts it, or none where
/// the transaction wrote that node itself.
fn read_of_host(txn: &Txn<'_>, pages: &Pages, host: usize, tree: &Tree) -> Option<NodeHandle> {
    match tree.host_is_own {
        true => None,
        false => handle(txn, pages, X, HOSTS[host]),
    }
}

/// The keys that the cursor of the nodes of `subtree` comes to.
fn keys(txn: &Txn<'_>, pages: &Pages, subtree: Subtree) -> Result<Vec<Vec<u8>>, String> {
    let at = txn.pin();
    let mut keys = Vec::new();
    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
    loop {
        let bound = match &from {
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            _ => Bound::Unbounded,
        };
        let came = txn.step(&Shown(pages), &at, subtree, bound, false);
        let came = came.map_err(|error| format!("a step under {subtree}: {error}"))?;
        let Some(next) = came else {
            return Ok(keys);
        };
        keys.push(next.clone());
        from = Bound::Excluded(next);
    }
}

/// Holds what is under `subtree` to `wanted`: the Merk that the map
/// has there, hosted by the node `host_key` of `host`, or none.
fn held_under(
    txn: &Txn<'_>,
    pages: &Pages,
    subtree: Subtree,
    (host, host_key): (Subtree, &[u8]),
    wanted: Option<&Held>,
) -> Result<(), String> {
    let none = Held::default();
    let has = wanted.unwrap_or(&none);
    let shown = keys(txn, pages, subtree)?;
    let wanted_keys: Vec<Vec<u8>> = has.nodes.iter().cloned().collect();
    if shown != wanted_keys {
        return Err(format!(
            "the cursor shows {shown:?}, the map has {wanted_keys:?}"
        ));
    }
    for key in NODES.into_iter().chain([INNER]) {
        let read = txn.read(&Shown(pages), subtree, None, key, None, false);
        let found = match read {
            Ok((_, Read::None)) => false,
            Ok((_, Read::Entry(..) | Read::Page(_))) => true,
            Err(error) => return Err(format!("a read of {key:?}: {error}")),
        };
        if found != has.nodes.contains(key) {
            return Err(format!(
                "the read of {key:?} finds a node: {found}, the map: {}",
                has.nodes.contains(key)
            ));
        }
    }
    for key in AUX {
        let read = txn.flat(&Shown(pages), Unit::new(Column::Aux, subtree), key);
        let found = match read {
            Ok(Flat::Held(held)) => held.is_some(),
            Ok(Flat::Pages(_)) => false,
            Err(error) => return Err(format!("a read of the flat record {key:?}: {error}")),
        };
        if found != has.aux.contains(key) {
            return Err(format!(
                "the read of the flat record {key:?} finds one: {found}, the map: {}",
                has.aux.contains(key)
            ));
        }
    }
    let entered = txn.entry(&Shown(pages), subtree);
    let entered = entered.map_err(|error| format!("the entry: {error}"))?;
    match (&entered, wanted) {
        (Entered::Nothing | Entered::Pages, None) => {}
        (
            Entered::This {
                host: Some(named),
                root_key,
                ..
            },
            Some(wanted),
        ) => {
            let hangs = named.subtree == host && *named.key == *host_key && named.position == 0;
            if !hangs {
                return Err(format!("the entry names the host {named}"));
            }
            if root_key.as_deref() != wanted.root() {
                return Err(format!(
                    "the entry has the root {root_key:?}, the map {:?}",
                    wanted.root()
                ));
            }
        }
        (entered, wanted) => {
            return Err(format!(
                "the entry is {entered:?}, the map has a Merk there: {}",
                wanted.is_some()
            ))
        }
    }
    let Some(wanted) = wanted else {
        return Ok(());
    };
    let stated = txn.hosted_root(host, host_key, subtree);
    let stated = stated.map_err(|error| format!("the record of the host: {error}"))?;
    let names = match (&stated, wanted.root()) {
        (Some(HostedRoot::Node(root)), Some(wanted)) => *root.key == *wanted,
        (Some(HostedRoot::Empty), None) => true,
        _ => false,
    };
    if !names {
        return Err(format!(
            "the record of the host states the root {stated:?}, the map has {:?}",
            wanted.root()
        ));
    }
    Ok(())
}

/// Holds what is under every prefix to the map.
fn held(txn: &Txn<'_>, pages: &Pages, map: &Map) -> Result<(), String> {
    for (host, host_key) in HOSTS.into_iter().enumerate() {
        let tree = map.get(&host);
        let of_outer = tree.map(|tree| &tree.own);
        held_under(txn, pages, outer(host), (X, host_key), of_outer)
            .map_err(|differs| format!("the tree at the host {host}: {differs}"))?;
        let of_inner = tree.and_then(|tree| tree.under.as_ref());
        held_under(txn, pages, inner(host), (outer(host), INNER), of_inner)
            .map_err(|differs| format!("the tree under the tree at the host {host}: {differs}"))?;
    }
    Ok(())
}

/// What a call that was refused says, in the case `seed` at `step`.
fn refused<E: std::fmt::Debug>(seed: u64, step: usize) -> impl Fn(E) -> String {
    move |error| format!("case {seed}, step {step}: {error:?}")
}

/// A rollback to `mark`, which `kept` and `back` name the kind of:
/// the moves that were made before the mark stand, and those that were
/// made since are taken back. Gives the map as it was at the mark, and
/// the kinds of the moves that were taken back.
fn rolled_back(
    reached: &mut Reached,
    moves: &mut Vec<u8>,
    (map, made): Mark,
    (kept, back): (After, After),
) -> (Map, u8) {
    for tree in map.values() {
        reach(reached, tree.moved, kept);
    }
    let mut taken = 0;
    for kinds in moves.drain(made.min(moves.len())..) {
        reach(reached, kinds, back);
        taken |= kinds;
    }
    (map, taken)
}

/// One history of the case `seed`, held to the map after every step.
/// Gives the number of steps it made, and counts in `reached` what
/// followed its moves.
fn a_history_of_moves(seed: u64, reached: &mut Reached) -> Result<usize, String> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = |count: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % count as u64) as usize
    };
    let names = Names::new();
    let session = Session::over(3).unwrap();
    let pages = pages();
    let mut map = Map::new();
    // The open marks: the savepoints, the undo scopes, which are newer
    // than every savepoint, and one write scope.
    let mut saved: Vec<Mark> = Vec::new();
    let mut undone: Vec<Mark> = Vec::new();
    let mut scope: Option<(Scope<'_>, Mark)> = None;
    // The kinds of the moves that the open transaction made, and of
    // those that a rollback took back since its last write of a node.
    let mut moves: Vec<u8> = Vec::new();
    let mut back = 0;
    let mut txn = session.begin();
    // Every call is made through the write scope while one is open.
    macro_rules! via {
        () => {
            match &scope {
                Some((scope, _)) => scope.txn(),
                None => &txn,
            }
        };
    }
    let mut made = 0;
    let mut history: Vec<String> = Vec::new();
    for step in 0..40_usize {
        let (host, other) = (below(HOSTS.len()), below(HOSTS.len()));
        let node = NODES[below(NODES.len())];
        let aux = AUX[below(AUX.len())];
        let into_inner = below(2) == 0;
        let (has, other_has) = (map.contains_key(&host), map.contains_key(&other));
        let has_inner = map.get(&host).is_some_and(|tree| tree.under.is_some());
        let unmarked = scope.is_none() && undone.is_empty();
        let did = match below(22) {
            // A tree is made, with a node in it.
            0 | 1 if !has => {
                let mut tree = Tree {
                    host_is_own: true,
                    written: true,
                    ..Tree::default()
                };
                tree.own.nodes.insert(node.to_vec());
                let tree = map.entry(host).or_insert(tree);
                let enter = [SubtreeWrite::Enter {
                    subtree: outer(host),
                    tree_type: &[0],
                    host: Some(at_host(host)),
                }];
                let nodes = vec![put(node, &[4; 32], ValuePut::Value(b"v"), None)];
                let changes = chain(&names, tree, host, false, nodes, Vec::new());
                apply(via!(), &pages, &enter, &changes, &[]).map(|()| "a tree made")
            }
            // A tree is made under its node `s`.
            2 if has && !has_inner => {
                let tree = map.get_mut(&host).expect("the tree");
                tree.own.nodes.insert(INNER.to_vec());
                let mut under = Held::default();
                under.nodes.insert(node.to_vec());
                tree.under = Some(under);
                tree.put_above(true);
                tree.written_under(reached);
                let enter = [SubtreeWrite::Enter {
                    subtree: inner(host),
                    tree_type: &[0],
                    host: Some(HostPut {
                        subtree: outer(host),
                        key: INNER,
                        position: 0,
                    }),
                }];
                let nodes = vec![put(node, &[4; 32], ValuePut::Value(b"v"), None)];
                let changes = chain(&names, tree, host, true, nodes, Vec::new());
                apply(via!(), &pages, &enter, &changes, &[]).map(|()| "a tree made under a tree")
            }
            // A node is put, removed, or written again with its value
            // kept.
            3..=6 if has => {
                let tree = map.get_mut(&host).expect("the tree");
                let into_inner = into_inner && tree.under.is_some();
                tree.put_above(into_inner);
                tree.written_under(reached);
                reach(reached, std::mem::take(&mut back), After::WriteAfterBack);
                let (subtree, merk) = match (into_inner, tree.under.as_mut()) {
                    (true, Some(under)) => (inner(host), under),
                    _ => (outer(host), &mut tree.own),
                };
                match (merk.nodes.contains(node), below(3)) {
                    (false, _) => {
                        merk.nodes.insert(node.to_vec());
                        let nodes = vec![put(node, &[5; 32], ValuePut::Value(b"v"), None)];
                        let changes = chain(&names, tree, host, into_inner, nodes, Vec::new());
                        apply(via!(), &pages, &[], &changes, &[]).map(|()| "a node put")
                    }
                    (true, 0) => {
                        merk.nodes.remove(node);
                        let changes = chain(&names, tree, host, into_inner, Vec::new(), vec![node]);
                        apply(via!(), &pages, &[], &changes, &[]).map(|()| "a node removed")
                    }
                    (true, _) => {
                        let read = handle(via!(), &pages, subtree, node);
                        let nodes = vec![put(node, &[6; 32], ValuePut::Keep, read)];
                        let changes = chain(&names, tree, host, into_inner, nodes, Vec::new());
                        apply(via!(), &pages, &[], &changes, &[])
                            .map(|()| "a node written again with its value kept")
                    }
                }
            }
            // A flat record is put or removed.
            7 if has => {
                let tree = map.get_mut(&host).expect("the tree");
                tree.written_under(reached);
                let (subtree, merk) = match (into_inner, tree.under.as_mut()) {
                    (true, Some(under)) => (inner(host), under),
                    _ => (outer(host), &mut tree.own),
                };
                match merk.aux.remove(aux) {
                    true => {
                        let record = [RecordWrite::delete(Column::Aux, subtree, aux)];
                        apply(via!(), &pages, &[], &[], &record).map(|()| "a flat record removed")
                    }
                    false => {
                        merk.aux.insert(aux.to_vec());
                        let record = [RecordWrite::put(Column::Aux, subtree, aux, b"x")];
                        apply(via!(), &pages, &[], &[], &record).map(|()| "a flat record put")
                    }
                }
            }
            // The element of a tree is written again, and the Merks it
            // hosts are left as they are: that of the tree, or that of
            // the tree under it.
            8 if has => {
                let tree = map.get_mut(&host).expect("the tree");
                tree.put_above(into_inner && tree.under.is_some());
                let again = |key| put(key, &[7; 32], ValuePut::Value(b"tree"), None);
                match (into_inner, &tree.under) {
                    (true, Some(_)) => {
                        let changes = [
                            elements(&names, &[host], &[]),
                            Change {
                                subtree: outer(host),
                                nodes: vec![again(INNER)],
                                removed: Vec::new(),
                                root: RootPut::Keep,
                            },
                        ];
                        apply(via!(), &pages, &[], &changes, &[])
                            .map(|()| "the element of the tree under a tree written again")
                    }
                    _ => {
                        let changes = [Change {
                            subtree: X,
                            nodes: vec![again(HOSTS[host])],
                            removed: Vec::new(),
                            root: RootPut::Keep,
                        }];
                        apply(via!(), &pages, &[], &changes, &[])
                            .map(|()| "the element of a tree written again")
                    }
                }
            }
            // A tree is moved to a key that holds none.
            9 | 10 if has && !other_has => {
                let mut tree = map.remove(&host).expect("the tree");
                let pairs = [(inner(host), inner(other))];
                let moved = [SubtreeWrite::Move {
                    from: outer(host),
                    to: outer(other),
                    host: at_host(other),
                    read: read_of_host(via!(), &pages, host, &tree),
                    below: match tree.under {
                        Some(_) => &pairs,
                        None => &[],
                    },
                }];
                moves.push(tree.moving(0));
                tree.put_above(false);
                map.insert(other, tree);
                let changes = [elements(&names, &[other], &[host])];
                apply(via!(), &pages, &moved, &changes, &[]).map(|()| "a tree moved")
            }
            // Two trees change places.
            11 if has && other_has && host != other => {
                let (mut one, mut two) = (map.remove(&host).unwrap(), map.remove(&other).unwrap());
                let reads = (
                    read_of_host(via!(), &pages, host, &one),
                    read_of_host(via!(), &pages, other, &two),
                );
                let (one_pairs, two_pairs) =
                    ([(inner(host), inner(other))], [(inner(other), inner(host))]);
                let moved = [
                    SubtreeWrite::Move {
                        from: outer(host),
                        to: outer(other),
                        host: at_host(other),
                        read: reads.0,
                        below: match one.under {
                            Some(_) => &one_pairs,
                            None => &[],
                        },
                    },
                    SubtreeWrite::Move {
                        from: outer(other),
                        to: outer(host),
                        host: at_host(host),
                        read: reads.1,
                        below: match two.under {
                            Some(_) => &two_pairs,
                            None => &[],
                        },
                    },
                ];
                moves.push(one.moving(SWAP));
                moves.push(two.moving(SWAP));
                one.put_above(false);
                two.put_above(false);
                map.insert(other, one);
                map.insert(host, two);
                let changes = [elements(&names, &[host, other], &[])];
                apply(via!(), &pages, &moved, &changes, &[]).map(|()| "two trees changed places")
            }
            // A tree is moved onto a key that holds a tree, which is
            // dropped with what is under it: the drop of a tree takes
            // the tree under it, and nothing stands below a dropped
            // prefix.
            12 if has && other_has && host != other => {
                let mut tree = map.remove(&host).expect("the tree");
                map.remove(&other).expect("the tree that goes");
                let read = read_of_host(via!(), &pages, host, &tree);
                let pairs = [(inner(host), inner(other))];
                let writes = [
                    SubtreeWrite::Drop {
                        subtree: outer(other),
                    },
                    SubtreeWrite::Move {
                        from: outer(host),
                        to: outer(other),
                        host: at_host(other),
                        read,
                        below: match tree.under {
                            Some(_) => &pairs,
                            None => &[],
                        },
                    },
                ];
                moves.push(tree.moving(ONTO));
                tree.put_above(false);
                map.insert(other, tree);
                let changes = [elements(&names, &[other], &[host])];
                apply(via!(), &pages, &writes, &changes, &[]).map(|()| "a tree moved onto a tree")
            }
            // A tree is dropped, with what is under it.
            13 if has && below(2) == 0 => {
                map.remove(&host).expect("the tree");
                let drops = [SubtreeWrite::Drop {
                    subtree: outer(host),
                }];
                let changes = [elements(&names, &[], &[host])];
                apply(via!(), &pages, &drops, &changes, &[]).map(|()| "a tree dropped")
            }
            // A commit, and the next transaction. Where the mark of a
            // Merk waits for a put of its host, the commit waits too,
            // and the transaction is as it was.
            14 if unmarked => {
                let waits = map.values().any(Tree::waits);
                match (txn.commit(), waits) {
                    (Err(WriterError::NotYet(_)), true) => Ok("a commit that waits"),
                    (Ok(_), false) => {
                        txn = session.begin();
                        saved.clear();
                        moves.clear();
                        back = 0;
                        for tree in map.values_mut() {
                            reach(reached, tree.moved, After::Commit);
                            tree.moved_before = std::mem::take(&mut tree.moved);
                            tree.host_is_own = false;
                            tree.written = false;
                        }
                        Ok("a commit")
                    }
                    (Ok(_), true) => {
                        return Err(format!(
                            "case {seed}, step {step}: a commit is taken while the mark of a \
                             Merk waits for a put of its host; after: {}",
                            history.join("; ")
                        ))
                    }
                    (Err(error), _) => Err(error),
                }
            }
            // A node is written again by a batch that is not tight and
            // puts no element above: its Merk may hold a record that
            // its tree does not reach from then on, and where no batch
            // had left it so before, the record of its host does not
            // say so until a write puts the host.
            16 if has => {
                let tree = map.get_mut(&host).expect("the tree");
                let (subtree, merk) = match (into_inner, tree.under.as_mut()) {
                    (true, Some(under)) => (inner(host), under),
                    _ => (outer(host), &mut tree.own),
                };
                if !merk.nodes.contains(node) {
                    continue;
                }
                merk.unsaid |= !merk.marked;
                merk.marked = true;
                tree.written = true;
                let changes = [Change {
                    subtree,
                    nodes: vec![put(node, &[8; 32], ValuePut::Value(b"w"), None)],
                    removed: Vec::new(),
                    root: RootPut::Keep,
                }];
                apply_as(via!(), &pages, &[], &changes, &[], false)
                    .map(|()| "a node written again by a batch that is not tight")
            }
            // A savepoint, or a rollback to the newest.
            15 | 19 if unmarked => match saved.pop() {
                Some(mark) => {
                    let kinds = (After::Savepoint, After::BackBySavepoint);
                    let (before, taken) = rolled_back(reached, &mut moves, mark, kinds);
                    (map, back) = (before, back | taken);
                    txn.rollback_to_savepoint().map_err(refused(seed, step))?;
                    Ok("a rollback to a savepoint")
                }
                None => {
                    saved.push((map.clone(), moves.len()));
                    txn.set_savepoint().map_err(refused(seed, step))?;
                    Ok("a savepoint")
                }
            },
            // An undo scope is opened, or the newest is rolled back or
            // finished.
            17 | 20 if scope.is_none() => match (undone.pop(), below(3)) {
                (None, _) => {
                    undone.push((map.clone(), moves.len()));
                    txn.begin_undo_scope().map_err(refused(seed, step))?;
                    Ok("an undo scope opened")
                }
                (Some(mark), 0) => {
                    undone.push(mark);
                    undone.push((map.clone(), moves.len()));
                    txn.begin_undo_scope().map_err(refused(seed, step))?;
                    Ok("an undo scope opened in an undo scope")
                }
                (Some(mark), 1) => {
                    let kinds = (After::UndoScope, After::BackByUndoScope);
                    let (before, taken) = rolled_back(reached, &mut moves, mark, kinds);
                    (map, back) = (before, back | taken);
                    txn.rollback_undo_scope().map_err(refused(seed, step))?;
                    Ok("an undo scope rolled back")
                }
                (Some(_), _) => {
                    txn.finish_undo_scope().map_err(refused(seed, step))?;
                    Ok("an undo scope finished")
                }
            },
            // A write scope is opened, or the open one is rolled back
            // or merged.
            18 | 21 => match (scope.take(), below(2)) {
                (None, _) => {
                    let opened = txn.scope().map_err(refused(seed, step))?;
                    scope = Some((opened, (map.clone(), moves.len())));
                    Ok("a write scope opened")
                }
                (Some((opened, mark)), 0) => {
                    let kinds = (After::WriteScope, After::BackByWriteScope);
                    let (before, taken) = rolled_back(reached, &mut moves, mark, kinds);
                    (map, back) = (before, back | taken);
                    opened.rollback();
                    Ok("a write scope rolled back")
                }
                (Some((opened, _)), _) => {
                    opened.merge();
                    Ok("a write scope merged")
                }
            },
            _ => continue,
        };
        let said = |history: &[String]| history.join("; ");
        let did = did.map_err(|error| {
            format!(
                "case {seed}, step {step}: refused at the hosts {host} and {other}, the node \
                 {node:?}: {error}; after: {}",
                said(&history)
            )
        })?;
        history.push(format!(
            "{did} ({host}, {other}, {}{})",
            String::from_utf8_lossy(node),
            match into_inner {
                true => ", under",
                false => "",
            }
        ));
        made += 1;
        held(via!(), &pages, &map).map_err(|differs| {
            format!(
                "case {seed}, step {step}: {differs}; after: {}",
                said(&history)
            )
        })?;
    }
    Ok(made)
}

/// The histories of the cases, each run to its first difference: how
/// many steps held, what each case that differs says, and how often
/// each kind of move was followed by each thing.
fn histories(cases: u64) -> (usize, Vec<String>, Reached) {
    let mut failed = Vec::new();
    let mut steps = 0;
    let mut reached = Reached::default();
    for seed in 0..cases {
        let ran = catch_unwind(AssertUnwindSafe(|| a_history_of_moves(seed, &mut reached)));
        match ran {
            Ok(Ok(made)) => steps += made,
            Ok(Err(differs)) => failed.push(differs),
            Err(_) => failed.push(format!("case {seed}, step 99: the writer panicked")),
        }
    }
    failed.sort_by_key(|differs| {
        let step = differs.split("step ").nth(1).unwrap_or("99");
        step.split([',', ':'])
            .next()
            .and_then(|step| step.parse::<u32>().ok())
    });
    (steps, failed, reached)
}

/// How many of the cases that differ do so in each way, with the first
/// of them: a way is what a case says between its step and its
/// history, with the digits left out.
fn kinds(failed: &[String]) -> BTreeMap<String, (usize, &str)> {
    let mut kinds: BTreeMap<String, (usize, &str)> = BTreeMap::new();
    for differs in failed {
        let said = differs.split("; after: ").next().unwrap_or(differs);
        let said = said.split_once(": ").map_or(said, |(_, said)| said);
        let kind: String = said.chars().filter(|c| !c.is_ascii_digit()).collect();
        kinds.entry(kind).or_insert((0, differs)).0 += 1;
    }
    kinds
}

/// Every Merk is as the map has it after every step, in histories that
/// move trees. No history differs. Over all of them, a tree that
/// stands where a move of each kind brought it (a move of a tree that
/// the transaction wrote, of one that it had not written, of a tree
/// with a tree under it, of two trees that change places, and onto a
/// key that held a tree) meets each of these at least `FLOOR` times: a
/// write under its prefix by the transaction of the move; the commit
/// of that transaction; a write under its prefix by the transaction
/// after; and a rollback to a savepoint, of an undo scope and of a
/// write scope that was set while it stood there. And a move of each
/// kind is taken back at least `FLOOR` times by each of those three
/// rollbacks, to a mark that was set before the move, and at least
/// `FLOOR` times a write of a node is the next after that. A tree that
/// is dropped or moved again is counted for what it met until then.
/// Every step, a rollback as a write, is followed by the reads that
/// hold each prefix to the map.
#[test]
fn every_merk_is_as_the_map_has_it_where_trees_are_moved() {
    const CASES: u64 = 4_000;
    const FLOOR: u32 = 5;
    let (steps, failed, reached) = histories(CASES);
    println!(
        "{steps} steps held; {} of {CASES} cases differ",
        failed.len()
    );
    for (kind, (cases, first)) in kinds(&failed) {
        println!("  {cases} cases: {kind}\n    the first: {first}");
    }
    assert!(failed.is_empty(), "{} cases differ", failed.len());
    println!("of a move of each kind, the counts of {AFTER:?}:");
    for ((_, kind), followed) in KINDS.iter().zip(&reached) {
        println!("  {kind}: {followed:?}");
    }
    for ((_, kind), followed) in KINDS.iter().zip(&reached) {
        let least = followed.iter().min().copied().unwrap_or(0);
        assert!(
            least >= FLOOR,
            "a move of {kind} has the counts {followed:?}, each to be at least {FLOOR}"
        );
    }
}

/// The rules of what a move carries whose absence many histories
/// find. The two others have a history of their own each:
/// [`Fault::MoveKeepsWhatStoodThere`] and
/// [`Fault::MoveLeavesUnsaidMarks`] are found by few, and by which
/// ones is left to the seeds.
const FOUND_BY_MANY: [Fault; 3] = [
    Fault::MoveLeavesOwnWrites,
    Fault::MoveLeavesFlatRecords,
    Fault::HostedByThePrefixOfTheRecord,
];

/// Each of these rules of what a move carries, taken out, makes a
/// history differ from the map.
#[test]
fn a_move_that_leaves_something_behind_differs_from_the_map() {
    const CASES: u64 = 1_500;
    for fault in FOUND_BY_MANY {
        plant(Some(fault));
        let (_, failed, _) = histories(CASES);
        plant(None);
        println!("{fault:?}: {} of {CASES} cases differ", failed.len());
        for (kind, (cases, _)) in kinds(&failed) {
            println!("  {cases} cases: {kind}");
        }
        assert!(!failed.is_empty(), "{fault:?} is not found");
    }
}

/// The history of a mark that the record of no host says, under a tree
/// that is moved: whether the commit waits before the move, whether it
/// waits after the move, and whether it is taken once the host is put
/// under the new prefix.
///
/// A tree is made under the first host key, and a tree under its node
/// `s`. A batch that is not tight writes a node of the tree below
/// again and puts no element above, so the tree below may hold a
/// record that its tree does not reach, and the record of `s` does
/// not say so. The tree above is moved to the second host key, which
/// writes no node of it. Then `s` is put under the new prefix.
fn a_mark_waits_across_a_move() -> [bool; 3] {
    let names = Names::new();
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let waits = || matches!(txn.commit(), Err(WriterError::NotYet(_)));
    let mut tree = Tree::default();
    tree.own.nodes.insert(b"n0".to_vec());
    let made = [SubtreeWrite::Enter {
        subtree: outer(0),
        tree_type: &[0],
        host: Some(at_host(0)),
    }];
    let node = || vec![put(b"n0", &[4; 32], ValuePut::Value(b"v"), None)];
    let changes = chain(&names, &tree, 0, false, node(), Vec::new());
    apply(&txn, &pages, &made, &changes, &[]).expect("a tree");
    tree.own.nodes.insert(INNER.to_vec());
    tree.under = Some(Held {
        nodes: BTreeSet::from([b"n0".to_vec()]),
        ..Held::default()
    });
    let made = [SubtreeWrite::Enter {
        subtree: inner(0),
        tree_type: &[0],
        host: Some(HostPut {
            subtree: outer(0),
            key: INNER,
            position: 0,
        }),
    }];
    let changes = chain(&names, &tree, 0, true, node(), Vec::new());
    apply(&txn, &pages, &made, &changes, &[]).expect("a tree under the tree");
    let loose = [Change {
        subtree: inner(0),
        nodes: vec![put(b"n0", &[8; 32], ValuePut::Value(b"w"), None)],
        removed: Vec::new(),
        root: RootPut::Keep,
    }];
    apply_as(&txn, &pages, &[], &loose, &[], false).expect("a write that is not tight");
    let before_the_move = waits();
    let pairs = [(inner(0), inner(1))];
    let moved = [SubtreeWrite::Move {
        from: outer(0),
        to: outer(1),
        host: at_host(1),
        read: None,
        below: &pairs,
    }];
    let changes = [elements(&names, &[1], &[0])];
    apply(&txn, &pages, &moved, &changes, &[]).expect("a move");
    let after_the_move = waits();
    let again = [
        elements(&names, &[1], &[]),
        Change {
            subtree: outer(1),
            nodes: vec![put(INNER, &[7; 32], ValuePut::Value(b"tree"), None)],
            removed: Vec::new(),
            root: RootPut::Keep,
        },
    ];
    apply(&txn, &pages, &[], &again, &[]).expect("a put of the host");
    [before_the_move, after_the_move, txn.commit().is_ok()]
}

/// The mark of a Merk that the record of no host says goes with a tree
/// that is moved: the commit waits for a put of the host under the new
/// prefix as it waited under the old one, and is taken after that put.
/// With the mark left under the old prefix the commit does not wait
/// after the move: it is taken, or in a debug build it ends at its
/// check of the hosts, which finds the record of `s` without the mark.
#[test]
fn a_mark_that_no_record_says_waits_for_its_host_under_the_new_prefix() {
    assert_eq!(a_mark_waits_across_a_move(), [true, true, true]);
    plant(Some(Fault::MoveLeavesUnsaidMarks));
    let left = catch_unwind(a_mark_waits_across_a_move);
    plant(None);
    let found = match &left {
        Ok(waited) => matches!(waited, [true, false, _]),
        Err(ended) => (ended.downcast_ref::<String>())
            .is_some_and(|said| said.contains("does not carry the mark of the Merk")),
    };
    assert!(found, "the plant is not found: {left:?}");
}

/// Whether the cursor comes to a node of a committed tree under the
/// prefix that the tree is moved to, where the transaction wrote a
/// node under the same key into a tree that stood there and that the
/// move drops.
///
/// A tree is made under the first host key with a node, and committed.
/// The next transaction makes a tree under the second host key with a
/// node under the same key, and moves the first tree onto it. It wrote
/// nothing into the tree that comes, and its write into the tree that
/// went, which the drop made a removal, says nothing of the one that
/// came.
fn a_committed_node_is_shown_where_a_tree_was_dropped() -> bool {
    let names = Names::new();
    let session = Session::over(3).unwrap();
    let pages = pages();
    let mut tree = Tree::default();
    tree.own.nodes.insert(b"n0".to_vec());
    let made = |txn: &Txn<'_>, host: usize| {
        let enter = [SubtreeWrite::Enter {
            subtree: outer(host),
            tree_type: &[0],
            host: Some(at_host(host)),
        }];
        let node = vec![put(b"n0", &[4; 32], ValuePut::Value(b"v"), None)];
        let changes = chain(&names, &tree, host, false, node, Vec::new());
        apply(txn, &pages, &enter, &changes, &[]).expect("a tree");
    };
    let txn = session.begin();
    made(&txn, 0);
    txn.commit().expect("a commit");
    let txn = session.begin();
    made(&txn, 1);
    let onto = [
        SubtreeWrite::Drop { subtree: outer(1) },
        SubtreeWrite::Move {
            from: outer(0),
            to: outer(1),
            host: at_host(1),
            read: handle(&txn, &pages, X, HOSTS[0]),
            below: &[],
        },
    ];
    let changes = [elements(&names, &[1], &[0])];
    apply(&txn, &pages, &onto, &changes, &[]).expect("a move onto the second tree");
    keys(&txn, &pages, outer(1)).ok() == Some(vec![b"n0".to_vec()])
}

/// What the transaction held under a prefix of a Merk that stood there
/// says nothing of a Merk that a move brings there: the cursor comes
/// to a node of the Merk that comes where the transaction had written
/// one under the same key into the Merk that went. With what it held
/// left under the prefix, the removal of that write hides the node.
#[test]
fn a_tree_that_comes_to_a_prefix_is_not_answered_for_by_what_stood_there() {
    assert!(a_committed_node_is_shown_where_a_tree_was_dropped());
    plant(Some(Fault::MoveKeepsWhatStoodThere));
    let kept = catch_unwind(a_committed_node_is_shown_where_a_tree_was_dropped);
    plant(None);
    assert!(
        matches!(kept, Ok(false)),
        "the plant is not found: {kept:?}"
    );
}

/// What the record of the host says of the Merk under a tree whose
/// element names no Merk, before and after the tree is moved to
/// another key: whether it carries the mark of that Merk, and whether
/// it names a root for it. Then whether the commit is taken.
///
/// The tree is made under the first host key by a put that names no
/// Merk, with a node under it that a write which is not tight puts, so
/// that its Merk is marked and has a root. With `committed` that is
/// committed before the move. The move puts the element under the
/// second host key, again naming no Merk.
fn what_hangs_is_stated_across_a_move(committed: bool) -> [(Option<bool>, bool); 2] {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let mut txn = session.begin();
    let says = |txn: &Txn<'_>, host: usize| {
        let mark = txn.hosted_mark(X, HOSTS[host], outer(host)).unwrap();
        let root = txn.hosted_root(X, HOSTS[host], outer(host)).unwrap();
        (mark, root.is_some_and(|root| root != HostedRoot::Empty))
    };
    let made = [SubtreeWrite::Enter {
        subtree: outer(0),
        tree_type: &[0],
        host: Some(at_host(0)),
    }];
    let changes = [
        Change {
            subtree: X,
            nodes: vec![host_put(HOSTS[0], &[])],
            removed: Vec::new(),
            root: RootPut::Keep,
        },
        Change {
            subtree: outer(0),
            nodes: vec![put(b"n0", &[4; 32], ValuePut::Value(b"v"), None)],
            removed: Vec::new(),
            root: RootPut::Set(Some(b"n0")),
        },
    ];
    apply_as(&txn, &pages, &made, &changes, &[], false).expect("a tree with a node under it");
    let before = says(&txn, 0);
    if committed {
        txn.commit().expect("a commit");
        txn = session.begin();
    }
    // The move names the read of the node that hosts the tree, where
    // the transaction did not write that node itself.
    let read = match committed {
        true => handle(&txn, &pages, X, HOSTS[0]),
        false => None,
    };
    let moved = [SubtreeWrite::Move {
        from: outer(0),
        to: outer(1),
        host: at_host(1),
        read,
        below: &[],
    }];
    let changes = [Change {
        subtree: X,
        nodes: vec![host_put(HOSTS[1], &[])],
        removed: vec![HOSTS[0]],
        root: RootPut::Keep,
    }];
    apply(&txn, &pages, &moved, &changes, &[]).expect("a move");
    let after = says(&txn, 1);
    txn.commit().expect("the commit after the move");
    [before, after]
}

/// A tree whose element names no Merk has one under it all the same,
/// which the record of its host states at its place, with its root and
/// its mark. A move takes the Merk to the prefix under another host,
/// and the put of that host's node states it there as the put of the
/// first host did: the element says nothing of it by itself. So it is
/// where the mark was made in the transaction of the move, and where
/// it was committed before. With the planted fault the record of the
/// new host names nothing of the Merk; where the transaction of the
/// move made the mark, a debug build ends at its check of the hosts.
#[test]
fn a_move_states_the_merk_under_an_element_that_names_none() {
    for committed in [false, true] {
        let said = what_hangs_is_stated_across_a_move(committed);
        assert_eq!(said, [(Some(true), true); 2], "committed {committed}");
        plant(Some(Fault::MoveSaysNothingOfWhatHangs));
        let left = catch_unwind(|| what_hangs_is_stated_across_a_move(committed));
        plant(None);
        let found = match &left {
            Ok(said) => *said == [(Some(true), true), (None, false)],
            Err(ended) => (ended.downcast_ref::<String>())
                .is_some_and(|said| said.contains("does not carry the mark of the Merk")),
        };
        assert!(
            found,
            "committed {committed}: the plant is not found: {left:?}"
        );
    }
}
