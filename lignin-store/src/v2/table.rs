//! The table from page number to place: one immutable state of it for
//! every epoch, and for every commit that adopted pages of a load.
//!
//! A [`Table`] is never changed. A write-back and an adoption make a new
//! one, which shares every part that it does not change with the table it
//! was made from. So whoever holds a table reads its
//! own places whatever is written afterwards, and a table that is held
//! costs what was changed since.
//!
//! The parts are those of the table on disk (`docs/lignindb/v2-table-page.md`):
//! the places of [`TABLE_ENTRIES`] page numbers that follow one another,
//! which is what one table page holds.

use std::sync::{Arc, Mutex};

use lignin_format::{
    v2::{
        long_page, Counter, Epoch, Identity, Image, Moved, NodePlace, PageNumber, Place,
        TABLE_ENTRIES,
    },
    CommitVersion,
};

use super::error::Error;

/// The places of the page numbers of one table page.
#[derive(Clone)]
pub(crate) struct Part {
    places: [Option<Place>; TABLE_ENTRIES],
    /// How many of them are a place.
    used: u16,
}

impl Part {
    const EMPTY: Self = Self {
        places: [None; TABLE_ENTRIES],
        used: 0,
    };

    /// The places, up to and with the last one that is a place: what the
    /// table page of this part holds on disk.
    pub(crate) fn written(&self) -> &[Option<Place>] {
        let count = (self.places.iter())
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        &self.places[..count]
    }
}

/// Where a page number stands: its part, and its position in the part.
fn position(page: PageNumber) -> (usize, usize) {
    let index = (page.get() - 1) as usize;
    (index / TABLE_ENTRIES, index % TABLE_ENTRIES)
}

/// The page number at a position of a part.
fn number(part: usize, position: usize) -> Option<PageNumber> {
    let raw = (part as u64) * (TABLE_ENTRIES as u64) + position as u64 + 1;
    PageNumber::new(u32::try_from(raw).ok()?)
}

/// How many page numbers one directory page of the table stands for: a
/// directory range.
pub(crate) const RANGE: u32 = (TABLE_ENTRIES * TABLE_ENTRIES) as u32;

/// Whether `page` is a number of the store's own: the last of a directory
/// range, under which the store keeps a filler and nothing else lies.
pub(crate) fn reserved(page: PageNumber) -> bool {
    page.get().is_multiple_of(RANGE)
}

/// The directory range that `page` lies in.
pub(crate) fn range_of(page: PageNumber) -> u32 {
    (page.get() - 1) / RANGE
}

/// The number of the filler of the directory range `range`.
pub(crate) fn filler_number(range: u32) -> Option<PageNumber> {
    PageNumber::new(range.checked_add(1)?.checked_mul(RANGE)?)
}

/// The image of the filler `number` as it lies at `place`: a page of a
/// long value of one byte, which nothing names.
pub(crate) fn filler(number: PageNumber, place: Place) -> Result<Image, Error> {
    long_page(number, &[0], place).map_err(Error::File)
}

/// What a state of the table stands for, beside its places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The epoch: the number of the hand-over that made it.
    pub epoch: Epoch,
    /// The commit that the write-back of the epoch covers.
    pub covers: CommitVersion,
    /// The identity counter after that commit.
    pub counter: Counter,
    /// The root of the flat tree, or `None` for a store with no flat page.
    pub flat_root: Option<PageNumber>,
}

impl Head {
    /// The head of a store that has no page and no commit.
    pub const EMPTY: Self = Self {
        epoch: Epoch::FIRST,
        covers: CommitVersion::EMPTY,
        counter: Counter::NONE,
        flat_root: None,
    };
}

/// The order of the states of the table of one open store, and the list
/// of those that nobody holds any more.
///
/// A state of the table is told apart by its number in that order. When
/// its last holder lets go of it, its number is put on the list, which the
/// store reads when it next needs a place: nothing is done at the drop
/// itself, and nothing runs while nobody asks.
#[derive(Debug, Default)]
pub(crate) struct Lineage {
    released: Mutex<Vec<u64>>,
}

impl Lineage {
    /// Takes the numbers of the states that were let go of since the last
    /// call.
    pub(crate) fn take_released(&self) -> Vec<u64> {
        std::mem::take(
            &mut *self
                .released
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// One state of the table from page number to place.
///
/// Whoever holds it reads, for every page number, the place that the
/// number had when this state was made, and the store neither writes nor
/// punches a place that it names while it is held.
pub struct Table {
    head: Head,
    parts: Vec<Option<Arc<Part>>>,
    pages: usize,
    moved: Arc<[Moved]>,
    order: u64,
    lineage: Arc<Lineage>,
}

impl Table {
    /// The table of a store with no page, first in the order of `lineage`.
    pub(crate) fn empty(lineage: Arc<Lineage>) -> Self {
        Self {
            head: Head::EMPTY,
            parts: Vec::new(),
            pages: 0,
            moved: Arc::from([]),
            order: 0,
            lineage,
        }
    }

    /// What this state stands for.
    pub fn head(&self) -> Head {
        self.head
    }

    /// The epoch: the number of the hand-over that made this state.
    pub fn epoch(&self) -> Epoch {
        self.head.epoch
    }

    /// The place of the image of `page`, or `None` where the number is not
    /// in use.
    #[inline]
    pub fn place(&self, page: PageNumber) -> Option<Place> {
        let (part, position) = position(page);
        self.parts.get(part)?.as_ref()?.places[position]
    }

    /// How many page numbers are in use.
    pub fn len(&self) -> usize {
        self.pages
    }

    /// Whether no page number is in use.
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// The highest page number in use.
    pub fn highest(&self) -> Option<PageNumber> {
        let part = self.parts.len().checked_sub(1)?;
        let last = self.parts[part].as_ref()?.written().len().checked_sub(1)?;
        number(part, last)
    }

    /// The highest page number in use that is none of the store's own.
    pub(crate) fn highest_unreserved(&self) -> Option<PageNumber> {
        for (index, part) in self.parts.iter().enumerate().rev() {
            let Some(part) = part else {
                continue;
            };
            for (position, place) in part.written().iter().enumerate().rev() {
                if let Some(page) = number(index, position).filter(|page| !reserved(*page))
                    && place.is_some()
                {
                    return Some(page);
                }
            }
        }
        None
    }

    /// Each page number in use with its place, in ascending order of the
    /// numbers.
    pub fn pages(&self) -> impl Iterator<Item = (PageNumber, Place)> + '_ {
        (self.parts.iter().enumerate()).flat_map(|(index, part)| {
            let places = part.as_ref().map_or(&[][..], |part| part.written());
            (places.iter().enumerate())
                .filter_map(move |(position, place)| Some((number(index, position)?, (*place)?)))
        })
    }

    /// The page numbers in use, in ascending order.
    pub fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.pages().map(|(page, _)| page)
    }

    /// The lowest page number from `from` up that is not in use, or `None`
    /// where every one of them is.
    pub fn lowest_unused(&self, from: PageNumber) -> Option<PageNumber> {
        let (first, mut position) = position(from);
        for (index, part) in self.parts.iter().enumerate().skip(first) {
            match part {
                None => return number(index, position),
                Some(part) if usize::from(part.used) < TABLE_ENTRIES => {
                    if let Some(free) =
                        (position..TABLE_ENTRIES).find(|at| part.places[*at].is_none())
                    {
                        return number(index, free);
                    }
                }
                Some(_) => {}
            }
            position = 0;
        }
        number(first.max(self.parts.len()), position)
    }

    /// The place that the hand-over which made this epoch gave the node
    /// `identity`, or `None` where it gave it none.
    pub fn moved(&self, identity: Identity) -> Option<NodePlace> {
        let found = (self.moved).binary_search_by_key(&identity, |moved| moved.identity);
        Some(self.moved[found.ok()?].place)
    }

    /// The nodes that the hand-over which made this epoch gave a place, in
    /// ascending order of their identities.
    pub fn moved_nodes(&self) -> &[Moved] {
        &self.moved
    }

    /// The list of the nodes that the hand-over gave a place, to share.
    pub(crate) fn moved_list(&self) -> Arc<[Moved]> {
        Arc::clone(&self.moved)
    }

    /// The order of states that this one stands in.
    pub(crate) fn lineage(&self) -> Arc<Lineage> {
        Arc::clone(&self.lineage)
    }

    /// Where this state stands in the order of the states of its store.
    pub(crate) fn order(&self) -> u64 {
        self.order
    }

    /// The same state, as the state `order` in the order `lineage`.
    pub(crate) fn in_order(&self, lineage: Arc<Lineage>, order: u64) -> Self {
        Self {
            head: self.head,
            parts: self.parts.clone(),
            pages: self.pages,
            moved: Arc::clone(&self.moved),
            order,
            lineage,
        }
    }

    /// The parts, by the index of their table page.
    pub(crate) fn parts(&self) -> &[Option<Arc<Part>>] {
        &self.parts
    }

    /// Whether the part `index` of this state and of `other` is one and
    /// the same, so that one table page on disk serves both.
    pub(crate) fn shares_part(&self, other: &Self, index: usize) -> bool {
        match (self.parts.get(index), other.parts.get(index)) {
            (Some(Some(mine)), Some(Some(theirs))) => Arc::ptr_eq(mine, theirs),
            _ => false,
        }
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        let mut released =
            (self.lineage.released.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        released.push(self.order);
    }
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("head", &self.head)
            .field("order", &self.order)
            .field("pages", &self.pages)
            .field("highest", &self.highest())
            .field("moved", &self.moved.len())
            .finish()
    }
}

/// The making of the next state of the table from one before it.
///
/// It copies a part when it first changes it and shares the others.
pub(crate) struct Edit {
    parts: Vec<Option<Arc<Part>>>,
    pages: usize,
    lineage: Arc<Lineage>,
}

impl Edit {
    /// Begins the state that follows `table`.
    pub(crate) fn of(table: &Table) -> Self {
        Self {
            parts: table.parts.clone(),
            pages: table.pages,
            lineage: Arc::clone(&table.lineage),
        }
    }

    /// The place `page` has so far in the state that is being made.
    pub(crate) fn place(&self, page: PageNumber) -> Option<Place> {
        let (part, position) = position(page);
        self.parts.get(part)?.as_ref()?.places[position]
    }

    /// Gives `page` the place `place`, or none, and answers the place it
    /// had.
    pub(crate) fn set(&mut self, page: PageNumber, place: Option<Place>) -> Option<Place> {
        let (index, position) = position(page);
        let before = self.place(page);
        if before == place {
            return before;
        }
        if self.parts.len() <= index {
            self.parts.resize(index + 1, None);
        }
        let part = Arc::make_mut(self.parts[index].get_or_insert_with(|| Arc::new(Part::EMPTY)));
        part.places[position] = place;
        match (before, place) {
            (None, Some(_)) => {
                part.used += 1;
                self.pages += 1;
            }
            (Some(_), None) => {
                part.used -= 1;
                self.pages -= 1;
            }
            _ => {}
        }
        if part.used == 0 {
            self.parts[index] = None;
        }
        before
    }

    /// The state that was made: it stands for `head`, the hand-over that
    /// made its epoch gave the nodes of `moved` a place, and it is the
    /// state `order` of its store.
    pub(crate) fn finish(mut self, head: Head, moved: Arc<[Moved]>, order: u64) -> Table {
        while let Some(None) = self.parts.last() {
            self.parts.pop();
        }
        Table {
            head,
            parts: self.parts,
            pages: self.pages,
            moved,
            order,
            lineage: self.lineage,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lignin_format::{
        v2::{Counter, Epoch, Identity, Moved, NodePlace, PageNumber, Place, Slot, TABLE_ENTRIES},
        CommitVersion,
    };

    use super::{Edit, Head, Lineage, Part, Table};

    fn page(number: u32) -> PageNumber {
        PageNumber::new(number).expect("a page number")
    }

    fn place(index: u32) -> Place {
        Place::new(1, index).expect("a place")
    }

    fn node(identity: u64) -> Identity {
        Identity::new(identity).expect("an identity")
    }

    fn moved(identity: u64, number: u32) -> Moved {
        Moved {
            identity: node(identity),
            place: NodePlace::new(page(number), Slot::MIN),
        }
    }

    fn head(epoch: u64) -> Head {
        Head {
            epoch: Epoch::new(epoch),
            covers: CommitVersion::new(epoch * 200).expect("a version"),
            counter: Counter::at(node(epoch + 1)),
            flat_root: Some(page(1)),
        }
    }

    const PER_PART: u32 = TABLE_ENTRIES as u32;

    /// The state after `table` in which each of `pages` has its place.
    fn with(table: &Table, pages: &[(u32, Option<u32>)], order: u64) -> Table {
        let mut edit = Edit::of(table);
        for &(number, at) in pages {
            edit.set(page(number), at.map(place));
        }
        edit.finish(head(order), Arc::from([]), order)
    }

    #[test]
    fn an_empty_table_has_no_page() {
        let table = Table::empty(Arc::default());
        assert_eq!(table.head(), Head::EMPTY);
        assert_eq!(table.epoch(), Epoch::FIRST);
        assert_eq!((table.len(), table.is_empty()), (0, true));
        assert_eq!(table.highest(), None);
        assert_eq!(table.place(page(1)), None);
        assert_eq!(table.place(PageNumber::MAX), None);
        assert_eq!(table.numbers().count(), 0);
        assert_eq!(table.lowest_unused(PageNumber::MIN), Some(page(1)));
        assert_eq!(table.moved(node(1)), None);
        assert_eq!(table.order(), 0);
        assert!(table.parts().is_empty());
    }

    #[test]
    fn a_table_names_the_place_of_each_page_number_in_use() {
        let empty = Table::empty(Arc::default());
        // Numbers of three table pages, the last and the first of a part
        // among them.
        let pages = [
            (1, Some(10)),
            (3, Some(11)),
            (PER_PART, Some(12)),
            (PER_PART + 1, Some(13)),
            (3 * PER_PART + 7, Some(14)),
        ];
        let table = with(&empty, &pages, 1);
        assert_eq!(table.head(), head(1));
        assert_eq!((table.len(), table.is_empty()), (5, false));
        for (number, at) in pages {
            assert_eq!(table.place(page(number)), at.map(place), "page {number}");
        }
        for unused in [
            2,
            4,
            PER_PART - 1,
            PER_PART + 2,
            2 * PER_PART + 1,
            3 * PER_PART + 8,
        ] {
            assert_eq!(table.place(page(unused)), None, "page {unused}");
        }
        assert_eq!(table.highest(), Some(page(3 * PER_PART + 7)));
        assert_eq!(
            table.pages().collect::<Vec<_>>(),
            pages.map(|(number, at)| (page(number), place(at.expect("a place"))))
        );
        assert_eq!(
            table.numbers().collect::<Vec<_>>(),
            pages.map(|(number, _)| page(number))
        );
        // The part that no number is in use of is not kept.
        assert_eq!(table.parts().len(), 4);
        assert!(table.parts()[2].is_none());
        let shown = format!("{table:?}");
        assert!(
            shown.contains("pages: 5") && shown.contains("page#3070"),
            "{shown}"
        );
    }

    #[test]
    fn a_new_state_leaves_the_one_before_as_it_was_and_shares_what_it_does_not_change() {
        let empty = Table::empty(Arc::default());
        let first = with(
            &empty,
            &[(1, Some(10)), (2, Some(11)), (PER_PART + 1, Some(12))],
            1,
        );
        // Page 2 is written to another place, page 1 is given up, a page
        // of a third part is new.
        let second = with(
            &first,
            &[(2, Some(20)), (1, None), (2 * PER_PART + 5, Some(21))],
            2,
        );

        assert_eq!(first.place(page(1)), Some(place(10)));
        assert_eq!(first.place(page(2)), Some(place(11)));
        assert_eq!(first.place(page(2 * PER_PART + 5)), None);
        assert_eq!(
            (first.len(), first.highest()),
            (3, Some(page(PER_PART + 1)))
        );

        assert_eq!(second.place(page(1)), None);
        assert_eq!(second.place(page(2)), Some(place(20)));
        assert_eq!(second.place(page(PER_PART + 1)), Some(place(12)));
        assert_eq!(
            (second.len(), second.highest()),
            (3, Some(page(2 * PER_PART + 5)))
        );

        assert!(
            !second.shares_part(&first, 0),
            "the part that changed is its own"
        );
        assert!(
            second.shares_part(&first, 1),
            "the part that did not change is shared"
        );
        assert!(
            !second.shares_part(&first, 2),
            "a part the other does not have"
        );
        assert!(!first.shares_part(&second, 7), "a part neither has");
        assert!(second.order() > first.order());
    }

    #[test]
    fn setting_a_page_answers_the_place_it_had() {
        let empty = Table::empty(Arc::default());
        let mut edit = Edit::of(&empty);
        assert_eq!(edit.set(page(5), Some(place(50))), None);
        assert_eq!(edit.place(page(5)), Some(place(50)));
        assert_eq!(edit.set(page(5), Some(place(51))), Some(place(50)));
        assert_eq!(edit.set(page(5), Some(place(51))), Some(place(51)));
        assert_eq!(
            edit.set(page(6), None),
            None,
            "giving up a number that is not in use"
        );
        assert_eq!(edit.set(page(5), None), Some(place(51)));
        assert_eq!(edit.place(page(5)), None);
        let table = edit.finish(head(1), Arc::from([]), 1);
        assert_eq!((table.len(), table.highest()), (0, None));
        assert!(
            table.parts().is_empty(),
            "a part that was emptied is not kept"
        );
    }

    #[test]
    fn the_last_part_of_a_table_holds_its_highest_number() {
        let empty = Table::empty(Arc::default());
        let table = with(&empty, &[(4, Some(10)), (2 * PER_PART, Some(11))], 1);
        assert_eq!(table.highest(), Some(page(2 * PER_PART)));
        // Giving the highest number up brings the table back to the part
        // of the next one below it.
        let lower = with(&table, &[(2 * PER_PART, None)], 2);
        assert_eq!(lower.highest(), Some(page(4)));
        assert_eq!(lower.parts().len(), 1);
        let written = lower.parts()[0].as_ref().expect("the first part").written();
        assert_eq!(written, [None, None, None, Some(place(10))]);
        assert!(Part::EMPTY.written().is_empty());
    }

    #[test]
    fn the_lowest_unused_number_is_found_from_any_number_up() {
        let empty = Table::empty(Arc::default());
        // The first part is full but for the numbers 3 and 9, the second
        // is not there, the third has its first number.
        let mut pages: Vec<(u32, Option<u32>)> = (1..=PER_PART)
            .filter(|number| ![3, 9].contains(number))
            .map(|number| (number, Some(number)))
            .collect();
        pages.push((2 * PER_PART + 1, Some(5_000)));
        let table = with(&empty, &pages, 1);
        assert_eq!(table.lowest_unused(page(1)), Some(page(3)));
        assert_eq!(table.lowest_unused(page(3)), Some(page(3)));
        assert_eq!(table.lowest_unused(page(4)), Some(page(9)));
        assert_eq!(table.lowest_unused(page(10)), Some(page(PER_PART + 1)));
        assert_eq!(
            table.lowest_unused(page(PER_PART + 20)),
            Some(page(PER_PART + 20))
        );
        assert_eq!(
            table.lowest_unused(page(2 * PER_PART + 1)),
            Some(page(2 * PER_PART + 2))
        );
        assert_eq!(
            table.lowest_unused(page(9 * PER_PART)),
            Some(page(9 * PER_PART))
        );

        // A table whose every number is in use has none: the last part of
        // the numbers, filled to the largest.
        let last_part = (u32::MAX - 1) / PER_PART;
        let filled: Vec<(u32, Option<u32>)> = (last_part * PER_PART + 1..=u32::MAX)
            .map(|number| (number, Some(1)))
            .collect();
        let full = with(&empty, &filled, 2);
        assert_eq!(full.highest(), Some(PageNumber::MAX));
        assert_eq!(full.lowest_unused(page(last_part * PER_PART + 1)), None);
        assert_eq!(full.lowest_unused(PageNumber::MAX), None);
    }

    #[test]
    fn a_table_answers_for_the_nodes_its_hand_over_gave_a_place() {
        let empty = Table::empty(Arc::default());
        let list: Arc<[Moved]> = Arc::from([moved(3, 7), moved(12, 7), moved(77, 9)]);
        let table = Edit::of(&empty).finish(head(4), Arc::clone(&list), 1);
        assert_eq!(table.moved(node(12)), Some(list[1].place));
        assert_eq!(table.moved(node(77)), Some(list[2].place));
        assert_eq!(table.moved(node(13)), None);
        assert_eq!(table.moved_nodes(), &list[..]);
    }

    #[test]
    fn a_state_that_nobody_holds_any_more_is_on_the_list() {
        let lineage = Arc::new(Lineage::default());
        let empty = Table::empty(Arc::clone(&lineage));
        let first = Arc::new(with(&empty, &[(1, Some(10))], 1));
        let second = with(&first, &[(1, Some(20))], 2);
        assert!(lineage.take_released().is_empty());

        // A second holder keeps the state off the list.
        let held = Arc::clone(&first);
        drop(first);
        assert!(lineage.take_released().is_empty());
        drop(held);
        assert_eq!(lineage.take_released(), [1]);
        assert!(lineage.take_released().is_empty(), "a number is given once");

        drop(second);
        drop(empty);
        assert_eq!(lineage.take_released(), [2, 0]);
    }

    #[test]
    fn a_part_is_the_size_of_its_table_page() {
        // What is made for each part that a write-back changes: the places
        // of one table page and their count, in one allocation with its
        // two counters.
        assert_eq!(std::mem::size_of::<Part>(), 4 * TABLE_ENTRIES + 4);
        assert!(std::mem::size_of::<Part>() + 16 <= 4_104);
    }
}
