//! The seeded hasher against a model of it, and what it is held to: keys
//! that differ hash apart, keys spread over a table, and keys that are
//! made to collide under a constant do not collide under a seed.

use std::{
    collections::HashSet,
    hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash, Hasher},
};

use super::{map, multiplier, set, Seed, Seeded, Seeding};

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        word ^ (word >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// A seed, and a word for a map to start at.
    fn seed(&mut self) -> (Seed, u64) {
        let seed = Seed::of([self.next(), self.next(), self.next()]);
        (seed, self.next())
    }
}

/// One thing a key gives its hasher.
#[derive(Debug, Clone)]
enum Part {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Usize(usize),
    Bytes(Vec<u8>),
}

impl Part {
    fn write(&self, hasher: &mut impl Hasher) {
        match self {
            Self::U8(number) => hasher.write_u8(*number),
            Self::U16(number) => hasher.write_u16(*number),
            Self::U32(number) => hasher.write_u32(*number),
            Self::U64(number) => hasher.write_u64(*number),
            Self::Usize(number) => hasher.write_usize(*number),
            Self::Bytes(bytes) => hasher.write(bytes),
        }
    }
}

fn hash_of(seed: &Seed, start: u64, parts: &[Part]) -> u64 {
    let mut hasher = Seeded::under(seed, start);
    for part in parts {
        part.write(&mut hasher);
    }
    hasher.finish()
}

fn hash_of_bytes(seed: &Seed, start: u64, bytes: &[u8]) -> u64 {
    hash_of(seed, start, &[Part::Bytes(bytes.to_vec())])
}

/// The hasher as the module describes it, with a multiply of four halves
/// and a string read a byte at a time.
struct Model {
    state: u64,
    number: u64,
    bytes: u64,
    finish: u64,
}

impl Model {
    fn fold(left: u64, right: u64) -> u64 {
        const HALF: u64 = u32::MAX as u64;
        let (left_low, left_high) = (left & HALF, left >> 32);
        let (right_low, right_high) = (right & HALF, right >> 32);
        let low_low = left_low * right_low;
        let low_high = left_low * right_high;
        let high_low = left_high * right_low;
        let high_high = left_high * right_high;
        let middle = (low_low >> 32) + (low_high & HALF) + (high_low & HALF);
        let low = (low_low & HALF) | (middle << 32);
        let high = high_high + (low_high >> 32) + (high_low >> 32) + (middle >> 32);
        low ^ high
    }

    fn word(bytes: &[u8]) -> u64 {
        assert!(bytes.len() <= 8);
        (bytes.iter().rev()).fold(0, |word, byte| word << 8 | u64::from(*byte))
    }

    /// The word turned right, a bit at a time.
    fn turned(word: u64, by: usize) -> u64 {
        (0..by % 64).fold(word, |word, _| word / 2 + (word % 2) * (1 << 63))
    }

    fn number(&mut self, number: u64) {
        self.state = Self::fold(self.state ^ number, self.number);
    }

    fn string(&mut self, bytes: &[u8]) {
        let len = bytes.len();
        let mut state = Self::turned(self.state, len);
        let mut at = 0;
        while len - at > 16 {
            let first = Self::word(&bytes[at..at + 8]);
            let second = Self::word(&bytes[at + 8..at + 16]);
            state = Self::fold(state ^ first, self.bytes ^ second);
            at += 16;
        }
        let (first, second) = match len {
            0..=8 => (Self::word(bytes), 0),
            9..=15 => (Self::word(&bytes[..8]), Self::word(&bytes[len - 8..])),
            _ => (
                Self::word(&bytes[len - 16..len - 8]),
                Self::word(&bytes[len - 8..]),
            ),
        };
        self.state = Self::fold(state ^ first, self.bytes ^ second);
    }

    fn hash_of(seed: &Seed, start: u64, parts: &[Part]) -> u64 {
        let mut model = Self {
            state: start,
            number: seed.number,
            bytes: seed.bytes,
            finish: seed.finish,
        };
        for part in parts {
            match part {
                Part::U8(number) => model.number(u64::from(*number)),
                Part::U16(number) => model.number(u64::from(*number)),
                Part::U32(number) => model.number(u64::from(*number)),
                Part::U64(number) => model.number(*number),
                Part::Usize(number) => model.number(*number as u64),
                Part::Bytes(bytes) => model.string(bytes),
            }
        }
        Self::fold(model.state, model.finish)
    }
}

/// The lengths at which a string is read another way, and those beside
/// them.
const LENGTHS: [usize; 24] = [
    0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 23, 24, 31, 32, 33, 38, 47, 48, 49, 64, 65, 255,
];

fn part(rng: &mut Rng) -> Part {
    match rng.below(8) {
        0 => Part::U8(rng.next() as u8),
        1 => Part::U16(rng.next() as u16),
        2 => Part::U32(rng.next() as u32),
        3 => Part::U64(rng.next()),
        4 => Part::Usize(rng.next() as usize),
        5 => {
            let len = LENGTHS[rng.below(LENGTHS.len())];
            Part::Bytes(rng.bytes(len))
        }
        _ => {
            let len = rng.below(80);
            Part::Bytes(rng.bytes(len))
        }
    }
}

#[test]
fn the_hasher_is_the_one_the_module_describes() {
    let mut rng = Rng(0x5EED_0001);
    for _ in 0..16 {
        let (seed, _) = rng.seed();
        // The multiply of four halves is the multiply.
        for _ in 0..500 {
            let (left, right) = (rng.next(), rng.next());
            assert_eq!(super::fold(left, right), Model::fold(left, right));
        }
        assert_eq!(
            super::fold(u64::MAX, u64::MAX),
            Model::fold(u64::MAX, u64::MAX)
        );
        assert_eq!(super::fold(0, rng.next()), 0);
        for _ in 0..2_000 {
            let start = rng.next();
            let parts: Vec<Part> = (0..rng.below(5)).map(|_| part(&mut rng)).collect();
            assert_eq!(
                hash_of(&seed, start, &parts),
                Model::hash_of(&seed, start, &parts),
                "{parts:?}"
            );
        }
        for len in 0..=300 {
            let parts = [Part::Bytes(rng.bytes(len))];
            let start = rng.next();
            assert_eq!(
                hash_of(&seed, start, &parts),
                Model::hash_of(&seed, start, &parts),
                "{len} bytes"
            );
        }
    }
    // A key with nothing in it hashes to where its map starts, folded.
    let (seed, _) = rng.seed();
    assert_eq!(hash_of(&seed, 77, &[]), Model::fold(77, seed.finish));
}

/// Under zero every state folds to zero, and under the word of all ones
/// every state but zero folds to that word. Under any other word 1 folds
/// to the word and 2 to the word turned left by one, which is another
/// word. A seed that draws one of the two has another word in its place,
/// and any other word as it drew it.
#[test]
fn a_seed_has_no_word_that_folds_every_state_alike() {
    let mut rng = Rng(0x5EED_0007);
    for _ in 0..2_000 {
        let state = rng.next();
        assert_eq!(super::fold(state, 0), 0);
        assert_eq!(super::fold(state | 1, u64::MAX), u64::MAX);
        let word = rng.next();
        assert_eq!(super::fold(1, word), word);
        assert_eq!(super::fold(2, word), word.rotate_left(1));
        assert_ne!(super::fold(1, word), super::fold(2, word));
        assert_eq!(multiplier(word), word);
    }
    for word in [1, 2, u64::MAX - 1, 1 << 63, 0x5555_5555_5555_5555] {
        assert_ne!(word, word.rotate_left(1));
        assert_eq!(multiplier(word), word);
    }
    let in_place = multiplier(0);
    assert_eq!(multiplier(u64::MAX), in_place);
    assert!(in_place != 0 && in_place != u64::MAX);
    for words in [[0, 0, 0], [u64::MAX; 3], [0, u64::MAX, 0]] {
        let seed = Seed::of(words);
        assert_eq!(
            (seed.number, seed.bytes, seed.finish),
            (in_place, in_place, in_place)
        );
    }
    let seed = Seed::of([6, 7, 8]);
    assert_eq!((seed.number, seed.bytes, seed.finish), (6, 7, 8));
}

/// Every bit of a key is in its hash: a string that differs from another
/// of its length in one bit hashes apart from it, at every length up to
/// 70 bytes, and so does a number.
#[test]
fn keys_that_differ_in_one_bit_hash_apart() {
    let mut rng = Rng(0x5EED_0002);
    let mut compared = 0;
    for _ in 0..4 {
        let (seed, start) = rng.seed();
        for len in 1..=70 {
            let key = rng.bytes(len);
            let hash = hash_of_bytes(&seed, start, &key);
            for bit in 0..8 * len {
                let mut other = key.clone();
                other[bit / 8] ^= 1 << (bit % 8);
                assert_ne!(
                    hash_of_bytes(&seed, start, &other),
                    hash,
                    "bit {bit} of {len} bytes"
                );
                compared += 1;
            }
        }
        let number = rng.next();
        for bit in 0..64 {
            let other = number ^ 1 << bit;
            assert_ne!(
                hash_of(&seed, start, &[Part::U64(other)]),
                hash_of(&seed, start, &[Part::U64(number)])
            );
            let parts = |low: u64| [Part::U32(low as u32), Part::U16((low >> 32) as u16)];
            if bit < 48 {
                assert_ne!(
                    hash_of(&seed, start, &parts(other)),
                    hash_of(&seed, start, &parts(number))
                );
            }
            compared += 1;
        }
    }
    assert_eq!(compared, 4 * (8 * (1..=70).sum::<usize>() + 64));
}

/// Two strings of two lengths can give the multiplies the same words: a
/// string of at most eight bytes and the same with zeros after it, a
/// string of nine to fifteen bytes of one value and a longer one of it,
/// and strings of one byte value of every length. They hash apart, by the
/// turn of the state by the length. So do a string and the same string
/// two and three times.
#[test]
fn a_string_hashes_apart_from_a_longer_one_of_the_same_words() {
    let mut rng = Rng(0x5EED_0003);
    for _ in 0..16 {
        let (seed, start) = rng.seed();
        for fill in [0x00, 0xFF, rng.next() as u8] {
            let hashes: HashSet<u64> = (0..=300)
                .map(|len| hash_of_bytes(&seed, start, &vec![fill; len]))
                .collect();
            assert_eq!(hashes.len(), 301);
        }
        for len in 1..8 {
            let mut key = rng.bytes(len);
            let mut hashes = HashSet::new();
            for _ in len..=8 {
                assert!(hashes.insert(hash_of_bytes(&seed, start, &key)));
                key.push(0);
            }
        }
        for len in [1, 2, 3, 4, 8, 16, 32] {
            let once = rng.bytes(len);
            let twice = [&once[..], &once[..]].concat();
            let thrice = [&twice[..], &once[..]].concat();
            let hashes = [&once, &twice, &thrice].map(|key| hash_of_bytes(&seed, start, key));
            assert!(hashes[0] != hashes[1] && hashes[1] != hashes[2] && hashes[0] != hashes[2]);
        }
    }
}

/// The sum over the cells of (found - expected)^2 / expected, for hashes
/// cut to a cell each. Chance gives about the number of cells less one,
/// with a spread of the root of twice that.
fn unevenness(hashes: &[u64], cell: impl Fn(u64) -> usize, cells: usize) -> f64 {
    let mut found = vec![0_u32; cells];
    for hash in hashes {
        found[cell(*hash)] += 1;
    }
    let expected = hashes.len() as f64 / cells as f64;
    (found.iter())
        .map(|found| (f64::from(*found) - expected).powi(2) / expected)
        .sum()
}

/// How many pairs of hashes fall in one cell.
fn pairs(hashes: &[u64], cell: impl Fn(u64) -> u64) -> u64 {
    let mut cells: Vec<u64> = hashes.iter().map(|hash| cell(*hash)).collect();
    cells.sort_unstable();
    (cells.chunk_by(|one, other| one == other))
        .map(|alike| (alike.len() * (alike.len() - 1) / 2) as u64)
        .sum()
}

/// A name, the cell of a hash, and how many bits a cell has.
type PlaceWithMark = (&'static str, fn(u64) -> u64, u32);

/// A place with a mark, each cut from a hash as a table cuts them, and
/// how many bits the two are: a pair of keys in one such cell has one
/// place and one mark, so the mark does not tell the two apart. Chance
/// gives the pairs of all keys divided by the cells, with a spread of
/// about the root of that.
const PLACES_WITH_MARKS: [PlaceWithMark; 4] = [
    (
        "1,024 places with the marks",
        |hash| (hash & 0x3FF) << 7 | hash >> 57,
        17,
    ),
    (
        "65,536 places with the marks",
        |hash| (hash & 0xFFFF) << 7 | hash >> 57,
        23,
    ),
    (
        "1,024 places with the marks of a word of 32 bits",
        |hash| (hash & 0x3FF) << 7 | u64::from(hash as u32 >> 25),
        17,
    ),
    (
        "65,536 places with the marks of a word of 32 bits",
        |hash| (hash & 0xFFFF) << 7 | u64::from(hash as u32 >> 25),
        23,
    ),
];

/// A name, the cell of a hash, and how many cells there are.
type Cut = (&'static str, fn(u64) -> usize, usize);

/// What a table takes of a hash, each with its cells: the place of a key
/// in a table of 1,024 places and of 65,536 (the low bits); the mark it
/// keeps of a key, where a word has 64 bits (the top seven) and where it
/// has 32 (the top seven of the low half); and a place of 64 with the
/// mark, which says that the mark tells the keys of one place apart.
const CUTS: [Cut; 5] = [
    ("1,024 places", |hash| (hash & 1023) as usize, 1 << 10),
    ("65,536 places", |hash| (hash & 0xFFFF) as usize, 1 << 16),
    ("the marks", |hash| (hash >> 57) as usize, 1 << 7),
    (
        "the marks of a word of 32 bits",
        |hash| (hash as u32 >> 25) as usize,
        1 << 7,
    ),
    (
        "64 places with the marks",
        |hash| ((hash & 63) << 7 | hash >> 57) as usize,
        1 << 13,
    ),
];

/// Keys that differ in a few bits, at one end or in the middle, as the
/// keys of a write do, are no less evenly spread over what a table takes of a hash than chance
/// spreads them: 65,536 keys of each of fourteen families, under each of
/// eight seeds, no more than six spreads above what chance gives, over
/// five cuts of a hash, and with no more pairs of one place and one mark
/// than that over four more. The test says nothing of a seed it does not
/// name.
#[test]
fn keys_spread_over_the_places_and_the_marks_of_a_table() {
    const KEYS: u64 = 1 << 16;
    let mut rng = Rng(0x5EED_0004);
    let prefix = rng.bytes(32);
    let string = |at: usize, len: usize, count: u64| {
        let mut key = prefix[..len].to_vec();
        key[at..at + 8].copy_from_slice(&count.to_le_bytes());
        vec![Part::Usize(len), Part::Bytes(key)]
    };
    let long = rng.bytes(38);
    let high_first = |at: usize, len: usize, count: u64| {
        let mut key = long[..len].to_vec();
        key[at..at + 8].copy_from_slice(&count.to_be_bytes());
        vec![Part::Usize(len), Part::Bytes(key)]
    };
    type Family<'f> = (&'static str, Box<dyn Fn(u64) -> Vec<Part> + 'f>);
    let families: [Family<'_>; 14] = [
        (
            "numbers that count",
            Box::new(|count| vec![Part::U64(count)]),
        ),
        (
            "numbers that count from 2^32",
            Box::new(|count| vec![Part::U64(count << 32)]),
        ),
        (
            "numbers that count from 2^48",
            Box::new(|count| vec![Part::U64(count << 48)]),
        ),
        (
            "numbers that count from 2^56",
            Box::new(|count| vec![Part::U64(count.rotate_right(8))]),
        ),
        (
            "a page and a slot",
            Box::new(|count| {
                vec![
                    Part::U32((count >> 6) as u32 + 1),
                    Part::U16(count as u16 % 64 + 1),
                ]
            }),
        ),
        (
            "32 bytes that count at their end",
            Box::new(|count| string(24, 32, count)),
        ),
        (
            "32 bytes that count at their start",
            Box::new(|count| string(0, 32, count)),
        ),
        (
            "32 bytes that count in their middle",
            Box::new(|count| string(12, 32, count)),
        ),
        (
            "9 bytes that count at their end",
            Box::new(|count| string(1, 9, count)),
        ),
        (
            "8 bytes that count, the high byte first",
            Box::new(|count| high_first(0, 8, count)),
        ),
        (
            "32 bytes that end in a count, the high byte first",
            Box::new(|count| high_first(24, 32, count)),
        ),
        (
            "38 bytes that end in a count, the high byte first",
            Box::new(|count| high_first(30, 38, count)),
        ),
        (
            "a subtree and a key",
            Box::new(|count| {
                let mut parts = string(0, 32, count >> 8);
                parts.extend(string(0, 8, count & 0xFF));
                parts
            }),
        ),
        // What a column, a subtree and the key of a node give a hasher:
        // which column, the 32 bytes behind their length, and the key
        // behind its own.
        (
            "a unit and a key that counts, the high byte first",
            Box::new(|count| {
                let mut parts = vec![Part::Usize(0)];
                parts.extend(string(0, 32, 0));
                parts.extend(high_first(0, 8, count));
                parts
            }),
        ),
    ];
    let mut least_even = [0.0_f64; CUTS.len()];
    let mut most_pairs = [0.0_f64; PLACES_WITH_MARKS.len()];
    for _ in 0..8 {
        let (seed, start) = rng.seed();
        for (name, family) in &families {
            let hashes: Vec<u64> = (0..KEYS)
                .map(|count| hash_of(&seed, start, &family(count)))
                .collect();
            assert_eq!(
                hashes.iter().collect::<HashSet<_>>().len(),
                hashes.len(),
                "{name}"
            );
            for ((cut, cell, cells), least_even) in CUTS.iter().zip(&mut least_even) {
                let uneven = unevenness(&hashes, cell, *cells);
                let chance = (*cells - 1) as f64;
                let bound = chance + 6.0 * (2.0 * chance).sqrt();
                assert!(uneven < bound, "{name} over {cut}: {uneven} of {bound}");
                *least_even = least_even.max(uneven / chance);
            }
            for ((cut, cell, bits), most_pairs) in PLACES_WITH_MARKS.iter().zip(&mut most_pairs) {
                let alike = pairs(&hashes, cell) as f64;
                let chance = (KEYS * (KEYS - 1) / 2) as f64 / f64::from(1_u32 << bits);
                let bound = chance + 6.0 * chance.sqrt();
                assert!(alike < bound, "{name} over {cut}: {alike} of {bound}");
                *most_pairs = most_pairs.max(alike / chance);
            }
        }
    }
    println!("the least even of 112, over what chance gives: {least_even:.3?}");
    println!("the most pairs of 112, over what chance gives: {most_pairs:.3?}");
}

/// The step of a mixer that multiplies by a constant, as the planner's
/// does: the state and a word, added and multiplied.
fn mixed(start: u64, words: [u64; 2]) -> u64 {
    const BY: u64 = 0xF135_7AEA_2E62_A9C5;
    words.iter().fold(start, |state, word| {
        state.wrapping_add(*word).wrapping_mul(BY)
    })
}

/// Under a constant, two keys of two words hash alike whatever the state
/// starts from: move the first word, and take from the second what the
/// multiply made of the move. Under a seed they do not, as two numbers or
/// as sixteen bytes.
#[test]
fn keys_made_to_collide_under_a_constant_do_not_collide_here() {
    const BY: u64 = 0xF135_7AEA_2E62_A9C5;
    let mut rng = Rng(0x5EED_0005);
    let mut pairs = Vec::new();
    for _ in 0..2_000 {
        let (first, second, by) = (rng.next(), rng.next(), rng.next() | 1);
        let other = [
            first.wrapping_add(by),
            second.wrapping_sub(by.wrapping_mul(BY)),
        ];
        for start in [0, 1, rng.next(), u64::MAX] {
            assert_eq!(mixed(start, [first, second]), mixed(start, other));
        }
        pairs.push(([first, second], other));
    }
    for _ in 0..64 {
        let (seed, start) = rng.seed();
        for (one, other) in &pairs {
            let numbers = |key: &[u64; 2]| key.map(Part::U64);
            let string = |key: &[u64; 2]| {
                let bytes = [key[0].to_le_bytes(), key[1].to_le_bytes()].concat();
                [Part::Bytes(bytes)]
            };
            assert_ne!(
                hash_of(&seed, start, &numbers(one)),
                hash_of(&seed, start, &numbers(other))
            );
            assert_ne!(
                hash_of(&seed, start, &string(one)),
                hash_of(&seed, start, &string(other))
            );
        }
    }
}

/// Sixteen bytes hash as the sixteen bytes do that give the multiply its
/// two operands the other way round, which the module says of itself: the
/// two are found here with the seed and the start in hand.
#[test]
fn sixteen_bytes_hash_as_those_that_turn_the_operands_round() {
    let mut rng = Rng(0x5EED_0008);
    for _ in 0..200 {
        let (seed, start) = rng.seed();
        let (first, second) = (rng.next(), rng.next());
        let both = start.rotate_right(16) ^ seed.bytes;
        let string = |first: u64, second: u64| [first.to_le_bytes(), second.to_le_bytes()].concat();
        let (one, other) = (string(first, second), string(second ^ both, first ^ both));
        assert_ne!(one, other);
        assert_eq!(
            hash_of_bytes(&seed, start, &one),
            hash_of_bytes(&seed, start, &other)
        );
        // At another start they hash apart.
        assert_ne!(
            hash_of_bytes(&seed, start ^ 1, &one),
            hash_of_bytes(&seed, start ^ 1, &other)
        );
    }
}

/// The first word a fresh thread starts its maps at.
fn start_of_a_thread() -> u64 {
    std::thread::spawn(|| Seeding::default().start)
        .join()
        .expect("a start")
}

/// A map hashes under the seed of the process from a start of its own: a
/// thread's maps start one after the other, two threads start apart, and a
/// copy of a map hashes as the map does. Neither the seed nor a start is
/// shown.
#[test]
fn each_map_starts_at_a_word_of_its_own() {
    std::thread::spawn(|| {
        let first = Seeding::default();
        let second = Seeding::default();
        assert!(std::ptr::eq(first.seed, second.seed));
        assert_eq!(second.start, first.start.wrapping_add(1));
        let copy = first;
        assert_eq!(copy.start, first.start);
        for key in [&b""[..], b"a key", &[7; 40]] {
            assert_eq!(first.hash_one(key), copy.hash_one(key));
            // Each hashes from its own start, and so apart.
            for seeding in [first, second] {
                let mut hasher = Seeded::under(seeding.seed, seeding.start);
                key.hash(&mut hasher);
                assert_eq!(seeding.hash_one(key), hasher.finish());
            }
            assert_ne!(first.hash_one(key), second.hash_one(key));
        }
        // The two that `map` and `set` make are the third and the fourth.
        let (map, set) = (map::<u32, u32>(100), set::<u32>(100));
        assert!(map.capacity() >= 100 && set.capacity() >= 100);
        assert_eq!(map.hasher().start, first.start.wrapping_add(2));
        assert_eq!(set.hasher().start, first.start.wrapping_add(3));
        assert_eq!(format!("{first:?}"), "Seeding");
        assert_eq!(format!("{:?}", first.build_hasher()), "Seeded");
    })
    .join()
    .expect("the thread's maps");
    // Three threads draw three words.
    let starts = [(); 3].map(|()| start_of_a_thread());
    assert!(starts[0] != starts[1] && starts[1] != starts[2] && starts[0] != starts[2]);
}

/// What a run of [`a_process_prints_what_tells_its_seed_apart`] prints
/// before its three numbers.
const PRINTED: &str = "what tells the seed of this process apart: ";

/// A fingerprint of each word of the seed: the word under std's hasher
/// with no key, which gives one word the same number in every process.
fn telling(seed: &Seed) -> [u64; 3] {
    [seed.number, seed.bytes, seed.finish]
        .map(|word| BuildHasherDefault::<DefaultHasher>::default().hash_one(word))
}

/// Prints a fingerprint of each word of the seed that a map of the
/// process hashes under. It is run by
/// [`two_processes_do_not_hash_a_key_alike`], in processes of their own.
#[test]
#[ignore = "run by `two_processes_do_not_hash_a_key_alike`, in a process of its own"]
fn a_process_prints_what_tells_its_seed_apart() {
    let seed = Seeding::default().seed;
    assert!(std::ptr::eq(seed, Seed::of_the_process()));
    let [number, bytes, finish] = telling(seed);
    println!("{PRINTED}{number:016x} {bytes:016x} {finish:016x}.");
}

/// What holds the hasher is that the seed is of the process and not of the
/// program: of three runs of this test's own binary, no word of the seed
/// their maps hash under is the same in all three.
#[test]
#[cfg(not(miri))]
fn two_processes_do_not_hash_a_key_alike() {
    let seed = || {
        let binary = std::env::current_exe().expect("the path of the test binary");
        let run = std::process::Command::new(binary)
            .args(["--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .arg("seeded::tests::a_process_prints_what_tells_its_seed_apart")
            .output()
            .expect("the test binary runs");
        assert!(run.status.success(), "{run:?}");
        let printed = String::from_utf8(run.stdout).expect("text");
        let after = printed.split(PRINTED).nth(1).expect("the seed is told");
        let words: Vec<u64> = (after.split('.').next().expect("three numbers"))
            .split(' ')
            .map(|word| u64::from_str_radix(word, 16).expect("sixteen digits"))
            .collect();
        <[u64; 3]>::try_from(words).expect("three numbers")
    };
    let seeds = [seed(), seed(), seed()];
    for word in 0..3 {
        let [first, second, third] = seeds.map(|seed| seed[word]);
        assert!(first != second || second != third, "word {word}");
    }
    // In this process it is one seed, however often it is asked for.
    assert_eq!(
        telling(Seed::of_the_process()),
        telling(Seed::of_the_process())
    );
    assert!(std::ptr::eq(Seed::of_the_process(), Seed::of_the_process()));
}

/// A map and a set under the hasher keep what they are given.
#[test]
fn a_map_under_the_hasher_keeps_its_keys() {
    let mut rng = Rng(0x5EED_0006);
    let mut kept = map::<Vec<u8>, usize>(0);
    let mut seen = set::<(u32, u16)>(0);
    let keys: Vec<Vec<u8>> = (0..20_000)
        .map(|count: usize| [&rng.bytes(count % 50)[..], &count.to_le_bytes()[..]].concat())
        .collect();
    for (count, key) in keys.iter().enumerate() {
        assert_eq!(kept.insert(key.clone(), count), None);
        assert!(seen.insert((count as u32 / 300, count as u16 % 300)));
    }
    assert_eq!((kept.len(), seen.len()), (20_000, 20_000));
    for (count, key) in keys.iter().enumerate() {
        assert_eq!(kept.get(key), Some(&count));
        assert!(seen.contains(&(count as u32 / 300, count as u16 % 300)));
    }
    assert!(!kept.contains_key(&b"no key"[..]));
}
