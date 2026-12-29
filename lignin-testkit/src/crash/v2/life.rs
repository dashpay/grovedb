//! The sessions of a lineage: a store that is made or opened, the
//! operations that are drawn for it, and what the model is told of each.
//!
//! A session is the caller the store expects: it gives a commit the one
//! whole group of the next version, makes a write-back of what the newest
//! view has, hands it over, and takes an answer of the store at its word.
//! What the store answered is what the model is told, at the moment the
//! answer is there: the file system is frozen at every write boundary
//! with what was expected then ([`Watch`]).

use std::{collections::BTreeMap, fmt, path::PathBuf, sync::Arc};

use lignin_format::{
    v2::{
        log::GroupWriter, long_page, Adopted, Column, EntryValue, FlatLeafBuilder, Generation, Row,
        Slot,
    },
    CommitVersion,
};
use lignin_io::sim::{Chance, SimRng};
use lignin_store::v2::{
    Counter, Error, First, Identity, Image, Load, Loaded, Made, NodePlace, Options, PageNumber,
    Pages, PinnedPages, Place, Places, Store, View, WriteBack, TOP_LEVELS,
};

use super::{
    model::{Change, Commit, Content, Model, MovedNode, Pinned, State},
    watch::Watch,
};

/// What a run counts, by name.
pub type Tally = BTreeMap<&'static str, u64>;

/// Adds `by` to the count `name`.
pub fn count(tally: &mut Tally, name: &'static str, by: u64) {
    *tally.entry(name).or_default() += by;
}

/// What a violation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A state that a crash left did not open.
    NotRecovered,
    /// It opened, and a page of it is not read or the store's own check
    /// of itself fails.
    Inconsistent,
    /// It is in no state it may be in: before what was durable, behind
    /// what was made, or with pages of no such state.
    NotCommitted,
    /// It did not go on: a commit, a write-back, a base and an open
    /// behind the recovery did not leave what they were to leave.
    NotTheSame,
    /// A record that a later version wrote was taken for the end of the
    /// log or of the journal, or the store was changed where it was to be
    /// refused.
    NotRefused,
    /// A store that was not crashed says other than the model, or a call
    /// failed that no fault excuses.
    Session,
    /// A file that a checkpoint shares with the store it was made of was
    /// changed where it may not be: the file layer of the sessions
    /// watches for it.
    Shared,
    /// The store or the run panicked.
    Panicked,
}

impl Kind {
    /// The kind's name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotRecovered => "not recovered",
            Self::Inconsistent => "inconsistent",
            Self::NotCommitted => "not committed",
            Self::NotTheSame => "not the same",
            Self::NotRefused => "not refused",
            Self::Session => "session",
            Self::Shared => "shared",
            Self::Panicked => "panicked",
        }
    }
}

/// A violation: its kind, and what was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// What kind of violation it is.
    pub kind: Kind,
    /// What was found.
    pub what: String,
}

impl Failure {
    /// A violation of `kind`.
    pub fn new(kind: Kind, what: impl Into<String>) -> Self {
        Self {
            kind,
            what: what.into(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.name(), self.what)
    }
}

/// The directory of the store in the simulated file system.
pub fn dir() -> PathBuf {
    PathBuf::from("/db")
}

/// The version `raw`.
pub fn version(raw: u64) -> CommitVersion {
    CommitVersion::new(raw).expect("a version")
}

/// The page number `number`.
pub fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

/// The identity counter after the commit `version`.
pub fn counter(version: u64) -> Counter {
    Counter::at(Identity::new(4_096 + version * 8).expect("an identity"))
}

/// The image of the page `number` with `content`, as it lies at `place`.
pub fn image_of(number: u32, content: Content, place: Place) -> Image {
    let mut rng = SimRng::derive(u64::from(number), u64::from(content.salt), 0x7061_6765);
    let most = if content.flat { 500 } else { 1_500 };
    let len = 1 + rng.below(most) as usize;
    let bytes: Vec<u8> = (0..len).map(|_| (rng.next_u64() >> 56) as u8).collect();
    if content.flat {
        let mut leaf = FlatLeafBuilder::new(page(number), b"").expect("a leaf");
        let key = format!("key {}", content.salt);
        (leaf.push(key.as_bytes(), &EntryValue::Whole(&bytes))).expect("a row");
        leaf.finish(place).expect("the image of a leaf")
    } else {
        long_page(page(number), &bytes, place).expect("the image of a long page")
    }
}

/// The group of the commit `raw`, which adopts `adopted` and holds
/// `padding` bytes more in a row of the flat tree.
pub fn group(raw: u64, adopted: &[Adopted], padding: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut writer = GroupWriter::new(version(raw), counter(raw), &mut bytes);
    for adopted in adopted {
        writer.adopted(*adopted).expect("an adopted page");
    }
    if padding > 0 {
        let row = Row::Record {
            column: Column::Aux,
            prefix: &[8; 32],
            generation: Generation::new(4).expect("a generation"),
            key: b"padding",
        };
        let key = row.key().expect("a key");
        (writer.flat_put(&key, &vec![0xA5; padding])).expect("a row");
    }
    writer.finish().expect("a group");
    bytes
}

/// How what a view reads differs from a state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// A page that the table names is not read.
    Unreadable(String),
    /// It reads, and says other than the state.
    Differs(String),
}

/// Holds what `view` reads to `state`: the pages by number with the bytes
/// of each, the root of the flat tree, the nodes of the last hand-over
/// and the commit it covers.
pub fn compare(view: &View, state: &State) -> Result<(), Wrong> {
    let have: Vec<u32> = view.numbers().map(PageNumber::get).collect();
    let want: Vec<u32> = state.pages.keys().copied().collect();
    if have != want {
        return Err(Wrong::Differs(format!(
            "the store has the pages {have:?}, and the model {want:?}"
        )));
    }
    for (&number, &content) in &state.pages {
        let Some(place) = view.table().place(page(number)) else {
            return Err(Wrong::Differs(format!("the page {number} has no place")));
        };
        let pin = (view.page(page(number))).map_err(|error| {
            Wrong::Unreadable(format!("the page {number} at {place:?}: {error}"))
        })?;
        if *pin != image_of(number, content, place) {
            return Err(Wrong::Differs(format!(
                "the page {number} holds other bytes than the model's of the salt {}",
                content.salt
            )));
        }
    }
    let head = view.table().head();
    let root = head.flat_root.map(PageNumber::get);
    if root != state.flat_root {
        return Err(Wrong::Differs(format!(
            "the root of the flat tree is {root:?}, and the model's {:?}",
            state.flat_root
        )));
    }
    let moved: Vec<MovedNode> = (view.table().moved_nodes().iter())
        .map(|moved| {
            let place = moved.place;
            (
                moved.identity.get(),
                place.page().get(),
                place.slot().index() as u8,
            )
        })
        .collect();
    if moved != state.moved {
        return Err(Wrong::Differs(format!(
            "the last hand-over moved {moved:?}, and the model's {:?}",
            state.moved
        )));
    }
    if head.covers.get() != state.covered {
        return Err(Wrong::Differs(format!(
            "the pages cover the commit {}, and the model's {}",
            head.covers.get(),
            state.covered
        )));
    }
    Ok(())
}

/// Holds what a pin reads to the pages `want` of the state it was made
/// of: the pages by number, with the bytes of each at the place that the
/// state names.
pub fn compare_pinned(pinned: &PinnedPages, want: &Pinned) -> Result<(), Wrong> {
    let have: Vec<u32> = pinned.numbers().map(PageNumber::get).collect();
    let numbers: Vec<u32> = want.pages.keys().copied().collect();
    if have != numbers {
        return Err(Wrong::Differs(format!(
            "it has the pages {have:?}, and the model {numbers:?}"
        )));
    }
    for (&number, &content) in &want.pages {
        let Some(place) = pinned.place(page(number)) else {
            return Err(Wrong::Differs(format!("the page {number} has no place")));
        };
        let pin = (pinned.page(page(number))).map_err(|error| {
            Wrong::Unreadable(format!("the page {number} at {place:?}: {error}"))
        })?;
        if *pin != image_of(number, content, place) {
            return Err(Wrong::Differs(format!(
                "the page {number} holds other bytes than the model's of the salt {}",
                content.salt
            )));
        }
    }
    Ok(())
}

/// The pins that stand in `store` and have no marker: those that its
/// caller made. A pin with a marker is a checkpoint's, which the store
/// releases by itself.
pub fn callers_pins(store: &Store) -> Vec<u64> {
    let pins = store.epoch_pins().into_iter();
    (pins.filter(|pin| pin.marker.is_none()))
        .map(|pin| pin.id)
        .collect()
}

/// Holds the pins that stand in `store` and are its caller's to `pins`:
/// they are the same pins, and each reads the pages of the state it was
/// made of.
pub fn compare_pins(store: &Store, pins: &BTreeMap<u64, Arc<Pinned>>) -> Result<(), Wrong> {
    let have = callers_pins(store);
    let want: Vec<u64> = pins.keys().copied().collect();
    if have != want {
        return Err(Wrong::Differs(format!(
            "the pins {have:?} stand, and the model's are {want:?}"
        )));
    }
    for (id, pages) in pins {
        let pinned = (store.pinned_pages(*id))
            .map_err(|error| Wrong::Differs(format!("the pin {id}: {error}")))?;
        compare_pinned(&pinned, pages).map_err(|wrong| match wrong {
            Wrong::Unreadable(what) => Wrong::Unreadable(format!("the pin {id}: {what}")),
            Wrong::Differs(what) => Wrong::Differs(format!("the pin {id}: {what}")),
        })?;
    }
    Ok(())
}

/// What [`fill`] wrote: what a commit that adopts the pages names, and
/// what each of them holds.
pub type Filled = (Vec<Adopted>, Vec<(u32, Content)>);

/// Writes `count` long pages into `load`, and answers what a commit that
/// adopts them names and what they hold.
pub fn fill(load: &mut impl Load, count: u64, rng: &mut SimRng) -> Result<Filled, Error> {
    let mut adopted = Vec::new();
    let mut pages = Vec::new();
    for _ in 0..count {
        let number = load.number()?;
        let place = load.place()?;
        let content = Content {
            salt: rng.next_u64() as u32,
            flat: false,
        };
        load.write(number, place, &image_of(number.get(), content, place))?;
        adopted.push(Adopted {
            page: number,
            place,
        });
        pages.push((number.get(), content));
    }
    Ok((adopted, pages))
}

/// Makes a store of a few pages through `watch`, at the version
/// `made_at`, and answers it with what it says. A making that fails at
/// its end can have made the store all the same, so what the store says
/// is answered then as well.
pub fn make(
    watch: &Watch,
    options: Options,
    rng: &mut SimRng,
    made_at: u64,
) -> (Result<Store, Error>, State) {
    let written = Store::make(watch.vfs(), &dir(), options).and_then(|mut making| {
        let (_, pages) = fill(&mut making, 2 + rng.below(20), rng)?;
        Ok((making, pages))
    });
    let (making, pages) = match written {
        Ok(written) => written,
        Err(error) => return (Err(error), State::default()),
    };
    let state = State {
        pages: pages.into_iter().collect(),
        covered: made_at,
        ..State::default()
    };
    let store = making.finish(First {
        covers: version(made_at),
        counter: counter(made_at),
        flat_root: None,
    });
    (store, state)
}

/// What a session works with.
pub struct Tools<'a> {
    /// The file layer of the session.
    pub watch: &'a Watch,
    /// The history of the lineage.
    pub model: &'a mut Model,
    /// The draws of the lineage.
    pub rng: &'a mut SimRng,
    /// What the run counts.
    pub tally: &'a mut Tally,
    /// Whether the file layer injects faults: a call that fails where one
    /// was injected is no violation.
    pub faults: bool,
}

/// How an operation of a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The session goes on.
    Done,
    /// The store takes no write any more: it is to be opened again.
    Ended,
}

struct Pending<'s> {
    loaded: Loaded<'s>,
    adopted: Vec<Adopted>,
    pages: Vec<(u32, Content)>,
}

/// A session of an open store.
pub struct Session<'s> {
    store: &'s Store,
    /// The epoch of the store with no write-back of the model in force.
    epoch0: u64,
    /// A load that ended and that no commit has adopted.
    loaded: Option<Pending<'s>>,
    /// A write-back that is in force and not handed over.
    made: Option<Made<'s>>,
    /// Views that are held, each with what the store said when it was
    /// taken and the commit it was taken at.
    held: Vec<(View, State, u64)>,
    /// How many write-backs of the model the newest view has.
    published: usize,
    /// The journal takes no record before a base has given it a file.
    needs_base: bool,
}

impl<'s> Session<'s> {
    /// A session of `store`, whose newest view has the write-backs of
    /// `model` that are in force.
    pub fn new(store: &'s Store, model: &Model) -> Self {
        let published = model.records();
        Self {
            store,
            epoch0: store.view().epoch().get() - published as u64,
            loaded: None,
            made: None,
            held: Vec::new(),
            published,
            needs_base: false,
        }
    }

    /// How many write-backs of the model the newest view has: with them
    /// the model says what the store says now.
    pub fn published(&self) -> usize {
        self.published
    }

    /// Whether the journal waits for a base before it takes a record.
    pub fn needs_base(&self) -> bool {
        self.needs_base
    }

    /// Whether a write-back of the session is in force and waits for its
    /// hand-over.
    pub fn owes_hand_over(&self) -> bool {
        self.made.is_some()
    }

    /// Ends the session: every view that is still held reads what the
    /// store said when it was taken. A read that a fault of `watch` failed
    /// is none.
    pub fn close(self, watch: Option<&Watch>) -> Result<(), Failure> {
        for (view, state, _) in &self.held {
            match compare(view, state) {
                Ok(()) => {}
                Err(_) if watch.is_some_and(Watch::take_fault) => {}
                Err(wrong) => {
                    let what = format!(
                        "a view that was held reads other than when it was taken: {wrong:?}"
                    );
                    return Err(Failure::new(Kind::Session, what));
                }
            }
        }
        Ok(())
    }

    /// Makes one operation that is drawn, and holds the store to the
    /// model behind it.
    pub fn step(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        t.watch.take_fault();
        let step = match t.rng.below(100) {
            0..=22 => self.commit(t),
            23..=32 => self.load(t),
            33..=34 => self.drop_load(t),
            35..=39 => self.sync(t),
            40..=58 => self.write_back(t),
            59..=63 => self.hand_over(t),
            64..=69 => self.base(t),
            70..=74 => self.cut(t),
            75..=80 => self.hold(t),
            81..=85 => self.release(t),
            86..=91 => self.pin(t),
            92..=95 => self.unpin(t),
            _ => self.punch(t),
        }?;
        // What the log says is durable is durable.
        let (last, durable) = self.store.versions();
        t.watch
            .expecting(|expect| expect.floor = expect.floor.max(durable.get()));
        if step == Step::Ended {
            return Ok(step);
        }
        if last.get() != t.model.last() {
            return Err(Failure::new(
                Kind::Session,
                format!(
                    "the store is at the commit {}, and the model at {}",
                    last.get(),
                    t.model.last()
                ),
            ));
        }
        self.look(t)?;
        Ok(step)
    }

    /// Holds the newest view to the model, and now and then the store to
    /// its own check.
    fn look(&self, t: &mut Tools<'_>) -> Result<(), Failure> {
        let state = t.model.now(self.published);
        if let Err(wrong) = compare(&self.store.view(), &state) {
            if t.faults && t.watch.take_fault() {
                // A read that a fault failed.
                return Ok(());
            }
            return Err(Failure::new(
                Kind::Session,
                format!("a store that was not crashed: {wrong:?}"),
            ));
        }
        if t.rng.chance(Chance::one_in(8))
            && let Err(error) = self.store.verify()
            && !(t.faults && t.watch.take_fault())
        {
            return Err(Failure::new(
                Kind::Session,
                format!("a store that was not crashed does not hold its own check: {error}"),
            ));
        }
        // The pins that stand, and what each holds.
        if t.rng.chance(Chance::one_in(3))
            && let Err(wrong) = compare_pins(self.store, t.model.pins())
            && !(t.faults && t.watch.take_fault())
        {
            return Err(Failure::new(
                Kind::Session,
                format!("a store that was not crashed: {wrong:?}"),
            ));
        }
        Ok(())
    }

    /// Takes a call's answer that was no success: a fault's where one was
    /// injected or one still lasts, and a violation everywhere else.
    fn failed(&mut self, t: &mut Tools<'_>, doing: &str, error: &Error) -> Result<Step, Failure> {
        let injected = t.watch.take_fault();
        let ended = self.store.ended();
        let waits = self.needs_base && matches!(error, Error::NotReady { .. });
        if !(t.faults && (injected || ended.is_some() || waits)) {
            return Err(Failure::new(
                Kind::Session,
                format!("{doing} failed with no fault to excuse it: {error}"),
            ));
        }
        count(t.tally, "calls that a fault failed", 1);
        match ended {
            Some(_) => Ok(Step::Ended),
            None => Ok(Step::Done),
        }
    }

    fn commit(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        let raw = t.model.last() + 1;
        let adopt = self.loaded.is_some() && t.rng.chance(Chance::new(3, 4));
        let (adopted, pages) = match &self.loaded {
            Some(pending) if adopt => (pending.adopted.clone(), pending.pages.clone()),
            _ => (Vec::new(), Vec::new()),
        };
        // One group in three is longer than two sectors, so that an
        // append of it that fails can leave a part.
        let padding = match t.rng.below(3) {
            0 => 1_100 + t.rng.below(2_000) as usize,
            _ => 0,
        };
        let bytes = group(raw, &adopted, padding);
        let commit = Arc::new(Commit {
            version: raw,
            adopts: pages,
        });
        t.watch
            .expecting(|expect| expect.commit = Some(Arc::clone(&commit)));
        let loaded = (self.loaded.as_ref())
            .filter(|_| adopt)
            .map(|pending| &pending.loaded);
        let turns = self.store.stats().log_turns;
        match self.store.commit(&bytes, loaded) {
            Ok(committed) => {
                t.model.committed(commit);
                t.watch.expecting(|expect| {
                    expect.commit = None;
                    expect.last = raw;
                });
                count(t.tally, "commits", 1);
                if self.store.stats().log_turns > turns {
                    count(t.tally, "commits that turned the log", 1);
                }
                if adopt {
                    self.loaded = None;
                    count(t.tally, "commits that adopted a load", 1);
                }
                if committed.version.get() != raw {
                    return Err(Failure::new(
                        Kind::Session,
                        format!(
                            "the commit {raw} was answered as {}",
                            committed.version.get()
                        ),
                    ));
                }
                Ok(Step::Done)
            }
            // The file of the log takes no group since an append to it
            // failed, and no file is ready for the log to turn to: the
            // commit has not happened, the store says so and counts it,
            // and a cut makes the file. Only a fault brings that.
            Err(Error::NoFileReady) if t.faults => {
                t.watch.expecting(|expect| expect.commit = None);
                count(t.tally, "commits that found no file ready", 1);
                self.cut(t)
            }
            Err(error) => {
                // Whatever else it says, the commit has not happened and
                // never will.
                if !matches!(error, Error::Unsettled { .. }) {
                    t.watch.expecting(|expect| expect.commit = None);
                }
                self.failed(t, "a commit", &error)
            }
        }
    }

    fn load(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.loaded.is_some() {
            return self.commit(t);
        }
        let most = if t.rng.chance(Chance::one_in(8)) {
            14
        } else {
            4
        };
        let pages = 1 + t.rng.below(most);
        let made = self.store.load().and_then(|mut load| {
            let (adopted, pages) = fill(&mut load, pages, t.rng)?;
            Ok((load.finish()?, adopted, pages))
        });
        match made {
            Ok((loaded, adopted, pages)) => {
                count(t.tally, "loads", 1);
                self.loaded = Some(Pending {
                    loaded,
                    adopted,
                    pages,
                });
                Ok(Step::Done)
            }
            Err(error) => self.failed(t, "a load", &error),
        }
    }

    fn drop_load(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.loaded.take().is_some() {
            count(t.tally, "loads that were dropped", 1);
        }
        Ok(Step::Done)
    }

    fn sync(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        match self.store.sync_log() {
            Ok(durable) if durable.get() == t.model.last() => {
                count(t.tally, "syncs of the log", 1);
                t.watch
                    .expecting(|expect| expect.floor = expect.floor.max(durable.get()));
                Ok(Step::Done)
            }
            Ok(durable) => Err(Failure::new(
                Kind::Session,
                format!(
                    "a sync of the log made the commit {} durable, and the last is {}",
                    durable.get(),
                    t.model.last()
                ),
            )),
            Err(error) => self.failed(t, "a sync of the log", &error),
        }
    }

    fn hand_over(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        let Some(made) = self.made.take() else {
            return self.sync(t);
        };
        let handed = made.hand_over();
        // The epoch is published before the pages of the top are read.
        self.published = (self.store.view().epoch().get() - self.epoch0) as usize;
        match handed {
            Ok(_) if self.published == t.model.records() => {
                count(t.tally, "hand-overs", 1);
                Ok(Step::Done)
            }
            Ok(_) => Err(Failure::new(
                Kind::Session,
                format!(
                    "a hand-over published {} write-backs, and {} are in force",
                    self.published,
                    t.model.records()
                ),
            )),
            Err(error) => self.failed(t, "a hand-over", &error),
        }
    }

    fn base(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.made.is_some() {
            return self.hand_over(t);
        }
        match self.store.base() {
            Ok(()) => {
                count(t.tally, "bases", 1);
                self.needs_base = false;
                Ok(Step::Done)
            }
            Err(error) => self.failed(t, "a base", &error),
        }
    }

    fn cut(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        let turns = self.store.stats().log_turns;
        match self.store.cut_log() {
            Ok(()) => {
                count(t.tally, "cuts of the log", 1);
                let turned = self.store.stats().log_turns - turns;
                count(t.tally, "turns of the log by a cut", turned);
                Ok(Step::Done)
            }
            Err(error) => self.failed(t, "a cut of the log", &error),
        }
    }

    fn hold(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.held.len() >= 3 {
            return self.release(t);
        }
        let at = t.model.last();
        (self.held).push((self.store.view(), t.model.now(self.published), at));
        count(t.tally, "views held", 1);
        Ok(Step::Done)
    }

    fn release(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.held.is_empty() {
            return Ok(Step::Done);
        }
        let (view, state, _) =
            (self.held).swap_remove(t.rng.below(self.held.len() as u64) as usize);
        match compare(&view, &state) {
            Ok(()) => Ok(Step::Done),
            Err(_) if t.faults && t.watch.take_fault() => Ok(Step::Done),
            Err(wrong) => Err(Failure::new(
                Kind::Session,
                format!("a view that was held reads other than when it was taken: {wrong:?}"),
            )),
        }
    }

    /// Makes holes of free places: of all of them, or of a few. It
    /// changes nothing that the store says.
    fn punch(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        let most = match t.rng.below(2) {
            0 => Some(usize::MAX),
            _ => match 1 + t.rng.below(6) as usize {
                // What the store has to spare by its rule, in place of a
                // count.
                6 => None,
                most => Some(most),
            },
        };
        let given = match most {
            Some(most) => self.store.give_back(most),
            None => self.store.give_back_spare(),
        };
        match given {
            Ok(given) if given.holes && given.places <= most.unwrap_or(usize::MAX) as u64 => {
                count(t.tally, "punches", 1);
                count(t.tally, "punches by the rule", u64::from(most.is_none()));
                count(t.tally, "holes", given.places);
                Ok(Step::Done)
            }
            Ok(given) => Err(Failure::new(
                Kind::Session,
                format!("a punch of at most {most:?} places answered {given:?}"),
            )),
            Err(error) => self.failed(t, "a punch", &error),
        }
    }

    /// Makes a pin of the newest state, or of a state that is held: of
    /// that one a write-back since can have freed places.
    fn pin(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if t.model.pins().len() >= 2 {
            return self.unpin(t);
        }
        let older = !self.held.is_empty() && t.rng.chance(Chance::new(1, 2));
        // The state with the commit it was published at: the pin is of
        // that commit, and stands in no state of a crash that lost it.
        let (view, pages, at) = if older {
            let (view, state, at) = &self.held[t.rng.below(self.held.len() as u64) as usize];
            (view.clone(), state.pages.clone(), *at)
        } else {
            let pages = t.model.now(self.published).pages;
            (self.store.view(), pages, t.model.last())
        };
        let pages = Arc::new(Pinned { pages, at });
        t.watch
            .expecting(|expect| expect.pinning = Some(Arc::clone(&pages)));
        match self.store.pin_epoch(&view) {
            Ok(pin) => {
                t.model.pinned(pin.id, Arc::clone(&pages));
                t.watch.expecting(|expect| {
                    expect.pinning = None;
                    expect.pins.insert(pin.id, pages);
                });
                count(t.tally, "pins", 1);
                if older {
                    count(t.tally, "pins of a state that was held", 1);
                }
                if pin.epoch != view.epoch() {
                    return Err(Failure::new(
                        Kind::Session,
                        format!(
                            "a pin of the epoch {} was answered as one of {}",
                            view.epoch().get(),
                            pin.epoch.get()
                        ),
                    ));
                }
                Ok(Step::Done)
            }
            Err(error) => {
                // Unless it says that the record of the pin is in doubt,
                // the pin does not stand and never will.
                if !matches!(error, Error::Unsettled { .. }) {
                    t.watch.expecting(|expect| expect.pinning = None);
                }
                self.needs_base |= t.faults;
                self.failed(t, "a pin", &error)
            }
        }
    }

    /// Releases a pin that stands.
    fn unpin(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        let ids: Vec<u64> = t.model.pins().keys().copied().collect();
        if ids.is_empty() {
            return self.pin(t);
        }
        let id = ids[t.rng.below(ids.len() as u64) as usize];
        t.watch.expecting(|expect| expect.releasing = Some(id));
        match self.store.release_pin(id) {
            Ok(()) => {
                t.model.released(id);
                t.watch.expecting(|expect| {
                    expect.releasing = None;
                    expect.pins.remove(&id);
                });
                count(t.tally, "pins released", 1);
                Ok(Step::Done)
            }
            Err(error) => {
                // Unless it says that the record of the release is in
                // doubt, the pin stands and this release never will be in
                // force.
                if !matches!(error, Error::Unsettled { .. }) {
                    t.watch.expecting(|expect| expect.releasing = None);
                }
                self.needs_base |= t.faults;
                self.failed(t, "the release of a pin", &error)
            }
        }
    }

    fn write_back(&mut self, t: &mut Tools<'_>) -> Result<Step, Failure> {
        if self.made.is_some() {
            return self.hand_over(t);
        }
        let store = self.store;
        let state = t.model.now(self.published);
        let last = t.model.last();
        // It covers the last commit, or one between it and the commit
        // that the write-back before covers.
        let covers = match t.rng.below(2) {
            0 => last,
            _ => state.covered + t.rng.below(last - state.covered + 1),
        };
        // The pages it can name: those that no commit above the covered
        // one adopted.
        let mut old: Vec<u32> = (state.pages.keys().copied())
            .filter(|number| (state.fresh.get(number)).is_none_or(|adopted| *adopted <= covers))
            .filter(|number| Some(*number) != state.flat_root)
            .collect();
        let draw = |from: &mut Vec<u32>, most: u64, rng: &mut SimRng| {
            let count = (rng.below(most + 1) as usize).min(from.len());
            (0..count)
                .map(|_| from.swap_remove(rng.below(from.len() as u64) as usize))
                .collect::<Vec<u32>>()
        };
        let rewrite = draw(&mut old, 4, t.rng);
        let spare = old.len().saturating_sub(2) as u64;
        let give_up = draw(&mut old, spare.min(2), t.rng);
        let new = t.rng.below(4);
        // The flat tree: its root stays, is written again, is given up,
        // or is a page of this write-back.
        let (root, root_written) = match (state.flat_root, t.rng.below(6)) {
            (Some(_), 0) => (None, false),
            (Some(root), 1 | 2) => (Some(root), true),
            (Some(root), _) => (Some(root), false),
            (None, 0 | 1) => (None, true),
            (None, _) => (None, false),
        };

        // A load that is under way while the write-back takes its places.
        let beside = self.loaded.is_none() && t.rng.chance(Chance::one_in(3));
        let mut load = match beside.then(|| store.load()).transpose() {
            Ok(load) => load,
            Err(error) => return self.failed(t, "a load", &error),
        };
        let mut filled = None;
        if let Some(load) = &mut load {
            match fill(load, 1 + t.rng.below(3), t.rng) {
                Ok(pages) => filled = Some(pages),
                Err(error) => return self.failed(t, "a load", &error),
            }
        }

        let mut change = Change {
            covers,
            pages: Vec::new(),
            flat_root: root,
            moved: Vec::new(),
        };
        let mut value = WriteBack::new(version(covers), counter(covers));
        let built = (|| -> Result<_, Error> {
            let mut session = store.write_back()?;
            let mut numbers = Vec::new();
            for _ in 0..new + u64::from(root_written && state.flat_root.is_none()) {
                numbers.push(session.number()?);
            }
            let mut written = Vec::new();
            let mut image = |number: PageNumber, flat: bool, rng: &mut SimRng| {
                let place = session.place()?;
                let content = Content {
                    salt: rng.next_u64() as u32,
                    flat,
                };
                value.image(number, place, image_of(number.get(), content, place));
                change.pages.push((number.get(), Some(content)));
                written.push(number.get());
                Ok::<_, Error>(())
            };
            for number in &rewrite {
                image(page(*number), false, t.rng)?;
            }
            let mut flat_root = change.flat_root;
            if root_written {
                let number = match state.flat_root {
                    Some(root) => page(root),
                    None => numbers.pop().expect("the number of the root"),
                };
                image(number, true, t.rng)?;
                flat_root = Some(number.get());
            }
            for number in numbers {
                image(number, false, t.rng)?;
            }
            Ok((session, written, flat_root))
        })();
        let (session, written, flat_root) = match built {
            Ok(built) => built,
            Err(error) => return self.failed(t, "the places of a write-back", &error),
        };
        change.flat_root = flat_root;
        if let (Some(root), None) = (state.flat_root, flat_root) {
            value.give_up(page(root));
            change.pages.push((root, None));
        }
        for number in &give_up {
            value.give_up(page(*number));
            change.pages.push((*number, None));
        }
        value.set_flat_root(flat_root.map(page));
        // The nodes it gives a place, in pages that it writes.
        if !written.is_empty() {
            let mut moved = BTreeMap::new();
            for _ in 0..t.rng.below(4) {
                let into = written[t.rng.below(written.len() as u64) as usize];
                moved.insert(1 + t.rng.below(60), (into, t.rng.below(200) as u8));
            }
            for (identity, (into, slot)) in moved {
                let place =
                    NodePlace::new(page(into), Slot::new(usize::from(slot)).expect("a slot"));
                value.moved(Identity::new(identity).expect("an identity"), place);
                change.moved.push((identity, into, slot));
            }
        }
        // The top: pages that it wrote and pages that stay.
        let mut top: Vec<u32> = written.clone();
        top.extend(old.iter().copied());
        top.retain(|number| Some(*number) != flat_root);
        for level in 1..=TOP_LEVELS.min(2) {
            if !top.is_empty() && t.rng.chance(Chance::new(1, 2)) {
                let kept = top.swap_remove(t.rng.below(top.len() as u64) as usize);
                value.top(page(kept), level);
            }
        }

        let change = Arc::new(change);
        t.watch
            .expecting(|expect| expect.change = Some(Arc::clone(&change)));
        let carried = session.carry_out(&value);
        // The load beside it ends behind it, and waits for its commit.
        let ended = match (load, filled) {
            (Some(load), Some((adopted, pages))) => Some(load.finish().map(|loaded| Pending {
                loaded,
                adopted,
                pages,
            })),
            _ => None,
        };
        let step = match carried {
            Ok(made) => {
                t.model.recorded(change);
                t.watch.expecting(|expect| {
                    expect.change = None;
                    expect.records += 1;
                    expect.floor = expect.floor.max(covers);
                });
                count(t.tally, "write-backs", 1);
                self.made = Some(made);
                Step::Done
            }
            Err(error) => {
                // Whatever else it says, the write-back is not in force
                // and never will be.
                if !matches!(error, Error::Unsettled { .. }) {
                    t.watch.expecting(|expect| expect.change = None);
                }
                self.needs_base |= t.faults;
                match self.failed(t, "a write-back", &error)? {
                    Step::Ended => return Ok(Step::Ended),
                    Step::Done => Step::Done,
                }
            }
        };
        match ended {
            Some(Ok(pending)) => {
                count(t.tally, "loads beside a write-back", 1);
                self.loaded = Some(pending);
            }
            Some(Err(error)) => return self.failed(t, "a load", &error),
            None => {}
        }
        if self.made.is_some() && t.rng.chance(Chance::new(3, 4)) {
            return self.hand_over(t);
        }
        Ok(step)
    }
}

/// Takes what a store that was opened again with no crash has of what a
/// session left in doubt: a commit whose append, or a write-back, a pin
/// or a release whose record, was answered as not known. `epoch0` is the
/// epoch of the store with no write-back of the model in force.
pub fn settle(store: &Store, epoch0: u64, t: &mut Tools<'_>) -> Result<(), Failure> {
    let expect = t.watch.expect();
    let at = store.versions().0.get();
    let records = store.view().epoch().get().wrapping_sub(epoch0);
    match &expect.commit {
        Some(commit) if at == t.model.last() + 1 => {
            t.model.committed(Arc::clone(commit));
            count(t.tally, "commits in doubt that had happened", 1);
        }
        _ => {}
    }
    match &expect.change {
        Some(change) if records == t.model.records() as u64 + 1 => {
            t.model.recorded(Arc::clone(change));
            count(t.tally, "write-backs in doubt that were in force", 1);
        }
        _ => {}
    }
    if at != t.model.last() || records != t.model.records() as u64 {
        return Err(Failure::new(
            Kind::Session,
            format!(
                "a store that was opened again with no crash is at the commit {at} with \
                 {records} write-backs, and the model at {} with {}",
                t.model.last(),
                t.model.records()
            ),
        ));
    }
    let standing = callers_pins(store);
    if let Some(pages) = &expect.pinning {
        let mut new = (standing.iter()).filter(|id| !t.model.pins().contains_key(*id));
        if let (Some(id), None) = (new.next(), new.next()) {
            t.model.pinned(*id, Arc::clone(pages));
            count(t.tally, "pins in doubt that stood", 1);
        }
    }
    if let Some(id) = expect.releasing
        && !standing.contains(&id)
        && t.model.pins().contains_key(&id)
    {
        t.model.released(id);
        count(t.tally, "releases in doubt that were in force", 1);
    }
    let known: Vec<u64> = t.model.pins().keys().copied().collect();
    if standing != known {
        return Err(Failure::new(
            Kind::Session,
            format!(
                "a store that was opened again with no crash has the pins {standing:?}, and \
                 the model {known:?}"
            ),
        ));
    }
    let rest = t.model.at_rest();
    t.watch.expecting(|expect| *expect = rest);
    Ok(())
}
