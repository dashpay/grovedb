//! Keys in their order, each with a value, which one version shares with
//! the version before it.
//!
//! A tree of nodes of up to [`WIDTH`] entries. A change copies the nodes
//! on the way to what it changes, where another version holds them too,
//! and nothing else. Nothing is taken out: a key that goes is put with a
//! value that says so.

use std::{ops::Bound, sync::Arc};

use super::record::Key;

/// The most entries of a node.
const WIDTH: usize = 32;

#[derive(Debug, Clone)]
enum Node<V> {
    /// Keys with their values, in the order of the keys.
    Last(Vec<(Key, V)>),
    /// Nodes, each with the least key that is looked for in it: the
    /// first with the empty key, which is no more than any other.
    Inner(Vec<(Key, Arc<Self>)>),
}

/// Which entry of an inner node a key is looked for in.
fn way<V>(below: &[(Key, Arc<Node<V>>)], key: &[u8]) -> usize {
    let past = below.partition_point(|(least, _)| least.as_slice() <= key);
    past.saturating_sub(1)
}

/// Keys in their order with a value each. A clone shares everything with
/// it, and a change leaves every clone as it was.
#[derive(Debug, Clone)]
pub struct Ordered<V> {
    root: Option<Arc<Node<V>>>,
    len: usize,
}

impl<V> Default for Ordered<V> {
    fn default() -> Self {
        Self { root: None, len: 0 }
    }
}

impl<V> Ordered<V> {
    /// How many keys are held.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether no key is held.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The value of `key`.
    pub fn get(&self, key: &[u8]) -> Option<&V> {
        let mut node = self.root.as_deref()?;
        loop {
            match node {
                Node::Inner(below) => node = &below.get(way(below, key))?.1,
                Node::Last(entries) => {
                    let found = entries.binary_search_by(|(held, _)| held.as_slice().cmp(key));
                    return found.ok().map(|at| &entries[at].1);
                }
            }
        }
    }

    /// The keys from `from` on in their order, or with `back` from `from`
    /// back, each with its value.
    pub fn range<'a>(&'a self, from: Bound<&[u8]>, back: bool) -> Walk<'a, V> {
        let mut walk = Walk {
            way: Vec::new(),
            back,
        };
        let mut node = self.root.as_deref();
        while let Some(here) = node {
            match here {
                Node::Inner(below) => {
                    let at = match (from, back) {
                        (Bound::Included(key) | Bound::Excluded(key), _) => way(below, key),
                        (Bound::Unbounded, false) => 0,
                        (Bound::Unbounded, true) => below.len().saturating_sub(1),
                    };
                    walk.way.push((here, at));
                    node = below.get(at).map(|(_, node)| &**node);
                }
                Node::Last(entries) => {
                    // Forward the place is that of the next entry, and
                    // back it is one past the next.
                    let before = |key: &[u8]| entries.partition_point(|(held, _)| **held < *key);
                    let through = |key: &[u8]| entries.partition_point(|(held, _)| **held <= *key);
                    let at = match (from, back) {
                        (Bound::Unbounded, false) => 0,
                        (Bound::Unbounded, true) => entries.len(),
                        (Bound::Included(key), false) | (Bound::Excluded(key), true) => before(key),
                        (Bound::Excluded(key), false) | (Bound::Included(key), true) => {
                            through(key)
                        }
                    };
                    walk.way.push((here, at));
                    node = None;
                }
            }
        }
        walk
    }
}

/// A walk over the keys of an [`Ordered`], one way.
#[derive(Debug)]
pub struct Walk<'a, V> {
    /// The nodes from the root to the one the walk is in, each with a
    /// place in it.
    way: Vec<(&'a Node<V>, usize)>,
    back: bool,
}

impl<'a, V> Walk<'a, V> {
    /// Goes down from `node` to its first entry, or with the walk going
    /// back to its last.
    fn down(&mut self, mut node: &'a Node<V>) {
        loop {
            match node {
                Node::Inner(below) => {
                    let at = match self.back {
                        true => below.len().saturating_sub(1),
                        false => 0,
                    };
                    self.way.push((node, at));
                    match below.get(at) {
                        Some((_, next)) => node = next,
                        None => return,
                    }
                }
                Node::Last(entries) => {
                    let at = match self.back {
                        true => entries.len(),
                        false => 0,
                    };
                    self.way.push((node, at));
                    return;
                }
            }
        }
    }
}

impl<'a, V> Iterator for Walk<'a, V> {
    type Item = (&'a [u8], &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let back = self.back;
            let (node, at) = self.way.last_mut()?;
            match *node {
                Node::Last(entries) => {
                    let found = match back {
                        false => entries.get(*at).inspect(|_| *at += 1),
                        true => {
                            let before = at.checked_sub(1);
                            before.and_then(|before| {
                                *at = before;
                                entries.get(before)
                            })
                        }
                    };
                    if let Some((key, value)) = found {
                        return Some((key.as_slice(), value));
                    }
                    self.way.pop();
                }
                Node::Inner(below) => {
                    // The node below is walked through: the next one,
                    // or the node above.
                    let next = match back {
                        false => Some(*at + 1).filter(|next| *next < below.len()),
                        true => at.checked_sub(1),
                    };
                    match next {
                        Some(next) => {
                            *at = next;
                            let below: &'a Node<V> = &below[next].1;
                            self.down(below);
                        }
                        None => {
                            self.way.pop();
                        }
                    }
                }
            }
        }
    }
}

impl<V: Clone> Ordered<V> {
    /// Puts `value` as the value of `key` and gives back what the key
    /// had. A node on the way that a clone holds too is copied first.
    pub fn insert(&mut self, key: &[u8], value: V) -> Option<V> {
        /// What a put gives back: the value before, and where the node
        /// had to be split its second half with the least key of that.
        type Put<V> = (Option<V>, Option<(Key, Arc<Node<V>>)>);

        fn put<V: Clone>(node: &mut Arc<Node<V>>, key: &[u8], value: V) -> Put<V> {
            match Arc::make_mut(node) {
                Node::Inner(below) => {
                    let at = way(below, key);
                    let (before, split) = put(&mut below[at].1, key, value);
                    if let Some(split) = split {
                        below.insert(at + 1, split);
                    }
                    let split = (below.len() > WIDTH).then(|| {
                        let second = below.split_off(below.len() / 2);
                        (second[0].0.clone(), Arc::new(Node::Inner(second)))
                    });
                    (before, split)
                }
                Node::Last(entries) => {
                    match entries.binary_search_by(|(held, _)| held.as_slice().cmp(key)) {
                        Ok(at) => (Some(std::mem::replace(&mut entries[at].1, value)), None),
                        Err(at) => {
                            entries.insert(at, (Key::new(key), value));
                            let split = (entries.len() > WIDTH).then(|| {
                                let second = entries.split_off(entries.len() / 2);
                                (second[0].0.clone(), Arc::new(Node::Last(second)))
                            });
                            (None, split)
                        }
                    }
                }
            }
        }
        let root = (self.root).get_or_insert_with(|| Arc::new(Node::Last(Vec::new())));
        let (before, split) = put(root, key, value);
        if let Some(split) = split {
            let first = (Key::new(&[]), Arc::clone(root));
            *root = Arc::new(Node::Inner(vec![first, split]));
        }
        if before.is_none() {
            self.len += 1;
        }
        before
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn keys(seed: u64, count: usize) -> impl Iterator<Item = (Vec<u8>, u64)> {
        let mut state = seed | 1;
        (0..count).map(move |_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let len = (state % 5) as usize + 1;
            let key = state.to_be_bytes()[..len].to_vec();
            (key, state)
        })
    }

    fn bounds(key: &[u8]) -> [Bound<&[u8]>; 3] {
        [Bound::Unbounded, Bound::Included(key), Bound::Excluded(key)]
    }

    #[test]
    fn it_answers_and_walks_as_a_map_in_order_does() {
        let mut ordered = Ordered::default();
        let mut model: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
        for (key, value) in keys(5, 4000) {
            assert_eq!(ordered.insert(&key, value), model.insert(key, value));
            assert_eq!(ordered.len(), model.len());
        }
        for (key, value) in &model {
            assert_eq!(ordered.get(key), Some(value));
        }
        for (key, _) in keys(9, 300) {
            assert_eq!(ordered.get(&key), model.get(&key));
            for from in bounds(&key) {
                let wanted: Vec<_> = match from {
                    Bound::Unbounded => model.iter().collect(),
                    from => model.range::<[u8], _>((from, Bound::Unbounded)).collect(),
                };
                let got: Vec<_> = ordered.range(from, false).collect();
                let wanted: Vec<_> = wanted.into_iter().map(|(k, v)| (k.as_slice(), v)).collect();
                assert_eq!(got.len(), wanted.len(), "forward from {from:?}");
                assert!(got == wanted, "forward from {from:?}");
                let wanted: Vec<_> = match from {
                    Bound::Unbounded => model.iter().rev().collect(),
                    from => (model.range::<[u8], _>((Bound::Unbounded, from)).rev()).collect(),
                };
                let got: Vec<_> = ordered.range(from, true).collect();
                let wanted: Vec<_> = wanted.into_iter().map(|(k, v)| (k.as_slice(), v)).collect();
                assert!(got == wanted, "back from {from:?}");
            }
        }
    }

    #[test]
    fn a_clone_keeps_what_it_had() {
        let mut first = Ordered::default();
        for (key, value) in keys(3, 2000) {
            first.insert(&key, value);
        }
        let kept = first.clone();
        let before: Vec<(Vec<u8>, u64)> = (kept.range(Bound::Unbounded, false))
            .map(|(key, value)| (key.to_vec(), *value))
            .collect();
        for (key, value) in keys(17, 500) {
            first.insert(&key, value ^ 1);
        }
        first.insert(&before[7].0, 0);
        let after: Vec<(Vec<u8>, u64)> = (kept.range(Bound::Unbounded, false))
            .map(|(key, value)| (key.to_vec(), *value))
            .collect();
        assert_eq!(after, before);
        assert_eq!(first.get(&before[7].0), Some(&0));
        assert_ne!(kept.get(&before[7].0), Some(&0));
    }

    #[test]
    fn an_empty_one_walks_over_nothing() {
        let ordered: Ordered<u8> = Ordered::default();
        assert_eq!(ordered.get(b"a"), None);
        assert_eq!(ordered.range(Bound::Unbounded, false).count(), 0);
        assert_eq!(ordered.range(Bound::Included(b"a"), true).count(), 0);
    }
}
