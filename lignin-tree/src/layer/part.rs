//! A part of the layer, a group, and the groups of one version.

use std::{collections::BTreeMap, ops::Bound, sync::Arc};

use super::{
    ids::{Generation, IdMap, Identity},
    ordered::Ordered,
    record::{Entry, Key},
    shared::Shared,
};

/// One bit for each page: whether a group holds a record of a node whose
/// record lies in the page. A reader that walks pages and asks for no
/// hash looks into the group only where the bit of the page it reads is
/// set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bits {
    words: Vec<u64>,
}

impl Bits {
    /// Whether the bit of `page` is set.
    #[inline]
    pub fn get(&self, page: u32) -> bool {
        let word = self.words.get((page >> 6) as usize).copied().unwrap_or(0);
        word & (1 << (page & 63)) != 0
    }

    /// Sets the bit of `page`.
    pub fn set(&mut self, page: u32) {
        let word = (page >> 6) as usize;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1 << (page & 63);
    }
}

/// The entries of a transaction: the records and the hashes, each by
/// identity, and for each Merk its changed nodes in the order of their
/// keys.
///
/// A node is among the records or among the hashes, never both. An entry
/// among the hashes is of a node whose record is its page's but for its
/// hashes; where such a node gets a record, the entry among the hashes
/// goes.
#[derive(Debug, Clone, Default)]
pub struct Part {
    records: IdMap<Entry>,
    hashes: IdMap<Entry>,
    keys: BTreeMap<(Generation, Key), Option<Identity>>,
}

impl Part {
    /// Whether the part holds nothing.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.hashes.is_empty() && self.keys.is_empty()
    }

    /// How many nodes the part holds an entry of.
    pub fn len(&self) -> usize {
        self.records.len() + self.hashes.len()
    }

    /// What the part holds of the node `identity`: its record, its record
    /// as one that differs in hashes alone, or that it is gone.
    #[inline]
    pub fn get(&self, identity: Identity) -> Option<&Entry> {
        match self.records.get(&identity) {
            Some(entry) => Some(entry),
            None => self.hashes.get(&identity),
        }
    }

    /// What the part holds of the node `identity` for a reader that asks
    /// for no hash: its record, or that it is gone.
    #[inline]
    pub fn record(&self, identity: Identity) -> Option<&Entry> {
        self.records.get(&identity)
    }

    /// Puts `entry` as what the part holds of `identity`, and gives back
    /// what it held. An entry among the hashes of a node that the part
    /// holds a record of is put as its record: the node's record differs
    /// from its page's in more than hashes still.
    pub fn put(&mut self, identity: Identity, entry: Entry) -> Option<Entry> {
        let entry = match entry {
            Entry::Hashes(record) if self.records.contains_key(&identity) => Entry::Record(record),
            entry => entry,
        };
        if entry.is_hashes() {
            return self.hashes.insert(identity, entry);
        }
        let before = self.records.insert(identity, entry);
        match before {
            Some(before) => Some(before),
            None if self.hashes.is_empty() => None,
            None => self.hashes.remove(&identity),
        }
    }

    /// Takes back what a [`Self::put`] did: the part holds `before` of
    /// `identity` again, or nothing.
    pub fn put_back(&mut self, identity: Identity, before: Option<Entry>) {
        self.records.remove(&identity);
        self.hashes.remove(&identity);
        match before {
            Some(entry) if entry.is_hashes() => {
                self.hashes.insert(identity, entry);
            }
            Some(entry) => {
                self.records.insert(identity, entry);
            }
            None => {}
        }
    }

    /// Notes that the node under `key` of the Merk `merk` is now the node
    /// `identity`, which a reader of rows does not take from a page, or
    /// with `None` that the key has no node. Gives back what was noted
    /// before.
    ///
    /// A reader of rows takes a node's key, its value and the length of
    /// Merk's record of it from the pages, with no look at the node's
    /// record in the layer. A node is noted where one of the three is not
    /// its page's: a node that is made, one whose value is not its
    /// page's, and one whose record is of another length with its value
    /// kept ([`super::Record::other_length`]), which is where a child is
    /// gained, lost or another. A node that states what its element hosts
    /// is noted too.
    pub fn note(
        &mut self,
        merk: Generation,
        key: &[u8],
        identity: Option<Identity>,
    ) -> Option<Option<Identity>> {
        self.keys.insert((merk, Key::new(key)), identity)
    }

    /// Takes back what a [`Self::note`] did.
    pub fn note_back(&mut self, merk: Generation, key: &[u8], before: Option<Option<Identity>>) {
        match before {
            Some(before) => {
                self.keys.insert((merk, Key::new(key)), before);
            }
            None => {
                self.keys.remove(&(merk, Key::new(key)));
            }
        }
    }

    /// What is noted of `key` in the Merk `merk`: `Some(None)` where the
    /// key has no node.
    pub fn noted(&self, merk: Generation, key: &[u8]) -> Option<Option<Identity>> {
        self.keys.get(&(merk, Key::new(key))).copied()
    }

    /// Notes under the Merk `to` everything that is noted under the Merk
    /// `from`, and nothing under `from` any more: the changed nodes of
    /// one Merk become changed nodes of the other.
    pub fn renote(&mut self, from: Generation, to: Generation) {
        let first = (from, Key::new(&[]));
        let of_merk = (self.keys.range(first..)).take_while(|((merk, _), _)| *merk == from);
        let moved: Vec<(Key, Option<Identity>)> = of_merk
            .map(|((_, key), identity)| (key.clone(), *identity))
            .collect();
        for (key, identity) in moved {
            self.keys.remove(&(from, key.clone()));
            self.keys.insert((to, key), identity);
        }
    }

    /// The changed nodes of the Merk `merk` from `from` on, in the order
    /// of their keys, or with `back` from `from` back.
    pub fn changed<'a>(
        &'a self,
        merk: Generation,
        from: Bound<&[u8]>,
        back: bool,
    ) -> impl Iterator<Item = (&'a [u8], Option<Identity>)> + 'a {
        let first = Bound::Included((merk, Key::new(&[])));
        let past = match Generation::new(merk.get() + 1) {
            Some(next) => Bound::Excluded((next, Key::new(&[]))),
            None => Bound::Unbounded,
        };
        let range = match (back, from) {
            (_, Bound::Unbounded) => (first, past),
            (false, Bound::Included(key)) => (Bound::Included((merk, Key::new(key))), past),
            (false, Bound::Excluded(key)) => (Bound::Excluded((merk, Key::new(key))), past),
            (true, Bound::Included(key)) => (first, Bound::Included((merk, Key::new(key)))),
            (true, Bound::Excluded(key)) => (first, Bound::Excluded((merk, Key::new(key)))),
        };
        let within = self.keys.range(range);
        let shown = |((_, key), identity): (&'a (Generation, Key), &'a Option<Identity>)| {
            (key.as_slice(), *identity)
        };
        let forward = (!back).then(|| within.clone().map(shown));
        let backward = back.then(|| within.rev().map(shown));
        (forward.into_iter().flatten()).chain(backward.into_iter().flatten())
    }

    /// Every entry of the part, in no order.
    pub fn entries(&self) -> impl Iterator<Item = (Identity, &Entry)> + '_ {
        let all = self.records.iter().chain(self.hashes.iter());
        all.map(|(identity, entry)| (*identity, entry))
    }

    /// Every note of the part, in the order of the Merks and their keys.
    pub fn notes(&self) -> impl Iterator<Item = (Generation, &[u8], Option<Identity>)> + '_ {
        (self.keys.iter()).map(|((merk, key), identity)| (*merk, key.as_slice(), *identity))
    }
}

/// The entries of the commits of a group, as one version has them: the
/// records and the hashes, each by identity, the bit of each page that
/// held the record of a node when its entry was laid, and for each Merk
/// its changed nodes in the order of their keys.
///
/// A bit may be set for a page of which the group holds no record: that
/// costs a reader one lookup. A record of the group whose page has no
/// bit is what must not be, so whoever gives the records of a group
/// other places makes its bits anew.
///
/// Nothing changes a group. A later version of it is a group of its own
/// that shares with this one everything the commits between them did not
/// write ([`Self::with`]), so a commit costs by what it wrote and not by
/// what the group holds.
///
/// A node that got a record after it was among the hashes is in both
/// maps, and its record is the one that is read: the hashes are asked
/// only where no record answers.
#[derive(Debug, Clone, Default)]
pub struct Group {
    records: Shared<Entry>,
    hashes: Shared<Entry>,
    bits: Arc<Bits>,
    /// The changed nodes of each Merk, by its generation.
    keys: Shared<Ordered<Option<Identity>>>,
}

/// The identity a generation is looked for under.
fn of_merk(merk: Generation) -> Option<Identity> {
    Identity::new(merk.get())
}

/// The page in which the record of the node of `entry` lies, as the
/// entry has its place: none for a node that has no record in a page.
fn page_of(entry: &Entry) -> Option<u32> {
    let place = match entry {
        Entry::Record(record) | Entry::Hashes(record) => record.cell,
        Entry::Removed(gone) => gone.1,
    };
    place.map(|place| place.page().get())
}

impl Group {
    /// Whether the group holds nothing.
    pub const fn is_empty(&self) -> bool {
        self.records.is_empty() && self.hashes.is_empty() && self.keys.is_empty()
    }

    /// Every node that the group holds an entry of, in no order. One
    /// that got a record after it was among the hashes is seen twice.
    pub fn each(&self, seen: &mut dyn FnMut(Identity)) {
        self.records.each(&mut |identity, _| seen(identity));
        self.hashes.each(&mut |identity, _| seen(identity));
    }

    /// What the group holds of the node `identity`: its record, its
    /// record as one that differs in hashes alone, or that it is gone.
    #[inline]
    pub fn get(&self, identity: Identity) -> Option<&Entry> {
        match self.records.get(identity) {
            Some(entry) => Some(entry),
            None => self.hashes.get(identity),
        }
    }

    /// What the group holds of the node `identity` for a reader that asks
    /// for no hash: its record, or that it is gone.
    #[inline]
    pub fn record(&self, identity: Identity) -> Option<&Entry> {
        self.records.get(identity)
    }

    /// Whether the group may hold a record of a node whose record lies
    /// in the page `page`: a reader that has that page in hand and asks
    /// for no hash looks into the group only then.
    #[inline]
    pub fn holds_in(&self, page: u32) -> bool {
        self.bits.get(page)
    }

    /// What is noted of `key` in the Merk `merk`: `Some(None)` where the
    /// key has no node.
    pub fn noted(&self, merk: Generation, key: &[u8]) -> Option<Option<Identity>> {
        self.keys.get(of_merk(merk)?)?.get(key).copied()
    }

    /// The changed nodes of the Merk `merk` from `from` on, in the order
    /// of their keys, or with `back` from `from` back.
    pub fn changed<'a>(
        &'a self,
        merk: Generation,
        from: Bound<&[u8]>,
        back: bool,
    ) -> impl Iterator<Item = (&'a [u8], Option<Identity>)> + 'a {
        let keys = of_merk(merk).and_then(|merk| self.keys.get(merk));
        let walk = keys.map(|keys| keys.range(from, back));
        walk.into_iter()
            .flatten()
            .map(|(key, identity)| (key, *identity))
    }

    /// Lays `part` over this group: each entry and note of the part
    /// stands for what the group held of the same node or key, and is
    /// moved into the group. Where a clone of this group is held, what
    /// the part writes is copied on the way to it and the clone keeps
    /// what it had; where none is, the group is changed where it is.
    pub fn lay(&mut self, part: Part) {
        let Part {
            records,
            hashes,
            keys,
            ..
        } = part;
        for (identity, entry) in records {
            if let Some(page) = page_of(&entry)
                && !self.bits.get(page)
            {
                Arc::make_mut(&mut self.bits).set(page);
            }
            self.records.insert(identity, entry);
        }
        for (identity, entry) in hashes {
            // An entry among the hashes of a node that has a record is
            // put as its record: the node's record differs from its
            // page's in more than hashes still.
            let has_record = self.records.get(identity).is_some();
            match (has_record, entry) {
                (true, Entry::Hashes(record)) => {
                    self.records.insert(identity, Entry::Record(record));
                }
                (_, entry) => {
                    self.hashes.insert(identity, entry);
                }
            }
        }
        // The notes come Merk by Merk.
        let mut notes = keys.into_iter().peekable();
        while let Some(((generation, _), _)) = notes.peek() {
            let generation = *generation;
            let mut of_this = || notes.next_if(|((other, _), _)| *other == generation);
            let Some(merk) = of_merk(generation) else {
                while of_this().is_some() {}
                continue;
            };
            let noted = self.keys.slot(merk, Ordered::default);
            while let Some(((_, key), identity)) = of_this() {
                noted.insert(&key, identity);
            }
        }
    }

    /// This group with `part` laid over it ([`Self::lay`]), and this
    /// group as it was.
    pub fn with(&self, part: Part) -> Self {
        let mut group = self.clone();
        group.lay(part);
        group
    }
}

/// The groups that one version is read through, the newest first.
///
/// A commit lays its part over the newest group. A group ends where
/// whoever makes pages of it says so, and the groups before it are then
/// given up one by one: until then a version is read through all that are
/// outstanding.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    groups: Vec<Group>,
}

impl Layers {
    /// The groups, the newest first.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// Lays `part` over the newest group ([`Group::lay`]): these layers
    /// are then what the version after is read through. It costs by what
    /// the part holds.
    pub fn lay(&mut self, part: Part) {
        if self.groups.is_empty() {
            self.groups.push(Group::default());
        }
        self.groups[0].lay(part);
    }

    /// These layers with `part` laid over their newest group, and these
    /// layers as they were.
    pub fn with(&self, part: Part) -> Self {
        let mut layers = self.clone();
        layers.lay(part);
        layers
    }

    /// These layers with their newest group ended: the next commit begins
    /// a group.
    pub fn ended(&self) -> Self {
        let mut groups = Vec::with_capacity(self.groups.len() + 1);
        groups.push(Group::default());
        groups.extend(self.groups.iter().cloned());
        Self { groups }
    }

    /// What the newest group that holds the node `identity` holds of it.
    #[inline]
    pub fn get(&self, identity: Identity) -> Option<&Entry> {
        self.groups.iter().find_map(|group| group.get(identity))
    }

    /// As [`Self::get`], for a reader that asks for no hash.
    #[inline]
    pub fn record(&self, identity: Identity) -> Option<&Entry> {
        self.groups.iter().find_map(|group| group.record(identity))
    }

    /// What the newest group that notes `key` of the Merk `merk` notes.
    pub fn noted(&self, merk: Generation, key: &[u8]) -> Option<Option<Identity>> {
        self.groups.iter().find_map(|group| group.noted(merk, key))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::layer::record::{Brought, Hosts, Record, Small, Value};

    fn identity(raw: u64) -> Identity {
        Identity::new(raw).unwrap()
    }

    fn record(key: &[u8], hash: u8) -> Arc<Record> {
        Arc::new(Record {
            key: Key::new(key),
            feature: Small::new(&[0]),
            value_hash: [hash; 32],
            kv_hash: [hash; 32],
            left: None,
            right: None,
            value: Value::Cell,
            value_len: 3,
            cell: None,
            brought: Brought::default(),
            hosts: Hosts::Cell,
            changed: Default::default(),
            other_length: false,
            spare: Default::default(),
        })
    }

    #[test]
    fn a_node_is_among_the_records_or_among_the_hashes() {
        let mut part = Part::default();
        let node = identity((5 << 16) | 1);
        assert_eq!(part.put(node, Entry::Hashes(record(b"a", 1))), None);
        assert_eq!(part.record(node), None, "no bit is set for hashes");
        assert!(part.get(node).is_some_and(Entry::is_hashes));
        let before = part.put(node, Entry::Record(record(b"a", 2)));
        assert!(before.as_ref().is_some_and(Entry::is_hashes));
        assert_eq!(part.len(), 1);
        assert!(part.record(node).is_some());
        part.put_back(node, before);
        assert!(part.get(node).is_some_and(Entry::is_hashes));
        assert_eq!(part.record(node), None);
        part.put_back(node, None);
        assert!(part.is_empty());
    }

    #[test]
    fn the_changed_nodes_of_a_merk_come_in_the_order_of_their_keys() {
        let (one, two) = (Generation::new(1).unwrap(), Generation::new(2).unwrap());
        let mut part = Part::default();
        for (merk, key, raw) in [(one, "b", 2), (two, "a", 9), (one, "a", 1), (one, "d", 4)] {
            assert_eq!(part.note(merk, key.as_bytes(), Some(identity(raw))), None);
        }
        assert_eq!(part.note(one, b"c", None), None);
        let keys = |from: Bound<&[u8]>, back| -> Vec<Vec<u8>> {
            (part.changed(one, from, back).map(|(key, _)| key.to_vec())).collect()
        };
        assert_eq!(keys(Bound::Unbounded, false), [b"a", b"b", b"c", b"d"]);
        assert_eq!(keys(Bound::Included(b"b"), false), [b"b", b"c", b"d"]);
        assert_eq!(keys(Bound::Excluded(b"b"), false), [b"c", b"d"]);
        assert_eq!(keys(Bound::Included(b"c"), true), [b"c", b"b", b"a"]);
        assert_eq!(keys(Bound::Unbounded, true), [b"d", b"c", b"b", b"a"]);
        assert_eq!(part.noted(one, b"c"), Some(None));
        assert_eq!(part.noted(two, b"c"), None);
        part.note_back(one, b"c", None);
        assert_eq!(part.noted(one, b"c"), None);
    }

    #[test]
    fn a_part_laid_over_a_group_answers_before_it_and_leaves_the_group_as_it_was() {
        let node = identity((1 << 16) | 1);
        let other = identity((1 << 16) | 2);
        let merk = Generation::new(1).unwrap();
        let mut old = Part::default();
        old.put(node, Entry::Record(record(b"a", 1)));
        old.put(other, Entry::Hashes(record(b"b", 1)));
        old.note(merk, b"a", Some(node));
        old.note(merk, b"c", Some(other));
        let mut new = Part::default();
        new.put(node, Entry::Hashes(record(b"a", 2)));
        new.note(merk, b"a", None);
        let first = Layers::default().with(old.clone());
        let second = first.with(new);
        assert_eq!(second.groups().len(), 1, "a commit begins no group");
        assert_eq!(
            second.get(node).unwrap().record().unwrap().value_hash,
            [2; 32]
        );
        assert!(second.get(other).is_some());
        assert_eq!(second.noted(merk, b"a"), Some(None));
        assert_eq!(second.noted(merk, b"c"), Some(Some(other)));
        // The node had a record, so what was laid over it is its record:
        // a reader that asks for no hash still finds it.
        assert!(!second.get(node).unwrap().is_hashes());
        assert!(second.record(node).is_some());
        assert!(second.record(other).is_none());
        // The version before reads what it read.
        assert_eq!(
            first.get(node).unwrap().record().unwrap().value_hash,
            [1; 32]
        );
        assert_eq!(first.noted(merk, b"a"), Some(Some(node)));
        let changed = |layers: &Layers| -> Vec<(Vec<u8>, Option<Identity>)> {
            let changed = layers.groups()[0].changed(merk, Bound::Unbounded, false);
            changed
                .map(|(key, identity)| (key.to_vec(), identity))
                .collect()
        };
        assert_eq!(
            changed(&second),
            [(b"a".to_vec(), None), (b"c".to_vec(), Some(other))]
        );
        assert_eq!(changed(&first).len(), 2);
        // A group that is ended is read after the one that is begun.
        let third = second.ended().with(old);
        assert_eq!(third.groups().len(), 2);
        assert_eq!(
            third.get(node).unwrap().record().unwrap().value_hash,
            [1; 32]
        );
        assert_eq!(third.noted(merk, b"a"), Some(Some(node)));
    }
}
