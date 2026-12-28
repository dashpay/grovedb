//! Runs, their lineages, the states a crash leaves of each, and what is
//! counted.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use lignin_format::header::write_record;
use lignin_io::{
    sim::{Chance, FaultOdds, OpSet, SimConfig, SimRng},
    Create, OpenMode, SimVfs, Vfs,
};
use lignin_store::v2::{
    files::{JOURNAL_DIR, LOG_DIR},
    rules::{Rule, Rules},
    Epoch, Error, First, Options, Pages, Places, Store, WriteBack,
};

use super::{
    life::{
        compare, compare_pins, count, counter, dir, fill, group, image_of, make, page, settle,
        version, Failure, Kind, Session, Step, Tally, Tools, Wrong,
    },
    model::{Content, Expect, Model, Pinned, State},
    watch::{Sabotage, Taken, Watch},
};
use crate::crash::campaign::plans_of;

/// The faults a run injects into the file layer of its sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Faults {
    /// None: a call that fails is a violation.
    None,
    /// Syncs fail now and then.
    Syncs,
    /// Every kind of operation fails now and then, appends are left torn,
    /// and the device is full for a call.
    All,
}

impl Faults {
    /// The faults of the run of `seed`, where the command line names
    /// none: none for two seeds in four, then syncs, then all.
    pub const fn of_seed(seed: u64) -> Self {
        match seed % 4 {
            2 => Self::Syncs,
            3 => Self::All,
            _ => Self::None,
        }
    }

    /// The name the command line knows the faults by.
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Syncs => "syncs",
            Self::All => "all",
        }
    }

    fn odds(self) -> FaultOdds {
        match self {
            Self::None => FaultOdds::NONE,
            Self::Syncs => FaultOdds {
                eio: Chance::one_in(24),
                eio_ops: OpSet::SYNCS,
                ..FaultOdds::NONE
            },
            Self::All => FaultOdds {
                eio: Chance::one_in(500),
                eio_ops: OpSet::ALL,
                enospc: Chance::one_in(400),
                enospc_ops: OpSet::ALL,
                torn_append: Chance::one_in(3),
            },
        }
    }
}

/// A defect that is planted, for a campaign that must find it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planted {
    /// The store keeps every rule but this one.
    Rule(Rule),
    /// The file layer of the sessions lies.
    File(Sabotage),
}

/// What a run is, beside its seed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The operations of one lineage.
    pub ops: usize,
    /// The most lineages of one run: the first, and those that go on from
    /// a state a crash left.
    pub lineages: usize,
    /// How many crashes deep a lineage can be.
    pub depth: usize,
    /// An image with at most this many plans has every one of them taken.
    pub every_plan_limit: usize,
    /// The plans that are drawn of an image with more.
    pub samples: u64,
    /// The faults of every run, or by the seed.
    pub faults: Option<Faults>,
    /// One state in this many goes on behind its recovery and is opened
    /// once more; 0 for none.
    pub again_one_in: u64,
    /// How many writes of a write-back the stores have in flight at
    /// most. With 1 a run is one thread and a function of its seed; with
    /// more, threads of the store write the images of a write-back, and
    /// the order in which their writes come to the file layer is theirs.
    pub writes: usize,
    /// The defect that is planted.
    pub planted: Option<Planted>,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            ops: 40,
            lineages: 4,
            depth: 2,
            every_plan_limit: 48,
            samples: 4,
            faults: None,
            again_one_in: 8,
            writes: 1,
            planted: None,
        }
    }
}

/// A campaign: its runs and where it ends.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The seed of the first run.
    pub seed: u64,
    /// How many runs, each with the seed after the one before.
    pub runs: Option<u64>,
    /// The campaign ends with the run that brings the distinct crash
    /// states recovered to this.
    pub points: Option<u64>,
    /// No run begins after this long.
    pub duration: Option<Duration>,
    /// How many runs are made at once.
    pub jobs: usize,
    /// What a run is.
    pub shape: Shape,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            seed: 1,
            runs: Some(1),
            points: None,
            duration: None,
            jobs: 1,
            shape: Shape::default(),
        }
    }
}

/// A violation, with where it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The seed of the run.
    pub seed: u64,
    /// The lineage of the run, from 0.
    pub lineage: usize,
    /// The write boundary of the lineage whose image the state is of, for
    /// a state that a crash left.
    pub boundary: Option<u64>,
    /// What was found.
    pub failure: Failure,
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "seed {}, lineage {}", self.seed, self.lineage)?;
        if let Some(boundary) = self.boundary {
            write!(f, ", a crash after the write boundary {boundary}")?;
        }
        write!(f, ": {}", self.failure)
    }
}

/// What one run did.
#[derive(Clone, Debug, Default)]
pub struct RunReport {
    /// Its seed.
    pub seed: u64,
    /// The fingerprint of every state a crash of the run left that was
    /// recovered, each once.
    pub fingerprints: Vec<u64>,
    /// What was found: the run ends at the first.
    pub violations: Vec<Found>,
    /// What was counted.
    pub tally: Tally,
    /// How often the planted defect of the file layer did what it is
    /// planted to do.
    pub lies: u64,
}

/// What a campaign did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// The seed of its first run.
    pub seed: u64,
    /// The runs that were made.
    pub runs: u64,
    /// The distinct crash states that were recovered, over all runs.
    pub points: u64,
    /// What was found.
    pub violations: Vec<Found>,
    /// What was counted, over all runs.
    pub tally: Tally,
    /// How long it took.
    pub elapsed: Duration,
}

impl Report {
    /// Whether nothing was found.
    pub fn clean(&self) -> bool {
        self.violations.is_empty()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} runs from the seed {}, {} distinct crash states recovered, {} violations",
            self.runs,
            self.seed,
            self.points,
            self.violations.len()
        )?;
        for (name, count) in &self.tally {
            writeln!(f, "  {count:>10}  {name}")?;
        }
        for found in &self.violations {
            writeln!(f, "VIOLATION {found}")?;
        }
        Ok(())
    }
}

/// A lineage that waits for its turn: a file system, and what is in it.
struct Lineage {
    fs: SimVfs,
    start: Start,
    depth: usize,
}

enum Start {
    /// No store: one is made.
    Make,
    /// A store that says `state` at the commit `version`, in the epoch
    /// `epoch`, in which the pins `pins` stand.
    Open {
        state: State,
        version: u64,
        epoch: u64,
        pins: Pins,
    },
}

/// Pins that stand, by their ids, each with the pages of its state.
type Pins = BTreeMap<u64, Arc<Pinned>>;

/// Where a state that a crash left landed.
#[derive(Clone, Debug)]
enum Landing {
    /// There is no store.
    NoStore,
    /// A store after `records` write-backs of the lineage at the commit
    /// `version`, which says `state` and in which the pins `pins` stand.
    Store {
        records: usize,
        version: u64,
        state: Arc<State>,
        pins: Arc<Pins>,
    },
}

/// What a lineage knows of the states its crashes left.
struct Ctx {
    index: usize,
    depth: usize,
    /// The epoch of the store with no write-back of the lineage in force.
    epoch0: u64,
    /// Where the state with no unsynced change last landed: no later
    /// crash leaves less.
    floor: Option<(usize, u64)>,
    /// The states that were recovered, by fingerprint.
    seen: HashMap<u64, Landing>,
    /// How many of them went on as lineages.
    went_on: usize,
}

struct Run<'a> {
    seed: u64,
    shape: &'a Shape,
    options: Options,
    faults: Faults,
    sabotage: Option<Sabotage>,
    tally: Tally,
    seen: HashSet<u64>,
    order: Vec<u64>,
    queue: VecDeque<Lineage>,
    lies: u64,
}

/// Streams of the draws of a run.
mod stream {
    pub const RUN: u64 = 0x7632_7275;
    pub const LINEAGE: u64 = 0x7632_6c69;
}

impl Run<'_> {
    fn found(&self, ctx: &Ctx, boundary: Option<u64>, failure: Failure) -> Found {
        Found {
            seed: self.seed,
            lineage: ctx.index,
            boundary,
            failure,
        }
    }

    fn lineage(&mut self, index: usize, lineage: Lineage) -> Result<(), Found> {
        let Lineage { fs, start, depth } = lineage;
        fs.set_faults(self.faults.odds());
        let mut rng = SimRng::derive(self.seed, stream::LINEAGE, index as u64);
        let made_at = 40 + rng.below(20);
        let (mut model, expect, epoch0) = match &start {
            Start::Make => {
                let expect = Expect {
                    making: true,
                    floor: made_at,
                    last: made_at,
                    ..Expect::default()
                };
                let model = Model::new(State::default(), made_at);
                (model, expect, Epoch::FIRST.get())
            }
            Start::Open {
                state,
                version,
                epoch,
                pins,
            } => {
                let mut model = Model::new(state.clone(), *version);
                for (id, pages) in pins {
                    model.pinned(*id, Arc::clone(pages));
                }
                let expect = model.at_rest();
                (model, expect, *epoch)
            }
        };
        let watch = Watch::new(fs, expect, self.sabotage);
        let mut ctx = Ctx {
            index,
            depth,
            epoch0,
            floor: None,
            seen: HashMap::new(),
            went_on: 0,
        };
        let lived = self.sessions(&watch, &mut ctx, &mut model, &mut rng, &start, made_at);
        self.lies += watch.lies();
        lived
    }

    /// The sessions of a lineage, each with the states its crashes leave.
    fn sessions(
        &mut self,
        watch: &Watch,
        ctx: &mut Ctx,
        model: &mut Model,
        rng: &mut SimRng,
        start: &Start,
        made_at: u64,
    ) -> Result<(), Found> {
        let faults = self.faults != Faults::None;
        let sessions = 1 + rng.below(3) as usize;
        let each = (self.shape.ops / sessions).max(1);
        let mut made = !matches!(start, Start::Make);
        for _ in 0..sessions {
            let opened = if made {
                Store::open(watch.vfs(), &dir(), self.options)
            } else {
                // What a crash leaves of a making is no store, or the
                // store with the pages that it wrote: also where a fault
                // failed the making at its end.
                let (store, state) = make(watch, self.options, rng, made_at);
                *model = Model::new(state, made_at);
                store.inspect(|store| {
                    ctx.epoch0 = store.view().epoch().get();
                    watch.expecting(|expect| expect.making = false);
                })
            };
            let store = match opened {
                Ok(store) => store,
                Err(_) if faults && watch.take_fault() => {
                    count(&mut self.tally, "opens and makings that a fault failed", 1);
                    self.check_images(watch, model, ctx)?;
                    if !made {
                        // Whether that making made a store is not known:
                        // the lineage ends with it.
                        return Ok(());
                    }
                    continue;
                }
                Err(error) => {
                    let what = format!("a store that was not crashed did not open: {error}");
                    return Err(self.found(ctx, None, Failure::new(Kind::Session, what)));
                }
            };
            made = true;
            count(&mut self.tally, "sessions", 1);
            let mut tools = Tools {
                watch,
                model: &mut *model,
                rng: &mut *rng,
                tally: &mut self.tally,
                faults,
            };
            // What the session before left in doubt is what the store has
            // of it.
            if let Err(failure) = settle(&store, ctx.epoch0, &mut tools) {
                return Err(self.found(ctx, None, failure));
            }
            let state = model.now(model.records());
            let said =
                compare(&store.view(), &state).and_then(|()| compare_pins(&store, model.pins()));
            if let Err(wrong) = said
                && !(faults && watch.take_fault())
            {
                let what = format!("a store that was opened with no crash: {wrong:?}");
                return Err(self.found(ctx, None, Failure::new(Kind::Session, what)));
            }
            self.check_images(watch, model, ctx)?;
            let mut session = Session::new(&store, model);
            let mut ended = false;
            for _ in 0..each {
                let mut tools = Tools {
                    watch,
                    model: &mut *model,
                    rng: &mut *rng,
                    tally: &mut self.tally,
                    faults,
                };
                let step =
                    (session.step(&mut tools)).map_err(|failure| self.found(ctx, None, failure))?;
                self.check_images(watch, model, ctx)?;
                if step == Step::Ended {
                    count(&mut self.tally, "sessions that a fault ended", 1);
                    ended = true;
                    break;
                }
            }
            // The views that are still held read what they read when they
            // were taken.
            let closed = match ended {
                false => session.close(faults.then_some(watch)),
                true => {
                    drop(session);
                    Ok(())
                }
            };
            closed.map_err(|failure| self.found(ctx, None, failure))?;
            drop(store);
            self.check_images(watch, model, ctx)?;
        }
        Ok(())
    }

    fn check_images(&mut self, watch: &Watch, model: &Model, ctx: &mut Ctx) -> Result<(), Found> {
        for taken in watch.drain() {
            self.check_image(&taken, model, ctx)
                .map_err(|failure| self.found(ctx, Some(taken.boundary), failure))?;
        }
        Ok(())
    }

    /// Recovers the states that a crash at the moment of `taken` leaves,
    /// and holds each to what was expected then.
    fn check_image(&mut self, taken: &Taken, model: &Model, ctx: &mut Ctx) -> Result<(), Failure> {
        count(&mut self.tally, "crash images", 1);
        let plans = plans_of(
            &taken.image,
            self.shape.every_plan_limit,
            self.shape.samples,
        );
        let recover = |plan| {
            let fs = taken.image.recover(plan).expect("a plan of its own image");
            fs.set_faults(FaultOdds::NONE);
            fs
        };
        let keep_all = taken.image.keep_all();
        let kept_all = recover(&keep_all).fingerprint();
        for (at, plan) in plans.iter().enumerate() {
            let fs = recover(plan);
            let fingerprint = fs.fingerprint();
            let landing = match ctx.seen.get(&fingerprint) {
                Some(landing) => landing.clone(),
                None => {
                    let landing = self.land(&fs, fingerprint, &taken.expect, model, ctx)?;
                    if let Landing::Store {
                        state,
                        version,
                        records,
                        pins,
                    } = &landing
                    {
                        self.more(&fs, fingerprint, state, *version, pins)?;
                        let goes_on = ctx.depth < self.shape.depth
                            && ctx.went_on < 2
                            && (fingerprint >> 23).is_multiple_of(24);
                        if goes_on {
                            ctx.went_on += 1;
                            self.queue.push_back(Lineage {
                                fs: recover(plan),
                                start: Start::Open {
                                    state: State::clone(state),
                                    version: *version,
                                    epoch: ctx.epoch0 + *records as u64,
                                    pins: Pins::clone(pins),
                                },
                                depth: ctx.depth + 1,
                            });
                        }
                    } else if ctx.depth < self.shape.depth
                        && ctx.went_on < 2
                        && (fingerprint >> 23).is_multiple_of(96)
                    {
                        // What a crash left of a making: a making goes on
                        // over it, in a lineage now and then.
                        ctx.went_on += 1;
                        self.queue.push_back(Lineage {
                            fs: recover(plan),
                            start: Start::Make,
                            depth: ctx.depth + 1,
                        });
                    }
                    ctx.seen.insert(fingerprint, landing.clone());
                    count(&mut self.tally, "crash states", 1);
                    if self.seen.insert(fingerprint) {
                        self.order.push(fingerprint);
                    }
                    landing
                }
            };
            Self::bounds(&landing, &taken.expect, model, ctx, fingerprint == kept_all)?;
            // The first plan is the one with no unsynced change: what it
            // lands on is lost by no crash from here on.
            if let (
                0,
                Landing::Store {
                    records, version, ..
                },
            ) = (at, &landing)
            {
                ctx.floor = Some((*records, *version));
            }
        }
        Ok(())
    }

    /// Holds where a state landed to what was expected at its moment.
    fn bounds(
        landing: &Landing,
        expect: &Expect,
        model: &Model,
        ctx: &Ctx,
        kept_all: bool,
    ) -> Result<(), Failure> {
        let fail = |what: String| Err(Failure::new(Kind::NotCommitted, what));
        let (records, version, state, pins) = match landing {
            Landing::NoStore if expect.making && ctx.floor.is_none() => return Ok(()),
            Landing::NoStore => {
                return Err(Failure::new(
                    Kind::NotRecovered,
                    "there is no store, and one was made",
                ));
            }
            Landing::Store {
                records,
                version,
                state,
                pins,
            } => (*records, *version, state, pins),
        };
        // The same files under what is expected now: what was under way
        // when they were first met may have ended otherwise.
        match model.at(expect, records, version) {
            Ok(now) if now == **state => {}
            Ok(_) => return fail("the state is of an item that did not happen".to_string()),
            Err(why) => return fail(why),
        }
        if version < expect.floor {
            return fail(format!(
                "at the commit {version}, and {} was durable",
                expect.floor
            ));
        }
        if records < expect.records {
            return fail(format!(
                "{records} write-backs, and {} were in force",
                expect.records
            ));
        }
        if let Some((least, durable)) = ctx.floor
            && (records < least || version < durable)
        {
            return fail(format!(
                "{records} write-backs at the commit {version}, and the files held {least} at \
                 {durable} with no unsynced change before"
            ));
        }
        if kept_all && version < expect.last {
            return fail(format!(
                "a crash that lost nothing left the commit {version}, and the last was {}",
                expect.last
            ));
        }
        // The pins: every one that was answered as made stands, but the
        // one whose release is under way, and nothing else stands but the
        // one that is being made.
        for id in expect.pins.keys() {
            if !pins.contains_key(id) && expect.releasing != Some(*id) {
                return fail(format!("the pin {id} was made, and it does not stand"));
            }
        }
        let mut under_way = expect.pinning.as_ref();
        for (id, pages) in pins.iter() {
            match expect.pins.get(id) {
                Some(made) if made == pages => {}
                Some(_) => return fail(format!("the pin {id} holds another state than its own")),
                None if under_way.take().is_some_and(|made| made == pages) => {}
                None => {
                    return fail(format!(
                        "the pin {id} stands, and it was not made or was released"
                    ))
                }
            }
        }
        Ok(())
    }

    /// Opens what a crash left in `fs`, and holds what it says to the
    /// model.
    fn land(
        &mut self,
        fs: &SimVfs,
        fingerprint: u64,
        expect: &Expect,
        model: &Model,
        ctx: &Ctx,
    ) -> Result<Landing, Failure> {
        let store = match Store::open(Arc::new(fs.clone()), &dir(), self.options) {
            Ok(store) => store,
            Err(Error::NoStore | Error::Unfinished) if expect.making => {
                count(&mut self.tally, "crash states with no store yet", 1);
                if (fingerprint >> 9).is_multiple_of(4) {
                    self.make_again(fs, fingerprint)?;
                }
                return Ok(Landing::NoStore);
            }
            Err(error) => return Err(Failure::new(Kind::NotRecovered, error.to_string())),
        };
        let (last, durable) = store.versions();
        let epoch = store.view().epoch().get();
        let Some(records) = epoch.checked_sub(ctx.epoch0) else {
            let what = format!(
                "the epoch {epoch} is before {}, where the store began",
                ctx.epoch0
            );
            return Err(Failure::new(Kind::NotCommitted, what));
        };
        let version = last.get();
        let state = (model.at(expect, records as usize, version))
            .map_err(|why| Failure::new(Kind::NotCommitted, why))?;
        match compare(&store.view(), &state) {
            Ok(()) => {}
            Err(Wrong::Unreadable(what)) => return Err(Failure::new(Kind::Inconsistent, what)),
            Err(Wrong::Differs(what)) => return Err(Failure::new(Kind::NotCommitted, what)),
        }
        if let Err(error) = store.verify() {
            let what = format!("the store does not hold its own check: {error}");
            return Err(Failure::new(Kind::Inconsistent, what));
        }
        if durable != last {
            let what = "a store that was opened has a commit that is not durable";
            return Err(Failure::new(Kind::Inconsistent, what));
        }
        if store.counter() != counter(version) {
            let what = format!(
                "the identity counter is {:?} at the commit {version}",
                store.counter()
            );
            return Err(Failure::new(Kind::NotCommitted, what));
        }
        // The pins that stand: each is one that was made, or the one that
        // was being made, and holds the pages of its state.
        let mut pins = Pins::new();
        let mut under_way = expect.pinning.as_ref();
        for pin in store.epoch_pins() {
            let pages = (expect.pins.get(&pin.id)).or_else(|| under_way.take());
            let Some(pages) = pages else {
                let what = format!(
                    "the pin {} stands, and it was not made or was released",
                    pin.id
                );
                return Err(Failure::new(Kind::NotCommitted, what));
            };
            // A pin is of a commit that has happened: the log was
            // durable up to it before the pin's record.
            if pages.at > version {
                let what = format!(
                    "the pin {} stands and holds the state of the commit {}, and the store is \
                     at the commit {version}",
                    pin.id, pages.at
                );
                return Err(Failure::new(Kind::NotCommitted, what));
            }
            pins.insert(pin.id, Arc::clone(pages));
        }
        match compare_pins(&store, &pins) {
            Ok(()) => {}
            Err(Wrong::Unreadable(what)) => return Err(Failure::new(Kind::Inconsistent, what)),
            Err(Wrong::Differs(what)) => return Err(Failure::new(Kind::NotCommitted, what)),
        }
        if !pins.is_empty() {
            count(&mut self.tally, "crash states in which a pin stood", 1);
        }
        Ok(Landing::Store {
            records: records as usize,
            version,
            state: Arc::new(state),
            pins: Arc::new(pins),
        })
    }

    /// What a few of the states are held to beside their recovery: one in
    /// `again_one_in` goes on and is opened once more, and one in sixteen
    /// is given what a later version wrote.
    fn more(
        &mut self,
        fs: &SimVfs,
        fingerprint: u64,
        state: &State,
        version: u64,
        pins: &Pins,
    ) -> Result<(), Failure> {
        let again = self.shape.again_one_in;
        if again > 0 && (fingerprint >> 11).is_multiple_of(again) {
            count(&mut self.tally, "crash states that went on", 1);
            // One in two of them changes its pins on the way: it releases
            // one that stands, or makes one where none does.
            let pinning = (fingerprint >> 5) & 1 == 1;
            self.go_on(fs, state, version, pins, pinning)
                .map_err(|what| Failure::new(Kind::NotTheSame, what))?;
        } else if (fingerprint >> 17).is_multiple_of(16) {
            count(
                &mut self.tally,
                "crash states given a later version's record",
                1,
            );
            self.later(fs, fingerprint)
                .map_err(|what| Failure::new(Kind::NotRefused, what))?;
        }
        Ok(())
    }

    /// The store that was recovered in `fs` goes on: a commit, a
    /// write-back of it that writes a page again, holes of every place
    /// that is free then, a cut of the log and a base; then it is closed
    /// and opened, and says what it is to say.
    /// With `pinning` it releases the first of the pins `pins` before, or
    /// makes one of its state where none stands; the pins that stand
    /// then hold what they held all the way.
    fn go_on(
        &self,
        fs: &SimVfs,
        state: &State,
        version: u64,
        pins: &Pins,
        pinning: bool,
    ) -> Result<(), String> {
        let open = || {
            Store::open(Arc::new(fs.clone()), &dir(), self.options)
                .map_err(|error| format!("an open behind the recovery: {error}"))
        };
        let said = |store: &Store, state: &State, pins: &Pins| {
            compare(&store.view(), state)
                .and_then(|()| compare_pins(store, pins))
                .map_err(|wrong| format!("behind the recovery: {wrong:?}"))
        };
        let store = open()?;
        let mut pins = pins.clone();
        said(&store, state, &pins)?;
        let next = version + 1;
        let mut after = state.clone();
        let step = |doing: &str, error: Error| format!("{doing} behind the recovery: {error}");
        match (pinning, pins.keys().next().copied()) {
            (false, _) => {}
            (true, Some(id)) => {
                (store.release_pin(id)).map_err(|error| step("the release of a pin", error))?;
                pins.remove(&id);
            }
            (true, None) => {
                let pin = (store.pin_epoch(&store.view())).map_err(|error| step("a pin", error))?;
                let pinned = Pinned {
                    pages: state.pages.clone(),
                    at: version,
                };
                pins.insert(pin.id, Arc::new(pinned));
            }
        }
        (store.commit(&group(next, &[], 0), None)).map_err(|error| step("a commit", error))?;
        let mut session = (store.write_back()).map_err(|error| step("a write-back", error))?;
        let mut value = WriteBack::new(version_of(next), counter(next));
        let again = (state.pages.keys().copied()).find(|number| Some(*number) != state.flat_root);
        if let Some(number) = again {
            let place = (session.place()).map_err(|error| step("a place", error))?;
            let content = Content {
                salt: 0x00C0_FFEE,
                flat: false,
            };
            value.image(page(number), place, image_of(number, content, place));
            after.pages.insert(number, content);
        }
        value.set_flat_root(state.flat_root.map(page));
        let made = (session.carry_out(&value)).map_err(|error| step("a write-back", error))?;
        (made.hand_over()).map_err(|error| step("a hand-over", error))?;
        after.covered = next;
        after.moved.clear();
        // What the recovery has as free is punched.
        (store.give_back(usize::MAX)).map_err(|error| step("a punch", error))?;
        store.cut_log().map_err(|error| step("a cut", error))?;
        store.base().map_err(|error| step("a base", error))?;
        said(&store, &after, &pins)?;
        drop(store);
        let store = open()?;
        if store.versions().0.get() != next {
            return Err(format!(
                "the commit {next} behind the recovery is gone: the store is at {}",
                store.versions().0.get()
            ));
        }
        said(&store, &after, &pins)?;
        (store.verify())
            .map_err(|error| format!("the check of the store behind the recovery: {error}"))
    }

    /// A record of a kind that this version does not give is appended to
    /// the journal or to the log of the store in `fs`, in a frame whose
    /// checksum holds: the store is refused by name, and nothing of it is
    /// changed.
    fn later(&self, fs: &SimVfs, fingerprint: u64) -> Result<(), String> {
        let (sub, record): (&str, &[u8]) = match (fingerprint >> 21) & 1 {
            0 => (JOURNAL_DIR, &[9, 1, 0, 0, 0, 0, 0xAA]),
            _ => (LOG_DIR, &[9, 0xAA]),
        };
        let files = dir().join(sub);
        let last = (fs.read_dir(&files))
            .map_err(|error| format!("reading {}: {error}", files.display()))?
            .into_iter()
            .map(|entry| entry.name)
            .max()
            .ok_or("the store has no such file")?;
        let mut frame = Vec::new();
        write_record(record, &mut frame).map_err(|error| error.to_string())?;
        let file = (fs.open(&files.join(last), OpenMode::Append(Create::Never)))
            .map_err(|error| format!("opening a file of the store: {error}"))?;
        (file.append(&frame)).map_err(|error| format!("appending to it: {error}"))?;
        drop(file);
        let before = fs.fingerprint();
        match Store::open(Arc::new(fs.clone()), &dir(), self.options) {
            Err(Error::LaterVersion { .. }) => {}
            Err(other) => {
                return Err(format!(
                    "what a later version wrote was refused as: {other}"
                ))
            }
            Ok(_) => {
                return Err("what a later version wrote was taken for the end".to_string());
            }
        }
        if fs.fingerprint() != before {
            return Err("the store was refused, and its files were changed".to_string());
        }
        Ok(())
    }

    /// A making over what a crash left of a making makes a store.
    fn make_again(&mut self, fs: &SimVfs, fingerprint: u64) -> Result<(), Failure> {
        count(&mut self.tally, "makings over what a crash left of one", 1);
        let made = (|| -> Result<(), String> {
            let mut rng = SimRng::new(fingerprint);
            let step = |error: Error| format!("a making over what a crash left of one: {error}");
            let mut making =
                Store::make(Arc::new(fs.clone()), &dir(), self.options).map_err(step)?;
            let (_, pages) = fill(&mut making, 3, &mut rng).map_err(step)?;
            let first = First {
                covers: version_of(7),
                counter: counter(7),
                flat_root: None,
            };
            drop(making.finish(first).map_err(step)?);
            let store = Store::open(Arc::new(fs.clone()), &dir(), self.options).map_err(step)?;
            let state = State {
                pages: pages.into_iter().collect(),
                covered: 7,
                ..State::default()
            };
            compare(&store.view(), &state).map_err(|wrong| format!("the store it made: {wrong:?}"))
        })();
        made.map_err(|what| Failure::new(Kind::NotRecovered, what))
    }
}

fn version_of(raw: u64) -> lignin_store::v2::CommitVersion {
    version(raw)
}

/// The options of the stores of the run of `seed`: a small pool, small
/// page files and a log that turns often, so that a run meets what a
/// store meets in a long life.
fn options_of(seed: u64, planted: Option<Planted>, writes: usize) -> Options {
    let mut rng = SimRng::derive(seed, stream::RUN, 0);
    let rules = match planted {
        Some(Planted::Rule(rule)) => Rules::ALL.without(rule),
        _ => Rules::ALL,
    };
    let pool_bytes = (8 + rng.below(40) as usize) * lignin_store::v2::PAGE_SIZE;
    Options {
        pool_bytes,
        // The store of a checkpoint has as small a pool as the store.
        checkpoint_pool_bytes: pool_bytes,
        file_places: [31, 63, 255][rng.below(3) as usize],
        log_file_bytes: [1, 3_000, 1 << 20][rng.below(3) as usize],
        // With one write at a time a seed gives one order of the
        // operations.
        writes_in_flight: writes.max(1),
        rules,
    }
}

/// Makes the run of `seed`.
pub fn run(seed: u64, shape: &Shape) -> RunReport {
    let mut run = Run {
        seed,
        shape,
        options: options_of(seed, shape.planted, shape.writes),
        faults: shape.faults.unwrap_or(Faults::of_seed(seed)),
        sabotage: match shape.planted {
            Some(Planted::File(sabotage)) => Some(sabotage),
            _ => None,
        },
        tally: Tally::new(),
        seen: HashSet::new(),
        order: Vec::new(),
        queue: VecDeque::new(),
        lies: 0,
    };
    let fs = SimVfs::new(SimConfig::new(seed));
    fs.create_dir(&dir()).expect("a directory");
    fs.sync_dir(Path::new("/")).expect("a sync");
    run.queue.push_back(Lineage {
        fs,
        start: Start::Make,
        depth: 0,
    });
    let mut violations = Vec::new();
    let mut index = 0;
    while let Some(lineage) = run.queue.pop_front() {
        if index >= shape.lineages {
            break;
        }
        let done = catch_unwind(AssertUnwindSafe(|| run.lineage(index, lineage)));
        match done {
            Ok(Ok(())) => {}
            Ok(Err(found)) => {
                violations.push(found);
                break;
            }
            Err(panic) => {
                let what = (panic.downcast_ref::<String>().cloned())
                    .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_string()))
                    .unwrap_or_else(|| "a panic".to_string());
                violations.push(Found {
                    seed,
                    lineage: index,
                    boundary: None,
                    failure: Failure::new(Kind::Panicked, what),
                });
                break;
            }
        }
        count(&mut run.tally, "lineages", 1);
        index += 1;
    }
    RunReport {
        seed,
        fingerprints: run.order,
        violations,
        tally: run.tally,
        lies: run.lies,
    }
}

/// Makes the runs of `settings`, `jobs` of them at once, and tells
/// `progress` of each with the distinct crash states so far.
pub fn campaign(settings: &Settings, progress: &mut dyn FnMut(&RunReport, u64)) -> Report {
    let started = Instant::now();
    let next = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let mut report = Report {
        seed: settings.seed,
        ..Report::default()
    };
    let mut points: HashSet<u64> = HashSet::new();
    let (sender, receiver) = mpsc::channel::<RunReport>();
    std::thread::scope(|scope| {
        for _ in 0..settings.jobs.max(1) {
            let sender = sender.clone();
            let (next, stop) = (&next, &stop);
            scope.spawn(move || loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let over = stop.load(Ordering::SeqCst)
                    || settings.runs.is_some_and(|runs| index >= runs)
                    || (settings.duration).is_some_and(|most| started.elapsed() >= most);
                if over {
                    break;
                }
                let done = run(settings.seed.wrapping_add(index), &settings.shape);
                if sender.send(done).is_err() {
                    break;
                }
            });
        }
        drop(sender);
        for done in receiver {
            points.extend(done.fingerprints.iter().copied());
            report.runs += 1;
            for (name, by) in &done.tally {
                count(&mut report.tally, name, *by);
            }
            report.violations.extend(done.violations.iter().cloned());
            progress(&done, points.len() as u64);
            let enough = (settings.points).is_some_and(|wanted| points.len() as u64 >= wanted);
            if enough || !done.violations.is_empty() {
                stop.store(true, Ordering::SeqCst);
            }
        }
    });
    report.points = points.len() as u64;
    report.elapsed = started.elapsed();
    report
}
