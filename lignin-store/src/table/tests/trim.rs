//! The trim by the versions that pins are on (T11): which links go, for
//! every chain of a few links and every set of pins, and the table's trim
//! against that.

use super::{
    model::{stays_under, ModelTable, Rng},
    *,
};
use crate::alloc::Pinned;

/// The chain as the model of the table holds it, on page 1, or `None` if
/// the table does not take its links in this order (T4).
fn model_of(chain: &[Link]) -> Option<ModelTable> {
    let mut model = ModelTable::default();
    chain
        .iter()
        .all(|link| model.push(1, *link).is_ok())
        .then_some(model)
}

/// A block of its own for the link at `at` of a chain.
fn block(at: usize) -> BlockLocation {
    super::at(1, 20 + 64 * at as u64)
}

/// Every chain of up to `len` links that the table takes, with a block of
/// its own for each link, the first version 1, and each later version the
/// one before it or the next.
fn every_chain(len: usize) -> Vec<Vec<Link>> {
    let mut all = vec![Vec::new()];
    let mut first = 0;
    for _ in 0..len {
        let end = all.len();
        for longest in first..end {
            let chain = all[longest].clone();
            let newest = chain.last().map_or(0, |link: &Link| link.version.get());
            for born in newest.max(1)..=newest + 1 {
                let here = block(chain.len());
                for link in [base(born, here), delta(born, here), free(born)] {
                    let longer: Vec<Link> = chain.iter().copied().chain([link]).collect();
                    if model_of(&longer).is_some() {
                        all.push(longer);
                    }
                }
            }
        }
        first = end;
    }
    all
}

/// The answer about the pins with the bound `from` and a pin on each of
/// the versions below it whose bit is set in `pins`.
fn pinned_on(pins: u64, from: u64) -> Pinned {
    let mut pinned = Pinned::from_oldest(version(from));
    for raw in (0..from).filter(|raw| pins >> raw & 1 == 1) {
        pinned.add(version(raw));
    }
    pinned
}

/// The versions a reader can be on while the pins are as `pinned` says, up
/// to one above `newest`.
fn readers(pinned: &Pinned, newest: u64) -> Vec<CommitVersion> {
    let later = (pinned.from().get()..=newest + 1).map(version);
    pinned.below().iter().copied().chain(later).collect()
}

/// What a trim by `pinned` leaves of `chain` and what it removes, by the
/// rule the table uses, each from the oldest link.
fn left_by_plan(chain: &[Link], pinned: &Pinned) -> (Vec<Link>, Vec<Link>) {
    let mut goes = Vec::new();
    let gone = trim_plan(chain, pinned, &mut goes);
    assert_eq!(gone, goes.iter().filter(|goes| **goes).count());
    let stays = stays_under(chain, pinned);
    for at in 0..chain.len() {
        assert_eq!(
            goes[at], !stays[at],
            "{chain:?} under {pinned:?}: the link at {at}"
        );
    }
    let mut goes = goes.into_iter();
    (chain.iter().copied()).partition(|_| !goes.next().expect("an answer for each link"))
}

/// Whether `left` is in the order of T4 and gives each reader that can be
/// under `pinned` what `chain` gives it.
fn serves(chain: &ModelTable, left: &[Link], pinned: &Pinned, newest: u64) -> bool {
    let Some(left) = model_of(left) else {
        return false;
    };
    readers(pinned, newest)
        .into_iter()
        .all(|at| left.read(1, at) == chain.read(1, at))
}

/// What the trims of a set of chains came to.
#[derive(Debug, Default)]
struct Met {
    trims: usize,
    /// Trims under a pin below the bound.
    pinned: usize,
    /// Those that removed a link and left one that a trim with no pin
    /// removes: a link between two readers went.
    between: usize,
    /// Trims that left a free link under a newer link.
    free_left: usize,
    /// Trims that left a base image no reader is given, between two free
    /// links.
    spare: usize,
    /// Trims that left the chain as it was, and those that left no link.
    untouched: usize,
    vacant: usize,
}

/// Checks what a trim by `pinned` leaves of `chain`:
///
/// - the order of T4, and for each reader what it was given before;
/// - with no pin below the bound, what the simple test leaves; and with
///   any, that at its end, link for link;
/// - below that, only links that a pinned reader finds, but for one base
///   image between two free links.
fn check(chain: &[Link], pinned: &Pinned, met: &mut Met) -> (Vec<Link>, Vec<Link>) {
    let newest = chain.last().map_or(0, |link| link.version.get());
    let model = model_of(chain).expect("a chain the table takes");
    let (left, gone) = left_by_plan(chain, pinned);
    assert!(
        serves(&model, &left, pinned, newest),
        "{chain:?} under {pinned:?} leaves {left:?}"
    );

    let mut simple = model.clone();
    simple.trim(1, pinned.from());
    let simple = simple.chain(1);
    assert!(
        left.ends_with(simple),
        "{chain:?} under {pinned:?} leaves {left:?}, and the simple test {simple:?}"
    );
    if pinned.below().is_empty() {
        assert_eq!(left, simple, "{chain:?} at {}", pinned.from());
    }

    // What is left below the links of the simple test.
    let mut under = &left[..left.len() - simple.len()];
    if under.last().is_some_and(|link| link.kind == LinkKind::Free)
        && under.last().is_some_and(|top| top.version <= pinned.from())
        && simple.first().is_none_or(|next| {
            next.version > pinned.from() || matches!(next.kind, LinkKind::Delta(_))
        })
        && !(pinned.below().iter()).any(|pin| {
            model
                .chain(1)
                .iter()
                .rfind(|link| link.version <= *pin)
                .is_some_and(|found| found == under.last().expect("a link"))
        })
    {
        // The free link at the top, which the simple test removes and
        // which stays over older links.
        under = &under[..under.len() - 1];
    }
    let mut spare = 0;
    for (at, link) in under.iter().enumerate() {
        let found = pinned.below().iter().any(|pin| match link.kind {
            LinkKind::Free => {
                model.chain(1).iter().rfind(|link| link.version <= *pin) == Some(link)
            }
            _ => (model.read(1, *pin))
                .is_some_and(|(_, blocks)| blocks.contains(&link.location().expect("a block"))),
        });
        if !found {
            assert!(
                matches!(link.kind, LinkKind::Base(_))
                    && at > 0
                    && under[at - 1].kind == LinkKind::Free
                    && left
                        .get(at + 1)
                        .is_some_and(|next| next.kind == LinkKind::Free),
                "{chain:?} under {pinned:?} leaves {left:?}: no reader finds {link:?}"
            );
            spare += 1;
        }
    }
    assert!(spare <= 1, "{chain:?} under {pinned:?} leaves {left:?}");

    met.trims += 1;
    met.pinned += usize::from(!pinned.below().is_empty());
    met.between += usize::from(left.len() < chain.len() && left.len() > simple.len());
    met.free_left += usize::from(
        left.iter()
            .rev()
            .skip(1)
            .any(|link| link.kind == LinkKind::Free),
    );
    met.spare += spare;
    met.untouched += usize::from(left.len() == chain.len());
    met.vacant += usize::from(left.is_empty() && !chain.is_empty());
    (left, gone)
}

/// Every chain of up to six links, under every bound and every set of
/// pinned versions below it.
#[test]
fn a_trim_leaves_each_reader_what_it_was_given_and_nothing_else() {
    let mut met = Met::default();
    let chains = every_chain(6);
    for chain in &chains {
        let newest = chain.last().map_or(0, |link| link.version.get());
        for from in 0..=newest + 1 {
            for pins in 0..1u64 << from {
                check(chain, &pinned_on(pins, from), &mut met);
            }
        }
    }
    println!("{} chains, {met:?}", chains.len());
    assert_eq!((chains.len(), met.trims), (5_651, 310_113), "{met:?}");
    assert_eq!((met.pinned, met.between), (279_773, 185_052), "{met:?}");
    assert_eq!((met.free_left, met.spare), (42_802, 2_628), "{met:?}");
    assert!(met.untouched > 30_000 && met.vacant > 10_000, "{met:?}");
}

/// Drawn chains of up to nine links, with versions that skip, under drawn
/// pins. For each, every choice of the links below the top is tried: none
/// that serves every reader has fewer blocks than what the trim leaves.
#[test]
fn no_chain_that_serves_every_reader_has_fewer_blocks_than_a_trim_leaves() {
    let mut rng = Rng::new(0x7219);
    let mut met = Met::default();
    let (mut tried, mut fewer_links) = (0u64, 0);
    for _ in 0..12_000 {
        let mut chain: Vec<Link> = Vec::new();
        let mut born = 0;
        let len = 1 + rng.below(9) as usize;
        while chain.len() < len {
            born += rng.below(3);
            let here = block(chain.len());
            let link = match rng.below(8) {
                0..3 => base(born, here),
                3..7 => delta(born, here),
                _ => free(born),
            };
            if model_of(&[chain.as_slice(), &[link]].concat()).is_some() {
                chain.push(link);
            }
        }
        let from = rng.below(born + 2);
        let mut pinned = Pinned::from_oldest(version(from));
        for _ in 0..rng.below(5) {
            pinned.add(version(rng.below(born + 1)));
        }
        let (left, _) = check(&chain, &pinned, &mut met);

        let model = model_of(&chain).expect("a chain the table takes");
        let top = chain.iter().rposition(|link| {
            link.version <= pinned.from() && !matches!(link.kind, LinkKind::Delta(_))
        });
        let Some(top) = top else {
            assert_eq!(left, chain);
            continue;
        };
        // What the trim leaves from the top on, with the top or without.
        let kept_below = (left.iter())
            .take_while(|link| !chain[top..].contains(link))
            .count();
        let above = &left[kept_below..];
        let blocks = |links: &[Link]| {
            links
                .iter()
                .filter(|link| link.location().is_some())
                .count()
        };
        for choice in 0..1u32 << top {
            let chosen = (0..top).filter(|at| choice >> at & 1 == 1);
            let mut other: Vec<Link> = chosen.map(|at| chain[at]).collect();
            other.extend(above);
            tried += 1;
            if serves(&model, &other, &pinned, born) {
                assert!(
                    blocks(&other) >= blocks(&left),
                    "{chain:?} under {pinned:?}: {other:?} serves every reader with fewer \
                     blocks than {left:?}"
                );
                fewer_links += u64::from(other.len() < left.len());
            }
        }
    }
    println!("{met:?}, {tried} choices tried, {fewer_links} with fewer links");
    assert!(met.pinned > 6_000 && met.between > 1_500, "{met:?}");
    assert!(met.free_left > 2_000 && met.spare > 5, "{met:?}");
    assert_eq!(tried, 131_950);
}

/// The table removes the links that the rule says go: every chain of up
/// to four links on a page between two others, under every bound and set
/// of pins.
#[test]
fn the_table_trims_a_chain_to_what_the_rule_leaves() {
    let mut met = Met::default();
    let mut removed_blocks = 0;
    for chain in every_chain(4) {
        let newest = chain.last().map_or(0, |link| link.version.get());
        let model = model_of(&chain).expect("a chain the table takes");
        for from in 0..=newest + 1 {
            for pins in 0..1u64 << from {
                let pinned = pinned_on(pins, from);
                let (left, mut gone) = check(&chain, &pinned, &mut met);

                let table = PageTable::new();
                table.push(page(6), base(1, at(9, 20))).unwrap();
                table.push(page(8), base(1, at(9, 84))).unwrap();
                table.push(page(8), delta(2, at(9, 148))).unwrap();
                for link in &chain {
                    table.push(page(7), *link).unwrap();
                }
                let mut removed = vec![free(77)];
                let vacant = table.trim_by(page(7), &pinned, &mut removed);

                assert_eq!(chain_of(&table, 7), left, "{chain:?} under {pinned:?}");
                assert_eq!(vacant, left.is_empty());
                let freed = (gone.iter())
                    .filter(|link| link.kind == LinkKind::Free)
                    .map(|link| link.version)
                    .max();
                assert_eq!(table.trimmed_free(), freed, "{chain:?} under {pinned:?}");
                gone.retain(|link| link.location().is_some());
                gone.push(free(77));
                gone.reverse();
                assert_eq!(removed, gone, "{chain:?} under {pinned:?}");
                removed_blocks += gone.len() - 1;

                assert_eq!(table.links(), 3 + left.len() as u64);
                assert_eq!(table.pages(), 2 + u64::from(!left.is_empty()));
                assert_eq!(table.newest(page(7)), left.last().copied());
                for reader in readers(&pinned, newest) {
                    assert_eq!(
                        read_at(&table, 7, reader.get()),
                        model.read(1, reader),
                        "{chain:?} under {pinned:?} at {reader}"
                    );
                }
                assert_eq!(chain_of(&table, 6), [base(1, at(9, 20))]);
                assert_eq!(chain_of(&table, 8).len(), 2);

                // A second trim by the same answer removes nothing.
                let mut again = Vec::new();
                assert_eq!(table.trim_by(page(7), &pinned, &mut again), vacant);
                assert_eq!((chain_of(&table, 7), again), (left, Vec::new()));
            }
        }
    }
    println!("{met:?}, {removed_blocks} blocks removed");
    assert!(met.between > 500 && met.free_left > 100, "{met:?}");
    assert!(removed_blocks > 5_000, "{removed_blocks}");
}

/// A trim under readers gives the arena back the places of the links it
/// removes from the middle of a chain.
#[test]
fn the_arena_takes_back_the_places_of_links_removed_between_two_readers() {
    let table = PageTable::new();
    table.push(page(1), base(1, at(1, 20))).unwrap();
    let mut pinned = Pinned::from_oldest(version(1));
    let mut removed = Vec::new();
    let mut grown = 0;
    for round in 0..200u64 {
        let first = round * 100 + 2;
        // A reader stays on the first version of the round, which is a
        // base image and two deltas. Fifty versions follow it.
        table.push(page(1), base(first, at(2, 20 + first))).unwrap();
        for step in 1..=2 {
            let run = at(2, 4000 + 20 + first + step);
            table.push(page(1), delta(first, run)).unwrap();
        }
        for step in 1..=50 {
            let born = first + step;
            table.push(page(1), delta(born, at(3, 20 + born))).unwrap();
        }
        let image = first + 60;
        table.push(page(1), base(image, at(4, 20 + image))).unwrap();

        pinned.reset(version(image));
        pinned.add(version(1));
        pinned.add(version(first));
        assert!(!table.trim_by(page(1), &pinned, &mut removed));
        // The fifty deltas go, and what the round before left for its
        // reader and for the latest version, once that reader has let go.
        assert_eq!(removed.len(), if round == 0 { 50 } else { 54 });
        removed.clear();
        assert_eq!(table.links(), 5);
        assert_eq!(
            read_at(&table, 1, first).map(|(born, blocks)| (born, blocks.len())),
            Some((version(first), 3))
        );
        assert_eq!(read_at(&table, 1, 1), Some((version(1), vec![at(1, 20)])));
        if round == 0 {
            grown = table.memory_usage();
        }
    }
    assert_eq!(table.memory_usage(), grown);
}
