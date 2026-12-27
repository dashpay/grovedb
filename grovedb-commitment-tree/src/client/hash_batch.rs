//! Hashes many pairs of tree nodes at once.
//!
//! `MerkleHashOrchard::combine` adds curve points in a form that needs no field
//! inversion but many multiplications. Hashing pairs side by side shares one
//! inversion between them, which allows the cheaper affine additions. All inputs
//! are public, so the time may depend on them.

use std::{
    panic::resume_unwind,
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
    thread::Builder,
};

use ff::{Field, PrimeField};
use group::Curve;
use incrementalmerkletree::{Hashable, Level};
use orchard::tree::MerkleHashOrchard;
use pasta_curves::{
    arithmetic::{Coordinates, CurveAffine, CurveExt},
    pallas::{Affine, Base, Point},
};
use sinsemilla::{Q_PERSONALIZATION, SINSEMILLA_S};

use super::SHARD_HEIGHT;
use crate::commitment_frontier::merkle_hash_from_bytes;

const MAX_BATCH: usize = 256;
/// Below this, sharing an inversion does not pay.
const MIN_BATCH: usize = 16;
/// 10 bits of level and 255 of each child, 10 bits per word.
const WORDS: usize = 52;
/// The curve point of every word.
static S: [(Base, Base); 1 << 10] = SINSEMILLA_S;

type Pair = [MerkleHashOrchard; 2];

/// The root of every group of `1 << SHARD_HEIGHT` leaves.
pub(super) fn shard_roots(
    leaves: Vec<MerkleHashOrchard>,
    threads: usize,
) -> Vec<MerkleHashOrchard> {
    (0..SHARD_HEIGHT).fold(leaves, |hashes, level| {
        combine_pairs(level.into(), hashes.as_chunks().0, threads)
    })
}

/// `MerkleHashOrchard::combine` for every pair, on up to `threads` threads.
pub(super) fn combine_pairs(
    level: Level,
    pairs: &[Pair],
    threads: usize,
) -> Vec<MerkleHashOrchard> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let size = pairs.len().div_ceil(threads.max(1));
    let size = size.clamp(2 * MIN_BATCH, MAX_BATCH);
    let q = start();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(batch) = pairs.chunks(size).nth(i) else {
                return done;
            };
            done.push((i, combine_batch(level, batch, &q)));
        }
    };
    let mut done = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads.min(pairs.len().div_ceil(size)))
            .map_while(|_| Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut done = work();
        for other in others {
            done.extend(other.join().unwrap_or_else(|panic| resume_unwind(panic)));
        }
        done
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().flat_map(|(_, hashes)| hashes).collect()
}

/// The point every hash starts from.
fn start() -> Affine {
    static START: LazyLock<Affine> = LazyLock::new(|| {
        Point::hash_to_curve(Q_PERSONALIZATION)(b"z.cash:Orchard-MerkleCRH").to_affine()
    });
    *START
}

/// Checks one hash of the batch, and leaves all of them to `orchard` if it differs.
fn combine_batch(level: Level, pairs: &[Pair], q: &Affine) -> Vec<MerkleHashOrchard> {
    let combine = |[left, right]: &Pair| MerkleHashOrchard::combine(level, left, right);
    if pairs.len() >= MIN_BATCH
        && let Some(hashes) = combine_affine(level, pairs, q)
        && hashes.first() == pairs.first().map(combine).as_ref()
    {
        return hashes;
    }
    pairs.iter().map(combine).collect()
}

/// `None` if some addition meets two points with the same x, which these
/// formulas do not cover.
fn combine_affine(level: Level, pairs: &[Pair], q: &Affine) -> Option<Vec<MerkleHashOrchard>> {
    let q = Option::<Coordinates<_>>::from(q.coordinates())?;
    let messages: Vec<_> = pairs.iter().map(|pair| words(level, pair)).collect();
    let mut points: Vec<(Base, Base)> = vec![(*q.x(), *q.y()); pairs.len()];
    let mut inverses = vec![Base::ZERO; pairs.len()];
    let mut sums = vec![(Base::ZERO, Base::ZERO); pairs.len()];
    let mut scratch = Vec::with_capacity(pairs.len());
    for step in 0..WORDS {
        // point = (point + S(word)) + point, without the y of the first sum.
        let s = |i: usize| S[messages[i][step] as usize];
        for (i, inverse) in inverses.iter_mut().enumerate() {
            *inverse = s(i).0 - points[i].0;
        }
        invert_all(&mut inverses, &mut scratch)?;
        for (i, inverse) in inverses.iter_mut().enumerate() {
            let ((sx, sy), (x, y)) = (s(i), points[i]);
            let slope = (sy - y) * *inverse;
            let sum_x = slope.square() - x - sx;
            sums[i] = (slope, sum_x);
            *inverse = x - sum_x;
        }
        invert_all(&mut inverses, &mut scratch)?;
        for (i, inverse) in inverses.iter().enumerate() {
            let ((slope, sum_x), (x, y)) = (sums[i], points[i]);
            let slope = y.double() * inverse - slope;
            let new_x = slope.square() - x - sum_x;
            points[i] = (new_x, slope * (x - new_x) - y);
        }
    }
    points
        .iter()
        .map(|(x, _)| merkle_hash_from_bytes(&x.to_repr()))
        .collect()
}

fn words(level: Level, pair: &Pair) -> [u16; WORDS] {
    let mut words = [0; WORDS];
    let mut out = words.iter_mut();
    let (mut pending, mut bits) = (u32::from(u8::from(level)), 10);
    for child in pair {
        for (i, byte) in child.to_bytes().into_iter().enumerate() {
            pending |= u32::from(byte) << bits;
            // The field has 255 bits, so the last bit of a child is always zero.
            bits += if i == 31 { 7 } else { 8 };
            while bits >= 10 {
                if let Some(word) = out.next() {
                    *word = (pending & 0x3ff) as u16;
                }
                pending >>= 10;
                bits -= 10;
            }
        }
    }
    words
}

/// Inverts every value with one field inversion. `None` if one of them is zero.
fn invert_all(values: &mut [Base], scratch: &mut Vec<Base>) -> Option<()> {
    scratch.clear();
    let mut product = Base::ONE;
    for value in values.iter() {
        scratch.push(product);
        product *= value;
    }
    let mut inverse = Option::<Base>::from(product.invert())?;
    for (value, before) in values.iter_mut().zip(scratch.iter()).rev() {
        let inverted = inverse * before;
        inverse *= *value;
        *value = inverted;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::test_leaf;

    fn hash(bytes: [u8; 32]) -> MerkleHashOrchard {
        merkle_hash_from_bytes(&bytes).unwrap()
    }

    fn one_by_one(level: Level, pairs: &[Pair]) -> Vec<MerkleHashOrchard> {
        let combine = |[l, r]: &Pair| MerkleHashOrchard::combine(level, l, r);
        pairs.iter().map(combine).collect()
    }

    #[test]
    fn batches_match_orchard_at_every_level() {
        let mut values = vec![
            MerkleHashOrchard::empty_leaf(),
            hash(Base::ZERO.to_repr()),
            hash(Base::ONE.to_repr()),
            hash((-Base::ONE).to_repr()),
            hash(Base::from(0x3ff).to_repr()),
        ];
        values.extend((0..12).map(|i| hash(test_leaf(i))));
        for level in 0..32 {
            let level = Level::from(level);
            values.push(MerkleHashOrchard::empty_root(level));
            let n = values.len();
            let pairs: Vec<_> = (0..3 * n)
                .map(|i| [values[i % n], values[(i * 7 + i / n) % n]])
                .collect();
            assert_eq!(
                combine_affine(level, &pairs, &start()),
                Some(one_by_one(level, &pairs))
            );
            assert_eq!(combine_pairs(level, &pairs, 1), one_by_one(level, &pairs));
        }
    }

    #[test]
    fn a_batch_that_cannot_be_trusted_is_left_to_orchard() {
        let level = Level::from(3);
        let pairs: Vec<_> = (0..MIN_BATCH as u64)
            .map(|i| [hash(test_leaf(i)), hash(test_leaf(i + 100))])
            .collect();
        let expected = one_by_one(level, &pairs);
        // The first word is the level, so this start meets a point with the same x.
        let (x, y) = S[3];
        let same_x = Option::from(Affine::from_xy(x, y)).unwrap();
        assert_eq!(combine_affine(level, &pairs, &same_x), None);
        assert_eq!(combine_batch(level, &pairs, &same_x), expected);

        let wrong = Option::from(Affine::from_xy(S[4].0, S[4].1)).unwrap();
        assert_ne!(
            combine_affine(level, &pairs, &wrong),
            Some(expected.clone())
        );
        assert_eq!(combine_batch(level, &pairs, &wrong), expected);
    }

    #[test]
    fn order_is_kept_for_any_length_and_thread_count() {
        let level = Level::from(0);
        let pairs: Vec<_> = (0..2 * MAX_BATCH as u64 + 3)
            .map(|i| [hash(test_leaf(2 * i)), hash(test_leaf(2 * i + 1))])
            .collect();
        let expected = one_by_one(level, &pairs);
        for len in [
            0,
            1,
            MIN_BATCH - 1,
            MIN_BATCH,
            MAX_BATCH,
            MAX_BATCH + 1,
            pairs.len(),
        ] {
            for threads in [1, 2, 8] {
                assert_eq!(
                    combine_pairs(level, &pairs[..len], threads),
                    expected[..len]
                );
            }
        }
    }

    #[test]
    fn a_zero_is_reported_and_other_values_are_inverted() {
        let mut values: Vec<_> = (1..40).map(Base::from).collect();
        invert_all(&mut values, &mut Vec::new()).unwrap();
        for (i, inverse) in values.iter().enumerate() {
            assert_eq!(*inverse * Base::from(i as u64 + 1), Base::ONE);
        }
        values[7] = Base::ZERO;
        assert_eq!(invert_all(&mut values, &mut Vec::new()), None);
    }
}
