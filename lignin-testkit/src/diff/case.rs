//! One case of the fuzzer: a random operation stream for one grove version.
//!
//! A case is a function of its seed. It takes its operations from the
//! workload generators, so it holds whatever they produce: every element
//! and tree type, batches, deletes, transactions, savepoints and rollbacks
//! today, and an operation a later workload adds from the day it is in
//! [`Workload::suite`]. What a case adds is the randomness around them:
//!
//! - **The grove version**, one of [`Shape::grove_versions`], and with it
//!   the features the workloads are generated for.
//! - **The workloads**, up to [`Shape::max_streams`] of the suite, each with
//!   a seed of its own and cut after [`Shape::max_ops_per_stream`]
//!   operations.
//! - **The arrangement.** The streams follow one another, or their blocks
//!   are interleaved: each workload writes under root keys of its own, so
//!   the blocks of several can be dealt into one database in any order.
//! - **Mutations.** Some cases are damaged on purpose: an operation is
//!   dropped, repeated later, swapped with its neighbour, a step on the
//!   transaction is put where no generator would put one, a read is moved
//!   into the block or the snapshot, a batch loses an operation or gets one
//!   twice. Such a stream asks for things that fail, and an engine has to
//!   fail them the same way: with the same error, the same cost and the
//!   same state afterwards.
//!
//! - **A scene.** Some cases take, beside their workloads, the stream of
//!   a history that no workload makes ([`Scene`]), first, last, or with
//!   its blocks dealt among theirs.
//! - **Undo scopes.** Some cases have stretches of their writes put into
//!   undo scopes, one inside another, each rolled back or finished
//!   ([`scoped`]). No workload opens one, as Platform's batch processing
//!   does, so the case puts them around what the workloads write: around
//!   batches, inserts, deletes, drops of trees, writes of indexed trees
//!   and aux records, inside the savepoints the workloads set. What is
//!   written after a scope that was rolled back can fail, as after a
//!   mutation, and both engines have to fail it alike.
//!
//! A generator steers around what its grove version refuses, so a stream
//! as generated applies without a failed operation. A mutated one does not.

use std::fmt;

use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

use super::{
    engines::OFTEN_REFUSED_ON_A_FILE,
    flat_scene,
    scenes::{writes_under, Placing, Scene, INDEXED_KEY, INDEXED_ROOT},
};
use crate::workload::{
    scopes::scoped, BatchOp, Features, Op, Path, Rng, StreamDigest, TransactionOp, Workload, Write,
};

/// The deepest subtree a case writes into or creates, as the length of its
/// path. LigninDB refuses a Merk with more than 65,535 levels above it and
/// RocksDB does not, so a stream that nested deeper would differ by design.
pub const MAX_DEPTH: usize = 65_535;

const CASE: u64 = 0x6361_7365;
const STREAM: u64 = 0x7374_7265_616d;
const SCOPES: u64 = 0x7363_6f70_6573;
const BEHIND: u64 = 0x6265_6869_6e64;
const BESIDE: u64 = 0x6265_7369_6465;

/// An open that a case draws behind a commit is drawn behind a
/// hand-over one time in this many ([`Behind::HandedOverAndOpened`]).
/// The commit of a block of the scene of an indexed tree can get one
/// more often ([`drawn_behind`]).
pub const HANDED_OVER_OUT_OF: u64 = 4;

/// An operation of an open block that can draw a hand-over behind it
/// ([`drawn_behind`]) draws one one time in this many, where an
/// operation that GroveDB commits by itself stands in the block up to
/// there ([`met_beside`]), the case draws hand-overs inside blocks and
/// has drawn none in that block yet.
pub const BEHIND_A_COMMIT_BESIDE_OUT_OF: u64 = 2;

/// Such an operation, of a kind behind which the case has drawn no
/// hand-over yet ([`KINDS`]), draws one behind it one time in this
/// many, where the case draws hand-overs inside blocks, has drawn none
/// in that block yet, and no operation that GroveDB commits by itself
/// stands in the block up to there.
pub const BEHIND_A_NEW_KIND_OUT_OF: u64 = 2;

/// Of this many hand-overs that a case draws inside a block, one is
/// followed by a second behind the next such operation of the block,
/// where the block has one before its commit: a transaction over two
/// hand-overs, where both make pages.
pub const TWICE_OUT_OF: u64 = 16;

/// One open in this many that a case draws is quiet
/// ([`Beside::quiet`]), where the case has readers beside its blocks.
/// A case that took the scene of a tree first touched behind an open
/// says every open quiet.
pub const QUIET_OUT_OF: u64 = 2;

/// Behind one open in this many that a case draws, a transaction is
/// begun before the block's ([`Beside::older`]), where the case has
/// readers beside its blocks.
pub const OLDER_OUT_OF: u64 = 3;

/// An operation of a block behind an open that can draw a look of the
/// readers ([`drawn_beside`]) draws one one time in this many, while
/// the block has drawn none. In a case that took the scene of a tree
/// first touched behind an open, the first such operation of a block
/// has one whatever is drawn.
pub const FIRST_LOOK_OUT_OF: u64 = 2;

/// A rollback or an abandoning of a block behind an open that a look
/// could have been drawn in draws one behind it one time in this many.
pub const LOOK_BEHIND_A_ROLLBACK_OUT_OF: u64 = 2;

/// In a case that took the scene of a tree first touched behind an
/// open, the commit of a block behind an open draws a walk of what is
/// stored one time in this many, where an operation that can draw a
/// look stands in the block since its last rollback or abandoning:
/// the last such operation says the walk ([`Beside::walks`]).
pub const WALK_BEFORE_THE_COMMIT_OUT_OF: u64 = 2;

/// The kinds of write behind which a hand-over inside a block is
/// counted, by the names of their operations ([`kind_of`]).
pub const KINDS: [&str; 6] = [
    "Write",
    "Batch",
    "PartialBatch",
    "FlagsBatch",
    "FlagsPartialBatch",
    "FlagsHandoverBatch",
];

/// The kind of `op` among [`KINDS`]: `None` for what is no direct
/// write and no batch.
pub fn kind_of(op: &Op) -> Option<usize> {
    match op {
        Op::Write(_) => Some(0),
        Op::Batch(_) => Some(1),
        Op::PartialBatch(_) => Some(2),
        Op::FlagsBatch(_) => Some(3),
        Op::FlagsPartialBatch(_) => Some(4),
        Op::FlagsHandoverBatch(_) => Some(5),
        Op::Read(_) | Op::Commit | Op::FlushPendingDrops | Op::Transaction(_) => None,
    }
}

/// How often a case does something behind its operations
/// ([`drawn_behind`]). Each rate is one time in so many, and 0 for
/// never.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rates {
    /// Of the commits: a close and an open of the candidate's
    /// database. 1 for every commit.
    pub opens: u64,
    /// Of the commits to which that draw gave no open: a hand-over of
    /// the candidate's commits.
    pub hand_overs: u64,
    /// Of the operations of an open block that can draw one: a
    /// hand-over of the candidate's commits behind the operation.
    pub inside: u64,
}

impl Rates {
    /// Whether nothing is drawn.
    pub fn none(&self) -> bool {
        *self == Rates::default()
    }
}

/// Whether an operation that GroveDB commits by itself
/// ([`Op::commits_by_itself`]) stands in the block that is open behind
/// the operation at `step`: between the commit before and that one, or
/// at that one. Whether the engines took it is the run's to see.
/// Behind a commit no block is open that holds a write.
pub fn met_beside(ops: &[Op], step: usize) -> bool {
    let block = ops[..=step].iter().rev();
    let mut block = block.take_while(|op| !matches!(op, Op::Commit));
    block.any(Op::commits_by_itself)
}

/// What a run does to the candidate's database behind one operation of
/// a case, where the candidate is one that takes it
/// ([`Side::opened_again`](super::pair::Side::opened_again)). The
/// reference is left as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Behind {
    /// Nothing.
    #[default]
    Nothing,
    /// The commits that are outstanding are handed over.
    HandOver,
    /// The database is closed and opened again in its directory.
    Opened,
    /// The commits that are outstanding are handed over, and the
    /// database is closed and opened again.
    HandedOverAndOpened,
}

impl Behind {
    /// Whether the database is closed and opened again.
    pub fn opens(self) -> bool {
        matches!(self, Behind::Opened | Behind::HandedOverAndOpened)
    }

    /// Whether the commits that are outstanding are handed over.
    pub fn hands_over(self) -> bool {
        matches!(self, Behind::HandOver | Behind::HandedOverAndOpened)
    }

    /// What is done, as a line under the operation in a stream that is
    /// written out. Nothing where nothing is done.
    pub fn said(self) -> Option<&'static str> {
        match self {
            Behind::Nothing => None,
            Behind::HandOver => Some("behind it the candidate's commits are handed over"),
            Behind::Opened => Some("behind it the candidate's database is closed and opened again"),
            Behind::HandedOverAndOpened => Some(
                "behind it the candidate's commits are handed over, and its database is closed \
                 and opened again",
            ),
        }
    }
}

/// What a run does with readers beside the candidate's open block,
/// behind one operation of a case that opens the candidate's database
/// again ([`drawn_beside`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Beside {
    /// Behind a commit that an open follows: the run does not walk
    /// what the engines store behind that open. The walk that was due
    /// there is left to the commit of the block that the open begins,
    /// to where that block is abandoned, or to the last operation of
    /// the case, and a run that ends before makes none. So the first
    /// that reads a tree in the database that was opened can be a
    /// write of the block. An open behind the last operation begins
    /// no block, and the run walks behind it where a walk is due, as
    /// behind any other.
    pub quiet: bool,
    /// Behind a commit that an open follows: a transaction is begun in
    /// the candidate's database before the block's, and is let go
    /// before the block's commit.
    pub older: bool,
    /// Readers that are not the block read what is committed and are
    /// held to the reference: one with no transaction, and the
    /// transaction that was begun before the block's where there is
    /// one.
    pub looks: bool,
    /// A run that compares what the engines store walks it behind
    /// the operation, as the block sees it, at whatever rate it walks
    /// otherwise, and before the readers look. A case that is
    /// generated says so only where it took the scene of a tree first
    /// touched behind an open, and of the last operation before a
    /// commit that can draw a look ([`drawn_beside`]).
    pub walks: bool,
}

impl Beside {
    /// What is said of the readers, as lines under the operation in a
    /// stream that is written out.
    pub fn said(self) -> Vec<&'static str> {
        let said = [
            (
                self.quiet,
                "behind that open what is stored is not walked: the walk is left to the end of \
                 the block",
            ),
            (
                self.older,
                "behind that open a transaction is begun before the block's",
            ),
            (
                self.walks,
                "behind it what is stored is walked as the block sees it",
            ),
            (
                self.looks,
                "behind it the readers beside the block read what is committed",
            ),
        ];
        let said = said.into_iter().filter(|(is, _)| *is);
        said.map(|(_, line)| line).collect()
    }
}

/// What a case of `ops` that does `behind` behind them says of the
/// readers beside its open blocks, drawn for `seed` apart from
/// everything else of the case, `behind` too: one [`Beside`] for each
/// operation, or none at all where `every` is 0 or the case opens
/// nothing.
///
/// A case says readers from a commit behind which it draws an open
/// to the next commit, or to its end where no commit follows: in the
/// block that the open begins and, where that block is abandoned, in
/// what follows it. The commit which that open follows
/// draws whether the open is quiet, one time in
/// [`QUIET_OUT_OF`], and whether a transaction is begun before the
/// block's, one time in [`OLDER_OUT_OF`]. In the block, a look is
/// drawn behind an operation that is a write or a batch ([`kind_of`])
/// and changes the transaction of the block: one time in
/// [`FIRST_LOOK_OUT_OF`] while the block has drawn none, then one time
/// in `every`. Behind a rollback or an abandoning of the block, where
/// such an operation stands in it since the last one, a look is drawn
/// one time in [`LOOK_BEHIND_A_ROLLBACK_OUT_OF`].
///
/// All this is what a case says. Whether the engines took the write
/// behind which the readers look is the run's to see. So is whether
/// the open was made: where it was not, a snapshot being open, no
/// transaction is begun before the block's and no walk is left to the
/// end of the block, and the readers look all the same.
pub fn drawn_beside(ops: &[Op], behind: &[Behind], seed: u64, every: u64) -> Vec<Beside> {
    drawn_beside_of(ops, behind, seed, every, false)
}

/// What [`drawn_beside`] draws. With `first_touched`, for a case that
/// took the scene of a tree that keeps flat records and is first
/// touched behind an open ([`Scene::FlatBehindAnOpen`]), every open of
/// the case is quiet and the first look of each of its blocks is
/// certain: what is drawn for them is drawn all the same. For such a
/// case alone one thing more is drawn, at the commit of a block
/// between an open and that commit in which an operation stands since
/// its last rollback that can draw a look: one time in
/// [`WALK_BEFORE_THE_COMMIT_OUT_OF`] the run walks what is stored
/// behind the last such operation, as the block sees it before its
/// commit ([`Beside::walks`]).
pub fn drawn_beside_of(
    ops: &[Op],
    behind: &[Behind],
    seed: u64,
    every: u64,
    first_touched: bool,
) -> Vec<Beside> {
    if every == 0 || !behind.iter().any(|behind| behind.opens()) {
        return Vec::new();
    }
    let mut rng = Rng::derive(seed, BESIDE, 0);
    let mut beside = vec![Beside::default(); ops.len()];
    // Whether an open began the open block, whether an operation that
    // can draw a look stands in it since its last rollback, and
    // whether the block has drawn a look.
    let (mut opened, mut written, mut looked) = (false, false, false);
    // The last such operation of the open block since its last
    // rollback.
    let mut last: Option<usize> = None;
    for (at, op) in ops.iter().enumerate() {
        if matches!(op, Op::Commit)
            && let Some(last) = last.take().filter(|_| first_touched)
        {
            beside[last].walks = rng.chance(1, WALK_BEFORE_THE_COMMIT_OUT_OF);
        }
        let drawn = &mut beside[at];
        if matches!(op, Op::Commit) {
            opened = behind.get(at).is_some_and(|behind| behind.opens());
            (written, looked) = (false, false);
            if opened {
                drawn.quiet = rng.chance(1, QUIET_OUT_OF) || first_touched;
                drawn.older = rng.chance(1, OLDER_OUT_OF);
            }
        } else if !opened {
            continue;
        } else if op.ends_transaction() {
            drawn.looks = written && rng.chance(1, LOOK_BEHIND_A_ROLLBACK_OUT_OF);
            (written, last) = (false, None);
        } else if kind_of(op).is_some() && !op.keeps_transaction() {
            let out_of = match looked {
                false => FIRST_LOOK_OUT_OF,
                true => every,
            };
            drawn.looks = rng.chance(1, out_of) || (first_touched && !looked);
            looked |= drawn.looks;
            (written, last) = (true, Some(at));
        }
    }
    beside
}

/// What a case of `ops` does behind each of them, drawn for `seed`
/// apart from everything else of the case: one [`Behind`] for each
/// operation.
///
/// Behind a commit, which is between two blocks, an open is drawn at
/// the rate of the opens, one in [`HANDED_OVER_OUT_OF`] of them behind
/// a hand-over; where none is drawn, a hand-over is drawn at the rate
/// of the hand-overs. Where opens are drawn at all, the commit of a
/// block that holds a write under the root key of the scene of an
/// indexed tree ([`writes_under`] with [`INDEXED_ROOT`]) gets an open
/// whatever was drawn, behind the hand-over where one was drawn.
///
/// Inside an open block a hand-over is drawn behind an operation that
/// is a write or a batch ([`kind_of`]) and changes the transaction of
/// the block, where the block has drawn none yet: one time in
/// [`BEHIND_A_COMMIT_BESIDE_OUT_OF`] where an operation that GroveDB
/// commits by itself stands in the block up to there
/// ([`met_beside`]), else one time in
/// [`BEHIND_A_NEW_KIND_OUT_OF`] where the case has drawn none behind a
/// write of that kind yet ([`KINDS`]), else at the rate of those
/// inside. Where that rate is 0, none is drawn inside a block. One in
/// [`TWICE_OUT_OF`] of those inside is followed by a second, behind the
/// next such operation of the block where there is one.
///
/// A hand-over that is drawn behind a commit counts as the one of the
/// block that follows, whose transaction begins before it is made; an
/// open that is drawn ends every transaction, and the block behind it
/// can draw one. All this is what a case says. Whether the engines
/// took a write, whether a hand-over found a commit to make, and that
/// an open is not made while a snapshot is open, is the run's to see
/// ([`DoneBehind`](super::pair::DoneBehind)).
pub fn drawn_behind(ops: &[Op], seed: u64, rates: Rates) -> Vec<Behind> {
    drawn_behind_of(ops, seed, rates, false)
}

/// What [`drawn_behind`] draws. With `first_touched`, for a case that
/// took the scene of a tree that keeps flat records and is first
/// touched behind an open ([`Scene::FlatBehindAnOpen`]), the commit of
/// a block that holds a write under the root key of that scene's tree
/// ([`flat_scene::ROOT`]) gets an open as that of a block of the scene
/// of an indexed tree does.
pub fn drawn_behind_of(ops: &[Op], seed: u64, rates: Rates, first_touched: bool) -> Vec<Behind> {
    let mut rng = Rng::derive(seed, BEHIND, 0);
    // Whether an operation that GroveDB commits by itself stands in
    // the open block, how many hand-overs were drawn since its
    // transaction began, and whether the next operation of it that can
    // draw one draws a second.
    let (mut met, mut handed, mut twice) = (false, 0, false);
    // The kinds of write that a hand-over was drawn behind.
    let mut covered = [false; KINDS.len()];
    // Whether the open block writes under the root key of a scene
    // whose blocks get an open.
    let mut of_the_scene = false;
    let mut behind = Vec::with_capacity(ops.len());
    for op in ops {
        of_the_scene |=
            writes_under(op, INDEXED_ROOT) || (first_touched && writes_under(op, flat_scene::ROOT));
        let drawn = if matches!(op, Op::Commit) {
            let opens = rates.opens > 0 && rng.chance(1, rates.opens);
            let drawn = match opens {
                true if rng.chance(1, HANDED_OVER_OUT_OF) => Behind::HandedOverAndOpened,
                true => Behind::Opened,
                false if rates.hand_overs > 0 && rng.chance(1, rates.hand_overs) => {
                    Behind::HandOver
                }
                false => Behind::Nothing,
            };
            let drawn = match (of_the_scene && rates.opens > 0, drawn) {
                (true, Behind::Nothing) => Behind::Opened,
                (true, Behind::HandOver) => Behind::HandedOverAndOpened,
                (_, drawn) => drawn,
            };
            of_the_scene = false;
            (met, handed, twice) = (false, u8::from(drawn == Behind::HandOver), false);
            drawn
        } else if op.ends_transaction() || rates.inside == 0 {
            Behind::Nothing
        } else {
            met |= op.commits_by_itself();
            let kind = kind_of(op).filter(|_| !op.keeps_transaction());
            let drawn = match (kind, handed) {
                (None, _) => false,
                (Some(_), 1) if twice => true,
                (Some(kind), 0) => {
                    let out_of = match (met, covered[kind]) {
                        (true, _) => BEHIND_A_COMMIT_BESIDE_OUT_OF,
                        (false, false) => BEHIND_A_NEW_KIND_OUT_OF,
                        (false, true) => rates.inside,
                    };
                    let drawn = rng.chance(1, out_of);
                    if drawn {
                        covered[kind] = true;
                        twice = rng.chance(1, TWICE_OUT_OF);
                    }
                    drawn
                }
                (Some(_), _) => false,
            };
            handed += u8::from(drawn);
            match drawn {
                true => Behind::HandOver,
                false => Behind::Nothing,
            }
        };
        behind.push(drawn);
    }
    behind
}

/// How cases are generated.
#[derive(Clone, Debug)]
pub struct Shape {
    /// The grove versions a case is generated for.
    pub grove_versions: Vec<&'static GroveVersion>,
    /// The most workloads one case takes its operations from.
    pub max_streams: u64,
    /// The most operations taken from one workload.
    pub max_ops_per_stream: usize,
    /// Out of this many cases, [`Shape::mutated`] are mutated.
    pub mutated_out_of: u64,
    /// See [`Shape::mutated_out_of`].
    pub mutated: u64,
    /// The most mutations of one case.
    pub max_mutations: u64,
    /// Whether a case keeps the contract of a flat drop's caller: no
    /// operation makes an element again at the path of a tree that was
    /// dropped flat before the drain of its drop
    /// ([`keeping_the_drop_contract`]). GroveDB asserts in a debug build
    /// what such a history breaks, so a debug run on a grove version with
    /// flat drops sets it; a release run does not.
    pub keeps_the_drop_contract: bool,
    /// Whether a case keeps the contract that a caller of GroveDB keeps of
    /// a put ([`Case::keeps_the_put_contract`]): on by default. A case
    /// that does not can put an element over a tree that holds elements,
    /// whose later writes the engines answer differently.
    pub keeps_the_put_contract: bool,
    /// Out of this many cases of a grove version that has a scene,
    /// [`Shape::scenes`] take one.
    pub scenes_out_of: u64,
    /// See [`Shape::scenes_out_of`]. With none, a case is the case its
    /// seed gave before there were scenes.
    pub scenes: u64,
    /// The scenes a case can take.
    pub scene_kinds: Vec<Scene>,
    /// Out of this many cases, [`Shape::scoped`] have undo scopes put
    /// into their streams.
    pub scoped_out_of: u64,
    /// See [`Shape::scoped_out_of`]. With none, a case is the case its
    /// seed gave before there were undo scopes.
    pub scoped: u64,
    /// Out of this many cases, [`Shape::flat_scenes`] take the scene of
    /// trees that keep flat records and have keyed children
    /// ([`flat_scene`]).
    pub flat_scenes_out_of: u64,
    /// See [`Shape::flat_scenes_out_of`]. None by default: a case is
    /// then the case its seed gave before there was the scene. With as
    /// many as [`Shape::flat_scenes_out_of`], every case takes it.
    pub flat_scenes: u64,
    /// Whether that scene also has the rounds of a tree whose first
    /// child is under a key that the tree writes a record of its own
    /// under ([`flat_scene::stream_with_children_under_record_keys`]).
    /// Not by default: a case that takes the scene is then the case it
    /// was. A run has them only where its candidate is the writer that
    /// keeps nothing.
    pub flat_under_record_keys: bool,
    /// The workloads a case takes its streams from, by their names
    /// ([`Workload::name`]). Where none is named it is every workload of
    /// the suite, and a case is the case its seed gave before a workload
    /// could be named. A scene is no workload, and is drawn as without
    /// it.
    pub workloads: Vec<&'static str>,
    /// How often a case does something behind its operations
    /// ([`drawn_behind`]). Never by default: a case then does nothing
    /// there ([`Case::behind`]), and is the case that the rest of its
    /// shape gives its seed.
    pub behind: Rates,
    /// The rate at which an operation behind an open that the case
    /// draws, before the next commit, draws a look of the readers
    /// beside the block, once the block has drawn one
    /// ([`drawn_beside`]). 0 for no reader: a case then says nothing of
    /// them ([`Case::beside`]), and no open of it is quiet.
    pub looks: u64,
}

impl Default for Shape {
    fn default() -> Self {
        Shape {
            grove_versions: GROVE_VERSIONS.iter().collect(),
            max_streams: 3,
            max_ops_per_stream: 1500,
            mutated_out_of: 2,
            mutated: 1,
            max_mutations: 6,
            keeps_the_drop_contract: false,
            keeps_the_put_contract: true,
            scenes_out_of: 4,
            scenes: 1,
            scene_kinds: Scene::ALL.to_vec(),
            behind: Rates::default(),
            scoped_out_of: 2,
            scoped: 1,
            flat_scenes_out_of: 4,
            flat_scenes: 0,
            flat_under_record_keys: false,
            workloads: Vec::new(),
            looks: 0,
        }
    }
}

impl Shape {
    /// The shape that generates for one grove version only, by its number.
    pub fn for_grove_version(mut self, number: u32) -> Result<Self, String> {
        self.grove_versions
            .retain(|grove_version| grove_version.protocol_version == number);
        if self.grove_versions.is_empty() {
            return Err(format!("there is no grove version {number}"));
        }
        Ok(self)
    }

    /// The shape whose cases take their streams from the workloads
    /// `names` alone ([`Workload::name`]).
    pub fn of_workloads(mut self, names: &[&str]) -> Result<Self, String> {
        let suite = Workload::suite(Features::ALL);
        self.workloads.clear();
        for name in names {
            let Some(workload) = suite.iter().find(|workload| workload.name() == *name) else {
                return Err(format!("there is no workload `{name}`"));
            };
            if !self.workloads.contains(&workload.name()) {
                self.workloads.push(workload.name());
            }
        }
        if self.workloads.is_empty() {
            return Err("no workload is named".to_string());
        }
        Ok(self)
    }

    /// The shape whose cases seldom come to a refusal by name of the
    /// writer over a store on a file: they take their streams from
    /// every workload of the suite but those that come to one often
    /// ([`OFTEN_REFUSED_ON_A_FILE`]), and none takes the scene of trees
    /// that keep flat records and have keyed children
    /// ([`flat_scene`]), which moves such trees and ends most of its
    /// cases at one.
    pub fn seldom_refused(mut self) -> Self {
        let often = |name: &str| {
            OFTEN_REFUSED_ON_A_FILE
                .iter()
                .any(|(often, _)| *often == name)
        };
        let suite = Workload::suite(Features::ALL);
        let names = suite.iter().map(|workload| workload.name());
        self.workloads = names.filter(|name| !often(name)).collect();
        self.flat_scenes = 0;
        self
    }
}

/// The places at which `op` makes an element: the path of the subtree it
/// writes in with the key, for every insert, conditional or not, and for
/// the new key of a move.
fn made(op: &Op) -> Vec<Vec<Vec<u8>>> {
    let at = |path: &Vec<Vec<u8>>, key: &[u8]| {
        let mut place = path.clone();
        place.push(key.to_vec());
        place
    };
    let mut made = Vec::new();
    if let Op::Write(
        Write::Insert { path, key, .. }
        | Write::IndexedInsert { path, key, .. }
        | Write::InsertIfNotExists { path, key, .. }
        | Write::InsertIfChanged { path, key, .. },
    ) = op
    {
        made.push(at(path, key));
    }
    for batch_op in op.batch_ops() {
        match batch_op {
            BatchOp::InsertOrReplace { path, key, .. }
            | BatchOp::InsertOnly { path, key, .. }
            | BatchOp::InsertIfNotExists { path, key, .. }
            | BatchOp::Replace { path, key, .. }
            | BatchOp::Patch { path, key, .. } => made.push(at(path, key)),
            BatchOp::Move { path, new_key, .. } => made.push(at(path, new_key)),
            BatchOp::RefreshReference { .. }
            | BatchOp::Delete { .. }
            | BatchOp::DeleteTree { .. }
            | BatchOp::DropFlat { .. }
            | BatchOp::Append { .. } => {}
        }
    }
    made
}

/// The trees `op` drops flat, by their paths.
fn dropped_flat(op: &Op) -> Vec<Vec<Vec<u8>>> {
    let at = |path: &Vec<Vec<u8>>, key: &[u8]| {
        let mut place = path.clone();
        place.push(key.to_vec());
        place
    };
    let mut dropped = Vec::new();
    if let Op::Write(Write::DropFlat { path, key }) = op {
        dropped.push(at(path, key));
    }
    for batch_op in op.batch_ops() {
        if let BatchOp::DropFlat { path, key, .. } = batch_op {
            dropped.push(at(path, key));
        }
    }
    dropped
}

/// `ops` without the operations that make an element again at the path
/// of a tree that was dropped flat before the drain of its drop: what the
/// caller of a flat drop gives its word not to do.
///
/// A path counts as dropped from the operation that lists its flat drop,
/// whether or not the drop was taken, until a drain
/// ([`Op::FlushPendingDrops`]) that follows a commit that follows the
/// drop, whether or not the block of the drop was rolled back before. An
/// operation that makes an element at such a path, an insert of any kind
/// or a move to it, alone or in a batch, is left out whole. The rule
/// leaves out more than the contract asks, and never less.
pub fn keeping_the_drop_contract(ops: Vec<Op>) -> Vec<Op> {
    // The dropped paths, each with whether a commit followed its drop.
    let mut dropped: Vec<(Vec<Vec<u8>>, bool)> = Vec::new();
    let mut kept = Vec::with_capacity(ops.len());
    for op in ops {
        let again = |place: &Vec<Vec<u8>>| dropped.iter().any(|(path, _)| path == place);
        if made(&op).iter().any(again) {
            continue;
        }
        for path in dropped_flat(&op) {
            dropped.retain(|(earlier, _)| *earlier != path);
            dropped.push((path, false));
        }
        match &op {
            Op::Commit => dropped
                .iter_mut()
                .for_each(|(_, committed)| *committed = true),
            Op::FlushPendingDrops => dropped.retain(|(_, committed)| !committed),
            _ => {}
        }
        kept.push(op);
    }
    kept
}

/// `ops`, with the flat drop of the scene of an indexed tree
/// ([`Scene::IndexedBehindOpens`]) whole or not among them. The scene
/// drops its tree flat, commits, drains the drop and only then makes a
/// tree again under the key: it keeps the word of a flat drop's caller
/// ([`keeping_the_drop_contract`]). A case that damages its stream can
/// leave one of those out or put an operation between them, and would
/// then make an element again at the path of the tree before the drain
/// of its drop. Where the operations do that, as the rule of that
/// function tells it, or where they end with the tree dropped and not
/// drained, the tree is not dropped at all: its flat drops go, and
/// with them every operation behind the first of them that makes an
/// element at the path of the tree.
fn the_scenes_drop_whole(ops: Vec<Op>) -> Vec<Op> {
    let tree = vec![INDEXED_ROOT.to_vec(), INDEXED_KEY.to_vec()];
    let drops = |op: &Op| dropped_flat(op).contains(&tree);
    let makes = |op: &Op| made(op).contains(&tree);
    // Whether the tree is dropped and not drained, with whether a
    // commit followed the drop.
    let mut dropped: Option<bool> = None;
    let mut broken = false;
    for op in &ops {
        if dropped.is_some() && makes(op) {
            broken = true;
            break;
        }
        if drops(op) {
            dropped = Some(false);
        }
        match (op, dropped) {
            (Op::Commit, Some(_)) => dropped = Some(true),
            (Op::FlushPendingDrops, Some(true)) => dropped = None,
            _ => {}
        }
    }
    if !broken && dropped.is_none() {
        return ops;
    }
    let mut behind_a_drop = false;
    ops.into_iter()
        .filter(|op| {
            let goes = drops(op) || (behind_a_drop && makes(op));
            behind_a_drop |= drops(op);
            !goes
        })
        .collect()
}

/// How the streams of a case are put together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    /// One stream after another.
    Sequential,
    /// The blocks of the streams dealt into one sequence, each stream's in
    /// their own order.
    Interleaved,
}

/// One stream a case takes operations from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The name of the workload.
    pub workload: &'static str,
    /// The seed its stream was generated from.
    pub seed: u64,
    /// How many operations were taken.
    pub ops: usize,
}

/// A change made to a case to damage it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    /// The operation at this position was removed.
    Dropped(usize),
    /// The operation at the first position was put a second time before
    /// the one at the second.
    Repeated(usize, usize),
    /// The operations at this position and the next changed places.
    Swapped(usize),
    /// This step was put before the operation at the position.
    Stepped(usize, &'static str),
    /// The read at this position was moved: from committed state into the
    /// block or the snapshot, or back.
    Retargeted(usize, &'static str),
    /// The batch at this position was edited.
    Batch(usize, &'static str),
}

impl fmt::Display for Mutation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mutation::Dropped(at) => write!(f, "operation {at} dropped"),
            Mutation::Repeated(at, to) => write!(f, "operation {at} repeated before {to}"),
            Mutation::Swapped(at) => write!(f, "operations {at} and {} swapped", at + 1),
            Mutation::Stepped(at, step) => write!(f, "{step} put before operation {at}"),
            Mutation::Retargeted(at, to) => write!(f, "the read at {at} moved to {to}"),
            Mutation::Batch(at, edit) => write!(f, "the batch at {at}: {edit}"),
        }
    }
}

/// What a seed decides before any stream is generated.
struct Plan {
    grove_version: &'static GroveVersion,
    /// The workloads, each with the seed of its stream.
    workloads: Vec<(Workload, u64)>,
    arrangement: Arrangement,
    /// How many mutations are tried. One that finds nothing to work on
    /// changes nothing.
    mutations: u64,
    /// What deals the blocks and makes the mutations.
    rng: Rng,
}

impl Plan {
    fn draw(seed: u64, shape: &Shape) -> Plan {
        let mut rng = Rng::derive(seed, CASE, 0);
        let grove_version = shape.grove_versions[rng.index(shape.grove_versions.len())];
        let mut suite = Workload::suite(Features::for_grove_version(grove_version));
        if !shape.workloads.is_empty() {
            suite.retain(|workload| shape.workloads.contains(&workload.name()));
        }
        rng.shuffle(&mut suite);
        suite.truncate(rng.between(1, shape.max_streams.max(1)) as usize);
        let workloads: Vec<(Workload, u64)> = suite
            .into_iter()
            .enumerate()
            .map(|(index, workload)| {
                let stream_seed = Rng::derive(seed, STREAM, index as u64).next_u64();
                (workload, stream_seed)
            })
            .collect();
        let arrangement = if workloads.len() > 1 && rng.chance(1, 2) {
            Arrangement::Interleaved
        } else {
            Arrangement::Sequential
        };
        let mutations = if rng.chance(shape.mutated, shape.mutated_out_of.max(1)) {
            rng.between(1, shape.max_mutations.max(1))
        } else {
            0
        };
        Plan {
            grove_version,
            workloads,
            arrangement,
            mutations,
            rng,
        }
    }
}

/// A random operation stream for one grove version.
#[derive(Clone, Debug)]
pub struct Case {
    /// The seed the case is a function of.
    pub seed: u64,
    /// The grove version every operation is applied with.
    pub grove_version: &'static GroveVersion,
    /// The operations.
    pub ops: Vec<Op>,
    /// The streams the operations were taken from.
    pub sources: Vec<Source>,
    /// How the streams were put together.
    pub arrangement: Arrangement,
    /// What was done to damage the stream, in order.
    pub mutations: Vec<Mutation>,
    /// The scene the case took, and where its stream went. It is the
    /// last of [`Case::sources`].
    pub scene: Option<(Scene, Placing)>,
    /// Where the stream of the scene of trees that keep flat records
    /// went, in a case that took it ([`flat_scene`]). Its source is the
    /// last of [`Case::sources`], after that of [`Case::scene`].
    pub flat_scene: Option<Placing>,
    /// Whether that stream has the rounds of a tree whose first child is
    /// under a key that the tree writes a record of its own under
    /// ([`Shape::flat_under_record_keys`]).
    pub flat_under_record_keys: bool,
    /// How many undo scopes were put into the stream ([`scoped`]).
    pub scopes: usize,
    /// Whether the case keeps the contract that a caller of GroveDB keeps
    /// of a put: no insert known not to replace (`InsertOnly`) at a key
    /// that holds an element, and no element put over a tree that holds
    /// elements. A stream cannot know what the engines refused before
    /// an operation, so the run asks the reference, as the grove stands
    /// in its block right before each operation
    /// ([`breaks_the_put_contract`](super::families::breaks_the_put_contract)),
    /// and leaves out of the case, on both engines, an operation that
    /// would break it ([`Tally::left_out`](super::pair::Tally::left_out)).
    /// A case that took the scene of a tree first touched behind an
    /// open is given all the same a direct insert, or a batch of puts
    /// alone, that writes at the tree which the scene writes an item
    /// over, or below it, and nowhere else
    /// ([`writes_the_first_touched_tree`](super::scenes::writes_the_first_touched_tree)).
    pub keeps_the_put_contract: bool,
    /// What a run does to the candidate's database behind each
    /// operation ([`Behind`]): one for each of [`Case::ops`], or none
    /// at all for a case that does nothing there.
    pub behind: Vec<Behind>,
    /// What the case says of the readers beside its open blocks
    /// ([`Beside`]): one for each of [`Case::ops`], or none at all for
    /// a case that has none.
    pub beside: Vec<Beside>,
}

impl Case {
    /// The case of `seed`.
    pub fn generate(seed: u64, shape: &Shape) -> Case {
        let Plan {
            grove_version,
            workloads,
            arrangement,
            mutations: tries,
            mut rng,
        } = Plan::draw(seed, shape);
        let mut sources = Vec::with_capacity(workloads.len());
        let mut streams = Vec::with_capacity(workloads.len());
        for (workload, stream_seed) in &workloads {
            let ops: Vec<Op> = workload
                .stream(*stream_seed)
                .take(shape.max_ops_per_stream)
                .collect();
            sources.push(Source {
                workload: workload.name(),
                seed: *stream_seed,
                ops: ops.len(),
            });
            streams.push(ops);
        }
        let (taken, out_of) = (shape.scenes, shape.scenes_out_of);
        let scene = Scene::draw(seed, grove_version, taken, out_of, &shape.scene_kinds);
        let (mut first, mut last) = (Vec::new(), Vec::new());
        let mut arrangement = arrangement;
        if let Some((scene, placing, scene_seed)) = scene {
            let ops = scene.stream_on(scene_seed, grove_version);
            sources.push(Source {
                workload: scene.name(),
                seed: scene_seed,
                ops: ops.len(),
            });
            match placing {
                Placing::First => first = ops,
                Placing::Last => last = ops,
                Placing::Dealt => {
                    streams.push(ops);
                    arrangement = Arrangement::Interleaved;
                }
            }
        }
        // Drawn apart from everything above, so that a case that does
        // not take the scene is the case its seed gave before there was
        // one.
        let flat = flat_scene::draw(seed, shape.flat_scenes, shape.flat_scenes_out_of);
        if let Some((placing, flat_seed)) = flat {
            let features = Features::for_grove_version(grove_version);
            let comes_last = placing == Placing::Last;
            let ops = match shape.flat_under_record_keys {
                true => flat_scene::stream_with_children_under_record_keys(
                    flat_seed, &features, comes_last,
                ),
                false => flat_scene::stream(flat_seed, &features, comes_last),
            };
            sources.push(Source {
                workload: flat_scene::NAME,
                seed: flat_seed,
                ops: ops.len(),
            });
            match placing {
                Placing::First => first.extend(ops),
                Placing::Last => last.extend(ops),
                Placing::Dealt => {
                    streams.push(ops);
                    arrangement = Arrangement::Interleaved;
                }
            }
        }
        let dealt: Vec<Op> = match arrangement {
            Arrangement::Sequential => streams.into_iter().flatten().collect(),
            Arrangement::Interleaved => interleave(streams, &mut rng),
        };
        let mut ops: Vec<Op> = first.into_iter().chain(dealt).chain(last).collect();
        ops.retain(|op| depth(op) <= MAX_DEPTH);
        let mut mutations = Vec::new();
        for _ in 0..tries {
            mutations.extend(mutate(&mut ops, &mut rng));
        }
        // Drawn apart from everything above, so that a case that takes no
        // scope is the case its seed gave before there were any.
        let mut scopes = 0;
        let mut takes_scopes = Rng::derive(seed, SCOPES, 0);
        if takes_scopes.chance(shape.scoped, shape.scoped_out_of.max(1)) {
            (ops, scopes) = scoped(ops, &mut Rng::derive(seed, SCOPES, 1));
        }
        // The scene of an indexed tree keeps the word of a flat drop's
        // caller, and a case that takes it does not break that word by
        // what it did to the stream above.
        if matches!(scene, Some((Scene::IndexedBehindOpens, ..))) {
            ops = the_scenes_drop_whole(ops);
        }
        if shape.keeps_the_drop_contract {
            ops = keeping_the_drop_contract(ops);
        }
        // Drawn apart from everything above, and of the operations as
        // they stand: a case that does nothing behind them is the case
        // its seed gave before.
        let first_touched = scene.is_some_and(|(scene, ..)| scene == Scene::FlatBehindAnOpen);
        let behind = match shape.behind.none() {
            true => Vec::new(),
            false => drawn_behind_of(&ops, seed, shape.behind, first_touched),
        };
        let beside = drawn_beside_of(&ops, &behind, seed, shape.looks, first_touched);
        Case {
            seed,
            grove_version,
            ops,
            sources,
            arrangement,
            mutations,
            scene: scene.map(|(scene, placing, _)| (scene, placing)),
            flat_scene: flat.map(|(placing, _)| placing),
            flat_under_record_keys: flat.is_some() && shape.flat_under_record_keys,
            scopes,
            keeps_the_put_contract: shape.keeps_the_put_contract,
            behind,
            beside,
        }
    }

    /// A case of operations written out, for a stream that was shrunk or is
    /// replayed. It applies every operation it is given: it keeps no
    /// contract of a put ([`Case::keeping_the_put_contract`]).
    pub fn of(seed: u64, grove_version: &'static GroveVersion, ops: Vec<Op>) -> Case {
        Case {
            seed,
            grove_version,
            ops,
            sources: Vec::new(),
            arrangement: Arrangement::Sequential,
            mutations: Vec::new(),
            scene: None,
            flat_scene: None,
            flat_under_record_keys: false,
            scopes: 0,
            keeps_the_put_contract: false,
            behind: Vec::new(),
            beside: Vec::new(),
        }
    }

    /// This case, keeping the contract of a put or not.
    pub fn keeping_the_put_contract(mut self, keeps: bool) -> Case {
        self.keeps_the_put_contract = keeps;
        self
    }

    /// This case, doing `behind` behind its operations: one for each
    /// of them, or none at all.
    pub fn doing(mut self, behind: Vec<Behind>) -> Case {
        assert!(behind.is_empty() || behind.len() == self.ops.len());
        self.behind = behind;
        self
    }

    /// What the case does behind the operation at `step`.
    pub fn behind(&self, step: usize) -> Behind {
        self.behind.get(step).copied().unwrap_or_default()
    }

    /// This case, with `beside` said of the readers beside its open
    /// blocks: one for each of its operations, or none at all.
    pub fn read_beside(mut self, beside: Vec<Beside>) -> Case {
        assert!(beside.is_empty() || beside.len() == self.ops.len());
        self.beside = beside;
        self
    }

    /// What the case says of the readers behind the operation at
    /// `step`.
    pub fn beside(&self, step: usize) -> Beside {
        self.beside.get(step).copied().unwrap_or_default()
    }

    /// This case with other operations, behind which it does nothing
    /// and has no reader: what a shrinking step tries, which then says
    /// what the case does behind them ([`Case::doing`],
    /// [`Case::read_beside`]).
    pub fn with_ops(&self, ops: Vec<Op>) -> Case {
        Case {
            seed: self.seed,
            grove_version: self.grove_version,
            ops,
            sources: self.sources.clone(),
            arrangement: self.arrangement,
            mutations: self.mutations.clone(),
            scene: self.scene,
            flat_scene: self.flat_scene,
            flat_under_record_keys: self.flat_under_record_keys,
            scopes: self.scopes,
            keeps_the_put_contract: self.keeps_the_put_contract,
            behind: Vec::new(),
            beside: Vec::new(),
        }
    }

    /// The digest of the operations: two cases with one digest are one
    /// stream.
    pub fn digest(&self) -> String {
        StreamDigest::of(&self.ops).hex()
    }

    /// The deepest subtree the case writes into or creates.
    pub fn depth(&self) -> usize {
        self.ops.iter().map(depth).max().unwrap_or(0)
    }

    /// How the case was put together, one line for each fact.
    pub fn recipe(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "seed {:#x}, grove version {}, {} operations, stream {}",
            self.seed,
            self.grove_version.protocol_version,
            self.ops.len(),
            self.digest()
        )];
        for source in &self.sources {
            lines.push(format!(
                "workload {} with seed {:#x}: {} operations",
                source.workload, source.seed, source.ops
            ));
        }
        let scenes = usize::from(self.scene.is_some()) + usize::from(self.flat_scene.is_some());
        let workloads = self.sources.len() - scenes;
        let dealt = matches!(self.scene, Some((_, Placing::Dealt)))
            || self.flat_scene == Some(Placing::Dealt);
        if workloads > 1 || dealt {
            lines.push(
                match self.arrangement {
                    Arrangement::Sequential => "the streams follow one another",
                    Arrangement::Interleaved => "the blocks of the streams are interleaved",
                }
                .to_string(),
            );
        }
        match self.scene {
            Some((scene, Placing::First)) => {
                lines.push(format!("the stream of {} comes first", scene.name()));
            }
            Some((scene, Placing::Last)) => {
                lines.push(format!("the stream of {} comes last", scene.name()));
            }
            Some((_, Placing::Dealt)) | None => {}
        }
        match self.flat_scene {
            Some(Placing::First) => {
                lines.push(format!("the stream of {} comes first", flat_scene::NAME));
            }
            Some(Placing::Last) => {
                lines.push(format!("the stream of {} comes last", flat_scene::NAME));
            }
            Some(Placing::Dealt) | None => {}
        }
        if self.flat_under_record_keys {
            lines.push(format!(
                "the stream of {} has trees with a child under a key of a record of theirs",
                flat_scene::NAME
            ));
        }
        lines.extend(self.mutations.iter().map(Mutation::to_string));
        if self.scopes > 0 {
            lines.push(format!("{} undo scopes put into the stream", self.scopes));
        }
        if !self.behind.is_empty() {
            let at = |wanted: fn(Behind, &Op) -> bool| {
                let both = self.behind.iter().zip(&self.ops);
                both.filter(|(behind, op)| wanted(**behind, op)).count()
            };
            let inside =
                |behind: &Behind, op: &Op| *behind == Behind::HandOver && !matches!(op, Op::Commit);
            let met = (0..self.ops.len())
                .filter(|at| inside(&self.behind[*at], &self.ops[*at]))
                .filter(|at| met_beside(&self.ops, *at))
                .count();
            lines.push(format!(
                "the case says an open of the candidate's database behind {} operations, \
                 behind {} of them with a hand-over before it; a hand-over behind {} commits \
                 more and behind {} writes inside an open block, {met} of them in a block with \
                 an operation up to there that GroveDB commits by itself",
                at(|behind, _| behind.opens()),
                at(|behind, _| behind == Behind::HandedOverAndOpened),
                at(|behind, op| behind == Behind::HandOver && matches!(op, Op::Commit)),
                at(|behind, op| behind == Behind::HandOver && !matches!(op, Op::Commit)),
            ));
        }
        if !self.beside.is_empty() {
            let at = |wanted: fn(&Beside) -> bool| {
                self.beside.iter().filter(|beside| wanted(beside)).count()
            };
            lines.push(format!(
                "the case says of the readers beside its blocks: {} of its opens quiet, a \
                 transaction begun before the block's behind {} opens, and a look behind {} \
                 operations",
                at(|beside| beside.quiet),
                at(|beside| beside.older),
                at(|beside| beside.looks),
            ));
        }
        lines
    }
}

/// The length of the path of the deepest subtree `op` writes into or could
/// create, or reads from: a write at a path can put a tree there, one level
/// further down.
///
/// For a read it is an upper bound and not the length itself. A read names
/// its paths in a query of GroveDB's whole grammar, and its encoding gives
/// every segment of every path at least the four bytes of a length. So a
/// read has at most a quarter as many segments as its encoding has bytes,
/// in all its paths together.
fn depth(op: &Op) -> usize {
    let below = |path: &Path| path.len() + 1;
    match op {
        Op::Write(write) => write_path(write).map_or(0, below),
        Op::Batch(_)
        | Op::PartialBatch(_)
        | Op::FlagsBatch(_)
        | Op::FlagsPartialBatch(_)
        | Op::FlagsHandoverBatch(_) => op.batch_ops().map(|op| below(op.path())).max().unwrap_or(0),
        Op::Read(_)
        | Op::Transaction(TransactionOp::SnapshotRead(_) | TransactionOp::BlockRead(_)) => {
            let mut encoded = Vec::new();
            op.encode(&mut encoded);
            encoded.len() / 4
        }
        Op::Commit
        | Op::FlushPendingDrops
        | Op::Transaction(
            TransactionOp::Rollback
            | TransactionOp::Abandon
            | TransactionOp::SetSavepoint
            | TransactionOp::RollbackToSavepoint
            | TransactionOp::OpenSnapshot
            | TransactionOp::CloseSnapshot
            | TransactionOp::BeginUndoScope
            | TransactionOp::FinishUndoScope
            | TransactionOp::RollbackUndoScope,
        ) => 0,
    }
}

/// The subtree a direct write works in. None for a record of the auxiliary
/// keyspace, which is in no tree.
fn write_path(write: &Write) -> Option<&Path> {
    match write {
        Write::Insert { path, .. }
        | Write::Delete { path, .. }
        | Write::ClearSubtree { path }
        | Write::Append { path, .. }
        | Write::DropFlat { path, .. }
        | Write::InsertIfNotExists { path, .. }
        | Write::InsertIfChanged { path, .. }
        | Write::DeleteIfEmptyTree { path, .. }
        | Write::DeleteUpTree { path, .. }
        | Write::DeleteBuilt { path, .. }
        | Write::IndexedInsert { path, .. }
        | Write::IndexedDelete { path, .. }
        | Write::ReconcileIndexed { path }
        | Write::CommitmentInsert { path, .. }
        | Write::SectionalDelete { path, .. }
        | Write::SectionalDeleteUpTree { path, .. }
        | Write::ConvertToBigSumTree { path, .. }
        | Write::LoadSubtree { path, .. } => Some(path),
        Write::PutAux { .. } | Write::DeleteAux { .. } => None,
    }
}

/// Deals the blocks of `streams` into one sequence. A block ends with the
/// operation that ends its transaction, so a stream commits, rolls back or
/// drops what it wrote itself. Only what follows the last such operation of
/// a stream is left to the transaction of whichever block is dealt next.
fn interleave(streams: Vec<Vec<Op>>, rng: &mut Rng) -> Vec<Op> {
    let mut blocks: Vec<std::collections::VecDeque<Vec<Op>>> = streams
        .into_iter()
        .map(|ops| {
            let mut blocks = std::collections::VecDeque::new();
            let mut block = Vec::new();
            for op in ops {
                let ends = op.ends_transaction();
                block.push(op);
                if ends {
                    blocks.push_back(std::mem::take(&mut block));
                }
            }
            if !block.is_empty() {
                blocks.push_back(block);
            }
            blocks
        })
        .collect();
    let mut ops = Vec::new();
    loop {
        blocks.retain(|blocks| !blocks.is_empty());
        if blocks.is_empty() {
            return ops;
        }
        let left: usize = blocks.iter().map(|blocks| blocks.len()).sum();
        let mut pick = rng.index(left);
        for stream in &mut blocks {
            if pick < stream.len() {
                ops.extend(stream.pop_front().expect("the stream has a block left"));
                break;
            }
            pick -= stream.len();
        }
    }
}

/// A step by its name in a report, and how it is made.
type Step = (&'static str, fn() -> Op);

/// The steps a mutation puts where no generator would.
const STEPS: [Step; 8] = [
    ("a commit", || Op::Commit),
    ("a rollback", || Op::Transaction(TransactionOp::Rollback)),
    ("an abandoned transaction", || {
        Op::Transaction(TransactionOp::Abandon)
    }),
    ("a savepoint", || {
        Op::Transaction(TransactionOp::SetSavepoint)
    }),
    ("a rollback to a savepoint", || {
        Op::Transaction(TransactionOp::RollbackToSavepoint)
    }),
    ("an opened snapshot", || {
        Op::Transaction(TransactionOp::OpenSnapshot)
    }),
    ("a closed snapshot", || {
        Op::Transaction(TransactionOp::CloseSnapshot)
    }),
    ("a flush of pending drops", || Op::FlushPendingDrops),
];

/// Makes one random change to `ops`. None when the change it drew has
/// nothing to work on.
fn mutate(ops: &mut Vec<Op>, rng: &mut Rng) -> Option<Mutation> {
    if ops.is_empty() {
        return None;
    }
    let at = rng.index(ops.len());
    match rng.below(6) {
        0 => {
            ops.remove(at);
            Some(Mutation::Dropped(at))
        }
        1 => {
            let to = rng.between(at as u64 + 1, ops.len() as u64) as usize;
            ops.insert(to, ops[at].clone());
            Some(Mutation::Repeated(at, to))
        }
        2 => {
            if at + 1 == ops.len() {
                return None;
            }
            ops.swap(at, at + 1);
            Some(Mutation::Swapped(at))
        }
        3 => {
            let (name, step) = STEPS[rng.index(STEPS.len())];
            ops.insert(at, step());
            Some(Mutation::Stepped(at, name))
        }
        4 => {
            let (at, read, committed) = from(at, ops.len()).find_map(|at| {
                read_of(&ops[at]).map(|(read, committed)| (at, read.clone(), committed))
            })?;
            let (op, to) = if !committed {
                (Op::Read(read), "committed state")
            } else if rng.chance(1, 2) {
                (Op::Transaction(TransactionOp::BlockRead(read)), "the block")
            } else {
                (
                    Op::Transaction(TransactionOp::SnapshotRead(read)),
                    "the snapshot",
                )
            };
            ops[at] = op;
            Some(Mutation::Retargeted(at, to))
        }
        _ => {
            let at = from(at, ops.len())
                .find(|at| batch_of(&mut ops[*at]).is_some_and(|batch| !batch.is_empty()))?;
            let batch = batch_of(&mut ops[at])?;
            let op = rng.index(batch.len());
            let edit = match rng.below(3) {
                0 => {
                    batch.remove(op);
                    "an operation dropped"
                }
                1 => {
                    let copy = batch[op].clone();
                    batch.push(copy);
                    "an operation repeated"
                }
                _ => {
                    batch.reverse();
                    "its operations reversed"
                }
            };
            Some(Mutation::Batch(at, edit))
        }
    }
}

/// Every position of a sequence of `len`, starting at `at` and wrapping.
fn from(at: usize, len: usize) -> impl Iterator<Item = usize> {
    (at..len).chain(0..at)
}

/// The read of an operation that is one, and whether it reads committed
/// state.
fn read_of(op: &Op) -> Option<(&crate::workload::Read, bool)> {
    match op {
        Op::Read(read) => Some((read, true)),
        Op::Transaction(TransactionOp::BlockRead(read) | TransactionOp::SnapshotRead(read)) => {
            Some((read, false))
        }
        _ => None,
    }
}

/// The lists of operations a batch is made of: one, or the two segments of
/// a batch applied in two. None for an operation that is no batch.
pub(super) fn batch_segments(op: &mut Op) -> Vec<&mut Vec<BatchOp>> {
    match op {
        Op::Batch(ops) | Op::FlagsBatch(ops) => vec![ops],
        Op::PartialBatch(batch) | Op::FlagsPartialBatch(batch) => {
            vec![&mut batch.ops, &mut batch.add_on]
        }
        Op::FlagsHandoverBatch(batch) => vec![&mut batch.ops],
        Op::Write(_) | Op::Read(_) | Op::Commit | Op::FlushPendingDrops | Op::Transaction(_) => {
            Vec::new()
        }
    }
}

/// The operations of an operation that is a batch: those of its first
/// segment for a batch applied in two.
fn batch_of(op: &mut Op) -> Option<&mut Vec<BatchOp>> {
    batch_segments(op).into_iter().next()
}

#[cfg(test)]
mod tests {
    use grovedb::Element;

    use super::*;
    use crate::workload::{Coverage, Operation, Read};

    fn insert(path: Path) -> Op {
        Op::Write(Write::Insert {
            path,
            key: b"key".to_vec(),
            element: Element::new_item(vec![1]),
        })
    }

    #[test]
    fn a_case_is_a_function_of_its_seed() {
        let shape = Shape::default();
        let case = Case::generate(7, &shape);
        let again = Case::generate(7, &shape);
        assert_eq!(case.ops, again.ops);
        assert_eq!(case.sources, again.sources);
        assert_eq!(case.mutations, again.mutations);
        assert_eq!(case.digest(), again.digest());
        assert!(!case.ops.is_empty());
        let other = Case::generate(8, &shape);
        assert_ne!(case.digest(), other.digest());
    }

    /// A shape that puts no undo scope into a case gives the case its
    /// seed gave before there were any, and the default shape puts them
    /// into about half its cases.
    #[test]
    fn a_shape_with_no_undo_scopes_gives_the_cases_as_they_were() {
        let (with, without) = (
            Shape::default(),
            Shape {
                scoped: 0,
                ..Shape::default()
            },
        );
        let begun = |case: &Case| {
            let begin = Op::Transaction(TransactionOp::BeginUndoScope);
            case.ops.iter().filter(|op| **op == begin).count()
        };
        let mut scoped = 0;
        for seed in 0..40 {
            let (case, plain) = (Case::generate(seed, &with), Case::generate(seed, &without));
            assert_eq!((plain.scopes, begun(&plain)), (0, 0), "seed {seed}");
            assert_eq!(case.mutations, plain.mutations, "seed {seed}");
            assert_eq!(case.sources, plain.sources, "seed {seed}");
            assert_eq!(begun(&case), case.scopes, "seed {seed}");
            let says = |case: &Case| {
                let recipe = case.recipe();
                recipe.iter().any(|line| line.contains("undo scopes"))
            };
            assert_eq!(says(&case), case.scopes > 0, "seed {seed}");
            assert!(!says(&plain));
            match case.scopes {
                0 => assert_eq!(case.digest(), plain.digest(), "seed {seed}"),
                _ => {
                    scoped += 1;
                    assert_ne!(case.digest(), plain.digest(), "seed {seed}");
                    assert!(case.ops.len() > plain.ops.len());
                }
            }
        }
        assert!(
            (10..=30).contains(&scoped),
            "{scoped} of 40 cases have scopes"
        );
    }

    /// No case holds an undo scope open across an operation that commits
    /// beside the block: a conversion in a transaction of its own, or a
    /// flush of the pending drops. The storage of the RocksDB engine asks
    /// of a caller of undo scopes that its transaction be the one writer,
    /// and with a scope open its transaction can answer a root hash from
    /// before a commit beside it (`docs/lignindb/engine.md`, "Undo
    /// scopes"), so the engines can answer such a stream differently,
    /// each as it should.
    ///
    /// The case of the seed that is named is the one in which it was met.
    /// Its scopes are put in here by the same draws with the rule taken
    /// out: that stream holds a scope open across a conversion in a
    /// transaction of its own. The case is that stream up to there, then
    /// the close of every scope that was open, then the conversion.
    #[test]
    fn no_case_holds_a_scope_open_across_a_commit_beside_the_block() {
        use crate::workload::scopes::{commits_beside_an_open_scope, scoped_with, Rule};

        let none: [usize; 0] = [];
        let (mut commits, mut scoped_cases) = (0, 0);
        for seed in 0..120 {
            let case = Case::generate(seed, &Shape::default());
            assert_eq!(commits_beside_an_open_scope(&case.ops), none, "seed {seed}");
            let beside = |op: &&Op| op.commits_beside_the_block();
            commits += case.ops.iter().filter(beside).count();
            scoped_cases += usize::from(case.scopes > 0);
        }
        assert!(commits > 150, "{commits} operations commit beside a block");
        assert!(scoped_cases > 30, "{scoped_cases} cases have scopes");

        let seed = 0x8656_1c0c_9d9c_8c59;
        let shape = Shape::default()
            .for_grove_version(5)
            .expect("a grove version");
        let case = Case::generate(seed, &shape);
        assert!(case.scopes > 0);
        assert_eq!(commits_beside_an_open_scope(&case.ops), none);
        // The stream with no scopes, and the scopes of the case's own
        // draws with the rule and without it.
        let unscoped = Shape { scoped: 0, ..shape };
        let plain = Case::generate(seed, &unscoped).ops;
        let draws = || Rng::derive(seed, SCOPES, 1);
        assert!(scoped(plain.clone(), &mut draws()).0 == case.ops);
        let (without, _) = scoped_with(plain, &mut draws(), Some(Rule::Closed));
        let held = commits_beside_an_open_scope(&without);
        let first = *held.first().expect("a scope is open there with no rule");
        assert!(without[first].commits_by_itself(), "{:?}", without[first]);
        // The case is that stream up to there, then the close of every
        // scope that was open, then the conversion.
        assert!(
            without[..first] == case.ops[..first],
            "the streams part before {first}"
        );
        let is_close = |op: &&Op| {
            matches!(
                op,
                Op::Transaction(TransactionOp::FinishUndoScope | TransactionOp::RollbackUndoScope)
            )
        };
        let closes = case.ops[first..].iter().take_while(is_close).count();
        assert!(closes > 0, "no scope is closed at {first}");
        assert!(case.ops[first + closes] == without[first]);
    }

    /// No case rolls an undo scope back before an operation that commits
    /// beside the block, in the transaction of that operation. The
    /// storage of the RocksDB engine undoes a scope by writes that stay
    /// in its transaction, and with them the transaction can answer a
    /// root hash from before a commit beside it (`docs/lignindb/engine.md`,
    /// "Undo scopes"), so the engines can answer such a stream
    /// differently, each as it should.
    ///
    /// The case of the seed that is named had one, and its stream as it
    /// was made then is made here: the case with no scopes, and the
    /// scopes put in by the same draws with the rule taken out. It rolls
    /// a scope back before a conversion in a transaction of its own, in
    /// the transaction of that conversion, and holds no scope open
    /// there. The case is that stream up to a rollback of it, which the
    /// case finishes.
    #[test]
    fn no_case_rolls_a_scope_back_before_a_commit_beside_the_block() {
        use crate::workload::scopes::{
            commits_behind_a_rolled_back_scope, commits_beside_an_open_scope, scoped_with, Rule,
        };

        let none: [usize; 0] = [];
        let rewind = Op::Transaction(TransactionOp::RollbackUndoScope);
        let (mut commits, mut rolled_back) = (0, 0);
        for seed in 0..120 {
            let case = Case::generate(seed, &Shape::default());
            assert_eq!(
                commits_behind_a_rolled_back_scope(&case.ops),
                none,
                "seed {seed}"
            );
            let beside = |op: &&Op| op.commits_beside_the_block();
            commits += case.ops.iter().filter(beside).count();
            rolled_back += case.ops.iter().filter(|op| **op == rewind).count();
        }
        assert!(commits > 150, "{commits} operations commit beside a block");
        assert!(rolled_back > 1_000, "{rolled_back} scopes are rolled back");

        let seed = 0xe6f0_5fb1_78fd_d989;
        let shape = Shape::default()
            .for_grove_version(5)
            .expect("a grove version");
        let case = Case::generate(seed, &shape);
        assert!(case.scopes > 0);
        assert_eq!(commits_behind_a_rolled_back_scope(&case.ops), none);
        assert_eq!(commits_beside_an_open_scope(&case.ops), none);
        // The stream with no scopes, and the scopes of the case's own
        // draws with the rule and without it.
        let unscoped = Shape { scoped: 0, ..shape };
        let plain = Case::generate(seed, &unscoped).ops;
        let draws = || Rng::derive(seed, SCOPES, 1);
        assert!(scoped(plain.clone(), &mut draws()).0 == case.ops);
        let (without, _) = scoped_with(plain, &mut draws(), Some(Rule::Finished));
        assert_eq!(commits_beside_an_open_scope(&without), none);
        let behind = commits_behind_a_rolled_back_scope(&without);
        assert!(
            behind.iter().any(|at| without[*at].commits_by_itself()),
            "no conversion in a transaction of its own stands behind a rolled back scope"
        );
        // The case is that stream up to a rollback, which it finishes:
        // the first that such an operation stands behind.
        let part = (without.iter().zip(&case.ops))
            .position(|(without, with)| without != with)
            .expect("the streams part");
        assert!(without[part] == rewind);
        assert!(case.ops[part] == Op::Transaction(TransactionOp::FinishUndoScope));
        let first = behind[0];
        assert!(part < first, "{part} {first}");
        assert!(
            !without[part..first].iter().any(Op::ends_transaction),
            "a transaction ends between {part} and {first}"
        );
    }

    /// The streams of three seeds, pinned: the same seed gives the same case
    /// on another machine and after a dependency changed. The third has
    /// three streams, interleaved, and five mutations. They are pinned as
    /// their workloads and their mutations give them, with no undo scope
    /// put in.
    #[test]
    fn the_cases_of_three_seeds_are_pinned() {
        let shape = Shape {
            scoped: 0,
            ..Shape::default()
        };
        let pinned = [
            (
                1u64,
                1u32,
                1855usize,
                "a56907dc731bf1c8b8cb70ebb76ff9e7b3af3b15aac0b37f5fe52d2d9753d5e9",
            ),
            (
                0x4c49_474e_494e,
                3,
                380,
                "2126dd306b5141c9f2f0022c1904b200f9fcd81d41743fb355c00f4d05a99068",
            ),
            (
                0x16,
                1,
                1400,
                "acb4184c2d0558c605b2d0f37370677ba9069b6deeb4445bf1a123cd43ec9eb2",
            ),
        ];
        for (seed, grove_version, ops, digest) in pinned {
            let case = Case::generate(seed, &shape);
            println!("{}", case.recipe().join("\n"));
            assert_eq!(case.grove_version.protocol_version, grove_version);
            assert_eq!(case.ops.len(), ops);
            assert_eq!(case.digest(), digest);
        }
        let mutated = Case::generate(0x16, &shape);
        assert_eq!(mutated.sources.len(), 3);
        assert_eq!(mutated.arrangement, Arrangement::Interleaved);
        assert_eq!(
            mutated.mutations,
            [
                Mutation::Batch(1326, "its operations reversed"),
                Mutation::Swapped(244),
                Mutation::Batch(807, "an operation dropped"),
                Mutation::Dropped(1080),
                Mutation::Retargeted(290, "the snapshot"),
            ]
        );
    }

    /// What a seed draws, over many seeds: every workload of every grove
    /// version, alone and with others, in both arrangements, mutated and
    /// not.
    #[test]
    fn the_seeds_draw_every_workload_of_every_grove_version() {
        let shape = Shape::default();
        let mut drawn = std::collections::BTreeSet::new();
        let (mut interleaved, mut sequential, mut mutated, mut plain) = (0, 0, 0, 0);
        let mut streams = [0; 4];
        const SEEDS: u64 = 4000;
        for seed in 0..SEEDS {
            let plan = Plan::draw(seed, &shape);
            streams[plan.workloads.len()] += 1;
            for (workload, _) in &plan.workloads {
                drawn.insert((plan.grove_version.protocol_version, workload.name()));
            }
            match plan.arrangement {
                Arrangement::Interleaved => {
                    assert!(plan.workloads.len() > 1);
                    interleaved += 1;
                }
                Arrangement::Sequential => sequential += 1,
            }
            assert!(plan.mutations <= shape.max_mutations);
            if plan.mutations == 0 {
                plain += 1;
            } else {
                mutated += 1;
            }
        }
        let every: std::collections::BTreeSet<(u32, &str)> = GROVE_VERSIONS
            .iter()
            .flat_map(|grove_version| {
                Workload::suite(Features::for_grove_version(grove_version))
                    .into_iter()
                    .map(|workload| (grove_version.protocol_version, workload.name()))
            })
            .collect();
        assert!(every.len() > 150);
        assert_eq!(drawn, every);
        assert_eq!(streams[0], 0);
        for count in &streams[1..] {
            assert!((1100..1600).contains(count), "{streams:?}");
        }
        // A third of the cases has one stream and cannot be interleaved.
        assert!((1100..1600).contains(&interleaved), "{interleaved}");
        assert_eq!(interleaved + sequential, SEEDS);
        assert!((1800..2200).contains(&mutated), "{mutated}");
        assert_eq!(mutated + plain, SEEDS);
    }

    /// The flat drop of the scene of an indexed tree, with its commit
    /// and its drain, is in a stream whole or not at all.
    #[test]
    fn the_flat_drop_of_the_scene_of_an_indexed_tree_is_whole_or_not_there() {
        let tree = vec![INDEXED_ROOT.to_vec(), INDEXED_KEY.to_vec()];
        let drops = |op: &Op| dropped_flat(op).contains(&tree);
        let makes = |op: &Op| made(op).contains(&tree);
        let made_at = |ops: &[Op]| ops.iter().filter(|op| makes(op)).count();
        let scene = Scene::IndexedBehindOpens.stream_on(3, GroveVersion::latest());
        let drop = scene.iter().position(drops).expect("a flat drop");
        let drain = scene.iter().position(|op| *op == Op::FlushPendingDrops);
        let drain = drain.expect("a drain");
        assert_eq!(scene[drop + 1], Op::Commit);
        assert!(drop + 1 < drain && makes(&scene[drain + 1]));
        // The stream of the scene as it is: nothing goes.
        assert_eq!(the_scenes_drop_whole(scene.clone()), scene);
        // Without its drain, without the commit between, and with the
        // tree made again before the drain: the drop goes, and the
        // tree that was made again behind it. With nothing behind the
        // drop but its commit, the drop goes as well.
        let mut undrained = scene.clone();
        undrained.remove(drain);
        let mut uncommitted = scene.clone();
        uncommitted.remove(drop + 1);
        let mut early = scene.clone();
        early.insert(drop + 1, scene[drain + 1].clone());
        let stranded = scene[..drop + 2].to_vec();
        assert_eq!(keeping_the_drop_contract(stranded.clone()), stranded);
        for damaged in [&undrained, &uncommitted, &early] {
            assert_ne!(keeping_the_drop_contract(damaged.clone()), *damaged);
        }
        for (damaged, gone) in [(undrained, 2), (uncommitted, 2), (early, 3), (stranded, 1)] {
            let whole = the_scenes_drop_whole(damaged.clone());
            assert_eq!(whole.len(), damaged.len() - gone);
            assert!(!whole.iter().any(drops));
            // Nothing behind where the drop was makes the tree.
            assert_eq!(made_at(&whole[drop..]), 0);
            assert_eq!(made_at(&whole[..drop]), made_at(&scene[..drop]));
            // What is left breaks no word of a flat drop's caller.
            assert_eq!(keeping_the_drop_contract(whole.clone()), whole);
            assert_eq!(the_scenes_drop_whole(whole.clone()), whole);
        }
        // The cases that take the scene and damage their streams: none
        // makes the tree again before the drain of its drop.
        let shape = Shape {
            grove_versions: vec![GroveVersion::latest()],
            max_ops_per_stream: 6,
            mutated: 1,
            mutated_out_of: 1,
            scenes: 1,
            scenes_out_of: 1,
            scene_kinds: vec![Scene::IndexedBehindOpens],
            ..Shape::default()
        };
        let (mut dropped, mut undropped) = (0, 0);
        for seed in 0..400 {
            let case = Case::generate(seed, &shape);
            assert_eq!(
                case.scene.map(|(scene, _)| scene),
                Some(Scene::IndexedBehindOpens)
            );
            let kept = keeping_the_drop_contract(case.ops.clone());
            assert_eq!(made_at(&kept), made_at(&case.ops), "seed {seed}");
            assert_eq!(
                the_scenes_drop_whole(case.ops.clone()),
                case.ops,
                "seed {seed}"
            );
            match case.ops.iter().any(drops) {
                true => dropped += 1,
                false => undropped += 1,
            }
        }
        assert!(dropped > 0 && undropped > 0, "{dropped} and {undropped}");
    }

    /// A case takes the stream of a scene by its seed, as its last
    /// source, and a shape with no scenes gives every seed the case it
    /// gave before there were scenes: the same stream where the seed
    /// draws no scene, and one with no scene where it draws one.
    #[test]
    fn a_shape_with_no_scenes_gives_the_cases_of_the_workloads_alone() {
        let with = Shape {
            max_ops_per_stream: 40,
            scoped: 0,
            ..Shape::default()
        };
        let without = Shape {
            scenes: 0,
            ..with.clone()
        };
        let mut placings = std::collections::BTreeSet::new();
        for seed in 0..200 {
            let (taken, plain) = (Case::generate(seed, &with), Case::generate(seed, &without));
            assert_eq!(plain.scene, None);
            let Some((scene, placing)) = taken.scene else {
                assert_eq!(taken.digest(), plain.digest(), "seed {seed}");
                continue;
            };
            assert!(scene.is_for(taken.grove_version), "seed {seed}");
            placings.insert(format!("{placing:?}"));
            let last = taken.sources.last().expect("the scene's source");
            assert_eq!(last.workload, scene.name());
            assert_eq!(taken.sources.len(), plain.sources.len() + 1);
            assert_eq!(taken.sources[..plain.sources.len()], plain.sources[..]);
            let said = taken.recipe().join("\n");
            assert!(said.contains(scene.name()), "{said}");
            // Unmutated, the stream of a scene that comes first or last
            // is where the recipe says it is.
            if !taken.mutations.is_empty() {
                continue;
            }
            let stream = scene.stream(last.seed);
            match placing {
                Placing::First => assert_eq!(taken.ops[..stream.len()], stream[..]),
                Placing::Last => {
                    assert_eq!(taken.ops[taken.ops.len() - stream.len()..], stream[..]);
                }
                Placing::Dealt => assert_eq!(taken.arrangement, Arrangement::Interleaved),
            }
        }
        assert_eq!(placings.len(), 3, "{placings:?}");
    }

    /// The cases of the latest grove version in which each workload of the
    /// suite turns up first hold, between them, everything the generators
    /// produce, and every kind of mutation.
    #[test]
    fn the_cases_hold_everything_the_generators_produce() {
        let shape = Shape::default();
        let latest = GroveVersion::latest().protocol_version;
        let mut missing: std::collections::BTreeSet<&str> =
            Workload::suite(Features::for_grove_version(GroveVersion::latest()))
                .iter()
                .map(Workload::name)
                .collect();
        let mut ops = Vec::new();
        let mut mutations = std::collections::HashSet::new();
        let mut cases = 0;
        for seed in 0.. {
            if missing.is_empty() {
                break;
            }
            let plan = Plan::draw(seed, &shape);
            let names: Vec<&str> = plan.workloads.iter().map(|(w, _)| w.name()).collect();
            if plan.grove_version.protocol_version != latest
                || !names.iter().any(|name| missing.contains(name))
            {
                continue;
            }
            let case = Case::generate(seed, &shape);
            assert_eq!(case.grove_version.protocol_version, latest);
            // The stream of a scene is the last source, after those of
            // the workloads, and its blocks may be dealt among theirs.
            let of_workloads = case.sources.len() - usize::from(case.scene.is_some());
            assert_eq!(
                (case.sources[..of_workloads].iter())
                    .map(|s| s.workload)
                    .collect::<Vec<_>>(),
                names
            );
            match case.scene {
                Some((scene, placing)) => {
                    assert_eq!(case.sources[of_workloads].workload, scene.name());
                    let dealt = placing == Placing::Dealt;
                    assert!(dealt || case.arrangement == plan.arrangement);
                    assert!(!dealt || case.arrangement == Arrangement::Interleaved);
                }
                None => assert_eq!(case.arrangement, plan.arrangement),
            }
            assert!(case.mutations.len() as u64 <= plan.mutations);
            assert!(case.depth() <= MAX_DEPTH);
            for name in names {
                missing.remove(name);
            }
            for mutation in &case.mutations {
                mutations.insert(std::mem::discriminant(mutation));
            }
            ops.extend(case.ops);
            cases += 1;
        }
        assert!(cases <= 31, "{cases} cases");
        assert_eq!(mutations.len(), 6, "every kind of mutation was made");
        let coverage = Coverage::of(&ops);
        assert_eq!(coverage.missing_elements(), Vec::<&str>::new());
        assert_eq!(coverage.missing_tree_types(), Vec::<&str>::new());
        assert_eq!(coverage.missing_operations(), Vec::<Operation>::new());
    }

    /// How deep the generators go, at their default sizes, on every grove
    /// version: the bound cuts nothing out of what they produce today, and
    /// a read that were dropped for its size would be noticed here.
    #[test]
    fn the_generators_stay_far_below_the_deepest_subtree_allowed() {
        let (mut deepest_write, mut longest_read) = (0, 0);
        for grove_version in GROVE_VERSIONS.iter() {
            for workload in Workload::suite(Features::for_grove_version(grove_version)) {
                for op in workload.stream(1) {
                    let reads = matches!(
                        op,
                        Op::Read(_)
                            | Op::Transaction(
                                TransactionOp::SnapshotRead(_) | TransactionOp::BlockRead(_)
                            )
                    );
                    if reads {
                        longest_read = longest_read.max(depth(&op));
                    } else {
                        deepest_write = deepest_write.max(depth(&op));
                    }
                }
            }
        }
        println!("deepest write {deepest_write}, longest read {longest_read}");
        assert!((8..200).contains(&deepest_write), "{deepest_write}");
        assert!(longest_read < MAX_DEPTH / 8, "{longest_read}");
    }

    #[test]
    fn a_shape_can_name_one_grove_version() {
        let shape = Shape::default().for_grove_version(2).expect("version 2");
        for seed in 0..8 {
            assert_eq!(
                Case::generate(seed, &shape).grove_version.protocol_version,
                2
            );
        }
        let refused = Shape::default().for_grove_version(99).unwrap_err();
        assert_eq!(refused, "there is no grove version 99");
    }

    #[test]
    fn a_shape_can_name_the_workloads_of_its_cases() {
        let named = ["indexed-writes", "wide-ranks"];
        let small = Shape {
            max_ops_per_stream: 40,
            ..Shape::default()
        };
        let shape = small.clone().of_workloads(&named).expect("two workloads");
        let mut taken = std::collections::BTreeSet::new();
        for seed in 0..64 {
            let case = Case::generate(seed, &shape);
            let scenes = usize::from(case.scene.is_some()) + usize::from(case.flat_scene.is_some());
            let of_workloads = &case.sources[..case.sources.len() - scenes];
            assert!(!of_workloads.is_empty(), "seed {seed}");
            for source in of_workloads {
                assert!(
                    named.contains(&source.workload),
                    "seed {seed}: {}",
                    source.workload
                );
                taken.insert(source.workload);
            }
            // The scene of a case is the one its seed draws without it.
            assert_eq!(
                case.scene,
                Case::generate(seed, &small).scene,
                "seed {seed}"
            );
        }
        assert_eq!(taken.len(), named.len());
        let refused = Shape::default().of_workloads(&["no-such"]).unwrap_err();
        assert_eq!(refused, "there is no workload `no-such`");
        let refused = Shape::default().of_workloads(&[]).unwrap_err();
        assert_eq!(refused, "no workload is named");
    }

    /// The workloads that are named and the rounds under a key of a
    /// record go together. A case of a shape with both takes its
    /// streams from the named workloads, with the seeds and the lengths
    /// that the case without those rounds has, and the stream of the
    /// scene of trees that keep flat records as the case that names no
    /// workload has it, with the rounds.
    #[test]
    fn the_workloads_that_are_named_and_the_rounds_under_record_keys_go_together() {
        let named = ["indexed-writes", "wide-ranks"];
        let every = Shape {
            max_ops_per_stream: 40,
            flat_scenes: Shape::default().flat_scenes_out_of,
            ..Shape::default()
        };
        let under = Shape {
            flat_under_record_keys: true,
            ..every.clone()
        };
        let aimed = every.of_workloads(&named).expect("two workloads");
        let both = under.clone().of_workloads(&named).expect("two workloads");
        let mut longer = 0;
        for seed in 0..64 {
            let both = Case::generate(seed, &both);
            let aimed = Case::generate(seed, &aimed);
            let under = Case::generate(seed, &under);
            assert!(both.flat_under_record_keys, "seed {seed}");
            assert!(!aimed.flat_under_record_keys, "seed {seed}");
            let (flat, others) = both.sources.split_last().expect("the scene");
            assert_eq!(flat.workload, flat_scene::NAME, "seed {seed}");
            let scenes = usize::from(both.scene.is_some());
            for source in &others[..others.len() - scenes] {
                assert!(
                    named.contains(&source.workload),
                    "seed {seed}: {}",
                    source.workload
                );
            }
            // The other streams are those of the case without the rounds.
            let (plain, others_aimed) = aimed.sources.split_last().expect("the scene");
            assert_eq!(others, others_aimed, "seed {seed}");
            assert_eq!(
                (both.scene, both.flat_scene),
                (aimed.scene, aimed.flat_scene)
            );
            // The stream of the scene is that of the case which names no
            // workload: of the same seed, with the rounds in it.
            assert_eq!(Some(flat), under.sources.last(), "seed {seed}");
            assert_eq!(flat.seed, plain.seed, "seed {seed}");
            assert!(flat.ops >= plain.ops, "seed {seed}");
            longer += usize::from(flat.ops > plain.ops);
        }
        assert!(longer > 0);
    }

    #[test]
    fn interleaving_keeps_each_stream_in_order_and_its_blocks_whole() {
        // Three blocks of two writes and a commit.
        let stream = |tag: u8| -> Vec<Op> {
            (0..9u8)
                .map(|index| {
                    if index % 3 == 2 {
                        Op::Commit
                    } else {
                        insert(vec![vec![tag], vec![index]])
                    }
                })
                .collect()
        };
        let streams = vec![stream(1), stream(2), stream(3)];
        let mut orders = std::collections::BTreeSet::new();
        for seed in 0..20 {
            let dealt = interleave(streams.clone(), &mut Rng::new(seed));
            assert_eq!(dealt.len(), 27);
            for (tag, stream) in [1u8, 2, 3].into_iter().zip(&streams) {
                let own: Vec<&Op> = dealt
                    .iter()
                    .filter(|op| match op {
                        Op::Write(Write::Insert { path, .. }) => path[0] == [tag],
                        _ => false,
                    })
                    .collect();
                let writes: Vec<&Op> = stream.iter().filter(|op| **op != Op::Commit).collect();
                assert_eq!(own, writes);
            }
            for block in dealt.chunks(3) {
                let [Op::Write(Write::Insert { path: first, .. }), Op::Write(Write::Insert { path: second, .. }), Op::Commit] =
                    block
                else {
                    panic!("{block:?} is no block")
                };
                assert_eq!(first[0], second[0]);
            }
            orders.insert(format!("{dealt:?}"));
        }
        assert!(orders.len() > 10, "the deals differ");

        // What follows the last commit of a stream is a block too, and a
        // stream alone is dealt as it is.
        let open = vec![insert(vec![vec![1]]), Op::Commit, insert(vec![vec![2]])];
        assert_eq!(interleave(vec![open.clone()], &mut Rng::new(0)), open);
        let two = interleave(
            vec![open.clone(), vec![Op::FlushPendingDrops]],
            &mut Rng::new(0),
        );
        assert_eq!(two.len(), 4);
        let own: Vec<&Op> = two
            .iter()
            .filter(|op| **op != Op::FlushPendingDrops)
            .collect();
        assert_eq!(own, open.iter().collect::<Vec<_>>());
        assert_eq!(interleave(Vec::new(), &mut Rng::new(0)), Vec::new());
    }

    #[test]
    fn a_stream_nested_too_deep_is_cut_out() {
        assert_eq!(depth(&insert(vec![vec![0]; 3])), 4);
        assert_eq!(depth(&insert(vec![vec![0]; MAX_DEPTH - 1])), MAX_DEPTH);
        assert!(depth(&insert(vec![vec![0]; MAX_DEPTH])) > MAX_DEPTH);
        let batch = Op::Batch(vec![BatchOp::Delete {
            path: vec![vec![0]; MAX_DEPTH],
            key: Vec::new(),
        }]);
        assert!(depth(&batch) > MAX_DEPTH);
        assert_eq!(depth(&Op::Batch(Vec::new())), 0);
        assert_eq!(depth(&Op::Commit), 0);
        assert_eq!(depth(&Op::Transaction(TransactionOp::Rollback)), 0);
        // A read is bounded by its encoding, whatever names its paths.
        let read = |segments: usize| Read::HasRaw {
            path: vec![vec![0]; segments],
            key: Vec::new(),
        };
        for shallow in [
            Op::Read(read(3)),
            Op::Transaction(TransactionOp::BlockRead(read(3))),
            Op::Transaction(TransactionOp::SnapshotRead(read(3))),
        ] {
            assert!((3..12).contains(&depth(&shallow)), "{}", depth(&shallow));
        }
        assert!(depth(&Op::Read(read(MAX_DEPTH))) > MAX_DEPTH);
        let aux = Op::Write(Write::PutAux {
            key: vec![1],
            value: vec![2],
        });
        assert_eq!(depth(&aux), 0);
        let case = Case::of(0, GroveVersion::latest(), vec![insert(Vec::new()), aux]);
        assert_eq!(case.depth(), 1);
        assert_eq!(Case::of(0, GroveVersion::latest(), Vec::new()).depth(), 0);
    }

    #[test]
    fn every_mutation_does_what_it_says() {
        let read = Read::GetAux { key: vec![7] };
        let base = vec![
            insert(vec![vec![1]]),
            Op::Batch(vec![
                BatchOp::Delete {
                    path: Vec::new(),
                    key: vec![1],
                },
                BatchOp::Delete {
                    path: Vec::new(),
                    key: vec![2],
                },
            ]),
            Op::Read(read.clone()),
            Op::Commit,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for seed in 0..400 {
            let mut ops = base.clone();
            let Some(mutation) = mutate(&mut ops, &mut Rng::new(seed)) else {
                assert_eq!(ops, base, "a mutation that did nothing changed nothing");
                continue;
            };
            assert_ne!(ops, base, "{mutation}");
            seen.insert(mutation.to_string());
            match mutation {
                Mutation::Dropped(at) => {
                    let mut expected = base.clone();
                    expected.remove(at);
                    assert_eq!(ops, expected);
                }
                Mutation::Repeated(at, to) => {
                    assert_eq!(ops.len(), 5);
                    assert!(to > at);
                    assert_eq!(ops[to], base[at]);
                }
                Mutation::Swapped(at) => {
                    assert_eq!(ops[at], base[at + 1]);
                    assert_eq!(ops[at + 1], base[at]);
                }
                Mutation::Stepped(at, _) => {
                    assert_eq!(ops.len(), 5);
                    let mut without = ops.clone();
                    without.remove(at);
                    assert_eq!(without, base);
                }
                Mutation::Retargeted(at, to) => {
                    assert_eq!(at, 2);
                    let expected = match to {
                        "the block" => TransactionOp::BlockRead(read.clone()),
                        "the snapshot" => TransactionOp::SnapshotRead(read.clone()),
                        other => panic!("{other}"),
                    };
                    assert_eq!(ops[at], Op::Transaction(expected));
                    // And back again.
                    let mut rng = Rng::new(0);
                    let back = (0..200).find_map(|_| {
                        let mut again = ops.clone();
                        match mutate(&mut again, &mut rng) {
                            Some(Mutation::Retargeted(_, "committed state")) => Some(again),
                            _ => None,
                        }
                    });
                    assert_eq!(back.expect("a read is moved back"), base);
                }
                Mutation::Batch(at, edit) => {
                    assert_eq!(at, 1);
                    let Op::Batch(batch) = &ops[at] else {
                        panic!("the batch stays a batch")
                    };
                    match edit {
                        "an operation dropped" => assert_eq!(batch.len(), 1),
                        "an operation repeated" => assert_eq!(batch.len(), 3),
                        "its operations reversed" => assert_eq!(batch.len(), 2),
                        other => panic!("{other}"),
                    }
                }
            }
        }
        assert!(seen.len() > 20, "{seen:?}");
        assert_eq!(mutate(&mut Vec::new(), &mut Rng::new(0)), None);
    }

    #[test]
    fn a_mutation_that_finds_nothing_to_work_on_is_none() {
        // No read and no batch to edit.
        let base = vec![Op::Commit, Op::Batch(Vec::new())];
        for seed in 0..100 {
            let mut ops = base.clone();
            match mutate(&mut ops, &mut Rng::new(seed)) {
                Some(Mutation::Retargeted(..) | Mutation::Batch(..)) => {
                    panic!("there is no read and no operation of a batch")
                }
                Some(_) => {}
                None => assert_eq!(ops, base),
            }
        }
    }

    #[test]
    fn the_segments_of_every_kind_of_batch_are_found() {
        use crate::workload::{HandoverBatch, PartialBatch};
        let delete = || BatchOp::Delete {
            path: Vec::new(),
            key: vec![1],
        };
        let partial = || PartialBatch {
            ops: vec![delete(), delete()],
            add_on: vec![delete()],
            pause_height: None,
        };
        let lens = |mut op: Op| -> (Vec<usize>, Option<usize>) {
            let first = batch_of(&mut op).map(|ops| ops.len());
            let segments = batch_segments(&mut op);
            (segments.iter().map(|ops| ops.len()).collect(), first)
        };
        assert_eq!(lens(Op::Batch(vec![delete()])), (vec![1], Some(1)));
        assert_eq!(
            lens(Op::FlagsBatch(vec![delete(), delete()])),
            (vec![2], Some(2))
        );
        assert_eq!(lens(Op::PartialBatch(partial())), (vec![2, 1], Some(2)));
        assert_eq!(
            lens(Op::FlagsPartialBatch(partial())),
            (vec![2, 1], Some(2))
        );
        let handover = HandoverBatch {
            ops: vec![delete()],
            full_handover_owners: Default::default(),
        };
        assert_eq!(lens(Op::FlagsHandoverBatch(handover)), (vec![1], Some(1)));
        for other in [
            Op::Commit,
            Op::FlushPendingDrops,
            insert(Vec::new()),
            Op::Read(Read::GetAux { key: Vec::new() }),
            Op::Transaction(TransactionOp::Rollback),
        ] {
            assert_eq!(lens(other), (Vec::new(), None));
        }
    }

    #[test]
    fn a_recipe_says_how_the_case_was_made() {
        let shape = Shape::default();
        let case = (0..)
            .map(|seed| Case::generate(seed, &shape))
            .find(|case| case.sources.len() > 1 && !case.mutations.is_empty())
            .expect("a case of several streams that is mutated");
        let recipe = case.recipe();
        assert!(recipe[0].starts_with(&format!("seed {:#x}, grove version ", case.seed)));
        assert_eq!(
            recipe.len(),
            1 + case.sources.len() + 1 + case.mutations.len() + usize::from(case.scopes > 0)
        );
        assert!(recipe[1].starts_with("workload "));
        let written = Case::of(3, GroveVersion::latest(), vec![Op::Commit]);
        assert_eq!(written.recipe().len(), 1);
        assert_eq!(written.with_ops(Vec::new()).ops, Vec::new());
        for (mutation, text) in [
            (Mutation::Dropped(3), "operation 3 dropped"),
            (Mutation::Repeated(3, 9), "operation 3 repeated before 9"),
            (Mutation::Swapped(3), "operations 3 and 4 swapped"),
            (
                Mutation::Stepped(3, "a commit"),
                "a commit put before operation 3",
            ),
            (
                Mutation::Retargeted(3, "the block"),
                "the read at 3 moved to the block",
            ),
            (
                Mutation::Batch(3, "an operation dropped"),
                "the batch at 3: an operation dropped",
            ),
        ] {
            assert_eq!(mutation.to_string(), text);
        }
    }
}

#[cfg(test)]
mod contract_tests {
    use grovedb::{Element, TreeType};

    use super::*;

    fn path(segments: &[&[u8]]) -> Path {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    fn insert(at: &[&[u8]], key: &[u8]) -> Op {
        Op::Write(Write::Insert {
            path: path(at),
            key: key.to_vec(),
            element: Element::empty_tree(),
        })
    }

    fn drop_flat(at: &[&[u8]], key: &[u8]) -> Op {
        Op::Write(Write::DropFlat {
            path: path(at),
            key: key.to_vec(),
        })
    }

    /// An operation that makes an element at a dropped path is left out
    /// from the drop until a drain that follows a commit that follows the
    /// drop, and no other operation is.
    #[test]
    fn no_element_is_made_again_at_a_dropped_path_before_the_drain_of_its_drop() {
        let in_a_batch = Op::Batch(vec![
            BatchOp::InsertOnly {
                path: path(&[b"a"]),
                key: b"other".to_vec(),
                element: Element::new_item(vec![1]),
            },
            BatchOp::InsertIfNotExists {
                path: path(&[b"a"]),
                key: b"t".to_vec(),
                element: Element::empty_tree(),
            },
        ]);
        let moved_there = Op::Batch(vec![BatchOp::Move {
            path: path(&[b"a"]),
            key: b"src".to_vec(),
            new_key: b"t".to_vec(),
        }]);
        let conditional = Op::Write(Write::InsertIfNotExists {
            path: path(&[b"a"]),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
            return_existing: false,
        });
        let dropped_in_a_batch = Op::Batch(vec![BatchOp::DropFlat {
            path: path(&[b"a"]),
            key: b"u".to_vec(),
            tree_type: TreeType::NormalTree,
        }]);
        // Each operation with whether it is kept.
        let ops = vec![
            (insert(&[b"a"], b"t"), true),
            (drop_flat(&[b"a"], b"t"), true),
            // Before a commit and a drain: every way to make the element.
            (insert(&[b"a"], b"t"), false),
            (in_a_batch.clone(), false),
            (moved_there.clone(), false),
            (conditional.clone(), false),
            // Another path, a path below, and the path above are no
            // dropped path.
            (insert(&[b"a"], b"other"), true),
            (insert(&[b"a", b"t"], b"below"), true),
            (insert(&[], b"a"), true),
            // A drain before the commit reclaims no record of this drop.
            (Op::FlushPendingDrops, true),
            (insert(&[b"a"], b"t"), false),
            (Op::Commit, true),
            (insert(&[b"a"], b"t"), false),
            (dropped_in_a_batch, true),
            (Op::FlushPendingDrops, true),
            // Drained: the path is free again. The drop of the batch was
            // not committed before that drain.
            (in_a_batch, true),
            (insert(&[b"a"], b"u"), false),
            (Op::Commit, true),
            (Op::FlushPendingDrops, true),
            (insert(&[b"a"], b"u"), true),
            (moved_there, true),
            (conditional, true),
        ];
        let all: Vec<Op> = ops.iter().map(|(op, _)| op.clone()).collect();
        let expected: Vec<Op> = (ops.iter().filter(|(_, kept)| *kept))
            .map(|(op, _)| op.clone())
            .collect();
        let kept = keeping_the_drop_contract(all.clone());
        assert_eq!(kept, expected);
        // What is kept keeps the contract already.
        assert_eq!(keeping_the_drop_contract(kept.clone()), kept);
        // A stream with no flat drop is left as it is.
        let none: Vec<Op> = (all.iter())
            .filter(|op| dropped_flat(op).is_empty())
            .cloned()
            .collect();
        assert_eq!(keeping_the_drop_contract(none.clone()), none);
    }

    /// A case generated with the switch is the case of its seed without
    /// the operations that break the contract, and the reported case of
    /// a tree made again before the drain loses some.
    #[test]
    fn a_case_generated_with_the_switch_keeps_the_contract() {
        let plain = Shape::default()
            .for_grove_version(5)
            .expect("a grove version");
        let mut keeping = plain.clone();
        keeping.keeps_the_drop_contract = true;
        let mut left_out = 0;
        for seed in [0x3d7d_3d53_98d4_88dc_u64, 1, 2, 3, 4, 5, 6, 7] {
            let as_it_is = Case::generate(seed, &plain);
            let kept = Case::generate(seed, &keeping);
            assert_eq!(kept.ops, keeping_the_drop_contract(as_it_is.ops.clone()));
            assert_eq!(kept.mutations.len(), as_it_is.mutations.len());
            if seed == 0x3d7d_3d53_98d4_88dc {
                assert!(kept.ops.len() < as_it_is.ops.len());
            }
            left_out += as_it_is.ops.len() - kept.ops.len();
        }
        assert!(left_out > 0);
    }

    /// A case says what is done behind its operations only where its
    /// shape draws it, and is the same stream with it and without.
    #[test]
    fn a_case_does_nothing_behind_its_operations_unless_its_shape_says_so() {
        let plain = Shape::default();
        let rates = Rates {
            opens: 8,
            hand_overs: 8,
            inside: 32,
        };
        let drawing = Shape {
            behind: rates,
            ..Shape::default()
        };
        for seed in 0..8 {
            let (was, is) = (Case::generate(seed, &plain), Case::generate(seed, &drawing));
            assert!(was.behind.is_empty(), "seed {seed}");
            assert_eq!(was.behind(0), Behind::Nothing);
            assert_eq!(was.ops, is.ops, "seed {seed}");
            assert_eq!(is.behind.len(), is.ops.len(), "seed {seed}");
            assert_eq!(is.behind, drawn_behind(&is.ops, seed, rates), "seed {seed}");
            let says = "the case says an open of the candidate's database behind";
            assert!(!was.recipe().iter().any(|line| line.starts_with(says)));
            assert!(is.recipe().iter().any(|line| line.starts_with(says)));
            // The stream with what it does behind its operations comes
            // with another stream the same way.
            let moved = is.with_ops(is.ops.clone());
            assert!(moved.behind.is_empty());
            assert_eq!(moved.doing(is.behind.clone()).behind, is.behind);
        }
    }

    /// An open is drawn behind a commit and nowhere else, a hand-over
    /// inside a block only behind an operation that is a write or a
    /// batch and changes the block's transaction, and a block draws at
    /// most two. A kind of write that a case holds many of has a
    /// hand-over drawn behind it.
    #[test]
    fn what_is_drawn_behind_the_operations_keeps_its_rules() {
        let drawing = Shape {
            behind: Rates {
                opens: 4,
                hand_overs: 4,
                inside: 16,
            },
            ..Shape::default()
        };
        let (mut opens, mut handed_before, mut between, mut inside) = (0, 0, 0, 0);
        let mut second = 0;
        for seed in 0..16 {
            let case = Case::generate(seed, &drawing);
            let mut handed = 0;
            let mut kinds = [(false, false); KINDS.len()];
            for (op, behind) in case.ops.iter().zip(&case.behind) {
                let commit = matches!(op, Op::Commit);
                assert!(
                    !behind.opens() || commit,
                    "seed {seed}: an open inside a block"
                );
                if commit {
                    handed = 0;
                }
                let written = kind_of(op).filter(|_| !commit && !op.keeps_transaction());
                if let Some(kind) = written {
                    kinds[kind].0 = true;
                }
                opens += usize::from(behind.opens());
                handed_before += usize::from(*behind == Behind::HandedOverAndOpened);
                if *behind == Behind::HandOver {
                    handed += 1;
                    assert!(handed <= 2, "seed {seed}: three hand-overs in a block");
                    assert!(commit || written.is_some(), "seed {seed}: behind no write");
                    if let Some(kind) = written {
                        kinds[kind].1 = true;
                    }
                    between += usize::from(commit);
                    inside += usize::from(!commit);
                    second += usize::from(handed == 2);
                }
            }
            for (kind, (held, covered)) in kinds.into_iter().enumerate() {
                // A kind with one write alone may have lost its draw.
                let writes = case.ops.iter().filter(|op| kind_of(op) == Some(kind));
                assert!(
                    covered || !held || writes.count() < 24,
                    "seed {seed}: {}",
                    KINDS[kind]
                );
            }
        }
        assert!(opens > 0 && handed_before > 0 && handed_before < opens);
        assert!(between > 0 && inside > 0 && second > 0 && second < inside);
    }

    /// What a case says of the readers beside its blocks is drawn apart
    /// from its operations and from what it does behind them, and only
    /// behind a commit at which it draws an open.
    #[test]
    fn the_readers_are_drawn_behind_the_opens_of_a_case() {
        let shape = |looks: u64| Shape {
            behind: Rates {
                opens: 2,
                hand_overs: 4,
                inside: 0,
            },
            looks,
            ..Shape::default()
        };
        let (mut opens, mut quiet, mut older, mut looks, mut rolled_back) = (0, 0, 0, 0, 0);
        for seed in 0..96 {
            let case = Case::generate(seed, &shape(4));
            let drawn = drawn_beside(&case.ops, &case.behind, seed, 4);
            assert_eq!(case.beside, drawn, "seed {seed}");
            let silent = Case::generate(seed, &shape(0));
            assert!(silent.beside.is_empty() && silent.beside(0) == Beside::default());
            assert_eq!((&silent.ops, &silent.behind), (&case.ops, &case.behind));
            // Whether an open began the block that is open at an
            // operation.
            let mut opened = false;
            for (at, op) in case.ops.iter().enumerate() {
                let said = case.beside(at);
                assert!(!said.walks, "seed {seed} at {at}");
                if matches!(op, Op::Commit) {
                    opened = case.behind(at).opens();
                    assert!(opened || !(said.quiet || said.older), "seed {seed} at {at}");
                    assert!(!said.looks, "seed {seed} at {at}");
                    opens += usize::from(opened);
                    quiet += usize::from(said.quiet);
                    older += usize::from(said.older);
                    continue;
                }
                assert!(!said.quiet && !said.older, "seed {seed} at {at}");
                if said.looks {
                    assert!(opened, "seed {seed} at {at}");
                    let writes = kind_of(op).is_some() && !op.keeps_transaction();
                    assert!(writes || op.ends_transaction(), "seed {seed} at {at}");
                    looks += 1;
                    rolled_back += usize::from(op.ends_transaction());
                }
            }
        }
        assert!(opens > 0 && quiet > 0 && quiet < opens && older > 0 && older < opens);
        assert!(looks > 0 && rolled_back > 0 && rolled_back < looks);
        // A case that opens nothing has no reader.
        let closed = Shape {
            looks: 4,
            ..Shape::default()
        };
        assert!(Case::generate(1, &closed).beside.is_empty());
    }

    /// The scene of a tree that keeps flat records and is first touched
    /// behind an open: the commit of each block that writes under its
    /// root key gets an open, which is quiet, and the first operation
    /// of each block behind an open that can draw a look has one. A
    /// walk of what is stored is said one time in two, behind the last
    /// such operation of a block before its commit and nowhere else.
    #[test]
    fn the_scene_of_a_first_touch_has_its_opens_and_its_looks() {
        let rates = Rates {
            opens: 1_000_000,
            hand_overs: 0,
            inside: 0,
        };
        let mut acts = std::collections::BTreeSet::new();
        // The walks that the cases say, and the blocks behind an open
        // that write.
        let (mut walks, mut blocks) = (0, 0);
        let writes = |op: &Op| kind_of(op).is_some() && !op.keeps_transaction();
        for version in GROVE_VERSIONS.iter() {
            for seed in 0..48 {
                let ops = Scene::FlatBehindAnOpen.stream_on(seed, version);
                let behind = drawn_behind_of(&ops, seed, rates, true);
                let beside = drawn_beside_of(&ops, &behind, seed, 4, true);
                assert_eq!((behind.len(), beside.len()), (ops.len(), ops.len()));
                for (at, _) in beside.iter().enumerate().filter(|(_, said)| said.walks) {
                    assert!(writes(&ops[at]), "seed {seed} at {at}");
                    // The commit before it is one that an open follows.
                    let before = (0..at).rev().find(|at| matches!(ops[*at], Op::Commit));
                    let opened = before.is_some_and(|commit| behind[commit].opens());
                    assert!(opened, "seed {seed} at {at}");
                    let mut later = ops[at + 1..].iter();
                    let next = later.find(|op| writes(op) || op.ends_transaction());
                    assert!(matches!(next, Some(Op::Commit)), "seed {seed} at {at}");
                    walks += 1;
                }
                // Without the word of the scene, at this rate, a case
                // opens next to nothing.
                let plain = drawn_behind(&ops, seed, rates);
                assert!(plain.iter().filter(|behind| behind.opens()).count() <= 1);
                let (mut of_the_scene, mut opened, mut looked, mut opens) =
                    (false, false, false, 0);
                for (at, op) in ops.iter().enumerate() {
                    of_the_scene |= writes_under(op, flat_scene::ROOT);
                    if matches!(op, Op::Commit) {
                        blocks += usize::from(opened && looked);
                        if of_the_scene {
                            assert!(behind[at].opens(), "seed {seed} at {at}");
                        }
                        opened = behind[at].opens();
                        assert_eq!(beside[at].quiet, opened, "seed {seed} at {at}");
                        if opened && opens == 0 {
                            // The first operation behind the open that
                            // follows the tree's set-up.
                            let act = ops.get(at + 1).map(|op| format!("{op:?}"));
                            let act = act.unwrap_or_default();
                            acts.insert(act.chars().take(22).collect::<String>());
                        }
                        opens += usize::from(opened);
                        (of_the_scene, looked) = (false, false);
                    } else if opened && writes(op) {
                        assert!(looked || beside[at].looks, "seed {seed} at {at}");
                        looked = true;
                    }
                }
                // The tree under the root key, the tree's set-up, and
                // the act.
                assert!(opens >= 2, "seed {seed}: {opens}");
            }
        }
        assert!(walks > 0 && walks < blocks, "{walks} of {blocks}");
        // A flat drop, a delete by a batch, and an item by a batch and
        // by a direct insert are among the first operations behind the
        // open.
        for act in [
            "Batch([DropFlat",
            "Batch([Delete",
            "Batch([InsertOrReplace",
            "Write(Insert",
        ] {
            assert!(
                acts.iter().any(|first| first.starts_with(act)),
                "{act}: {acts:?}"
            );
        }
    }

    /// The rates say how often: every commit with 1, none with 0, and
    /// a block in which an operation stands that GroveDB commits by
    /// itself draws its hand-over far more often than another.
    #[test]
    fn the_rates_of_what_is_drawn_are_kept() {
        let convert = Op::Write(Write::ConvertToBigSumTree {
            path: Vec::new(),
            key: b"sum".to_vec(),
            own_transaction: true,
        });
        assert!(convert.commits_by_itself());
        let write = || insert(&[b"tree"], b"key");
        // Forty blocks of four writes, every second of them behind a
        // conversion that GroveDB commits by itself.
        let mut ops = Vec::new();
        for block in 0..40 {
            if block % 2 == 1 {
                ops.push(convert.clone());
            }
            ops.extend([write(), write(), write(), write(), Op::Commit]);
        }
        let commits = 40;
        let only = |opens, hand_overs, inside| Rates {
            opens,
            hand_overs,
            inside,
        };
        let every = drawn_behind(&ops, 7, only(1, 0, 0));
        let opened = every.iter().filter(|behind| behind.opens()).count();
        assert_eq!(opened, commits);
        assert!(every.iter().all(|behind| *behind != Behind::HandOver));
        let none = drawn_behind(&ops, 7, Rates::default());
        assert!(none.iter().all(|behind| *behind == Behind::Nothing));
        // Hand-overs behind commits alone: none inside a block.
        let behind_commits = drawn_behind(&ops, 7, only(0, 2, 0));
        for (op, behind) in ops.iter().zip(&behind_commits) {
            assert!(*behind == Behind::Nothing || matches!(op, Op::Commit));
        }
        assert!(behind_commits.contains(&Behind::HandOver));
        // Hand-overs inside blocks alone: no open, none behind a
        // commit, and the blocks behind a conversion have most of them.
        let (mut met, mut unmet) = (0, 0);
        for seed in 0..32 {
            let handed = drawn_behind(&ops, seed, only(0, 0, 32));
            assert!(handed.iter().all(|behind| !behind.opens()));
            for (op, behind) in ops.iter().zip(&handed) {
                assert!(*behind == Behind::Nothing || !matches!(op, Op::Commit));
            }
            for (at, behind) in handed.iter().enumerate() {
                if *behind == Behind::HandOver && !matches!(ops[at], Op::Commit) {
                    match met_beside(&ops, at) {
                        true => met += 1,
                        false => unmet += 1,
                    }
                }
            }
        }
        assert!(met > 4 * unmet && unmet > 0, "{met} and {unmet}");
        assert!(!met_beside(&ops, 4), "a commit is of no block");
    }
}
