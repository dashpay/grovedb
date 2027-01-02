//! Why each place is in the state it is in: the sessions, the newest state
//! of the table and those that are still held, and the pages that commits
//! adopted.
//!
//! [`Space`] says which places are taken, held and free. The [`Ledger`] is
//! what changes them, by the rules of [`seam`](super::seam):
//!
//! | What happens | Places |
//! | --- | --- |
//! | a session is given a place (S2, S3) | free to held |
//! | a session is dropped, or a write-back is recorded | what it was given and did not write: held to free |
//! | a commit adopts the pages of a load (S10) | stay held: only the log names them |
//! | the record of a write-back is durable | its new places, and those of the adopted pages it covers: held to taken. The places it replaces: taken to held |
//! | the write-back is handed over (S9) | each place it replaced that no held state of the table names: held to free |
//! | the last holder of a state of the table lets go of it | each place that only it still named: held to free |
//! | the record of a pin is durable | the pages its table lies in: free to taken, when they are laid out. The places its table names that a record has freed, or that only the log names: held to taken |
//! | the record of a write-back is durable while a pin stands | a place it replaces that the table of a pin names stays taken |
//! | the record of a pin's release is durable | the pages its table lay in: taken to free. Each place that it alone held: taken to held, and from there as any place that left the table |
//!
//! The ledger reads no file and writes none. Whoever carries a step out on
//! disk tells it when the step is durable.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
};

use lignin_format::{
    v2::{list::PagePlace, Adopted, Moved, PageNumber, Place},
    CommitVersion,
};

use super::{
    base::{lay_out_with, table_page_count, table_pages_at, take_places, Lies, OwnPage},
    error::{Error, Refusal},
    rules::{Rule, Rules},
    seam::WriteBack,
    space::{PlaceState, Space},
    table::{filler_number, range_of, reserved, Edit, Head, Lineage, Table},
};

/// The name of a session in its ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionId(u64);

/// What a session was given, and what a load wrote of it.
#[derive(Debug, Default)]
struct Given {
    places: BTreeSet<Place>,
    numbers: BTreeSet<PageNumber>,
    /// The last place it was given (S3).
    last: Option<Place>,
    /// What a load wrote and no commit has adopted (S10).
    staged: BTreeMap<PageNumber, Place>,
}

/// A place that left the newest state of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retired {
    page: PageNumber,
    place: Place,
    /// The order of the first state of the table that does not name it:
    /// only states before that one can.
    after: u64,
}

/// What a write-back is once it was held against the ledger: the lists of
/// its record, in the order their format asks for (S11), and the head of
/// the epoch it makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prepared {
    /// What the new epoch stands for.
    pub(crate) head: Head,
    /// Each page it wrote with its new place, and each number it gave up
    /// with none, by number.
    pub(crate) pages: Vec<PagePlace>,
    /// The places that leave the table, ascending.
    pub(crate) freed: Vec<Place>,
    /// The pages that the commits it covers adopted, by number.
    pub(crate) adopted: Vec<Adopted>,
    /// The nodes it gave a place, by identity.
    pub(crate) moved: Vec<Moved>,
}

/// A pin: a state of the table that a record of the journal holds, and
/// the pages that its table lies in, which are the pin's alone.
#[derive(Debug)]
struct Pinned {
    table: Arc<Table>,
    lies: Lies,
}

/// How many places of the table of a pin one part of a pass looks at, at
/// most. The store holds the lock over the ledger for one part, and a
/// commit, which publishes under that lock, waits for no more. The tests
/// of this crate take a part of a few places, so that every pass of
/// theirs is made in several.
pub(crate) const PASS: usize = if cfg!(test) { 5 } else { 4096 };

/// How a pass reaches the ledger for one part: whoever holds a lock over
/// the ledger takes it for the part and lets go of it behind.
pub(crate) type Reach<'a> =
    &'a mut dyn FnMut(&mut dyn FnMut(&mut Ledger) -> Result<(), Error>) -> Result<(), Error>;

/// Lays a pin of the held state `table` out, a part at a time: gives the
/// pages of its table places, which are taken from here on, makes their
/// images, and says which places the pin takes back. Those are the places
/// that `table` names and that no record names any more, or none yet: a
/// record freed them, or a commit adopted them and only the log says so.
///
/// Whoever calls holds the state and is the only one who records
/// anything, so no place that the table names changes its state between
/// two parts: a record alone turns a taken place into a held one, and a
/// held place that this state names stays held for as long as the state
/// is.
pub(crate) fn lay_out_pin(table: &Arc<Table>, reach: Reach<'_>) -> Result<PinPlan, Error> {
    reach(&mut |ledger| ledger.begin_pin(table))?;
    let mut taken_back = Vec::new();
    let mut pages = table.pages();
    let mut part = Vec::with_capacity(PASS);
    loop {
        part.clear();
        part.extend(pages.by_ref().take(PASS).map(|(_, place)| place));
        if part.is_empty() {
            break;
        }
        reach(&mut |ledger| ledger.taken_back_of(&part, &mut taken_back))?;
    }
    taken_back.sort_unstable();
    let mut places = Vec::new();
    reach(&mut |ledger| {
        places = take_places(&mut ledger.space, table_page_count(table))?;
        Ok(())
    })?;
    // The images are made with no lock held.
    match table_pages_at(table, &places) {
        Ok((lies, pages)) => Ok(PinPlan {
            lies,
            pages,
            taken_back,
        }),
        Err(error) => {
            reach(&mut |ledger| ledger.places_not_used(&places))?;
            Err(error)
        }
    }
}

/// The places that the release of the pin `id` frees, ascending, found a
/// part at a time: the pages its table lies in, and each place its table
/// names that the table of no other pin names and that the records do
/// not leave its page at. Nothing changes.
pub(crate) fn release_plan(id: u64, reach: Reach<'_>) -> Result<Vec<Place>, Error> {
    let mut pin = None;
    reach(&mut |ledger| {
        let held = ledger.pins.get(&id).ok_or(Error::NoPin { id })?;
        pin = Some((Arc::clone(&held.table), held.lies.places().collect()));
        Ok(())
    })?;
    let (table, mut freed): (Arc<Table>, Vec<Place>) = pin.ok_or(Error::NoPin { id })?;
    let mut pages = table.pages();
    let mut part = Vec::with_capacity(PASS);
    loop {
        part.clear();
        part.extend(pages.by_ref().take(PASS));
        if part.is_empty() {
            break;
        }
        reach(&mut |ledger| {
            ledger.alone_of(id, &part, &mut freed);
            Ok(())
        })?;
    }
    freed.sort_unstable();
    Ok(freed)
}

/// The record of the release of the pin `id` is durable, with the places
/// `freed` that [`release_plan`] gave: the pages its table lay in are
/// free, and each other place is free once nothing that the running
/// store holds names it. It is done a part at a time; between two parts
/// a place that the pin let go of is held, and is nobody's to take.
pub(crate) fn pin_released(id: u64, freed: &[Place], reach: Reach<'_>) -> Result<(), Error> {
    let mut pin = None;
    reach(&mut |ledger| {
        pin = Some(ledger.take_pin(id)?);
        Ok(())
    })?;
    let pin = pin.ok_or(Error::NoPin { id })?;
    let mut left = Vec::new();
    {
        let mut pages = (pin.table.pages()).filter(|(_, place)| freed.binary_search(place).is_ok());
        let mut part = Vec::with_capacity(PASS);
        loop {
            part.clear();
            part.extend(pages.by_ref().take(PASS));
            if part.is_empty() {
                break;
            }
            reach(&mut |ledger| ledger.let_go(&part, &mut left))?;
        }
    }
    // The pin's own hold on its state ends here.
    drop(pin);
    reach(&mut |ledger| ledger.released())?;
    for part in left.chunks(PASS) {
        reach(&mut |ledger| (part.iter()).try_for_each(|retired| ledger.settle(*retired, None)))?;
    }
    Ok(())
}

/// What the making of a pin writes and what its record says: the pages
/// its table lies in, with their images, and the places it takes back.
#[derive(Debug)]
pub(crate) struct PinPlan {
    /// Where the pages of the pin's table and of their directory lie.
    pub(crate) lies: Lies,
    /// Those pages, to write.
    pub(crate) pages: Vec<OwnPage>,
    /// The places that the pin's table names and that nothing durable
    /// names any more, ascending.
    pub(crate) taken_back: Vec<Place>,
}

/// A write-back whose record is durable and that was not handed over yet.
#[derive(Debug)]
struct Pending {
    prepared: Prepared,
    numbers: BTreeSet<PageNumber>,
}

/// The ledger of the places and page numbers of one open store.
#[derive(Debug)]
pub(crate) struct Ledger {
    rules: Rules,
    space: Space,
    lineage: Arc<Lineage>,
    latest: Arc<Table>,
    next_order: u64,
    /// Every state of the table that may still be held, by its order.
    alive: BTreeMap<u64, Weak<Table>>,
    /// The places that left the newest state and that a held state still
    /// names, by the order of that state.
    blocked: BTreeMap<u64, Vec<Retired>>,
    /// The numbers that were given out and that the newest state has no
    /// place for yet (S2).
    numbers: BTreeSet<PageNumber>,
    /// Every number below this one is in use or given out: where the
    /// search for the next number begins.
    floor: PageNumber,
    sessions: BTreeMap<SessionId, Given>,
    next_session: u64,
    /// The pages that commits above the covered one adopted, in the order
    /// of their commits.
    adopted: Vec<(CommitVersion, Adopted)>,
    pending: Option<Pending>,
    /// The pins that stand, by their ids.
    pins: BTreeMap<u64, Pinned>,
    /// How many places the write-backs and the tables of the pins of
    /// this session took: what the rule for holes counts by (H5).
    taken: u64,
    /// How many of them the last write-back took.
    last_back: u64,
    /// The count at the makings of the two newest checkpoints of this
    /// session: at the newest, and at the one before it.
    makings: [Option<u64>; 2],
    /// The places that left the table and became free since the store
    /// last took them ([`Self::take_freed`]).
    freed: Vec<Place>,
}

fn misplaced(result: Result<(), super::space::Misplaced>) -> Result<(), Error> {
    result.map_err(Error::Misplaced)
}

impl Ledger {
    /// The ledger of a store whose table is `table` as the records of its
    /// journal left it and whose places are `space` as they left them,
    /// after which the commits of `adoptions` adopted pages, in the order
    /// of the commits.
    pub(crate) fn new(
        rules: Rules,
        mut space: Space,
        table: Table,
        adoptions: Vec<(CommitVersion, Adopted)>,
        pins: Vec<(u64, Table, Lies)>,
    ) -> Result<Self, Error> {
        let lineage = table.lineage();
        let mut next_order = table.order() + 1;
        // The state of each pin stands in the order of the states of this
        // store: whoever reads one is a holder of a state like any other,
        // also behind the release of the pin.
        let mut alive = BTreeMap::new();
        let pins: BTreeMap<u64, Pinned> = (pins.into_iter())
            .map(|(id, pinned, lies)| {
                let table = Arc::new(pinned.in_order(Arc::clone(&lineage), next_order));
                alive.insert(next_order, Arc::downgrade(&table));
                next_order += 1;
                (id, Pinned { table, lies })
            })
            .collect();
        let pinned = |adopted: &Adopted| {
            (pins.values()).any(|pin| pin.table.place(adopted.page) == Some(adopted.place))
        };
        let mut latest = table;
        if !adoptions.is_empty() {
            let mut edit = Edit::of(&latest);
            for (_, adopted) in &adoptions {
                // A place that the table of a pin names for the page is
                // taken, and stays so.
                if !(space.state(adopted.place) == PlaceState::Taken && pinned(adopted)) {
                    misplaced(space.change(adopted.place, PlaceState::Free, PlaceState::Held))?;
                }
                edit.set(adopted.page, Some(adopted.place));
            }
            latest = edit.finish(latest.head(), latest.moved_list(), next_order);
            next_order += 1;
        }
        let latest = Arc::new(latest);
        alive.insert(latest.order(), Arc::downgrade(&latest));
        Ok(Self {
            rules,
            space,
            lineage,
            latest,
            next_order,
            alive,
            blocked: BTreeMap::new(),
            numbers: BTreeSet::new(),
            floor: PageNumber::MIN,
            sessions: BTreeMap::new(),
            next_session: 0,
            adopted: adoptions,
            pending: None,
            pins,
            taken: 0,
            last_back: 0,
            makings: [None; 2],
            freed: Vec::new(),
        })
    }

    /// The newest state of the table.
    pub(crate) fn latest(&self) -> Arc<Table> {
        Arc::clone(&self.latest)
    }

    /// The account of the places.
    #[cfg(test)]
    pub(crate) fn space(&self) -> &Space {
        &self.space
    }

    /// The pages that commits above the covered one adopted.
    #[cfg(test)]
    pub(crate) fn adopted(&self) -> &[(CommitVersion, Adopted)] {
        &self.adopted
    }

    /// Begins a session: a write-back or a load.
    pub(crate) fn begin(&mut self) -> Result<SessionId, Error> {
        self.released()?;
        let session = SessionId(self.next_session);
        self.next_session += 1;
        self.sessions.insert(session, Given::default());
        Ok(session)
    }

    fn given(&mut self, session: SessionId) -> Result<&mut Given, Error> {
        self.sessions.get_mut(&session).ok_or(Error::NoSession)
    }

    /// The lowest page number that the newest state of the table has no
    /// place for and that is not reserved (S4), reserved for `session`.
    /// A number of the store's own is given to no session (F1).
    pub(crate) fn number(&mut self, session: SessionId) -> Result<PageNumber, Error> {
        self.given(session)?;
        let after = |page: PageNumber| {
            PageNumber::new(page.get().checked_add(1).ok_or(Error::NoNumber)?)
                .ok_or(Error::NoNumber)
        };
        let mut from = self.floor;
        let number = loop {
            let unused = self.latest.lowest_unused(from).ok_or(Error::NoNumber)?;
            if !self.numbers.contains(&unused) && !reserved(unused) {
                break unused;
            }
            from = after(unused)?;
        };
        self.floor = after(number).unwrap_or(number);
        self.numbers.insert(number);
        self.given(session)?.numbers.insert(number);
        Ok(number)
    }

    /// Has the search for the next number begin at `floor`, as if every
    /// number below it were given out: for a test that needs numbers
    /// beyond a border without asking for a million.
    #[cfg(test)]
    pub(crate) fn begin_numbers_at(&mut self, floor: PageNumber) {
        self.floor = floor;
    }

    /// A number below the floor may be unused again.
    fn lower_floor(&mut self, unused: Option<PageNumber>) {
        if let Some(unused) = unused {
            self.floor = self.floor.min(unused);
        }
    }

    /// The lowest free place above the last that `session` was given (S3),
    /// reserved for it (S2).
    pub(crate) fn place(&mut self, session: SessionId) -> Result<Place, Error> {
        let last = self.given(session)?.last;
        let place = if self.rules.holds(Rule::FreePlaces) {
            self.space.lowest_free(last).ok_or(Error::NoPlace)?
        } else {
            // The defect: the lowest place above the last, whatever names it.
            let (file, index) = last.map_or((1, 1), |last| (last.file(), last.index() + 1));
            Place::new(file, index).ok_or(Error::NoPlace)?
        };
        // Under the defect a place that something names is given out as
        // it is.
        let free = self.space.state(place) == PlaceState::Free;
        if self.rules.holds(Rule::Reserved) && (free || self.rules.holds(Rule::FreePlaces)) {
            misplaced(self.space.change(place, PlaceState::Free, PlaceState::Held))?;
        }
        let given = self.given(session)?;
        given.places.insert(place);
        given.last = Some(place);
        Ok(place)
    }

    /// Ends a session that was neither recorded nor adopted: what it was
    /// given is free again.
    pub(crate) fn drop_session(&mut self, session: SessionId) -> Result<(), Error> {
        let Some(given) = self.sessions.remove(&session) else {
            return Ok(());
        };
        for place in &given.places {
            misplaced(
                self.space
                    .change(*place, PlaceState::Held, PlaceState::Free),
            )?;
        }
        for number in &given.numbers {
            self.numbers.remove(number);
        }
        self.lower_floor(given.numbers.first().copied());
        Ok(())
    }

    /// Holds a write of a load against what the load was given (S10), and
    /// notes it once the image is written.
    pub(crate) fn check_write(
        &self,
        session: SessionId,
        page: PageNumber,
        place: Place,
    ) -> Result<(), Error> {
        let given = self.sessions.get(&session).ok_or(Error::NoSession)?;
        if !given.numbers.contains(&page) {
            return Err(Refusal::ForeignPage { page }.into());
        }
        if !given.places.contains(&place) {
            return Err(Refusal::ForeignPlace { place }.into());
        }
        if given.staged.contains_key(&page) {
            return Err(Refusal::PageTwice { page }.into());
        }
        if given.staged.values().any(|written| *written == place) {
            return Err(Refusal::PlaceTwice { place }.into());
        }
        Ok(())
    }

    /// Notes that the load `session` wrote the image of `page` at `place`.
    pub(crate) fn wrote(
        &mut self,
        session: SessionId,
        page: PageNumber,
        place: Place,
    ) -> Result<(), Error> {
        self.check_write(session, page, place)?;
        self.given(session)?.staged.insert(page, place);
        Ok(())
    }

    /// What the load `session` wrote, by page number.
    pub(crate) fn staged(&self, session: SessionId) -> Result<Vec<Adopted>, Error> {
        let given = self.sessions.get(&session).ok_or(Error::NoSession)?;
        Ok((given.staged.iter())
            .map(|(&page, &place)| Adopted { page, place })
            .collect())
    }

    /// The commit `version` adopts what the load `session` wrote: the
    /// pages are in the newest state of the table from here on, and what
    /// the load was given and did not write is free again.
    pub(crate) fn adopt(
        &mut self,
        session: SessionId,
        version: CommitVersion,
    ) -> Result<Arc<Table>, Error> {
        let given = self.sessions.remove(&session).ok_or(Error::NoSession)?;
        let written: BTreeSet<Place> = given.staged.values().copied().collect();
        for place in given.places.difference(&written) {
            misplaced(
                self.space
                    .change(*place, PlaceState::Held, PlaceState::Free),
            )?;
        }
        for number in &given.numbers {
            self.numbers.remove(number);
        }
        self.lower_floor(given.numbers.first().copied());
        let mut edit = Edit::of(&self.latest);
        for (&page, &place) in &given.staged {
            edit.set(page, Some(place));
            self.adopted.push((version, Adopted { page, place }));
        }
        let table = edit.finish(
            self.latest.head(),
            self.latest.moved_list(),
            self.next_order,
        );
        Ok(self.publish(table))
    }

    /// Makes `table` the newest state.
    fn publish(&mut self, table: Table) -> Arc<Table> {
        self.next_order = table.order() + 1;
        let table = Arc::new(table);
        self.alive.insert(table.order(), Arc::downgrade(&table));
        self.latest = Arc::clone(&table);
        table
    }

    /// The fillers that the write-back `value` has to write, and those it
    /// has to give up (F2): after it, every directory range below the one
    /// that holds the highest page of its epoch has a filler, and no
    /// other range has one.
    pub(crate) fn fillers(&self, value: &WriteBack) -> (Vec<PageNumber>, Vec<PageNumber>) {
        // The table as the record of the write-back leaves it.
        let mut edit = Edit::of(&self.latest);
        for (version, adopted) in &self.adopted {
            if *version > value.covers() {
                edit.set(adopted.page, None);
            }
        }
        for ((page, place), _) in value.images() {
            edit.set(page, Some(place));
        }
        for &page in value.given_up() {
            edit.set(page, None);
        }
        let after = edit.finish(self.latest.head(), self.latest.moved_list(), u64::MAX);
        let needed = after.highest_unreserved().map_or(0, range_of);
        let has =
            |range: &u32| filler_number(*range).is_some_and(|number| after.place(number).is_some());
        let highest = after.highest().map_or(0, range_of);
        let write = (0..needed)
            .filter(|range| !has(range))
            .filter_map(filler_number)
            .collect();
        let give_up = (needed..=highest)
            .filter(has)
            .filter_map(filler_number)
            .collect();
        (write, give_up)
    }

    /// As [`Self::prepare_with`], for a write-back with no filler.
    #[cfg(test)]
    pub(crate) fn prepare(&self, session: SessionId, value: &WriteBack) -> Result<Prepared, Error> {
        self.prepare_with(session, value, &[], &[])
    }

    /// Holds a write-back against the ledger, after its own check, and
    /// makes the lists of its record. `fillers` are the fillers the store
    /// writes with it, at places of the session, and `gone` those it gives
    /// up. Nothing changes.
    pub(crate) fn prepare_with(
        &self,
        session: SessionId,
        value: &WriteBack,
        fillers: &[(PageNumber, Place)],
        gone: &[PageNumber],
    ) -> Result<Prepared, Error> {
        value.check()?;
        let given = self.sessions.get(&session).ok_or(Error::NoSession)?;
        let later = |page: PageNumber| {
            (self.adopted.iter())
                .any(|(version, adopted)| *version > value.covers() && adopted.page == page)
        };
        let mut pages = Vec::with_capacity(value.images().len() + value.given_up().len());
        let mut freed = Vec::new();
        // A place that leaves the table is freed, unless the table of a
        // pin names it. Without the rule the defect: it is freed.
        let mut leave = |page: PageNumber, place: Place| {
            if !(self.rules.holds(Rule::PinnedKept) && self.pinned(page, place, None)) {
                freed.push(place);
            }
        };
        let mut edit = Edit::of(&self.latest);
        for ((page, place), _) in value.images() {
            if !given.places.contains(&place) {
                return Err(Refusal::ForeignPlace { place }.into());
            }
            let before = self.latest.place(page);
            if later(page) || reserved(page) || (before.is_none() && !given.numbers.contains(&page))
            {
                return Err(Refusal::ForeignPage { page }.into());
            }
            if let Some(before) = before {
                leave(page, before);
            }
            edit.set(page, Some(place));
            pages.push(PagePlace {
                page,
                place: Some(place),
            });
        }
        for &page in value.given_up() {
            let before = self.latest.place(page);
            let Some(before) = before.filter(|_| !later(page) && !reserved(page)) else {
                return Err(Refusal::ForeignPage { page }.into());
            };
            leave(page, before);
            edit.set(page, None);
            pages.push(PagePlace { page, place: None });
        }
        // The fillers are pages of the record like any other.
        for &(page, place) in fillers {
            if !given.places.contains(&place) {
                return Err(Refusal::ForeignPlace { place }.into());
            }
            if let Some(before) = edit.set(page, Some(place)) {
                leave(page, before);
            }
            pages.push(PagePlace {
                page,
                place: Some(place),
            });
        }
        for &page in gone {
            let Some(before) = edit.set(page, None) else {
                return Err(Refusal::ForeignPage { page }.into());
            };
            leave(page, before);
            pages.push(PagePlace { page, place: None });
        }
        // The pages that stay are pages of the new epoch: as the covered
        // commit has them, so none that a later commit adopted.
        let stays = (value.top_pages().iter().map(|(page, _)| *page)).chain(value.flat_root());
        for page in stays {
            if edit.place(page).is_none() || later(page) || reserved(page) {
                return Err(Refusal::NoSuchPage { page }.into());
            }
        }
        let head = self.latest.head();
        if value.covers() < head.covers {
            return Err(Refusal::Covers {
                covers: value.covers(),
                covered: head.covers,
            }
            .into());
        }
        if value.counter() < head.counter {
            return Err(Refusal::Counter.into());
        }
        let Some(epoch) = head.epoch.next() else {
            return Err(Refusal::Epoch.into());
        };
        let mut adopted: Vec<Adopted> = (self.adopted.iter())
            .filter(|(version, _)| *version <= value.covers())
            .map(|(_, adopted)| *adopted)
            .collect();
        let mut moved = value.moved_nodes().to_vec();
        pages.sort_unstable_by_key(|page| page.page);
        freed.sort_unstable();
        adopted.sort_unstable_by_key(|adopted| adopted.page);
        moved.sort_unstable_by_key(|moved| moved.identity);
        Ok(Prepared {
            head: Head {
                epoch,
                covers: value.covers(),
                counter: value.counter(),
                flat_root: value.flat_root(),
            },
            pages,
            freed,
            adopted,
            moved,
        })
    }

    /// The record of the write-back that `prepared` was made of is
    /// durable: its places are taken, those it replaced are free on disk
    /// and held until the hand-over, and what the session was given beside
    /// is free.
    pub(crate) fn recorded(&mut self, session: SessionId, prepared: Prepared) -> Result<(), Error> {
        let given = self.sessions.remove(&session).ok_or(Error::NoSession)?;
        let mut unwritten = given.places;
        for adopted in &prepared.adopted {
            // A pin whose table names the place took it back.
            if self.space.state(adopted.place) == PlaceState::Taken
                && self.pinned(adopted.page, adopted.place, None)
            {
                continue;
            }
            misplaced(
                self.space
                    .change(adopted.place, PlaceState::Held, PlaceState::Taken),
            )?;
        }
        (self.adopted).retain(|(version, _)| *version > prepared.head.covers);
        let mut written = 0;
        for page in &prepared.pages {
            if let Some(place) = page.place {
                misplaced(
                    self.space
                        .change(place, PlaceState::Held, PlaceState::Taken),
                )?;
                unwritten.remove(&place);
                written += 1;
            }
        }
        self.taken += written;
        self.last_back = written;
        for place in &prepared.freed {
            misplaced(
                self.space
                    .change(*place, PlaceState::Taken, PlaceState::Held),
            )?;
        }
        for place in unwritten {
            misplaced(self.space.change(place, PlaceState::Held, PlaceState::Free))?;
        }
        self.pending = Some(Pending {
            prepared,
            numbers: given.numbers,
        });
        Ok(())
    }

    /// The commit that the last write-back whose record is durable
    /// covers, handed over or not.
    pub(crate) fn recorded_covers(&self) -> CommitVersion {
        match &self.pending {
            Some(pending) => pending.prepared.head.covers,
            None => self.latest.head().covers,
        }
    }

    /// Whether a write-back was recorded and not handed over yet.
    pub(crate) fn owes_hand_over(&self) -> bool {
        self.pending.is_some()
    }

    /// Hands the recorded write-back over: the newest state of the table
    /// is that of its epoch, with the pages that commits adopted since,
    /// and each place it replaced is free once no held state names it
    /// (S9).
    pub(crate) fn hand_over(&mut self) -> Result<Arc<Table>, Error> {
        let Some(pending) = self.pending.take() else {
            return Err(Error::NoSession);
        };
        let Pending { prepared, numbers } = pending;
        for number in &numbers {
            self.numbers.remove(number);
        }
        self.lower_floor(numbers.first().copied());
        let given_up = (prepared.pages.iter()).find(|page| page.place.is_none());
        self.lower_floor(given_up.map(|page| page.page));
        let before = Arc::clone(&self.latest);
        let mut edit = Edit::of(&before);
        let mut retired = Vec::with_capacity(prepared.freed.len());
        let after = self.next_order;
        for page in &prepared.pages {
            if let Some(place) = edit.set(page.page, page.place) {
                retired.push(Retired {
                    page: page.page,
                    place,
                    after,
                });
            }
        }
        let table = edit.finish(prepared.head, Arc::from(prepared.moved), after);
        self.publish(table);
        drop(before);
        self.released()?;
        for place in retired {
            self.settle(place, None)?;
        }
        Ok(self.latest())
    }

    /// Frees a retired place, or notes the held state that still names it.
    fn settle(&mut self, retired: Retired, not: Option<u64>) -> Result<(), Error> {
        if self.rules.holds(Rule::PinnedKept) && self.pinned(retired.page, retired.place, None) {
            // The table of a pin names it: it is taken, and the release
            // of the pin settles it.
            return Ok(());
        }
        let alive = if self.rules.holds(Rule::HeldTables) {
            self.alive.range(..retired.after)
        } else {
            // The defect: no held state of the table is asked.
            self.alive.range(..0)
        };
        let blocker = (alive.rev())
            .filter(|(order, _)| Some(**order) != not)
            .find(|(_, table)| {
                (table.upgrade())
                    .is_some_and(|table| table.place(retired.page) == Some(retired.place))
            })
            .map(|(order, _)| *order);
        match blocker {
            Some(order) => self.blocked.entry(order).or_default().push(retired),
            None => {
                misplaced(
                    self.space
                        .change(retired.place, PlaceState::Held, PlaceState::Free),
                )?;
                self.freed.push(retired.place);
            }
        }
        Ok(())
    }

    /// The places that left the table and became free since this was
    /// last asked, and are free still. No state of the table names one
    /// of them any more, so no reader asks for the image that lay there:
    /// the pool forgets it (`write`, W16). A place that a session was
    /// given since is not among them: what lies there now is another
    /// image.
    pub(crate) fn take_freed(&mut self) -> Vec<Place> {
        let mut freed = std::mem::take(&mut self.freed);
        freed.retain(|place| self.space.state(*place) == PlaceState::Free);
        freed
    }

    /// Takes in the states of the table that nobody holds any more: each
    /// place that only such a state still named is free (S9).
    pub(crate) fn released(&mut self) -> Result<(), Error> {
        for order in self.lineage.take_released() {
            self.alive.remove(&order);
            for retired in self.blocked.remove(&order).unwrap_or_default() {
                self.settle(retired, Some(order))?;
            }
        }
        Ok(())
    }

    /// Whether the table of a pin other than `not` has `page` at `place`.
    fn pinned(&self, page: PageNumber, place: Place, not: Option<u64>) -> bool {
        (self.pins.iter()).any(|(id, pin)| Some(*id) != not && pin.table.place(page) == Some(place))
    }

    /// The place that the records of the journal leave `page` at: the
    /// newest state with the write-back that was recorded and not handed
    /// over, and without the pages that commits adopted and no record
    /// covers.
    fn recorded_place(&self, page: PageNumber) -> Option<Place> {
        if let Some(pending) = &self.pending {
            let pages = &pending.prepared.pages;
            if let Ok(at) = pages.binary_search_by_key(&page, |written| written.page) {
                return pages[at].place;
            }
        }
        let place = self.latest.place(page)?;
        let only_logged = (self.adopted.iter())
            .any(|(_, adopted)| adopted.page == page && adopted.place == place);
        (!only_logged).then_some(place)
    }

    /// Lays a pin of the held state `table` out as [`lay_out_pin`] does,
    /// in one call.
    #[cfg(test)]
    pub(crate) fn lay_out_pin(&mut self, table: &Arc<Table>) -> Result<PinPlan, Error> {
        lay_out_pin(table, &mut |part| part(self))
    }

    /// The beginning of the layout of a pin of the held state `table`.
    fn begin_pin(&mut self, table: &Arc<Table>) -> Result<(), Error> {
        self.released()?;
        if !Arc::ptr_eq(&table.lineage(), &self.lineage) {
            return Err(Error::Damaged {
                what: "a pin is asked for a state of the table of another store",
            });
        }
        Ok(())
    }

    /// Of `places`, a part of the places that the held state of a pin
    /// names, those that the pin takes back are put into `taken_back`.
    fn taken_back_of(&self, places: &[Place], taken_back: &mut Vec<Place>) -> Result<(), Error> {
        debug_assert!(places.len() <= PASS);
        for &place in places {
            match self.space.state(place) {
                PlaceState::Taken => {}
                // Without the rule the defect: nothing is taken back.
                PlaceState::Held if self.rules.holds(Rule::TakenBack) => taken_back.push(place),
                PlaceState::Held => {}
                PlaceState::Free => {
                    return Err(Error::Damaged {
                        what: "a held state of the table names a place that is free",
                    });
                }
            }
        }
        Ok(())
    }

    /// The places that were taken for the pages of a pin's table are
    /// free again: the pages were not made.
    fn places_not_used(&mut self, places: &[Place]) -> Result<(), Error> {
        for place in places {
            misplaced(
                self.space
                    .change(*place, PlaceState::Taken, PlaceState::Free),
            )?;
        }
        Ok(())
    }

    /// The pin that `plan` was laid out for was not made: the pages of its
    /// table are free again.
    pub(crate) fn pin_not_made(&mut self, plan: &PinPlan) -> Result<(), Error> {
        for place in plan.lies.places() {
            misplaced(
                self.space
                    .change(place, PlaceState::Taken, PlaceState::Free),
            )?;
        }
        Ok(())
    }

    /// The record of the pin `id` of the state `table` is durable: what
    /// it takes back is taken, and no held state has to keep it.
    pub(crate) fn pin_made(
        &mut self,
        id: u64,
        table: Arc<Table>,
        plan: &PinPlan,
    ) -> Result<(), Error> {
        if id == 0 || self.pins.contains_key(&id) {
            return Err(Error::Damaged {
                what: "a pin is made under an id that is zero or that a pin has",
            });
        }
        for place in &plan.taken_back {
            misplaced(
                self.space
                    .change(*place, PlaceState::Held, PlaceState::Taken),
            )?;
        }
        for kept in self.blocked.values_mut() {
            kept.retain(|retired| plan.taken_back.binary_search(&retired.place).is_err());
        }
        self.blocked.retain(|_, kept| !kept.is_empty());
        let lies = plan.lies.clone();
        self.pins.insert(id, Pinned { table, lies });
        self.taken += plan.pages.len() as u64;
        Ok(())
    }

    /// A checkpoint was made that stands on a pin: the count of the
    /// places taken is kept as it is now, with that of the making before
    /// it (H5).
    pub(crate) fn checkpoint_made(&mut self) {
        self.makings = [Some(self.taken), self.makings[0]];
    }

    /// How many free places the rule for holes leaves unpunched (H5),
    /// where `stands` says whether a checkpoint stands on a pin of the
    /// store; `None` where it leaves them all.
    pub(crate) fn kept_unpunched(&self, stands: bool) -> Option<u64> {
        if !stands {
            return Some(self.last_back);
        }
        let [Some(newest), Some(before)] = self.makings else {
            return None;
        };
        Some(
            (newest - before)
                .max(self.taken - newest)
                .max(self.last_back),
        )
    }

    /// The ids of the pins that stand.
    pub(crate) fn pins(&self) -> impl Iterator<Item = u64> + '_ {
        self.pins.keys().copied()
    }

    /// The state that the pin `id` holds.
    pub(crate) fn pin_table(&self, id: u64) -> Option<Arc<Table>> {
        self.pins.get(&id).map(|pin| Arc::clone(&pin.table))
    }

    /// The pins that stand: each with its id, the state it holds and the
    /// pages that the table of that state lies in.
    pub(crate) fn standing(&self) -> Vec<(u64, Arc<Table>, Lies)> {
        (self.pins.iter())
            .map(|(id, pin)| (*id, Arc::clone(&pin.table), pin.lies.clone()))
            .collect()
    }

    /// The places that the release of the pin `id` frees, as
    /// [`release_plan`] finds them, in one call.
    #[cfg(test)]
    pub(crate) fn release_plan(&mut self, id: u64) -> Result<Vec<Place>, Error> {
        release_plan(id, &mut |part| part(self))
    }

    /// Of `pages`, a part of what the table of the pin `id` names, the
    /// places that the pin alone holds are put into `freed`.
    fn alone_of(&self, id: u64, pages: &[(PageNumber, Place)], freed: &mut Vec<Place>) {
        debug_assert!(pages.len() <= PASS);
        for &(page, place) in pages {
            // Without the rule the defect: what another holds is freed.
            let alone = !self.rules.holds(Rule::ReleaseAlone)
                || (!self.pinned(page, place, Some(id))
                    && self.recorded_place(page) != Some(place));
            if alone {
                freed.push(place);
            }
        }
    }

    /// The record of the release of the pin `id` is durable, as
    /// [`pin_released`] takes it, in one call.
    #[cfg(test)]
    pub(crate) fn pin_released(&mut self, id: u64, freed: &[Place]) -> Result<(), Error> {
        pin_released(id, freed, &mut |part| part(self))
    }

    /// Takes the pin `id` out of the pins that stand: the pages its table
    /// lay in are free. What its state names is as it was.
    fn take_pin(&mut self, id: u64) -> Result<Pinned, Error> {
        let pin = self.pins.remove(&id).ok_or(Error::NoPin { id })?;
        for place in pin.lies.places() {
            misplaced(
                self.space
                    .change(place, PlaceState::Taken, PlaceState::Free),
            )?;
        }
        Ok(pin)
    }

    /// A released pin lets go of `pages`, a part of the places that its
    /// release frees: each is held from here on, and those that the
    /// newest state does not name are put into `left`, to be settled.
    fn let_go(
        &mut self,
        pages: &[(PageNumber, Place)],
        left: &mut Vec<Retired>,
    ) -> Result<(), Error> {
        debug_assert!(pages.len() <= PASS);
        let after = self.next_order;
        for &(page, place) in pages {
            misplaced(
                self.space
                    .change(place, PlaceState::Taken, PlaceState::Held),
            )?;
            // A place that the newest state still names is held by what
            // holds it there: a commit that adopted it, or the write-back
            // that replaces it and was not handed over.
            if self.latest.place(page) != Some(place) {
                left.push(Retired { page, place, after });
            }
        }
        Ok(())
    }

    /// The table as the last record left it: the newest state without the
    /// pages that commits adopted since, whose groups bring them. It is
    /// a state of its own, which nothing holds.
    pub(crate) fn recorded_table(&self) -> Table {
        let mut edit = Edit::of(&self.latest);
        // Without the rule the defect: the adopted pages stay in it.
        let adopted = (self.adopted.iter()).filter(|_| self.rules.holds(Rule::BaseAsRecorded));
        for (_, adopted) in adopted {
            edit.set(adopted.page, None);
        }
        edit.finish(self.latest.head(), self.latest.moved_list(), u64::MAX)
    }

    /// Lays the base of `table` out in the places of the store: its new
    /// pages are taken from here on. `shared` is the base in force.
    pub(crate) fn lay_out_base(
        &mut self,
        table: &Table,
        shared: (&Table, &Lies),
    ) -> Result<(Lies, Vec<OwnPage>), Error> {
        if !self.rules.holds(Rule::BaseKept) {
            // The defect: the directory and the free map of the base in
            // force are places like any other for the next one.
            let (_, lies) = shared;
            for place in (lies.directory.iter()).chain(&lies.free_map) {
                misplaced(
                    self.space
                        .change(*place, PlaceState::Taken, PlaceState::Free),
                )?;
            }
        }
        let clean = self.rules.holds(Rule::CleanFreeMap);
        let pins: Vec<(&Table, &Lies)> = (self.pins.values())
            .map(|pin| (&*pin.table, &pin.lies))
            .collect();
        lay_out_with(table, &mut self.space, Some(shared), &pins, clean)
    }

    /// A base took the place of another: the pages of `gone` that `stays`
    /// does not share are free. With the new base and the one before, the
    /// base is in force; the other way round, it was not made.
    pub(crate) fn base_replaced(&mut self, stays: &Lies, gone: &Lies) -> Result<(), Error> {
        let kept: BTreeSet<Place> = stays.places().collect();
        for place in gone.places().filter(|place| !kept.contains(place)) {
            if !self.rules.holds(Rule::BaseKept) && self.space.state(place) == PlaceState::Free {
                continue;
            }
            misplaced(
                self.space
                    .change(place, PlaceState::Taken, PlaceState::Free),
            )?;
        }
        Ok(())
    }

    /// Reserves places for holes: the highest free places that a hole
    /// can be made of, up to `most` of them, are held from here on,
    /// ascending (H4). The second list is empty; without the rule it has
    /// the defect's places, which are held for another and stay so.
    pub(crate) fn reserve_holes(&mut self, most: usize) -> Result<(Vec<Place>, Vec<Place>), Error> {
        self.released()?;
        let reserved = self.space.unpunched(most);
        for place in &reserved {
            misplaced(
                self.space
                    .change(*place, PlaceState::Free, PlaceState::Held),
            )?;
        }
        let mut others = Vec::new();
        if !self.rules.holds(Rule::PunchFree) {
            // The defect: what is held for another is punched as well.
            let held = self.space.places(PlaceState::Held);
            others = held
                .filter(|place| reserved.binary_search(place).is_err())
                .take(most)
                .collect();
        }
        Ok((reserved, others))
    }

    /// The punch of the places `reserved` has ended: they are free again,
    /// and the last `made` of them, the highest, are holes (H4).
    pub(crate) fn holes_made(&mut self, reserved: &[Place], made: usize) -> Result<(), Error> {
        let unmade = reserved.len() - made;
        for (at, place) in reserved.iter().enumerate() {
            misplaced(
                self.space
                    .change(*place, PlaceState::Held, PlaceState::Free),
            )?;
            if at >= unmade {
                misplaced(self.space.hole(*place))?;
            }
        }
        Ok(())
    }

    /// How many free places a hole can be made of, once the states of
    /// the table that nobody holds any more are taken in.
    pub(crate) fn unpunched(&mut self) -> Result<u64, Error> {
        self.released()?;
        Ok(self.space.count_unpunched())
    }

    /// How many places are held because a held state of the table still
    /// names them.
    #[cfg(test)]
    pub(crate) fn blocked(&self) -> usize {
        self.blocked.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests;
