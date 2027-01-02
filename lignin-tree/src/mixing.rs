//! The hasher of maps whose keys the engine makes itself.

use std::hash::{BuildHasherDefault, Hasher};

/// The hasher of a map whose key is a page id, a slot, or a page id with a
/// slot: small integers that the engine gave out, which are mixed word by
/// word and not hashed as bytes.
///
/// It has no secret, so a map whose keys a user chooses (a node's key, a
/// subtree's prefix) must not have it: such keys can be made to collide. A
/// map that has it is asked for a key, or walked where the order does not
/// matter, so nothing follows from the order of one.
#[derive(Debug, Default, Clone, Copy)]
pub struct Mixed(u64);

/// Makes a [`Mixed`] for each key of a map.
pub type Mixing = BuildHasherDefault<Mixed>;

impl Mixed {
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = self
            .0
            .wrapping_add(word)
            .wrapping_mul(0xF135_7AEA_2E62_A9C5);
    }
}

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
            self.mix(u64::from(*byte));
        }
    }

    #[inline]
    fn write_u16(&mut self, word: u16) {
        self.mix(u64::from(word));
    }

    #[inline]
    fn write_u32(&mut self, word: u32) {
        self.mix(u64::from(word));
    }

    /// The word that says which variant an enum is.
    #[inline]
    fn write_isize(&mut self, word: isize) {
        self.mix(word as u64);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use lignin_format::{
        tree_page::{HashField, Side},
        CellAddress, PageId, SlotId,
    };

    use super::*;

    fn hash_of(key: impl std::hash::Hash) -> u64 {
        let mut hasher = Mixed::default();
        key.hash(&mut hasher);
        hasher.finish()
    }

    /// The cells of many pages and the pages themselves get hashes of their own, and a table of any size
    /// up to a thousand places finds them spread over its places: none
    /// holds more than a few times its share.
    #[test]
    fn ids_are_spread_over_a_table() {
        let page = |raw: u32| PageId::new(raw).expect("not zero");
        let slot = |raw: u16| SlotId::new(raw).expect("not zero");
        let mut hashes = HashSet::new();
        for places in [16usize, 128, 1024] {
            let mut cells = vec![0u32; places];
            let mut pages = vec![0u32; places];
            for raw in 1..=400u32 {
                pages[hash_of(page(raw)) as usize % places] += 1;
                hashes.insert(hash_of(page(raw)));
                for at in 1..=64u16 {
                    let address = CellAddress::new(page(raw), slot(at));
                    cells[hash_of(address) as usize % places] += 1;
                    hashes.insert(hash_of(address));
                }
            }
            let share = |keys: usize| (keys / places).max(1) as u32;
            let most = |counts: &[u32]| counts.iter().copied().max().unwrap_or(0);
            assert!(
                most(&cells) <= 3 * share(400 * 64),
                "{places}: {}",
                most(&cells)
            );
            assert!(most(&pages) <= 8 * share(400), "{places}: {}", most(&pages));
            // The tag of a key is taken from the top of its hash.
            let mut tags = [0u32; 128];
            for raw in 1..=400u32 {
                tags[(hash_of(page(raw)) >> 57) as usize] += 1;
            }
            assert!(most(&tags) <= 16, "{}", most(&tags));
        }
        assert_eq!(hashes.len(), 400 + 400 * 64);
        // A key of bytes is mixed byte by byte.
        let bytes = |key: &[u8]| {
            let mut hasher = Mixed::default();
            hasher.write(key);
            hasher.finish()
        };
        assert_ne!(bytes(b"ab"), bytes(b"ba"));
        assert_ne!(bytes(b"a"), bytes(b""));
    }

    #[test]
    fn the_hash_fields_of_a_slot_have_hashes_of_their_own() {
        let mut hashes = HashSet::new();
        for slot in 0..64 {
            let slot = SlotId::from_index(slot).expect("a slot");
            for field in HashField::ALL {
                hashes.insert(hash_of((slot, field)));
            }
        }
        assert_eq!(hashes.len(), 64 * HashField::ALL.len());
        let of = |side| hash_of(HashField::Child(side));
        assert_ne!(of(Side::Left), of(Side::Right));
    }
}
