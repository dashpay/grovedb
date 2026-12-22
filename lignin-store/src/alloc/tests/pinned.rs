//! The versions that pins are on ([`Pinned`]), and the exact test of
//! `transactions.md` PV3 on them.

use std::collections::BTreeSet;

use super::*;

/// The answer with a bound of `from` and a pin on each version of `pins`.
fn pinned(from: u64, pins: &[u64]) -> Pinned {
    let mut pinned = Pinned::from_oldest(version(from));
    for &pin in pins {
        pinned.add(version(pin));
    }
    pinned
}

fn sees(pinned: &Pinned, born: u64, superseded: Option<u64>) -> bool {
    pinned.sees(version(born), superseded.map(version))
}

#[test]
fn an_answer_of_the_oldest_pin_alone_is_the_simple_test() {
    let oldest = Pinned::from_oldest(version(5));
    assert_eq!((oldest.from(), oldest.oldest()), (version(5), version(5)));
    assert!(oldest.below().is_empty());
    // Superseded at or below the oldest pin: no pin sees it.
    assert!(!sees(&oldest, 1, Some(3)));
    assert!(!sees(&oldest, 1, Some(5)));
    assert!(!sees(&oldest, 5, Some(5)));
    // Superseded above it, or not at all: a pin can.
    assert!(sees(&oldest, 1, Some(6)));
    assert!(sees(&oldest, 6, Some(7)));
    assert!(sees(&oldest, 1, None));
    assert!(sees(&oldest, 9, None));
    assert!(!oldest.holds(version(4)));
    assert!(oldest.holds(version(5)) && oldest.holds(version(9)));
}

#[test]
fn pins_are_kept_in_order_each_once_and_only_below_the_bound() {
    let mut answer = Pinned::from_oldest(version(9));
    for pin in [7, 3, 9, 7, 12, 3, 5] {
        answer.add(version(pin));
    }
    assert_eq!(answer.below(), [version(3), version(5), version(7)]);
    assert_eq!((answer.from(), answer.oldest()), (version(9), version(3)));
    for held in [3, 5, 7, 9, 10] {
        assert!(answer.holds(version(held)), "{held}");
    }
    for free in [1, 2, 4, 6, 8] {
        assert!(!answer.holds(version(free)), "{free}");
    }

    answer.reset(version(4));
    assert!(answer.below().is_empty());
    assert_eq!((answer.from(), answer.oldest()), (version(4), version(4)));
    assert_eq!(answer, Pinned::from_oldest(version(4)));
}

#[test]
fn a_version_between_two_pins_that_neither_can_see_is_unseen() {
    // A snapshot on 2, another on 6, and the latest version is 9.
    let answer = pinned(9, &[2, 6]);
    // Born after the first pin and superseded at or before the second.
    assert!(!sees(&answer, 3, Some(5)));
    assert!(!sees(&answer, 3, Some(6)));
    // Born after the second and superseded by now.
    assert!(!sees(&answer, 7, Some(9)));
    // What the pins read.
    assert!(sees(&answer, 1, Some(3)));
    assert!(sees(&answer, 2, Some(3)));
    assert!(sees(&answer, 4, Some(7)));
    assert!(sees(&answer, 6, Some(7)));
    // What was superseded at or below the oldest pin.
    assert!(!sees(&answer, 1, Some(2)));
    // What a pin that is taken from now on can read.
    assert!(sees(&answer, 7, Some(10)));
    assert!(sees(&answer, 9, None));
}

/// Every answer over a few versions, against the rule read off its words:
/// a page version is seen if a version in its range is pinned or can come
/// to be.
#[test]
fn the_exact_test_is_what_a_pin_can_see() {
    const VERSIONS: u64 = 7;
    let mut checked = 0;
    for from in 0..=VERSIONS {
        for pins in 0..1u32 << VERSIONS {
            let below: BTreeSet<u64> = (0..VERSIONS)
                .filter(|pin| pins & 1 << pin != 0 && *pin < from)
                .collect();
            let listed: Vec<u64> = (0..VERSIONS).filter(|pin| pins & 1 << pin != 0).collect();
            let answer = pinned(from, &listed);
            let expected: Vec<_> = below.iter().copied().map(version).collect();
            assert_eq!(answer.below(), expected);
            for born in 0..=VERSIONS + 1 {
                for superseded in born + 1..=VERSIONS + 2 {
                    let can = (born..superseded).any(|at| at >= from || below.contains(&at));
                    assert_eq!(
                        sees(&answer, born, Some(superseded)),
                        can,
                        "from {from}, pins {below:?}, born {born}, superseded {superseded}"
                    );
                    checked += 1;
                }
                assert!(sees(&answer, born, None));
            }
        }
    }
    assert_eq!(checked, 8 * 128 * 45);
}

#[test]
fn whoever_knows_the_oldest_pin_alone_answers_with_it() {
    let registry = Registry::default();
    registry.publish(4);
    let early = registry.pin();
    registry.publish(8);
    let _late = registry.pin();
    registry.publish(9);

    // The registry lists no pin: its answer is its oldest pin.
    let mut answer = Pinned::from_oldest(version(1));
    answer.add(CommitVersion::EMPTY);
    registry.pinned(&mut answer);
    assert_eq!(answer, Pinned::from_oldest(version(4)));
    assert_eq!(answer.oldest(), registry.oldest_pin());

    registry.unpin(early);
    registry.pinned(&mut answer);
    assert_eq!(answer, Pinned::from_oldest(version(8)));
}
