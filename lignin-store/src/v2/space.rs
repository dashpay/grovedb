//! Which places of the page files are free, as state.
//!
//! A place is in one of three states:
//!
//! | State | Means |
//! | --- | --- |
//! | taken | Something that a crash keeps names the place: the table as the base and the durable records of the journal leave it, the pages the base itself lies in, or a pin. |
//! | held | Nothing that a crash keeps names the place, and the store that runs must not write it yet: it was given to a session, a commit adopted it and no record covers that commit, a state of the table that is still held names it, or a manifest that names it is not known to be durable. |
//! | free | It may be given out, and so written or punched. |
//!
//! Of the free places the account knows which are **holes**: those that
//! were punched out of their file since the account was made and that
//! were not given out since. It is what keeps a place from being punched
//! twice, and nothing else: a hole is a free place like any other, and an
//! account that is made anew knows of none.
//!
//! *Taken* is what a recovery would find: a store that is opened makes the
//! same account from its base and its journal. *Held* is known only to the
//! store that runs, and a crash forgets it, which is right: what held the
//! place is gone with the process.
//!
//! [`Space`] is this account and nothing else. It reads no file and knows
//! no reason why a place changes its state: whoever changes one says which
//! change it is, and a change that the state does not allow is refused.

use std::fmt;

use lignin_format::v2::Place;

/// One bit for every place of a file, by the place's index.
#[derive(Debug, Clone, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn get(&self, index: u32) -> bool {
        let (word, bit) = (index as usize / 64, index % 64);
        self.0.get(word).is_some_and(|word| word >> bit & 1 == 1)
    }

    fn set(&mut self, index: u32, on: bool) {
        let (word, bit) = (index as usize / 64, index % 64);
        if self.0.len() <= word {
            if !on {
                return;
            }
            self.0.resize(word + 1, 0);
        }
        if on {
            self.0[word] |= 1 << bit;
        } else {
            self.0[word] &= !(1 << bit);
        }
    }

    /// Sets the bits from `first` to `last`, both among them.
    fn set_range(&mut self, first: u32, last: u32) {
        let (first_word, last_word) = (first as usize / 64, last as usize / 64);
        if self.0.len() <= last_word {
            self.0.resize(last_word + 1, 0);
        }
        for (word, bits) in self
            .0
            .iter_mut()
            .enumerate()
            .take(last_word + 1)
            .skip(first_word)
        {
            let low = if word == first_word { first % 64 } else { 0 };
            let high = if word == last_word { last % 64 } else { 63 };
            *bits |= (u64::MAX << low) & (u64::MAX >> (63 - high));
        }
    }

    fn word(&self, word: usize) -> u64 {
        self.0.get(word).copied().unwrap_or(0)
    }

    fn count(&self) -> u64 {
        self.0.iter().map(|word| u64::from(word.count_ones())).sum()
    }
}

/// The state of a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceState {
    /// Something that a crash keeps names it.
    Taken,
    /// Nothing that a crash keeps names it, and it is not to be given out.
    Held,
    /// It may be given out.
    Free,
}

impl fmt::Display for PlaceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Taken => "taken",
            Self::Held => "held",
            Self::Free => "free",
        })
    }
}

/// A change of a place's state that its state does not allow. The account
/// is as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Misplaced {
    /// The place.
    pub place: Place,
    /// The state it is in.
    pub state: PlaceState,
    /// The state the change is made from.
    pub expected: PlaceState,
}

impl fmt::Display for Misplaced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "place {} is {}, not {}",
            self.place, self.state, self.expected
        )
    }
}

impl std::error::Error for Misplaced {}

/// Whose a page file is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Owner {
    /// The store does not have the file. It is the store's to make.
    #[default]
    Nobody,
    /// The store writes the file.
    Own,
    /// The store inherited the file: it reads it, and none of its places
    /// is ever given out.
    Inherited,
}

/// The places of one page file.
#[derive(Debug, Clone, Default)]
struct FileSpace {
    owner: Owner,
    /// The highest index that was ever in another state than free. The
    /// places above it are free and have no bit.
    extent: u32,
    /// The places that are not taken, among those up to the extent.
    untaken: Bits,
    /// The places that are held, among those that are not taken.
    held: Bits,
    /// The places that are holes, among those that are free.
    holes: Bits,
}

impl FileSpace {
    fn state(&self, index: u32) -> PlaceState {
        if index > self.extent || self.untaken.get(index) {
            if self.held.get(index) {
                PlaceState::Held
            } else {
                PlaceState::Free
            }
        } else {
            PlaceState::Taken
        }
    }

    /// Makes room for the bit of `index`: every place up to it that had no
    /// bit was free.
    fn reach(&mut self, index: u32) {
        if index > self.extent {
            self.untaken.set_range(self.extent + 1, index);
            self.extent = index;
        }
    }

    fn put(&mut self, index: u32, state: PlaceState) {
        self.reach(index);
        self.untaken.set(index, state != PlaceState::Taken);
        self.held.set(index, state == PlaceState::Held);
        // Whoever was given the place may have written it.
        self.holes.set(index, false);
    }

    /// The free places that are no holes, as the bits of the word `word`.
    fn unpunched(&self, word: usize) -> u64 {
        self.untaken.word(word) & !self.held.word(word) & !self.holes.word(word)
    }

    /// The lowest free index above `above`, up to `limit`.
    fn lowest_free(&self, above: u32, limit: u32) -> Option<u32> {
        let first = above.checked_add(1)?;
        let mut word = first as usize / 64;
        let mut mask = u64::MAX << (first % 64);
        while (word as u64) * 64 <= u64::from(self.extent) {
            let free = self.untaken.word(word) & !self.held.word(word) & mask;
            if free != 0 {
                let index = word as u32 * 64 + free.trailing_zeros();
                return (index <= limit).then_some(index);
            }
            word += 1;
            mask = u64::MAX;
        }
        let beyond = first.max(self.extent.checked_add(1)?);
        (beyond <= limit).then_some(beyond)
    }
}

/// The account of the places of every page file of a store.
#[derive(Debug, Clone)]
pub struct Space {
    /// The files by their numbers; the number 0 is no file.
    files: Vec<FileSpace>,
    /// The highest index a file may have.
    limit: u32,
}

impl Space {
    /// The account of a store with no page file, whose files may each have
    /// the places up to the index `limit`.
    pub fn new(limit: u32) -> Self {
        Self {
            files: vec![FileSpace::default()],
            limit: limit.clamp(1, Place::MAX_INDEX),
        }
    }

    /// The highest index a file may have.
    pub fn limit(&self) -> u32 {
        self.limit
    }

    fn file(&self, file: u8) -> Option<&FileSpace> {
        self.files.get(usize::from(file)).filter(|_| file != 0)
    }

    /// Makes the file `file` known: one the store writes (`own`), or one
    /// it inherited and only reads. A file that is known keeps what it is.
    pub fn add_file(&mut self, file: u8, own: bool) {
        let index = usize::from(file);
        if file == 0 || file > Place::MAX_FILE {
            return;
        }
        if self.files.len() <= index {
            self.files.resize(index + 1, FileSpace::default());
        }
        if self.files[index].owner == Owner::Nobody {
            self.files[index].owner = if own { Owner::Own } else { Owner::Inherited };
        }
    }

    /// The files that are known, in ascending order of their numbers,
    /// each with whether the store writes it.
    pub fn files(&self) -> impl Iterator<Item = (u8, bool)> + '_ {
        (1..self.files.len())
            .filter(|file| self.files[*file].owner != Owner::Nobody)
            .map(|file| (file as u8, self.files[file].owner == Owner::Own))
    }

    /// The numbers of the files the store writes, in ascending order.
    pub fn own_files(&self) -> impl Iterator<Item = u8> + '_ {
        (1..self.files.len())
            .filter(|file| self.files[*file].owner == Owner::Own)
            .map(|file| file as u8)
    }

    /// The highest index of `file` that was ever taken or held.
    pub fn extent(&self, file: u8) -> u32 {
        self.file(file).map_or(0, |file| file.extent)
    }

    /// The highest index of `file` that is taken, or zero where none is.
    pub fn taken_extent(&self, file: u8) -> u32 {
        let Some(space) = self.file(file) else {
            return 0;
        };
        ((1..=space.extent).rev())
            .find(|index| !space.untaken.get(*index))
            .unwrap_or(0)
    }

    /// The state of `place`. A place of a file that is not known is free.
    pub fn state(&self, place: Place) -> PlaceState {
        (self.file(place.file())).map_or(PlaceState::Free, |file| file.state(place.index()))
    }

    /// Changes the state of `place` from `from` to `to`.
    pub fn change(
        &mut self,
        place: Place,
        from: PlaceState,
        to: PlaceState,
    ) -> Result<(), Misplaced> {
        let state = self.state(place);
        if state != from {
            return Err(Misplaced {
                place,
                state,
                expected: from,
            });
        }
        self.add_file(place.file(), true);
        self.files[usize::from(place.file())].put(place.index(), to);
        Ok(())
    }

    /// The lowest free place above `above`, or the lowest free place of
    /// all, among the files the store writes; a place of a file of its own
    /// that the store does not have yet where every file it has is full.
    /// `None` where no file is left to make.
    pub fn lowest_free(&self, above: Option<Place>) -> Option<Place> {
        let (first, mut index) = above.map_or((1, 0), |place| (place.file(), place.index()));
        for file in first..=Place::MAX_FILE {
            match self.file(file).map_or(Owner::Nobody, |space| space.owner) {
                Owner::Own => {
                    let free = self.files[usize::from(file)].lowest_free(index, self.limit);
                    if let Some(free) = free {
                        return Place::new(file, free);
                    }
                }
                Owner::Inherited => {}
                Owner::Nobody => {
                    if index < self.limit {
                        return Place::new(file, index + 1);
                    }
                }
            }
            index = 0;
        }
        None
    }

    /// How many places are in `state`, among those up to the extents of
    /// the files.
    pub fn count(&self, state: PlaceState) -> u64 {
        (self.files.iter().skip(1))
            .map(|file| {
                let untaken = file.untaken.count();
                let held = file.held.count();
                match state {
                    PlaceState::Taken => u64::from(file.extent) - untaken,
                    PlaceState::Held => held,
                    PlaceState::Free => untaken - held,
                }
            })
            .sum()
    }

    /// The free places that a hole can be made of, the highest and at
    /// most `most` of them, in ascending order: those of the files the
    /// store writes that lie at or below the extent of their file and
    /// are no holes. The highest are those that are given out last
    /// ([`Self::lowest_free`]).
    pub fn unpunched(&self, most: usize) -> Vec<Place> {
        let mut found = Vec::new();
        let files: Vec<u8> = self.own_files().collect();
        'files: for file in files.into_iter().rev() {
            let space = &self.files[usize::from(file)];
            for word in (0..=space.extent as usize / 64).rev() {
                let mut free = space.unpunched(word);
                while free != 0 {
                    if found.len() >= most {
                        break 'files;
                    }
                    let bit = 63 - free.leading_zeros();
                    free &= !(1 << bit);
                    found.extend(Place::new(file, word as u32 * 64 + bit));
                }
            }
        }
        found.reverse();
        found
    }

    /// How many free places a hole can be made of.
    pub fn count_unpunched(&self) -> u64 {
        (self.own_files())
            .map(|file| {
                let space = &self.files[usize::from(file)];
                space.untaken.count() - space.held.count() - space.holes.count()
            })
            .sum()
    }

    /// `place`, which is free, is a hole from here on, until it is given
    /// out.
    pub fn hole(&mut self, place: Place) -> Result<(), Misplaced> {
        let state = self.state(place);
        if state != PlaceState::Free {
            return Err(Misplaced {
                place,
                state,
                expected: PlaceState::Free,
            });
        }
        if let Some(space) = self.files.get_mut(usize::from(place.file()))
            && place.index() <= space.extent
        {
            space.holes.set(place.index(), true);
        }
        Ok(())
    }

    /// Whether `place` is a hole.
    pub fn is_hole(&self, place: Place) -> bool {
        (self.file(place.file())).is_some_and(|space| space.holes.get(place.index()))
    }

    /// The places in `state`, in ascending order, among those up to the
    /// extents of the files.
    pub fn places(&self, state: PlaceState) -> impl Iterator<Item = Place> + '_ {
        (1..self.files.len()).flat_map(move |file| {
            let space = &self.files[file];
            (1..=space.extent)
                .filter(move |index| space.state(*index) == state)
                .filter_map(move |index| Place::new(file as u8, index))
        })
    }
}

#[cfg(test)]
mod tests {
    use lignin_format::v2::Place;

    use super::{Misplaced, PlaceState, Space};
    use PlaceState::{Free, Held, Taken};

    fn place(file: u8, index: u32) -> Place {
        Place::new(file, index).expect("a place")
    }

    #[test]
    fn every_place_of_a_new_store_is_free_and_the_lowest_is_given_first() {
        let space = Space::new(Place::MAX_INDEX);
        assert_eq!(space.limit(), Place::MAX_INDEX);
        assert_eq!(space.state(place(1, 1)), Free);
        assert_eq!(space.state(place(63, Place::MAX_INDEX)), Free);
        assert_eq!(space.lowest_free(None), Some(place(1, 1)));
        assert_eq!(space.lowest_free(Some(place(1, 1))), Some(place(1, 2)));
        assert_eq!(space.extent(1), 0);
        assert_eq!(space.own_files().count(), 0);
        for state in [Taken, Held, Free] {
            assert_eq!(space.count(state), 0, "{state}");
            assert_eq!(space.places(state).count(), 0, "{state}");
        }
    }

    #[test]
    fn a_place_goes_from_one_state_to_another_only_from_the_state_it_is_in() {
        let mut space = Space::new(Place::MAX_INDEX);
        let at = place(1, 70);
        assert_eq!(space.change(at, Free, Held), Ok(()));
        assert_eq!(space.state(at), Held);
        assert_eq!(
            space.change(at, Free, Taken),
            Err(Misplaced {
                place: at,
                state: Held,
                expected: Free
            })
        );
        assert_eq!(space.state(at), Held, "a refused change changes nothing");
        assert_eq!(space.change(at, Held, Taken), Ok(()));
        assert_eq!(space.change(at, Taken, Held), Ok(()));
        assert_eq!(space.change(at, Held, Free), Ok(()));
        assert_eq!(space.change(at, Free, Taken), Ok(()));
        assert_eq!(space.change(at, Taken, Free), Ok(()));
        assert_eq!(space.state(at), Free);
        // The places below it were given a bit and are free.
        assert_eq!(space.extent(1), 70);
        assert_eq!(
            (space.count(Free), space.count(Held), space.count(Taken)),
            (70, 0, 0)
        );
        let refused = space.change(at, Taken, Free).expect_err("it is free");
        assert_eq!(refused.to_string(), "place 1@70 is free, not taken");
        assert_eq!(space.own_files().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_free_place_is_a_hole_from_its_punch_until_it_is_given_out() {
        let mut space = Space::new(Place::MAX_INDEX);
        for index in 1..=130 {
            space
                .change(place(1, index), Free, Taken)
                .expect("a free place");
        }
        assert!(space.unpunched(usize::MAX).is_empty());
        assert_eq!(space.count_unpunched(), 0);
        for index in [3, 64, 65, 130] {
            space.change(place(1, index), Taken, Free).expect("taken");
        }
        space.change(place(1, 7), Taken, Held).expect("taken");
        // An inherited file has no place for a hole.
        space.add_file(2, false);
        assert_eq!(space.files().collect::<Vec<_>>(), [(1, true), (2, false)]);
        let free = [place(1, 3), place(1, 64), place(1, 65), place(1, 130)];
        assert_eq!(space.unpunched(usize::MAX), free);
        // The highest are answered where not all are asked for.
        assert_eq!(space.unpunched(2), free[2..]);
        assert_eq!(space.unpunched(3), free[1..]);
        assert_eq!(space.count_unpunched(), 4);

        // Only a free place is a hole.
        for (at, state) in [(place(1, 1), Taken), (place(1, 7), Held)] {
            let refused = space.hole(at).expect_err("it is not free");
            assert_eq!((refused.state, refused.expected), (state, Free));
            assert!(!space.is_hole(at));
        }
        space.hole(place(1, 64)).expect("a free place");
        space.hole(place(1, 130)).expect("a free place");
        assert!(space.is_hole(place(1, 64)) && space.is_hole(place(1, 130)));
        assert_eq!(space.unpunched(usize::MAX), [place(1, 3), place(1, 65)]);
        assert_eq!(space.count_unpunched(), 2);
        // It is free like any other, and the lowest is given first.
        assert_eq!(space.state(place(1, 64)), Free);
        assert_eq!(space.count(Free), 4);
        assert_eq!(space.lowest_free(Some(place(1, 3))), Some(place(1, 64)));

        // Given out, it is no hole, also once it is free again.
        space.change(place(1, 64), Free, Held).expect("free");
        assert!(!space.is_hole(place(1, 64)));
        space.change(place(1, 64), Held, Free).expect("held");
        assert!(!space.is_hole(place(1, 64)));
        assert_eq!(
            space.unpunched(usize::MAX),
            [place(1, 3), place(1, 64), place(1, 65)]
        );
        // A place above the extent was never written: it needs no hole.
        space.hole(place(1, 500)).expect("a free place");
        assert!(!space.is_hole(place(1, 500)));
        assert_eq!(space.count_unpunched(), 3);
        // The places of the file that is given out last are the highest.
        space
            .change(place(3, 2), Free, Taken)
            .expect("a free place");
        space.change(place(3, 2), Taken, Free).expect("taken");
        assert_eq!(space.unpunched(2), [place(3, 1), place(3, 2)]);
        assert_eq!(space.unpunched(3), [place(1, 65), place(3, 1), place(3, 2)]);
    }

    #[test]
    fn the_lowest_free_place_is_neither_taken_nor_held() {
        let mut space = Space::new(Place::MAX_INDEX);
        for index in 1..=200 {
            let to = if index % 2 == 0 { Taken } else { Held };
            space
                .change(place(1, index), Free, to)
                .expect("a free place");
        }
        // Nothing below the extent is free: the first place above it is.
        assert_eq!(space.lowest_free(None), Some(place(1, 201)));
        space.change(place(1, 64), Taken, Free).expect("taken");
        space.change(place(1, 129), Held, Free).expect("held");
        assert_eq!(space.lowest_free(None), Some(place(1, 64)));
        assert_eq!(space.lowest_free(Some(place(1, 63))), Some(place(1, 64)));
        assert_eq!(space.lowest_free(Some(place(1, 64))), Some(place(1, 129)));
        assert_eq!(space.lowest_free(Some(place(1, 129))), Some(place(1, 201)));
        assert_eq!(space.lowest_free(Some(place(1, 500))), Some(place(1, 501)));
        assert_eq!(
            space.places(Free).collect::<Vec<_>>(),
            [place(1, 64), place(1, 129)]
        );
        assert_eq!(
            (space.count(Free), space.count(Held), space.count(Taken)),
            (2, 99, 99)
        );
        assert_eq!(space.places(Held).count(), 99);
        assert_eq!(space.places(Taken).count(), 99);
        // The last place that is taken, which the held one above it is not.
        assert_eq!(space.taken_extent(1), 200);
        space.change(place(1, 200), Taken, Free).expect("taken");
        assert_eq!(space.taken_extent(1), 198);
        assert_eq!(
            (space.taken_extent(2), Space::new(4).taken_extent(1)),
            (0, 0)
        );
    }

    #[test]
    fn a_full_file_is_followed_by_the_next_and_the_last_by_none() {
        // Files of four places.
        let mut space = Space::new(4);
        assert_eq!(space.limit(), 4);
        let mut given = Vec::new();
        let mut last = None;
        while let Some(next) = space.lowest_free(last) {
            space.change(next, Free, Taken).expect("a free place");
            given.push(next);
            last = Some(next);
        }
        assert_eq!(given.len(), 4 * 63);
        assert_eq!(given[0], place(1, 1));
        assert_eq!(given[4], place(2, 1));
        assert_eq!(given[4 * 63 - 1], place(63, 4));
        assert!(
            given.windows(2).all(|pair| pair[0] < pair[1]),
            "the places ascend"
        );
        assert_eq!(space.lowest_free(None), None, "there is no 64th file");
        assert_eq!(space.own_files().count(), 63);

        // A place that becomes free is found again, from the start and
        // from below it, and not from above it.
        space.change(place(7, 2), Taken, Free).expect("taken");
        assert_eq!(space.lowest_free(None), Some(place(7, 2)));
        assert_eq!(space.lowest_free(Some(place(7, 1))), Some(place(7, 2)));
        assert_eq!(space.lowest_free(Some(place(7, 2))), None);
    }

    #[test]
    fn no_place_of_an_inherited_file_is_given_out() {
        let mut space = Space::new(4);
        space.add_file(1, false);
        space.add_file(0, true);
        space.add_file(64, true);
        // Before any of its places is named, too.
        assert_eq!(space.lowest_free(None), Some(place(2, 1)));
        // The inherited file has two places taken and two that nothing
        // names.
        space.files[1].put(1, Taken);
        space.files[1].put(2, Taken);
        space.files[1].put(4, Free);
        assert_eq!(space.state(place(1, 3)), Free);
        assert_eq!(space.lowest_free(None), Some(place(2, 1)));
        assert_eq!(space.lowest_free(Some(place(1, 2))), Some(place(2, 1)));
        assert_eq!(space.own_files().count(), 0);
        // Naming the file again does not make it the store's own.
        space.add_file(1, true);
        assert_eq!(space.lowest_free(None), Some(place(2, 1)));
        space.change(place(2, 1), Free, Taken).expect("free");
        assert_eq!(space.own_files().collect::<Vec<_>>(), [2]);
        assert_eq!(space.extent(1), 4);
    }

    #[test]
    fn a_limit_is_a_place_index() {
        assert_eq!(Space::new(0).limit(), 1);
        assert_eq!(Space::new(u32::MAX).limit(), Place::MAX_INDEX);
        let mut space = Space::new(Place::MAX_INDEX);
        let last = place(1, Place::MAX_INDEX);
        assert_eq!(
            space.lowest_free(Some(place(1, Place::MAX_INDEX - 1))),
            Some(last)
        );
        assert_eq!(space.lowest_free(Some(last)), Some(place(2, 1)));
        space.change(last, Free, Taken).expect("free");
        assert_eq!(space.extent(1), Place::MAX_INDEX);
        assert_eq!(space.lowest_free(Some(last)), Some(place(2, 1)));
        assert_eq!(space.count(Taken), 1);
    }
}
