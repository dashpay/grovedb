//! A map by identity that one version shares with the version before it.
//!
//! The map is a tree over the bits of an identity, six at a level. A
//! change copies the nodes on the way to what it changes, where another
//! version holds them too, and nothing else: what a version adds to the
//! map costs by what it adds, however much the map holds.

use std::sync::Arc;

use super::ids::Identity;

/// The bits of an identity that one level of the tree is asked by.
const BITS: u32 = 6;
/// The levels: seven of six bits are 42, and an identity has 40.
const LEVELS: u32 = 7;
const MASK: u64 = (1 << BITS) - 1;
/// The shift of the level at the root.
const TOP: u32 = BITS * (LEVELS - 1);

/// A node of the tree: what is below it by the six bits of its level, in
/// the order of those bits, with a bit set in `map` for each that is
/// there. The level of a node is known from the way to it: the last level
/// holds values.
#[derive(Debug, Clone)]
enum Node<V> {
    Inner { map: u64, below: Vec<Arc<Self>> },
    Last { map: u64, values: Vec<V> },
}

impl<V> Node<V> {
    const fn empty(shift: u32) -> Self {
        match shift {
            0 => Self::Last {
                map: 0,
                values: Vec::new(),
            },
            _ => Self::Inner {
                map: 0,
                below: Vec::new(),
            },
        }
    }
}

/// The bit of `key` at the level of `shift`, and how many of `map` come
/// before it.
#[inline]
const fn place(map: u64, key: u64, shift: u32) -> (u64, usize) {
    let bit = 1u64 << ((key >> shift) & MASK);
    (bit, (map & (bit - 1)).count_ones() as usize)
}

/// A map by identity whose clone shares everything with it, and whose
/// changes leave every clone as it was.
#[derive(Debug, Clone)]
pub struct Shared<V> {
    root: Option<Arc<Node<V>>>,
    len: usize,
}

impl<V> Default for Shared<V> {
    fn default() -> Self {
        Self { root: None, len: 0 }
    }
}

impl<V> Shared<V> {
    /// How many identities the map holds a value of.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the map holds nothing.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The value of `identity`.
    #[inline]
    pub fn get(&self, identity: Identity) -> Option<&V> {
        let key = identity.get();
        let mut node = self.root.as_deref()?;
        let mut shift = TOP;
        loop {
            match node {
                Node::Inner { map, below } => {
                    let (bit, at) = place(*map, key, shift);
                    if map & bit == 0 {
                        return None;
                    }
                    node = below.get(at)?;
                    shift = shift.checked_sub(BITS)?;
                }
                Node::Last { map, values } => {
                    let (bit, at) = place(*map, key, shift);
                    return match map & bit {
                        0 => None,
                        _ => values.get(at),
                    };
                }
            }
        }
    }

    /// Calls `seen` with every identity and its value, in the order of
    /// the identities.
    pub fn each(&self, seen: &mut dyn FnMut(Identity, &V)) {
        fn walk<V>(node: &Node<V>, above: u64, seen: &mut dyn FnMut(Identity, &V)) {
            match node {
                Node::Inner { map, below } => {
                    let bits = (0..64).filter(|bit| map & (1u64 << bit) != 0);
                    for (bit, node) in bits.zip(below) {
                        walk(node, (above << BITS) | bit, seen);
                    }
                }
                Node::Last { map, values } => {
                    let bits = (0..64).filter(|bit| map & (1u64 << bit) != 0);
                    for (bit, value) in bits.zip(values) {
                        if let Some(identity) = Identity::new((above << BITS) | bit) {
                            seen(identity, value);
                        }
                    }
                }
            }
        }
        if let Some(root) = &self.root {
            walk(root, 0, seen);
        }
    }
}

impl<V: Clone> Shared<V> {
    /// Puts `value` as the value of `identity` and gives back what the
    /// map held. A node on the way that a clone of the map holds too is
    /// copied first, so the clone keeps what it had.
    pub fn insert(&mut self, identity: Identity, value: V) -> Option<V> {
        fn put<V: Clone>(node: &mut Arc<Node<V>>, key: u64, shift: u32, value: V) -> Option<V> {
            match Arc::make_mut(node) {
                Node::Inner { map, below } => {
                    let (bit, at) = place(*map, key, shift);
                    let next = shift.saturating_sub(BITS);
                    if *map & bit == 0 {
                        below.insert(at, Arc::new(Node::empty(next)));
                        *map |= bit;
                    }
                    put(&mut below[at], key, next, value)
                }
                Node::Last { map, values } => {
                    let (bit, at) = place(*map, key, shift);
                    match *map & bit {
                        0 => {
                            values.insert(at, value);
                            *map |= bit;
                            None
                        }
                        _ => Some(std::mem::replace(&mut values[at], value)),
                    }
                }
            }
        }
        let root = (self.root).get_or_insert_with(|| Arc::new(Node::empty(TOP)));
        let before = put(root, identity.get(), TOP, value);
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

    fn identity(raw: u64) -> Identity {
        Identity::new(raw).unwrap()
    }

    /// Identities as a store has them: cells of pages, slot by slot, and
    /// identities in a row from a counter above the pages.
    fn identities(seed: u64, count: u64) -> impl Iterator<Item = (Identity, u64)> {
        let mut state = seed | 1;
        (0..count).map(move |at| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let raw = match state % 3 {
                0 => (1 << 39) | (1 << 16) | (at + 1),
                _ => (((state >> 8) % 3000 + 1) << 16) | ((state >> 40) % 300 + 1),
            };
            (identity(raw), state)
        })
    }

    #[test]
    fn a_map_answers_as_a_map_by_identity_does() {
        let mut shared = Shared::default();
        let mut model = BTreeMap::new();
        for (identity, value) in identities(7, 5000) {
            assert_eq!(
                shared.insert(identity, value),
                model.insert(identity, value)
            );
            assert_eq!(shared.len(), model.len());
        }
        for (identity, value) in &model {
            assert_eq!(shared.get(*identity), Some(value));
        }
        for (identity, _) in identities(11, 2000) {
            assert_eq!(shared.get(identity), model.get(&identity));
        }
        let mut seen = Vec::new();
        shared.each(&mut |identity, value| seen.push((identity, *value)));
        let model: Vec<_> = model.into_iter().collect();
        assert_eq!(seen, model, "every identity once, in their order");
    }

    #[test]
    fn a_clone_keeps_what_it_had_and_shares_what_is_not_changed() {
        let mut first = Shared::default();
        for (identity, value) in identities(3, 3000) {
            first.insert(identity, value);
        }
        let kept = first.clone();
        let before: Vec<_> = identities(3, 3000).collect();
        let mut later = first.clone();
        let changed = identity((77 << 16) | 5);
        later.insert(changed, 1);
        later.insert(identity((1 << 39) | 9), 2);
        for (identity, _) in &before {
            assert_eq!(first.get(*identity), kept.get(*identity));
        }
        assert_eq!(later.get(changed), Some(&1));
        assert_ne!(first.get(changed), Some(&1));
        // What the change did not touch is one node in both: the root
        // has as many nodes below it, and all but those on the two ways
        // are the same allocations.
        let (Some(old), Some(new)) = (&first.root, &later.root) else {
            panic!("both maps hold nodes");
        };
        let (Node::Inner { below: old, .. }, Node::Inner { below: new, .. }) = (&**old, &**new)
        else {
            panic!("a root is no last level");
        };
        let same = old
            .iter()
            .filter(|node| new.iter().any(|other| Arc::ptr_eq(node, other)));
        assert!(
            same.count() + 2 >= old.len(),
            "at most two ways were copied"
        );
    }
}
