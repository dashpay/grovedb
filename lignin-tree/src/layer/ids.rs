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
use lignin_format::{CellAddress, PageId, SlotId};

/// The bits of an identity that are the slot of an address.
const SLOT_BITS: u32 = 16;

/// The identity of the node whose cell is at `address`, where the pages
/// under the layer do not move: the page's number and then the slot, so
/// the identity is worked out and nothing is looked up for it. `None` for
/// a page whose number leaves no room in an identity.
pub fn of_cell(address: CellAddress) -> Option<Identity> {
    let page = u64::from(address.page().get());
    Identity::new((page << SLOT_BITS) | u64::from(address.slot().get()))
}

/// The page that `identity` names, as [`of_cell`] made it: the page of a
/// cell, or a number above every page for a node that has no cell.
pub const fn page_of(identity: Identity) -> u32 {
    (identity.get() >> SLOT_BITS) as u32
}

/// The address that `identity` is the identity of by [`of_cell`]. For a
/// node that has no cell it is an address in no page of the store.
pub fn cell_of(identity: Identity) -> Option<CellAddress> {
    let page = PageId::new(page_of(identity))?;
    let slot = SlotId::new((identity.get() & 0xFFFF) as u16)?;
    Some(CellAddress::new(page, slot))
}

/// Gives out the identities of new nodes: each once, above every identity
/// that [`of_cell`] gives a cell of the pages under the layer.
#[derive(Debug)]
pub struct Source {
    next: AtomicU64,
}

impl Source {
    /// A source for a store whose pages have numbers below `pages`. `None`
    /// where that leaves less than half of the identities for new nodes.
    pub fn above(pages: u32) -> Option<Self> {
        let first = (u64::from(pages).max(1) << SLOT_BITS) | 1;
        (first < Identity::MAX.get() / 2).then(|| Self {
            next: AtomicU64::new(first),
        })
    }

    /// The first page number that no cell has: the page of the first
    /// identity this source gave or will give.
    pub fn given(&self) -> Counter {
        match Identity::new(self.next.load(Ordering::Relaxed) - 1) {
            Some(last) => Counter::at(last),
            None => Counter::NONE,
        }
    }

    /// An identity that no node has had.
    pub fn take(&self) -> Option<Identity> {
        loop {
            let raw = self.next.fetch_add(1, Ordering::Relaxed);
            // No identity has the slot zero: each reads as an address.
            if raw & 0xFFFF != 0 {
                return Identity::new(raw);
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
    fn an_identity_is_the_address_of_its_cell_and_back() {
        let address = CellAddress::new(PageId::new(7).unwrap(), SlotId::new(9).unwrap());
        let identity = of_cell(address).unwrap();
        assert_eq!(identity.get(), (7 << 16) | 9);
        assert_eq!(page_of(identity), 7);
        assert_eq!(cell_of(identity), Some(address));
        let far = CellAddress::new(PageId::new(u32::MAX).unwrap(), SlotId::new(1).unwrap());
        assert_eq!(of_cell(far), None);
    }

    #[test]
    fn a_source_gives_each_identity_once_above_the_pages_and_none_with_no_slot() {
        let source = Source::above(3).unwrap();
        assert_eq!(source.given(), Counter::at(Identity::new(3 << 16).unwrap()));
        let mut last = 0;
        for _ in 0..70_000 {
            let identity = source.take().unwrap();
            assert!(identity.get() > last && page_of(identity) >= 3);
            assert!(cell_of(identity).is_some());
            last = identity.get();
        }
        assert_eq!(source.given().last().map(Identity::get), Some(last));
        assert!(Source::above(u32::MAX).is_none());
        assert!(Source::above(1 << 23).is_none());
        assert!(Source::above((1 << 23) - 1).is_some());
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
