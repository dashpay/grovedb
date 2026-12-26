//! A page store in memory: the traits of the seam over maps, for tests
//! and for measurements that need no file.
//!
//! It keeps what a store keeps of pages and nothing of files: a table
//! from page number to place and image, a counter of page numbers with
//! the numbers that were given up, and a counter of places. It holds an
//! image to its place when it takes it, as a store does before it writes.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use lignin_format::v2::{Epoch, Identity, Image, NodePlace, PageKind, PageNumber, Place};
use lignin_store::v2::{image::held, Error as StoreError, Load, Pages, Places, Refusal};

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
}

impl MemStore {
    /// A store with no page.
    pub fn new() -> Self {
        Self::default()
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
        Epoch::FIRST
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        (self.table.get(&page))
            .map(|(_, image)| &**image)
            .ok_or(StoreError::NoPage { page })
    }

    fn moved(&self, _: Identity) -> Option<NodePlace> {
        None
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
