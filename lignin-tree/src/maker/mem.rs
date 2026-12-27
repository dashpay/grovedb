//! A page store in memory: the traits of the seam over maps, for tests
//! and for measurements that need no file.
//!
//! It keeps what a store keeps of pages and nothing of files: a table
//! from page number to place and image, a counter of page numbers with
//! the numbers that were given up, and a counter of places. It holds an
//! image to its place when it takes it, as a store does before it writes.
//!
//! It has one state of the table, the newest: a write-back that is
//! carried out makes the next epoch in place, and the images it replaced
//! are gone. One session is open at a time, so a write-back that is
//! carried out ends the reservation of every number and of every place
//! that was given and not used. Such a number may be given again; a
//! place is given once, since the places are counted up.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lignin_format::v2::{Epoch, Identity, Image, NodePlace, PageKind, PageNumber, Place};
use lignin_store::v2::{image::held, Error as StoreError, Load, Pages, Places, Refusal, WriteBack};

/// The file every place of a store in memory is in.
const FILE: u8 = 1;

/// A page store in memory.
#[derive(Debug, Clone, Default)]
pub struct MemStore {
    table: BTreeMap<PageNumber, (Place, Box<Image>)>,
    /// The numbers the counter gave.
    counted: u32,
    given_up: BTreeSet<u32>,
    /// The places that were given.
    placed: u32,
    /// The numbers and the places that were given and not written yet.
    numbers: HashSet<PageNumber>,
    places: HashSet<Place>,
    /// The places that are written.
    written: HashSet<Place>,
    /// Every write, in its order.
    writes: Vec<(PageNumber, Place)>,
    /// How many write-backs were carried out: the epoch of the table.
    carried: u64,
    /// The nodes that the last write-back gave a place.
    moved: HashMap<Identity, NodePlace>,
    /// What the last write-back named: the pages of the top, and the
    /// root of the flat tree.
    top: Vec<(PageNumber, u8)>,
    flat_root: Option<PageNumber>,
}

impl MemStore {
    /// A store with no page.
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts another image under a number that the table has, as no load
    /// and no write-back does: for a test of pages that no builder made.
    #[cfg(test)]
    pub(super) fn swap(&mut self, page: PageNumber, image: Box<Image>) {
        let held = self.table.get_mut(&page).expect("a page of the table");
        held.1 = image;
    }

    /// How many pages the table holds.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// Whether the table holds no page.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The place and the image of `page`.
    pub fn get(&self, page: PageNumber) -> Option<(Place, &Image)> {
        self.table
            .get(&page)
            .map(|(place, image)| (*place, &**image))
    }

    /// How many numbers and how many places were given and not written
    /// to.
    pub fn unwritten(&self) -> (usize, usize) {
        (self.numbers.len(), self.places.len())
    }

    /// Every write the store took, in its order.
    pub fn writes(&self) -> &[(PageNumber, Place)] {
        &self.writes
    }

    /// How many pages of each kind the table holds.
    pub fn kinds(&self) -> BTreeMap<u8, u64> {
        let mut kinds = BTreeMap::new();
        for (_, image) in self.table.values() {
            *kinds.entry(image[0]).or_default() += 1;
        }
        kinds
    }

    /// How many pages of `kind` the table holds.
    pub fn count_of(&self, kind: PageKind) -> u64 {
        self.kinds().get(&kind.code()).copied().unwrap_or(0)
    }

    /// The pages of the top that the last write-back named, each with
    /// its level.
    pub fn top(&self) -> &[(PageNumber, u8)] {
        &self.top
    }

    /// The root of the flat tree that the last write-back named.
    pub fn flat_root(&self) -> Option<PageNumber> {
        self.flat_root
    }

    /// Carries `back` out as the store does, and says which epoch that
    /// made.
    ///
    /// The value is held to what can be said of it alone
    /// ([`WriteBack::check`]) and then to the table: each place is one
    /// this store gave and did not write, each number that has an image
    /// is one the table has or one this store gave, a number that is
    /// given up is one the table has, and the root of the flat tree and
    /// the pages of the top are pages of the new table. A write-back
    /// that is refused changes nothing.
    ///
    /// The table then takes the images and loses the numbers given up,
    /// which may be given again, as may the numbers that were given and
    /// not written. A place that was given and not written takes no
    /// image after this.
    pub fn carry_out(&mut self, back: &WriteBack) -> Result<Epoch, StoreError> {
        back.check()?;
        let mut images = HashSet::new();
        for ((page, place), _) in back.images() {
            if !self.table.contains_key(&page) && !self.numbers.contains(&page) {
                return Err(Refusal::ForeignPage { page }.into());
            }
            if self.written.contains(&place) {
                return Err(Refusal::PlaceTwice { place }.into());
            }
            if !self.places.contains(&place) {
                return Err(Refusal::ForeignPlace { place }.into());
            }
            images.insert(page);
        }
        if let Some(&page) = (back.given_up().iter()).find(|page| !self.table.contains_key(page)) {
            return Err(StoreError::NoPage { page });
        }
        // What is given up is named neither in the top nor as the flat
        // root: the check of the value held that.
        let named = (back.top_pages().iter().map(|&(page, _)| page)).chain(back.flat_root());
        for page in named {
            if !images.contains(&page) && !self.table.contains_key(&page) {
                return Err(StoreError::NoPage { page });
            }
        }
        for ((page, place), image) in back.images() {
            self.numbers.remove(&page);
            self.places.remove(&place);
            self.written.insert(place);
            self.table.insert(page, (place, Box::new(*image)));
            self.writes.push((page, place));
        }
        for page in back.given_up() {
            self.table.remove(page);
            self.given_up.insert(page.get());
        }
        (self.given_up).extend(self.numbers.drain().map(PageNumber::get));
        self.places.clear();
        self.moved = (back.moved_nodes().iter())
            .map(|moved| (moved.identity, moved.place))
            .collect();
        self.top = back.top_pages().to_vec();
        self.flat_root = back.flat_root();
        self.carried += 1;
        Ok(self.epoch())
    }

    /// Takes `page` out of the table: its number is given up, and may be
    /// given again.
    pub fn give_up(&mut self, page: PageNumber) -> Result<(), StoreError> {
        self.table
            .remove(&page)
            .ok_or(StoreError::NoPage { page })?;
        self.given_up.insert(page.get());
        Ok(())
    }
}

impl Pages for MemStore {
    type Pin<'a> = &'a Image;

    fn epoch(&self) -> Epoch {
        Epoch::new(self.carried)
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        (self.table.get(&page))
            .map(|(_, image)| &**image)
            .ok_or(StoreError::NoPage { page })
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.moved.get(&identity).copied()
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.table.keys().copied()
    }
}

impl Places for MemStore {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        let raw = match self.given_up.pop_first() {
            Some(raw) => raw,
            None => {
                self.counted = self.counted.checked_add(1).ok_or(StoreError::NoNumber)?;
                self.counted
            }
        };
        let number = PageNumber::new(raw).ok_or(StoreError::NoNumber)?;
        self.numbers.insert(number);
        Ok(number)
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        let place = Place::new(FILE, self.placed + 1).ok_or(StoreError::NoPlace)?;
        self.placed += 1;
        self.places.insert(place);
        Ok(place)
    }
}

impl Load for MemStore {
    /// As a load of the store: a number and a place that this store
    /// gave, each written once, and an image that is the page at the
    /// place. A write that is refused takes nothing.
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), StoreError> {
        if self.table.contains_key(&page) {
            return Err(Refusal::PageTwice { page }.into());
        }
        if !self.numbers.contains(&page) {
            return Err(Refusal::ForeignPage { page }.into());
        }
        if self.written.contains(&place) {
            return Err(Refusal::PlaceTwice { place }.into());
        }
        if !self.places.contains(&place) {
            return Err(Refusal::ForeignPlace { place }.into());
        }
        if let Err(fault) = held(image, page, place) {
            return Err(Refusal::Image { page, place, fault }.into());
        }
        self.numbers.remove(&page);
        self.places.remove(&place);
        self.written.insert(place);
        self.table.insert(page, (place, Box::new(*image)));
        self.writes.push((page, place));
        Ok(())
    }
}
