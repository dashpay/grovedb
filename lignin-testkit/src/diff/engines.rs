//! The two engines the fuzzer compares.
//!
//! [`Reference`] is the engine every answer is measured against: RocksDB,
//! as `GroveDb` runs on it today. [`Candidate`] is the engine under test:
//! LigninDB's engine, [`LigninEngine`] (GROVE-10). [`StandIn`] is RocksDB
//! again, behind an [`Engine`] implementation of its own: the candidate
//! before LigninDB's engine existed, and still the engine a defect is
//! planted in.
//!
//! # Registering an engine
//!
//! The candidate is one line, the type alias [`Candidate`]. The engine it
//! names has to be a [`StreamEngine`], which every engine a workload stream
//! is applied to is: one function that says whether a transaction is a
//! snapshot read transaction. Nothing else in the fuzzer names an engine.
//!
//! # Why a stand-in can differ
//!
//! `GroveDb<StandIn>` is a second instance of all of GroveDB, compiled
//! against the seam and nothing below it, so it reaches RocksDB only
//! through the operations of `Engine`. It differs from the reference in the
//! one way the seam allows an engine to differ and LigninDB does: the
//! transaction of a read that was given none is pinned to the state
//! committed when it starts (RD2 of `docs/lignindb/transactions.md`), where
//! the RocksDB engine starts a write transaction for it. A read that wrote
//! through its transaction is refused on the stand-in and not on the
//! reference, and the fuzzer reports the step.
//!
//! It is also where a defect is planted, so that the fuzzer is shown to
//! find one ([`Fault`]).

#![expect(
    clippy::result_large_err,
    reason = "a database is opened with GroveDB's own error, whatever its size"
)]

use std::{fmt, path::Path, str::FromStr};

use grovedb::{engine::SubtreeCursor, Engine, GroveDb, LigninEngine, RocksDbEngine, Transaction};
use grovedb_costs::{CostContext, CostResult};
use grovedb_path::SubtreePath;
use grovedb_storage::{
    flat::{PendingPrefixDropRecord, PendingPrefixDrops, SubtreePrefix},
    Error as StorageError,
};

use lignindb::writer::Unlogged;

#[cfg(doc)]
use super::pair::DoneBehind;
use super::pair::Side;
use crate::workload::StreamEngine;

/// The engine the candidate is compared with.
pub type Reference = RocksDbEngine;

/// The engine under test: LigninDB's. Its store is read by LigninDB's
/// physical checker when a case has ended, in any build, and what the
/// checker finds is a divergence of the case ([`super::close`]). In a
/// debug build a database of it is checked again when it is closed, and a
/// store that only that check calls unsound is a panic of the case that
/// closed it.
pub type Candidate = LigninEngine;

/// The variable of the environment that sets at how many bytes of
/// groups the candidate that keeps nothing hands its commits over
/// ([`keeping_nothing`]): 1 for a hand-over behind every commit.
pub const HAND_OVER_AT: &str = "LIGNIN_DIFF_HAND_OVER_AT";

/// The variable of the environment that, where it is set, has the
/// candidate that keeps nothing try no hand-over behind the commits
/// that it does not hand over ([`keeping_nothing`]).
pub const HAND_OVERS_ALONE: &str = "LIGNIN_DIFF_HAND_OVERS_ALONE";

/// At how many bytes of groups the candidate that keeps nothing hands
/// its commits over where the environment sets no other size: a case
/// is short, and the engine's own size would leave most of them with
/// no hand-over.
pub const HANDS_OVER_AT: usize = 4096;

/// How the candidate that keeps nothing hands over in this process: the
/// size that [`HAND_OVER_AT`] sets, where it sets one, and whether a
/// hand-over is tried behind every commit that is not handed over.
pub fn hand_overs() -> (Option<usize>, bool) {
    let at = std::env::var(HAND_OVER_AT).ok();
    let at = at.and_then(|bytes| bytes.parse::<usize>().ok());
    (at, std::env::var_os(HAND_OVERS_ALONE).is_none())
}

/// The candidate written through the writer that keeps nothing
/// (`LigninEngine::open_keeping_nothing`), as one of the two engines of a
/// comparison: every database of a case is opened so. What a case writes
/// is read through its transactions, and none of it is in the files of
/// the store when the case has ended.
///
/// Its commits are handed over at [`HANDS_OVER_AT`] bytes of groups,
/// or at the size that the environment sets ([`HAND_OVER_AT`]), and a
/// hand-over is tried behind every commit between unless the
/// environment says otherwise ([`HAND_OVERS_ALONE`]).
pub fn keeping_nothing() -> Side<Candidate> {
    let (at, tried) = hand_overs();
    keeping_nothing_handing_over(at, tried)
}

/// [`keeping_nothing`], handing over at `at` bytes of groups, or with
/// `None` at [`HANDS_OVER_AT`], and with a hand-over tried
/// behind every commit between where `tried` says so. A side that is
/// given a size is one of a run that sets it
/// ([`Side::handing_over_at_a_set_size`]).
pub fn keeping_nothing_handing_over(at: Option<usize>, tried: bool) -> Side<Candidate> {
    let side = Side::opened_by("LigninEngine keeping nothing", move |dir| {
        let options = lignindb::Options::default();
        let opened = LigninEngine::open_keeping_nothing(dir, &options)?;
        opened.unkept_hand_over_at(at.unwrap_or(HANDS_OVER_AT));
        // What a hand-over would refuse is answered at the commit that
        // left the group so, also in a build that does not ask by
        // itself.
        if tried {
            opened.unkept_try_every_commit();
        }
        Ok(GroveDb::from_engine(opened))
    });
    side.keeping_nothing()
        .handing_over_at_a_set_size(at.is_some())
}

/// How the writer over a store on a file begins the refusal of a
/// commit that its log does not take yet
/// (`lignindb::writer::WriterError`): the reason follows.
pub const NOT_YET_ON_A_FILE: &str = "the commit is none that a store on a file takes yet: ";

/// The commits that the writer over a store on a file refuses by name
/// and RocksDB takes, by the reason of the refusal
/// (`lignindb::writer::Unlogged`): one that moves or clears a subtree,
/// one that leaves a record in a Merk which no node links, one that
/// states something of a Merk which no element hosts, and one that
/// states the root of a hosted Merk which no record of its group names.
///
/// This is the one list of those reasons. Where the reference took an
/// operation, such a candidate refused it for a reason of the list and
/// the answers are of no named open difference, the case ends there
/// and is counted under the reason ([`DoneBehind::refused`]); a
/// refusal for another reason of `Unlogged` is compared as any other
/// answer. A reason goes out of the list when the writer takes such a
/// commit. What a run counts of the writer that
/// keeps nothing, a commit over two hand-overs and a Merk that no
/// element hosts, is apart from this list.
pub const REFUSED_ON_A_FILE: [Unlogged; 4] = [
    Unlogged::Rows,
    Unlogged::Unlinked,
    Unlogged::Unhosted,
    Unlogged::Host,
];

/// The workloads of the suite whose cases come to a refusal of
/// [`REFUSED_ON_A_FILE`] often, each with the reason that it comes to:
/// `index-rekey` and `moves` move a tree with what it holds, and a
/// block of `index-aggregates`, of `wide-ranks` or of
/// `conditional-writes` can leave a record that no node links. A run
/// that is told so takes no stream from them, and not the scene of
/// trees that keep flat records and have keyed children, whose cases
/// come to both reasons
/// ([`Shape::seldom_refused`](super::case::Shape::seldom_refused)), so
/// that most of its cases go to their end: what still comes to a
/// refusal is counted by its name. A workload goes out of this list
/// with its reason.
pub const OFTEN_REFUSED_ON_A_FILE: [(&str, Unlogged); 5] = [
    ("index-rekey", Unlogged::Rows),
    ("moves", Unlogged::Rows),
    ("index-aggregates", Unlogged::Unlinked),
    ("wide-ranks", Unlogged::Unlinked),
    ("conditional-writes", Unlogged::Unlinked),
];

/// The candidate written through the writer over a page store on a
/// file (`LigninEngine::open_over_a_store`), as one of the two engines
/// of a comparison: every database of a case is opened so, and where
/// the case says it the database is closed and opened so again in its
/// directory, which holds the store, unless a snapshot is open on it
/// ([`Side::opened_again`]).
///
/// Its commits are handed over where the case says so and nowhere
/// else, unless the environment sets a size ([`HAND_OVER_AT`]). The
/// open of its store is tried behind every commit that the writer
/// takes, in any build and whatever the environment says: how often is
/// counted ([`DoneBehind::dry_runs`]), and `fuzz` and `case` fail a
/// run in which no trial ran ([`Side::trying_the_open`]). That trial
/// is what can show a store which an open would make otherwise than
/// the database that ran where no answer of GroveDB shows it.
pub fn over_a_store() -> Side<Candidate> {
    let (at, _) = hand_overs();
    over_a_store_handing_over(at, true)
}

/// [`over_a_store`], handing over at `at` bytes of groups beside what
/// a case says, or with `None` only where a case says so, and with the
/// open tried behind every commit between where `tried` says so.
pub fn over_a_store_handing_over(at: Option<usize>, tried: bool) -> Side<Candidate> {
    let name = "LigninEngine over a store on a file";
    let side = Side::opened_by(name, move |dir| {
        // This candidate is the writer as it is, whatever rule a run
        // on the thread took out of it before
        // ([`over_a_store_planting`]).
        #[cfg(feature = "planted")]
        lignindb::writer::plant(None);
        opened_over_a_store(dir, at, tried)
    });
    side.keeping_nothing()
        .handing_over_at_a_set_size(at.is_some())
        .on_a_file()
        .opened_again()
        .trying_the_open(tried)
}

/// A database of the writer over the page store in `dir`, made or
/// opened again, as [`over_a_store_handing_over`] opens one: its
/// commits are handed over at `at` bytes of groups, or with `None`
/// only where the caller asks the engine to, and with `tried` the
/// writer tries the hand-over and the open behind its commits. A rule
/// that a run took out of the writer on this thread stays out
/// ([`over_a_store_planting`]): the sides of this module set that
/// before they open.
pub fn opened_over_a_store(
    dir: &Path,
    at: Option<usize>,
    tried: bool,
) -> Result<GroveDb<Candidate>, grovedb::Error> {
    opened_over_a_store_with(dir, &lignindb::Options::default(), at, tried)
}

/// [`opened_over_a_store`], with the options of the engine's database:
/// for a caller whose database is on another file layer than the
/// process's, or is opened with other settings than the engine's own.
pub fn opened_over_a_store_with(
    dir: &Path,
    options: &lignindb::Options,
    at: Option<usize>,
    tried: bool,
) -> Result<GroveDb<Candidate>, grovedb::Error> {
    let opened = LigninEngine::open_over_a_store(dir, options)?;
    opened.unkept_hand_over_at(at.unwrap_or(usize::MAX));
    if tried {
        opened.unkept_try_every_commit();
    }
    Ok(GroveDb::from_engine(opened))
}

/// The rules of the writer that a run can take out, as
/// [`over_a_store_planting`] is told them: the names that
/// `lignindb::writer::Fault` has for the rules of what a commit states
/// to the log of a store. For the rule that states one thing of a group
/// otherwise, the
/// thing follows a colon, by its name in `lignindb::writer::Said`.
pub const PLANTS: &str = "EntryLeftOut, DropRecordLeftOut, UnlinkedToTheLog, \
                          HostInPartToTheLog, NoWayToTheLog, AnewUnsaidToTheLog or \
                          SaidOtherwiseToTheLog:THING";

/// The rule of the writer that `name` names among [`PLANTS`].
#[cfg(feature = "planted")]
fn plant_named(name: &str) -> Option<lignindb::writer::Fault> {
    use lignindb::writer::{Fault, Said};

    let alone = [
        Fault::EntryLeftOut,
        Fault::DropRecordLeftOut,
        Fault::UnlinkedToTheLog,
        Fault::HostInPartToTheLog,
        Fault::NoWayToTheLog,
        Fault::AnewUnsaidToTheLog,
    ];
    let named = |fault: &Fault| format!("{fault:?}") == name;
    if let Some(fault) = alone.into_iter().find(named) {
        return Some(fault);
    }
    let thing = name.strip_prefix("SaidOtherwiseToTheLog:")?;
    let mut said = Said::ALL.into_iter();
    let said = said.find(|said| format!("{said:?}") == thing);
    said.map(Fault::SaidOtherwiseToTheLog)
}

/// [`over_a_store`] with the rule `plant` of the writer taken out
/// ([`PLANTS`]): the candidate of a run that is to show it missing. The
/// rule is out for the thread that opens a database of the side, which
/// is the thread of the run, and stays out on it.
///
/// Only a build of the test kit with its feature `planted` takes a
/// rule out: any other answers that it plants nothing. Such a run
/// alone reads the switch of the environment that leaves the trial of
/// the open out ([`HAND_OVERS_ALONE`]; a debug build of the engine
/// tries all the same), to show what the database that is opened
/// again shows by itself.
pub fn over_a_store_planting(plant: &str) -> Result<Side<Candidate>, String> {
    #[cfg(feature = "planted")]
    {
        let Some(fault) = plant_named(plant) else {
            return Err(format!(
                "`{plant}` is no rule of the writer that a run takes out: {PLANTS} are"
            ));
        };
        let (at, tried) = hand_overs();
        let name = format!("LigninEngine over a store on a file, without {plant}");
        let side = Side::opened_by(&name, move |dir| {
            lignindb::writer::plant(Some(fault));
            opened_over_a_store(dir, at, tried)
        });
        Ok(side
            .keeping_nothing()
            .handing_over_at_a_set_size(at.is_some())
            .on_a_file()
            .opened_again()
            .trying_the_open(tried))
    }
    #[cfg(not(feature = "planted"))]
    Err(format!(
        "this build takes no rule out of the writer: `--plant {plant}` needs the test kit built \
         with its feature `planted`"
    ))
}

/// A defect planted in a [`StandIn`].
///
/// The byte faults change a single cost by a single byte, and only for one
/// size of write: what an engine that works a charge out from logical sizes
/// gets wrong at one boundary. Root hashes, results and proofs stay as they
/// are. The unreclaimed fault changes none of those and no cost either:
/// only what is stored shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    /// No defect.
    #[default]
    None,
    /// A batch that adds exactly this many bytes is charged for one more.
    AddedByte {
        /// The added bytes of the batches charged wrongly.
        when_added: u32,
    },
    /// A batch whose settling loads exactly this many bytes, for the
    /// deletes it holds that carry no cost, is charged for one more.
    LoadedByte {
        /// The loaded bytes of the batches charged wrongly.
        when_loaded: u64,
    },
    /// The engine panics where a batch adds exactly this many bytes.
    Panic {
        /// The added bytes of the batches the engine panics on.
        when_added: u32,
    },
    /// A flush of the pending drops frees nothing: the records of a
    /// subtree that was dropped flat stay under its prefixes.
    Unreclaimed,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::None => write!(f, "none"),
            Fault::AddedByte { when_added } => write!(f, "added-byte:{when_added}"),
            Fault::LoadedByte { when_loaded } => write!(f, "loaded-byte:{when_loaded}"),
            Fault::Panic { when_added } => write!(f, "panic:{when_added}"),
            Fault::Unreclaimed => write!(f, "unreclaimed"),
        }
    }
}

impl FromStr for Fault {
    type Err = String;

    /// A fault as [`fmt::Display`] writes it: `none`, `added-byte:N`,
    /// `loaded-byte:N`, `panic:N` or `unreclaimed`.
    fn from_str(text: &str) -> Result<Self, String> {
        let unknown = || {
            format!(
                "`{text}` is not a fault: none, added-byte:N, loaded-byte:N, panic:N or \
                 unreclaimed are faults"
            )
        };
        match text {
            "none" => return Ok(Fault::None),
            "unreclaimed" => return Ok(Fault::Unreclaimed),
            _ => {}
        }
        let (kind, size) = text.split_once(':').ok_or_else(unknown)?;
        match kind {
            "added-byte" => size
                .parse()
                .map(|when_added| Fault::AddedByte { when_added }),
            "loaded-byte" => size
                .parse()
                .map(|when_loaded| Fault::LoadedByte { when_loaded }),
            "panic" => size.parse().map(|when_added| Fault::Panic { when_added }),
            _ => return Err(unknown()),
        }
        .map_err(|_| unknown())
    }
}

/// RocksDB behind a second implementation of [`Engine`]: what stands in for
/// LigninDB until it exists.
///
/// Every operation is the RocksDB engine's, with two exceptions. A read
/// that was given no transaction gets a snapshot read transaction. And an
/// engine opened with a [`Fault`] has that defect.
pub struct StandIn {
    engine: RocksDbEngine,
    fault: Fault,
}

impl StandIn {
    /// A stand-in over an open RocksDB engine, with `fault` planted.
    pub fn over(engine: RocksDbEngine, fault: Fault) -> Self {
        StandIn { engine, fault }
    }

    /// Opens the database at `path` with `fault` planted.
    pub fn open_with_fault<P: AsRef<Path>>(path: P, fault: Fault) -> Result<Self, StorageError> {
        RocksDbEngine::open(path).map(|engine| Self::over(engine, fault))
    }

    /// This engine with `fault` planted, as one of the two engines of a
    /// comparison.
    pub fn side(fault: Fault) -> Side<Self> {
        let name = match fault {
            Fault::None => "StandIn".to_string(),
            fault => format!("StandIn with {fault}"),
        };
        Side::opened_by(&name, move |dir| {
            Self::open_with_fault(dir, fault)
                .map(GroveDb::from_engine)
                .map_err(Into::into)
        })
    }
}

impl StreamEngine for StandIn {
    fn is_snapshot_read(transaction: &Transaction<'_, Self>) -> bool {
        RocksDbEngine::is_snapshot_read(transaction)
    }
}

impl PendingPrefixDrops for StandIn {
    fn pending_prefix_drop_records(&self) -> Result<Vec<PendingPrefixDropRecord>, StorageError> {
        self.engine.pending_prefix_drop_records()
    }

    fn delete_prefix_ranges(&self, prefixes: &[SubtreePrefix]) -> Result<(), StorageError> {
        if self.fault == Fault::Unreclaimed {
            return Ok(());
        }
        self.engine.delete_prefix_ranges(prefixes)
    }

    fn remove_pending_prefix_drop_record(
        &self,
        primary_prefix: &SubtreePrefix,
    ) -> Result<(), StorageError> {
        self.engine
            .remove_pending_prefix_drop_record(primary_prefix)
    }
}

impl Engine for StandIn {
    type Applied = <RocksDbEngine as Engine>::Applied;
    type Batch = <RocksDbEngine as Engine>::Batch;
    type ImmediateSubtree<'db> = <RocksDbEngine as Engine>::ImmediateSubtree<'db>;
    type Subtree<'db> = <RocksDbEngine as Engine>::Subtree<'db>;
    type SubtreeMove<'db> = <RocksDbEngine as Engine>::SubtreeMove<'db>;
    type Transaction<'db> = <RocksDbEngine as Engine>::Transaction<'db>;
    type WriteGroup = <RocksDbEngine as Engine>::WriteGroup;
    type WriteScope<'db> = <RocksDbEngine as Engine>::WriteScope<'db>;

    fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        Self::open_with_fault(path, Fault::None)
    }

    fn open_checkpoint<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        RocksDbEngine::open_checkpoint(path).map(|engine| Self::over(engine, Fault::None))
    }

    fn create_checkpoint<P: AsRef<Path>>(&self, path: P) -> Result<(), StorageError> {
        self.engine.create_checkpoint(path)
    }

    fn flush(&self) -> Result<(), StorageError> {
        self.engine.flush()
    }

    fn wipe(&self) -> Result<(), StorageError> {
        self.engine.wipe()
    }

    fn start_transaction(&self) -> Self::Transaction<'_> {
        self.engine.start_transaction()
    }

    fn start_snapshot_read_transaction(&self) -> Self::Transaction<'_> {
        self.engine.start_snapshot_read_transaction()
    }

    fn start_read_transaction(&self) -> Self::Transaction<'_> {
        self.engine.start_snapshot_read_transaction()
    }

    fn commit_transaction(
        &self,
        transaction: Self::Transaction<'_>,
    ) -> CostResult<(), StorageError> {
        self.engine.commit_transaction(transaction)
    }

    fn rollback_transaction(
        &self,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), StorageError> {
        self.engine.rollback_transaction(transaction)
    }

    fn set_savepoint(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.engine.set_savepoint(transaction)
    }

    fn rollback_to_savepoint(
        &self,
        transaction: &Self::Transaction<'_>,
    ) -> Result<(), StorageError> {
        self.engine.rollback_to_savepoint(transaction)
    }

    fn begin_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.engine.begin_undo_scope(transaction)
    }

    fn finish_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.engine.finish_undo_scope(transaction)
    }

    fn rollback_undo_scope(&self, transaction: &Self::Transaction<'_>) -> Result<(), StorageError> {
        self.engine.rollback_undo_scope(transaction)
    }

    fn undo_scope_depth(&self, transaction: &Self::Transaction<'_>) -> usize {
        self.engine.undo_scope_depth(transaction)
    }

    fn is_poisoned(&self, transaction: &Self::Transaction<'_>) -> bool {
        self.engine.is_poisoned(transaction)
    }

    fn open_write_scope<'a>(
        &'a self,
        transaction: &'a Self::Transaction<'_>,
    ) -> Result<Self::WriteScope<'a>, StorageError> {
        self.engine.open_write_scope(transaction)
    }

    fn scope_transaction<'s, 'a: 's>(scope: &'s Self::WriteScope<'a>) -> &'s Self::Transaction<'a> {
        RocksDbEngine::scope_transaction(scope)
    }

    fn merge_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), StorageError> {
        self.engine.merge_write_scope(scope)
    }

    fn rollback_write_scope(&self, scope: Self::WriteScope<'_>) -> Result<(), StorageError> {
        self.engine.rollback_write_scope(scope)
    }

    fn rolls_back_write_scopes(&self) -> bool {
        self.engine.rolls_back_write_scopes()
    }

    fn subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.engine.subtree(path, batch, transaction)
    }

    fn subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        batch: Option<&'a Self::Batch>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::Subtree<'a>> {
        self.engine.subtree_by_prefix(prefix, batch, transaction)
    }

    fn immediate_subtree<'a, 'b, B>(
        &'a self,
        path: SubtreePath<'b, B>,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>>
    where
        B: AsRef<[u8]> + 'b,
    {
        self.engine.immediate_subtree(path, transaction)
    }

    fn immediate_subtree_by_prefix<'a>(
        &'a self,
        prefix: SubtreePrefix,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::ImmediateSubtree<'a>> {
        self.engine.immediate_subtree_by_prefix(prefix, transaction)
    }

    fn settle_batch(
        &self,
        group: &mut Self::WriteGroup,
        batch: Self::Batch,
    ) -> CostResult<(), StorageError> {
        let mut settled = self.engine.settle_batch(group, batch);
        if let Fault::LoadedByte { when_loaded } = self.fault
            && settled.cost.storage_loaded_bytes == when_loaded
        {
            settled.cost.storage_loaded_bytes += 1;
        }
        settled
    }

    fn apply_write_group(
        &self,
        group: Self::WriteGroup,
        transaction: &Self::Transaction<'_>,
    ) -> CostResult<Self::Applied, StorageError> {
        let mut applied = self.engine.apply_write_group(group, transaction);
        let added = &mut applied.cost.storage_cost.added_bytes;
        match self.fault {
            Fault::AddedByte { when_added } if *added == when_added => *added += 1,
            Fault::Panic { when_added } if *added == when_added => {
                panic!("the planted fault: a batch added {when_added} bytes")
            }
            _ => {}
        }
        applied
    }

    fn retarget_cursor<'db>(
        cursor: SubtreeCursor<'db, Self>,
        prefix: SubtreePrefix,
    ) -> SubtreeCursor<'db, Self> {
        RocksDbEngine::retarget_cursor(cursor, prefix)
    }

    fn move_subtree<'a>(
        &'a self,
        from: SubtreePrefix,
        to: SubtreePrefix,
        batch: &'a Self::Batch,
        transaction: &'a Self::Transaction<'_>,
    ) -> CostContext<Self::SubtreeMove<'a>> {
        self.engine.move_subtree(from, to, batch, transaction)
    }
}
