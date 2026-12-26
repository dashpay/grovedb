//! A grove of balanced trees that states its writes to fragment
//! maintenance, as a Merk would, and compares the pages with itself.

use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
};

use lignin_format::tree_page::{Hash, Side};

use super::*;

/// The longest value the grove keeps in its cell.
pub(super) const INLINE_MAX: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub merk: usize,
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub height: u8,
    pub count: u64,
    /// The Merks the node hosts.
    pub hosted: Vec<usize>,
    pub value_hash: Hash,
    pub kv_hash: Hash,
    pub hash: Hash,
    pub feature: Vec<u8>,
    pub aggregate: Vec<u8>,
    pub at: Option<CellAddress>,
    pub alive: bool,
    value_dirty: bool,
    /// The children and the hosted roots the node's cell was last given.
    stored: [Option<usize>; 2],
    stored_hosted: Vec<Option<usize>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Merk {
    pub root: Option<usize>,
    pub host: Option<usize>,
    /// Whether its nodes have a feature and aggregates of nine bytes.
    pub wide: bool,
    pub alive: bool,
}

#[derive(Debug)]
pub(crate) struct Grove {
    pub mem: Mem,
    pub log: Log,
    pub fragments: Fragments,
    /// Plans every write, also one that moves nothing.
    pub planned: bool,
    /// How many writes were made in place and left what their plan
    /// leaves.
    pub as_planned: usize,
    /// How many writes were made in place whose plan carries a cell.
    pub put_off: usize,
    pub rng: Rng,
    pub nodes: Vec<Node>,
    pub merks: Vec<Merk>,
    /// What the pointer to the root of the grove names.
    pub root_at: Option<CellAddress>,
    /// The cells that dropped Merks left in the pages.
    pub ghosts: usize,
    /// How many times a node was lifted over its parent.
    pub rotations: usize,
    /// Names every child by its address where it has one.
    pub plain_names: bool,
    /// Leaves the pointer to the root of the grove out of the writes.
    pub rootless: bool,
    /// The longest value the grove keeps in its cell.
    pub inline_max: usize,
    /// States again the pending value of a node whose value is kept.
    pub restate: bool,
    /// Whether the pointer of a host is behind the root of its Merk: a
    /// write stopped below the host and has not been finalized.
    pub stale: bool,
    /// The Merk whose root the next write names as a root that stays, with
    /// the address its directory entry has.
    stopped: Option<(usize, Option<CellAddress>)>,
    /// The directory entries of the Merks whose host is behind.
    entries: HashMap<usize, Option<CellAddress>>,
    /// The hosts whose element the next write rewrites: it names their
    /// roots, and they are behind no more after it.
    stating: BTreeSet<usize>,
    /// How many cells of hosts that were behind the writes carried.
    pub carried_behind: usize,
    /// How many writes that stopped below a host were refused for room.
    pub refused: usize,
    /// Drops a Merk without writing the hosts inside it that are behind,
    /// which no caller may do.
    pub unsettled: bool,
    /// The cell of a host that is behind and that the next write moves to
    /// another key.
    moved_from: Option<CellAddress>,
    by_address: HashMap<CellAddress, usize>,
    dirty: BTreeSet<usize>,
    removed: Vec<usize>,
    orphans: Vec<CellAddress>,
}

pub(super) fn digest(parts: &[&[u8]]) -> Hash {
    let mut lanes = [
        0x243F_6A88_85A3_08D3u64,
        0x1319_8A2E_0370_7344,
        0xA409_3822_299F_31D0,
        0x082E_FA98_EC4E_6C89,
    ];
    for part in parts {
        for (index, byte) in part.iter().enumerate() {
            let lane = &mut lanes[index % 4];
            *lane = (*lane ^ u64::from(*byte))
                .wrapping_mul(0x0000_0100_0000_01B3)
                .rotate_left(23);
        }
        lanes.rotate_left(1);
        lanes[0] ^= part.len() as u64;
        for lane in &mut lanes {
            *lane = lane.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (*lane >> 29);
        }
    }
    let mut hash = [0; 32];
    for (chunk, lane) in hash.chunks_mut(8).zip(lanes) {
        chunk.copy_from_slice(&lane.to_le_bytes());
    }
    hash
}

/// What the plan of a write made of copies of the pages, the values and
/// the hints.
struct Twin {
    mem: Mem,
    log: Log,
    fragments: Fragments,
    report: Result<Report, FragmentError>,
}

impl Twin {
    /// Holds a write that was made in place, and reported `report`, to its
    /// plan. Where the plan carries nothing, the write left what the plan
    /// leaves: the pages, the records since `from`, the values, the hints
    /// and the report. Returns whether that is so. Where it is not, the
    /// plan carries a cell by L1 or by M1 and what follows from them
    /// (`tree-layout.md`, sections 6 and 7), which the write in place
    /// left to a later write.
    fn holds(
        self,
        mem: &Mem,
        log: &Log,
        fragments: &Fragments,
        from: usize,
        report: &Report,
    ) -> bool {
        let planned = self
            .report
            .expect("the plan takes a write that was made in place");
        if !planned.carried.is_empty() {
            assert_eq!(
                planned.carries[Cause::Delete],
                Moves::default(),
                "a write in place deletes nothing"
            );
            return false;
        }
        assert_eq!(*report, planned, "the report is the plan's");
        assert!(mem.frames == self.mem.frames, "the pages are the plan's");
        assert!(
            mem.shadow.frames == self.mem.shadow.frames,
            "the records give the pages of the plan"
        );
        assert_eq!(
            mem.shadow.records[from..],
            self.mem.shadow.records[from..],
            "the records are the plan's"
        );
        assert!(
            log.logged == self.log.logged && log.pending == self.log.pending,
            "the values are the plan's"
        );
        assert_eq!(log.released, self.log.released);
        assert_eq!(log.carried, self.log.carried);
        for page in mem.frames.keys() {
            assert_eq!(
                fragments.hints().used(*page),
                self.fragments.hints().used(*page),
                "the hint of {page} is the plan's"
            );
        }
        true
    }
}

/// How a write names `node`: by its address, by its place in the write, or
/// as what the cell names already.
fn name(
    rng: &mut Rng,
    plain: bool,
    nodes: &[Node],
    index_of: &HashMap<usize, usize>,
    node: usize,
    kept: bool,
) -> Target {
    let by_place = index_of.get(&node).map(|index| Target::Node(*index));
    match nodes[node].at {
        None => by_place.expect("a new node is in the write"),
        Some(at) if plain => Target::At(at),
        Some(_) if kept && rng.chance(30) => Target::Kept,
        Some(at) => by_place
            .filter(|_| rng.chance(40))
            .unwrap_or(Target::At(at)),
    }
}

impl Grove {
    pub fn new(layout: Layout, seed: u64) -> Self {
        Self {
            mem: Mem::new(layout.page_size()),
            log: Log::default(),
            fragments: Fragments::new(layout),
            planned: false,
            as_planned: 0,
            put_off: 0,
            rng: Rng(seed),
            nodes: Vec::new(),
            merks: vec![Merk {
                root: None,
                host: None,
                wide: false,
                alive: true,
            }],
            root_at: None,
            ghosts: 0,
            rotations: 0,
            plain_names: false,
            rootless: false,
            inline_max: INLINE_MAX,
            restate: false,
            stale: false,
            stopped: None,
            entries: HashMap::new(),
            stating: BTreeSet::new(),
            carried_behind: 0,
            refused: 0,
            unsettled: false,
            moved_from: None,
            by_address: HashMap::new(),
            dirty: BTreeSet::new(),
            removed: Vec::new(),
            orphans: Vec::new(),
        }
    }

    fn height(&self, node: Option<usize>) -> u8 {
        node.map_or(0, |node| self.nodes[node].height)
    }

    fn count(&self, node: Option<usize>) -> u64 {
        node.map_or(0, |node| self.nodes[node].count)
    }

    fn child(&self, node: usize, side: Side) -> Option<usize> {
        match side {
            Side::Left => self.nodes[node].left,
            Side::Right => self.nodes[node].right,
        }
    }

    fn set_child(&mut self, node: usize, side: Side, child: Option<usize>) {
        match side {
            Side::Left => self.nodes[node].left = child,
            Side::Right => self.nodes[node].right = child,
        }
    }

    fn fix(&mut self, node: usize) {
        let (left, right) = (self.nodes[node].left, self.nodes[node].right);
        self.nodes[node].height = 1 + self.height(left).max(self.height(right));
        self.nodes[node].count = 1 + self.count(left) + self.count(right);
        self.dirty.insert(node);
    }

    /// Lifts the child on `side` of `node` over it.
    fn rotate(&mut self, node: usize, side: Side) -> usize {
        let other = match side {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        let child = self
            .child(node, side)
            .expect("the side that rises has a child");
        let inner = self.child(child, other);
        self.rotations += 1;
        self.set_child(node, side, inner);
        self.set_child(child, other, Some(node));
        self.fix(node);
        self.fix(child);
        child
    }

    fn balance(&mut self, node: usize) -> usize {
        self.fix(node);
        let (left, right) = (self.nodes[node].left, self.nodes[node].right);
        let lean = i32::from(self.height(right)) - i32::from(self.height(left));
        let heavy = match lean {
            2.. => Side::Right,
            ..=-2 => Side::Left,
            _ => return node,
        };
        let child = self.child(node, heavy).expect("the heavy side has a child");
        let (inner, outer) = match heavy {
            Side::Right => (self.nodes[child].left, self.nodes[child].right),
            Side::Left => (self.nodes[child].right, self.nodes[child].left),
        };
        if self.height(inner) > self.height(outer) {
            let inner_side = match heavy {
                Side::Right => Side::Left,
                Side::Left => Side::Right,
            };
            let risen = self.rotate(child, inner_side);
            self.set_child(node, heavy, Some(risen));
        }
        self.rotate(node, heavy)
    }

    fn new_node(&mut self, merk: usize, key: &[u8], value: &[u8]) -> usize {
        self.nodes.push(Node {
            merk,
            key: key.to_vec(),
            value: value.to_vec(),
            left: None,
            right: None,
            height: 1,
            count: 1,
            hosted: Vec::new(),
            value_hash: [0; 32],
            kv_hash: [0; 32],
            hash: [0; 32],
            feature: Vec::new(),
            aggregate: Vec::new(),
            at: None,
            alive: true,
            value_dirty: true,
            stored: [None; 2],
            stored_hosted: Vec::new(),
        });
        let node = self.nodes.len() - 1;
        self.dirty.insert(node);
        node
    }

    fn insert_at(&mut self, at: Option<usize>, merk: usize, key: &[u8], value: &[u8]) -> usize {
        let Some(node) = at else {
            return self.new_node(merk, key, value);
        };
        match key.cmp(&self.nodes[node].key[..]) {
            Ordering::Less => {
                let left = self.insert_at(self.nodes[node].left, merk, key, value);
                self.nodes[node].left = Some(left);
            }
            Ordering::Greater => {
                let right = self.insert_at(self.nodes[node].right, merk, key, value);
                self.nodes[node].right = Some(right);
            }
            Ordering::Equal => {
                self.nodes[node].value = value.to_vec();
                self.nodes[node].value_dirty = true;
            }
        }
        self.balance(node)
    }

    /// Takes the node with the smallest key out of the tree under `node`.
    fn take_min(&mut self, node: usize) -> (usize, Option<usize>) {
        match self.nodes[node].left {
            None => (node, self.nodes[node].right),
            Some(left) => {
                let (min, rest) = self.take_min(left);
                self.nodes[node].left = rest;
                (min, Some(self.balance(node)))
            }
        }
    }

    fn delete_at(&mut self, at: Option<usize>, key: &[u8]) -> Option<usize> {
        let node = at?;
        match key.cmp(&self.nodes[node].key[..]) {
            Ordering::Less => {
                let left = self.delete_at(self.nodes[node].left, key);
                self.nodes[node].left = left;
            }
            Ordering::Greater => {
                let right = self.delete_at(self.nodes[node].right, key);
                self.nodes[node].right = right;
            }
            Ordering::Equal => {
                self.kill(node);
                return match (self.nodes[node].left, self.nodes[node].right) {
                    (None, other) | (other, None) => other,
                    (Some(left), Some(right)) => {
                        let (min, rest) = self.take_min(right);
                        self.nodes[min].left = Some(left);
                        self.nodes[min].right = rest;
                        Some(self.balance(min))
                    }
                };
            }
        }
        Some(self.balance(node))
    }

    fn kill(&mut self, node: usize) {
        self.nodes[node].alive = false;
        self.dirty.remove(&node);
        self.removed.push(node);
        for merk in self.nodes[node].hosted.clone() {
            self.merks[merk].alive = false;
            self.empty(merk);
        }
    }

    /// Turns the nodes of a Merk, and of the Merks inside it, into cells
    /// that nothing points at.
    fn empty(&mut self, merk: usize) {
        let Some(root) = self.merks[merk].root.take() else {
            return;
        };
        self.orphans.extend(self.nodes[root].at);
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            let entry = &mut self.nodes[node];
            entry.alive = false;
            self.ghosts += 1;
            let at = entry.at.expect("a node of an earlier write has a cell");
            self.by_address.remove(&at);
            pending.extend(entry.left.into_iter().chain(entry.right));
            for hosted in self.nodes[node].hosted.clone() {
                self.merks[hosted].alive = false;
                assert!(
                    self.unsettled || !self.entries.contains_key(&hosted),
                    "no host inside a dropped Merk is behind"
                );
                if let Some(root) = self.merks[hosted].root.take() {
                    pending.push(root);
                }
            }
        }
    }

    pub fn find(&self, merk: usize, key: &[u8]) -> Option<usize> {
        let mut at = self.merks[merk].root;
        while let Some(node) = at {
            at = match key.cmp(&self.nodes[node].key[..]) {
                Ordering::Less => self.nodes[node].left,
                Ordering::Greater => self.nodes[node].right,
                Ordering::Equal => return Some(node),
            };
        }
        None
    }

    /// Marks the nodes from the root of `merk` down to `key` as written.
    fn mark_path(&mut self, merk: usize, key: &[u8]) {
        let mut at = self.merks[merk].root;
        while let Some(node) = at {
            self.dirty.insert(node);
            at = match key.cmp(&self.nodes[node].key[..]) {
                Ordering::Less => self.nodes[node].left,
                Ordering::Greater => self.nodes[node].right,
                Ordering::Equal => None,
            };
        }
    }

    fn rehash(&mut self, node: usize) {
        let (left, right) = (self.nodes[node].left, self.nodes[node].right);
        for child in [left, right].into_iter().flatten() {
            if self.dirty.contains(&child) {
                self.rehash(child);
            }
        }
        let zero = [0; 32];
        let hash_of = |node: Option<usize>| node.map_or(zero, |node| self.nodes[node].hash);
        let entry = &self.nodes[node];
        let mut hashed: Vec<Hash> = Vec::new();
        for merk in &entry.hosted {
            hashed.push(hash_of(self.merks[*merk].root));
        }
        let mut parts: Vec<&[u8]> = vec![&entry.value];
        parts.extend(hashed.iter().map(|hash| &hash[..]));
        let value_hash = digest(&parts);
        let kv_hash = digest(&[&entry.key, &value_hash]);
        let hash = digest(&[&kv_hash, &hash_of(left), &hash_of(right)]);
        let wide = self.merks[entry.merk].wide;
        let tagged = |number: u64| match wide {
            true => [&[3][..], &number.to_le_bytes()].concat(),
            false => vec![0],
        };
        let feature = tagged(entry.value.len() as u64);
        let aggregate = tagged(entry.count);
        let entry = &mut self.nodes[node];
        entry.value_hash = value_hash;
        entry.kv_hash = kv_hash;
        entry.hash = hash;
        entry.feature = feature;
        entry.aggregate = aggregate;
    }

    /// Puts `value` under `key` in `merk`.
    pub fn put(&mut self, merk: usize, key: &[u8], value: &[u8]) -> Report {
        let root = self.insert_at(self.merks[merk].root, merk, key, value);
        self.merks[merk].root = Some(root);
        self.flush(merk)
    }

    /// Deletes `key` from `merk`, with every Merk its node hosts.
    pub fn delete(&mut self, merk: usize, key: &[u8]) -> Report {
        self.settle_below(merk, key);
        self.merks[merk].root = self.delete_at(self.merks[merk].root, key);
        self.flush(merk)
    }

    /// Moves the node under `old` to the key `new`, with the Merks it hosts
    /// (`tree-layout.md` D5): the cell at the old key is deleted, and a new
    /// cell at the new key names their roots.
    pub fn rename(&mut self, merk: usize, old: &[u8], new: &[u8]) -> Report {
        let node = self.find(merk, old).expect("the key is in the Merk");
        let hosted = std::mem::take(&mut self.nodes[node].hosted);
        let behind = hosted.iter().any(|merk| self.entries.contains_key(merk));
        self.moved_from = self.nodes[node].at.filter(|_| behind);
        let value = self.nodes[node].value.clone();
        self.merks[merk].root = self.delete_at(self.merks[merk].root, old);
        let root = self.insert_at(self.merks[merk].root, merk, new, &value);
        self.merks[merk].root = Some(root);
        let moved = self.find(merk, new).expect("the node was put");
        for hosted in &hosted {
            self.merks[*hosted].host = Some(moved);
        }
        self.nodes[moved].hosted = hosted;
        self.stating.insert(moved);
        self.flush(merk)
    }

    /// Writes the nodes from `key` up to the root of the grove again, as
    /// they are.
    pub fn touch(&mut self, merk: usize, key: &[u8]) -> Report {
        self.mark_path(merk, key);
        self.flush(merk)
    }

    /// Makes the node under `key` host one more Merk, and returns it.
    pub fn host(&mut self, merk: usize, key: &[u8], wide: bool) -> usize {
        self.host_reported(merk, key, wide).0
    }

    /// As [`Self::host`], with the report of the write.
    pub fn host_reported(&mut self, merk: usize, key: &[u8], wide: bool) -> (usize, Report) {
        let node = self.find(merk, key).expect("the key is in the Merk");
        self.merks.push(Merk {
            root: None,
            host: Some(node),
            wide,
            alive: true,
        });
        let hosted = self.merks.len() - 1;
        self.nodes[node].hosted.push(hosted);
        self.stating.insert(node);
        let report = self.touch(merk, key);
        (hosted, report)
    }

    /// Clears a hosted Merk: its host keeps it, with no root.
    pub fn clear(&mut self, merk: usize) -> Report {
        let host = self.merks[merk].host.expect("a hosted Merk");
        self.settle_inside(merk);
        self.empty(merk);
        self.stating.insert(host);
        let (above, key) = (self.nodes[host].merk, self.nodes[host].key.clone());
        self.touch(above, &key)
    }

    /// Deletes one key of `merk` and puts another in one write.
    pub fn delete_and_put(&mut self, merk: usize, gone: &[u8], key: &[u8], value: &[u8]) -> Report {
        self.settle_below(merk, gone);
        self.merks[merk].root = self.delete_at(self.merks[merk].root, gone);
        let root = self.insert_at(self.merks[merk].root, merk, key, value);
        self.merks[merk].root = Some(root);
        self.flush(merk)
    }

    /// Gives the node under `key` another value in a write that holds no
    /// other node and no root pointer, and leaves its hashes as they are. A
    /// write that is refused leaves the grove as it was.
    pub fn alone(
        &mut self,
        merk: usize,
        key: &[u8],
        value: &[u8],
    ) -> Result<Report, FragmentError> {
        let node = self.find(merk, key).expect("the key is in the Merk");
        let old = std::mem::replace(&mut self.nodes[node].value, value.to_vec());
        self.nodes[node].value_dirty = true;
        self.dirty.insert(node);
        let rootless = std::mem::replace(&mut self.rootless, true);
        let report = self.apply();
        self.rootless = rootless;
        if report.is_err() {
            self.nodes[node].value = old;
            self.nodes[node].value_dirty = false;
            self.dirty.clear();
        }
        report
    }

    /// The address the directory entry of `merk` has before a write that
    /// stops at its root.
    fn stop(&mut self, merk: usize) {
        let root = self.merks[merk].root;
        let at = root.and_then(|root| self.nodes[root].at);
        let was = self.entries.get(&merk).copied().unwrap_or(at);
        self.stopped = Some((merk, was));
        self.stale = true;
    }

    /// Applies what was done to `merk` in a write that holds no node above
    /// the Merk's root, and names that root as one that stays.
    ///
    /// A root that stays cannot grow in a page that is full of cells the
    /// write does not hold. Such a write is refused and has changed no
    /// page, and the grove makes it again with the host and all above it.
    fn stopped(&mut self, merk: usize) -> Report {
        if let Some(root) = self.merks[merk].root {
            self.rehash(root);
        }
        let report = self.apply();
        self.stopped = None;
        match report {
            Ok(report) => {
                self.entries.insert(merk, report.roots[0]);
                self.stale = true;
                report
            }
            Err(FragmentError::NoRoom { .. }) => {
                self.refused += 1;
                self.flush(merk)
            }
            Err(error) => panic!("the write is applied: {error}"),
        }
    }

    /// Puts `value` under `key` in the hosted `merk`, in a write that stops
    /// at the Merk's root (`tree-layout.md` T3).
    pub fn put_stopped(&mut self, merk: usize, key: &[u8], value: &[u8]) -> Report {
        self.stop(merk);
        let root = self.insert_at(self.merks[merk].root, merk, key, value);
        self.merks[merk].root = Some(root);
        self.stopped(merk)
    }

    /// Deletes `key` from the hosted `merk` in a write that stops at the
    /// Merk's root.
    pub fn delete_stopped(&mut self, merk: usize, key: &[u8]) -> Report {
        self.settle_below(merk, key);
        self.stop(merk);
        self.merks[merk].root = self.delete_at(self.merks[merk].root, key);
        self.stopped(merk)
    }

    /// Clears the hosted `merk` in a write that holds no node: its root is
    /// let go of, and its directory entry names none.
    pub fn clear_stopped(&mut self, merk: usize) -> Report {
        self.settle_inside(merk);
        self.stop(merk);
        self.empty(merk);
        self.stopped(merk)
    }

    /// Writes the host of `merk`, and all above it, with the root the Merk
    /// has now. The host is behind until that write is applied.
    pub fn finalize(&mut self, merk: usize) -> Report {
        let said = self.mem.said_behind;
        let report = self.flush(merk);
        assert!(self.mem.said_behind > said, "the host was behind");
        assert!(!self.entries.contains_key(&merk));
        report
    }

    /// Writes every host inside `merk` that is behind. A Merk is not
    /// dropped while a host inside it is behind: the pointer would stay
    /// behind for good, in a cell that the reclaimer reads.
    fn settle_inside(&mut self, merk: usize) {
        if self.unsettled {
            return;
        }
        for pending in self.behind() {
            let mut at = pending;
            while let Some(host) = self.merks[at].host {
                at = self.nodes[host].merk;
                if at == merk && self.entries.contains_key(&pending) {
                    self.finalize(pending);
                }
            }
        }
    }

    /// The same for every Merk that the node under `key` hosts.
    fn settle_below(&mut self, merk: usize, key: &[u8]) {
        let hosted = self
            .find(merk, key)
            .map(|node| self.nodes[node].hosted.clone());
        for hosted in hosted.unwrap_or_default() {
            self.settle_inside(hosted);
        }
    }

    /// The Merks whose host is behind.
    pub fn behind(&self) -> Vec<usize> {
        let mut merks: Vec<usize> = self.entries.keys().copied().collect();
        merks.sort_unstable();
        merks
    }

    /// Reads the nodes of `merk` from the pages, from the root its
    /// directory entry names, and returns how many there are.
    pub fn check_merk(&self, merk: usize) -> usize {
        let mut reached = 0;
        match (self.merks[merk].root, self.entries[&merk]) {
            (Some(root), Some(at)) => self.walk(root, at, None, &mut reached),
            (None, None) => {}
            other => panic!("the directory entry and the Merk disagree: {other:?}"),
        }
        reached
    }

    fn flush(&mut self, merk: usize) -> Report {
        self.prepare(merk);
        self.apply().expect("the write is applied")
    }

    /// Brings the hashes up to date from `merk` to the root of the grove,
    /// and marks every node on the way as written.
    pub fn prepare(&mut self, merk: usize) {
        let mut at = merk;
        loop {
            if let Some(root) = self.merks[at].root {
                self.rehash(root);
            }
            let Some(host) = self.merks[at].host else {
                break;
            };
            self.stating.insert(host);
            at = self.nodes[host].merk;
            let key = self.nodes[host].key.clone();
            self.mark_path(at, &key);
        }
    }

    /// States the nodes that were written since the last write, and applies
    /// the write.
    pub fn apply(&mut self) -> Result<Report, FragmentError> {
        struct Parts {
            links: [Option<Target>; 2],
            hosted: Option<Vec<Option<Target>>>,
            roots: Option<Vec<Option<usize>>>,
            pending: Option<PendingValue>,
        }
        let stating = std::mem::take(&mut self.stating);
        let written: Vec<usize> = self.dirty.iter().copied().collect();
        let index_of: HashMap<usize, usize> = written
            .iter()
            .enumerate()
            .map(|(index, node)| (*node, index))
            .collect();
        let (rng, plain, nodes) = (&mut self.rng, self.plain_names, &self.nodes);
        let height = |node: Option<usize>| node.map_or(0, |node| nodes[node].height);
        let mut parts = Vec::new();
        let mut fresh_values = Vec::new();
        for &id in &written {
            let node = &nodes[id];
            let mut links = [None; 2];
            for (side, child) in [node.left, node.right].into_iter().enumerate() {
                let kept = child.is_some() && node.stored[side] == child;
                links[side] = child.map(|child| name(rng, plain, nodes, &index_of, child, kept));
            }
            let roots: Vec<Option<usize>> = node
                .hosted
                .iter()
                .map(|merk| self.merks[*merk].root)
                .collect();
            // A host that is behind keeps its pointers as they are, unless
            // the write rewrites its element: then it names every root.
            let behind = node
                .hosted
                .iter()
                .any(|merk| self.entries.contains_key(merk));
            let left_behind = behind && !stating.contains(&id);
            let same = roots == node.stored_hosted && !behind;
            let keep = node.at.is_some() && same && !plain && rng.chance(50);
            let mut hosted = (!keep).then(Vec::new);
            for (position, root) in roots.iter().enumerate() {
                let Some(named) = &mut hosted else { break };
                let stored = node.stored_hosted.get(position) == Some(root);
                let kept = stored && root.is_some() && !behind;
                named.push(root.map(|root| name(rng, plain, nodes, &index_of, root, kept)));
            }
            if left_behind {
                let kept = node.stored_hosted.iter();
                let kept = kept.map(|root| root.map(|_| Target::Kept)).collect();
                hosted = rng.chance(50).then_some(kept);
            }
            let out_of_line = node.value_dirty && node.value.len() > self.inline_max;
            let fresh = out_of_line.then(|| self.log.pending(&node.value));
            fresh_values.extend(fresh);
            let restated = node
                .at
                .filter(|_| self.restate && !node.value_dirty)
                .and_then(|at| {
                    let view = self.mem.view(at.page());
                    view.node(at.slot())?.value().pending()
                });
            parts.push(Parts {
                links,
                hosted,
                roots: (!left_behind).then_some(roots),
                pending: fresh.or(restated),
            });
        }
        let node_writes: Vec<NodeWrite<'_>> = written
            .iter()
            .zip(&parts)
            .map(|(id, parts)| {
                let node = &nodes[*id];
                let link = |side: usize, child: Option<usize>| {
                    let below = &nodes[child?];
                    Some(LinkWrite {
                        child: parts.links[side]?,
                        hash: &below.hash,
                        heights: (height(below.left), height(below.right)),
                        child_key_len: below.key.len() as u8,
                        aggregate: &below.aggregate,
                    })
                };
                NodeWrite {
                    at: node.at,
                    key: &node.key,
                    feature: &node.feature,
                    value_hash: &node.value_hash,
                    kv_hash: &node.kv_hash,
                    left: link(0, node.left),
                    right: link(1, node.right),
                    hosted: match &parts.hosted {
                        Some(roots) => HostedWrite::Set(roots),
                        None => HostedWrite::Keep,
                    },
                    value: match (parts.pending, node.value_dirty) {
                        (Some(pending), _) => ValueWrite::Pending(pending),
                        (None, true) => ValueWrite::Inline(&node.value),
                        (None, false) => ValueWrite::Keep,
                    },
                }
            })
            .collect();
        let removed: Vec<CellAddress> = self
            .removed
            .iter()
            .filter_map(|node| nodes[*node].at)
            .collect();
        let root = self.merks[0].root;
        let mut root_of =
            |root: Option<usize>, was: Option<CellAddress>, anchored: bool| RootWrite {
                was,
                now: root.map(|root| {
                    let kept = was.is_some() && nodes[root].at == was;
                    name(rng, plain, nodes, &index_of, root, kept)
                }),
                anchored,
            };
        let roots = [match self.stopped {
            Some((merk, was)) => root_of(self.merks[merk].root, was, true),
            None => root_of(root, self.root_at, false),
        }];
        let dropped = std::mem::take(&mut self.orphans);
        let write = Write {
            nodes: &node_writes,
            removed: &removed,
            dropped: &dropped,
            roots: match self.rootless {
                true => &[],
                false => &roots,
            },
        };
        let hosts = self
            .entries
            .keys()
            .filter_map(|merk| self.merks[*merk].host);
        self.mem.behind = hosts.filter_map(|host| nodes[host].at).collect();
        self.mem.behind.extend(self.moved_from.take());
        let from = self.mem.shadow.records.len();
        let pages_before = self.mem.frames.len();
        let made_in_place = self.fragments.counters().in_place;
        let twin = (!self.planned && self.mem.writes_left.is_none()).then(|| {
            let (mut mem, mut log) = (self.mem.clone(), self.log.clone());
            let mut fragments = self.fragments.clone();
            let report = fragments.apply_planned(&mut mem, &mut log, &write);
            Twin {
                mem,
                log,
                fragments,
                report,
            }
        });
        let applied = match self.planned {
            true => (self.fragments).apply_planned(&mut self.mem, &mut self.log, &write),
            false => self.fragments.apply(&mut self.mem, &mut self.log, &write),
        };
        if let (Some(twin), Ok(report)) = (twin, &applied)
            && self.fragments.counters().in_place > made_in_place
        {
            match twin.holds(&self.mem, &self.log, &self.fragments, from, report) {
                true => self.as_planned += 1,
                false => self.put_off += 1,
            }
        }
        let report = match applied {
            Ok(report) => report,
            Err(error) => {
                // A write that is refused leaves everything as it was.
                for value in fresh_values {
                    self.log.pending.remove(&value.id());
                }
                self.orphans = dropped;
                self.stating = stating;
                return Err(error);
            }
        };
        let behind = &self.mem.behind;
        let carried = report.carried.iter();
        self.carried_behind += carried.filter(|cell| behind.contains(&cell.from)).count();
        assert_eq!(
            self.mem.frames.len() + report.freed.len(),
            pages_before + report.created.len(),
            "the report names the pages that came and went: {report:?}"
        );

        assert_eq!(report.nodes.len(), written.len());
        assert_eq!(report.carries.total().cells, report.carried.len() as u64);
        let created = written
            .iter()
            .filter(|node| nodes[**node].at.is_none())
            .count();
        let arrived = created + report.carried.len();
        assert_eq!(
            self.mem.count(from, Rec::Insert),
            arrived,
            "a cell arrives once"
        );
        let left = removed.len() + report.carried.len();
        assert_eq!(
            self.mem.count(from, Rec::Remove),
            left,
            "a cell leaves once"
        );
        assert_eq!(self.mem.count(from, Rec::Replace), 0);
        for address in &removed {
            self.by_address.remove(address);
        }
        let mut moved = Vec::new();
        for carried in &report.carried {
            assert_ne!(
                carried.from.page(),
                carried.to.page(),
                "a carry changes the page"
            );
            let node = match carried.node {
                Some(index) => written[index],
                None => self.by_address[&carried.from],
            };
            assert_eq!(self.nodes[node].at, Some(carried.from));
            moved.push((node, carried.to.address()));
        }
        moved.extend(
            written
                .iter()
                .zip(&report.nodes)
                .map(|(node, handle)| (*node, handle.address())),
        );
        for (node, _) in &moved {
            if let Some(old) = self.nodes[*node].at.take() {
                self.by_address.remove(&old);
            }
        }
        for (node, at) in moved {
            self.nodes[node].at = Some(at);
            assert!(self
                .by_address
                .insert(at, node)
                .is_none_or(|other| other == node));
        }
        for (id, parts) in written.iter().zip(parts) {
            let node = &mut self.nodes[*id];
            node.value_dirty = false;
            node.stored = [node.left, node.right];
            if let Some(roots) = parts.roots {
                node.stored_hosted = roots;
            }
            if stating.contains(id) {
                for merk in &node.hosted {
                    self.entries.remove(merk);
                }
            }
        }
        let merks = &self.merks;
        self.entries.retain(|merk, _| merks[*merk].alive);
        self.stale = self.unsettled || self.stopped.is_some() || !self.entries.is_empty();
        if let Some(named) = report.roots.first().filter(|_| self.stopped.is_none()) {
            self.root_at = *named;
        }
        assert_eq!(self.root_at, root.and_then(|root| self.nodes[root].at));
        for dropped in &dropped {
            let view = self.mem.view(dropped.page());
            let cell = view.node(dropped.slot()).expect("a dropped root stays");
            assert!(cell.is_fragment_root(), "nothing points at a dropped root");
        }
        self.dirty.clear();
        self.removed.clear();

        let mut changed: Vec<PageId> = self.mem.shadow.records[from..]
            .iter()
            .map(|(page, _)| *page)
            .collect();
        changed.sort_unstable();
        changed.dedup();
        for id in changed {
            if self.mem.frames.contains_key(&id) {
                self.check_page(id);
            }
        }
        for handle in &report.nodes {
            let view = self.mem.view(handle.page());
            assert!(
                view.resolve(*handle).is_some(),
                "the report's handles are good"
            );
        }
        Ok(report)
    }

    fn check_page(&self, id: PageId) {
        let view = self.mem.view(id);
        let page = view.tree_page();
        page.check(self.mem.size)
            .expect("a valid page in its frame");
        if !self.stale {
            page.check_fragments()
                .expect("the marks are what the links say");
        }
        assert!(!view.is_empty(), "a page with no cell is freed");
        let shadow = NodePage::open(&self.mem.shadow.frames[&id], self.mem.lease).expect("a page");
        assert_eq!(
            shadow.tree_page().to_image(),
            page.to_image(),
            "the records of {id} give the page"
        );
        if let Some(hint) = self.fragments.hints().used(id) {
            assert_eq!(hint, self.mem.used(id), "the hint of {id}");
        }
    }

    /// Compares the pages with the grove: every node is reached from the
    /// root by the addresses the pages store, with its key, its value, its
    /// hashes and its children, and the pages hold nothing else but what
    /// dropped Merks left.
    pub fn check(&self) {
        let (mut cells, mut pointers, mut pending) = (0, 0, 0);
        for &id in self.mem.frames.keys() {
            self.check_page(id);
            cells += self.mem.view(id).len();
            for (_, cell) in self.mem.view(id).tree_page().cells() {
                if cell.value_place().is_some() {
                    self.log.read(cell.value(), id);
                }
                pointers += usize::from(cell.value_pointer().is_some());
                pending += usize::from(cell.pending_value().is_some());
            }
        }
        assert_eq!(self.mem.shadow.frames.len(), self.mem.frames.len());
        let live = self
            .log
            .logged
            .values()
            .filter(|logged| logged.live)
            .count();
        assert_eq!(pointers, live, "each live value has one owner");
        assert_eq!(
            pending,
            self.log.pending.len(),
            "each pending value has one owner"
        );

        let mut reached = 0;
        match (self.merks[0].root, self.root_at) {
            (Some(root), Some(at)) => self.walk(root, at, None, &mut reached),
            (None, None) => {}
            other => panic!("the root pointer and the grove disagree: {other:?}"),
        }
        let alive = self.nodes.iter().filter(|node| node.alive).count();
        assert_eq!(reached, alive, "every node is reached from the root");
        assert_eq!(cells, alive + self.ghosts, "one node, one cell");
    }

    fn walk(&self, id: usize, at: CellAddress, above: Option<PageId>, reached: &mut usize) {
        let node = &self.nodes[id];
        assert_eq!(node.at, Some(at), "the write reported where the node is");
        let view = self.mem.view(at.page());
        let cell = view.node(at.slot()).expect("a stored address names a cell");
        assert_eq!(cell.key(), node.key);
        assert_eq!(cell.feature(), node.feature);
        assert_eq!(cell.value_hash(), &node.value_hash);
        assert_eq!(cell.kv_hash(), &node.kv_hash);
        assert_eq!(self.log.read(cell.value(), at.page()), node.value);
        assert_eq!(
            cell.value().is_inline(),
            node.value.len() <= self.inline_max
        );
        // The mark of a root whose host is behind can be behind with it.
        if self.entries.get(&node.merk) != Some(&Some(at)) {
            assert_eq!(cell.is_fragment_root(), above != Some(at.page()));
        }
        *reached += 1;
        for (side, child) in Side::BOTH.into_iter().zip([node.left, node.right]) {
            match (cell.link(side), child) {
                (None, None) => {}
                (Some(link), Some(child)) => {
                    let below = &self.nodes[child];
                    assert_eq!(link.hash, &below.hash);
                    assert_eq!(
                        link.heights,
                        (self.height(below.left), self.height(below.right))
                    );
                    assert_eq!(usize::from(link.child_key_len), below.key.len());
                    assert_eq!(link.aggregate, below.aggregate);
                    self.walk(child, link.child, Some(at.page()), reached);
                }
                other => panic!("the {side} child of {at}: {other:?}"),
            }
        }
        let roots: Vec<Option<CellAddress>> = cell.hosted_roots().collect();
        assert_eq!(roots.len(), node.hosted.len());
        // No pointer of a host that is behind is followed: the element is
        // marked, not one of its Merks.
        let behind = node
            .hosted
            .iter()
            .any(|merk| self.entries.contains_key(merk));
        for (root, merk) in roots.into_iter().zip(&node.hosted) {
            if behind {
                break;
            }
            match (root, self.merks[*merk].root) {
                (None, None) => {}
                (Some(root_at), Some(root)) => self.walk(root, root_at, Some(at.page()), reached),
                other => panic!("a hosted root of {at}: {other:?}"),
            }
        }
    }

    /// The logical tree as the pages alone give it, with no address in it:
    /// every node's key, value, feature and hashes, and what hangs where.
    pub fn logical(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pending = Vec::from_iter(self.root_at);
        while let Some(at) = pending.pop() {
            let view = self.mem.view(at.page());
            let cell = view.node(at.slot()).expect("a stored address names a cell");
            let value = self.log.read(cell.value(), at.page());
            for part in [cell.key(), &value, cell.feature()] {
                out.extend_from_slice(&(part.len() as u32).to_le_bytes());
                out.extend_from_slice(part);
            }
            out.extend_from_slice(cell.value_hash());
            out.extend_from_slice(cell.kv_hash());
            for side in Side::BOTH {
                out.push(u8::from(cell.has_link(side)));
                if let Some(link) = cell.link(side) {
                    out.extend_from_slice(link.hash);
                    out.extend_from_slice(&[link.heights.0, link.heights.1, link.child_key_len]);
                    out.extend_from_slice(link.aggregate);
                    pending.push(link.child);
                }
            }
            for root in cell.hosted_roots() {
                out.push(u8::from(root.is_some()));
                pending.extend(root);
            }
        }
        out
    }

    pub fn node(&self, merk: usize, key: &[u8]) -> &Node {
        &self.nodes[self.find(merk, key).expect("the key is in the Merk")]
    }

    /// The page the node under `key` is in.
    pub fn page_of(&self, merk: usize, key: &[u8]) -> PageId {
        self.node(merk, key).at.expect("the node has a cell").page()
    }

    /// The bytes of the largest fragment that does not hold the root of
    /// the grove, with its slots.
    pub fn largest_fragment(&self) -> usize {
        let mut largest = 0;
        for &id in self.mem.frames.keys() {
            let view = self.mem.view(id);
            for root in view.nodes().filter(|node| node.is_fragment_root()) {
                if Some(root.address()) == self.root_at {
                    continue;
                }
                let (mut bytes, mut pending) = (0, vec![root]);
                while let Some(node) = pending.pop() {
                    bytes += node.cell().encoded_len() + 2;
                    let links = Side::BOTH.into_iter().filter_map(|side| node.link(side));
                    let below = links
                        .map(|link| link.child)
                        .chain(node.hosted_roots().flatten());
                    let here = below.filter(|child| child.page() == id);
                    pending.extend(here.filter_map(|child| view.node(child.slot())));
                }
                largest = largest.max(bytes);
            }
        }
        largest
    }

    /// The share of the pages' bytes that cells, slots and headers take.
    pub fn fill(&self) -> f64 {
        let header = lignin_format::tree_page::TreePage::HEADER_LEN;
        let used: usize = self
            .mem
            .frames
            .keys()
            .map(|page| self.mem.used(*page) + header)
            .sum();
        used as f64 / (self.mem.frames.len() * self.mem.size.get()) as f64
    }
}
