//! One case on two engines, compared after every step.
//!
//! [`run`] opens a fresh database of each engine, applies the operations of
//! a case to both through the corpus's own [`Runner`], and stops at the
//! first step the two answer differently. What is compared is listed in
//! the [module above](super). [`Stored`] says how often the records the two
//! databases hold are compared ([`super::state`]).
//!
//! An engine that panics, or cannot be observed, where the other answers
//! has diverged, and so have two that panic with different messages. Where
//! both panic with one message, or neither can be observed, they did the
//! same and the case ends there.

#![expect(
    clippy::result_large_err,
    reason = "a database is opened with GroveDB's own error, whatever its size"
)]

use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeSet,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::Once,
};

use grovedb::GroveDb;

use super::flat_scene::{self, Touch, Watch};
use super::{
    case::{kind_of, met_beside, Behind, Beside, Case, KINDS},
    close::{self, Closes},
    engines::{NOT_YET_ON_A_FILE, REFUSED_ON_A_FILE},
    families::{breaks_the_put_contract, Answer, ClearedOfRecords, Counts, Family, Known},
    leaves::{self, Left, Rule},
    scenes::{writes_the_first_touched_tree, Scene},
    state::{
        first_difference, pending_drop_paths, stored, stored_by_both_cursors, stored_with_none,
        Listing, Place, Record,
    },
};
use crate::{
    golden::{
        run::{Observed, Runner},
        step::{Outcome, Proof, Step},
        trace::{one_line, shortened},
        Error,
    },
    workload::{Op, Read, StreamEngine, TransactionOp, Tx, Write},
};

/// The longest line of a report. A proof of a hundred documents is a
/// hundred thousand hex digits.
const LINE_CHARS: usize = 400;

/// How a database of one engine is opened.
type Open<E> = dyn Fn(&Path) -> Result<GroveDb<E>, grovedb::Error> + Send + Sync;

/// What is shown a database of one engine when a run with it has compared
/// its last step.
type Shown<E> = dyn Fn(&GroveDb<E>) + Send + Sync;

/// What a test does to the block of one engine before an operation of
/// a case: it is given the database, the transaction of its block and
/// the operation's step.
type Planted<E> = dyn for<'db> Fn(&'db GroveDb<E>, &Tx<'db, E>, usize) + Send + Sync;

/// One of the two engines of a comparison: its name in a report, and how a
/// fresh database of it is opened.
pub struct Side<E: StreamEngine> {
    name: String,
    open: Box<Open<E>>,
    keeps_nothing: bool,
    sets_the_size: bool,
    both_cursors: bool,
    seen: Option<Box<Shown<E>>>,
    planted: Option<Box<Planted<E>>>,
    copied_with: Option<leaves::Fault>,
    held_to_a_copy: bool,
    opens_again: bool,
    on_a_file: bool,
    tries_the_open: bool,
}

impl<E: StreamEngine> Side<E> {
    /// The engine as it opens itself.
    pub fn of(name: &str) -> Self {
        Self::opened_by(name, |dir| GroveDb::open_with_engine(dir))
    }

    /// An engine opened in a way of the caller's.
    pub fn opened_by(
        name: &str,
        open: impl Fn(&Path) -> Result<GroveDb<E>, grovedb::Error> + Send + Sync + 'static,
    ) -> Self {
        Side {
            name: name.to_string(),
            open: Box::new(open),
            keeps_nothing: false,
            sets_the_size: false,
            both_cursors: false,
            seen: None,
            planted: None,
            copied_with: None,
            held_to_a_copy: E::drops_with_the_element(),
            opens_again: false,
            on_a_file: false,
            tries_the_open: false,
        }
    }

    /// This side, as a candidate to whose database a run does what the
    /// case says behind an operation ([`Behind`]): it asks for a
    /// hand-over of the commits of LigninDB's writer, which an engine
    /// without that writer passes by, and it closes the database and
    /// opens it again in its directory, as the side opens one, unless a
    /// snapshot is open on it. What a case says there is done to the
    /// candidate of no other side.
    #[must_use]
    pub fn opened_again(mut self) -> Self {
        self.opens_again = true;
        self
    }

    /// Whether a run does to this side's database what a case says
    /// behind its operations ([`Side::opened_again`]).
    pub fn opens_again(&self) -> bool {
        self.opens_again
    }

    /// This side, as LigninDB written through the writer over a store
    /// on a file. A commit that the writer refuses by a name of
    /// [`REFUSED_ON_A_FILE`], and that the reference takes, ends a case
    /// of such a candidate and is counted under its name
    /// ([`DoneBehind::refused`]): for any other candidate such an
    /// answer ends the run.
    #[must_use]
    pub fn on_a_file(mut self) -> Self {
        self.on_a_file = true;
        self
    }

    /// Whether this side is the writer over a store on a file
    /// ([`Side::on_a_file`]).
    pub fn is_on_a_file(&self) -> bool {
        self.on_a_file
    }

    /// This side, as LigninDB written through the writer that keeps
    /// nothing. The open differences that are those of LigninDB as it
    /// writes today are none of such a candidate
    /// ([`Family::MovedFlatHost`], [`Family::DumpedBesideNodes`],
    /// [`Family::LoadedBesideNodes`]): an answer of one ends the run.
    /// One it has as well, on the grove versions 1 to 3: it refuses a
    /// child put beside a child tree that holds an element
    /// ([`Family::ChildBesideAChildTree`]).
    /// Its stored records are listed by both cursors
    /// ([`Side::listed_by_both_cursors`]).
    pub fn keeping_nothing(mut self) -> Self {
        self.keeps_nothing = true;
        self.listed_by_both_cursors()
    }

    /// Whether this side is LigninDB written through the writer that
    /// keeps nothing ([`Side::keeping_nothing`]).
    pub fn keeps_nothing(&self) -> bool {
        self.keeps_nothing
    }

    /// This side, as the writer that keeps nothing in a run that sets
    /// the size at which it hands its commits over, or with `false` at
    /// the kit's own size. Only where the run sets the size
    /// is the refusal of a commit whose transaction read before the
    /// last two hand-overs an open difference of the side, at which a
    /// case ends and is counted
    /// ([`Tally::read_before_two_hand_overs`]): at the kit's own
    /// size an answer of it ends the run.
    #[must_use]
    pub fn handing_over_at_a_set_size(mut self, set: bool) -> Self {
        self.sets_the_size = set;
        self
    }

    /// Whether this side is the writer that keeps nothing in a run that
    /// sets the size of its hand-overs
    /// ([`Side::handing_over_at_a_set_size`]).
    pub fn sets_the_size(&self) -> bool {
        self.keeps_nothing && self.sets_the_size
    }

    /// This side, with the data of a tree that keeps flat records and
    /// holds a node listed by both cursors
    /// ([`stored_by_both_cursors`]): what the cursor of flat records
    /// of this engine shows of such a tree is compared with what the
    /// reference's shows.
    #[must_use]
    pub fn listed_by_both_cursors(mut self) -> Self {
        self.both_cursors = true;
        self
    }

    /// The side, with `seen` shown its database when a run in which it is
    /// the candidate has compared its last step, before the store is
    /// checked and closed: a caller reads there what the engine counted.
    /// It is shown as well each database that the run closes to open it
    /// again ([`Side::opened_again`]), before the close.
    #[must_use]
    pub fn seen_at_the_end_by(
        mut self,
        seen: impl Fn(&GroveDb<E>) + Send + Sync + 'static,
    ) -> Self {
        self.seen = Some(Box::new(seen));
        self
    }

    /// The side, with `planted` given its database and the transaction
    /// of its block before each operation of a case, with the
    /// operation's step. It is for a test that plants a fault which the
    /// engine does not have: the test takes a record away from the
    /// block there, as an engine that lost it would hold the block, and
    /// holds what the run makes of it.
    #[must_use]
    pub fn planted_by(
        mut self,
        planted: impl for<'db> Fn(&'db GroveDb<E>, &Tx<'db, E>, usize) + Send + Sync + 'static,
    ) -> Self {
        self.planted = Some(Box::new(planted));
        self
    }

    /// The side, as a candidate that is held to a copy of the reference
    /// which has lost what leaves with an element ([`leaves`]), from
    /// the first place of a case at which the reference keeps such
    /// records. A side of an engine that drops with the element
    /// (`StreamEngine::drops_with_the_element`) is so by itself. It is
    /// for a test of an engine that does not: an engine that keeps what
    /// it should drop answers as the reference and not as the copy, and
    /// a run with it has to stop there.
    #[must_use]
    pub fn held_to_a_copy(mut self) -> Self {
        self.held_to_a_copy = true;
        self
    }

    /// The side, as a reference whose copy loses its records by a rule
    /// with one line wrong ([`leaves::Fault`]). It is for a test that
    /// plants a fault in the rule and holds that a run stops: the copy
    /// is what a candidate is held to, so a line of the rule that is
    /// wrong could hide the same fault of an engine.
    #[must_use]
    pub fn copied_with(mut self, fault: leaves::Fault) -> Self {
        self.copied_with = Some(fault);
        self
    }

    /// The side, as an engine whose writer tries the open of its store
    /// behind its commits, or with `false` as one that does not: the
    /// tool fails a run of it that counted no such trial
    /// ([`Tally::ran_no_trial`]).
    #[must_use]
    pub fn trying_the_open(mut self, tried: bool) -> Self {
        self.tries_the_open = tried;
        self
    }

    /// Whether the writer of this side tries the open of its store
    /// behind its commits ([`Side::trying_the_open`]).
    pub fn tries_the_open(&self) -> bool {
        self.tries_the_open
    }

    /// The name of the engine in a report.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Opens a database in `dir`. An engine that panics here has not
    /// answered differently at any step: the run cannot start.
    fn open(&self, dir: &Path) -> Result<GroveDb<E>, Error> {
        let what = format!("opening a database of {}", self.name);
        match catching(|| (self.open)(dir)) {
            Ok(Ok(db)) => Ok(db),
            Ok(Err(error)) => Err(Error::engine(&what, &error)),
            Err(panic) => Err(Error::engine(&what, &format!("{PANICKED}{panic}"))),
        }
    }
}

/// How often the records the two databases store are compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// Never.
    Never,
    /// Once, after the last operation.
    AtTheEnd,
    /// After every this many operations that are not reads, and after the
    /// last operation. A read is a read of committed state, of the block or
    /// of the snapshot.
    Every(u64),
}

/// What two engines can differ in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// The `OperationCost` of the operation.
    Cost,
    /// The value the operation returned.
    Result,
    /// The error the operation failed with, or that only one of them failed.
    Error,
    /// The root hash after the operation.
    RootHash,
    /// The `OperationCost` of proving the query.
    ProofCost,
    /// The proof bytes, the error proving failed with, or what the verifier
    /// made of the proof.
    Proof,
    /// The records the databases store.
    Stored,
    /// One engine panicked and the other did not.
    Panic,
    /// One engine could not be observed after the operation and the other
    /// could.
    Observation,
    /// What the candidate's own check of its store found once the case
    /// had ended ([`super::close`]).
    Check,
    /// The candidate's database was to be closed and opened again
    /// behind the operation ([`Behind`]), and the close, the open or
    /// the transaction that is begun behind it failed, or what the
    /// database holds behind the open is not what the reference holds:
    /// the root hash of what is committed, or, with [`Part::Stored`], a
    /// record.
    Opened,
    /// The candidate's commits were to be handed over behind the
    /// operation ([`Behind`]), and the hand-over failed.
    HandedOver,
    /// What a reader beside the candidate's open block was answered
    /// behind an operation ([`Beside`]): one that gives no transaction,
    /// or the transaction that was begun before the block's. It stands
    /// with the part in which the reader's answer differs.
    Beside,
}

impl Part {
    /// The name of the part in a report.
    pub fn name(self) -> &'static str {
        match self {
            Part::Cost => "cost",
            Part::Result => "result",
            Part::Error => "error",
            Part::RootHash => "root hash",
            Part::ProofCost => "proof cost",
            Part::Proof => "proof",
            Part::Stored => "stored records",
            Part::Panic => "panic",
            Part::Observation => "observation",
            Part::Check => "close check",
            Part::Opened => "the store opened again",
            Part::HandedOver => "hand-over",
            Part::Beside => "a reader beside the block",
        }
    }
}

/// The first step of a case two engines answered differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Divergence {
    /// The position of the operation in the case. A finding of the close
    /// check is of the store at the end of the case: its step is that of
    /// the last operation that both engines were given, or 0 where they
    /// were given none ([`Divergence::at_no_operation`]).
    pub step: usize,
    /// Whether the step is of no operation: so only for a finding of the
    /// close check of a case in which the engines were given no
    /// operation. A report names no operation for it.
    pub at_no_operation: bool,
    /// What differs.
    pub parts: Vec<Part>,
    /// What the reference returned, a line for each value.
    pub reference: Vec<String>,
    /// What the candidate returned.
    pub candidate: Vec<String>,
    /// The named open difference a place of which the operation names
    /// ([`Known::family_named`]), where the engines answered it and it
    /// names one: what a report says the step is of. An answer at such a
    /// place that no rule of the family holds is a divergence as one
    /// anywhere else: a write that differs in any part, or a read that
    /// differs in more than its result, its error and its cost
    /// ([`Known::family_of_answer`]).
    pub family: Option<Family>,
}

/// How the line begins that stands for an engine that panicked.
const PANICKED: &str = "panicked: ";

/// How the line begins that stands for an engine that could not be
/// observed.
const NOT_OBSERVED: &str = "not observed: ";

/// How an engine ended a step it did not answer, by the line that stands
/// for it. None for an engine that answered.
fn ended(lines: &[String]) -> Option<&'static str> {
    let first = lines.first()?;
    [PANICKED, NOT_OBSERVED]
        .into_iter()
        .find(|marker| first.starts_with(marker))
}

impl Divergence {
    /// Whether `other`, found on another stream, is this divergence again:
    /// it differs in no part this one does not differ in, and where an
    /// engine panicked or could not be observed, the same engine did. A
    /// divergence behind an open, behind a hand-over or at a reader
    /// beside a block ([`Part::Opened`], [`Part::HandedOver`],
    /// [`Part::Beside`]) shows again only as one of the same: what a
    /// walk over the stored records finds before the open is another
    /// finding.
    pub fn shows_again_as(&self, other: &Divergence) -> bool {
        let behind = |divergence: &Divergence| {
            [Part::Opened, Part::HandedOver, Part::Beside]
                .map(|part| divergence.parts.contains(&part))
        };
        other.parts.iter().all(|part| self.parts.contains(part))
            && behind(self) == behind(other)
            && ended(&self.reference) == ended(&other.reference)
            && ended(&self.candidate) == ended(&other.candidate)
    }

    /// The divergence for a reader: the operation, what differs, and the
    /// lines of the two engines that are not the same. For a finding of
    /// the close check the operation is the last that both engines were
    /// given, and is named so; where they were given none
    /// ([`Divergence::at_no_operation`]), no operation is named.
    pub fn report(&self, case: &Case, reference: &str, candidate: &str) -> Vec<String> {
        let parts: Vec<&str> = self.parts.iter().map(|part| part.name()).collect();
        let place = self.family.map_or(String::new(), |family| {
            format!(", at a place of the open difference: {}", family.name())
        });
        let mut lines = vec![format!(
            "step {} of {}: the engines differ in {}{place}",
            self.step,
            case.ops.len(),
            parts.join(", ")
        )];
        // A finding of the close check is of no operation's answer: its
        // step names the last operation that both engines were given.
        let behind = |part: &Part| matches!(part, Part::Opened | Part::HandedOver | Part::Beside);
        let label = match self.parts.contains(&Part::Check) {
            true => "the last operation given to both engines",
            false if self.parts.iter().any(behind) => "behind the operation",
            false => "operation",
        };
        let op = case.ops.get(self.step).filter(|_| !self.at_no_operation);
        if let Some(op) = op {
            lines.push(format!("  {label}: {}", quoted(op)));
        }
        let pairs = self.reference.len().max(self.candidate.len());
        for index in 0..pairs {
            let (was, is) = (self.reference.get(index), self.candidate.get(index));
            if was == is {
                continue;
            }
            let shared = match (was, is) {
                (Some(was), Some(is)) => was
                    .chars()
                    .zip(is.chars())
                    .take_while(|(was, is)| was == is)
                    .count(),
                _ => 0,
            };
            for (engine, line) in [(reference, was), (candidate, is)] {
                lines.push(match line {
                    Some(line) => format!("  {engine}: {}", around(line, shared)),
                    None => format!("  {engine}: (nothing)"),
                });
            }
        }
        lines
    }
}

/// An operation on one line of printable characters, cut to a readable
/// length.
pub fn quoted(op: &Op) -> String {
    shortened(&one_line(&format!("{op:?}")), LINE_CHARS)
}

/// A line cut to a readable length around the character at `shared`, where
/// it starts to differ from the line it is compared with. What a line
/// begins with says what it holds, so its first word is kept.
fn around(line: &str, shared: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= LINE_CHARS {
        return line.to_string();
    }
    let word = chars
        .iter()
        .position(|character| *character == ' ')
        .map_or(0, |end| end + 1);
    let from = shared.saturating_sub(LINE_CHARS / 4).max(word);
    let to = (from + LINE_CHARS).min(chars.len());
    let mut cut: String = chars[..word].iter().collect();
    if from > word {
        cut.push_str(&format!("…(from character {from}) "));
    }
    cut.extend(&chars[from..to]);
    if to < chars.len() {
        cut.push('…');
    }
    cut
}

/// What a run compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The operations applied to both engines.
    pub steps: u64,
    /// The operations that failed, the same way on both.
    pub failed: u64,
    /// The proofs compared.
    pub proofs: u64,
    /// The times the stored records were compared.
    pub walks: u64,
    /// The records those comparisons read from each engine.
    pub records: u64,
    /// The cases that ended early because both engines panicked or neither
    /// could be observed.
    pub cut_short: u64,
    /// The operations left out of their cases, on both engines, because
    /// they would break the contract of a put that the case keeps
    /// ([`Case::keeps_the_put_contract`](super::case::Case::keeps_the_put_contract)).
    /// They are no steps.
    pub left_out: u64,
    /// What was met of the open differences that are named
    /// ([`super::families`]).
    pub families: Counts,
    /// How often the acts on a tree that keeps flat records met each
    /// state of its keyed children and of its set-up
    /// ([`super::flat_scene`]).
    pub flat: flat_scene::Counts,
    /// How often an operation that the candidate took put a tree that
    /// keeps flat records over a tree of another type
    /// ([`flat_scene::OverAnotherType`]).
    pub flat_over: flat_scene::OverAnotherType,
    /// What the checks of the candidate's store at the ends of the cases
    /// came to ([`super::close`]).
    pub closes: Closes,
    /// The cases that met nothing of a named open difference and were
    /// compared to their end. A fuzzing run counts them, and the two
    /// below, of the cases it did not interrupt.
    pub clean: u64,
    /// The cases that ended at an answer of a named open difference.
    pub ended: u64,
    /// The cases in which something of a named open difference was
    /// passed over: stored records that differ, or an answer at which
    /// no case ends.
    pub passed: u64,
    /// What the reference's own check answered at the end of the cases
    /// that ended at a write which the reference alone took
    /// ([`Family::TakenBelowPlainDelete`]): how often it found nothing,
    /// reported places, and failed.
    pub reference_checks: [u64; 3],
    /// The cases, among those cut short, that ended because the copy
    /// of the reference could not be kept ([`COPY_NOT_KEPT`]). It is a
    /// fault of the runner and of no engine.
    pub broken: u64,
    /// By what the steps were judged.
    pub judged: Judged,
    /// The cases that kept a copy of the reference: those that made a
    /// place at which the reference keeps records that leave with their
    /// element ([`Known::keeps_records`]).
    pub copies: u64,
    /// The operations that were made again for those copies.
    pub copied: u64,
    /// The cases in which the reference's own database ended, at a
    /// write that it refused for a store that does not fit its element
    /// and that its copy took, and went on against the copy alone.
    pub reference_ended: u64,
    /// The steps that a rule which computes the answer took for its
    /// family ([`Family::KeptRecordsCost`],
    /// [`Family::AppendedOverKeptRecords`]), at which the candidate
    /// answered as the copy of the reference that the case keeps.
    pub computed_alike: u64,
    /// The cases that ended at the commit of a block which the
    /// reference took and the writer that keeps nothing refused for a
    /// transaction that read before the last two hand-overs: an open
    /// difference of that writer in a run that sets the size of a
    /// hand-over ([`Side::handing_over_at_a_set_size`]), and in no
    /// other.
    pub read_before_two_hand_overs: u64,
    /// The cases that ended at an operation which the reference took
    /// and the writer that keeps nothing refused for a Merk that no
    /// element hosts, by the name of the refusal: a move that would
    /// leave such a Merk under another prefix than the pages have it
    /// under; a drop or a clear of a tree above such a Merk before the
    /// commit that let it go is handed over; a node written into such
    /// a Merk behind its hand-over. Open differences of that writer.
    pub with_no_host: [u64; 3],
    /// What was done to the candidate's database behind the operations
    /// of the cases, and what the writer over a store on a file
    /// answered.
    pub behind: DoneBehind,
}

/// What a run did to the candidate's database behind the operations of
/// its cases ([`Behind`]), and what the writer over a store on a file
/// counted and refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DoneBehind {
    /// The times the database was closed and opened again.
    pub opens: u64,
    /// Those of them at which the log of the store held a commit, which
    /// the open made into pages.
    pub opens_with_commits: u64,
    /// The commits that the opens made into pages.
    pub commits_made: u64,
    /// The opens that a case drew and the run did not make, because a
    /// snapshot was open on the database.
    pub opens_passed_over: u64,
    /// The hand-overs that were asked for behind a commit: between two
    /// blocks.
    pub hand_overs: u64,
    /// The hand-overs that were asked for inside an open block, by the
    /// kind of the write that they came behind ([`KINDS`]).
    pub hand_overs_inside: [u64; KINDS.len()],
    /// Those of them in a block with an operation up to there that
    /// GroveDB commits by itself ([`met_beside`]).
    pub hand_overs_met_beside: u64,
    /// The hand-overs that made pages and were the second to do so
    /// since the transaction of their block began.
    pub second_hand_overs: u64,
    /// The hand-overs, of all those above, that found no commit to
    /// make.
    pub hand_overs_of_nothing: u64,
    /// How often the writer tried the open of its store behind a
    /// commit (`LigninEngine::unkept_dry_runs`), over every database
    /// of the cases.
    pub dry_runs: u64,
    /// The commits that the writer refused for its log, by the reason
    /// in the order of `lignindb::writer::Unlogged::ALL`, as the writer
    /// counted them over every database of the cases.
    pub unlogged: [u64; 6],
    /// The cases that ended at an operation which the reference took
    /// and the writer over a store on a file refused by a name of
    /// [`REFUSED_ON_A_FILE`], in the order of that list.
    pub refused: [u64; REFUSED_ON_A_FILE.len()],
    /// What the readers beside the candidate's open blocks did.
    pub readers: Readers,
}

/// What the readers beside the candidate's open blocks did in a run
/// ([`Beside`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Readers {
    /// The opens behind which the run did not walk what the engines
    /// store, and left that to the end of the block.
    pub quiet_opens: u64,
    /// The opens behind which a transaction was begun before the
    /// block's.
    pub older: u64,
    /// The looks: each is of a reader that gives no transaction.
    pub looks: u64,
    /// Those of them behind a rollback or an abandoning of the block.
    pub behind_a_rollback: u64,
    /// Those of them in which the transaction that was begun before
    /// the block's read as well.
    pub through_older: u64,
}

impl Readers {
    fn add(&mut self, other: &Readers) {
        self.quiet_opens += other.quiet_opens;
        self.older += other.older;
        self.looks += other.looks;
        self.behind_a_rollback += other.behind_a_rollback;
        self.through_older += other.through_older;
    }
}

impl DoneBehind {
    fn add(&mut self, other: &DoneBehind) {
        self.opens += other.opens;
        self.opens_with_commits += other.opens_with_commits;
        self.commits_made += other.commits_made;
        self.opens_passed_over += other.opens_passed_over;
        self.hand_overs += other.hand_overs;
        let inside = self.hand_overs_inside.iter_mut();
        for (sum, more) in inside.zip(other.hand_overs_inside) {
            *sum += more;
        }
        self.hand_overs_met_beside += other.hand_overs_met_beside;
        self.second_hand_overs += other.second_hand_overs;
        self.hand_overs_of_nothing += other.hand_overs_of_nothing;
        self.dry_runs += other.dry_runs;
        for (sum, more) in self.unlogged.iter_mut().zip(other.unlogged) {
            *sum += more;
        }
        for (sum, more) in self.refused.iter_mut().zip(other.refused) {
            *sum += more;
        }
        self.readers.add(&other.readers);
    }
}

/// By what the steps of a run were judged: the answer that the
/// candidate was held to at each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    /// The reference's: the steps before the case kept a copy of it.
    pub against_the_reference: u64,
    /// The one answer of the reference and of its copy.
    pub against_both: u64,
    /// The copy's alone: the reference answered otherwise, which is
    /// counted for the open difference of the place, or its database
    /// had ended.
    pub against_the_copy: u64,
}

impl Judged {
    fn add(&mut self, other: &Judged) {
        self.against_the_reference += other.against_the_reference;
        self.against_both += other.against_both;
        self.against_the_copy += other.against_the_copy;
    }
}

impl Tally {
    /// Adds what another run compared.
    pub fn add(&mut self, other: &Tally) {
        self.steps += other.steps;
        self.failed += other.failed;
        self.proofs += other.proofs;
        self.walks += other.walks;
        self.records += other.records;
        self.cut_short += other.cut_short;
        self.left_out += other.left_out;
        self.families.add(&other.families);
        self.flat.add(&other.flat);
        self.flat_over.add(&other.flat_over);
        self.closes.add(&other.closes);
        self.clean += other.clean;
        self.ended += other.ended;
        self.passed += other.passed;
        for (sum, more) in self.reference_checks.iter_mut().zip(other.reference_checks) {
            *sum += more;
        }
        self.broken += other.broken;
        self.judged.add(&other.judged);
        self.copies += other.copies;
        self.copied += other.copied;
        self.reference_ended += other.reference_ended;
        self.computed_alike += other.computed_alike;
        self.read_before_two_hand_overs += other.read_before_two_hand_overs;
        for (sum, more) in self.with_no_host.iter_mut().zip(other.with_no_host) {
            *sum += more;
        }
        self.behind.add(&other.behind);
    }

    /// Whether the case of this tally ended at a refusal of LigninDB's
    /// writer that is an open difference of the candidate: of a commit
    /// whose transaction read before the last two hand-overs, for a
    /// Merk that no element hosts, or by a name of
    /// [`REFUSED_ON_A_FILE`].
    pub fn ended_at_a_refusal(&self) -> bool {
        self.read_before_two_hand_overs > 0
            || self.with_no_host != [0; 3]
            || self.behind.refused != [0; REFUSED_ON_A_FILE.len()]
    }

    /// Whether this is the tally of a run in which the writer of
    /// `candidate` was to try the open of its store behind its commits
    /// ([`Side::trying_the_open`]) and no such trial ran. `lignin-diff`
    /// fails such a run of `fuzz` and of `case`: the trial is what can
    /// show a store that an open would make otherwise than the database
    /// that ran where no answer of GroveDB shows it.
    pub fn ran_no_trial<E: StreamEngine>(&self, candidate: &Side<E>) -> bool {
        candidate.tries_the_open() && self.behind.dry_runs == 0
    }
}

/// How the run of a case ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// What was compared.
    pub tally: Tally,
    /// The first step the engines answered differently, if there is one.
    pub divergence: Option<Divergence>,
    /// Why the case ended before its last operation without a divergence:
    /// both engines panicked, or neither could be observed.
    pub cut_short: Option<String>,
    /// The step such a case ended at.
    pub cut_short_at: Option<usize>,
    /// Whether the caller interrupted the run before the last operation.
    pub interrupted: bool,
    /// The named open difference at an answer of which the case ended
    /// before its last operation. It is no divergence.
    pub ended_at: Option<Family>,
    /// The answers the engines gave differently where the case ended at
    /// a named open difference.
    pub ended_with: Option<Divergence>,
    /// The steps that both engines answered alike with an error.
    pub failed_steps: Vec<usize>,
    /// The answers the engines gave differently in the cost of a batch
    /// that removes or replaces a tree over records RocksDB kept, each of
    /// which was passed over ([`Family::KeptRecordsCost`]).
    pub passed_costs: Vec<Divergence>,
    /// The answers of a write below a plain delete that both engines
    /// refused, differently in the cost or the error, each of which was
    /// passed over ([`Family::RefusedBelowPlainDelete`]).
    pub passed_refusals: Vec<Divergence>,
    /// The answers to a read from right to left past the last key of
    /// its subtree that the reference alone gave rows to, each of which
    /// was passed over ([`Family::PastTheLastKey`]).
    pub passed_past_the_last_key: Vec<Divergence>,
    /// The answers to a dump of a tree that keeps flat records and has
    /// a keyed child, each of which was passed over
    /// ([`Family::DumpedBesideNodes`]).
    pub passed_dumps: Vec<Divergence>,
    /// The answers that the reference gave otherwise than its copy and
    /// the candidate, which answered alike ([`super::leaves`]), each
    /// with the open difference that it is counted for, where one names
    /// it. None of them ended its case.
    pub against_the_copy_alone: Vec<Divergence>,
    /// What the reference's own check (`verify_grovedb`) answered in a
    /// case that ended at a write which the reference alone took
    /// ([`Family::TakenBelowPlainDelete`]): asked in the reference's
    /// block right after that write, which the block holds, and before
    /// the block is dropped with the case. The case is not held to it.
    pub reference_check: Option<ReferenceCheck>,
    /// The step after which the case kept a copy of the reference
    /// ([`super::leaves`]): from the next step on the candidate is held
    /// to the copy, and the lines of the reference in a divergence
    /// ([`Run::divergence`]) are the copy's.
    pub copied_at: Option<usize>,
    /// The step at which the reference's own database ended and the
    /// copy took its place.
    pub reference_ended_at: Option<usize>,
    /// The step of the last operation that both engines were given,
    /// where they were given one. An operation that the contract of a
    /// put left out was given to neither.
    pub last_ran: Option<usize>,
}

/// What the reference's own check answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceCheck {
    /// It found nothing.
    Nothing,
    /// It reported places.
    Places,
    /// It failed.
    Failed,
}

impl ReferenceCheck {
    /// What a report says of it.
    pub fn said(self) -> &'static str {
        match self {
            ReferenceCheck::Nothing => "found nothing",
            ReferenceCheck::Places => "reported places",
            ReferenceCheck::Failed => "failed",
        }
    }
}

impl Run {
    /// This run, whose divergence, where it has one, was found right
    /// behind an open of the candidate's database.
    fn behind_an_open(mut self) -> Run {
        if let Some(divergence) = &mut self.divergence {
            divergence.parts.insert(0, Part::Opened);
        }
        self
    }
}

/// Has the commits of LigninDB's writer that are outstanding handed
/// over, and says whether there was one to make: `None` for a database
/// that is not written through that writer.
fn handed_over<E: StreamEngine>(db: &GroveDb<E>) -> Option<Result<bool, String>> {
    let handed = close::on_lignindb(db)?.engine().unkept_hand_over()?;
    Some(handed.map_err(|error| error.to_string()))
}

/// How many commits the open of `db` made into pages: `None` for a
/// database that is not LigninDB's over a store on a file which was
/// opened again.
fn made_by_the_open<E: StreamEngine>(db: &GroveDb<E>) -> Option<u64> {
    let recovered = close::on_lignindb(db)?.engine().unkept_recovered()?;
    Some(recovered.commits)
}

/// Adds to `done` what the writer of `db` counted: for a database that
/// is about to be closed.
fn counted<E: StreamEngine>(db: &GroveDb<E>, done: &mut DoneBehind) {
    let Some(db) = close::on_lignindb(db) else {
        return;
    };
    let engine = db.engine();
    done.dry_runs += engine.unkept_dry_runs().unwrap_or(0);
    if let Some(counts) = engine.unkept_counts() {
        for (sum, count) in done.unlogged.iter_mut().zip(&counts.unlogged) {
            *sum += count.load(std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// What an engine did when it was asked for something: to apply an
/// operation, or to list what it stores.
enum Seen<T> {
    Answered(T),
    Unobserved {
        /// What could not be done.
        what: String,
        /// The engine's message.
        message: String,
    },
    Panicked(String),
}

impl<T> Seen<T> {
    /// The lines that stand for this in a report.
    fn lines(self, answered: impl FnOnce(T) -> Vec<String>) -> Vec<String> {
        match self {
            Seen::Answered(answer) => answered(answer),
            Seen::Unobserved { what, message } => {
                vec![format!("{NOT_OBSERVED}{what}: {message}")]
            }
            Seen::Panicked(panic) => vec![format!("{PANICKED}{panic}")],
        }
    }
}

/// What two engines did with the same request.
enum Both<T> {
    /// Both answered.
    Answered(T, T),
    /// Neither answered, and they failed alike: why.
    Alike(String),
    /// One answered and the other did not, or they failed differently: the
    /// part they differ in and the lines that stand for each.
    Differ(Part, Vec<String>, Vec<String>),
}

/// Sets what the reference did next to what the candidate did.
///
/// Two panics are the same when their messages are, which name the place
/// that panicked. Two failures to observe are the same when the same thing
/// could not be done: the message is an engine's own text.
fn both<T>(was: Seen<T>, is: Seen<T>, answered: impl Fn(T) -> Vec<String>) -> Both<T> {
    match (was, is) {
        (Seen::Answered(was), Seen::Answered(is)) => Both::Answered(was, is),
        (Seen::Panicked(was), Seen::Panicked(is)) if was == is => {
            Both::Alike(format!("both engines panicked: {was}"))
        }
        (
            Seen::Unobserved { what, message },
            Seen::Unobserved {
                what: candidate_what,
                ..
            },
        ) if what == candidate_what => Both::Alike(format!(
            "neither engine could be observed {what}: {message}"
        )),
        (was, is) => {
            let panicked = matches!(was, Seen::Panicked(_)) || matches!(is, Seen::Panicked(_));
            let part = if panicked {
                Part::Panic
            } else {
                Part::Observation
            };
            Both::Differ(part, was.lines(&answered), is.lines(&answered))
        }
    }
}

thread_local! {
    static CATCHING: Cell<bool> = const { Cell::new(false) };
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `body` and returns the message of its panic if it panics. The
/// panic is not printed: a mutated stream may ask for what an engine
/// panics on, and the report says so where it matters.
pub(super) fn catching<T>(body: impl FnOnce() -> T) -> Result<T, String> {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let printing = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if CATCHING.get() {
                PANIC.set(Some(info.to_string()));
            } else {
                printing(info);
            }
        }));
    });
    let nested = CATCHING.replace(true);
    let result = panic::catch_unwind(AssertUnwindSafe(body));
    CATCHING.set(nested);
    result.map_err(|_| {
        PANIC
            .take()
            .map_or("a panic".to_string(), |message| one_line(&message))
    })
}

/// Applies `op` and observes the step.
fn observe<E: StreamEngine>(runner: &mut Runner<'_, E>, op: &Op) -> Seen<Box<Observed>> {
    match catching(|| runner.step(op)) {
        Ok(Ok(observed)) => Seen::Answered(Box::new(observed)),
        Ok(Err(Error::Engine { what, message })) => Seen::Unobserved { what, message },
        Ok(Err(error)) => Seen::Unobserved {
            what: "at this step".to_string(),
            message: error.to_string(),
        },
        Err(panic) => Seen::Panicked(panic),
    }
}

/// How the line of a case begins that ended because the runner's own
/// copy of the reference could not be kept.
pub const BROKEN_IN_THE_INSTRUMENT: &str = "broken in the instrument: ";

/// A fresh database of the reference's engine in a directory of its
/// own, which is removed when it is dropped, or why there is none.
type Fresh<'a, E> = dyn Fn() -> Result<(tempfile::TempDir, GroveDb<E>), String> + 'a;

/// What a database was given before a step of a case, in its order: the
/// operations of the case that the run made, each as the case has it,
/// those that the engine refused among them, the steps on undo scopes
/// and on savepoints, and what commits beside the block; and the reads
/// that the run made of its own, each where the run made it. An
/// operation that the run left out, for the contract of a put, was
/// given to neither engine and is not among them.
type Given<'a> = [Cow<'a, Op>];

/// What `runner` observes of `op`, its step and its remarks, or why it
/// observes nothing.
fn asked_of<E: StreamEngine>(runner: &mut Runner<'_, E>, op: &Op) -> Result<Observed, String> {
    match catching(|| runner.step(op)) {
        Ok(Ok(observed)) => Ok(observed),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => Err(format!("{PANICKED}{panic}")),
    }
}

/// Makes again on `db`, a fresh database, what a database was given
/// before a step of a case, and hands on the runner that made it: a
/// copy of that database at the step. Each operation is made as it was
/// given and in its order, and has to be observed, as each was by the
/// run that reached the step. `made` counts those that were.
fn made_again<'c, E: StreamEngine>(
    db: &'c GroveDb<E>,
    given: &Given<'_>,
    grove_version: &'c grovedb_version::version::GroveVersion,
    made: &mut u64,
) -> Result<Runner<'c, E>, String> {
    let mut runner = Runner::new(db, grove_version).map_err(|error| error.to_string())?;
    for (at, op) in given.iter().enumerate() {
        asked_of(&mut runner, op).map_err(|why| {
            format!("the operation given as number {at} could not be made again: {why}")
        })?;
        *made += 1;
    }
    Ok(runner)
}

/// The root hash that `db` answers a reader that gives no transaction,
/// or the lines of a divergence that say why it answered none.
fn root_with_none<E: StreamEngine>(
    db: &GroveDb<E>,
    version: &grovedb_version::version::GroveVersion,
) -> Result<[u8; 32], Vec<String>> {
    match catching(|| db.root_hash(None, version).unwrap()) {
        Ok(Ok(hash)) => Ok(hash),
        Ok(Err(error)) => Err(vec![error.to_string()]),
        Err(panic) => Err(vec![format!("{PANICKED}{panic}")]),
    }
}

/// Lists the records a database stores, as the transaction `through`
/// sees them, or with none as a reader sees them that gives no
/// transaction.
fn walk<'db, E: StreamEngine>(
    db: &'db GroveDb<E>,
    through: Option<&Tx<'db, E>>,
    case: &Case,
    before: &BTreeSet<Place>,
    by_both_cursors: bool,
) -> Seen<Listing> {
    let listed = catching(|| {
        let version = case.grove_version;
        match (through, by_both_cursors) {
            (Some(through), true) => stored_by_both_cursors(db, through, version, before),
            (Some(through), false) => stored(db, through, version, before),
            (None, both) => stored_with_none(db, version, before, both),
        }
    });
    match listed {
        Ok(Ok(listing)) => Seen::Answered(listing),
        Ok(Err(message)) => Seen::Unobserved {
            what: "listing what is stored".to_string(),
            message,
        },
        Err(panic) => Seen::Panicked(panic),
    }
}

/// What a candidate stores, listed for a comparison: the places that
/// the comparison before handed on, which are taken out of `places`
/// and by which it is listed, and the listing.
fn listed<'db, E: StreamEngine>(
    (db, runner): (&'db GroveDb<E>, &Runner<'db, E>),
    case: &Case,
    places: &mut BTreeSet<Place>,
    by_both_cursors: bool,
) -> (BTreeSet<Place>, Seen<Listing>) {
    let before = std::mem::take(places);
    let block = Some(runner.transactions().block());
    let listing = walk(db, block, case, &before, by_both_cursors);
    (before, listing)
}

/// The parts in which two steps differ.
pub fn differences(reference: &Step, candidate: &Step) -> Vec<Part> {
    // Every field by name, so that a field a step gains is compared or
    // does not compile.
    let Step {
        cost,
        outcome,
        root_hash,
        proof,
    } = reference;
    let mut parts = Vec::new();
    if *cost != candidate.cost {
        parts.push(Part::Cost);
    }
    match (outcome, &candidate.outcome) {
        (Outcome::Returned(was), Outcome::Returned(is)) if was == is => {}
        (Outcome::Returned(_), Outcome::Returned(_)) => parts.push(Part::Result),
        (Outcome::Failed(was), Outcome::Failed(is)) if was == is => {}
        _ => parts.push(Part::Error),
    }
    if *root_hash != candidate.root_hash {
        parts.push(Part::RootHash);
    }
    match (proof, &candidate.proof) {
        (Some(Proof { cost, proved }), Some(is)) => {
            if *cost != is.cost {
                parts.push(Part::ProofCost);
            }
            if *proved != is.proved {
                parts.push(Part::Proof);
            }
        }
        (None, None) => {}
        _ => parts.push(Part::Proof),
    }
    parts
}

/// The values of a step with the messages of its errors, a line each.
fn lines(observed: &Observed) -> Vec<String> {
    let mut lines = observed.step.detail();
    lines.extend(observed.remarks.iter().map(|remark| format!("# {remark}")));
    lines
}

/// Whether an operation only reads, whatever it reads through: what is
/// stored is what it was before.
fn reads(op: &Op) -> bool {
    matches!(
        op,
        Op::Read(_) | Op::Transaction(TransactionOp::SnapshotRead(_) | TransactionOp::BlockRead(_))
    )
}

/// Runs `case` on a fresh database of each engine, under `scratch`, and
/// compares them after every step. `interrupted` is asked before each
/// operation and ends the run when it says so.
///
/// Where the candidate is LigninDB's engine, a run that found no
/// divergence ends with the candidate's own check of its store
/// ([`super::close`]), wherever it ended: at the last operation of the
/// case, at a named open difference, cut short, interrupted, or with no
/// operation at all. What the check finds is a divergence at the last
/// step that was compared, or at step 0 where none was.
///
/// Call it on a thread with a stack of
/// [`STACK_BYTES`](crate::golden::run::STACK_BYTES).
pub fn run<A: StreamEngine, B: StreamEngine>(
    case: &Case,
    reference: &Side<A>,
    candidate: &Side<B>,
    scratch: &Path,
    stored_check: Stored,
    interrupted: &dyn Fn() -> bool,
) -> Result<Run, Error> {
    let dir = tempfile::Builder::new()
        .prefix("lignin-diff-")
        .tempdir_in(scratch)
        .map_err(|error| Error::io(scratch, &error))?;
    let reference_db = reference.open(&dir.path().join("reference"))?;
    let candidate_dir = dir.path().join("candidate");
    // The candidate's database: the run closes it and opens it again
    // where the case says so, and leaves here the one it ended with.
    let mut candidate_db = Some(candidate.open(&candidate_dir)?);
    let grove_version = case.grove_version;
    if let Some(candidate_db) = &candidate_db {
        close::opened(candidate_db, grove_version);
    }
    let fresh = || -> Result<(tempfile::TempDir, GroveDb<A>), String> {
        let at = tempfile::Builder::new()
            .prefix("copy-")
            .tempdir_in(dir.path())
            .map_err(|error| error.to_string())?;
        let copy = reference
            .open(at.path())
            .map_err(|error| error.to_string())?;
        Ok((at, copy))
    };
    // The copy of the reference, once the case keeps one.
    let copy: OnceCell<(tempfile::TempDir, GroveDb<A>)> = OnceCell::new();
    let rule = reference.copied_with.map_or_else(Rule::new, Rule::with);
    let mut run = compared(
        case,
        (&reference_db, &fresh, reference.planted.as_deref()),
        (&mut candidate_db, candidate, &candidate_dir),
        (&copy, rule),
        stored_check,
        interrupted,
    )?;
    // A database that did not open again left none: the run has the
    // divergence of that open.
    let Some(candidate_db) = candidate_db else {
        return Ok(run);
    };
    counted(&candidate_db, &mut run.tally.behind);
    if let Some(seen) = &candidate.seen {
        seen(&candidate_db);
    }
    if run.divergence.is_none() {
        // A finding of the check is at the step at which the case ended
        // at a named difference, and else at the last operation that
        // both engines were given.
        let at = match &run.ended_with {
            Some(ended) => Some(ended.step),
            None => run.last_ran,
        };
        // Where the reference's own database ended, its copy is what
        // the candidate's store is held against.
        let held_against = match (run.reference_ended_at, copy.get()) {
            (Some(_), Some((_, copy))) => copy,
            _ => &reference_db,
        };
        let checked = catching(|| close::check(held_against, &candidate_db, grove_version));
        let wanting = match checked {
            Ok(Ok(closes)) => {
                run.tally.closes = closes;
                None
            }
            Ok(Err(wanting)) => Some((wanting.reference, wanting.candidate)),
            Err(panic) => {
                let expected = "no finding is expected of the candidate's store".to_string();
                Some((vec![expected], vec![format!("{PANICKED}{panic}")]))
            }
        };
        if let Some((reference, candidate)) = wanting {
            run.divergence = Some(Divergence {
                step: at.unwrap_or(0),
                at_no_operation: at.is_none(),
                parts: vec![Part::Check],
                reference,
                candidate,
                family: None,
            });
        }
    }
    // The close of a debug build checks the candidate's store again, and
    // panics on what it finds. A divergence stands: the one of the check
    // above, and one of a step that left the store unsound.
    if run.divergence.is_some() {
        let _ = catching(move || drop(candidate_db));
    }
    Ok(run)
}

/// Whether the writer that keeps nothing has, on `grove_version`, the
/// open difference of a child put beside a child tree that holds an
/// element ([`Family::ChildBesideAChildTree`]): on the grove versions
/// 1 to 3, which take a keyed child under a tree that keeps flat
/// records.
fn the_writer_refuses_a_child_beside(
    grove_version: &grovedb_version::version::GroveVersion,
) -> bool {
    grove_version.protocol_version <= 3
}

/// The words of the refusal of a commit whose transaction read before
/// more hand-overs than it has the pages of, by the writer that keeps
/// nothing (`lignindb::writer::Txn::commit`): it is given the pages of
/// eight between two of its operations.
const READ_BEFORE_TWO_HAND_OVERS: &str =
    "the transaction holds nodes that it read before more hand-overs than it has the pages of";

/// Whether the engines answered `op` as RocksDB and the writer that
/// keeps nothing answer the commit of a block whose transaction read
/// before the last two hand-overs
/// ([`Tally::read_before_two_hand_overs`]): `op` is the commit of the
/// block, `reference` took it, and `candidate` refused it, with the
/// words of that refusal among its remarks `said`. Only with `sized`:
/// the candidate is that writer, in a run that sets the size at which
/// it hands over.
fn refused_over_two_hand_overs(
    sized: bool,
    op: &Op,
    reference: &Step,
    candidate: &Step,
    said: &[String],
) -> bool {
    sized
        && matches!(op, Op::Commit)
        && !reference.failed()
        && candidate.failed()
        && said
            .iter()
            .any(|remark| remark.contains(READ_BEFORE_TWO_HAND_OVERS))
}

/// The words of the three refusals of a commit by the writer that
/// keeps nothing for a Merk that no element hosts
/// (`lignindb::writer::Txn::commit`), in the order of
/// [`Tally::with_no_host`].
const WITH_NO_HOST: [&str; 3] = [
    "is hosted by no element, and a move brought it under that prefix",
    "is dropped or cleared, and no element hosts that Merk",
    "which no element hosts, behind its hand-over",
];

/// Which of the three refusals for a Merk that no element hosts
/// ([`Tally::with_no_host`]) the writer that keeps nothing answered an
/// operation with, where the reference took the operation: by the
/// words of the refusal among the candidate's remarks `said`. Only
/// with `keeps_nothing`: the candidate is that writer.
fn refused_with_no_host(
    keeps_nothing: bool,
    reference: &Step,
    candidate: &Step,
    said: &[String],
) -> Option<usize> {
    if !keeps_nothing || reference.failed() || !candidate.failed() {
        return None;
    }
    let named = |words: &&str| said.iter().any(|remark| remark.contains(*words));
    WITH_NO_HOST.iter().position(named)
}

/// Which refusal of the writer over a store on a file
/// ([`REFUSED_ON_A_FILE`]) the candidate answered an operation with,
/// where the reference took the operation: by the words of the refusal
/// among the candidate's remarks `said`. Only with `on_a_file`: the
/// candidate is that writer.
fn refused_on_a_file(
    on_a_file: bool,
    reference: &Step,
    candidate: &Step,
    said: &[String],
) -> Option<usize> {
    if !on_a_file || reference.failed() || !candidate.failed() {
        return None;
    }
    REFUSED_ON_A_FILE.iter().position(|reason| {
        let words = format!("{NOT_YET_ON_A_FILE}{reason}");
        said.iter().any(|remark| remark.contains(&words))
    })
}

/// The steps of [`run`], on the two databases it opened.
fn compared<'db, A: StreamEngine, B: StreamEngine>(
    case: &Case,
    reference: (&'db GroveDb<A>, &Fresh<'_, A>, Option<&Planted<A>>),
    candidate: (&mut Option<GroveDb<B>>, &Side<B>, &Path),
    copy: (&'db OnceCell<(tempfile::TempDir, GroveDb<A>)>, Rule),
    stored_check: Stored,
    interrupted: &dyn Fn() -> bool,
) -> Result<Run, Error> {
    let (mut reference_db, fresh, planted_in_the_reference) = reference;
    // The candidate's database is in a slot of the caller's. Where the
    // case says so behind an operation, the run closes it and opens
    // another in its place, and the caller has the one the run left.
    // Nothing that outlasts a step holds the database or its runner but
    // the two variables below, which an open gives anew.
    let (slot, side, candidate_dir) = candidate;
    let (planted, sets_the_size) = (side.planted.as_deref(), side.sets_the_size());
    let (keeps_nothing, by_both_cursors) = (side.keeps_nothing, side.both_cursors);
    let (copy, mut rule) = copy;
    let held_to_a_copy = side.held_to_a_copy;
    let mut reference_runner = Runner::new(reference_db, case.grove_version)?;
    let mut candidate_db: &GroveDb<B> = slot.as_ref().expect("the candidate's database is open");
    let mut candidate_runner = Runner::new(candidate_db, case.grove_version)?;
    // The copy of the reference that has lost what leaves with an
    // element (`super::leaves`), from the first step that made a place
    // at which the reference keeps such records: it runs beside the
    // two, the candidate is held to it, and the reference counts the
    // open difference.
    let mut copy_runner: Option<Runner<'db, A>> = None;
    // Whether the reference's own database has ended and the copy has
    // taken its place: `reference_db` and `reference_runner` are the
    // copy's then, and the rule is around each of its steps.
    let mut by_the_copy_alone = false;
    let copied_at: Cell<Option<usize>> = Cell::new(None);
    let reference_ended_at: Cell<Option<usize>> = Cell::new(None);
    // The subtrees that stay stored on the copy under a key which a
    // record of their tree took, the tree being gone
    // (`Family::UnderARecordKey`).
    let mut under_record_keys: Vec<Vec<Vec<u8>>> = Vec::new();
    // That family is asked only where the candidate is the writer that
    // keeps nothing and the scene of the case has such trees.
    let names_record_keys = keeps_nothing && case.flat_under_record_keys;

    let mut tally = Tally::default();
    let mut writes = 0u64;
    // The subtrees the last walk handed on: the ones it reached, and the
    // ones a pending drop kept it from looking at (`super::state`).
    let mut places: BTreeSet<Place> = BTreeSet::new();
    // The places of the named open differences that the case has made.
    let mut known = Known::default();
    // The trees of the scene of trees that keep flat records.
    let mut watch = Watch::default();
    // The trees that a clear emptied of their records, for the count of
    // trees that keep flat records put over a tree of another type.
    let mut cleared = ClearedOfRecords::default();
    let failed_steps = std::cell::RefCell::new(Vec::new());
    let last_ran = std::cell::Cell::new(None::<usize>);
    let passed_costs = std::cell::RefCell::new(Vec::new());
    let passed_refusals = std::cell::RefCell::new(Vec::new());
    let passed_past_the_last_key = std::cell::RefCell::new(Vec::new());
    let passed_dumps = std::cell::RefCell::new(Vec::new());
    let against_the_copy_alone = std::cell::RefCell::new(Vec::new());
    let ended = |tally, divergence, cut_short: Option<(usize, String)>, interrupted| {
        Ok(Run {
            tally,
            divergence,
            cut_short_at: cut_short.as_ref().map(|(step, _)| *step),
            cut_short: cut_short.map(|(step, why)| format!("at step {step}, {why}")),
            interrupted,
            ended_at: None,
            ended_with: None,
            failed_steps: failed_steps.take(),
            passed_costs: passed_costs.take(),
            passed_refusals: passed_refusals.take(),
            passed_past_the_last_key: passed_past_the_last_key.take(),
            passed_dumps: passed_dumps.take(),
            against_the_copy_alone: against_the_copy_alone.take(),
            reference_check: None,
            copied_at: copied_at.get(),
            reference_ended_at: reference_ended_at.get(),
            last_ran: last_ran.get(),
        })
    };
    // The case ends at an answer of a named open difference.
    let at_a_family = |tally, ended_with: Divergence, reference_check| {
        Ok(Run {
            tally,
            divergence: None,
            cut_short: None,
            cut_short_at: None,
            interrupted: false,
            ended_at: ended_with.family,
            ended_with: Some(ended_with),
            failed_steps: failed_steps.take(),
            passed_costs: passed_costs.take(),
            passed_refusals: passed_refusals.take(),
            passed_past_the_last_key: passed_past_the_last_key.take(),
            passed_dumps: passed_dumps.take(),
            against_the_copy_alone: against_the_copy_alone.take(),
            reference_check,
            copied_at: copied_at.get(),
            reference_ended_at: reference_ended_at.get(),
            last_ran: last_ran.get(),
        })
    };
    let diverged = |tally, step, parts, reference, candidate, family| {
        let divergence = Divergence {
            step,
            parts,
            reference,
            candidate,
            family,
            at_no_operation: false,
        };
        ended(tally, Some(divergence), None, false)
    };
    let cut_short = |mut tally: Tally, step: usize, why: String| {
        tally.cut_short = 1;
        ended(tally, None, Some((step, why)), false)
    };
    // The runner's own copy of the reference could not be kept: the
    // case ends, cut short, by a name of its own.
    let broken = |mut tally: Tally, step: usize, why: String| {
        tally.broken = 1;
        cut_short(tally, step, format!("{BROKEN_IN_THE_INSTRUMENT}{why}"))
    };
    // Walks what both engines store at `step` and compares it, but for
    // the records of a named open difference: what ends the run there,
    // if anything does. The candidate's records are given, as they
    // were listed by the places that are given with them ([`listed`]).
    //
    // With `reader` the candidate's records are those that a reader
    // beside its block listed: the reference and its copy are then
    // read with no transaction, what differs is of that reader
    // ([`Part::Beside`]), and the places stay as the last walk left
    // them. No walk and no record is counted for it; what it passes
    // over of a named open difference is counted for that family as a
    // walk's is.
    let walked = |tally: &mut Tally,
                  known: &mut Known,
                  places: &mut BTreeSet<Place>,
                  step: usize,
                  (reference_db, reference_runner): (&'db GroveDb<A>, &Runner<'db, A>),
                  (before, is): (BTreeSet<Place>, Seen<Listing>),
                  (copy, alone, under_record_keys): OfTheCopy<'_, 'db, A>,
                  reader: bool|
     -> Option<Result<Run, Error>> {
        let parts = |part: Part| match reader {
            true => vec![Part::Beside, part],
            false => vec![part],
        };
        // A candidate that writes through the writer that keeps nothing
        // has to show every record of a tree that keeps flat records
        // through the cursor of flat records, as the reference does: the
        // data of such a tree that holds a node is listed by both
        // cursors. So it is for a candidate that is told so.
        let block = (!reader).then(|| reference_runner.transactions().block());
        let was = walk(reference_db, block, case, &before, by_both_cursors);
        let listed = |listing: Listing| vec![format!("{} records", listing.records.len())];
        let (was, is) = match both(was, is, listed) {
            Both::Answered(was, is) => (was, is),
            Both::Alike(why) => return Some(cut_short(*tally, step, why)),
            Both::Differ(part, was, is) => {
                return Some(diverged(*tally, step, parts(part), was, is, None));
            }
        };
        if !reader {
            tally.walks += 1;
            tally.records += was.records.len() as u64;
        }
        // The copy stands in the reference's place: what it stores is
        // what the candidate has to store, everywhere.
        if alone {
            let (found, there) = against_the_copy(&was.records, &is.records, under_record_keys);
            if there {
                known.stored_differs(Family::UnderARecordKey, case.seed);
            }
            tally.families = known.counts();
            if let Some((was, is)) = found {
                return Some(diverged(*tally, step, parts(Part::Stored), was, is, None));
            }
            if !reader {
                *places = was.handed_on();
            }
            return None;
        }
        // The records of a subtree of a named open difference are counted
        // where they differ, and not compared.
        let (compared_was, compared_is) = known.passed_over(case.seed, &was.records, &is.records);
        tally.families = known.counts();
        if let Some((was, is)) = first_difference(&compared_was, &compared_is) {
            let text = |record: Option<&Record>| {
                vec![record.map_or("no further record".to_string(), Record::text)]
            };
            let (was, is) = (text(was), text(is));
            return Some(diverged(*tally, step, parts(Part::Stored), was, is, None));
        }
        // The copy runs beside the two: what it stores is compared with
        // what the candidate stores, also in the subtrees that the
        // comparison with the reference passed over.
        if let Some((copy_db, copy_runner)) = copy {
            let block = (!reader).then(|| copy_runner.transactions().block());
            let held = walk(copy_db, block, case, &before, by_both_cursors);
            let Seen::Answered(held) = held else {
                let why = format!("{COPY_NOT_KEPT}what it stores could not be listed");
                return Some(broken(*tally, step, why));
            };
            let (found, there) = against_the_copy(&held.records, &is.records, under_record_keys);
            if there {
                known.stored_differs(Family::UnderARecordKey, case.seed);
                tally.families = known.counts();
            }
            if let Some((was, is)) = found {
                return Some(diverged(*tally, step, parts(Part::Stored), was, is, None));
            }
        }
        if !reader {
            *places = was.handed_on();
        }
        None
    };
    // The root hash of each engine after the last operation that has
    // one.
    let mut roots: (Option<[u8; 32]>, Option<[u8; 32]>) = (None, None);
    // What the reference was given so far, in its order: the operations
    // of the case that were not left out, and the dumps that the run
    // made of its own. A copy of the reference is given the same.
    let mut given: Vec<Cow<'_, Op>> = Vec::new();
    // How many hand-overs the run made since the transaction of the
    // candidate's block began.
    let mut handed = 0u32;
    // The transaction that was begun in the candidate's database before
    // its block's, behind an open of which the case says so.
    let mut older = None;
    // Whether the run has left a walk of what is stored to the end of
    // the candidate's block: the open that began the block was quiet.
    let mut owed = false;
    for step in 0..=case.ops.len() {
        // What the case does to the candidate's database behind the
        // operation before this one, where the candidate is one that
        // takes it.
        let before = step.checked_sub(1);
        let done = before.map_or(Behind::Nothing, |before| case.behind(before));
        let done = match side.opens_again {
            true => done,
            false => Behind::Nothing,
        };
        // What the case says of the readers beside the candidate's
        // block behind that operation, for such a candidate.
        let said = match (side.opens_again, before) {
            (true, Some(before)) => case.beside(before),
            _ => Beside::default(),
        };
        if step == case.ops.len() && done == Behind::Nothing && !said.looks {
            break;
        }
        tally.families = known.counts();
        if interrupted() {
            return ended(tally, None, None, true);
        }
        // A commit and an abandoned block are followed by the
        // transaction of the next block: what is done behind them is
        // of that transaction.
        let begins = |op: &Op| matches!(op, Op::Commit | Op::Transaction(TransactionOp::Abandon));
        if before.is_some_and(|before| begins(&case.ops[before])) {
            handed = 0;
        }
        // The readers beside the candidate's block, where the case says
        // that they look behind that operation: one that gives no
        // transaction, and the transaction that was begun before the
        // block's where there is one. Each is answered what is
        // committed, and is held to the reference as a walk holds the
        // block, with the reference read through no transaction.
        if let (Some(before), true) = (before, said.looks) {
            let readers = &mut tally.behind.readers;
            readers.looks += 1;
            readers.behind_a_rollback += u64::from(case.ops[before].ends_transaction());
            readers.through_older += u64::from(older.is_some());
            let version = case.grove_version;
            let was = root_with_none(reference_db, version);
            let is = root_with_none(candidate_db, version);
            if was != is {
                let line = |hash: Result<[u8; 32], Vec<String>>| match hash {
                    Ok(hash) => vec![format!("root hash {}", hex::encode(hash))],
                    Err(why) => why,
                };
                let parts = vec![Part::Beside, Part::RootHash];
                return diverged(tally, before, parts, line(was), line(is), None);
            }
            let listings = [
                Some(walk(candidate_db, None, case, &places, by_both_cursors)),
                (older.as_ref())
                    .map(|older| walk(candidate_db, Some(older), case, &places, by_both_cursors)),
            ];
            for listing in listings.into_iter().flatten() {
                let reference = (reference_db, &reference_runner);
                let beside = match (copy_runner.as_ref(), copy.get()) {
                    (Some(runner), Some((_, db))) => Some((db, runner)),
                    _ => None,
                };
                let named = names_record_keys.then_some(under_record_keys.as_slice());
                let listed_by = places.clone();
                let looked = walked(
                    &mut tally,
                    &mut known,
                    &mut places,
                    before,
                    reference,
                    (listed_by, listing),
                    (beside, by_the_copy_alone, named),
                    true,
                );
                if let Some(ended) = looked {
                    return ended;
                }
            }
        }
        if let (Some(before), true) = (before, done.hands_over()) {
            // No transaction that was begun before the block's is open
            // beside a hand-over.
            older = None;
            let failed = match catching(|| handed_over(candidate_db)) {
                // The engine of another candidate hands nothing over.
                Ok(None) => None,
                Ok(Some(Ok(made))) => {
                    let done = &mut tally.behind;
                    // A hand-over that finds no commit to make leaves the
                    // writer where it was: it is none that a transaction
                    // can be over.
                    handed += u32::from(made);
                    match kind_of(&case.ops[before]) {
                        Some(kind) => {
                            done.hand_overs_inside[kind] += 1;
                            done.hand_overs_met_beside += u64::from(met_beside(&case.ops, before));
                        }
                        None => done.hand_overs += 1,
                    }
                    done.second_hand_overs += u64::from(made && handed == 2);
                    done.hand_overs_of_nothing += u64::from(!made);
                    None
                }
                Ok(Some(Err(why))) => Some(why),
                Err(panic) => Some(format!("{PANICKED}{panic}")),
            };
            if let Some(why) = failed {
                let expected = "a hand-over of the commits that are outstanding".to_string();
                let parts = vec![Part::HandedOver];
                return diverged(tally, before, parts, vec![expected], vec![why], None);
            }
        }
        // A snapshot is a transaction of the database, which a close
        // would end for the candidate alone: the open is not made.
        let snapshot = candidate_runner.transactions().snapshot().is_some();
        if done.opens() && snapshot {
            tally.behind.opens_passed_over += 1;
        } else if let (Some(before), true) = (before, done.opens()) {
            let version = case.grove_version;
            counted(candidate_db, &mut tally.behind);
            if let Some(seen) = &side.seen {
                seen(candidate_db);
            }
            // The transaction of the block that follows holds nothing:
            // it goes with the runner. The close of a debug build checks
            // the store, and panics on what it finds: a panic of either
            // end is the candidate's answer to the close. The database
            // leaves its slot whatever the runner's end did, so nothing
            // of it is counted or shown a second time.
            let ended = catching(move || {
                drop(older);
                drop(candidate_runner)
            });
            let closed = catching(|| drop(slot.take()));
            let closed = ended.and(closed);
            let opened = closed.and_then(|()| catching(|| (side.open)(candidate_dir)));
            let opened = match opened {
                Ok(Ok(db)) => Ok(db),
                Ok(Err(error)) => Err(error.to_string()),
                Err(panic) => Err(format!("{PANICKED}{panic}")),
            };
            let expected = || vec!["a database that is opened again".to_string()];
            match opened {
                Ok(db) => *slot = Some(db),
                Err(why) => {
                    return diverged(
                        tally,
                        before,
                        vec![Part::Opened],
                        expected(),
                        vec![why],
                        None,
                    );
                }
            }
            candidate_db = slot.as_ref().expect("the database that was opened");
            // The database is open, whatever comes of the transaction
            // that is begun in it.
            handed = 0;
            tally.behind.opens += 1;
            let made = made_by_the_open(candidate_db).unwrap_or(0);
            tally.behind.opens_with_commits += u64::from(made > 0);
            tally.behind.commits_made += made;
            // A transaction that is begun before the block's, where the
            // case says so: a reader beside the block reads through it.
            let begun = catching(|| said.older.then(|| candidate_db.start_transaction()));
            older = match begun {
                Ok(begun) => begun,
                Err(panic) => {
                    let why = vec![format!("{PANICKED}{panic}")];
                    return diverged(tally, before, vec![Part::Opened], expected(), why, None);
                }
            };
            tally.behind.readers.older += u64::from(older.is_some());
            // The transaction of the block is one of the database that
            // was opened.
            let began = catching(|| {
                close::opened(candidate_db, version);
                Runner::new(candidate_db, version).map_err(|error| error.to_string())
            });
            candidate_runner = match began {
                Ok(Ok(runner)) => runner,
                Ok(Err(why)) => {
                    let why = vec![why];
                    return diverged(tally, before, vec![Part::Opened], expected(), why, None);
                }
                Err(panic) => {
                    let why = vec![format!("{PANICKED}{panic}")];
                    return diverged(tally, before, vec![Part::Opened], expected(), why, None);
                }
            };
            // The root hash of what is committed: the reference's is
            // that of a database which was never closed.
            let root = |hash: grovedb_costs::CostResult<[u8; 32], grovedb::Error>| {
                hash.unwrap().map_err(|error| error.to_string())
            };
            let was = catching(|| root(reference_db.root_hash(None, version)));
            let is = catching(|| root(candidate_db.root_hash(None, version)));
            if was != is {
                let line = |hash: Result<Result<[u8; 32], String>, String>| match hash {
                    Ok(Ok(hash)) => vec![format!("root hash {}", hex::encode(hash))],
                    Ok(Err(why)) => vec![why],
                    Err(panic) => vec![format!("{PANICKED}{panic}")],
                };
                let parts = vec![Part::Opened, Part::RootHash];
                return diverged(tally, before, parts, line(was), line(is), None);
            }
            // What is stored, where the run compares it as it goes, and
            // behind the last operation where it compares it at the end.
            let due = match stored_check {
                Stored::Never => false,
                Stored::AtTheEnd => step == case.ops.len(),
                Stored::Every(_) => true,
            };
            // A quiet open: the walk that is due here is left to the
            // commit of the block that the open begins, to where that
            // block is abandoned, or to the last operation of the case,
            // so that the first that reads a tree in this database can
            // be a write of the block. A run that ends before makes
            // none.
            let quiet = said.quiet && step < case.ops.len();
            tally.behind.readers.quiet_opens += u64::from(quiet);
            owed = quiet && due;
            let due = due && !quiet;
            if due {
                let reference = (reference_db, &reference_runner);
                let beside = match (copy_runner.as_ref(), copy.get()) {
                    (Some(runner), Some((_, db))) => Some((db, runner)),
                    _ => None,
                };
                let named = names_record_keys.then_some(under_record_keys.as_slice());
                let of_the_candidate = (candidate_db, &candidate_runner);
                let listing = listed(of_the_candidate, case, &mut places, by_both_cursors);
                let behind_the_open = walked(
                    &mut tally,
                    &mut known,
                    &mut places,
                    before,
                    reference,
                    listing,
                    (beside, by_the_copy_alone, named),
                    false,
                );
                if let Some(ended) = behind_the_open {
                    return ended.map(Run::behind_an_open);
                }
            }
        }
        let Some(op) = case.ops.get(step) else {
            break;
        };
        // The transaction that was begun before the candidate's block
        // is let go before the block's commit, and before a commit
        // beside the block.
        if matches!(op, Op::Commit) || op.commits_beside_the_block() {
            older = None;
        }
        if let Some(planted) = planted_in_the_reference {
            planted(reference_db, reference_runner.transactions().block(), step);
        }
        if let Some(planted) = planted {
            planted(candidate_db, candidate_runner.transactions().block(), step);
        }
        // The walk that the case says behind this operation
        // ([`Beside::walks`]), for a candidate whose readers it names.
        let walk_said = side.opens_again && case.beside(step).walks;
        // An operation that would break the contract of a put that the
        // case keeps is left out on both engines, as the reference's
        // block stands before it. Where it is the last, or the case
        // says a walk behind it, what is stored is still compared. The
        // scene of a tree first touched behind an open is of an element
        // over a tree that holds one: a case that took it is given a
        // direct insert, or a batch of puts alone, that writes at that
        // scene's tree or below it and nowhere else.
        if case.keeps_the_put_contract {
            let breaks = catching(|| {
                let block = reference_runner.transactions().block();
                breaks_the_put_contract(reference_db, block, op, case.grove_version)
            });
            let of_the_scene = (case.scene)
                .is_some_and(|(scene, _)| scene == Scene::FlatBehindAnOpen)
                && writes_the_first_touched_tree(op);
            if breaks.unwrap_or(false) && !of_the_scene {
                tally.left_out += 1;
                let last = step + 1 == case.ops.len();
                if (last || walk_said) && !matches!(stored_check, Stored::Never) {
                    let reference = (reference_db, &reference_runner);
                    let beside = match (copy_runner.as_ref(), copy.get()) {
                        (Some(runner), Some((_, db))) => Some((db, runner)),
                        _ => None,
                    };
                    let named = names_record_keys.then_some(under_record_keys.as_slice());
                    let of_the_candidate = (candidate_db, &candidate_runner);
                    let listing = listed(of_the_candidate, case, &mut places, by_both_cursors);
                    let at_the_end = walked(
                        &mut tally,
                        &mut known,
                        &mut places,
                        step,
                        reference,
                        listing,
                        (beside, by_the_copy_alone, named),
                        false,
                    );
                    if let Some(ended) = at_the_end {
                        return ended;
                    }
                }
                continue;
            }
        }
        // Asked of the reference before the operation: a read of its
        // block's state, which changes nothing.
        let (
            over,
            over_indexed,
            under_an_insert_only,
            plain_deletes,
            root_delete,
            looked,
            below_plain_deletes,
            below_over,
            under_a_dedicated_insert,
        ) = catching(|| {
            let (db, version) = (reference_db, case.grove_version);
            let block = reference_runner.transactions().block();
            let candidate = (candidate_db, candidate_runner.transactions().block());
            let looked = known.looked_through((db, block), candidate, op, version);
            let plain_deletes = Known::trees_under_a_plain_delete(db, block, op, version);
            let below_plain_deletes = Known::records_below(db, block, &plain_deletes, version);
            let over = Known::trees_under(db, block, op, version);
            let below_over = Known::records_below(db, block, &over, version);
            let under_a_dedicated_insert =
                Known::tree_under_a_dedicated_insert((db, block), candidate, op, version);
            (
                over,
                Known::indexed_under(db, block, op, version),
                Known::indexed_under_an_insert_only(db, block, op, version),
                plain_deletes,
                Known::trees_under_a_root_delete(db, block, op, version),
                looked,
                below_plain_deletes,
                below_over,
                under_a_dedicated_insert,
            )
        })
        .unwrap_or_default();
        // A tree that keeps flat records and has a keyed child, which
        // the operation moves, dumps, or dumps and loads: read of the
        // reference's block before the operation.
        let touch = catching(|| {
            let block = reference_runner.transactions().block();
            flat_scene::touched(reference_db, block, op, case.grove_version)
        })
        .unwrap_or_default();
        // A tree that keeps flat records which the operation puts over
        // a tree of another type: read of the candidate's block before
        // the operation, since it is the candidate's engine that has to
        // look at such a write.
        let flat_over = catching(|| {
            let block = candidate_runner.transactions().block();
            let version = case.grove_version;
            Known::flat_over_another_type(candidate_db, block, op, &cleared, version)
        })
        .unwrap_or_default();
        // Whether the candidate's block reads a record under the tree
        // that the operation clears, before it.
        let held_before_a_clear = catching(|| {
            let block = candidate_runner.transactions().block();
            ClearedOfRecords::held_before(candidate_db, block, op)
        })
        .unwrap_or(false);
        // An append into a tree that keeps flat records and has none by
        // its element, under whose prefix the reference holds a record
        // and the candidate none: read of both blocks before the
        // operation.
        let over_kept_records = catching(|| {
            let reference = (reference_db, reference_runner.transactions().block());
            let candidate = (candidate_db, candidate_runner.transactions().block());
            flat_scene::appends_over_kept_records(reference, candidate, op, case.grove_version)
        })
        .unwrap_or(false);
        // A typed read of such a tree: its element and the read.
        let read_over_kept_records = catching(|| {
            let reference = (reference_db, reference_runner.transactions().block());
            let candidate = (candidate_db, candidate_runner.transactions().block());
            flat_scene::reads_over_kept_records(reference, candidate, op, case.grove_version)
        })
        .unwrap_or(None);
        // The tree that keeps flat records which the operation clears
        // while a child tree of it holds an element on the reference.
        let clears_above = catching(|| {
            let block = reference_runner.transactions().block();
            flat_scene::clears_above_a_subtree(reference_db, block, op, case.grove_version)
        })
        .unwrap_or_default();
        // Before a batch that moves such a tree, and before a child put
        // beside a child tree that holds an element, which the
        // candidate may refuse ([`Family::MovedFlatHost`],
        // [`Family::ChildBesideAChildTree`]), the records that both
        // engines store are compared: what differs there ends the run.
        let mut alike_before = false;
        let may_be_refused = matches!(touch, Some(Touch::Moved | Touch::PutBeside));
        // The writer that keeps nothing refuses such a child as
        // LigninDB does today, on the grove versions it is the
        // writer's on, and nothing else of the two.
        let the_writers_too = keeps_nothing
            && matches!(touch, Some(Touch::PutBeside))
            && the_writer_refuses_a_child_beside(case.grove_version);
        let looked_for = !keeps_nothing || the_writers_too;
        if may_be_refused && looked_for && !matches!(stored_check, Stored::Never) {
            let reference = (reference_db, &reference_runner);
            let beside = match (copy_runner.as_ref(), copy.get()) {
                (Some(runner), Some((_, db))) => Some((db, runner)),
                _ => None,
            };
            let named = names_record_keys.then_some(under_record_keys.as_slice());
            let of_the_candidate = (candidate_db, &candidate_runner);
            let listing = listed(of_the_candidate, case, &mut places, by_both_cursors);
            let before = walked(
                &mut tally,
                &mut known,
                &mut places,
                step,
                reference,
                listing,
                (beside, by_the_copy_alone, named),
                false,
            );
            if let Some(ended) = before {
                return ended;
            }
            alike_before = true;
        }
        // The act that the operation is on a tree of the scene of trees
        // that keep flat records, with what it meets there.
        let met = watch.met(op);
        let given_before = given.len();
        given.push(Cow::Borrowed(op));
        // Where the copy has taken the reference's place, the rule is
        // around its step.
        let mut untold: Vec<Vec<Vec<u8>>> = Vec::new();
        let was = match by_the_copy_alone {
            false => observe(&mut reference_runner, op),
            true => {
                let version = case.grove_version;
                let runner = &mut reference_runner;
                match given_to_the_copy(reference_db, runner, &mut rule, op, version) {
                    Ok((observed, left)) => {
                        untold = left.untold;
                        under_record_keys.extend(left.kept);
                        Seen::Answered(Box::new(observed))
                    }
                    Err(why) => return broken(tally, step, format!("{COPY_NOT_KEPT}{why}")),
                }
            }
        };
        // A put of an indexed tree over an indexed tree that the reference
        // took is counted, whatever the candidate did.
        if matches!(&was, Seen::Answered(observed) if !observed.step.failed()) {
            known.came_to_indexed_over_indexed(&over_indexed);
            known.came_to_insert_only_over_indexed(&under_an_insert_only);
            tally.families = known.counts();
        }
        let is = observe(&mut candidate_runner, op);
        tally.steps += 1;
        last_ran.set(Some(step));
        let (was, is) = match both(was, is, |observed| lines(&observed)) {
            Both::Answered(was, is) => (was, is),
            Both::Alike(why) => return cut_short(tally, step, why),
            Both::Differ(part, was, is) => {
                return diverged(tally, step, vec![part], was, is, None);
            }
        };
        // An act that the reference took is counted, whatever the
        // candidate answered.
        if let Some((act, children, standing)) = met
            && !was.step.failed()
        {
            tally.flat.count(act, children, standing);
        }
        // A tree that keeps flat records put over a tree of another
        // type is counted where the candidate took the operation.
        if !is.step.failed() {
            tally.flat_over.add(&flat_over);
        }
        cleared.saw(op, !is.step.failed(), held_before_a_clear);
        let parts = differences(&was.step, &is.step);
        // The copy that runs beside the two is given the operation, and
        // the candidate is held to its answer.
        let copied = match (copy_runner.as_mut(), copy.get()) {
            (Some(runner), Some((_, db))) => {
                match given_to_the_copy(db, runner, &mut rule, op, case.grove_version) {
                    Ok((observed, left)) => {
                        untold = left.untold;
                        under_record_keys.extend(left.kept);
                        Some(observed)
                    }
                    Err(why) => return broken(tally, step, format!("{COPY_NOT_KEPT}{why}")),
                }
            }
            _ => None,
        };
        let against_the_copy = copied
            .as_ref()
            .map(|copied| differences(&copied.step, &is.step));
        // The candidate answers otherwise than the copy: only an open
        // difference that is not of kept records can name that.
        let held_to_the_copy = against_the_copy
            .as_ref()
            .is_some_and(|parts| !parts.is_empty());
        // The candidate answers as the copy, and the reference, which
        // runs beside them, may answer otherwise: that is counted for
        // the open difference of its place, and no case ends for it.
        let as_the_copy = against_the_copy.as_ref().is_some_and(Vec::is_empty);
        // Whether an open difference of kept records can name a step:
        // not where the candidate is held to the copy's answer, which
        // has lost those records.
        let of_kept_records = !(held_to_the_copy || by_the_copy_alone);
        // A tree that keeps flat records of which the rule could not
        // tell what left: the copy holds what it should have lost, or
        // would lose what it should hold. The case ends there, counted.
        if !untold.is_empty() {
            let family = Family::WrittenOverAndInto;
            known.ended_at(family, case.seed);
            tally.families = known.counts();
            let ended_with = Divergence {
                step,
                parts: vec![Part::Stored],
                reference: lines(&was),
                candidate: lines(&is),
                family: Some(family),
                at_no_operation: false,
            };
            return at_a_family(tally, ended_with, None);
        }
        // A dump of a tree that keeps flat records and has a keyed child
        // which is loaded into a tree beside it, where the candidate
        // writes as LigninDB does today, and both took the load or one
        // of them refused it at its dump
        // ([`flat_scene::loaded_beside_the_nodes`]): the tree
        // is dumped again on each engine, which changes nothing. Where
        // the two dumps differ as the dumps of such a tree do
        // ([`flat_scene::dumped_without_the_nodes`]), the engines store
        // other records from here on: the case ends here, counted.
        if let (Some(Touch::Loaded(tree)), Op::Write(Write::LoadSubtree { path, key, .. })) =
            (&touch, op)
            && !keeps_nothing
            && flat_scene::loaded_beside_the_nodes(
                (&was.step, was.remarks.as_slice()),
                (&is.step, is.remarks.as_slice()),
                roots.1,
            )
        {
            let dump = Op::Read(Read::DumpSubtree {
                path: path.clone(),
                key: key.clone(),
            });
            given.push(Cow::Owned(dump.clone()));
            let was_dumped = catching(|| reference_runner.step(&dump));
            let is_dumped = catching(|| candidate_runner.step(&dump));
            let lacks_the_nodes = match (was_dumped, is_dumped) {
                (Ok(Ok(was)), Ok(Ok(is))) => flat_scene::dumped_without_the_nodes(
                    (&was.step.outcome, was.remarks.as_slice()),
                    (&is.step.outcome, is.remarks.as_slice()),
                    tree,
                ),
                _ => false,
            };
            if lacks_the_nodes {
                let family = Family::LoadedBesideNodes;
                known.ended_at(family, case.seed);
                tally.families = known.counts();
                let parts = match parts.is_empty() {
                    true => vec![Part::Stored],
                    false => parts,
                };
                let ended_with = Divergence {
                    step,
                    parts,
                    reference: lines(&was),
                    candidate: lines(&is),
                    family: Some(family),
                    at_no_operation: false,
                };
                return at_a_family(tally, ended_with, None);
            }
        }
        // Whether an answer that differs is passed over at this step.
        let mut passed_over = false;
        // Whether the stored records are compared after this step,
        // whatever the count of writes is.
        let mut walk_now = false;
        // The walk that a quiet open left to the end of its block.
        if owed && matches!(op, Op::Commit | Op::Transaction(TransactionOp::Abandon)) {
            (walk_now, owed) = (true, false);
        }
        // The walk that the case says behind this operation.
        walk_now |= walk_said;
        // Whether the reference's own database ends at this step.
        let mut reference_ends = false;
        // What the candidate's answer differs in from the answer it is
        // held to: the copy's where it answers otherwise than the copy,
        // and else the reference's.
        let judged_parts = match &against_the_copy {
            Some(against) if held_to_the_copy => against.clone(),
            _ => parts.clone(),
        };
        if !judged_parts.is_empty() {
            let parts = judged_parts;
            let reference_was = &was;
            let was: &Observed = match &copied {
                Some(copied) if held_to_the_copy => copied,
                _ => &was,
            };
            // An answer that differs at an operation which names a place
            // of a named open difference, or in which the candidate
            // refuses an indexed tree over an indexed tree, ends the
            // case, and is none of the run's.
            let (reference, candidate) = (&was.step.outcome, &is.step.outcome);
            let refusal = Known::family_of_refusal(&over_indexed, reference, candidate);
            let refusal = refusal.or_else(|| {
                let over = &under_an_insert_only;
                Known::family_of_insert_only_refusal(over, reference, candidate, &is.remarks)
            });
            let taken = !was.step.failed();
            // The engines differ in the proof of a query and in nothing
            // else, and the candidate's proof holds: the open difference
            // of a dropped tree, through a proof.
            let through_a_proof = || {
                let (reference, candidate) = (&was.step, &is.step);
                let held = of_kept_records
                    && known.through_a_proof(op, reference, candidate, case.grove_version);
                held.then_some(Family::DroppedTreeProof)
            };
            // The candidate refuses a write of the root Merk whose
            // root-key record a delete of the case left behind.
            let root_key =
                || known.family_of_root_key_refusal(op, reference, candidate, &is.remarks);
            // The reference was charged for reading the records it kept
            // below a tree that the batch removes.
            // Whether each engine has the root hash it had before.
            let unchanged =
                roots.0.is_some() && was.step.root_hash == roots.0 && is.step.root_hash == roots.1;
            // Whether the blocks had one root hash before, and the
            // candidate's has it still.
            let alone = roots.0.is_some() && roots.0 == roots.1 && is.step.root_hash == roots.1;
            let cost = || {
                // Where both refused the batch, each has the root hash
                // it had.
                let (was, is) = (&was.step, &is.step);
                let cost = Known::family_of_cost(looked.as_ref(), was, is, &parts, unchanged);
                cost.filter(|_| of_kept_records)
            };
            // The reference refused an append over records that a
            // batch's plain delete left under a tree made again, which
            // the candidate took.
            let appended_over = || {
                let named = known.family_named(op, taken) == Some(Family::BelowPlainDelete);
                let refused =
                    flat_scene::refused_over_kept_records(&was.step, &is.step, &was.remarks);
                let over = of_kept_records && over_kept_records && named && refused;
                over.then_some(Family::AppendedOverKeptRecords)
            };
            // The reference refused a typed read of such a tree in the
            // same words, and the candidate answered it: whether it
            // answered what a tree of the same element answers where
            // nothing was kept, one made in a grove of the reference's
            // engine that holds nothing else. None for an answer that
            // is none of this.
            let read_over = || {
                let (element, read) = read_over_kept_records.as_ref()?;
                let of_the_read =
                    |part: &Part| matches!(part, Part::Result | Part::Error | Part::Cost);
                let named = known.family_named(op, taken) == Some(Family::BelowPlainDelete);
                let refused =
                    flat_scene::refused_over_kept_records(&was.step, &is.step, &was.remarks);
                if !(of_kept_records && parts.iter().all(of_the_read) && named && refused) {
                    return None;
                }
                let version = case.grove_version;
                let answer = catching(|| {
                    let dir = tempfile::tempdir().ok()?;
                    let fresh = GroveDb::<A>::open_with_engine(dir.path()).ok()?;
                    flat_scene::answer_where_nothing_was_kept(&fresh, element, *read, version)
                });
                let answer = answer.ok().flatten();
                Some(answer.is_some_and(|answer| is.step.outcome == answer))
            };
            let read_over = read_over();
            // Such a read is of the family of the append where the
            // candidate answered so. Where it answered otherwise the
            // read is of no family: it is not passed over as a read at
            // a place below a plain delete is.
            let as_a_fresh_tree = || {
                let answered = read_over.unwrap_or(false);
                answered.then_some(Family::AppendedOverKeptRecords)
            };
            let of_an_answer = || match read_over {
                Some(false) => None,
                _ if !of_kept_records => None,
                _ => known.family_of_answer(op, taken, &parts),
            };
            let family = refusal
                .or_else(root_key)
                .or_else(cost)
                .or_else(appended_over)
                .or_else(as_a_fresh_tree)
                .or_else(of_an_answer)
                .or_else(through_a_proof);
            // A move or a dump of a tree that keeps flat records and
            // has a keyed child, where the candidate writes as LigninDB
            // does today. The move: the stored records were compared
            // before the batch and each engine had the same root hash;
            // the reference took it and the candidate refused it in its
            // words. The dump: the candidate refused it in its words, or
            // dumped the reference's records less the nodes, and the
            // blocks of the two engines have one root hash.
            let family = family.or_else(|| match &touch {
                Some(Touch::Moved) if !keeps_nothing => {
                    let alike = alike_before && roots.0.is_some() && roots.0 == roots.1;
                    let refused =
                        flat_scene::refused_the_move(&was.step, &is.step, &is.remarks, roots.1);
                    (alike && refused).then_some(Family::MovedFlatHost)
                }
                Some(Touch::PutBeside) if !keeps_nothing || the_writers_too => {
                    let alike = alike_before && roots.0.is_some() && roots.0 == roots.1;
                    let refused =
                        flat_scene::refused_the_child(&was.step, &is.step, &is.remarks, roots.1);
                    (alike && refused).then_some(Family::ChildBesideAChildTree)
                }
                Some(Touch::Dumped(tree)) if !keeps_nothing => {
                    let of_the_dump =
                        |part: &Part| matches!(part, Part::Result | Part::Error | Part::Cost);
                    let lacks_the_nodes = flat_scene::dumped_without_the_nodes(
                        (&was.step.outcome, was.remarks.as_slice()),
                        (&is.step.outcome, is.remarks.as_slice()),
                        tree,
                    );
                    let one_root = || {
                        let version = case.grove_version;
                        let root = |root: grovedb_costs::CostResult<[u8; 32], grovedb::Error>| {
                            root.unwrap().ok()
                        };
                        let was = reference_runner.transactions().block();
                        let is = candidate_runner.transactions().block();
                        let was = root(reference_db.root_hash(Some(was), version));
                        let is = root(candidate_db.root_hash(Some(is), version));
                        was.is_some() && was == is
                    };
                    let shown = lacks_the_nodes
                        && parts.iter().all(of_the_dump)
                        && catching(one_root).unwrap_or(false);
                    shown.then_some(Family::DumpedBesideNodes)
                }
                _ => None,
            });
            // The commit of a block that the reference took and the
            // writer that keeps nothing refused for a transaction that
            // read before the last two hand-overs, in a run that sets
            // the size of a hand-over: the case ends here, counted.
            let said = is.remarks.as_slice();
            // So it is too where the run itself made two hand-overs
            // since the transaction of the block began.
            let over_two = sets_the_size || handed >= 2;
            if family.is_none()
                && refused_over_two_hand_overs(over_two, op, &was.step, &is.step, said)
            {
                tally.read_before_two_hand_overs = 1;
                return ended(tally, None, None, false);
            }
            // An operation that the reference took and the writer that
            // keeps nothing refused by one of its three names for a
            // Merk that no element hosts: the case ends here, counted
            // by the name.
            if family.is_none()
                && let Some(name) = refused_with_no_host(keeps_nothing, &was.step, &is.step, said)
            {
                tally.with_no_host[name] = 1;
                return ended(tally, None, None, false);
            }
            // An operation that the reference took and the writer over
            // a store on a file refused by a name of its list: the case
            // ends here, counted by the name.
            if family.is_none()
                && let Some(name) = refused_on_a_file(side.on_a_file, &was.step, &is.step, said)
            {
                tally.behind.refused[name] = 1;
                return ended(tally, None, None, false);
            }
            // A read whose cursor stepped back from past the last key of
            // a subtree, where the reference alone had a record behind
            // it, a write that both engines refuse, or a write that the
            // reference alone took: of its family where the candidate
            // answers as the copy of the reference that the case keeps,
            // which has lost the records that left with their element,
            // and what the copy has lost there is what a plain delete
            // left. For a read that is so where every place of the case
            // is of a plain delete: the records behind its subtree are
            // then those alone. For a write it is so where the place
            // that the write names is of a plain delete. Any other such
            // answer is counted against the copy alone, under the name
            // of its place where it has one. It is named last, of an
            // answer that no other rule takes. The words of an error
            // are no part of a step, so an answer of that form has to
            // be the copy's in its words as well: one that is not ends
            // the run.
            let family = match family {
                Some(family) => Some(family),
                None if !as_the_copy => None,
                None => {
                    let steps = (&was.step, &is.step);
                    let shown = Known::shown_by_copies(op, &parts, steps, (unchanged, alone));
                    let in_its_words = copied
                        .as_ref()
                        .is_some_and(|copied| copied.remarks == is.remarks);
                    match shown {
                        Some(_) if !in_its_words => {
                            let named = known.family_named(op, taken);
                            let copy = copied.as_ref().map(lines);
                            let (was, is) = (copy.unwrap_or_default(), lines(&is));
                            return diverged(tally, step, vec![Part::Error], was, is, named);
                        }
                        Some(Family::PastTheLastKey) => known
                            .keeps_records_of_plain_deletes_alone()
                            .then_some(Family::PastTheLastKey),
                        Some(family) => {
                            let named = known.family_named(op, taken);
                            (named == Some(Family::BelowPlainDelete)).then_some(family)
                        }
                        None => None,
                    }
                }
            };
            // A rule that computes the answer took the step, and the
            // candidate answers as the kept copy.
            let computed = [Family::KeptRecordsCost, Family::AppendedOverKeptRecords];
            let by_a_rule = family.is_some_and(|family| computed.contains(&family));
            tally.computed_alike += u64::from(as_the_copy && by_a_rule);
            // The candidate answers as the copy, and the reference
            // otherwise. A read, and a write that leaves the reference
            // and the copy in one state, is counted for the family that
            // names it, where one does, and the case goes on. A write
            // that leaves them in two states: where the reference
            // refused it for a store that does not fit its element and
            // the copy took it, the reference's database ends and the
            // case goes on against the copy; where a family names it
            // at which a case ends, the case ends; any other is no
            // difference that is stated, and ends the run.
            let (family, goes_on) = match (family, as_the_copy, copied.as_ref()) {
                (family, true, Some(copied)) => {
                    let (rocksdb, copy) = (&reference_was.step, &copied.step);
                    let roots = (rocksdb.root_hash, copy.root_hash);
                    let two_roots = matches!(roots, (Some(one), Some(other)) if one != other);
                    let parted = !reads(op) && (rocksdb.failed() != copy.failed() || two_roots);
                    let said = &reference_was.remarks;
                    let stated = flat_scene::refused_over_kept_records(rocksdb, copy, said);
                    match (parted, stated, family) {
                        (true, true, _) => {
                            reference_ends = true;
                            (Some(Family::AppendedOverKeptRecords), true)
                        }
                        (true, false, Some(family)) if family.ends_a_case() => {
                            (Some(family), false)
                        }
                        (true, false, _) => {
                            let named = known.family_named(op, taken);
                            let (was, is) = (lines(reference_was), lines(copied));
                            return diverged(tally, step, parts, was, is, named);
                        }
                        // Counted for the family that names the
                        // answer, and else for the one of its place.
                        (false, _, family) => {
                            let named = || known.family_named(op, taken);
                            (family.or_else(named), true)
                        }
                    }
                }
                (Some(family), ..) => (Some(family), false),
                (None, ..) => {
                    let named = known.family_named(op, taken);
                    return diverged(tally, step, parts, lines(was), lines(&is), named);
                }
            };
            if goes_on {
                against_the_copy_alone.borrow_mut().push(Divergence {
                    step,
                    parts: parts.clone(),
                    reference: lines(reference_was),
                    candidate: lines(&is),
                    family,
                    at_no_operation: false,
                });
            }
            if let Some(family) = family {
                if family.ends_a_case() && !goes_on {
                    known.ended_at(family, case.seed);
                    tally.families = known.counts();
                    // Where the reference alone took the write, what its own
                    // check answers with that write in its block is kept,
                    // and the case is not held to it.
                    let reference_check = (family == Family::TakenBelowPlainDelete).then(|| {
                        let block = reference_runner.transactions().block();
                        let version = case.grove_version;
                        let checked = catching(|| {
                            reference_db.verify_grovedb(Some(block), true, false, version)
                        });
                        match checked {
                            Ok(Ok(issues)) if issues.is_empty() => ReferenceCheck::Nothing,
                            Ok(Ok(_)) => ReferenceCheck::Places,
                            Ok(Err(_)) | Err(_) => ReferenceCheck::Failed,
                        }
                    });
                    let ended_with = Divergence {
                        step,
                        parts,
                        reference: lines(was),
                        candidate: lines(&is),
                        family: Some(family),
                        at_no_operation: false,
                    };
                    return at_a_family(tally, ended_with, reference_check);
                }
                // A read below a plain delete, or a batch that differs in
                // what it was charged for reading there: neither left the
                // engines in different states, so it is counted and the case
                // goes on, as after an operation both answered alike.
                known.passed_an_answer(family, case.seed);
                let passed = || Divergence {
                    step,
                    parts: parts.clone(),
                    reference: lines(was),
                    candidate: lines(&is),
                    family: Some(family),
                    at_no_operation: false,
                };
                match family {
                    Family::KeptRecordsCost => passed_costs.borrow_mut().push(passed()),
                    Family::RefusedBelowPlainDelete => passed_refusals.borrow_mut().push(passed()),
                    Family::PastTheLastKey => {
                        passed_past_the_last_key.borrow_mut().push(passed());
                    }
                    // After a dump that was passed over the stored records
                    // are compared as after a write that is due.
                    Family::DumpedBesideNodes => {
                        passed_dumps.borrow_mut().push(passed());
                        walk_now = true;
                    }
                    _ => {}
                }
            }
            passed_over = true;
            tally.families = known.counts();
        }
        // By what the step was judged.
        match (by_the_copy_alone, &against_the_copy) {
            (true, _) => tally.judged.against_the_copy += 1,
            (false, None) => tally.judged.against_the_reference += 1,
            (false, Some(_)) if parts.is_empty() && !held_to_the_copy => {
                tally.judged.against_both += 1;
            }
            (false, Some(_)) => tally.judged.against_the_copy += 1,
        }
        // A dedicated insert over a tree that both engines refused
        // alike, after which the reference alone reads the tree as
        // empty: the stated difference of such an insert. The case ends
        // here, counted.
        let swept = under_a_dedicated_insert.as_ref().is_some_and(|child| {
            let refused_alike = parts.is_empty() && was.step.failed();
            let left = || {
                let reference = (reference_db, reference_runner.transactions().block());
                let candidate = (candidate_db, candidate_runner.transactions().block());
                Known::swept_by_a_refused_insert(reference, candidate, child, case.grove_version)
            };
            refused_alike && catching(left).unwrap_or(false)
        });
        if swept {
            known.came_to_a_refused_insert();
            let family = Family::SweptByARefusedInsert;
            known.ended_at(family, case.seed);
            tally.families = known.counts();
            // Both engines refused the insert alike: it is a common
            // failure.
            failed_steps.borrow_mut().push(step);
            tally.failed += 1;
            let ended_with = Divergence {
                step,
                parts: vec![Part::Stored],
                reference: lines(&was),
                candidate: lines(&is),
                family: Some(family),
                at_no_operation: false,
            };
            return at_a_family(tally, ended_with, None);
        }
        // The copy took a write that the reference refused for a store
        // that does not fit its element: the reference's own database
        // ends here, and the copy takes its place. The rest of the step
        // is the copy's, as every later step is.
        let was = match (reference_ends, copied, copy.get()) {
            (true, Some(copied), Some((_, db))) => {
                let Some(runner) = copy_runner.take() else {
                    return broken(tally, step, format!("{COPY_NOT_KEPT}it has no runner"));
                };
                reference_db = db;
                reference_runner = runner;
                by_the_copy_alone = true;
                reference_ended_at.set(Some(step));
                tally.reference_ended = 1;
                Box::new(copied)
            }
            _ => was,
        };
        // The root hash each engine has now, for the next operation: a
        // read has none, and leaves it.
        let before = roots;
        roots = (
            was.step.root_hash.or(roots.0),
            is.step.root_hash.or(roots.1),
        );
        // A record that a plain delete left is no longer one where the
        // operation names its key, unless the reference refused the
        // operation and has the root hash it had.
        let root_changed = was.step.root_hash.is_some() && roots.0 != before.0;
        let answer = Answer::of(
            op,
            (&was.step.outcome, &was.remarks),
            (&is.step.outcome, &is.remarks),
        );
        known.forgets(op, answer, root_changed);
        watch.saw(op, answer);
        if !was.step.failed() {
            known.wrote(op, root_changed);
            // The trees a plain delete of the batch removed of which the
            // reference still holds a record, as its block sees it now,
            // and those a delete of a tree removed at or below which it
            // still holds one of the records it held there before.
            let left = catching(|| {
                let block = reference_runner.transactions().block();
                let below = &below_plain_deletes;
                let mut left = Known::left_a_record(reference_db, block, plain_deletes.clone());
                let more =
                    Known::left_a_record_below(reference_db, block, op, plain_deletes, below);
                let more: Vec<_> = more
                    .into_iter()
                    .filter(|tree| !left.contains(tree))
                    .collect();
                left.extend(more);
                left
            });
            known.took(op, over, left.unwrap_or_default(), root_delete);
            known.left_records(below_plain_deletes);
            known.left_records(below_over);
            known.cleared(clears_above);
        }
        // The trees whose flat drop has a pending record now, as the
        // reference's block sees it: the places of the family of a
        // dropped tree from here on. It is read once both engines
        // answered the operation alike, so the answers to an operation
        // are held against the records as they were before it. Where the
        // reference cannot be read, none is pending.
        if known.dropped_flat() {
            let pending = catching(|| {
                let block = reference_runner.transactions().block();
                pending_drop_paths(reference_db, block)
            });
            known.pending(pending.ok().and_then(Result::ok).unwrap_or_default());
            // Those of them at which the reference reads a tree again.
            let standing = catching(|| {
                let block = reference_runner.transactions().block();
                let pending = known.pending_paths();
                Known::trees_at(reference_db, block, pending, case.grove_version)
            });
            known.made_again(standing.unwrap_or_default());
        }
        if !under_record_keys.is_empty() {
            known.kept_under_a_record_key();
        }
        tally.families = known.counts();
        // The first place at which the reference keeps records that
        // leave with their element: from here on the case keeps a copy
        // of the reference that has lost them. It is given again what
        // the reference was given before this operation, and then the
        // operation with the rule around it, which it has to answer as
        // the reference did.
        let kept = copy_runner.is_some() || by_the_copy_alone;
        if held_to_a_copy && !kept && known.keeps_records() {
            let version = case.grove_version;
            let made = catching(fresh).and_then(|made| made);
            let made = made.and_then(|made| {
                let (_, db) = copy.get_or_init(|| made);
                let before = &given[..given_before];
                let mut runner = made_again(db, before, version, &mut tally.copied)?;
                let (copied, left) = given_to_the_copy(db, &mut runner, &mut rule, op, version)?;
                for more in &given[given_before + 1..] {
                    asked_of(&mut runner, more)?;
                }
                Ok((runner, copied, left))
            });
            match made {
                Ok((runner, copied, left)) => {
                    let unlike = differences(&was.step, &copied.step);
                    if !unlike.is_empty() {
                        let parts: Vec<&str> = unlike.iter().map(|part| part.name()).collect();
                        let why = format!("it answers in another {}", parts.join(", "));
                        return broken(tally, step, format!("{COPY_NOT_KEPT}{why}"));
                    }
                    if !left.untold.is_empty() {
                        let family = Family::WrittenOverAndInto;
                        known.ended_at(family, case.seed);
                        tally.families = known.counts();
                        let ended_with = Divergence {
                            step,
                            parts: vec![Part::Stored],
                            reference: lines(&was),
                            candidate: lines(&is),
                            family: Some(family),
                            at_no_operation: false,
                        };
                        return at_a_family(tally, ended_with, None);
                    }
                    under_record_keys.extend(left.kept);
                    copy_runner = Some(runner);
                    copied_at.set(Some(step));
                    tally.copies = 1;
                }
                Err(why) => return broken(tally, step, format!("{COPY_NOT_KEPT}{why}")),
            }
        }
        // An answer that was passed over is no common failure, though
        // both engines may have failed: they differ in it.
        let failed_alike = was.step.failed() && !passed_over;
        if failed_alike {
            failed_steps.borrow_mut().push(step);
        }
        tally.failed += u64::from(failed_alike);
        tally.proofs += u64::from(was.step.proof.is_some());

        let last = step + 1 == case.ops.len();
        let write = !reads(op);
        writes += u64::from(write);
        let due = match stored_check {
            Stored::Never => false,
            Stored::AtTheEnd => last || walk_now,
            Stored::Every(every) => {
                last || walk_now || (write && writes.is_multiple_of(every.max(1)))
            }
        };
        if !due {
            continue;
        }
        let reference = (reference_db, &reference_runner);
        let beside = match (copy_runner.as_ref(), copy.get()) {
            (Some(runner), Some((_, db))) => Some((db, runner)),
            _ => None,
        };
        let named = names_record_keys.then_some(under_record_keys.as_slice());
        let of_the_candidate = (candidate_db, &candidate_runner);
        let listing = listed(of_the_candidate, case, &mut places, by_both_cursors);
        if let Some(ended) = walked(
            &mut tally,
            &mut known,
            &mut places,
            step,
            reference,
            listing,
            (beside, by_the_copy_alone, named),
            false,
        ) {
            return ended;
        }
    }
    tally.families = known.counts();
    ended(tally, None, None, false)
}

/// The copy of the reference at a comparison of what is stored: the
/// copy where it runs beside the reference, whether it stands in the
/// reference's place, and the subtrees under a key that a record took
/// ([`Family::UnderARecordKey`]) where that family is asked.
type OfTheCopy<'a, 'db, E> = (
    Option<(&'db GroveDb<E>, &'a Runner<'db, E>)>,
    bool,
    Option<&'a [Vec<Vec<u8>>]>,
);

/// How the line of a record of the copy of the reference begins in a
/// divergence of what is stored.
pub const OF_THE_COPY: &str = "in the copy of the reference: ";

/// The lines of a divergence in what is stored: the side of the copy
/// of the reference, and the candidate's.
type StoredLines = (Vec<String>, Vec<String>);

/// What the copy of the reference and the candidate store, compared
/// everywhere, also in the subtrees that the comparison with the
/// reference passes over: the first record that differs, as the lines
/// of a divergence. What the two store at and below one of
/// `under_record_keys` is left out of it, where those are given, and
/// whether they differ there is said apart.
fn against_the_copy(
    copy: &[Record],
    candidate: &[Record],
    under_record_keys: Option<&[Vec<Vec<u8>>]>,
) -> (Option<StoredLines>, bool) {
    let there = |record: &Record| {
        under_record_keys.is_some_and(|kept| kept.iter().any(|at| record.path.starts_with(at)))
    };
    let apart = |records: &[Record]| -> (Vec<Record>, Vec<Record>) {
        records.iter().cloned().partition(|record| there(record))
    };
    let (copy_there, copy) = apart(copy);
    let (candidate_there, candidate) = apart(candidate);
    let text =
        |record: Option<&Record>| record.map_or("no further record".to_string(), Record::text);
    let found = first_difference(&copy, &candidate)
        .map(|(was, is)| (vec![format!("{OF_THE_COPY}{}", text(was))], vec![text(is)]));
    (found, copy_there != candidate_there)
}

/// Gives `op` to the copy of the reference behind `runner`, with the
/// rule of what leaves around it: what the copy answered and what the
/// operation made leave. After a drain of the pending drops the marks
/// of the drops that it reclaimed are taken.
fn given_to_the_copy<'db, E: StreamEngine>(
    db: &'db GroveDb<E>,
    runner: &mut Runner<'db, E>,
    rule: &mut Rule,
    op: &Op,
    grove_version: &grovedb_version::version::GroveVersion,
) -> Result<(Observed, Left), String> {
    let read = catching(|| rule.before(db, runner.transactions().block(), op, grove_version));
    let before = read.and_then(|before| before)?;
    let observed = asked_of(runner, op)?;
    let taken = catching(|| {
        let block = runner.transactions().block();
        let left = rule.after(db, block, &before, grove_version)?;
        if matches!(op, Op::FlushPendingDrops) {
            rule.drained(db, block)?;
        }
        Ok::<Left, String>(left)
    });
    let left = taken.and_then(|left| left)?;
    Ok((observed, left))
}

/// How the line of a case goes on, after
/// [`BROKEN_IN_THE_INSTRUMENT`], that ended because the copy of the
/// reference could not be kept: it could not be made, the rule of what
/// leaves could not read or write its block, or it could not be given
/// an operation. It is a fault of the runner and of no engine.
pub const COPY_NOT_KEPT: &str = "the copy of the reference could not be kept: ";

/// What the tests of the fuzzer share.
#[cfg(test)]
pub(crate) mod testing {
    use grovedb::{GroveDb, RocksDbEngine};
    use grovedb_version::version::GroveVersion;

    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use super::Side;
    use crate::{
        diff::{
            engines::{Fault, StandIn},
            shrink::Budget,
        },
        golden::run::Runner,
        workload::Op,
    };

    /// The reference.
    pub(crate) fn rocksdb() -> Side<RocksDbEngine> {
        Side::of("rocksdb")
    }

    /// The stand-in as it is.
    pub(crate) fn stand_in() -> Side<StandIn> {
        Side::of("stand-in")
    }

    /// A stand-in whose database holds, from the start, a record of the
    /// auxiliary keyspace that no stream writes: an engine that stores
    /// what no hash covers differently.
    pub(crate) fn stand_in_with_a_stray_record() -> Side<StandIn> {
        Side::opened_by("seeded", |dir| {
            let db = GroveDb::<StandIn>::open_with_engine(dir)?;
            db.put_aux(b"left", b"behind", None, None).unwrap()?;
            Ok(db)
        })
    }

    /// A stand-in with `fault` that opens so many databases and no more.
    pub(crate) fn stand_in_that_opens(times: u64, fault: Fault) -> Side<StandIn> {
        let opened = AtomicU64::new(0);
        Side::opened_by("worn out", move |dir| {
            if opened.fetch_add(1, Ordering::Relaxed) >= times {
                return Err(grovedb::Error::InvalidInput("no database any more"));
            }
            Ok(GroveDb::from_engine(StandIn::open_with_fault(dir, fault)?))
        })
    }

    /// The budget of a shrinking that is to end by itself, however slow the
    /// disk of the databases is while the tests run.
    pub(crate) fn unhurried() -> Budget {
        Budget {
            time: Duration::MAX,
            ..Budget::default()
        }
    }

    /// A directory for the databases of a test, in the temporary directory:
    /// whoever runs the tests says with `TMPDIR` where that is. A shrinking
    /// runs its stream dozens of times, and on a busy disk each run of them
    /// takes a minute.
    pub(crate) fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().expect("a directory")
    }

    /// The bytes the last of `ops` adds, on a fresh database.
    pub(crate) fn added_by_the_last_of(ops: &[Op]) -> u32 {
        let dir = scratch();
        let db = GroveDb::open(dir.path()).expect("a database");
        let mut runner = Runner::new(&db, GroveVersion::latest()).expect("a runner");
        let mut added = 0;
        for op in ops {
            let observed = runner.step(op).expect("a step");
            assert!(!observed.step.failed(), "{op:?}: {:?}", observed.remarks);
            added = observed.step.cost.storage_cost.added_bytes;
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use grovedb::Element;
    use grovedb_costs::OperationCost;
    use grovedb_version::version::GroveVersion;

    use super::{testing::*, *};
    use crate::{
        diff::engines::{Fault, StandIn},
        golden::{
            record::on_a_deep_stack,
            step::{Proved, Value, Verification},
        },
        workload::{AppendEntry, BatchOp, Query, QueryItem, Read, Write},
    };

    fn insert(key: &[u8], value: Vec<u8>) -> Op {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: key.to_vec(),
            element: Element::new_item(value),
        })
    }

    fn all() -> Op {
        Op::Read(Read::Query(Query {
            path: Vec::new(),
            items: vec![QueryItem::RangeFull],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw: true,
        }))
    }

    fn case(ops: Vec<Op>) -> Case {
        Case::of(0, GroveVersion::latest(), ops)
    }

    fn compared<A: StreamEngine, B: StreamEngine>(
        case: &Case,
        reference: &Side<A>,
        candidate: &Side<B>,
        stored_check: Stored,
    ) -> Run {
        let scratch = scratch();
        on_a_deep_stack(|| {
            run(
                case,
                reference,
                candidate,
                scratch.path(),
                stored_check,
                &|| false,
            )
        })
        .expect("the case runs")
    }

    /// The two inserts every test of a planted fault makes, and what the
    /// second adds.
    fn two_inserts() -> (Vec<Op>, u32) {
        let ops = vec![insert(b"a", vec![1; 8]), insert(b"b", vec![2; 60])];
        let added = added_by_the_last_of(&ops);
        assert_ne!(added, added_by_the_last_of(&ops[..1]));
        (ops, added)
    }

    #[test]
    fn two_engines_that_answer_the_same_run_to_the_end() {
        let case = case(vec![
            insert(b"a", vec![1; 8]),
            insert(b"b", vec![2; 60]),
            Op::Commit,
            all(),
            Op::Transaction(TransactionOp::BlockRead(Read::GetAux { key: vec![1] })),
            Op::Write(Write::Delete {
                path: Vec::new(),
                key: b"missing".to_vec(),
            }),
            Op::Transaction(TransactionOp::Rollback),
        ]);
        let with = |stored_check| compared(&case, &rocksdb(), &stand_in(), stored_check);
        // A walk after the second, the fourth and the last operation that
        // is not a read, of the root key and the two nodes each time.
        let run = with(Stored::Every(2));
        assert_eq!(run.divergence, None);
        assert_eq!(run.cut_short, None);
        assert!(!run.interrupted);
        assert_eq!(
            run.tally,
            Tally {
                steps: 7,
                failed: 1,
                proofs: 1,
                walks: 3,
                records: 3 + 3 + 3,
                cut_short: 0,
                families: Counts::default(),
                closes: Closes::default(),
                judged: Judged {
                    against_the_reference: 7,
                    ..Judged::default()
                },
                ..Tally::default()
            }
        );
        let once = with(Stored::AtTheEnd);
        assert_eq!((once.tally.walks, once.tally.records), (1, 3));
        assert_eq!(with(Stored::Never).tally.walks, 0);
    }

    #[test]
    fn a_byte_too_many_in_a_cost_is_a_divergence_at_its_step() {
        let (mut ops, when_added) = two_inserts();
        ops.push(Op::Commit);
        let case = case(ops);
        let reference = rocksdb();
        let candidate = StandIn::side(Fault::AddedByte { when_added });
        let run = compared(&case, &reference, &candidate, Stored::AtTheEnd);
        let divergence = run.divergence.expect("the planted byte");
        assert_eq!(divergence.step, 1);
        assert_eq!(divergence.parts, [Part::Cost]);
        assert_eq!(run.tally.steps, 2);
        let report = divergence.report(&case, reference.name(), candidate.name());
        println!("{}", report.join("\n"));
        assert_eq!(report[0], "step 1 of 3: the engines differ in cost");
        assert!(report[1].starts_with("  operation: Write(Insert {"));
        assert_eq!(report.len(), 4, "the one line that differs, of each engine");
        assert!(
            report[2].starts_with("  rocksdb: cost ")
                && report[2].contains(&format!("added={when_added} "))
        );
        assert!(
            report[3].starts_with("  StandIn with added-byte:")
                && report[3].contains(&format!("added={} ", when_added + 1))
        );
    }

    #[test]
    fn a_panic_of_one_engine_is_a_divergence_and_of_both_ends_the_case() {
        let (mut ops, when_added) = two_inserts();
        ops.push(Op::Commit);
        let case = case(ops);
        let fault = Fault::Panic { when_added };
        let run = compared(&case, &rocksdb(), &StandIn::side(fault), Stored::Never);
        let divergence = run.divergence.expect("one engine panicked");
        assert_eq!(
            (divergence.step, &divergence.parts),
            (1, &vec![Part::Panic])
        );
        assert!(divergence.reference[0].starts_with("cost "));
        assert!(
            divergence.candidate[0].starts_with("panicked: ")
                && divergence.candidate[0].contains("the planted fault"),
            "{:?}",
            divergence.candidate
        );

        let both = compared(
            &case,
            &StandIn::side(fault),
            &StandIn::side(fault),
            Stored::Never,
        );
        assert_eq!(both.divergence, None);
        assert!(!both.interrupted);
        let why = both.cut_short.expect("both engines panicked");
        assert!(
            why.starts_with("at step 1, both engines panicked: "),
            "{why}"
        );
        assert_eq!((both.tally.steps, both.tally.cut_short), (2, 1));
    }

    #[test]
    fn a_run_stops_when_it_is_interrupted() {
        let case = case(vec![insert(b"a", vec![1]), Op::Commit]);
        let scratch = scratch();
        let asked = Cell::new(0);
        let run = run(
            &case,
            &rocksdb(),
            &stand_in(),
            scratch.path(),
            Stored::AtTheEnd,
            &|| {
                asked.set(asked.get() + 1);
                asked.get() > 1
            },
        )
        .expect("the case runs");
        assert!(run.interrupted);
        assert_eq!((run.divergence, run.cut_short), (None, None));
        assert_eq!(
            run.tally,
            Tally {
                steps: 1,
                judged: Judged {
                    against_the_reference: 1,
                    ..Judged::default()
                },
                ..Tally::default()
            }
        );
    }

    #[test]
    fn records_one_engine_holds_differently_are_a_divergence() {
        let seeded = stand_in_with_a_stray_record();
        let case = case(vec![
            insert(b"a", vec![1]),
            insert(b"b", vec![2]),
            Op::Commit,
        ]);
        for (stored_check, step) in [(Stored::Every(1), 0), (Stored::AtTheEnd, 2)] {
            let run = compared(&case, &rocksdb(), &seeded, stored_check);
            let divergence = run.divergence.expect("the record");
            assert_eq!(
                (divergence.step, &divergence.parts),
                (step, &vec![Part::Stored])
            );
            assert_eq!(divergence.reference, ["no further record"]);
            assert_eq!(
                divergence.candidate,
                ["aux / key 6c656674 = 6 bytes 626568696e64"]
            );
        }
        let unseen = compared(&case, &rocksdb(), &seeded, Stored::Never);
        assert_eq!(unseen.divergence, None);
    }

    /// A tree that holds a leaf, committed.
    fn a_filled_log() -> Vec<Op> {
        vec![
            Op::Write(Write::Insert {
                path: Vec::new(),
                key: b"log".to_vec(),
                element: Element::empty_mmr_tree(),
            }),
            Op::Write(Write::Append {
                path: vec![b"log".to_vec()],
                entry: AppendEntry::Mmr(vec![9; 40]),
            }),
            Op::Commit,
        ]
    }

    fn drop_the_log() -> Op {
        Op::Write(Write::DropFlat {
            path: Vec::new(),
            key: b"log".to_vec(),
        })
    }

    /// A subtree that is dropped flat keeps its records until the drop is
    /// flushed, on the engines of today. They are not listed as left
    /// behind while the drop is pending: an engine may hide them at the
    /// drop. A subtree that is deleted is looked into once more, and holds
    /// nothing.
    #[test]
    fn what_a_flat_drop_leaves_until_it_is_flushed_is_not_compared() {
        let records = |ops: Vec<Op>| {
            let run = compared(&case(ops), &rocksdb(), &stand_in(), Stored::Every(1));
            assert_eq!((run.divergence, run.cut_short), (None, None));
            run.tally.records
        };
        let empty_log = records(a_filled_log()[..1].to_vec());
        assert_eq!(empty_log, 2, "the root key and the node of the tree");
        let filled = records(a_filled_log()[..2].to_vec()) - empty_log;
        assert!(filled > empty_log, "the tree holds its leaf");
        let committed = empty_log + filled + filled;
        assert_eq!(records(a_filled_log()), committed);

        let mut dropped = a_filled_log();
        dropped.extend([drop_the_log(), Op::Commit, Op::FlushPendingDrops]);
        // The root tree is empty from the drop on. The walk after the drop
        // lists the record the drop staged, the one after its commit that
        // record and the drop the engine reports, and the one after the
        // flush nothing.
        assert_eq!(records(dropped), committed + 1 + 2);

        let mut deleted = a_filled_log();
        deleted.extend([
            Op::Write(Write::Delete {
                path: Vec::new(),
                key: b"log".to_vec(),
            }),
            Op::Commit,
        ]);
        assert_eq!(records(deleted), committed);
    }

    /// A tree with two items is dropped flat and the drop committed; the
    /// next block makes the tree again and writes one of the keys, and
    /// a drain is called before the block commits. The reference's
    /// drain deletes the range of the dropped prefix beside the block,
    /// and its commit is a conflict. A candidate that keeps the dropped
    /// tree's records, and whose drain frees nothing, takes the commit
    /// with no failure: a difference at a commit is of no family, and
    /// the run ends there as a divergence. The same holds where the
    /// tree was dropped again before the drain after it was first
    /// dropped empty, where it was dropped in a block that is rolled
    /// back, and for a tree of flat records. The stand-in as it is
    /// refuses each of these commits as the reference does.
    #[test]
    fn a_commit_taken_after_a_drain_that_freed_nothing_is_a_divergence() {
        let insert = |at: &[&[u8]], key: &[u8], element: Element| {
            Op::Write(Write::Insert {
                path: at.iter().map(|segment| segment.to_vec()).collect(),
                key: key.to_vec(),
                element,
            })
        };
        let ops = vec![
            insert(&[], b"d", Element::empty_tree()),
            insert(&[b"d"], b"k", Element::new_item(vec![1])),
            insert(&[b"d"], b"j", Element::new_item(vec![2])),
            Op::Commit,
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: b"d".to_vec(),
            }),
            Op::Commit,
            insert(&[], b"d", Element::empty_tree()),
            insert(&[b"d"], b"k", Element::new_item(vec![3])),
            Op::FlushPendingDrops,
            Op::Commit,
        ];
        let drop_it = || {
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: b"d".to_vec(),
            })
        };
        let delete = |key: &[u8]| {
            Op::Write(Write::Delete {
                path: vec![b"d".to_vec()],
                key: key.to_vec(),
            })
        };
        let last_block = || {
            [
                insert(&[], b"d", Element::empty_tree()),
                insert(&[b"d"], b"k", Element::new_item(vec![3])),
                Op::FlushPendingDrops,
                Op::Commit,
            ]
        };
        // The tree is dropped while it holds nothing, so an engine that
        // keeps what a drop was to free holds nothing below it then. It
        // is made again, filled and dropped again before any drain, so
        // its record never leaves the pending ones.
        let mut dropped_again = vec![
            insert(&[], b"d", Element::empty_tree()),
            Op::Commit,
            drop_it(),
            Op::Commit,
            insert(&[], b"d", Element::empty_tree()),
            insert(&[b"d"], b"k", Element::new_item(vec![1])),
            insert(&[b"d"], b"j", Element::new_item(vec![2])),
            drop_it(),
            Op::Commit,
        ];
        dropped_again.extend(last_block());
        // A block makes the tree again over the records that were kept,
        // writes and deletes each of them, and drops the tree while the
        // block reads nothing below it. The block is rolled back, and
        // the records are there as before.
        let mut given_up = ops[..6].to_vec();
        given_up.extend([
            insert(&[], b"d", Element::empty_tree()),
            insert(&[b"d"], b"k", Element::new_item(vec![4])),
            insert(&[b"d"], b"j", Element::new_item(vec![5])),
            delete(b"k"),
            delete(b"j"),
            drop_it(),
            Op::Transaction(TransactionOp::Rollback),
        ]);
        given_up.extend(last_block());
        // The tree keeps flat records and no node.
        let mut of_flat_records = a_filled_log();
        of_flat_records.extend([
            drop_the_log(),
            Op::Commit,
            a_filled_log().swap_remove(0),
            a_filled_log().swap_remove(1),
            Op::FlushPendingDrops,
            Op::Commit,
        ]);
        for (what, ops) in [
            ("dropped once", ops),
            ("dropped again before a drain", dropped_again),
            ("dropped empty in a block that is rolled back", given_up),
            ("a tree of flat records", of_flat_records),
        ] {
            let commit = ops.len() - 1;
            let keeps = StandIn::side(Fault::Unreclaimed);
            let run = compared(&case(ops.clone()), &rocksdb(), &keeps, Stored::AtTheEnd);
            assert_eq!(run.ended_at, None, "{what}");
            let divergence = run.divergence.expect("the commit that one engine took");
            assert_eq!(divergence.step, commit, "{what}");
            assert!(divergence.parts.contains(&Part::Error), "{divergence:?}");
            let conflict = "failed Commit::Conflict".to_string();
            assert!(divergence.reference.contains(&conflict), "{divergence:?}");
            let failed = |line: &String| line.starts_with("failed ");
            assert!(!divergence.candidate.iter().any(failed), "{divergence:?}");

            let run = compared(&case(ops), &rocksdb(), &stand_in(), Stored::AtTheEnd);
            assert_eq!((run.divergence, run.ended_at), (None, None), "{what}");
            assert_eq!(run.failed_steps, [commit], "{what}");
        }
    }

    /// An engine whose flush frees nothing answers every operation as the
    /// reference does. The walk after the flush looks at the subtree the
    /// drop was to free, and finds what the engine kept.
    #[test]
    fn what_a_flush_did_not_free_is_a_divergence() {
        let keeps = StandIn::side(Fault::Unreclaimed);
        let mut ops = a_filled_log();
        ops.extend([drop_the_log(), Op::Commit, Op::FlushPendingDrops]);
        let flush = ops.len() - 1;

        let run = compared(&case(ops.clone()), &rocksdb(), &keeps, Stored::Every(1));
        let divergence = run.divergence.expect("the records that were kept");
        assert_eq!(
            (divergence.step, &divergence.parts),
            (flush, &vec![Part::Stored])
        );
        assert_eq!(divergence.reference, ["no further record"]);
        assert!(
            divergence.candidate[0].starts_with("left behind: flat /6c6f67 key "),
            "{:?}",
            divergence.candidate
        );

        // A drop that is rolled back frees nothing and excuses nothing.
        // The tree is deleted after it, and both engines clear it.
        let mut rolled_back = a_filled_log();
        rolled_back.extend([
            drop_the_log(),
            Op::Transaction(TransactionOp::Rollback),
            Op::Write(Write::Delete {
                path: Vec::new(),
                key: b"log".to_vec(),
            }),
            Op::Commit,
            Op::FlushPendingDrops,
        ]);
        let run = compared(&case(rolled_back), &rocksdb(), &keeps, Stored::Every(1));
        assert_eq!((run.divergence, run.cut_short), (None, None));
        assert_eq!(run.tally.failed, 0);

        // Without a walk between the drop and the flush that was told of
        // the subtree, nothing is seen: the walks hand the places on.
        let unseen = compared(&case(ops), &rocksdb(), &keeps, Stored::AtTheEnd);
        assert_eq!(unseen.divergence, None);
    }

    #[test]
    fn a_database_that_does_not_open_is_an_error() {
        let closed = Side::<StandIn>::opened_by("closed", |_| {
            Err(grovedb::Error::InvalidInput("no database here"))
        });
        let scratch = scratch();
        let refused = |candidate: &Side<StandIn>| {
            run(
                &case(Vec::new()),
                &rocksdb(),
                candidate,
                scratch.path(),
                Stored::Never,
                &|| false,
            )
            .expect_err("the candidate does not open")
            .to_string()
        };
        assert_eq!(
            refused(&closed),
            "the engine failed opening a database of closed: invalid input: no database here"
        );
        let panics = Side::<StandIn>::opened_by("broken", |_| panic!("no database at all"));
        let refused = refused(&panics);
        assert!(
            refused.starts_with("the engine failed opening a database of broken: panicked: ")
                && refused.ends_with("no database at all"),
            "{refused}"
        );
        let nowhere = run(
            &case(Vec::new()),
            &rocksdb(),
            &stand_in(),
            &scratch.path().join("missing"),
            Stored::Never,
            &|| false,
        )
        .expect_err("there is no scratch directory");
        assert!(matches!(nowhere, Error::Io { .. }), "{nowhere}");
    }

    /// Two engines that did not both answer: alike, or not.
    #[test]
    fn engines_that_do_not_answer_are_compared_by_how_they_fail() {
        let answered = || Seen::Answered(7);
        let panicked = |message: &str| Seen::<i32>::Panicked(message.to_string());
        let unobserved = |what: &str, message: &str| Seen::<i32>::Unobserved {
            what: what.to_string(),
            message: message.to_string(),
        };
        let said = |answer: i32| vec![format!("answer {answer}")];
        let settled = |was, is| match both(was, is, said) {
            Both::Answered(was, is) => format!("answered {was} {is}"),
            Both::Alike(why) => format!("alike: {why}"),
            Both::Differ(part, was, is) => format!("{}: {was:?} {is:?}", part.name()),
        };
        assert_eq!(settled(answered(), answered()), "answered 7 7");
        assert_eq!(
            settled(panicked("at a"), panicked("at a")),
            "alike: both engines panicked: at a"
        );
        assert_eq!(
            settled(panicked("at a"), panicked("at b")),
            r#"panic: ["panicked: at a"] ["panicked: at b"]"#
        );
        assert_eq!(
            settled(answered(), panicked("at b")),
            r#"panic: ["answer 7"] ["panicked: at b"]"#
        );
        assert_eq!(
            settled(unobserved("reading", "x"), panicked("at b")),
            r#"panic: ["not observed: reading: x"] ["panicked: at b"]"#
        );
        // The message is an engine's own text. What could not be done is
        // the same thing on both.
        assert_eq!(
            settled(unobserved("reading", "x"), unobserved("reading", "y")),
            "alike: neither engine could be observed reading: x"
        );
        assert_eq!(
            settled(unobserved("reading", "x"), unobserved("walking", "x")),
            r#"observation: ["not observed: reading: x"] ["not observed: walking: x"]"#
        );
        assert_eq!(
            settled(unobserved("reading", "x"), answered()),
            r#"observation: ["not observed: reading: x"] ["answer 7"]"#
        );
    }

    /// A divergence shows again on a shorter stream when the engines differ
    /// there in nothing new and the same engine failed.
    #[test]
    fn a_divergence_is_told_from_another() {
        let divergence = |parts: &[Part], reference: &str, candidate: &str| Divergence {
            step: 0,
            parts: parts.to_vec(),
            reference: vec![reference.to_string()],
            candidate: vec![candidate.to_string()],
            family: None,
            at_no_operation: false,
        };
        let cost = divergence(&[Part::Cost, Part::RootHash], "cost 1", "cost 2");
        assert!(cost.shows_again_as(&cost));
        assert!(cost.shows_again_as(&divergence(&[Part::Cost], "cost 3", "cost 4")));
        assert!(!cost.shows_again_as(&divergence(&[Part::Cost, Part::Error], "a", "b")));
        assert!(!cost.shows_again_as(&divergence(&[Part::Stored], "a", "b")));
        // What was found behind an open shows again only behind an open.
        let opened = divergence(&[Part::Opened, Part::Stored], "a", "b");
        assert!(opened.shows_again_as(&opened));
        assert!(!opened.shows_again_as(&divergence(&[Part::Stored], "a", "b")));
        assert!(opened.shows_again_as(&divergence(&[Part::Opened], "a", "b")));
        let handed = divergence(&[Part::HandedOver], "a", "b");
        assert!(handed.shows_again_as(&handed) && !handed.shows_again_as(&opened));
        let handed = divergence(&[Part::HandedOver, Part::Error], "a", "b");
        assert!(!handed.shows_again_as(&divergence(&[Part::Error], "a", "b")));
        assert!(handed.shows_again_as(&divergence(&[Part::HandedOver], "a", "b")));
        assert!(!divergence(&[Part::Stored], "a", "b").shows_again_as(&opened));
        let panic = divergence(&[Part::Panic], "cost 1", "panicked: at a");
        assert!(panic.shows_again_as(&divergence(&[Part::Panic], "cost 9", "panicked: at b")));
        assert!(!panic.shows_again_as(&divergence(&[Part::Panic], "panicked: at a", "cost 1")));
        assert!(!panic.shows_again_as(&divergence(
            &[Part::Panic],
            "cost 1",
            "not observed: reading: x"
        )));
        let nothing = Divergence {
            reference: Vec::new(),
            ..panic.clone()
        };
        assert!(nothing.shows_again_as(&panic));
    }

    #[test]
    fn every_part_of_a_step_is_told_apart() {
        fn proof(step: &mut Step) -> &mut Proof {
            step.proof.as_mut().expect("a proof")
        }
        let step = || Step {
            cost: OperationCost::default(),
            outcome: Outcome::Returned(Value::Element(vec![1])),
            root_hash: Some([1; 32]),
            proof: Some(Proof {
                cost: OperationCost::default(),
                proved: Proved::Bytes(vec![1, 2], Verification::Verified),
            }),
        };
        let differ = |change: fn(&mut Step)| {
            let mut changed = step();
            change(&mut changed);
            differences(&step(), &changed)
        };
        assert_eq!(differ(|_| {}), []);
        assert_eq!(
            differ(|step| step.cost.storage_loaded_bytes = 1),
            [Part::Cost]
        );
        assert_eq!(
            differ(|step| step.outcome = Outcome::Returned(Value::Nothing)),
            [Part::Result]
        );
        assert_eq!(
            differ(|step| step.outcome = Outcome::Failed("InvalidInput".to_string())),
            [Part::Error]
        );
        assert_eq!(
            differ(|step| step.root_hash = Some([2; 32])),
            [Part::RootHash]
        );
        assert_eq!(differ(|step| step.root_hash = None), [Part::RootHash]);
        assert_eq!(differ(|step| step.proof = None), [Part::Proof]);
        assert_eq!(
            differ(|step| proof(step).cost.seek_count = 1),
            [Part::ProofCost]
        );
        assert_eq!(
            differ(|step| proof(step).proved = Proved::Bytes(vec![1, 3], Verification::Verified)),
            [Part::Proof]
        );
        assert_eq!(
            differ(|step| proof(step).proved = Proved::Bytes(vec![1, 2], Verification::OtherRoot)),
            [Part::Proof]
        );
        assert_eq!(
            differ(|step| {
                step.cost.seek_count = 9;
                step.root_hash = Some([3; 32]);
                proof(step).proved = Proved::Failed("NotSupported".to_string());
            }),
            [Part::Cost, Part::RootHash, Part::Proof]
        );
        let failed = |name: &str| {
            let mut failed = step();
            failed.outcome = Outcome::Failed(name.to_string());
            failed
        };
        assert_eq!(differences(&failed("A"), &failed("A")), []);
        assert_eq!(differences(&failed("A"), &failed("B")), [Part::Error]);
        for (part, name) in [
            (Part::Cost, "cost"),
            (Part::Result, "result"),
            (Part::Error, "error"),
            (Part::RootHash, "root hash"),
            (Part::ProofCost, "proof cost"),
            (Part::Proof, "proof"),
            (Part::Stored, "stored records"),
            (Part::Panic, "panic"),
            (Part::Observation, "observation"),
        ] {
            assert_eq!(part.name(), name);
        }
    }

    #[test]
    fn a_report_shows_a_long_line_where_it_starts_to_differ() {
        let long = |tail: &str| format!("proof 4096 {}{tail}", "ab".repeat(2000));
        let divergence = Divergence {
            step: 0,
            parts: vec![Part::Proof, Part::Observation],
            reference: vec!["cost same".to_string(), long("0123")],
            candidate: vec![
                "cost same".to_string(),
                long("4567"),
                "# only here".to_string(),
            ],
            family: None,
            at_no_operation: false,
        };
        let report = divergence.report(&case(vec![Op::Commit]), "one", "two");
        assert_eq!(
            report[..2],
            [
                "step 0 of 1: the engines differ in proof, observation",
                "  operation: Commit"
            ]
        );
        assert_eq!(report.len(), 6);
        assert!(report[2].starts_with("  one: proof …(from character 3911) "));
        assert!(report[2].ends_with("ab0123") && report[3].ends_with("ab4567"));
        assert!(report[2].chars().count() < LINE_CHARS + 60);
        assert_eq!(report[4..], ["  one: (nothing)", "  two: # only here"]);
        // A line cut before its end says so, and a short one is whole.
        let cut = around(&format!("root {}", "0".repeat(1000)), 0);
        assert!(cut.starts_with("root 000") && cut.ends_with('…'));
        assert_eq!(around("short", 2), "short");
        // A step past the case, which a report of another case would name.
        let stray = Divergence {
            step: 5,
            ..divergence.clone()
        };
        assert!(!stray.report(&case(Vec::new()), "one", "two")[1].contains("operation"));
        // A step at a place of a named open difference says which.
        let at_a_place = Divergence {
            family: Some(Family::DroppedTree),
            ..divergence
        };
        assert_eq!(
            at_a_place.report(&case(vec![Op::Commit]), "one", "two")[0],
            "step 0 of 1: the engines differ in proof, observation, at a place of the open \
             difference: a tree that was dropped flat, until the drain of its drop"
        );
    }

    #[test]
    fn tallies_add_up() {
        let mut tally = Tally {
            steps: 1,
            failed: 2,
            proofs: 3,
            walks: 4,
            records: 5,
            cut_short: 6,
            left_out: 10,
            families: Counts::default(),
            flat: flat_scene::Counts::default(),
            flat_over: flat_scene::OverAnotherType::default(),
            closes: Closes::default(),
            clean: 7,
            ended: 8,
            passed: 9,
            reference_checks: [1, 2, 3],
            broken: 13,
            judged: Judged {
                against_the_reference: 15,
                against_both: 16,
                against_the_copy: 17,
            },
            copies: 18,
            copied: 19,
            reference_ended: 20,
            computed_alike: 22,
            read_before_two_hand_overs: 23,
            with_no_host: [24, 25, 26],
            behind: DoneBehind {
                opens: 27,
                opens_with_commits: 28,
                commits_made: 29,
                opens_passed_over: 30,
                hand_overs: 31,
                hand_overs_inside: [1, 2, 3, 4, 5, 6],
                hand_overs_met_beside: 32,
                second_hand_overs: 33,
                hand_overs_of_nothing: 34,
                dry_runs: 35,
                unlogged: [36, 37, 38, 39, 40, 41],
                refused: [42, 43, 44, 45],
                readers: Readers {
                    quiet_opens: 91,
                    older: 92,
                    looks: 93,
                    behind_a_rollback: 94,
                    through_older: 95,
                },
            },
        };
        tally.add(&tally.clone());
        assert_eq!(
            tally,
            Tally {
                steps: 2,
                failed: 4,
                proofs: 6,
                walks: 8,
                records: 10,
                cut_short: 12,
                left_out: 20,
                families: Counts::default(),
                flat: flat_scene::Counts::default(),
                flat_over: flat_scene::OverAnotherType::default(),
                closes: Closes::default(),
                clean: 14,
                ended: 16,
                passed: 18,
                reference_checks: [2, 4, 6],
                broken: 26,
                judged: Judged {
                    against_the_reference: 30,
                    against_both: 32,
                    against_the_copy: 34,
                },
                copies: 36,
                copied: 38,
                reference_ended: 40,
                computed_alike: 44,
                read_before_two_hand_overs: 46,
                with_no_host: [48, 50, 52],
                behind: DoneBehind {
                    opens: 54,
                    opens_with_commits: 56,
                    commits_made: 58,
                    opens_passed_over: 60,
                    hand_overs: 62,
                    hand_overs_inside: [2, 4, 6, 8, 10, 12],
                    hand_overs_met_beside: 64,
                    second_hand_overs: 66,
                    hand_overs_of_nothing: 68,
                    dry_runs: 70,
                    unlogged: [72, 74, 76, 78, 80, 82],
                    refused: [84, 86, 88, 90],
                    readers: Readers {
                        quiet_opens: 182,
                        older: 184,
                        looks: 186,
                        behind_a_rollback: 188,
                        through_older: 190,
                    },
                },
            }
        );
    }

    /// The operations `ops` as what a database was given.
    fn given(ops: &[Op]) -> Vec<Cow<'_, Op>> {
        ops.iter().map(Cow::Borrowed).collect()
    }

    /// A copy is given what the database was given, in its order: an
    /// operation that the engine refuses is made again and refused
    /// again, and one that stands earlier in what was given is made
    /// earlier. `made` counts each.
    #[test]
    fn a_copy_is_given_what_the_database_was_given_in_its_order() {
        let grove_version = GroveVersion::latest();
        let tree = Op::Write(Write::Insert {
            path: Vec::new(),
            key: b"t".to_vec(),
            element: Element::empty_tree(),
        });
        let under = Op::Write(Write::Insert {
            path: vec![b"t".to_vec()],
            key: b"x".to_vec(),
            element: Element::new_item(vec![1]),
        });
        let below = Op::Read(Read::Query(Query {
            path: vec![b"t".to_vec()],
            items: vec![QueryItem::RangeFull],
            subquery_path: None,
            subquery_all: false,
            limit: None,
            left_to_right: true,
            raw: true,
        }));
        let rows = |ops: &[Op], read: &Op| {
            let at = scratch();
            let db = GroveDb::<StandIn>::open_with_engine(at.path()).expect("it opens");
            let mut made = 0;
            let mut runner =
                made_again(&db, &given(ops), grove_version, &mut made).expect("a copy");
            assert_eq!(made as usize, ops.len());
            match asked_of(&mut runner, read).expect("the read").step.outcome {
                Outcome::Returned(Value::Rows(rows)) => rows.len(),
                other => panic!("{other:?}"),
            }
        };
        let (a, c) = (insert(b"a", vec![1]), insert(b"c", vec![3]));
        // The insert below `t` is refused where no tree `t` is made
        // before it, and the copy goes on.
        let refused = [a.clone(), under.clone(), c.clone()];
        assert_eq!(rows(&refused, &all()), 2);
        let taken = [a.clone(), tree.clone(), under.clone(), c.clone()];
        assert_eq!(rows(&taken, &all()), 3);
        assert_eq!(rows(&taken, &below), 1);
        let too_late = [a, under, tree, c];
        assert_eq!(rows(&too_late, &all()), 3);
        assert_eq!(rows(&too_late, &below), 0);
    }

    #[test]
    fn a_panic_is_caught_where_it_is_asked_for_and_printed_elsewhere() {
        assert_eq!(catching(|| 7), Ok(7));
        let caught: Result<(), String> = catching(|| panic!("caught {}", 1));
        assert!(caught.expect_err("a panic").contains("caught 1"));
        // Inside another catch, and after it the outer one still catches.
        let outer: Result<(), String> = catching(|| {
            let inner: Result<(), String> = catching(|| panic!("inner"));
            assert!(inner.expect_err("a panic").contains("inner"));
            panic!("outer")
        });
        assert!(outer.expect_err("a panic").contains("outer"));
        // The hook hands a panic nobody catches to the hook that was there.
        let outside = std::thread::spawn(|| panic!("not caught")).join();
        assert!(outside.is_err());
    }

    /// A candidate that keeps what it should drop answers as the
    /// reference does and not as the copy of the reference that has
    /// lost it: a run that holds such a candidate to the copy stops at
    /// the first read that shows what was kept. Here the candidate is
    /// RocksDB itself. A batch's plain delete removes a tree that holds
    /// an item, a tree is made again at its key, and a read of the key
    /// that the old tree held finds the record on RocksDB. Held to the
    /// reference alone, as an engine is that does not say that it drops
    /// with the element, the same candidate runs to the end, and the
    /// case keeps no copy. Where what is stored is compared as well,
    /// the candidate is stopped sooner, at the delete: it stores the
    /// item, and the copy does not.
    #[test]
    fn a_candidate_that_keeps_what_leaves_with_an_element_is_stopped_by_the_copy() {
        let tree = |key: &[u8]| {
            Op::Write(Write::Insert {
                path: Vec::new(),
                key: key.to_vec(),
                element: Element::empty_tree(),
            })
        };
        let ops = vec![
            tree(b"p"),
            Op::Write(Write::Insert {
                path: vec![b"p".to_vec()],
                key: b"x".to_vec(),
                element: Element::new_item(vec![1]),
            }),
            Op::Commit,
            Op::Batch(vec![BatchOp::Delete {
                path: Vec::new(),
                key: b"p".to_vec(),
            }]),
            Op::Commit,
            tree(b"p"),
            Op::Read(Read::HasRaw {
                path: vec![b"p".to_vec()],
                key: b"x".to_vec(),
            }),
        ];
        let case = case(ops);

        let alone = compared(&case, &rocksdb(), &rocksdb(), Stored::Every(1));
        assert_eq!((alone.divergence, alone.copied_at), (None, None));
        assert_eq!(alone.tally.steps, 7);
        assert_eq!(alone.tally.judged.against_the_reference, 7);

        let kept = rocksdb().held_to_a_copy();
        let stored = compared(&case, &rocksdb(), &kept, Stored::Every(1));
        let found = stored.divergence.expect("a divergence");
        assert_eq!(found.step, 3, "{found:?}");
        assert!(found.parts.contains(&Part::Stored), "{found:?}");
        assert!(found.reference[0].starts_with(OF_THE_COPY), "{found:?}");

        let held = compared(&case, &rocksdb(), &kept, Stored::Never);
        let found = held.divergence.expect("a divergence");
        assert_eq!(found.step, 6);
        assert!(found.parts.contains(&Part::Result), "{found:?}");
        // The copy is kept from the plain delete on: the delete was
        // judged by the reference, the two steps after it by the one
        // answer of the reference and the copy.
        assert_eq!(held.copied_at, Some(3));
        let judged = Judged {
            against_the_reference: 4,
            against_both: 2,
            against_the_copy: 0,
        };
        assert_eq!(held.tally.judged, judged);
        assert_eq!((held.tally.copies, held.tally.copied), (1, 3));
    }

    /// The refusal of a commit whose transaction read before the last
    /// two hand-overs is the open difference only in a run that sets
    /// the size of a hand-over, only at the commit of a block that the
    /// reference took, and only in the words of that refusal.
    #[test]
    fn a_commit_refused_over_two_hand_overs_is_the_open_difference_in_a_sized_run_alone() {
        let step_of = |outcome: Outcome| Step {
            cost: Default::default(),
            outcome,
            root_hash: Some([1; 32]),
            proof: None,
        };
        let taken = || step_of(Outcome::Returned(Value::Nothing));
        let refused = || step_of(Outcome::Failed("StorageError".to_string()));
        let said = vec![format!(
            "commit failed: lignindb: the commit is no group of the log: \
             {READ_BEFORE_TWO_HAND_OVERS}"
        )];
        let other = vec!["commit failed: lignindb: a commit beside it wrote its keys".to_string()];
        let commit = Op::Commit;
        let is_it = refused_over_two_hand_overs;
        assert!(is_it(true, &commit, &taken(), &refused(), &said));
        // Not at the kit's own size.
        assert!(!is_it(false, &commit, &taken(), &refused(), &said));
        // Not for another refusal, nor where no word is said.
        assert!(!is_it(true, &commit, &taken(), &refused(), &other));
        assert!(!is_it(true, &commit, &taken(), &refused(), &[]));
        // Not where the reference refused the commit too, nor where the
        // candidate took it.
        assert!(!is_it(true, &commit, &refused(), &refused(), &said));
        assert!(!is_it(true, &commit, &taken(), &taken(), &said));
        // Not at another operation than the commit of the block.
        let drain = Op::FlushPendingDrops;
        assert!(!is_it(true, &drain, &taken(), &refused(), &said));
    }

    /// The refusal of a child beside a child tree that holds an element
    /// is the writer's on the grove versions 1 to 3 and on no later
    /// one.
    #[test]
    fn the_writer_has_the_refusal_of_a_child_beside_on_grove_versions_1_to_3_alone() {
        let versions = grovedb_version::version::GROVE_VERSIONS;
        assert!(versions.len() >= 5);
        for grove_version in versions.iter() {
            let number = grove_version.protocol_version;
            let the_writers = the_writer_refuses_a_child_beside(grove_version);
            assert_eq!(the_writers, (1..=3).contains(&number), "{number}");
        }
    }

    /// A stand-in that a run opens again, and that comes back from
    /// every open behind its first as `again` makes it: what a test
    /// plants in an open.
    fn stand_in_opened_again(
        again: impl Fn(&Path) -> Result<GroveDb<StandIn>, grovedb::Error> + Send + Sync + 'static,
    ) -> Side<StandIn> {
        let opened = std::sync::atomic::AtomicU64::new(0);
        let side = Side::opened_by("opened again", move |dir| {
            match opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
                0 => GroveDb::open_with_engine(dir),
                _ => again(dir),
            }
        });
        side.opened_again()
    }

    /// A stand-in that a run opens again as it is.
    fn stand_in_as_it_is() -> Side<StandIn> {
        stand_in_opened_again(|dir| GroveDb::open_with_engine(dir))
    }

    /// Two blocks with an insert each, behind the first of which the
    /// candidate's database is closed and opened again.
    fn opened_between_two_blocks() -> Case {
        let ops = vec![
            insert(b"a", vec![1]),
            Op::Commit,
            insert(b"b", vec![2]),
            Op::Commit,
        ];
        let mut behind = vec![Behind::Nothing; ops.len()];
        behind[1] = Behind::Opened;
        case(ops).doing(behind)
    }

    #[test]
    fn a_database_that_is_opened_again_between_two_blocks_answers_as_the_one_that_ran_on() {
        let case = opened_between_two_blocks();
        for stored_check in [Stored::Every(1), Stored::AtTheEnd, Stored::Never] {
            let run = compared(&case, &rocksdb(), &stand_in_as_it_is(), stored_check);
            assert_eq!(run.divergence, None, "{stored_check:?}");
            assert_eq!(run.tally.steps, 4);
            let opened = DoneBehind {
                opens: 1,
                ..DoneBehind::default()
            };
            // The stand-in is no engine of LigninDB: nothing is counted
            // of a log, a hand-over or a refusal.
            assert_eq!(run.tally.behind, opened, "{stored_check:?}");
            // What is stored is compared once more behind the open
            // where the run compares as it goes, and not where it
            // compares at the end.
            let never_closed = compared(&case, &rocksdb(), &stand_in(), stored_check);
            let more = u64::from(matches!(stored_check, Stored::Every(_)));
            assert_eq!(run.tally.walks, never_closed.tally.walks + more);
        }
    }

    /// A run of a side whose writer tries the open of its store fails
    /// where no trial ran.
    #[test]
    fn a_run_without_a_trial_of_the_open_is_told_apart() {
        let tried = stand_in().trying_the_open(true);
        let none = Tally::default();
        assert!(none.ran_no_trial(&tried));
        assert!(!none.ran_no_trial(&stand_in()));
        assert!(!none.ran_no_trial(&stand_in().trying_the_open(false)));
        let one = Tally {
            behind: DoneBehind {
                dry_runs: 1,
                ..DoneBehind::default()
            },
            ..Tally::default()
        };
        assert!(!one.ran_no_trial(&tried));
    }

    /// What a case says behind its operations is done to the database
    /// of a side that takes it, and of no other.
    #[test]
    fn a_side_that_is_not_opened_again_is_left_as_it_is() {
        let case = opened_between_two_blocks();
        let run = compared(&case, &rocksdb(), &stand_in(), Stored::Every(1));
        assert_eq!(run.divergence, None);
        assert_eq!(run.tally.behind, DoneBehind::default());
    }

    #[test]
    fn a_database_that_does_not_open_again_is_a_divergence_behind_its_commit() {
        let case = opened_between_two_blocks();
        let worn_out = stand_in_that_opens(1, Fault::None).opened_again();
        let run = compared(&case, &rocksdb(), &worn_out, Stored::Every(1));
        let divergence = run.divergence.expect("the open");
        assert_eq!(
            (divergence.step, &divergence.parts),
            (1, &vec![Part::Opened])
        );
        assert_eq!(divergence.reference, ["a database that is opened again"]);
        let said = &divergence.candidate[0];
        assert!(said.contains("no database any more"), "{said}");
        assert_eq!(run.tally.behind.opens, 0);
        let report = divergence.report(&case, "rocksdb", "worn out");
        assert!(report[0].ends_with("the engines differ in the store opened again"));
        assert_eq!(report[1], "  behind the operation: Commit");
    }

    #[test]
    fn a_database_that_comes_back_without_its_commits_differs_in_its_root_hash() {
        let case = opened_between_two_blocks();
        for stored_check in [Stored::Every(1), Stored::Never] {
            // The open behind the first gives another database, which
            // holds nothing.
            let forgetful = stand_in_opened_again(|dir| {
                let anew = dir.join("anew");
                std::fs::create_dir_all(&anew).expect("a directory");
                GroveDb::open_with_engine(anew)
            });
            let run = compared(&case, &rocksdb(), &forgetful, stored_check);
            let divergence = run.divergence.expect("the root hash");
            assert_eq!(
                (divergence.step, &divergence.parts),
                (1, &vec![Part::Opened, Part::RootHash])
            );
            assert!(divergence.reference[0].starts_with("root hash "));
            assert!(divergence.candidate[0].starts_with("root hash "));
            assert_ne!(divergence.reference, divergence.candidate);
        }
    }

    #[test]
    fn a_record_that_an_open_leaves_is_a_divergence_where_what_is_stored_is_compared() {
        let case = opened_between_two_blocks();
        // The open behind the first leaves a record that no hash covers.
        let leaving = || {
            stand_in_opened_again(|dir| {
                let db = GroveDb::<StandIn>::open_with_engine(dir)?;
                db.put_aux(b"left", b"behind", None, None).unwrap()?;
                Ok(db)
            })
        };
        let run = compared(&case, &rocksdb(), &leaving(), Stored::Every(1));
        let divergence = run.divergence.expect("the record");
        assert_eq!(
            (divergence.step, &divergence.parts),
            (1, &vec![Part::Opened, Part::Stored])
        );
        assert_eq!(
            divergence.candidate,
            ["aux / key 6c656674 = 6 bytes 626568696e64"]
        );
        // Compared at the end, the record shows behind the last
        // operation, as a record of no open.
        let run = compared(&case, &rocksdb(), &leaving(), Stored::AtTheEnd);
        let divergence = run.divergence.expect("the record");
        assert_eq!(
            (divergence.step, &divergence.parts),
            (3, &vec![Part::Stored])
        );
        let unseen = compared(&case, &rocksdb(), &leaving(), Stored::Never);
        assert_eq!(unseen.divergence, None);
    }

    /// A snapshot is a transaction of the database, which a close would
    /// end for the candidate alone: an open that a case draws while
    /// one is open is not made, and counted. An open behind the last
    /// operation is followed by the comparison of what is stored where
    /// the run compares it at the end.
    #[test]
    fn an_open_is_not_made_while_a_snapshot_is_open() {
        let ops = vec![
            insert(b"a", vec![1]),
            Op::Commit,
            Op::Transaction(TransactionOp::OpenSnapshot),
            insert(b"b", vec![2]),
            Op::Commit,
            Op::Transaction(TransactionOp::CloseSnapshot),
            insert(b"c", vec![3]),
            Op::Commit,
        ];
        let mut behind = vec![Behind::Nothing; ops.len()];
        behind[4] = Behind::Opened;
        behind[7] = Behind::HandedOverAndOpened;
        let case = case(ops).doing(behind);
        let run = compared(&case, &rocksdb(), &stand_in_as_it_is(), Stored::AtTheEnd);
        assert_eq!(run.divergence, None);
        let done = run.tally.behind;
        assert_eq!((done.opens, done.opens_passed_over), (1, 1));
        assert_eq!(run.tally.walks, 2);
        let never_closed = compared(&case, &rocksdb(), &stand_in(), Stored::AtTheEnd);
        assert_eq!(never_closed.tally.walks, 1);
    }

    /// A refusal by a name of the list is told of the writer over a
    /// store on a file alone, of an operation that the reference took,
    /// and by the words of the refusal.
    #[test]
    fn a_refusal_by_a_name_of_the_list_is_the_writers_over_a_file_alone() {
        use lignindb::writer::Unlogged;

        let step_of = |outcome: Outcome| Step {
            cost: Default::default(),
            outcome,
            root_hash: Some([1; 32]),
            proof: None,
        };
        let taken = || step_of(Outcome::Returned(Value::Nothing));
        let refused = || step_of(Outcome::Failed("StorageError".to_string()));
        let said = |reason: Unlogged| vec![format!("commit failed: {NOT_YET_ON_A_FILE}{reason}")];
        let is_it = refused_on_a_file;
        for (at, reason) in REFUSED_ON_A_FILE.into_iter().enumerate() {
            assert_eq!(is_it(true, &taken(), &refused(), &said(reason)), Some(at));
            assert_eq!(is_it(false, &taken(), &refused(), &said(reason)), None);
            assert_eq!(is_it(true, &refused(), &refused(), &said(reason)), None);
            assert_eq!(is_it(true, &taken(), &taken(), &said(reason)), None);
        }
        // A reason that is not in the list is no named refusal, nor
        // is one of its reasons in other words.
        for reason in Unlogged::ALL {
            let listed = REFUSED_ON_A_FILE.contains(&reason);
            let named = is_it(true, &taken(), &refused(), &said(reason));
            assert_eq!(named.is_some(), listed, "{reason:?}");
        }
        let other = vec![format!("commit failed: {}", Unlogged::Rows)];
        assert_eq!(is_it(true, &taken(), &refused(), &other), None);
        assert_eq!(is_it(true, &taken(), &refused(), &[]), None);
    }
}
