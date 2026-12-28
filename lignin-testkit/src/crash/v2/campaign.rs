//! Runs, their lineages, the states a crash leaves of each, and what is
//! counted.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt,
    io::ErrorKind,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use lignin_format::header::write_record;
use lignin_io::{
    sim::{Chance, FaultOdds, OpSet, SimConfig, SimRng},
    Create, EntryKind, OpenMode, SimVfs, Vfs,
};
use lignin_store::v2::{
    files::{page_file_name, JOURNAL_DIR, LOG_DIR, PAGES_DIR},
    mark::{pin_mark_name, stand_mark_name, PINS_DIR, STANDS_DIR},
    rules::{Rule, Rules},
    Epoch, EpochPin, Error, First, Options, Pages, Place, Places, Store, WriteBack,
};

use super::{
    life::{
        compare, compare_pinned, compare_pins, count, counter, dir, fill, group, image_of, make,
        page, settle, version, Failure, Kind, Session, Step, Tally, Tools, Wrong,
    },
    model::{Content, Expect, Member, Model, Origin, Pinned, Shares, Stands, State, World},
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
    /// The most stores of a lineage: the first, and the checkpoints that
    /// are made of it and of one another. With 1 no checkpoint is made.
    pub stores: usize,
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
            stores: 5,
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
    /// The stores that a crash left, the first at 0.
    Open(Vec<Carried>),
}

/// A store at the start of a lineage that goes on from a crash.
struct Carried {
    /// What it is to the other stores. What is expected of it is what its
    /// model says at rest.
    member: Member,
    /// What it says, where it opened behind the crash and stands; `None`
    /// for what did not open or is being removed, which the lineage
    /// opens no more.
    began: Option<Began>,
}

/// What a store says at the start of a lineage: `state` at the commit
/// `version`, in the epoch `epoch`, with the pins `pins` of its caller.
struct Began {
    state: State,
    version: u64,
    epoch: u64,
    pins: Pins,
}

/// Pins that stand, by their ids, each with the pages of its state.
type Pins = BTreeMap<u64, Arc<Pinned>>;

/// Where a state that a crash left landed, of one store.
#[derive(Clone, Debug)]
enum Landing {
    /// There is no store, or what is there does not open.
    NoStore,
    /// A store after `records` write-backs of the lineage at the commit
    /// `version` and in the epoch `epoch`, which says `state`. The pins
    /// `pins` of its caller stand in it, and the pins `marked` of
    /// checkpoints, each with the member it is the pin of.
    Store {
        records: usize,
        version: u64,
        epoch: u64,
        state: Arc<State>,
        pins: Arc<Pins>,
        marked: Arc<Vec<(u64, usize)>>,
    },
    /// A checkpoint whose directory is being removed opened with a part
    /// of its files: it is held to its pin, and to nothing it says.
    Part,
}

/// What a lineage knows of its stores and of the states its crashes
/// left.
struct Ctx {
    index: usize,
    depth: usize,
    /// Of each store: its epoch with no write-back of the lineage in
    /// force.
    epoch0: Vec<u64>,
    /// Of each store: where the state with no unsynced change last
    /// landed. No later crash leaves less.
    floor: Vec<Option<(usize, u64)>>,
    /// Of each store: whether it is open.
    open: Vec<bool>,
    /// The operations that the session of the first store has left: an
    /// operation of any store of the lineage takes one.
    left: usize,
    /// For how many operations a removal has not been made durable.
    removed_for: usize,
    /// The states that were recovered, by fingerprint: where each store
    /// landed.
    seen: HashMap<u64, Arc<Vec<Landing>>>,
    /// How many of them went on as lineages.
    went_on: usize,
}

/// What the sessions of a lineage work with.
struct Life<'a> {
    watch: &'a Watch,
    ctx: &'a mut Ctx,
    models: &'a mut Vec<Model>,
    rng: &'a mut SimRng,
}

/// How the life of an open store ended.
#[derive(Clone, Copy, Debug, Default)]
struct Lived {
    /// Its session ended: the store takes no write any more.
    ended: bool,
    /// Its directory was removed under it.
    removed: bool,
}

/// For how many operations of a lineage a removal is left as it is
/// before it is made durable. Until then every image has each name that
/// was removed as a change that a crash can lose by itself.
const NOT_DURABLE_FOR: usize = 2;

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

/// What the checkpoint in `dir`, whose store `child` was just made,
/// shares with the store it was made of: the page files that have a
/// second name here, and the places in them that its state names, with
/// the directory pages `directory` of its table.
fn shares_of(fs: &SimVfs, dir: &Path, child: &Store, directory: &[Place]) -> Shares {
    let view = child.view();
    let table = view.table();
    let named = view.numbers().filter_map(|number| table.place(number));
    let mut places: Vec<(u8, u32)> = (named.chain(directory.iter().copied()))
        .map(|place| (place.file(), place.index()))
        .collect();
    places.sort_unstable();
    places.dedup();
    let mut files: Vec<u8> = places.iter().map(|(file, _)| *file).collect();
    files.dedup();
    files.retain(|file| {
        let path = dir.join(PAGES_DIR).join(page_file_name(*file));
        fs.links(&path).is_ok_and(|names| names > 1)
    });
    places.retain(|(file, _)| files.contains(file));
    Shares { files, places }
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

    fn session(&self, ctx: &Ctx, what: String) -> Found {
        self.found(ctx, None, Failure::new(Kind::Session, what))
    }

    fn faulty(&self) -> bool {
        self.faults != Faults::None
    }

    fn lineage(&mut self, index: usize, lineage: Lineage) -> Result<(), Found> {
        let Lineage { fs, start, depth } = lineage;
        fs.set_faults(self.faults.odds());
        let mut rng = SimRng::derive(self.seed, stream::LINEAGE, index as u64);
        let made_at = 40 + rng.below(20);
        let mut models = Vec::new();
        let mut members = Vec::new();
        let mut epoch0 = Vec::new();
        let made = match start {
            Start::Make => {
                let expect = Expect {
                    making: true,
                    floor: made_at,
                    last: made_at,
                    ..Expect::default()
                };
                models.push(Model::new(State::default(), made_at));
                members = World::of(expect).members;
                epoch0.push(Epoch::FIRST.get());
                false
            }
            Start::Open(carried) => {
                for Carried { mut member, began } in carried {
                    let (model, epoch) = match began {
                        Some(began) => {
                            let mut model = Model::new(began.state, began.version);
                            for (id, pages) in began.pins {
                                model.pinned(id, pages);
                            }
                            (model, began.epoch)
                        }
                        None => (Model::new(State::default(), 0), 0),
                    };
                    member.expect = model.at_rest();
                    models.push(model);
                    members.push(member);
                    epoch0.push(epoch);
                }
                true
            }
        };
        let stores = members.len();
        let world = World {
            members,
            current: 0,
        };
        let watch = Watch::new(fs, world, self.sabotage);
        let mut ctx = Ctx {
            index,
            depth,
            epoch0,
            floor: vec![None; stores],
            open: vec![false; stores],
            left: 0,
            removed_for: 0,
            seen: HashMap::new(),
            went_on: 0,
        };
        let mut life = Life {
            watch: &watch,
            ctx: &mut ctx,
            models: &mut models,
            rng: &mut rng,
        };
        let lived = (self.refused(&life)).and_then(|()| self.sessions(&mut life, made, made_at));
        self.lies += watch.lies();
        lived
    }

    /// The sessions of the first store of a lineage, each with the
    /// states its crashes leave.
    fn sessions(&mut self, l: &mut Life<'_>, made: bool, made_at: u64) -> Result<(), Found> {
        let faults = self.faulty();
        let sessions = 1 + l.rng.below(3) as usize;
        let each = (self.shape.ops / sessions).max(1);
        let mut made = made;
        for _ in 0..sessions {
            let opened = if made {
                Store::open(l.watch.vfs(), &dir(), self.options)
            } else {
                // What a crash leaves of a making is no store, or the
                // store with the pages that it wrote: also where a fault
                // failed the making at its end.
                let (store, state) = make(l.watch, self.options, l.rng, made_at);
                l.models[0] = Model::new(state, made_at);
                store.inspect(|store| {
                    l.ctx.epoch0[0] = store.view().epoch().get();
                    l.watch.expecting(|expect| expect.making = false);
                })
            };
            let store = match opened {
                Ok(store) => store,
                Err(_) if faults && l.watch.take_fault() => {
                    count(&mut self.tally, "opens and makings that a fault failed", 1);
                    self.check_images(l)?;
                    if !made {
                        // Whether that making made a store is not known:
                        // the lineage ends with it.
                        return Ok(());
                    }
                    continue;
                }
                Err(error) => {
                    let what = format!("a store that was not crashed did not open: {error}");
                    return Err(self.session(l.ctx, what));
                }
            };
            made = true;
            count(&mut self.tally, "sessions", 1);
            self.opened(l, 0, &store)?;
            l.ctx.left = each;
            self.live(l, 0, &store, each, None)?;
            drop(store);
            self.check_images(l)?;
        }
        Ok(())
    }

    /// What follows the open, with no crash, of `store`, the member
    /// `at`: what the session before left in doubt is what the store has
    /// of it, the store says what the model says, and the pins that it
    /// keeps for checkpoints are those of checkpoints that are there.
    fn opened(&mut self, l: &mut Life<'_>, at: usize, store: &Store) -> Result<(), Found> {
        let faults = self.faulty();
        let before = l.watch.enter(at);
        let mut tools = Tools {
            watch: l.watch,
            model: &mut l.models[at],
            rng: &mut *l.rng,
            tally: &mut self.tally,
            faults,
        };
        let settled = settle(store, l.ctx.epoch0[at], &mut tools);
        l.watch.enter(before);
        settled.map_err(|failure| self.found(l.ctx, None, failure))?;
        let model = &l.models[at];
        let state = model.now(model.records());
        let said = compare(&store.view(), &state).and_then(|()| compare_pins(store, model.pins()));
        if let Err(wrong) = said
            && !(faults && l.watch.take_fault())
        {
            let what = format!("the store {at} that was opened with no crash: {wrong:?}");
            return Err(self.session(l.ctx, what));
        }
        self.markers(l, at, store, true)?;
        self.check_images(l)
    }

    /// The member that the pin `pin` of the member `at` is kept for: the
    /// checkpoint that was made of that store with this pin, or, while
    /// the pin of a making is not known, in the directory that the
    /// marker names.
    fn whose(world: &World, at: usize, pin: &EpochPin) -> Option<usize> {
        (0..world.members.len()).find(|member| {
            world.child_of(*member, at)
                && match world.members[*member].pin {
                    Some(id) => id == pin.id,
                    None => pin.marker.as_deref() == Some(world.dir(*member).as_path()),
                }
        })
    }

    /// Holds the pins that `store`, the member `at`, keeps for
    /// checkpoints to the checkpoints that were made of it: each is the
    /// pin of one, and a checkpoint that stands has its pin. With
    /// `looked` the store has just looked at its markers with nothing in
    /// its way, and every pin that it left has a marker of two names.
    fn markers(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
        looked: bool,
    ) -> Result<(), Found> {
        let world = l.watch.world();
        let pins: Vec<EpochPin> = (store.epoch_pins().into_iter())
            .filter(|pin| pin.marker.is_some())
            .collect();
        for pin in &pins {
            if Self::whose(&world, at, pin).is_none() {
                let what = format!(
                    "the pin {} of the store {at} has a marker, and no checkpoint was made with it",
                    pin.id
                );
                return Err(self.session(l.ctx, what));
            }
            // A release that a fault failed is the next look's.
            let path = world.dir(at).join(PINS_DIR).join(pin_mark_name(pin.id));
            let names = l.watch.fs().links(&path).unwrap_or(0);
            if looked && !self.faulty() && names < 2 {
                let what = format!(
                    "the pin {} of the store {at} stands behind a look, and its marker has {names} \
                     names",
                    pin.id
                );
                return Err(self.session(l.ctx, what));
            }
        }
        for (member, of) in world.members.iter().enumerate() {
            if world.made_of(member, at)
                && of.stands == Stands::Made
                && let Some(id) = of.pin
                && !pins.iter().any(|pin| pin.id == id)
            {
                let what = format!("the checkpoint {member} stands, and its pin {id} is released");
                return Err(self.session(l.ctx, what));
            }
        }
        if !pins.is_empty() && l.rng.chance(Chance::one_in(3)) {
            for pin in &pins {
                let whose = Self::whose(&world, at, pin).expect("a checkpoint has it");
                let pinned = &world.members[whose]
                    .of
                    .as_ref()
                    .expect("a checkpoint")
                    .pinned;
                let read = (store.pinned_pages(pin.id))
                    .map_err(|error| Wrong::Differs(error.to_string()))
                    .and_then(|pages| compare_pinned(&pages, pinned));
                if let Err(wrong) = read
                    && !(self.faulty() && l.watch.take_fault())
                {
                    let what = format!(
                        "the pin {} that the store {at} keeps for the checkpoint {whose}: {wrong:?}",
                        pin.id
                    );
                    return Err(self.session(l.ctx, what));
                }
            }
        }
        Ok(())
    }

    /// What the watch refused: a file that a checkpoint shares was
    /// changed where it may not be.
    fn refused(&self, l: &Life<'_>) -> Result<(), Found> {
        match l.watch.refusals().into_iter().next() {
            Some(what) => Err(self.found(l.ctx, None, Failure::new(Kind::Shared, what))),
            None => Ok(()),
        }
    }

    /// The life of the member `at` while `store`, its store, is open:
    /// the operations of its session, and beside them checkpoints that
    /// are made, entered and removed: `steps` of them at most, and no
    /// more than the lineage has left. `up` is the store that it stands
    /// on a pin of, where that store's session called for this life.
    fn live(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
        steps: usize,
        up: Option<&Store>,
    ) -> Result<Lived, Found> {
        let faults = self.faulty();
        let before = l.watch.enter(at);
        l.ctx.open[at] = true;
        let mut session = Session::new(store, &l.models[at]);
        let mut lived = Lived::default();
        for _ in 0..steps {
            if l.ctx.left == 0 {
                break;
            }
            l.ctx.left -= 1;
            let world = l.watch.world();
            let waits = (world.members.iter()).any(|member| member.stands == Stands::Removed);
            l.ctx.removed_for = match waits {
                true => l.ctx.removed_for + 1,
                false => 0,
            };
            let beside = match l.ctx.removed_for > NOT_DURABLE_FOR {
                true => self.removals_durable(l)?,
                false => self.beside(l, at, store, &session)?,
            };
            let step = match beside {
                Some(step) => step,
                None => {
                    let mut tools = Tools {
                        watch: l.watch,
                        model: &mut l.models[at],
                        rng: &mut *l.rng,
                        tally: &mut self.tally,
                        faults,
                    };
                    let step = session.step(&mut tools);
                    step.map_err(|failure| self.found(l.ctx, None, failure))?
                }
            };
            self.refused(l)?;
            self.markers(l, at, store, false)?;
            self.check_images(l)?;
            if step == Step::Ended {
                count(&mut self.tally, "sessions that a fault ended", 1);
                lived.ended = true;
                break;
            }
        }
        // Now and then the directory of a checkpoint is removed under
        // its open store.
        let under = up.filter(|_| !lived.ended && l.rng.chance(Chance::one_in(5)));
        let published = session.published();
        // The views that are still held read what they read when they
        // were taken.
        let closed = match lived.ended {
            false => session.close(faults.then_some(l.watch)),
            true => {
                drop(session);
                Ok(())
            }
        };
        closed.map_err(|failure| self.found(l.ctx, None, failure))?;
        if let Some(up) = under {
            lived.removed = self.remove_under(l, at, store, up, published)?;
        }
        l.watch.enter(before);
        l.ctx.open[at] = false;
        Ok(lived)
    }

    /// One operation beside the session's own, of the member `at` whose
    /// store `store` is open; `None` where none is made, and the session
    /// makes one of its own.
    fn beside(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
        session: &Session<'_>,
    ) -> Result<Option<Step>, Found> {
        // A lineage of one store makes no checkpoint, and draws nothing
        // for one.
        if self.shape.stores < 2 {
            return Ok(None);
        }
        match l.rng.below(100) {
            0..=5 => self.checkpoint(l, at, store, session),
            6..=8 => self.enter(l, at, store),
            9..=11 => self.remove(l, at, store),
            _ => Ok(None),
        }
    }

    /// Makes a checkpoint of the member `at`, and lives in it for a few
    /// operations.
    fn checkpoint(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
        session: &Session<'_>,
    ) -> Result<Option<Step>, Found> {
        let faults = self.faulty();
        let stands = l.watch.world().members[at].stands;
        if l.models.len() >= self.shape.stores || stands != Stands::Made {
            return Ok(None);
        }
        // Between the record of a write-back and its hand-over the
        // store makes no checkpoint, and says so.
        if session.owes_hand_over() {
            let dir = PathBuf::from(format!("/c{}", l.models.len()));
            l.watch.take_fault();
            return match store.checkpoint(&dir) {
                Err(Error::NotReady { .. }) => {
                    let waited = "checkpoints that waited for a hand-over";
                    count(&mut self.tally, waited, 1);
                    Ok(Some(Step::Done))
                }
                Err(_) if faults && (l.watch.take_fault() || store.ended().is_some()) => {
                    count(&mut self.tally, "checkpoints that a fault failed", 1);
                    Ok(Some(match store.ended() {
                        Some(_) => Step::Ended,
                        None => Step::Done,
                    }))
                }
                answered => {
                    let what = format!(
                        "a checkpoint beside a write-back that waits for its hand-over was \
                         answered with {:?}",
                        answered.map(|_| "a store")
                    );
                    Err(self.session(l.ctx, what))
                }
            };
        }
        // What the store says now is what the checkpoint says: the
        // newest state, at the last commit.
        let state = l.models[at].now(session.published());
        let version = l.models[at].last();
        let pinned = Arc::new(Pinned {
            pages: state.pages.clone(),
            at: version,
        });
        // One in four is made on the other file system. No file is
        // linked from one to the other, and a state that lies in no page
        // file has none to link: the checkpoint is made of copies then.
        let other = l.rng.chance(Chance::one_in(4));
        let crosses = other != l.watch.world().other(at);
        let copy = crosses || state.pages.is_empty();
        let made = l.models.len();
        l.models.push(Model::new(state.clone(), version));
        l.ctx.epoch0.push(0);
        l.ctx.floor.push(None);
        l.ctx.open.push(false);
        let dir = l.watch.changing(|world| {
            let expect = Expect {
                making: true,
                floor: version,
                last: version,
                ..Expect::default()
            };
            let of = Origin {
                parent: at,
                pinned,
                other,
                copy,
            };
            world.members.push(Member {
                expect,
                stands: Stands::InDoubt,
                of: Some(Arc::new(of)),
                pin: None,
                shares: None,
                names: None,
            });
            world.dir(made)
        });
        let before: Vec<u64> = store.epoch_pins().iter().map(|pin| pin.id).collect();
        l.watch.take_fault();
        let answered = store.checkpoint(&dir);
        // What the log says is durable is durable.
        let durable = store.versions().1.get();
        l.watch
            .expecting(|expect| expect.floor = expect.floor.max(durable));
        let child = match answered {
            Ok(child) => child,
            Err(error) => {
                let injected = l.watch.take_fault();
                let ended = store.ended().is_some();
                let waits = session.needs_base() && matches!(error, Error::NotReady { .. });
                if !(faults && (injected || ended || waits)) {
                    let what = format!(
                        "the making of a checkpoint failed with no fault to excuse it: {error}"
                    );
                    return Err(self.session(l.ctx, what));
                }
                count(&mut self.tally, "checkpoints that a fault failed", 1);
                return Ok(Some(match ended {
                    true => Step::Ended,
                    false => Step::Done,
                }));
            }
        };
        count(&mut self.tally, "checkpoints", 1);
        if at > 0 {
            count(&mut self.tally, "checkpoints of a checkpoint", 1);
        }
        // It stands on a pin where it has the name of a marker.
        let linked = (l.watch.fs())
            .links(&dir.join(STANDS_DIR).join(stand_mark_name(1)))
            .is_ok();
        let pin = (store.epoch_pins().into_iter())
            .find(|pin| pin.marker.as_deref() == Some(dir.as_path()) && !before.contains(&pin.id))
            .filter(|_| linked);
        let shares = match (&pin, linked) {
            (Some(pin), true) if !crosses => Some(Arc::new(shares_of(
                l.watch.fs(),
                &dir,
                &child,
                &pin.directory,
            ))),
            (None, false) if copy => {
                count(&mut self.tally, "checkpoints made of copies", 1);
                None
            }
            _ => {
                let what = format!(
                    "the checkpoint {made} was made {}, and {}",
                    match linked {
                        true => "with the name of a marker",
                        false => "with no name of a marker",
                    },
                    match (crosses, &pin) {
                        (true, _) => "its directory is on another file system",
                        (false, Some(_)) => "its state lies in a page file",
                        (false, None) => "no pin stands for it",
                    }
                );
                return Err(self.session(l.ctx, what));
            }
        };
        l.ctx.epoch0[made] = child.view().epoch().get();
        let pin = pin.map(|pin| pin.id);
        l.watch.changing(|world| {
            let member = &mut world.members[made];
            if let Some(of) = &mut member.of {
                Arc::make_mut(of).copy = !linked;
            }
            member.stands = Stands::Made;
            member.pin = pin;
            member.shares = shares;
            member.expect.making = false;
        });
        l.watch.guard(made);
        let at_commit = child.versions().0.get();
        let said = match at_commit == version {
            true => compare(&child.view(), &state),
            false => Err(Wrong::Differs(format!(
                "it is at the commit {at_commit}, and the store was at {version}"
            ))),
        };
        if let Err(wrong) = said
            && !(faults && l.watch.take_fault())
        {
            let what = format!("the checkpoint {made} that was made: {wrong:?}");
            return Err(self.session(l.ctx, what));
        }
        self.refused(l)?;
        self.check_images(l)?;
        let steps = 1 + l.rng.below(6) as usize;
        let lived = self.live(l, made, &child, steps, linked.then_some(store))?;
        drop(child);
        if lived.removed {
            self.looks(l, at, store)?;
            self.removed(l)?;
        }
        self.check_images(l)?;
        Ok(Some(Step::Done))
    }

    /// Opens a checkpoint that stands and is closed, and lives in it for
    /// a few operations.
    fn enter(&mut self, l: &mut Life<'_>, at: usize, store: &Store) -> Result<Option<Step>, Found> {
        let faults = self.faulty();
        let world = l.watch.world();
        let closed: Vec<usize> = (1..world.members.len())
            .filter(|member| !l.ctx.open[*member] && world.members[*member].stands == Stands::Made)
            .collect();
        if closed.is_empty() {
            return Ok(None);
        }
        let member = closed[l.rng.below(closed.len() as u64) as usize];
        l.watch.take_fault();
        let child = match Store::open(l.watch.vfs(), &world.dir(member), self.options) {
            Ok(child) => child,
            Err(_) if faults && l.watch.take_fault() => {
                count(&mut self.tally, "opens and makings that a fault failed", 1);
                self.check_images(l)?;
                return Ok(Some(Step::Done));
            }
            Err(error) => {
                let what =
                    format!("the checkpoint {member} that was not crashed did not open: {error}");
                return Err(self.session(l.ctx, what));
            }
        };
        count(&mut self.tally, "checkpoints entered", 1);
        self.opened(l, member, &child)?;
        let steps = 1 + l.rng.below(6) as usize;
        let up = world.made_of(member, at).then_some(store);
        let lived = self.live(l, member, &child, steps, up)?;
        drop(child);
        if lived.removed {
            self.looks(l, at, store)?;
            self.removed(l)?;
        }
        self.check_images(l)?;
        Ok(Some(Step::Done))
    }

    /// Removes the directory of a checkpoint that is closed, name by
    /// name, as whoever has no use for it any more does: nothing of it
    /// is made durable, and the store that it was made of is told
    /// nothing. Where that store is `store`, the member `at` whose
    /// session is at work, it looks at its markers behind the removal.
    fn remove(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
    ) -> Result<Option<Step>, Found> {
        let world = l.watch.world();
        let there: Vec<usize> = (1..world.members.len())
            .filter(|member| {
                let stands = world.members[*member].stands;
                !l.ctx.open[*member]
                    && matches!(stands, Stands::Made | Stands::InDoubt | Stands::Going)
            })
            .collect();
        if there.is_empty() {
            return Ok(None);
        }
        let member = there[l.rng.below(there.len() as u64) as usize];
        if self.remove_names(l, member)? {
            if world.made_of(member, at) {
                self.looks(l, at, store)?;
            }
            self.removed(l)?;
        }
        Ok(Some(Step::Done))
    }

    /// Behind a removal: it is made durable, or, one time in four, left
    /// as it is for a few operations more.
    fn removed(&mut self, l: &mut Life<'_>) -> Result<(), Found> {
        if !l.rng.chance(Chance::one_in(4)) {
            self.removals_durable(l)?;
        }
        Ok(())
    }

    /// Removes what the directory of the member `member` holds, and the
    /// directory. Answered is whether all of it was removed: a fault
    /// stops a removal where it is.
    fn remove_names(&mut self, l: &mut Life<'_>, member: usize) -> Result<bool, Found> {
        let dir = l.watch.world().dir(member);
        l.watch.take_fault();
        let stopped = |run: &mut Self, l: &mut Life<'_>, error: std::io::Error| {
            if run.faulty() && l.watch.take_fault() {
                count(&mut run.tally, "removals that a fault stopped", 1);
                return Ok(false);
            }
            let what = format!("the removal of the directory of the checkpoint {member}: {error}");
            Err(run.session(l.ctx, what))
        };
        let (mut files, mut dirs) = (Vec::new(), vec![dir]);
        let mut listed = 0;
        while listed < dirs.len() {
            let entries = match l.watch.read_dir(&dirs[listed]) {
                Ok(entries) => entries,
                // A making that failed before it made the directory.
                Err(error) if listed == 0 && error.kind() == ErrorKind::NotFound => Vec::new(),
                Err(error) => return stopped(self, l, error),
            };
            for entry in entries {
                let path = dirs[listed].join(&entry.name);
                match entry.kind {
                    EntryKind::Dir => dirs.push(path),
                    _ => files.push(path),
                }
            }
            listed += 1;
        }
        // From here on the store that it was made of may be told by its
        // markers that the checkpoint is gone, and take its places back.
        l.watch.unguard(member);
        l.watch.changing(|world| {
            let of = &mut world.members[member];
            if of.stands != Stands::Going {
                of.names = Some(Arc::new(files.clone()));
            }
            of.stands = Stands::Going;
        });
        for path in &files {
            if let Err(error) = l.watch.remove_file(path) {
                return stopped(self, l, error);
            }
        }
        for path in dirs.iter().rev() {
            match l.watch.remove_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return stopped(self, l, error),
            }
        }
        l.watch
            .changing(|world| world.members[member].stands = Stands::Removed);
        count(&mut self.tally, "checkpoints removed", 1);
        Ok(true)
    }

    /// Makes the removals durable: the directory that the directories of
    /// the stores lie in is synced, and no crash brings back what was
    /// removed whole.
    fn removals_durable(&mut self, l: &mut Life<'_>) -> Result<Option<Step>, Found> {
        let world = l.watch.world();
        if !(world.members.iter()).any(|member| member.stands == Stands::Removed) {
            return Ok(None);
        }
        l.watch.take_fault();
        match l.watch.sync_dir(Path::new("/")) {
            Ok(()) => {
                l.watch.changing(|world| {
                    for member in &mut world.members {
                        if member.stands == Stands::Removed {
                            member.stands = Stands::Gone;
                        }
                    }
                });
                count(&mut self.tally, "removals made durable", 1);
            }
            Err(_) if self.faulty() && l.watch.take_fault() => {}
            Err(error) => {
                let what = format!("the sync of the directory of the stores: {error}");
                return Err(self.session(l.ctx, what));
            }
        }
        Ok(Some(Step::Done))
    }

    /// Removes the directory of the member `at` under `store`, its open
    /// store, whose newest view has `published` write-backs of its
    /// model. `up`, the store that it stands on a pin of, looks at its
    /// markers then: it leaves the pin for as long as this store is
    /// open, and the store reads what it said. Answered is whether the
    /// directory was removed.
    fn remove_under(
        &mut self,
        l: &mut Life<'_>,
        at: usize,
        store: &Store,
        up: &Store,
        published: usize,
    ) -> Result<bool, Found> {
        let faults = self.faulty();
        if !self.remove_names(l, at)? {
            return Ok(false);
        }
        count(
            &mut self.tally,
            "checkpoints removed under their open store",
            1,
        );
        let world = l.watch.world();
        let of = world.members[at].of.clone().expect("a checkpoint");
        self.look(l, of.parent, up)?;
        let stands = |id: &u64| up.epoch_pins().iter().any(|pin| pin.id == *id);
        if let Some(id) = world.members[at].pin.filter(|id| !stands(id)) {
            let what = format!(
                "the directory of the checkpoint {at} was removed under its open store, and its \
                 pin {id} was released"
            );
            return Err(self.session(l.ctx, what));
        }
        let state = l.models[at].now(published);
        if let Err(wrong) = compare(&store.view(), &state)
            && !(faults && l.watch.take_fault())
        {
            let what = format!(
                "the checkpoint {at}, whose directory was removed under its open store: {wrong:?}"
            );
            return Err(self.session(l.ctx, what));
        }
        self.check_images(l)?;
        Ok(true)
    }

    /// Has `store`, the member `at`, look at its markers: it gives back
    /// what is free, which it does behind a look.
    fn look(&mut self, l: &mut Life<'_>, at: usize, store: &Store) -> Result<(), Found> {
        l.watch.take_fault();
        let given = store.give_back(usize::MAX);
        let durable = store.versions().1.get();
        l.watch.changing(|world| {
            let expect = &mut world.members[at].expect;
            expect.floor = expect.floor.max(durable);
        });
        match given {
            Ok(_) => {
                count(&mut self.tally, "looks beside a removal", 1);
                self.refused(l)
            }
            Err(_) if self.faulty() && (l.watch.take_fault() || store.ended().is_some()) => Ok(()),
            Err(error) => {
                let what = format!("a punch failed with no fault to excuse it: {error}");
                Err(self.session(l.ctx, what))
            }
        }
    }

    /// Behind the removal of a checkpoint's directory, once the
    /// checkpoint is closed: `store`, the member `at` that it was made
    /// of, looks at its markers, and keeps no pin whose marker has one
    /// name.
    fn looks(&mut self, l: &mut Life<'_>, at: usize, store: &Store) -> Result<(), Found> {
        self.look(l, at, store)?;
        if store.ended().is_none() {
            self.markers(l, at, store, true)?;
        }
        Ok(())
    }

    fn check_images(&mut self, l: &mut Life<'_>) -> Result<(), Found> {
        for taken in l.watch.drain() {
            self.check_image(&taken, l.models, l.ctx)
                .map_err(|failure| self.found(l.ctx, Some(taken.boundary), failure))?;
        }
        Ok(())
    }

    /// Recovers the states that a crash at the moment of `taken` leaves,
    /// and holds each to what was expected then.
    fn check_image(
        &mut self,
        taken: &Taken,
        models: &[Model],
        ctx: &mut Ctx,
    ) -> Result<(), Failure> {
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
        let world = &taken.world;
        for (at, plan) in plans.iter().enumerate() {
            let fs = recover(plan);
            let fingerprint = fs.fingerprint();
            // A state that was met while the lineage had fewer stores
            // is looked at again: it was not asked what the others are.
            let known = (ctx.seen.get(&fingerprint))
                .filter(|landings| landings.len() == world.members.len())
                .cloned();
            let landings = match known {
                Some(landings) => landings,
                None => {
                    let landings = self.land_all(&fs, fingerprint, world, models, ctx)?;
                    let landings = Arc::new(landings);
                    if (ctx.seen.insert(fingerprint, Arc::clone(&landings))).is_none() {
                        self.behind(&fs, fingerprint, world, &landings)?;
                        self.goes_on(fingerprint, world, &landings, ctx, || recover(plan));
                        count(&mut self.tally, "crash states", 1);
                        if self.seen.insert(fingerprint) {
                            self.order.push(fingerprint);
                        }
                    }
                    landings
                }
            };
            Self::bounds_of_all(&landings, world, models, ctx, fingerprint == kept_all)?;
            // The first plan is the one with no unsynced change: what a
            // store lands on there is lost by no crash from here on.
            if at == 0 {
                for (member, landing) in landings.iter().enumerate() {
                    if let Landing::Store {
                        records, version, ..
                    } = landing
                    {
                        ctx.floor[member] = Some((*records, *version));
                    }
                }
            }
        }
        Ok(())
    }

    /// A state that was recovered goes on as a lineage of its own, now
    /// and then: with the stores it has, or with a making over what a
    /// crash left of the first one's.
    fn goes_on(
        &mut self,
        fingerprint: u64,
        world: &World,
        landings: &[Landing],
        ctx: &mut Ctx,
        recovered: impl FnOnce() -> SimVfs,
    ) {
        let one_in = match &landings[0] {
            Landing::Store { .. } => 24,
            // What a crash left of a making: a making goes on over it.
            _ => 96,
        };
        let goes_on = ctx.depth < self.shape.depth
            && ctx.went_on < 2
            && (fingerprint >> 23).is_multiple_of(one_in);
        if !goes_on {
            return;
        }
        ctx.went_on += 1;
        let start = match &landings[0] {
            Landing::Store { .. } => Start::Open(Self::carried(world, landings)),
            _ => Start::Make,
        };
        self.queue.push_back(Lineage {
            fs: recovered(),
            start,
            depth: ctx.depth + 1,
        });
    }

    /// The stores of `world` as a lineage that goes on from the crash
    /// state of `landings` begins with them: a store that stands and
    /// opened says what it landed on, and whatever else is there is a
    /// directory that is being removed.
    fn carried(world: &World, landings: &[Landing]) -> Vec<Carried> {
        let stores = world.members.iter().zip(landings);
        stores
            .map(|(member, landing)| {
                let mut member = member.clone();
                member.names = None;
                let began = match landing {
                    Landing::Store {
                        version,
                        epoch,
                        state,
                        pins,
                        ..
                    } if matches!(member.stands, Stands::Made | Stands::InDoubt) => Some(Began {
                        state: State::clone(state),
                        version: *version,
                        epoch: *epoch,
                        pins: Pins::clone(pins),
                    }),
                    _ => None,
                };
                if began.is_none() && member.stands != Stands::Gone {
                    member.stands = Stands::Going;
                }
                Carried { member, began }
            })
            .collect()
    }

    /// Opens every store of `world` in what a crash left in `fs`, and
    /// holds what each says to its model. One state in two has them
    /// opened in the order they were made in, each closed before the
    /// next; the other has the last first, and each stays open until
    /// all are.
    fn land_all(
        &mut self,
        fs: &SimVfs,
        fingerprint: u64,
        world: &World,
        models: &[Model],
        ctx: &Ctx,
    ) -> Result<Vec<Landing>, Failure> {
        let stores = world.members.len();
        let last_first = stores > 1 && (fingerprint >> 27) & 1 == 1;
        if last_first {
            let name = "crash states whose stores were opened the last first";
            count(&mut self.tally, name, 1);
        }
        let mut landings = vec![Landing::NoStore; stores];
        let mut open = Vec::new();
        for step in 0..stores {
            let at = match last_first {
                true => stores - 1 - step,
                false => step,
            };
            let (landing, store) = self.land(fs, fingerprint, world, at, &models[at], ctx)?;
            landings[at] = landing;
            if last_first {
                open.push(store);
            }
        }
        if stores > 1 {
            let opened =
                (landings[1..].iter()).filter(|landing| !matches!(landing, Landing::NoStore));
            count(
                &mut self.tally,
                "checkpoints that opened in a crash state",
                opened.count() as u64,
            );
        }
        Ok(landings)
    }

    /// Holds where the stores of a state landed to what was expected at
    /// its moment: each store by itself, and the checkpoints against the
    /// stores they were made of.
    fn bounds_of_all(
        landings: &[Landing],
        world: &World,
        models: &[Model],
        ctx: &Ctx,
        kept_all: bool,
    ) -> Result<(), Failure> {
        for (at, member) in world.members.iter().enumerate() {
            let landing = &landings[at];
            match landing {
                Landing::NoStore if at > 0 && member.stands == Stands::Made => {
                    let what = format!("the checkpoint {at} was made, and it does not open");
                    return Err(Failure::new(Kind::NotRecovered, what));
                }
                Landing::NoStore if at > 0 => {}
                Landing::Part => {}
                _ => {
                    let floor = ctx.floor[at];
                    let held = Self::bounds(landing, &member.expect, &models[at], floor, kept_all);
                    held.map_err(|failure| match at {
                        0 => failure,
                        _ => Failure::new(
                            failure.kind,
                            format!("the checkpoint {at}: {}", failure.what),
                        ),
                    })?;
                }
            }
            // A directory that opens as a checkpoint has its pin in the
            // store that it was made of, where that one opens too.
            if !matches!(landing, Landing::NoStore)
                && let Some(of) = (member.of.as_ref()).filter(|of| !of.copy)
                && let Landing::Store { marked, .. } = &landings[of.parent]
                && !marked.iter().any(|(_, whose)| *whose == at)
            {
                let what = format!(
                    "the checkpoint {at} opens, and the store that it was made of keeps no pin \
                     for it"
                );
                return Err(Failure::new(Kind::NotCommitted, what));
            }
        }
        // No pin is kept for what is gone.
        for (at, landing) in landings.iter().enumerate() {
            let Landing::Store { marked, .. } = landing else {
                continue;
            };
            for (id, whose) in marked.iter() {
                if !Self::alive(world, landings, *whose) {
                    let what = format!(
                        "the store {at} keeps the pin {id} for the checkpoint {whose}, and \
                         neither that nor a checkpoint that was made of it opens"
                    );
                    return Err(Failure::new(Kind::NotCommitted, what));
                }
            }
        }
        Ok(())
    }

    /// Whether the checkpoint `member` or one that was made of it has a
    /// use for the pins it stands on: it opens, or its directory is
    /// being removed and may still hold the names of its markers.
    fn alive(world: &World, landings: &[Landing], member: usize) -> bool {
        !matches!(landings[member], Landing::NoStore)
            || matches!(
                world.members[member].stands,
                Stands::Going | Stands::Removed
            )
            || (member + 1..world.members.len())
                .any(|next| world.made_of(next, member) && Self::alive(world, landings, next))
    }

    /// Holds where a store landed to what was expected of it at the
    /// moment of the state. `floor` is where the state with no unsynced
    /// change last landed.
    fn bounds(
        landing: &Landing,
        expect: &Expect,
        model: &Model,
        floor: Option<(usize, u64)>,
        kept_all: bool,
    ) -> Result<(), Failure> {
        let fail = |what: String| Err(Failure::new(Kind::NotCommitted, what));
        let (records, version, state, pins) = match landing {
            Landing::NoStore if expect.making && floor.is_none() => return Ok(()),
            Landing::NoStore | Landing::Part => {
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
                ..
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
        if let Some((least, durable)) = floor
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
        // The pins of its caller: every one that was answered as made
        // stands, but the one whose release is under way, and nothing
        // else stands but the one that is being made.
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

    /// Opens what a crash left in `fs` of the member `at` of `world`,
    /// and holds what it says to `model`, the model of that store.
    /// Answered with the landing is the store, where it opened.
    fn land(
        &mut self,
        fs: &SimVfs,
        fingerprint: u64,
        world: &World,
        at: usize,
        model: &Model,
        ctx: &Ctx,
    ) -> Result<(Landing, Option<Store>), Failure> {
        let member = &world.members[at];
        let expect = &member.expect;
        let dir = world.dir(at);
        let named = |what: String| match at {
            0 => what,
            _ => format!("the checkpoint {at}: {what}"),
        };
        let fail = |kind: Kind, what: String| Err(Failure::new(kind, named(what)));
        let store = match Store::open(Arc::new(fs.clone()), &dir, self.options) {
            Ok(store) => store,
            Err(Error::NoStore | Error::Unfinished) if at == 0 && expect.making => {
                count(&mut self.tally, "crash states with no store yet", 1);
                if (fingerprint >> 9).is_multiple_of(4) {
                    self.make_again(fs, fingerprint)?;
                }
                return Ok((Landing::NoStore, None));
            }
            // What a crash leaves of the making of a checkpoint, or of
            // its removal, need not open.
            Err(_) if at > 0 && member.stands != Stands::Made => {
                return Ok((Landing::NoStore, None));
            }
            Err(error) => return fail(Kind::NotRecovered, error.to_string()),
        };
        // A directory that is being removed says what it said only
        // where a crash brought the whole of it back.
        let going = matches!(
            member.stands,
            Stands::Going | Stands::Removed | Stands::Gone
        );
        let whole = (member.names.as_ref())
            .is_some_and(|names| names.iter().all(|path| fs.links(path).is_ok()));
        if going && !whole {
            return Ok((Landing::Part, Some(store)));
        }
        let (last, durable) = store.versions();
        let epoch = store.view().epoch().get();
        // No session was in a checkpoint whose making was not answered.
        let records = match member.stands {
            Stands::InDoubt => Some(0),
            _ => epoch.checked_sub(ctx.epoch0[at]),
        };
        let Some(records) = records else {
            let what = format!(
                "the epoch {epoch} is before {}, where the store began",
                ctx.epoch0[at]
            );
            return fail(Kind::NotCommitted, what);
        };
        let version = last.get();
        let state = match model.at(expect, records as usize, version) {
            Ok(state) => state,
            Err(why) => return fail(Kind::NotCommitted, why),
        };
        match compare(&store.view(), &state) {
            Ok(()) => {}
            Err(Wrong::Unreadable(what)) => return fail(Kind::Inconsistent, what),
            Err(Wrong::Differs(what)) => return fail(Kind::NotCommitted, what),
        }
        if let Err(error) = store.verify() {
            let what = format!("the store does not hold its own check: {error}");
            return fail(Kind::Inconsistent, what);
        }
        if durable != last {
            let what = "a store that was opened has a commit that is not durable";
            return fail(Kind::Inconsistent, what.to_string());
        }
        if store.counter() != counter(version) {
            let what = format!(
                "the identity counter is {:?} at the commit {version}",
                store.counter()
            );
            return fail(Kind::NotCommitted, what);
        }
        // The pins of its caller that stand: each is one that was made,
        // or the one that was being made, and holds the pages of its
        // state.
        let standing = store.epoch_pins();
        let mut pins = Pins::new();
        let mut under_way = expect.pinning.as_ref();
        for pin in standing.iter().filter(|pin| pin.marker.is_none()) {
            let pages = (expect.pins.get(&pin.id)).or_else(|| under_way.take());
            let Some(pages) = pages else {
                let what = format!(
                    "the pin {} stands, and it was not made or was released",
                    pin.id
                );
                return fail(Kind::NotCommitted, what);
            };
            // A pin is of a commit that has happened: the log was
            // durable up to it before the pin's record.
            if pages.at > version {
                let what = format!(
                    "the pin {} stands and holds the state of the commit {}, and the store is \
                     at the commit {version}",
                    pin.id, pages.at
                );
                return fail(Kind::NotCommitted, what);
            }
            pins.insert(pin.id, Arc::clone(pages));
        }
        match compare_pins(&store, &pins) {
            Ok(()) => {}
            Err(Wrong::Unreadable(what)) => return fail(Kind::Inconsistent, what),
            Err(Wrong::Differs(what)) => return fail(Kind::NotCommitted, what),
        }
        if !pins.is_empty() {
            count(&mut self.tally, "crash states in which a pin stood", 1);
        }
        // The pins that it keeps for checkpoints: behind an open each
        // has a marker of two names, is the pin of a checkpoint that was
        // made of this store, and holds the state that one was made at.
        let mut marked = Vec::new();
        for pin in standing.iter().filter(|pin| pin.marker.is_some()) {
            let id = pin.id;
            let path = dir.join(PINS_DIR).join(pin_mark_name(id));
            let names = fs.links(&path).unwrap_or(0);
            if names < 2 {
                let what =
                    format!("the pin {id} stands behind an open, and its marker has {names} names");
                return fail(Kind::NotCommitted, what);
            }
            let Some(whose) = Self::whose(world, at, pin) else {
                let what = format!("the pin {id} has a marker, and no checkpoint was made with it");
                return fail(Kind::NotCommitted, what);
            };
            let pinned = &world.members[whose]
                .of
                .as_ref()
                .expect("a checkpoint")
                .pinned;
            if pinned.at > version {
                let what = format!(
                    "the pin {id} of the checkpoint {whose} holds the state of the commit {}, \
                     and the store is at the commit {version}",
                    pinned.at
                );
                return fail(Kind::NotCommitted, what);
            }
            let read = (store.pinned_pages(id))
                .map_err(|error| Wrong::Differs(error.to_string()))
                .and_then(|pages| compare_pinned(&pages, pinned));
            match read {
                Ok(()) => {}
                Err(Wrong::Unreadable(what)) => {
                    return fail(Kind::Inconsistent, format!("the pin {id}: {what}"))
                }
                Err(Wrong::Differs(what)) => {
                    return fail(Kind::NotCommitted, format!("the pin {id}: {what}"))
                }
            }
            marked.push((id, whose));
        }
        if !marked.is_empty() {
            count(
                &mut self.tally,
                "crash states in which the pin of a checkpoint stood",
                1,
            );
        }
        let landing = Landing::Store {
            records: records as usize,
            version,
            epoch,
            state: Arc::new(state),
            pins: Arc::new(pins),
            marked: Arc::new(marked),
        };
        Ok((landing, Some(store)))
    }

    /// What a few of the states are held to beside their recovery: one in
    /// `again_one_in` goes on and is opened once more, with every
    /// checkpoint that stands read again behind it, and one in sixteen is
    /// given what a later version wrote.
    fn behind(
        &mut self,
        fs: &SimVfs,
        fingerprint: u64,
        world: &World,
        landings: &[Landing],
    ) -> Result<(), Failure> {
        let Landing::Store {
            state,
            version,
            pins,
            ..
        } = &landings[0]
        else {
            return Ok(());
        };
        let again = self.shape.again_one_in;
        if again > 0 && (fingerprint >> 11).is_multiple_of(again) {
            count(&mut self.tally, "crash states that went on", 1);
            // One in two of them changes its pins on the way: it releases
            // one that stands, or makes one where none does.
            let pinning = (fingerprint >> 5) & 1 == 1;
            self.go_on(fs, state, *version, pins, pinning)
                .map_err(|what| Failure::new(Kind::NotTheSame, what))?;
            // What the store wrote and punched behind its recovery left
            // every checkpoint as it was.
            for (at, landing) in landings.iter().enumerate().skip(1) {
                let Landing::Store { state, .. } = landing else {
                    continue;
                };
                if world.members[at].stands != Stands::Made {
                    continue;
                }
                let read = Store::open(Arc::new(fs.clone()), &world.dir(at), self.options)
                    .map_err(|error| error.to_string())
                    .and_then(|store| {
                        compare(&store.view(), state).map_err(|wrong| format!("{wrong:?}"))
                    });
                read.map_err(|what| {
                    let what = format!(
                        "the checkpoint {at}, behind what the store it was made of did behind \
                         its recovery: {what}"
                    );
                    Failure::new(Kind::NotTheSame, what)
                })?;
                count(
                    &mut self.tally,
                    "checkpoints read behind a store that went on",
                    1,
                );
            }
        } else if (fingerprint >> 17).is_multiple_of(16) {
            count(
                &mut self.tally,
                "crash states given a later version's record",
                1,
            );
            // What the recovery itself wrote, the release of the pin
            // of a checkpoint that is gone among it, is read by the next
            // open.
            if let Err(error) = Store::open(Arc::new(fs.clone()), &dir(), self.options) {
                let what = format!("the store that was recovered did not open once more: {error}");
                return Err(Failure::new(Kind::NotTheSame, what));
            }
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
