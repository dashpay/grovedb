//! The relayout: a pass from the top of the spine, level by level, that
//! puts the records of the tree into new pages in the order a reader
//! comes to them.
//!
//! Groups put a new record beside the record that names it and share
//! out pages that hold too much, so over many groups a way from the root
//! meets more pages than it has to. A pass takes that back. With each
//! group it makes a number of new pages that the caller states, and it
//! goes on where it stood: where it stands is a [`Pass`], which the
//! caller keeps between the groups.
//!
//! # What a pass does
//!
//! A pass begins with the record of the root Merk's root, which goes
//! into a new page. From then on a record *waits* where a record in a
//! page of the pass names it and it does not lie in a page of the pass
//! itself: a child, or the root of a Merk that the record hosts. A page
//! of the pass is one that the pass made and that is still there.
//!
//! A new page takes first what waits under its own records, those in
//! the order they came into the page and under each the left child, the
//! right child and the hosted roots; then what waits under the records
//! of the pages that the pass made before, the page made first before
//! the others and its records in the order the page holds them. A
//! record goes in while the page is then no more than nine tenths
//! full; the first record of a page goes in, since no record is as
//! long as that. The record that does not fit ends the page and waits
//! on. A page whose records still name records that wait when it ends
//! goes behind the pages that wait.
//!
//! So the pages of a pass hold the tree level by level: a page with the
//! records under the page before it, as far as they fit.
//!
//! When nothing waits, the pass is at its end and another begins with
//! the root, at most one in a layout. The pages of the pass before are
//! then pages like any other.
//!
//! # What a record that is taken leaves behind
//!
//! The record that names it is written again with its new place, and
//! where that record lies in a page that was not made again for
//! anything else, that page is made for this alone
//! ([`MakeReport::relay_parents`](super::MakeReport::relay_parents)).
//!
//! The page that it lay in is made again without it. When the pages of
//! the layout are filled, each such page that still holds records, in
//! the order they lost their first, goes whole into the first of the
//! pages that lost records before it and stayed, the last sixteen of
//! them, that takes it and is then no more than nine tenths full: where
//! every record of it that no record of it names hangs from a record at
//! hand, so that no page is made for the move alone. Whether a page
//! takes another is judged by what the records of each take in the page
//! they lie in. A page that goes nowhere stays, and is one that the
//! pages after it may go into. What then is under half goes to a page
//! near it by the rule of every layout.
//!
//! # Where a pass stands still
//!
//! A group that makes a long layer puts every record of it into one
//! page, which the layout cuts once the pass has made its pages. A
//! record that the pass took out of that page would leave what hangs
//! from it there as trees of their own, and the page may then be cut
//! tree by tree, with a look at all its records for each cut. So a
//! pass takes no record out of a page that holds more than [`LONG`]
//! records. When the record that it would take next lies in such a
//! page, it ends the page that it fills and makes no further page in
//! this layout
//! ([`MakeReport::relay_stood`](super::MakeReport::relay_stood)), and
//! a pass that would begin with a root in such a page does not begin.
//! The layout then cuts every page that holds too much, as it does
//! after any pass, and the layout after it asks the same again of
//! the pages that wait.
//!
//! # What a pass does not reach
//!
//! A Merk that no element hosts, and a subtree that was dropped: no
//! record names their roots, so their records stay where the groups put
//! them.
//!
//! # What a pass relies on
//!
//! Nothing that the pages need. A pass names pages by their numbers and
//! never a record: what waits is found through the links of the records
//! that the pages hold when their turn comes. So a pass that was not
//! told of a write-back, or that is of another store, makes pages that
//! are as good to read: it takes records that need not move, or leaves
//! records to the pass after it. A pass is in memory alone; after an
//! open the caller has none and begins one.

use std::collections::VecDeque;

use lignin_format::v2::{Error as FormatError, PageNumber, Slot};
use lignin_store::v2::Pages;

use super::{fast::Set as HashSet, Layout, Made, Pg, To, CAP, NAMES, NEAR, SLOT_ENTRY};
use crate::maker::{
    error::{GroupFault, MakeError},
    group::RootKind,
};

/// Of a hundred bytes that the records of a page may take, those that a
/// page of the relayout is filled to.
const FILL: usize = 90;
/// The pages that lost records to the relayout and stayed, which a page
/// that lost records after them may go into: the last of them.
const OPEN: usize = 16;
/// The most records of a page that a pass takes one out of: eight
/// times what a page may hold. Only a page that a group filled and
/// the layout has not cut yet holds more. The number is above what
/// the measured runs of the maker's document meet. The fullest page
/// that a pass took a record out of held 854 records in a state
/// grown in key order by 800 nodes a write-back, 818 in the state
/// grown in a random order, 42 in an aging run, and 48 in the tests
/// of the maker that were there before this bound.
const LONG: usize = 8 * Slot::PER_PAGE;

/// Where a relayout stands: the pages that the pass made, and those of
/// them whose records may still name records that wait.
///
/// The caller keeps it between the groups: it gives it to
/// [`lay_out_relaying`](super::lay_out_relaying), and when the
/// write-back of a layout is carried out it tells the pass with
/// [`Pass::taken`], whether the layout was made with the pass or without.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pass {
    /// The pages of the pass whose records may name records that wait,
    /// the page made first at the front.
    queue: VecDeque<PageNumber>,
    /// The pages that the pass made and that are still there.
    made: HashSet<PageNumber>,
    begun: u64,
    pages: u64,
}

impl Pass {
    /// A pass that has not begun: the first layout begins it.
    pub fn new() -> Self {
        Self::default()
    }

    /// The passes that began.
    pub fn begun(&self) -> u64 {
        self.begun
    }

    /// The pages that the passes made, all together.
    pub fn pages(&self) -> u64 {
        self.pages
    }

    /// The pages of the pass whose records may name records that wait.
    pub fn waiting(&self) -> usize {
        self.queue.len()
    }

    /// The pages that wait, the one at the front first.
    #[cfg(test)]
    pub(crate) fn queued(&self) -> Vec<PageNumber> {
        self.queue.iter().copied().collect()
    }

    /// The pages that the pass made and that are still there.
    pub fn held(&self) -> usize {
        self.made.len()
    }

    /// Whether the pass made the page `page` and it is still there.
    pub fn holds(&self, page: PageNumber) -> bool {
        self.made.contains(&page)
    }

    /// Takes in what a layout made, once its write-back is carried out:
    /// how far the pass came in it, and the pages that are given up.
    pub fn taken(&mut self, made: &Made) {
        let step = made.step.as_ref();
        match step {
            Some(step) if step.began => {
                self.queue.clear();
                self.made.clear();
                self.begun += 1;
            }
            Some(step) => {
                self.queue.drain(..step.done.min(self.queue.len()));
            }
            None => {}
        }
        for number in made.back.given_up() {
            self.made.remove(number);
        }
        if let Some(step) = step {
            self.made.extend(&step.made);
            self.queue.extend(&step.wait);
            self.pages += step.pages;
        }
    }
}

/// How far a pass came in one layout, by the numbers of the pages.
#[derive(Debug, Default)]
pub(super) struct Step {
    /// A pass began in the layout: what the pass before held is void.
    began: bool,
    /// The pages at the front of the pass's queue that are done with.
    done: usize,
    /// The pages that the layout made for the pass that goes on, and
    /// those of them that wait.
    made: Vec<PageNumber>,
    wait: Vec<PageNumber>,
    /// The pages that the layout made for a pass, the one that ended in
    /// it too.
    pages: u64,
}

/// How far a pass came in a layout whose pages have no numbers yet: the
/// pages by their index in the layout.
#[derive(Debug, Default)]
pub(super) struct Doing {
    began: bool,
    /// The pages at the front of the pass's queue that are done with.
    done: usize,
    /// The pages that the layout made for the pass that goes on.
    made: Vec<usize>,
    /// Those of them that wait, and how many of these are done with.
    wait: Vec<usize>,
    waited: usize,
    pages: u64,
}

impl Doing {
    /// The step, once every page that stays has its number. A page that
    /// holds no record any more has none, and is no page of the pass.
    pub(super) fn step(&self, pages: &[Pg]) -> Step {
        let numbers = |indexes: &[usize]| -> Vec<PageNumber> {
            (indexes.iter())
                .filter(|&&page| !pages[page].recs.is_empty())
                .filter_map(|&page| pages[page].number)
                .collect()
        };
        Step {
            began: self.began,
            done: self.done,
            made: numbers(&self.made),
            wait: numbers(&self.wait[self.waited..]),
            pages: self.pages,
        }
    }
}

/// A place in the scan of a page for what waits under its records: the
/// page, and the first of its records that was not found to name
/// nothing that waits.
#[derive(Debug, Clone, Copy)]
struct Scan {
    page: usize,
    from: usize,
}

impl Layout {
    /// Whether the record that `to` names, which is the record `found`
    /// where it is in memory, lies in a page of the pass.
    fn of_pass(&self, found: Option<usize>, to: To, pass: &Pass, doing: &Doing) -> bool {
        let number = match (found, to) {
            (Some(index), _) => {
                let held = &self.pages[self.recs[index].page];
                if held.relaid {
                    return true;
                }
                held.number
            }
            (None, To::Page(place)) => Some(place.page()),
            (None, To::New(_)) => None,
        };
        !doing.began && number.is_some_and(|number| pass.made.contains(&number))
    }

    /// The first record that waits under the records of a page, from
    /// the scan's place on, with the record that names it; and the scan
    /// goes on to that record.
    fn waits_under(&self, scan: &mut Scan, pass: &Pass, doing: &Doing) -> Option<(To, usize)> {
        let held = &self.pages[scan.page].recs;
        while let Some(&above) = held.get(scan.from) {
            let waits = (0..NAMES)
                .filter_map(|position| Some((position, self.recs[above].names[position]?)))
                .find(|&(position, to)| {
                    !self.of_pass(self.below(above, position), to, pass, doing)
                });
            if let Some((_, to)) = waits {
                return Some((to, above));
            }
            scan.from += 1;
        }
        None
    }

    /// The record that `to` names, read with its page where it is not in
    /// memory.
    fn read_named<P: Pages>(&mut self, pages: &P, to: To) -> Result<usize, MakeError> {
        if let Some(index) = self.rec_of(to) {
            return Ok(index);
        }
        let place = match to {
            To::Page(place) => place,
            To::New(identity) => return Err(GroupFault::NoEntry { identity }.into()),
        };
        self.read_for_pass(pages, place.page())?;
        (self.rec_of(to)).ok_or(MakeError::Broken("a record names a place that holds none"))
    }

    /// Reads a page for the relayout.
    fn read_for_pass<P: Pages>(
        &mut self,
        pages: &P,
        number: PageNumber,
    ) -> Result<usize, MakeError> {
        let before = self.report.read;
        let index = self.load(pages, number)?;
        self.report.relay_read += self.report.read - before;
        Ok(index)
    }

    /// The page at the front of the pages that wait, read: a page of the
    /// pass's queue, and behind them the pages that this layout made.
    /// A number of the queue that the pass no longer holds, or that is
    /// no spine page of the epoch, is done with.
    fn front<P: Pages>(
        &mut self,
        pages: &P,
        pass: &Pass,
        doing: &mut Doing,
    ) -> Result<Option<usize>, MakeError> {
        while !doing.began {
            let Some(&number) = pass.queue.get(doing.done) else {
                break;
            };
            if pass.made.contains(&number) {
                match self.read_for_pass(pages, number) {
                    Ok(index) => return Ok(Some(index)),
                    Err(MakeError::Store(lignin_store::v2::Error::NoPage { .. }))
                    | Err(MakeError::Format(FormatError::WrongPageKind { .. })) => {}
                    Err(error) => return Err(error),
                }
            }
            doing.done += 1;
        }
        Ok(doing.wait.get(doing.waited).copied())
    }

    /// Whether the record lies in a page that holds more records than
    /// a pass takes one out of.
    fn in_long_page(&self, index: usize) -> bool {
        self.pages[self.recs[index].page].recs.len() > LONG
    }

    /// Makes the next `count` pages of the pass `pass`, and puts the
    /// pages that lost records to them into one another. It makes no
    /// further page once the pass stands still before a page that
    /// holds more than [`LONG`] records.
    pub(super) fn relay<P: Pages>(
        &mut self,
        pages: &P,
        pass: &Pass,
        count: u32,
    ) -> Result<(), MakeError> {
        let room = CAP * FILL / 100;
        let mut doing = Doing::default();
        // The pages that lost a record, in the order they lost it.
        let mut lost: Vec<usize> = Vec::new();
        // The root that a pass begins with, while it waits for its page.
        let mut root: Option<usize> = None;
        let mut front: Option<Scan> = None;
        let mut owed = count;
        // The record that would be taken next lies in a page that holds
        // more than `LONG` records: the pass stands still.
        let mut stood = false;
        while owed > 0 {
            // The page that is filled, once it has a record: the scan
            // of it for what waits under its own records.
            let mut local: Option<Scan> = None;
            // What its records take: a record that comes names nothing
            // in the page, and the record that names it may lie there.
            let mut used = 0usize;
            loop {
                let mut next: Option<(usize, Option<usize>)> = root.take().map(|root| (root, None));
                if let (None, Some(scan)) = (next, local.as_mut())
                    && let Some((to, above)) = self.waits_under(scan, pass, &doing)
                {
                    next = Some((self.read_named(pages, to)?, Some(above)));
                }
                while next.is_none() {
                    let Some(at) = self.front(pages, pass, &mut doing)? else {
                        break;
                    };
                    let mut scan = front
                        .filter(|scan| scan.page == at)
                        .unwrap_or(Scan { page: at, from: 0 });
                    let waits = self.waits_under(&mut scan, pass, &doing);
                    front = Some(scan);
                    match waits {
                        Some((to, above)) => {
                            next = Some((self.read_named(pages, to)?, Some(above)));
                        }
                        // Nothing waits under this page any more.
                        None if !doing.began && doing.done < pass.queue.len() => doing.done += 1,
                        None => doing.waited += 1,
                    }
                }
                let Some((below, above)) = next else {
                    break;
                };
                if self.in_long_page(below) {
                    stood = true;
                    break;
                }
                let page = match local {
                    Some(Scan { page, .. }) => {
                        let near = above.is_some_and(|above| self.recs[above].page == page);
                        let bytes = self.recs[below].alone + SLOT_ENTRY - NEAR * usize::from(near);
                        let full = self.pages[page].recs.len() == Slot::PER_PAGE;
                        if used + bytes > room || full {
                            break;
                        }
                        used += bytes;
                        page
                    }
                    None => {
                        let page = self.pages.len();
                        self.pages.push(Pg {
                            relaid: true,
                            ..Pg::default()
                        });
                        doing.made.push(page);
                        local = Some(Scan { page, from: 0 });
                        used = self.recs[below].alone + SLOT_ENTRY;
                        page
                    }
                };
                self.take_for_pass(below, above, page, &mut lost);
            }
            let Some(mut local) = local else {
                if stood {
                    break;
                }
                // Nothing waits: the pass is at its end, and the next
                // begins with the root Merk's root, where it has one
                // and a pass takes it out of its page.
                root = (self.roots.iter())
                    .find(|rooted| rooted.kind == RootKind::Base)
                    .and_then(|rooted| rooted.to)
                    .and_then(|to| self.rec_of(to));
                if doing.began || root.is_none() {
                    break;
                }
                if root.is_some_and(|root| self.in_long_page(root)) {
                    stood = true;
                    break;
                }
                doing.began = true;
                for page in doing.made.drain(..) {
                    self.pages[page].relaid = false;
                }
                doing.wait.clear();
                doing.waited = 0;
                front = None;
                continue;
            };
            debug_assert_eq!(used, self.used(local.page));
            owed -= 1;
            doing.pages += 1;
            self.report.relaid += 1;
            if self.waits_under(&mut local, pass, &doing).is_some() {
                doing.wait.push(local.page);
            }
            if stood {
                break;
            }
        }
        self.report.relay_stood += u64::from(stood);
        self.join_lost(lost, room);
        self.doing = Some(doing);
        Ok(())
    }

    /// Takes the record `below`, which the record `above` names, out of
    /// its page and into the page `to` of the pass.
    fn take_for_pass(
        &mut self,
        below: usize,
        above: Option<usize>,
        to: usize,
        lost: &mut Vec<usize>,
    ) {
        let from = self.recs[below].page;
        self.take(below);
        self.put(to, below);
        // It is written anew, and so is the record that names it: what
        // hangs from either may move with no page made for it.
        self.recs[below].at_hand = true;
        self.report.relay_moved += 1;
        if !self.pages[from].listed {
            self.pages[from].listed = true;
            lost.push(from);
        }
        if let Some(above) = above {
            self.recs[below].above = Some(above);
            let upper = self.recs[above].page;
            self.report.relay_parents += u64::from(!self.pages[upper].dirty);
            self.touch(above);
            self.recs[above].relinked = true;
        }
    }

    /// Puts each page that lost records to the pass and still holds
    /// some into the first of the last pages before it that stayed and
    /// takes it within `room`.
    fn join_lost(&mut self, lost: Vec<usize>, room: usize) {
        // The pages that stayed, each with what its records take and how
        // many they are.
        let mut open: Vec<(usize, usize, usize)> = Vec::new();
        for page in lost {
            self.pages[page].listed = false;
            let members = self.pages[page].recs.clone();
            if members.is_empty() {
                continue;
            }
            let tops: Vec<usize> = (members.iter().copied())
                .filter(|&index| {
                    !(self.recs[index].above).is_some_and(|above| {
                        !self.recs[above].gone && self.recs[above].page == page
                    })
                })
                .collect();
            let bytes: usize = members.iter().map(|&index| self.size(index)).sum();
            let into = match tops.iter().all(|&top| self.movable(top)) {
                true => open.iter_mut().find(|(_, used, count)| {
                    *used + bytes <= room && *count + members.len() <= Slot::PER_PAGE
                }),
                false => None,
            };
            let Some((into, used, count)) = into else {
                if open.len() == OPEN {
                    open.remove(0);
                }
                open.push((page, self.used(page), members.len()));
                continue;
            };
            *used += bytes;
            *count += members.len();
            let into = *into;
            for top in tops {
                self.move_subtree(top, page, into);
            }
            for &member in &members {
                self.recs[member].at_hand = true;
            }
            self.report.relay_joined += 1;
            self.report.relay_moved += members.len() as u64;
        }
    }
}
