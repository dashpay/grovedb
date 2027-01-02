//! Identities, and maps that are keyed by them.

use std::{
    collections::HashMap,
    hash::{BuildHasher, Hasher, RandomState},
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

pub use lignin_format::v2::ids::{Counter, Generation, Identity};

/// Gives out the identities of new nodes: each once, above every one
/// that was given before. An identity says nothing of where its node's
/// record lies.
#[derive(Debug)]
pub struct Source {
    /// The last identity that was given, or zero where none was.
    last: AtomicU64,
}

impl Source {
    /// A source that goes on behind `given`: the counter of a store,
    /// which is the last identity that it gave, or none.
    pub fn after(given: Counter) -> Self {
        Self {
            last: AtomicU64::new(given.last().map_or(0, Identity::get)),
        }
    }

    /// The last identity that this source gave, or that it goes on
    /// behind: none that it names or that is below it is given again.
    pub fn given(&self) -> Counter {
        match Identity::new(self.last.load(Ordering::Relaxed)) {
            Some(last) => Counter::at(last),
            None => Counter::NONE,
        }
    }

    /// Goes on behind `given`, where that is above the last identity
    /// that this source gave: no identity that `given` names or that is
    /// below it is given from here on.
    pub fn behind(&self, given: Counter) {
        let given = given.last().map_or(0, Identity::get);
        self.last.fetch_max(given, Ordering::Relaxed);
    }

    /// An identity that no node has had, or `None` where none is left.
    pub fn take(&self) -> Option<Identity> {
        let mut last = self.last.load(Ordering::Relaxed);
        loop {
            if last >= Identity::MAX.get() {
                return None;
            }
            let next = last + 1;
            let taken =
                (self.last).compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed);
            match taken {
                Ok(_) => return Identity::new(next),
                Err(now) => last = now,
            }
        }
    }
}

/// The hasher of a map that is keyed by identities: one multiplication,
/// with a seed that the process draws once, so that the identities of the
/// nodes a user makes and removes cannot be chosen to meet in a table.
#[derive(Debug, Clone, Copy)]
pub struct Seeded(u64);

impl Default for Seeded {
    fn default() -> Self {
        static SEED: OnceLock<u64> = OnceLock::new();
        Self(*SEED.get_or_init(|| RandomState::new().hash_one(0x6c69_676e_696eu64) | 1))
    }
}

impl BuildHasher for Seeded {
    type Hasher = Mixed;

    #[inline]
    fn build_hasher(&self) -> Mixed {
        Mixed(self.0)
    }
}

/// What [`Seeded`] hashes with.
#[derive(Debug, Clone, Copy)]
pub struct Mixed(u64);

impl Hasher for Mixed {
    /// A product has its best bits on top, and a table takes the place of
    /// a key from the low ones.
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(u64::from(*byte));
        }
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0 ^ word).wrapping_mul(0xF135_7AEA_2E62_A9C5);
    }
}

/// A map that is keyed by identities.
pub type IdMap<V> = HashMap<Identity, V, Seeded>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_gives_each_identity_once_behind_its_counter_and_none_past_the_last() {
        let source = Source::after(Counter::NONE);
        assert_eq!(source.given(), Counter::NONE);
        let first = source.take().unwrap();
        assert_eq!(first.get(), 1);
        assert_eq!(source.given(), Counter::at(first));
        let behind = Source::after(Counter::at(Identity::new(70_000).unwrap()));
        let mut last = 70_000;
        for _ in 0..1_000 {
            let identity = behind.take().unwrap();
            assert_eq!(identity.get(), last + 1);
            last = identity.get();
        }
        assert_eq!(behind.given().last().map(Identity::get), Some(last));
        let full = Source::after(Counter::at(Identity::new(Identity::MAX.get() - 1).unwrap()));
        assert_eq!(full.take(), Some(Identity::MAX));
        assert_eq!(full.take(), None);
        assert_eq!(full.take(), None);
        assert_eq!(full.given(), Counter::at(Identity::MAX));
    }

    #[test]
    fn identities_in_a_row_are_spread_over_a_table() {
        let build = Seeded::default();
        let mut places = [0u32; 256];
        for raw in 1..=25_600u64 {
            let hash = build.hash_one(Identity::new(raw).unwrap());
            places[(hash & 255) as usize] += 1;
        }
        assert!(
            places.iter().all(|count| (50..200).contains(count)),
            "{places:?}"
        );
    }
}
