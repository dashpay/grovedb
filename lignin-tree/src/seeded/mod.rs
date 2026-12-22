//! The hasher of the maps and sets that a write keeps under keys a caller
//! chose: the keys of nodes, and the prefixes of subtrees.
//!
//! std's map hashes a key with SipHash-1-3 under two words of the map's
//! own, which holds a map against whoever chooses its keys. The hasher
//! here is cheaper, one multiply for a number of a key and one for sixteen
//! of its bytes, under words that the process draws once, and it holds
//! less: "What it does not hold" says what.
//!
//! # What it is
//!
//! The step is the folded multiply: two words of 64 bits are multiplied to
//! 128, and the two halves of the product are combined (`fold`). wyhash and
//! foldhash are made of the same step, and this hasher is neither of them:
//! what is known of those two is not known of this one by that.
//!
//! A hasher has one word of state. It starts at the word of its map: a
//! thread draws a word where it makes its first map, and each map it makes
//! takes that word moved on by one.
//!
//! - A number of a key is combined with the state, and the two are folded
//!   with a word of the seed.
//! - A byte string turns the state by its length first. Then every
//!   sixteen bytes of it but the last are folded, the first eight with the
//!   state and the other eight with a second word of the seed, and so are
//!   its last sixteen bytes, which may hold bytes that were folded before.
//!   A string of nine to fifteen bytes is folded once as its first and its
//!   last eight bytes, which share some. One of at most eight is one word,
//!   and is folded with the seed's word alone.
//! - The hash of a key is the state after everything of the key, folded
//!   with a third word of the seed. One multiply leaves the low bits of
//!   its product to the low bits of what it was given, so the states of
//!   keys that differ only in their high bits, as numbers written with
//!   their high byte first do, can crowd in their low bits, which is where
//!   a table takes the place of a key from. The second multiply is there
//!   to bring the rest of the state into them. How well it does depends on the
//!   word: it does under the seeds of the test
//!   `keys_spread_over_the_places_and_the_marks_of_a_table`, and it does
//!   not under a word such as 1, which leaves the state as it is and which
//!   nothing rules out but that it is one word.
//!
//! # What holds it against chosen keys
//!
//! Every multiply has, in each of its two operands, a word that only the
//! process has: the state, which starts at the map's word, and a word of
//! the seed. The hasher rests on one thing that is assumed and not proved:
//! whoever chooses keys without those words cannot say which keys hash
//! alike.
//!
//! That is what tells it from a mixer that multiplies by a constant, as
//! the planner's does for the small numbers it keeps (`fragment::plan`):
//! there two keys of two words can be written down that hash alike
//! whatever the state starts from, and the test
//! `keys_made_to_collide_under_a_constant_do_not_collide_here` makes such
//! keys.
//!
//! The seed is drawn once for a process and the word of a thread's maps
//! once for a thread, both from the keys of std's `RandomState`, and they
//! are as secret as those keys are. On Linux and macOS std takes its keys
//! from the operating system, on Linux early in a boot before the pool
//! they come from is ready, if need be. On a target where std has no such
//! keys this hasher has no secret either. A forked process has what its
//! parent had drawn: the seed, if the parent had drawn it, and the keys
//! that std keeps for the thread that forked, from which a seed and the
//! starts of that thread are made alike in both.
//!
//! No word of the seed or of a start is written, printed or given out,
//! and no hash is. The order of a map is seen by whoever walks the map or
//! prints it with `Debug`. No result may depend on a seed, a start or
//! such an order. A map that takes this hasher had std's before, whose
//! order can differ from one map to the next and from one run to the
//! next, so a result made of that order could have differed between two
//! runs.
//!
//! # What it does not hold
//!
//! It is not SipHash, and a reader should know how before a map of theirs
//! takes it.
//!
//! - SipHash is designed so that nothing that can be computed from its
//!   output helps to find its key, and has been studied to that end. This
//!   hasher is not: whoever learned its outputs, the seed, or the order of
//!   a map could make keys that collide. No hash and no word of the seed
//!   is given out here; the order of a map is seen where a map is walked
//!   or printed, and how long a lookup takes can be seen from outside.
//! - Two operands are multiplied, and a product does not say which was
//!   which. So sixteen bytes hash as the sixteen bytes do that give the
//!   two operands the other way round. Which those are depends on the
//!   seed's word and on the state.
//! - An operand that is zero makes the product zero whatever the other
//!   operand is, so keys that differ only in that other operand hash
//!   alike. To make one on purpose takes the word the operand is combined
//!   with.
//! - The words of the seed are taken as they are drawn, but for two.
//!   Under zero every state folds to zero, and under the word of all ones
//!   every state but zero folds to that word; under no other word do all
//!   states but zero fold alike. A seed that draws one of the two has
//!   another word in its place. That is of a word as it is drawn: for a
//!   string of more than eight bytes the word is combined with eight
//!   bytes of the key before it multiplies, and what multiplies then can
//!   be either of the two. Other words mix less well than most, down to
//!   1, which leaves a state as it is. That such words are few is
//!   assumed: the tests are of the seeds they name, and bound no share of
//!   them.
//!
//! So it is for maps whose keys come from a caller and whose answers go
//! back to that caller and nowhere else. A hash that is stored, sent, or
//! compared between two processes must not be made with it: two processes
//! that drew their own seeds hash a key alike only by chance.

use std::{
    cell::Cell,
    collections::hash_map::RandomState,
    fmt,
    hash::{BuildHasher, Hasher},
    sync::OnceLock,
};

#[cfg(test)]
mod tests;

/// std's map under the seeded hasher. A module that takes it has it under
/// std's name, so every map of the module is one.
pub type HashMap<K, V> = std::collections::HashMap<K, V, Seeding>;

/// std's set under the seeded hasher.
pub type HashSet<K> = std::collections::HashSet<K, Seeding>;

/// An empty map with room for `capacity` keys.
pub fn map<K, V>(capacity: usize) -> HashMap<K, V> {
    HashMap::with_capacity_and_hasher(capacity, Seeding::default())
}

/// An empty set with room for `capacity` keys.
pub fn set<K>(capacity: usize) -> HashSet<K> {
    HashSet::with_capacity_and_hasher(capacity, Seeding::default())
}

/// The words a process hashes under.
struct Seed {
    /// What a number of a key is folded with, once it is combined with
    /// the state.
    number: u64,
    /// What the second eight of sixteen bytes of a key are combined with
    /// before they are folded with the first eight, and what a string of
    /// at most eight bytes is folded with.
    bytes: u64,
    /// What the state is folded with at the end.
    finish: u64,
}

impl Seed {
    const fn of(words: [u64; 3]) -> Self {
        let [number, bytes, finish] = words;
        Self {
            number: multiplier(number),
            bytes: multiplier(bytes),
            finish: multiplier(finish),
        }
    }

    /// The seed of this process, drawn where it is first asked for.
    fn of_the_process() -> &'static Self {
        static SEED: OnceLock<Seed> = OnceLock::new();
        SEED.get_or_init(|| {
            // What SipHash gives under the keys of a `RandomState` is not
            // told from those keys by who has neither.
            let random = RandomState::new();
            Self::of([0_u8, 1, 2].map(|word| random.hash_one(word)))
        })
    }
}

/// A word of the seed as it is kept.
///
/// Under zero every state folds to zero, and under the word of all ones
/// every state but zero folds to the word of all ones. They are the only
/// two words under which all states but zero fold alike: under any other
/// the states 1 and 2 fold apart, since 1 folds to the word and 2 to the
/// word turned left by one. A seed that drew one of the two has this word
/// in its place. Where a word is combined with bytes of a key before it
/// multiplies, this says nothing of what multiplies.
const fn multiplier(word: u64) -> u64 {
    match word {
        0 | u64::MAX => 0x9E37_79B9_7F4A_7C15,
        word => word,
    }
}

/// The two halves of the product of two words, combined.
#[inline]
const fn fold(left: u64, right: u64) -> u64 {
    let product = left as u128 * right as u128;
    product as u64 ^ (product >> 64) as u64
}

/// Sixteen bytes as two words.
#[inline]
const fn halves(bytes: &[u8; 16]) -> (u64, u64) {
    let both = u128::from_le_bytes(*bytes);
    (both as u64, (both >> 64) as u64)
}

/// Fewer than sixteen bytes as two words that say every one of them: the
/// first and the last eight, which share bytes, or the one word of at most
/// eight bytes and nothing.
#[inline]
fn ends(bytes: &[u8]) -> (u64, u64) {
    if let (Some(first), Some(last), 9..) = (
        bytes.first_chunk::<8>(),
        bytes.last_chunk::<8>(),
        bytes.len(),
    ) {
        return (u64::from_le_bytes(*first), u64::from_le_bytes(*last));
    }
    let mut word = [0; 8];
    for (to, from) in word.iter_mut().zip(bytes) {
        *to = *from;
    }
    (u64::from_le_bytes(word), 0)
}

/// The hasher: see the module.
#[derive(Clone, Copy)]
pub struct Seeded<'s> {
    state: u64,
    seed: &'s Seed,
}

impl<'s> Seeded<'s> {
    const fn under(seed: &'s Seed, start: u64) -> Self {
        Self { state: start, seed }
    }

    #[inline]
    fn number(&mut self, number: u64) {
        self.state = fold(self.state ^ number, self.seed.number);
    }

    #[inline]
    fn sixteen(&self, state: u64, (first, second): (u64, u64)) -> u64 {
        fold(state ^ first, self.seed.bytes ^ second)
    }
}

impl Hasher for Seeded<'_> {
    #[inline]
    fn finish(&self) -> u64 {
        fold(self.state, self.seed.finish)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        // Two strings of two lengths can give the multiplies the same
        // words, as a byte and the same byte with a zero after it do. The
        // state they are combined with differs by the turn.
        let mut state = self.state.rotate_right(bytes.len() as u32);
        let mut rest = bytes;
        while rest.len() > 16 {
            let Some((block, after)) = rest.split_first_chunk::<16>() else {
                break;
            };
            state = self.sixteen(state, halves(block));
            rest = after;
        }
        let last = match bytes.last_chunk::<16>() {
            Some(last) => halves(last),
            None => ends(bytes),
        };
        self.state = self.sixteen(state, last);
    }

    #[inline]
    fn write_u8(&mut self, number: u8) {
        self.number(u64::from(number));
    }

    #[inline]
    fn write_u16(&mut self, number: u16) {
        self.number(u64::from(number));
    }

    #[inline]
    fn write_u32(&mut self, number: u32) {
        self.number(u64::from(number));
    }

    #[inline]
    fn write_u64(&mut self, number: u64) {
        self.number(number);
    }

    #[inline]
    fn write_usize(&mut self, number: usize) {
        self.number(number as u64);
    }
}

/// Neither the seed nor the state is shown.
impl fmt::Debug for Seeded<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Seeded")
    }
}

/// What makes the hashers of one map: the seed of the process, and the
/// word the map's hashers start at.
///
/// A thread draws a word where it makes its first map, and each map it
/// makes starts at that word moved on by one, as std draws the keys of a
/// `RandomState` for a thread and moves them on for each map. So two maps
/// of a thread start at two words, and two threads draw two, unless they
/// draw the same by chance or std's keys are not random. That is to keep
/// the order in which one map walks its keys from being the order of
/// another, as std's keys did, and it promises as little as they do: two
/// maps of one key each walk it alike. A copy of a map hashes as the map
/// does.
#[derive(Clone, Copy)]
pub struct Seeding {
    seed: &'static Seed,
    start: u64,
}

thread_local! {
    /// The word the next map of this thread starts at. It has nothing to
    /// drop, so a map can be made while the thread ends.
    static START: Cell<u64> = Cell::new(RandomState::new().hash_one(3_u8));
}

impl Default for Seeding {
    fn default() -> Self {
        Self {
            seed: Seed::of_the_process(),
            start: START.with(|next| next.replace(next.get().wrapping_add(1))),
        }
    }
}

impl BuildHasher for Seeding {
    type Hasher = Seeded<'static>;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        Seeded::under(self.seed, self.start)
    }
}

/// Neither the seed nor the start is shown.
impl fmt::Debug for Seeding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Seeding")
    }
}
