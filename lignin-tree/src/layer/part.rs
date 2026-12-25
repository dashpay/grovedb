//! A part of the layer, a group, and the groups of one version.

use std::{collections::BTreeMap, ops::Bound, sync::Arc};

use super::{
    ids::{page_of, Generation, IdMap, Identity},
    record::{Entry, Key},
};

/// One bit for each page: whether a part holds a record of a node of the
/// page. A reader that asks for no hash looks into the part only where
/// the bit of the node's page is set.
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

    /// Sets every bit that `other` has set.
    pub fn take_in(&mut self, other: &Self) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (word, more) in self.words.iter_mut().zip(&other.words) {
            *word |= more;
        }
    }
}

/// The entries of a transaction, or of the commits of a group: the
/// records and the hashes, each by identity, the bit of each page, and
/// for each Merk its changed nodes in the order of their keys.
///
/// A node is among the records or among the hashes, never both. An entry
/// among the hashes is of a node whose record is its page's but for its
/// hashes; where such a node gets a record, the entry among the hashes
/// goes. A bit may be set for a page of which the part holds no record:
/// that costs a reader one lookup, and an unset bit over a record is
/// what must not be.
#[derive(Debug, Clone, Default)]
pub struct Part {
    records: IdMap<Entry>,
    hashes: IdMap<Entry>,
    bits: Bits,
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
        if self.bits.get(page_of(identity))
            && let Some(entry) = self.records.get(&identity)
        {
            return Some(entry);
        }
        self.hashes.get(&identity)
    }

    /// What the part holds of the node `identity` for a reader that asks
    /// for no hash: its record, or that it is gone.
    #[inline]
    pub fn record(&self, identity: Identity) -> Option<&Entry> {
        match self.bits.get(page_of(identity)) {
            true => self.records.get(&identity),
            false => None,
        }
    }

    /// Puts `entry` as what the part holds of `identity`, and gives back
    /// what it held. An entry among the hashes of a node that the part
    /// holds a record of is put as its record: the node's record differs
    /// from its page's in more than hashes still.
    pub fn put(&mut self, identity: Identity, entry: Entry) -> Option<Entry> {
        let entry = match entry {
            Entry::Hashes(record)
                if self.bits.get(page_of(identity)) && self.records.contains_key(&identity) =>
            {
                Entry::Record(record)
            }
            entry => entry,
        };
        if entry.is_hashes() {
            return self.hashes.insert(identity, entry);
        }
        self.bits.set(page_of(identity));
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
    /// `identity`, whose value is not its page's, or with `None` that the
    /// key has no node. Gives back what was noted before.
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

    /// Lays `newer` over this part: each entry and note of it stands for
    /// what this part held of the same node or key.
    pub fn lay_over(&mut self, newer: &Self) {
        for (identity, entry) in newer.entries() {
            self.put(identity, entry.clone());
        }
        self.bits.take_in(&newer.bits);
        for (merk, key, identity) in newer.notes() {
            self.note(merk, key, identity);
        }
    }
}

/// The entries of one commit or of several, which nothing changes.
pub type Group = Arc<Part>;

/// The groups that one version is read through, the newest first.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    groups: Vec<Group>,
}

impl Layers {
    /// The groups, the newest first.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// These layers with `newest` before them.
    pub fn with(&self, newest: Group) -> Self {
        let mut groups = Vec::with_capacity(self.groups.len() + 1);
        groups.push(newest);
        groups.extend(self.groups.iter().cloned());
        Self { groups }
    }

    /// These layers with the `newest` first groups made one, where there
    /// are more than one of them.
    pub fn folded(&self, newest: usize) -> Self {
        let newest = newest.min(self.groups.len());
        if newest < 2 {
            return self.clone();
        }
        let mut one = Part::clone(&self.groups[newest - 1]);
        for group in self.groups[..newest - 1].iter().rev() {
            one.lay_over(group);
        }
        let mut groups = Vec::with_capacity(self.groups.len() + 1 - newest);
        groups.push(Arc::new(one));
        groups.extend(self.groups[newest..].iter().cloned());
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
    use crate::layer::record::{Brought, Record, Small, Value};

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
    fn the_newest_group_answers_and_folded_groups_answer_the_same() {
        let node = identity((1 << 16) | 1);
        let other = identity((1 << 16) | 2);
        let merk = Generation::new(1).unwrap();
        let mut old = Part::default();
        old.put(node, Entry::Record(record(b"a", 1)));
        old.put(other, Entry::Hashes(record(b"b", 1)));
        old.note(merk, b"a", Some(node));
        let mut new = Part::default();
        new.put(node, Entry::Hashes(record(b"a", 2)));
        new.note(merk, b"a", None);
        let layers = Layers::default().with(Arc::new(old)).with(Arc::new(new));
        let folded = layers.folded(2);
        assert_eq!(folded.groups().len(), 1);
        for layers in [&layers, &folded] {
            assert_eq!(
                layers.get(node).unwrap().record().unwrap().value_hash,
                [2; 32]
            );
            assert!(layers.get(other).is_some());
            assert_eq!(layers.noted(merk, b"a"), Some(None));
        }
        // The node had a record, so what was laid over it is its record:
        // a reader that asks for no hash still finds it.
        assert!(!folded.get(node).unwrap().is_hashes());
        assert!(folded.record(node).is_some());
        assert!(folded.record(other).is_none());
    }
}
