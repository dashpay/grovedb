//! The record keys a transaction wrote: its conflict set
//! (`transactions.md` CF1 to CF4).

use std::collections::BTreeMap;

use lignin_tree::layer::{Identity, Key};

use super::stands::{Name, Took};
use crate::txn::{Subtree, Unit};

/// What a transaction holds of a record key it wrote.
#[derive(Debug, Clone, Copy)]
pub(super) struct Dated {
    /// The version that the operation of its first write of the key read
    /// (WT5).
    pub(super) first: u64,
    /// Whether a commit outside the transaction wrote the key after that
    /// (CF2).
    pub(super) met: bool,
    /// Whether a write of the key that keeps a value of the committed
    /// state is taken to be met (CF2a): a commit wrote the key after the
    /// value was read, or the read cannot be dated.
    pub(super) taken: bool,
    /// The transaction's newest write of the key.
    pub(super) newest: Held,
}

impl Dated {
    /// How many marks of the key fail the transaction's commit.
    pub(super) const fn marks(&self) -> usize {
        self.met as usize + self.taken as usize
    }
}

/// The newest write of a record key by a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// A node, which the transaction holds an entry of under this
    /// identity.
    Node {
        /// The node's identity.
        identity: Identity,
        /// Whether the node's value is one the transaction stated
        /// itself, and not the committed state's.
        stated: bool,
    },
    /// The removal of the node under the key.
    Removed,
    /// A flat record, put or removed.
    Flat,
    /// A write into a Merk that stands under the prefix no more: a move
    /// took that Merk to another prefix, or brought another Merk to
    /// this one. The key keeps its date and its marks, which are of the
    /// place (CF1 to CF4); into the Merk that stands under the prefix
    /// now, the transaction wrote nothing under the key.
    Before,
}

/// The record keys that a transaction wrote: by unit, and in a unit in
/// the order of the keys. The key set of a commit (CF1) is this map as
/// its transaction left it.
pub(super) type Keys = BTreeMap<Unit, BTreeMap<Key, Dated>>;

/// What a commit wrote: its key set (CF1), with what it took out as a
/// whole (CF5).
#[derive(Debug, Default)]
pub(super) struct Wrote {
    /// The record keys.
    pub(super) keys: Keys,
    /// What it took out as a whole: every key under each.
    pub(super) took: Vec<Took>,
    /// The subtrees it wrote a key under: what a transaction that took
    /// one of them out, or a Merk above one, is met by.
    pub(super) under: Vec<WroteUnder>,
}

/// A subtree that a commit wrote a key under.
#[derive(Debug)]
pub(super) struct WroteUnder {
    pub(super) subtree: Subtree,
    /// Whether it wrote a key of the data column there.
    pub(super) data: bool,
    /// Whether it wrote a key of another column there.
    pub(super) other: bool,
    /// The names of the Merks that the subtree was below, as the commit
    /// had them.
    pub(super) above: Box<[Name]>,
}

impl Took {
    /// Whether what was taken out covers the keys of a column under
    /// `subtree`, which is below the Merks `above`: of the data column
    /// where `data` says so, and of another otherwise.
    pub(super) fn covers(&self, subtree: &Subtree, data: bool, above: &[Name]) -> bool {
        self.prefixes.contains(subtree)
            || (data && self.cleared.contains(subtree))
            || above.iter().any(|name| self.names.contains(name))
    }

    /// Whether this and `other` took something that both name: one
    /// prefix, a subtree of the one below a Merk of the other, or a
    /// range of flat records of the one that the other took a part of.
    pub(super) fn meets(&self, other: &Self) -> bool {
        let named =
            |subtree: &Subtree| other.prefixes.contains(subtree) || other.cleared.contains(subtree);
        // A range against what takes its subtree whole, or its column,
        // and against a range of the same unit that it shares a key
        // with.
        let ranged = |range: &Self, took: &Self| {
            let Some((unit, start, end)) = &range.range else {
                return false;
            };
            let data = unit.column == crate::txn::Column::Data;
            let shares = took.range.as_ref().is_some_and(|(other, from, to)| {
                let before = |key: &[u8], end: &Option<Box<[u8]>>| {
                    end.as_deref().is_none_or(|end| key < end)
                };
                other == unit && before(start, to) && before(from, end)
            });
            shares || took.covers(&unit.subtree, data, &[])
        };
        self.prefixes.iter().chain(&self.cleared).any(named)
            || self.above.iter().any(|name| other.names.contains(name))
            || other.above.iter().any(|name| self.names.contains(name))
            || ranged(self, other)
            || ranged(other, self)
    }

    /// Whether what was taken out is a range of flat records that holds
    /// `key` of `unit`.
    pub(super) fn holds(&self, unit: Unit, key: &[u8]) -> bool {
        self.range.as_ref().is_some_and(|(of, start, end)| {
            *of == unit && key >= &**start && end.as_deref().is_none_or(|end| key < end)
        })
    }
}

/// Compares the key set `theirs` of the commit `version` with `mine`: a
/// key of both that was first written before that version is met (CF2).
/// Gives back how many keys it met that were not met before.
pub(super) fn meet(mine: &mut Keys, version: u64, theirs: &Keys) -> usize {
    let mut met = 0;
    let mut mark = |dated: &mut Dated| {
        if !dated.met && dated.first < version {
            dated.met = true;
            met += 1;
        }
    };
    for (unit, theirs) in theirs {
        let Some(mine) = mine.get_mut(unit) else {
            continue;
        };
        // Each key of the side that holds fewer is looked for in the
        // other.
        if theirs.len() <= mine.len() {
            for key in theirs.keys() {
                if let Some(dated) = mine.get_mut(key.as_slice()) {
                    mark(dated);
                }
            }
        } else {
            for (key, dated) in mine.iter_mut() {
                if theirs.contains_key(key.as_slice()) {
                    mark(dated);
                }
            }
        }
    }
    met
}

/// Whether `keys` holds `key` of `unit`.
pub(super) fn holds(keys: &Keys, unit: Unit, key: &[u8]) -> bool {
    keys.get(&unit).is_some_and(|keys| keys.contains_key(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::txn::{Column, Subtree};

    fn keys(unit: Unit, written: &[(&[u8], u64)]) -> Keys {
        let dated = written.iter().map(|(key, first)| {
            let dated = Dated {
                first: *first,
                met: false,
                taken: false,
                newest: Held::Removed,
            };
            (Key::new(key), dated)
        });
        Keys::from([(unit, dated.collect())])
    }

    #[test]
    fn a_commit_meets_the_keys_that_were_first_written_before_it() {
        let unit = Unit::data(Subtree::new([1; 32]));
        let other = Unit::new(Column::Aux, Subtree::new([1; 32]));
        let met_of = |mine: &Keys| -> Vec<Vec<u8>> {
            let met = mine.values().flatten().filter(|(_, dated)| dated.met);
            met.map(|(key, _)| key.to_vec()).collect()
        };
        // The commit 5 wrote a, b and c: a was first written at 4, b at
        // 5, which is the version the commit made, and d not by it.
        let theirs = keys(unit, &[(b"a", 0), (b"b", 0), (b"c", 0)]);
        for more in [0, 40] {
            let mut written = vec![(&b"a"[..], 4), (b"b", 5), (b"d", 1)];
            let filler: Vec<Vec<u8>> = (0..more).map(|at| vec![b'x', at]).collect();
            written.extend(filler.iter().map(|key| (key.as_slice(), 1)));
            let mut mine = keys(unit, &written);
            assert_eq!(meet(&mut mine, 5, &theirs), 1, "with {more} more keys");
            assert_eq!(met_of(&mine), [b"a".to_vec()]);
            assert_eq!(meet(&mut mine, 5, &theirs), 0, "a key is met once");
            // The same keys in another column are other record keys.
            let mut elsewhere = keys(other, &written);
            assert_eq!(meet(&mut elsewhere, 5, &theirs), 0);
        }
        assert!(holds(&theirs, unit, b"b"));
        assert!(!holds(&theirs, unit, b"d"));
        assert!(!holds(&theirs, other, b"b"));
    }
}
