//! The hash of a layout's tables, and its sets of pages.
//!
//! The keys of those tables are numbers that the store and the engine
//! give out one after the other: page numbers, places, identities and
//! generations. The standard library's hash is made to stand against
//! keys that someone chose, and takes more instructions for one of
//! these than everything else a look-up does. This one multiplies. A
//! store whose numbers were chosen to meet in a table costs the maker
//! time and nothing else, and the pages that a layout makes do not
//! depend on the order of any table.

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasherDefault, Hasher},
};

/// An odd number with its bits spread.
const SPREAD: u64 = 0x517c_c1b7_2722_0a95;

/// The state of the hash: each word that is written is mixed in by a
/// turn, an exclusive or and a multiplication.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Mix(u64);

impl Mix {
    #[inline]
    fn word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SPREAD);
    }
}

impl Hasher for Mix {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.word(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, word: u8) {
        self.word(u64::from(word));
    }

    #[inline]
    fn write_u16(&mut self, word: u16) {
        self.word(u64::from(word));
    }

    #[inline]
    fn write_u32(&mut self, word: u32) {
        self.word(u64::from(word));
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.word(word);
    }

    #[inline]
    fn write_usize(&mut self, word: usize) {
        self.word(word as u64);
    }

    /// The bits that a multiplication mixes best are its highest: they
    /// are turned to where a table takes the place of a key from.
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

/// A table of a layout.
pub(super) type Map<K, V> = HashMap<K, V, BuildHasherDefault<Mix>>;
/// A set of a layout.
pub(super) type Set<K> = HashSet<K, BuildHasherDefault<Mix>>;

/// Some of the pages of a layout, by their index there, of which the
/// lowest is asked for: a bit for each page. A layout holds tens of
/// pages, so that the lowest is found in a word or two.
#[derive(Debug, Default)]
pub(super) struct Lowest(Vec<u64>);

impl Lowest {
    pub(super) fn insert(&mut self, page: usize) {
        let word = page / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (page % 64);
    }

    pub(super) fn remove(&mut self, page: usize) {
        if let Some(word) = self.0.get_mut(page / 64) {
            *word &= !(1 << (page % 64));
        }
    }

    /// The lowest page of the set.
    pub(super) fn first(&self) -> Option<usize> {
        let (at, word) = (self.0.iter().enumerate()).find(|(_, word)| **word != 0)?;
        Some(at * 64 + word.trailing_zeros() as usize)
    }

    /// Takes the lowest page out of the set.
    pub(super) fn pop_first(&mut self) -> Option<usize> {
        let page = self.first()?;
        self.remove(page);
        Some(page)
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{BuildHasher, BuildHasherDefault};

    use super::{Lowest, Map, Mix};

    #[test]
    fn the_lowest_page_of_a_set_is_the_one_an_ordered_set_gives() {
        // Pages put and taken in an order that is fixed here, some of
        // them twice and some that are not there: after each step the
        // lowest is the one that an ordered set of the same pages has.
        let mut lowest = Lowest::default();
        let mut ordered = std::collections::BTreeSet::new();
        assert_eq!(lowest.first(), None);
        assert_eq!(lowest.pop_first(), None);
        let mut state = 12345u64;
        for step in 0..4000 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let page = (state >> 33) as usize % 300;
            match step % 5 {
                0..=2 => {
                    lowest.insert(page);
                    ordered.insert(page);
                }
                3 => {
                    lowest.remove(page);
                    ordered.remove(&page);
                }
                _ => assert_eq!(lowest.pop_first(), ordered.pop_first()),
            }
            assert_eq!(lowest.first(), ordered.first().copied());
        }
        while let Some(page) = ordered.pop_first() {
            assert_eq!(lowest.pop_first(), Some(page));
        }
        assert_eq!(lowest.first(), None);
    }

    #[test]
    fn numbers_in_a_row_have_places_of_their_own_in_a_table() {
        // The hash of a number is the same whenever it is asked for,
        // and a thousand numbers in a row, each written as one word or
        // as a number of a page with a slot, differ in the bits that a
        // table of a thousand places looks at.
        let hash = BuildHasherDefault::<Mix>::default();
        assert_eq!(hash.hash_one(7u32), hash.hash_one(7u32));
        let low = |word: u64| (word & 1023) as usize;
        let mut alone = [0u32; 1024];
        let mut paired = [0u32; 1024];
        for number in 1..=1024u32 {
            alone[low(hash.hash_one(number))] += 1;
            paired[low(hash.hash_one((number / 16, (number % 16) as u8)))] += 1;
        }
        assert!(alone.iter().all(|&count| count <= 8), "{alone:?}");
        assert!(paired.iter().all(|&count| count <= 8), "{paired:?}");
        let mut table: Map<u64, u32> = Map::default();
        for number in 0..10_000u64 {
            table.insert(number << 8, number as u32);
        }
        assert!((0..10_000u64).all(|number| table[&(number << 8)] == number as u32));
    }
}
