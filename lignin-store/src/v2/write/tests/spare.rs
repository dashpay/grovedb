//! Space given back by the rule: what the store has to spare (H4, H5).

use std::collections::BTreeSet;

use super::{inherit::open_at, marks::remove_tree, *};
use crate::v2::{mark::STANDS_DIR, space::PlaceState};

/// The free places of `store` that are holes.
fn holes(store: &Store) -> BTreeSet<Place> {
    let state = store.state();
    let space = state.ledger.space();
    (space.places(PlaceState::Free))
        .filter(|place| space.is_hole(*place))
        .collect()
}

/// What a cycle did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cycle {
    /// The places that were punched behind its hand-overs.
    punched: u64,
    /// The places that its write-backs were given and that were holes.
    into_holes: usize,
    /// The free places that no hole was made of, at its end.
    left: u64,
}

/// A store that lives in cycles, as a node does that keeps checkpoints.
struct Cycles {
    vfs: SimVfs,
    store: Store,
    /// The pages that the write-backs rewrite, in turn.
    pages: Vec<u32>,
    next: usize,
    salt: u8,
    /// How many checkpoints were made, and how many are kept.
    made: usize,
    keep: usize,
}

impl Cycles {
    /// A store with `pages` pages to rewrite, a commit, and no
    /// checkpoint, that keeps `keep`.
    fn new(seed: u64, pages: u32, keep: usize) -> Self {
        let vfs = sim(seed);
        let store = made(&vfs, in_order());
        store
            .commit(&group(MADE_AT + 1, &[]), None)
            .expect("a commit");
        let (made, pages) = write_back(&store, MADE_AT + 1, &[], pages, &[], 1).expect("pages");
        drop(made.hand_over().expect("a hand-over"));
        Self {
            vfs,
            store,
            pages,
            next: 0,
            salt: 1,
            made: 0,
            keep,
        }
    }

    fn name(n: usize) -> PathBuf {
        PathBuf::from(format!("/checkpoint-{n}"))
    }

    /// One cycle: `backs` write-backs that rewrite `width` pages each,
    /// every one handed over and followed by the call that gives back
    /// what is to spare, or with `all` whatever is free; then a
    /// checkpoint, and the oldest of more than are kept is removed.
    fn cycle(&mut self, backs: usize, width: usize, all: bool) -> Cycle {
        let mut cycle = Cycle::default();
        for _ in 0..backs {
            let rewrite: Vec<u32> = (0..width)
                .map(|at| self.pages[(self.next + at) % self.pages.len()])
                .collect();
            self.next = (self.next + width) % self.pages.len();
            self.salt = self.salt.wrapping_add(1);
            let were_holes = holes(&self.store);
            let (made, _) = write_back(&self.store, MADE_AT + 1, &rewrite, 0, &[], self.salt)
                .expect("a write-back");
            drop(made.hand_over().expect("a hand-over"));
            let view = self.store.view();
            cycle.into_holes += (rewrite.iter())
                .map(|number| view.table().place(page(*number)).expect("a place"))
                .filter(|place| were_holes.contains(place))
                .count();
            drop(view);
            let given = match all {
                true => self.store.give_back(usize::MAX),
                false => self.store.give_back_spare(),
            }
            .expect("holes");
            cycle.punched += given.places;
            cycle.left = given.left;
        }
        drop((self.store.checkpoint(&Self::name(self.made))).expect("a checkpoint"));
        self.made += 1;
        if self.made > self.keep {
            remove_tree(&self.vfs, &Self::name(self.made - 1 - self.keep));
        }
        cycle
    }
}

#[test]
fn over_cycles_that_are_alike_nothing_is_punched_that_the_next_cycle_takes() {
    // Three checkpoints are kept, and each cycle rewrites fifteen pages
    // of sixty in three write-backs.
    let mut cycles = Cycles::new(61, 60, 3);
    let lived: Vec<Cycle> = (0..14).map(|_| cycles.cycle(3, 5, false)).collect();
    for (at, cycle) in lived.iter().enumerate() {
        assert_eq!((cycle.punched, cycle.into_holes), (0, 0), "cycle {at}");
    }
    // Free places there are, behind every cycle once the oldest
    // checkpoints go: they are what the next cycle is given.
    assert!(lived[5..].iter().all(|cycle| cycle.left > 0), "{lived:?}");

    // The same life with every free place punched behind each hand-over:
    // the write-backs are given what was just punched.
    let mut eager = Cycles::new(61, 60, 3);
    let lived: Vec<Cycle> = (0..14).map(|_| eager.cycle(3, 5, true)).collect();
    assert!(
        lived[5..].iter().all(|cycle| cycle.punched > 0),
        "{lived:?}"
    );
    assert!(
        lived[5..].iter().all(|cycle| cycle.into_holes > 0),
        "{lived:?}"
    );
}

#[test]
fn the_room_of_a_cycle_that_was_heavier_than_those_behind_it_goes_back() {
    // Cycles of six pages, and one of forty among them.
    let mut cycles = Cycles::new(62, 60, 3);
    let lived: Vec<Cycle> = (0..14)
        .map(|at| match at {
            5 => cycles.cycle(2, 20, false),
            _ => cycles.cycle(2, 3, false),
        })
        .collect();
    // While checkpoints stand that hold what the heavy cycle rewrote,
    // nothing is free and nothing is punched.
    assert!(
        lived[..8].iter().all(|cycle| cycle.punched == 0),
        "{lived:?}"
    );
    // The last of them goes three cycles later: what the store then has
    // free beyond what a light cycle takes goes back, most of the forty.
    assert!(lived[8].punched >= 30, "{lived:?}");
    let back: u64 = lived.iter().map(|cycle| cycle.punched).sum();
    assert_eq!(cycles.store.stats().holes, back);
    // What stays unpunched is what a light cycle takes: its six pages
    // and the page of a pin's table, give or take what a hand-over just
    // freed.
    assert!(lived[8..].iter().all(|cycle| cycle.left <= 9), "{lived:?}");
}

#[test]
fn with_no_checkpoint_the_places_of_a_write_back_stay_and_the_rest_goes_back() {
    let vfs = sim(63);
    let store = made(&vfs, in_order());
    store
        .commit(&group(MADE_AT + 1, &[]), None)
        .expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 1, &[], 30, &[], 1).expect("pages");
    drop(made.hand_over().expect("a hand-over"));
    // Nothing is free yet.
    let given = store.give_back_spare().expect("holes");
    assert_eq!((given.places, given.left), (0, 0));

    // A write-back of five pages frees five places: as many as it took,
    // so they stay.
    let (made, _) = write_back(&store, MADE_AT + 1, &new[..5], 0, &[], 2).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let given = store.give_back_spare().expect("holes");
    assert_eq!((given.places, given.left), (0, 5));

    // One of two pages that gives twenty up: its two places stay, and
    // the rest goes back, the highest first.
    let (made, _) =
        write_back(&store, MADE_AT + 1, &new[..2], 0, &new[10..], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let given = store.give_back_spare().expect("holes");
    assert_eq!((given.places, given.left), (23, 2));
    let free = holes(&store);
    let kept: Vec<Place> = {
        let state = store.state();
        let space = state.ledger.space();
        (space.places(PlaceState::Free))
            .filter(|place| !space.is_hole(*place))
            .collect()
    };
    assert_eq!((free.len(), kept.len()), (23, 2));
    assert!(kept
        .iter()
        .all(|place| place < free.first().expect("a hole")));
    // The next write-back of two is given the two.
    let (made, _) = write_back(&store, MADE_AT + 1, &new[..2], 0, &[], 4).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let view = store.view();
    let written: Vec<Place> = (new[..2].iter())
        .map(|number| view.table().place(page(*number)).expect("a place"))
        .collect();
    drop(view);
    assert_eq!(written, kept);
    drop(store);

    // An open knows of no hole and of no count: the first call behind it
    // punches what is free.
    let store = open(&vfs, in_order()).expect("the store");
    let given = store.give_back_spare().expect("holes");
    assert_eq!((given.places, given.left), (25, 0));
}

#[test]
fn a_session_that_has_not_made_two_checkpoints_punches_nothing_while_one_stands() {
    let mut cycles = Cycles::new(64, 60, 3);
    // No checkpoint stands while the first cycle writes: the places of a
    // write-back stay.
    let first = cycles.cycle(2, 4, false);
    assert_eq!((first.punched, first.left), (0, 4));

    // One stands now, made in this session, and the session knows no
    // cycle yet. Thirty pages are rewritten twice and two of them once
    // more: the places of the first rewriting, which the checkpoint
    // does not hold, are free, far more than a write-back takes, and
    // they stay.
    let thirty: Vec<u32> = cycles.pages[20..50].to_vec();
    for (salt, width) in [(20, 30), (21, 30), (22, 2)] {
        let (made, _) = write_back(&cycles.store, MADE_AT + 1, &thirty[..width], 0, &[], salt)
            .expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    let given = cycles.store.give_back_spare().expect("holes");
    assert_eq!(given.places, 0);
    assert!(given.left >= 30, "{given:?}");

    // With the second checkpoint the session knows a cycle, this heavy
    // one: less is free than it took, and nothing goes back, in the
    // light cycle behind it either.
    let second = cycles.cycle(1, 2, false);
    let third = cycles.cycle(1, 2, false);
    assert_eq!((second.punched, third.punched), (0, 0));
    // The cycle between the two newest checkpoints is a light one now:
    // what the heavy one left free goes back.
    let fourth = cycles.cycle(1, 2, false);
    assert!(fourth.punched >= 12, "{fourth:?}");
    assert!(fourth.left <= 4, "{fourth:?}");

    // Behind an open the checkpoints stand and the session has made
    // none: nothing is punched, though an open knows of no hole and so
    // has everything free that was punched before.
    let Cycles {
        vfs,
        store,
        pages,
        next,
        salt,
        made,
        keep,
    } = cycles;
    drop(store);
    let store = open(&vfs, in_order()).expect("the store");
    let mut cycles = Cycles {
        vfs,
        store,
        pages,
        next,
        salt,
        made,
        keep,
    };
    let fifth = cycles.cycle(1, 2, false);
    assert_eq!(fifth.punched, 0);
    assert!(fifth.left >= 12, "{fifth:?}");
}

#[test]
fn a_making_that_fails_with_its_names_in_the_checkpoint_is_no_making_for_the_count() {
    // How many free places the rule leaves while a checkpoint stands.
    let kept = |store: &Store| store.state().ledger.kept_unpunched(true);
    let third = Cycles::name(2);
    let mut with_its_names = 0;
    // Every operation of the making of a third checkpoint is refused in
    // turn.
    for op in 1.. {
        // Two checkpoints of the session, four places taken between
        // their makings, and six since the newest.
        let mut cycles = Cycles::new(65, 60, 3);
        cycles.cycle(1, 4, false);
        cycles.cycle(1, 4, false);
        let (store, vfs) = (&cycles.store, &cycles.vfs);
        let (made, _) = write_back(store, MADE_AT + 1, &cycles.pages[30..36], 0, &[], 40)
            .expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        let before_it = kept(store).expect("two makings");

        let before = vfs.stats();
        vfs.add_rule(FaultRule::new(Fault::Eio).from_op(before.ops + op).times(1));
        let made = store.checkpoint(&third);
        let fell = vfs.stats().faults > before.faults;
        vfs.clear_rules();
        if !fell {
            made.expect("a checkpoint that no fault met");
            break;
        }
        let failed = made.is_err();
        drop(made);
        // The call failed and the session goes on, with the names of
        // the marker in the checkpoint: at a sync behind their rename,
        // or at the open of the store that was made.
        let named = vfs.read_dir(&third.join(STANDS_DIR)).is_ok();
        if !failed || !named || store.ended().is_some() {
            continue;
        }
        with_its_names += 1;
        let at = format!("operation {op}");
        // The checkpoint is there, and its pin stands behind a look.
        drop(open_at(vfs, &third).expect("the checkpoint"));
        store.give_back(0).expect("a look");
        let pins = store.epoch_pins();
        assert_eq!(pins.len(), 3, "{at}");
        assert!(
            pins.iter().any(|pin| pin.marker.as_ref() == Some(&third)),
            "{at}"
        );
        // The count goes on from the making before the call: the table
        // of its pin was taken since then, and so are the four places
        // of the next write-back. A making that was counted here would
        // leave the count where it was at the call.
        let behind_it = kept(store).expect("two makings");
        assert!(behind_it > before_it, "{at}: {before_it} {behind_it}");
        let (made, _) = write_back(store, MADE_AT + 1, &cycles.pages[40..44], 0, &[], 41)
            .expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
        assert_eq!(kept(store), Some(behind_it + 4), "{at}");
    }
    eprintln!(
        "the making of a checkpoint that a fault meets: {with_its_names} failed with the names of \
         the marker in the checkpoint"
    );
    assert!(with_its_names > 2, "{with_its_names}");
}
