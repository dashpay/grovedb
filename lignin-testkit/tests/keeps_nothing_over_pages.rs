//! The writer that keeps nothing (`lignindb::writer`) over pages that
//! hold something. The set-up of a case is written through the writer
//! and made pages of its store, and the writer reads those pages as its
//! base from then on. The operations that follow are compared with
//! RocksDB by the differential runner (`lignin_testkit::diff`): every
//! answer, cost, root hash and proof, and the records that the two
//! store, those under the path of a tree that is gone included, first
//! of the pages as they stand and then after every write. Each run is
//! made a second time with today's engine in the writer's place, and
//! the two runs have to end alike. Where today's engine itself differs
//! from RocksDB over the pages, the runner cannot know the difference
//! from the operations of the case: the case names it as the list of
//! today's engine has it ([`Listed`]), and the writer is held to
//! today's engine instead, record for record. Where the writer differs
//! from RocksDB and today's engine does not, the case runs a third time
//! with the writer that asks the pages' directory for every prefix: a
//! difference that shows there again is the writer's own, and not of
//! the open through the host ([`Wrong::owed`]).
//!
//! # The rule of a difference
//!
//! **A case names the difference it expects. A difference that no case
//! names fails the test, and so does a named one that does not show.**
//!
//! A name is taken from the list of today's engine
//! (`docs/lignindb/engine.md`), with the parts that differ and a line
//! of the report ([`Listed`]): it stands for one difference, and it
//! goes when that difference goes, since the test fails until it is
//! taken out. No case passes because two engines differ somewhere, and
//! none because they were once known to. Every differential test of
//! the writer keeps this rule, and so does every one that is added for
//! what is built on the writer.
//!
//! A test of GroveDB's library that runs on the writer starts with a
//! store that holds nothing, and pages are made of what it writes only
//! where its commits come to the size of a hand-over. These tests are
//! where every subtree of a set-up is opened from the pages.
//!
//! - [`a_tree_of_every_kind`], a test for each grove version: every
//!   kind of tree that the element zoo leaves, one tree of each.
//! - [`a_tree_of_flat_records_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb`]:
//!   a tree whose element has no field for the root of a Merk: with
//!   nothing in it, with records, and, on the grove versions that take
//!   one, with a keyed child.
//! - [`a_child_made_under_the_key_of_a_record_of_its_tree_takes_the_record_over_pages`]:
//!   a keyed child that is made under the key of a record of such a
//!   tree: its node takes the record.
//! - [`a_tree_that_was_emptied_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb`]:
//!   a Merk with no node, which the cell of its host names no root for,
//!   and a tree that was never written into.
//! - [`an_indexed_tree_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb`]:
//!   an indexed tree with entries, with its entries deleted, deleted,
//!   and deleted and made again: the Merks of an emptied tree are among
//!   the namespaces, and a secondary that is made again reads the
//!   root-key record that the old one left.
//! - [`a_subtree_under_what_is_no_tree_in_the_pages_is_dropped_replaced_and_made_again`]:
//!   a subtree under an item, and one that no element hosts, each
//!   entered by a record that a handle of the engine wrote.
//! - [`a_tree_whose_flat_drop_is_pending_in_the_pages_is_made_again_as_on_rocksdb`]:
//!   a prefix whose tree was dropped flat and whose mark stands.
//! - [`the_workloads_of_the_suite_go_on`], in four tests: every
//!   workload of the suite, split at a block, with the list of those
//!   whose later blocks the writer does not yet take as RocksDB does
//!   ([`OWED`]).
//! - [`every_kind_of_answer_occurs_in_the_workloads_of_the_suite`]:
//!   the answers counted over the whole suite, each kind more than
//!   zero. It is of a writer that is opened over the pages of a store,
//!   and is ignored until one is.
//! - [`a_namespace_that_the_writer_is_not_given_is_caught_by_the_directory_asked_beside`]:
//!   the writer is opened without one of the subtrees that no host's
//!   cell answers for, and a build with debug assertions, which asks
//!   the pages' directory beside every answer, stops at the first ask
//!   of it. It is ignored for the same reason.
//!
//! Each test prints how often the writer asked its pages what they
//! hold of a prefix ([`Kinds`]). A writer that wrote every page of its
//! store itself has what is entered from its views, and asks the pages
//! for none of it: each test asserts that every count is zero
//! ([`Kinds::none_asked`]).

// The runner compares two engines through the `Engine` seam, which the
// engine the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]
// `grovedb::Error` is large, and the openers of a side return it.
#![allow(clippy::result_large_err)]

use std::collections::BTreeSet;

use grovedb::{
    engine::{lignin::LigninEngine, SubtreeHandle},
    operations::{
        delete::{ClearOptions, DeleteOptions},
        insert::InsertOptions,
    },
    BackwardsReferences, Element, GroveDb,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, FlatStore};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_testkit::{
    diff::{
        run,
        state::{first_difference, stored, Record},
        Candidate, Case, Part, Reference, Run, Side, Stored,
    },
    golden::run::STACK_BYTES,
    workload::{
        apply, AppendEntry, BatchOp, Features, IndexedTree, Op, Path, Query, QueryItem, Read,
        StreamEngine, Transactions, TreeRead, Workload, Write,
    },
};
use lignindb::{
    writer::{Asker, PagesEntry},
    Options,
};

const SEED: u64 = 1;

fn setting(name: &str, default: u64) -> u64 {
    let asked = std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok());
    asked.unwrap_or(default)
}

/// The grove versions that the tests run on: all of them, or the one
/// that `KEEPS_NOTHING_GROVE_VERSION` names.
fn grove_versions() -> Vec<(usize, &'static GroveVersion)> {
    let only = setting("KEEPS_NOTHING_GROVE_VERSION", 0) as usize;
    let numbered = GROVE_VERSIONS.iter().enumerate();
    let numbered = numbered.map(|(at, version)| (at + 1, version));
    numbered
        .filter(|(number, _)| only == 0 || only == *number)
        .collect()
}

/// Applies `ops` to `db` as a stream is applied, block by block. What an
/// operation of the load answers is not looked at: the run that follows
/// compares what the two databases store at its first step.
fn load<E: StreamEngine>(db: &GroveDb<E>, ops: &[Op], version: &GroveVersion) {
    let _ = applied(db, ops, version);
}

/// Applies `ops` to `db` as [`load`] does, and says whether every one
/// of them was taken.
fn applied<E: StreamEngine>(db: &GroveDb<E>, ops: &[Op], version: &GroveVersion) -> bool {
    let mut transactions = Transactions::new(db);
    let mut taken = true;
    for op in ops {
        taken &= match by_handle_of(op) {
            Some((path, by_prefix)) => put_by_handle(db, &path, by_prefix),
            None => transactions.apply(op, version).value.is_ok(),
        };
    }
    taken
}

/// The key of the operation that stands, in a setup, for a record
/// written through a handle of the engine ([`by_handle`]).
const BY_HANDLE: &[u8] = b"\0 a record by a handle of the engine";

/// In a setup: a record of the auxiliary keyspace of the subtree at
/// `path`, written through a handle of the engine in a transaction of
/// its own, which is committed. GroveDB's own calls write under a path
/// only where an element that is a tree leads to it; a handle writes
/// wherever it is opened. With `by_prefix` the handle is opened by the
/// prefix alone, and names no path. It goes after a commit: the
/// operations of the block that is open do not see it.
fn by_handle(path: &[Vec<u8>], by_prefix: bool) -> Op {
    let mut value = vec![u8::from(by_prefix)];
    for part in path {
        value.extend((part.len() as u32).to_be_bytes());
        value.extend(part);
    }
    Op::Write(Write::PutAux {
        key: BY_HANDLE.to_vec(),
        value,
    })
}

/// What [`by_handle`] made `op` of, where it made it.
fn by_handle_of(op: &Op) -> Option<(Path, bool)> {
    let Op::Write(Write::PutAux { key, value }) = op else {
        return None;
    };
    let (by_prefix, mut rest) = value.split_first().filter(|_| key == BY_HANDLE)?;
    let mut path = Vec::new();
    while let Some((len, more)) = rest.split_first_chunk::<4>() {
        let (part, more) = more.split_at(u32::from_be_bytes(*len) as usize);
        path.push(part.to_vec());
        rest = more;
    }
    Some((path, *by_prefix == 1))
}

/// Writes the record of [`by_handle`], and says whether the engine took
/// it.
fn put_by_handle<E: StreamEngine>(db: &GroveDb<E>, path: &[Vec<u8>], by_prefix: bool) -> bool {
    let engine = db.engine();
    let transaction = engine.start_transaction();
    let batch = E::Batch::default();
    {
        let at = SubtreePath::from(path);
        let handle = match by_prefix {
            true => {
                let prefix = build_prefix(at).value;
                engine.subtree_by_prefix(prefix, Some(&batch), &transaction)
            }
            false => engine.subtree(at, Some(&batch), &transaction),
        };
        let handle = handle.value;
        if handle.aux().put(b"a record", b"v", None).value.is_err() {
            return false;
        }
    }
    let taken = engine.apply_batch(batch, &transaction).value.is_ok();
    taken && engine.commit_transaction(transaction).value.is_ok()
}

/// Whether every operation of `ops` is taken by today's engine, on a
/// database of its own: a setup that a grove version refuses a part of
/// is not the case it is meant to be.
fn taken(ops: &[Op], version: &'static GroveVersion) -> bool {
    on_a_large_stack(|| {
        let dir = tempfile::tempdir().expect("a directory");
        let db = GroveDb::<LigninEngine>::open_with_engine(dir.path()).expect("a database");
        applied(&db, ops, version)
    })
}

/// An engine that opens itself, with `loaded` applied to its database.
fn loaded<E: StreamEngine>(name: &str, loaded: &[Op], version: &'static GroveVersion) -> Side<E> {
    let loaded = loaded.to_vec();
    Side::opened_by(name, move |dir| {
        let db = GroveDb::<E>::open_with_engine(dir)?;
        load(&db, &loaded, version);
        Ok(db)
    })
}

/// The database of `engine`, an engine on the writer that keeps
/// nothing, with `loaded` applied through that writer and made pages of
/// its store: what follows reads `loaded` from the pages.
/// At how many bytes of groups the writer of these tests hands its
/// commits over, where a test sets no other size.
const HAND_OVER_AT: usize = 4096;

fn made_pages(
    engine: Result<LigninEngine, grovedb_storage::Error>,
    loaded: &[Op],
    version: &GroveVersion,
) -> Result<GroveDb<LigninEngine>, grovedb::Error> {
    let unsound = |error: grovedb_storage::Error| grovedb::Error::CorruptedData(error.to_string());
    let db = GroveDb::from_engine(engine.map_err(unsound)?);
    db.engine().unkept_hand_over_at(HAND_OVER_AT);
    load(&db, loaded, version);
    let handed = db.engine().unkept_hand_over();
    handed
        .expect("the engine writes through the writer")
        .map_err(unsound)?;
    Ok(db)
}

/// LigninDB's engine on the writer that keeps nothing, over the pages
/// that it made of `loaded`. The runner is told the writer
/// ([`Side::keeping_nothing`]).
fn over_pages(loaded: &[Op], version: &'static GroveVersion) -> Side<LigninEngine> {
    let loaded = loaded.to_vec();
    let side = Side::opened_by("LigninDB keeping nothing, over pages", move |dir| {
        let engine = LigninEngine::open_keeping_nothing(dir, &Options::default());
        made_pages(engine, &loaded, version)
    });
    side.keeping_nothing()
}

/// How often the writer answered in each way what its pages hold of a
/// prefix, at the first ask of the prefix in a session.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Kinds {
    /// The prefix is one of the namespaces: no cell answers for it.
    among_the_namespaces: u64,
    /// The cell of the host that was told names the root of a Merk.
    a_merk_by_the_cell: u64,
    /// The cell of the host names no root at the position, or the host
    /// has no node.
    none_by_the_cell: u64,
    /// The pages hold no Merk that the host could be in: no cell was
    /// read.
    none_with_no_merk_of_the_host: u64,
    /// The cell names a root and the element does not say what kind of
    /// tree hangs there: the directory was asked.
    unsaid: u64,
    /// The directory was asked, the unsaid included: the others are
    /// prefixes that came with no host.
    directory: u64,
    /// The nodes of hosts that were found through the place of their
    /// cell, and by a search for their key.
    hosts_by_place: u64,
    hosts_by_search: u64,
    /// The hosts that were searched for by their key, by what their
    /// cell answered: the root of a Merk, nothing, a root that the
    /// element does not say the kind of.
    searched: [u64; 3],
    /// The hosts that were found through the place of their cell, by
    /// the same.
    placed: [u64; 3],
}

impl Kinds {
    /// A writer that wrote every page of its store has what is entered
    /// from its views, and asks its pages for none of it: every count
    /// is zero.
    fn none_asked(&self, named: &str) {
        let none = Kinds::default();
        assert_eq!(*self, none, "{named}: the pages were asked");
    }

    fn add(&mut self, more: &Kinds) {
        self.among_the_namespaces += more.among_the_namespaces;
        self.a_merk_by_the_cell += more.a_merk_by_the_cell;
        self.none_by_the_cell += more.none_by_the_cell;
        self.none_with_no_merk_of_the_host += more.none_with_no_merk_of_the_host;
        self.unsaid += more.unsaid;
        self.directory += more.directory;
        self.hosts_by_place += more.hosts_by_place;
        self.hosts_by_search += more.hosts_by_search;
        for at in 0..3 {
            self.searched[at] += more.searched[at];
            self.placed[at] += more.placed[at];
        }
    }
}

/// Applies `ops` through the writer over the pages of `setup`, with no
/// other engine beside it, and gives back what the writer counted. The
/// runner reads more than this does, after every step: these are the
/// asks of the operations alone.
fn kinds_of_answer(setup: &[Op], ops: &[Op], version: &'static GroveVersion) -> Kinds {
    on_a_large_stack(|| kinds_asked(setup, ops, version))
}

fn kinds_asked(setup: &[Op], ops: &[Op], version: &'static GroveVersion) -> Kinds {
    use std::sync::atomic::Ordering::Relaxed;

    let dir = tempfile::tempdir().expect("a directory");
    let engine = LigninEngine::open_keeping_nothing(dir.path(), &Options::default());
    let db = made_pages(engine, setup, version).expect("the database over its pages");
    load(&db, ops, version);
    let counts = db.engine().unkept_counts().expect("the writer's counts");
    let (hosts_by_place, hosts_by_search) = db.engine().unkept_hosts_found().unwrap_or_default();
    let [placed, searched] = db.engine().unkept_hosts_answered().unwrap_or_default();
    let (through, none) = (
        counts.through_hosts.load(Relaxed),
        counts.hosts_none.load(Relaxed),
    );
    let absent = counts.hosts_absent.load(Relaxed);
    Kinds {
        among_the_namespaces: counts.among_namespaces.load(Relaxed),
        a_merk_by_the_cell: through - none,
        none_by_the_cell: none - absent,
        none_with_no_merk_of_the_host: absent,
        unsaid: counts.unsaid_hosts.load(Relaxed),
        directory: Asker::ALL
            .iter()
            .map(|who| counts.directory_asks[*who as usize].load(Relaxed))
            .sum(),
        hosts_by_place,
        hosts_by_search,
        searched,
        placed,
    }
}

/// LigninDB's engine on the writer that keeps nothing, over the pages
/// that it made of `loaded`, with the namespaces that `left_out` names
/// kept from it.
fn over_pages_but(
    loaded: &[Op],
    version: &'static GroveVersion,
    left_out: fn(&PagesEntry) -> bool,
) -> Side<LigninEngine> {
    let loaded = loaded.to_vec();
    let side = Side::opened_by(
        "LigninDB keeping nothing, a namespace left out",
        move |dir| {
            let engine = LigninEngine::open_keeping_nothing_but(dir, &Options::default(), left_out);
            made_pages(engine, &loaded, version)
        },
    );
    side.keeping_nothing()
}

/// The namespaces that the writer is given over the pages of `setup`.
fn namespaces_of(setup: &[Op], version: &'static GroveVersion) -> Vec<PagesEntry> {
    let dir = tempfile::tempdir().expect("a directory");
    let seen = std::sync::Mutex::new(Vec::new());
    let engine = LigninEngine::open_keeping_nothing_but(dir.path(), &Options::default(), |entry| {
        seen.lock().expect("no panic").push(entry.clone());
        false
    });
    on_a_large_stack(|| {
        let made = made_pages(engine, setup, version);
        drop(made.expect("the database over its pages"));
    });
    seen.into_inner().expect("no panic")
}

/// LigninDB's engine on the writer that keeps nothing and asks the
/// pages' directory for every prefix, over the pages that it made of
/// `loaded`.
fn over_pages_by_the_directory(
    loaded: &[Op],
    version: &'static GroveVersion,
) -> Side<LigninEngine> {
    let loaded = loaded.to_vec();
    let side = Side::opened_by("LigninDB keeping nothing, by the directory", move |dir| {
        let engine = LigninEngine::open_keeping_nothing_by_the_directory(dir, &Options::default());
        made_pages(engine, &loaded, version)
    });
    side.keeping_nothing()
}

/// What is wrong with a run of the writer over pages.
#[derive(Debug)]
struct Wrong {
    /// The step and the parts of a difference from RocksDB that the
    /// writer shows again, in the same lines, where it asks the pages'
    /// directory for every prefix: a difference of the writer, and not
    /// of the open of a subtree through its host.
    owed: Option<(usize, String)>,
    said: String,
}

impl Wrong {
    fn of(said: String) -> Self {
        Self { owed: None, said }
    }
}

/// What a run came to, as the two runs of one case are compared: how
/// it ended and what it counted.
fn outcome(ran: &Run) -> String {
    format!(
        "divergence {:?}, cut short {:?}, ended at {:?}, steps {}, walks {}, failed {:?}, passed \
         costs {}, passed refusals {}, families {:?}",
        ran.divergence.as_ref().map(|divergence| divergence.step),
        ran.cut_short,
        ran.ended_at,
        ran.tally.steps,
        ran.tally.walks,
        ran.failed_steps,
        ran.passed_costs.len(),
        ran.passed_refusals.len(),
        ran.tally.families.lines(),
    )
}

fn on_a_large_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, work)
            .expect("a thread")
            .join()
            .expect("the work ends")
    })
}

/// A difference of today's engine from RocksDB that is on its list
/// (`docs/lignindb/engine.md`), as a case over pages shows it.
struct Listed {
    /// The difference, in the words of the list.
    name: &'static str,
    /// The parts that the engines differ in, as a report names them.
    parts: &'static str,
    /// What a line of the report holds.
    line: String,
    /// Whether the difference is of today's engine alone: the writer
    /// answers as RocksDB there, and is held to it.
    writer_as_rocksdb: bool,
    /// Whether the difference is in what the cursor of flat records
    /// shows: the run of today's engine is then listed by both cursors,
    /// as the writer's is ([`Side::listed_by_both_cursors`]).
    by_both_cursors: bool,
}

impl Listed {
    fn is_shown_by(&self, report: &[String]) -> bool {
        let parts = format!("the engines differ in {}", self.parts);
        report.first().is_some_and(|first| first.contains(&parts))
            && report.iter().any(|line| line.contains(&self.line))
    }
}

/// Runs `ops` after `setup` and a walk of the pages as they stand
/// ([`walked_first`]) against RocksDB, once with today's engine and
/// once with the writer over the pages of `setup`. Gives back what is
/// wrong, if anything is: a divergence of the writer from RocksDB, an
/// end of its run that is not the end of today's engine's, or a
/// difference of today's engine from RocksDB, which this case names
/// none of.
fn held_to_rocksdb(
    named: &str,
    setup: &[Op],
    ops: Vec<Op>,
    version: &'static GroveVersion,
    stored: Stored,
) -> Result<Run, String> {
    held(named, setup, walked_first(ops), version, stored, None).map_err(|wrong| wrong.said)
}

/// As [`held_to_rocksdb`] for a case in which today's engine differs
/// from RocksDB by `listed`: the writer is held to today's engine, or
/// to RocksDB where the difference is of today's engine alone
/// ([`Listed::writer_as_rocksdb`]), and it is wrong where the
/// difference does not show, or another does.
fn held_to_today(
    named: &str,
    setup: &[Op],
    ops: Vec<Op>,
    version: &'static GroveVersion,
    stored: Stored,
    listed: &Listed,
) -> Result<Run, String> {
    let ops = walked_first(ops);
    held(named, setup, ops, version, stored, Some(listed)).map_err(|wrong| wrong.said)
}

/// One of the two above, by whether the case names a listed
/// difference.
fn held_as_listed(
    named: &str,
    setup: &[Op],
    ops: Vec<Op>,
    version: &'static GroveVersion,
    listed: Option<&Listed>,
) -> Result<Run, String> {
    match listed {
        Some(listed) => held_to_today(named, setup, ops, version, Stored::Every(1), listed),
        None => held_to_rocksdb(named, setup, ops, version, Stored::Every(1)),
    }
}

/// Runs `ops` after `setup` against RocksDB, once with today's engine
/// and once with the writer over the pages of `setup`. Where today's
/// engine differs from RocksDB it has to be by `listed`, and the
/// writer is held to today's engine, or to RocksDB where `listed` says
/// that the difference is of today's engine alone. Where the writer
/// differs from RocksDB while today's engine does not, the case is run
/// a third time with the writer that asks the pages' directory for
/// every prefix: what is wrong then says whether the difference shows
/// there again ([`Wrong::owed`]).
fn held(
    named: &str,
    setup: &[Op],
    ops: Vec<Op>,
    version: &'static GroveVersion,
    stored: Stored,
    listed: Option<&Listed>,
) -> Result<Run, Wrong> {
    let scratch = tempfile::tempdir().expect("a directory");
    let case = Case::of(SEED, version, ops).keeping_the_put_contract(false);
    let (today, writer) = on_a_large_stack(|| {
        let reference = loaded::<Reference>("RocksDB", setup, version);
        let today = loaded::<Candidate>("LigninDB", setup, version);
        let today = match listed {
            Some(listed) if listed.by_both_cursors => today.listed_by_both_cursors(),
            _ => today,
        };
        let today = run(&case, &reference, &today, scratch.path(), stored, &|| false);
        let writer = run(
            &case,
            &reference,
            &over_pages(setup, version),
            scratch.path(),
            stored,
            &|| false,
        );
        (today, writer)
    });
    let not_run = |who: &str, error: &dyn std::fmt::Debug| {
        Wrong::of(format!("{named}: {who} did not run: {error:?}"))
    };
    let today = today.map_err(|error| not_run("today's engine", &error))?;
    let writer = writer.map_err(|error| not_run("the writer", &error))?;
    if let Some(theirs) = &today.divergence {
        // RocksDB and today's engine differ over these pages, which is
        // no matter of the writer: the runner knows a named open
        // difference by the operations of the case, and what made this
        // one is in the pages. The case names it, and the writer is
        // held to today's engine.
        let step = theirs.step;
        let theirs = theirs.report(&case, "RocksDB", "LigninDB");
        let Some(listed) = listed.filter(|listed| listed.is_shown_by(&theirs)) else {
            let named_by_the_case = match listed {
                Some(listed) => format!("not by the one that the case names ({})", listed.name),
                None => "the case names no listed difference".to_owned(),
            };
            return Err(Wrong::of(format!(
                "{named}: today's engine differs from RocksDB at step {step}, and \
                 {named_by_the_case}:\n{}",
                theirs.join("\n")
            )));
        };
        if listed.writer_as_rocksdb {
            if let Some(divergence) = &writer.divergence {
                let report = divergence.report(&case, "RocksDB", "LigninDB keeping nothing");
                return Err(Wrong::of(format!(
                    "{named}: the writer over pages diverges from RocksDB, where today's engine                      differs from it at step {step} by a listed difference of its own ({}):\n{}",
                    listed.name,
                    report.join("\n")
                )));
            }
            println!(
                "{named}: held to RocksDB, from which today's engine differs at step {step} by a \
                 listed difference of its own ({}):\n  {}",
                listed.name,
                theirs.join("\n  ")
            );
            return Ok(writer);
        }
        let beside = on_a_large_stack(|| {
            run(
                &case,
                &loaded::<Candidate>("LigninDB", setup, version),
                &over_pages(setup, version),
                scratch.path(),
                stored,
                &|| false,
            )
        });
        let beside = beside.map_err(|error| not_run("the writer", &error))?;
        if let Some(divergence) = &beside.divergence {
            let report = divergence.report(&case, "LigninDB", "LigninDB keeping nothing");
            return Err(Wrong::of(format!(
                "{named}: the writer over pages diverges from today's engine (which differs \
                 from RocksDB at step {step}):\n{}",
                report.join("\n")
            )));
        }
        println!(
            "{named}: held to today's engine, which differs from RocksDB at step {step} by a \
             listed difference ({}):\n  {}",
            listed.name,
            theirs.join("\n  ")
        );
        return Ok(beside);
    }
    if let Some(listed) = listed {
        return Err(Wrong::of(format!(
            "{named}: today's engine does not differ from RocksDB, where the case names a \
             listed difference ({})",
            listed.name
        )));
    }
    if let Some(divergence) = &writer.divergence {
        let by_directory = on_a_large_stack(|| {
            run(
                &case,
                &loaded::<Reference>("RocksDB", setup, version),
                &over_pages_by_the_directory(setup, version),
                scratch.path(),
                stored,
                &|| false,
            )
        });
        let by_directory = by_directory.map_err(|error| not_run("the writer", &error))?;
        let again = by_directory.divergence.as_ref().filter(|again| {
            (again.step, &again.parts, &again.candidate)
                == (divergence.step, &divergence.parts, &divergence.candidate)
        });
        let parts: Vec<&str> = divergence.parts.iter().map(|part| part.name()).collect();
        let owed = again.map(|_| (divergence.step, parts.join(", ")));
        let report = divergence.report(&case, "RocksDB", "LigninDB keeping nothing");
        let today = outcome(&today);
        let whose = match owed {
            Some(_) => "as the writer that asks the directory does, in the same lines",
            None => "AND THE WRITER THAT ASKS THE DIRECTORY DOES NOT, OR NOT SO",
        };
        return Err(Wrong {
            owed,
            said: format!(
                "{named}: the writer over pages diverges from RocksDB, {whose} (today's engine: \
                 {today}):\n{}",
                report.join("\n")
            ),
        });
    }
    if outcome(&writer) != outcome(&today) {
        return Err(Wrong::of(format!(
            "{named}: the writer over pages ended otherwise than today's engine:\n  writer: {}\n  \
             today:  {}",
            outcome(&writer),
            outcome(&today)
        )));
    }
    Ok(writer)
}

fn item(value: &[u8]) -> Element {
    Element::new_item(value.to_vec())
}

fn insert(path: &[Vec<u8>], key: &[u8], element: Element) -> Op {
    Op::Write(Write::Insert {
        path: path.to_vec(),
        key: key.to_vec(),
        element,
    })
}

fn put_over(path: &[Vec<u8>], key: &[u8], element: Element) -> Op {
    Op::Batch(vec![BatchOp::InsertOrReplace {
        path: path.to_vec(),
        key: key.to_vec(),
        element,
    }])
}

fn get(path: &[Vec<u8>], key: &[u8]) -> Op {
    Op::Read(Read::Get {
        path: path.to_vec(),
        key: key.to_vec(),
    })
}

/// Every element of the subtree at `path`, as stored.
fn all_of(path: &[Vec<u8>]) -> Op {
    Op::Read(Read::Query(Query {
        path: path.to_vec(),
        items: vec![QueryItem::RangeFull],
        subquery_path: None,
        subquery_all: false,
        limit: None,
        left_to_right: true,
        raw: true,
    }))
}

fn below(path: &[Vec<u8>], key: &[u8]) -> Path {
    let mut below = path.to_vec();
    below.push(key.to_vec());
    below
}

/// What is done to a tree of the pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// The tree is deleted with what is under it, and a tree is made at
    /// its path again.
    Dropped,
    /// An item is put over the tree, and a tree over the item.
    Replaced,
}

/// The operations on the tree under `key` of `path`: a read first, so
/// that the first walk of the run knows the tree's place and the walks
/// after it look at what the place was left with; then what `how`
/// says, the tree made again, an item put into it, and reads of the
/// new tree, each with a commit.
fn history(path: &[Vec<u8>], key: &[u8], how: How) -> Vec<Op> {
    let under = below(path, key);
    let taken = match how {
        How::Dropped => Op::Write(Write::Delete {
            path: path.to_vec(),
            key: key.to_vec(),
        }),
        How::Replaced => put_over(path, key, item(b"over the tree")),
    };
    let made_again = match how {
        How::Dropped => insert(path, key, Element::empty_tree()),
        How::Replaced => put_over(path, key, Element::empty_tree()),
    };
    vec![
        get(path, key),
        taken,
        get(path, key),
        Op::Commit,
        get(path, key),
        made_again,
        all_of(&under),
        insert(&under, b"new", item(b"in the tree made again")),
        Op::Commit,
        all_of(&under),
        all_of(path),
    ]
}

/// `ops` after a write beside every tree and its commit: the stored
/// records of the pages as they stand are compared before a step of
/// `ops` writes. Without it the first comparison comes after the first
/// write of `ops`, and what that write removes is never compared.
fn walked_first(ops: Vec<Op>) -> Vec<Op> {
    let beside = Op::Write(Write::PutAux {
        key: b"a record beside".to_vec(),
        value: b"v".to_vec(),
    });
    [beside, Op::Commit].into_iter().chain(ops).collect()
}

/// The trees that `ops` put, by a write or in a batch, in their order
/// and once each: the path, the key and the element.
fn trees_put(ops: &[Op]) -> Vec<(Path, Vec<u8>, Element)> {
    let mut seen = BTreeSet::new();
    let mut trees = Vec::new();
    let mut take = |path: &Path, key: &Vec<u8>, element: &Element| {
        if element.is_any_tree() && seen.insert((path.clone(), key.clone())) {
            trees.push((path.clone(), key.clone(), element.clone()));
        }
    };
    for op in ops {
        match op {
            Op::Write(Write::Insert { path, key, element }) => take(path, key, element),
            Op::Batch(batch) => {
                for op in batch {
                    if let BatchOp::InsertOrReplace { path, key, element }
                    | BatchOp::InsertOnly { path, key, element } = op
                    {
                        take(path, key, element);
                    }
                }
            }
            _ => {}
        }
    }
    trees
}

/// The operations of `ops` up to its last commit, and no more than
/// `most` of them.
fn whole_blocks(ops: impl Iterator<Item = Op>, most: usize) -> Vec<Op> {
    let mut ops: Vec<Op> = ops.take(most).collect();
    let last = ops.iter().rposition(|op| matches!(op, Op::Commit));
    ops.truncate(last.map_or(0, |last| last + 1));
    ops
}

/// One tree of each kind that the element zoo leaves in the pages of
/// the grove version `number`: `how` is done to it over the pages, and
/// a tree is made again at its path. The trees are taken in one case,
/// one after the other.
fn a_tree_of_every_kind(how: How, number: usize) {
    let version = &GROVE_VERSIONS[number - 1];
    let features = Features::for_grove_version(version);
    let zoo = Workload::suite(features)
        .into_iter()
        .find(|workload| workload.name() == "element-zoo")
        .expect("the suite has the zoo");
    let setup = whole_blocks(zoo.stream(SEED), usize::MAX);
    assert!(!setup.is_empty(), "the zoo has a block");
    // The trees of the zoo that stand when it has ended, one of each
    // kind: one that something was put into, where there is one, and
    // the deeper ones first, so that a tree is taken before a tree that
    // it is under.
    let put = trees_and_items_put(&setup);
    let standing: Vec<(Path, Vec<u8>, Element)> = on_a_large_stack(|| {
        let dir = tempfile::tempdir().expect("a directory");
        let db = GroveDb::<LigninEngine>::open_with_engine(dir.path()).expect("a database");
        load(&db, &setup, version);
        let mut kinds = std::collections::HashSet::new();
        let stands = |(path, key, _): &(Path, Vec<u8>, Element)| {
            let read = db.get_raw(path.as_slice().into(), key, None, version).value;
            read.ok().filter(Element::is_any_tree)
        };
        let trees = trees_put(&setup).into_iter();
        let trees = trees.filter_map(|tree| stands(&tree).map(|is| (tree.0, tree.1, is)));
        let mut trees: Vec<_> = trees.collect();
        let holds = |(path, key, _): &(Path, Vec<u8>, Element)| put.contains(&below(path, key));
        trees.sort_by_key(|tree| (!holds(tree), std::cmp::Reverse(tree.0.len())));
        let mut trees: Vec<_> = trees
            .into_iter()
            .filter(|(_, _, element)| kinds.insert(std::mem::discriminant(element)))
            .collect();
        trees.sort_by_key(|(path, ..)| std::cmp::Reverse(path.len()));
        // A tree whose history panics in GroveDB itself is left out: on
        // the older grove versions a delete can be refused and the item
        // that follows be put into a tree whose Merk does not take it.
        // Each history is tried in a transaction that is dropped.
        trees.retain(|(path, key, element)| {
            let ops = history(path, key, how);
            let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let transaction = db.start_transaction();
                for op in ops.iter().filter(|op| !matches!(op, Op::Commit)) {
                    drop(apply(&db, op, Some(&transaction), version).value);
                }
            }));
            if tried.is_err() {
                let key = String::from_utf8_lossy(key);
                println!(
                    "grove version {number}, {how:?}: the {} {key:?} is left out, GroveDB panics \
                     in its history",
                    element.type_str()
                );
            }
            tried.is_ok()
        });
        trees
    });
    assert!(standing.len() >= 8, "grove version {number}: {standing:?}");
    let said = |(path, key, element): &(Path, Vec<u8>, Element)| {
        let path: Vec<_> = (path.iter())
            .map(|part| String::from_utf8_lossy(part))
            .collect();
        let key = String::from_utf8_lossy(key);
        format!("{} {key:?} under {path:?}", element.type_str())
    };
    let trees: Vec<String> = standing.iter().map(said).collect();
    let named = format!(
        "grove version {number}, {how:?}, {} trees ({})",
        trees.len(),
        trees.join("; ")
    );
    let ops: Vec<Op> = standing
        .iter()
        .flat_map(|(path, key, _)| history(path, key, how))
        .collect();
    let asked = kinds_of_answer(&setup, &ops, version);
    println!("{named}: {asked:?}");
    let ran = held_to_rocksdb(&named, &setup, ops, version, Stored::Every(1));
    let ran = ran.unwrap_or_else(|wrong| panic!("{wrong}"));
    println!("{named}: {}", outcome(&ran));
    asked.none_asked(&named);
}

/// The paths that `ops` put an element under, by a write or in a
/// batch.
fn trees_and_items_put(ops: &[Op]) -> BTreeSet<Path> {
    let mut under = BTreeSet::new();
    for op in ops {
        match op {
            Op::Write(Write::Insert { path, .. }) => {
                under.insert(path.clone());
            }
            Op::Batch(batch) => {
                for op in batch {
                    if let BatchOp::InsertOrReplace { path, .. }
                    | BatchOp::InsertOnly { path, .. } = op
                    {
                        under.insert(path.clone());
                    }
                }
            }
            _ => {}
        }
    }
    under
}

/// The tests of [`a_tree_of_every_kind`], one for each grove version:
/// the zoo's pages make a run long, and the tests of a file run beside
/// each other.
macro_rules! every_kind {
    ($($name:ident: $how:expr, $number:expr;)*) => {
        $(
            #[test]
            fn $name() {
                a_tree_of_every_kind($how, $number);
            }
        )*
    };
}

every_kind! {
    a_tree_of_every_kind_in_the_pages_is_dropped_and_made_again_on_grove_version_1: How::Dropped, 1;
    a_tree_of_every_kind_in_the_pages_is_dropped_and_made_again_on_grove_version_2: How::Dropped, 2;
    a_tree_of_every_kind_in_the_pages_is_dropped_and_made_again_on_grove_version_3: How::Dropped, 3;
    a_tree_of_every_kind_in_the_pages_is_dropped_and_made_again_on_grove_version_4: How::Dropped, 4;
    a_tree_of_every_kind_in_the_pages_is_dropped_and_made_again_on_grove_version_5: How::Dropped, 5;
    a_tree_of_every_kind_in_the_pages_is_replaced_and_made_again_on_grove_version_1: How::Replaced, 1;
    a_tree_of_every_kind_in_the_pages_is_replaced_and_made_again_on_grove_version_2: How::Replaced, 2;
    a_tree_of_every_kind_in_the_pages_is_replaced_and_made_again_on_grove_version_3: How::Replaced, 3;
    a_tree_of_every_kind_in_the_pages_is_replaced_and_made_again_on_grove_version_4: How::Replaced, 4;
    a_tree_of_every_kind_in_the_pages_is_replaced_and_made_again_on_grove_version_5: How::Replaced, 5;
}

/// The tests above name every grove version.
#[test]
fn the_tests_of_every_kind_name_every_grove_version() {
    assert_eq!(GROVE_VERSIONS.len(), 5);
}

/// The keyed child that a tree of flat records is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Children {
    None,
    /// One, in the batch that makes the tree.
    WithTheTree,
    /// One, by a batch of its own after the tree is committed.
    Later,
}

/// The trees of flat records that a grove version makes by an element
/// alone, each with a value to append.
fn flat_trees() -> Vec<(&'static str, Element, AppendEntry)> {
    vec![
        (
            "mmr",
            Element::empty_mmr_tree(),
            AppendEntry::Mmr(b"a leaf".to_vec()),
        ),
        (
            "bulk",
            Element::empty_bulk_append_tree(2).expect("a chunk power"),
            AppendEntry::Bulk(b"a value".to_vec()),
        ),
        (
            "dense",
            Element::empty_dense_tree(5),
            AppendEntry::Dense(b"a value".to_vec()),
        ),
    ]
}

/// A tree whose element has no field for the root of a Merk, in the
/// pages: with nothing in it, with records, and, where the grove
/// version takes one, with a keyed child, whose level is a Merk under
/// the tree's prefix that the element cannot name. Each is dropped or
/// replaced by an item over the pages, and a tree is made at its path
/// again.
///
/// With a keyed child the flat cursor of RocksDB, which is the cursor
/// of every record under the prefix, shows the node of the child among
/// the flat records, and the flat cursor of today's engine, which
/// keeps the node in a Merk, does not (`engine.md`, "a Merk under the
/// prefix of a tree that keeps its data flat"). The runner lists the
/// data of such a tree through the cursor of nodes, where today's
/// engine and RocksDB show the same records, so the case names no
/// difference. The writer keeps one record under a key of the data
/// keyspace, and its cursor of the records shows the node of the pages
/// as the record that Merk makes of it: its run lists such a tree by
/// both cursors, and it is held to RocksDB in both. One case on each
/// grove version keeps the name of the difference: there the run of
/// today's engine is listed by both cursors too, and differs from
/// RocksDB by the node that the flat cursor of RocksDB shows.
#[test]
fn a_tree_of_flat_records_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut kinds = Kinds::default();
    for (number, version) in grove_versions() {
        for (kind, element, entry) in flat_trees() {
            for (filled, children) in [
                (false, Children::None),
                (true, Children::None),
                (true, Children::WithTheTree),
                (true, Children::Later),
            ] {
                let with_child = children != Children::None;
                let tree = b"flat".to_vec();
                let mut setup = vec![insert(&[], b"beside", Element::empty_tree())];
                setup.push(insert(&[b"beside".to_vec()], b"k", item(b"v")));
                match children {
                    // The tree and its keyed child, in one batch.
                    Children::WithTheTree => setup.push(Op::Batch(vec![
                        BatchOp::InsertOrReplace {
                            path: Vec::new(),
                            key: tree.clone(),
                            element: element.clone(),
                        },
                        BatchOp::InsertOrReplace {
                            path: vec![tree.clone()],
                            key: b"child".to_vec(),
                            element: item(b"a keyed child"),
                        },
                    ])),
                    _ => setup.push(insert(&[], &tree, element.clone())),
                }
                if children == Children::Later {
                    setup.push(Op::Commit);
                    let under = std::slice::from_ref(&tree);
                    setup.push(put_over(under, b"child", item(b"a keyed child")));
                }
                if filled {
                    for _ in 0..3 {
                        setup.push(Op::Write(Write::Append {
                            path: vec![tree.clone()],
                            entry: entry.clone(),
                        }));
                    }
                }
                setup.push(Op::Commit);
                // A grove version that refuses the keyed child takes a
                // part of the setup only: the case is not one there.
                let stands = taken(&setup, version);
                if !stands {
                    println!("grove version {number}, {kind}, {children:?}: not taken");
                    continue;
                }
                for how in [How::Dropped, How::Replaced] {
                    let named = format!(
                        "grove version {number}, {kind}, filled {filled}, keyed children \
                         {children:?}, {how:?}"
                    );
                    // The keyed child is read before anything else,
                    // through a host whose cell does not say what
                    // hangs under it.
                    let child = with_child.then(|| get(std::slice::from_ref(&tree), b"child"));
                    let ops: Vec<Op> = (child.into_iter())
                        .chain(history(&[], &tree, how))
                        .collect();
                    let asked = kinds_of_answer(&setup, &ops, version);
                    asked.none_asked(&named);
                    kinds.add(&asked);
                    // The one case that names what the cursors of flat
                    // records show of a tree with a keyed child.
                    let by_the_flat_cursor =
                        kind == "mmr" && children == Children::WithTheTree && how == How::Dropped;
                    let listed = by_the_flat_cursor.then(|| Listed {
                        name: "a Merk under the prefix of a tree that keeps its data flat",
                        parts: "stored records",
                        line: format!(
                            "RocksDB: shown by the flat cursor /{} key {}",
                            hex::encode(&tree),
                            hex::encode(b"child")
                        ),
                        writer_as_rocksdb: true,
                        by_both_cursors: true,
                    });
                    match held_as_listed(&named, &setup, ops, version, listed.as_ref()) {
                        Ok(run) => {
                            ran += 1;
                            println!("{named}: {}", outcome(&run));
                        }
                        Err(error) => wrong.push(error),
                    }
                }
            }
        }
    }
    println!("{ran} runs ended as today's engine's; {kinds:?}");
    assert!(ran > 0, "no case was one");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    kinds.none_asked("every case");
}

/// The key of the first record of a Merkle mountain range in the data
/// keyspace of its tree: the position of the node as eight bytes, with
/// the first bit set.
fn first_record() -> Vec<u8> {
    (1u64 << 63).to_be_bytes().to_vec()
}

/// A keyed child is made under the key of a record of its tree. A key
/// holds one record, so the node of the child takes the flat record:
/// RocksDB has one record under the key still, and today's engine has
/// the node and no flat record. The record stands in the pages, or was
/// appended over them and is in the writer's layer. The tree has lost
/// the record of its first node, and the typed reads that need it say
/// so each in the engine's way, which is on the list of today's engine
/// (`engine.md`, "What differs on grove versions 1 to 3 under a tree
/// that keeps flat records"): RocksDB decodes the child's node as a
/// node of the tree and fails, and today's engine finds no record. The
/// writer answers a read of flat records under the key of a node with
/// the record that Merk makes of the node, as RocksDB does, so it is
/// held to RocksDB, on the grove versions that take the child. The
/// tree is then deleted or put over with an item, and a tree is made
/// at its path again.
///
/// No stored records are compared: the listing of the runner reads the
/// flat records of the tree by a cursor that is not for a tree with a
/// node under the key of a record.
#[test]
fn a_child_made_under_the_key_of_a_record_of_its_tree_takes_the_record_over_pages() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    for (number, version) in grove_versions() {
        for in_the_pages in [true, false] {
            let tree = b"flat".to_vec();
            let under = vec![tree.clone()];
            let key = first_record();
            let append = Op::Write(Write::Append {
                path: under.clone(),
                entry: AppendEntry::Mmr(b"a leaf".to_vec()),
            });
            let mut setup = vec![
                insert(&[], b"beside", Element::empty_tree()),
                insert(&[b"beside".to_vec()], b"k", item(b"v")),
                insert(&[], &tree, Element::empty_mmr_tree()),
            ];
            // The record: in the pages, or appended over them.
            let mut first = Vec::new();
            match in_the_pages {
                true => setup.push(append),
                false => first.extend([append, Op::Commit]),
            }
            setup.push(Op::Commit);
            let child = put_over(&under, &key, item(b"a keyed child"));
            // A grove version that refuses the keyed child is no case.
            let whole: Vec<Op> = (setup.iter().chain(&first).cloned())
                .chain([child.clone()])
                .collect();
            if !taken(&whole, version) {
                println!("grove version {number}: the child is not taken");
                continue;
            }
            for how in [How::Dropped, How::Replaced] {
                let named = format!(
                    "grove version {number}, the record in the pages {in_the_pages}, {how:?}"
                );
                let typed = |read: TreeRead| {
                    Op::Read(Read::Tree {
                        path: under.clone(),
                        read,
                    })
                };
                let ops: Vec<Op> = (first.iter().cloned())
                    .chain([child.clone(), Op::Commit, get(&under, &key)])
                    .chain([TreeRead::MmrLeafCount, TreeRead::MmrValue(0)].map(typed))
                    .chain(history(&[], &tree, how))
                    .collect();
                let listed = Listed {
                    name: "a child made under the key of a record of its tree takes the record, \
                           and the typed reads that need the record differ",
                    parts: "cost, error",
                    line: "deserialize node at pos 0".to_owned(),
                    writer_as_rocksdb: true,
                    by_both_cursors: false,
                };
                match held_to_today(&named, &setup, ops, version, Stored::Never, &listed) {
                    Ok(run) => {
                        ran += 1;
                        println!("{named}: {}", outcome(&run));
                    }
                    Err(error) => wrong.push(error),
                }
            }
        }
    }
    println!("{ran} runs ended as RocksDB's");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert!(
        ran > 0 || setting("KEEPS_NOTHING_GROVE_VERSION", 0) > 3,
        "no grove version took the child"
    );
}

/// A tree that was written into and emptied, in the pages: its Merk
/// has no node and the cell of its host names no root for it, with and
/// without a record of the auxiliary keyspace in the store. It is
/// dropped or replaced by an item over the pages, and a tree is made
/// at its path again.
#[test]
fn a_tree_that_was_emptied_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut kinds = Kinds::default();
    for (number, version) in grove_versions() {
        for never_written in [false, true] {
            let tree = b"emptied".to_vec();
            let mut setup = vec![
                insert(&[], b"beside", Element::empty_tree()),
                insert(&[b"beside".to_vec()], b"k", item(b"v")),
                insert(&[], &tree, Element::empty_tree()),
            ];
            if !never_written {
                let under = std::slice::from_ref(&tree);
                setup.push(insert(under, b"a", item(b"1")));
                setup.push(insert(under, b"b", item(b"2")));
                setup.push(Op::Commit);
                for key in [&b"a"[..], b"b"] {
                    setup.push(Op::Write(Write::Delete {
                        path: vec![tree.clone()],
                        key: key.to_vec(),
                    }));
                }
            }
            setup.push(Op::Commit);
            for how in [How::Dropped, How::Replaced] {
                let named = format!(
                    "grove version {number}, a tree with no node, never written \
                     {never_written}, {how:?}"
                );
                let ops = history(&[], &tree, how);
                let asked = kinds_of_answer(&setup, &ops, version);
                asked.none_asked(&named);
                kinds.add(&asked);
                match held_to_rocksdb(&named, &setup, ops, version, Stored::Every(1)) {
                    Ok(run) => {
                        ran += 1;
                        println!("{named}: {}", outcome(&run));
                    }
                    Err(error) => wrong.push(error),
                }
            }
        }
    }
    println!("{ran} runs ended as today's engine's; {kinds:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// The indexed trees that are made by an element alone, each with the
/// entry that it ranks.
fn indexed_trees() -> Vec<(&'static str, Element, IndexedTree, Element)> {
    vec![
        (
            "by count",
            Element::empty_provable_count_indexed_tree(),
            IndexedTree::Count,
            item(b"an entry"),
        ),
        (
            "by sum",
            Element::empty_provable_sum_indexed_tree(),
            IndexedTree::Sum,
            Element::new_sum_item(7),
        ),
    ]
}

/// How an indexed tree stands in the pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Indexed {
    /// With entries.
    Filled,
    /// With no entry any more: each was deleted.
    Emptied,
    /// Deleted with its entries.
    Deleted,
    /// Deleted with its entries, and made again with none.
    MadeAgain,
}

/// An indexed tree in the pages: its element hosts the Merk of its
/// entries and, beside it, a secondary for each axis, whose root the
/// element names once the secondary has a node. GroveDB opens a
/// secondary whose element names no root for it as a base Merk, which
/// reads the root-key record under the secondary's prefix; the engine
/// keeps that record by the prefix, outside the subtree, where it
/// outlives the tree. So a tree that is made again at the key of one
/// that was deleted finds the record of the old secondary, and so does
/// RocksDB.
///
/// The tree stands in the pages with entries, with its entries deleted
/// one by one, deleted, or deleted and made again with no entry. Where
/// it stands it is written into as it is, or it is deleted or put over
/// with an item, an indexed tree of its kind is made at the key again,
/// and entries are put into it: every answer and cost as on RocksDB,
/// on the grove versions that take the tree.
#[test]
fn an_indexed_tree_in_the_pages_is_dropped_replaced_and_made_again_as_on_rocksdb() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut kinds = Kinds::default();
    let mut not_taken = Vec::new();
    for (number, version) in grove_versions() {
        for (kind, element, tree, entry) in indexed_trees() {
            let key = b"indexed".to_vec();
            let under = vec![key.clone()];
            let put = |at: &[u8]| {
                Op::Write(Write::IndexedInsert {
                    path: under.clone(),
                    key: at.to_vec(),
                    element: entry.clone(),
                    tree,
                })
            };
            let take = |at: &[u8]| {
                Op::Write(Write::IndexedDelete {
                    path: under.clone(),
                    key: at.to_vec(),
                    tree,
                })
            };
            let delete = || {
                Op::Write(Write::Delete {
                    path: Vec::new(),
                    key: key.clone(),
                })
            };
            for state in [
                Indexed::Filled,
                Indexed::Emptied,
                Indexed::Deleted,
                Indexed::MadeAgain,
            ] {
                let mut setup = vec![
                    insert(&[], b"beside", Element::empty_tree()),
                    insert(&[b"beside".to_vec()], b"k", item(b"v")),
                    insert(&[], &key, element.clone()),
                    put(b"a"),
                    put(b"b"),
                    Op::Commit,
                ];
                match state {
                    Indexed::Filled => {}
                    Indexed::Emptied => setup.extend([take(b"a"), take(b"b"), Op::Commit]),
                    Indexed::Deleted => setup.extend([delete(), Op::Commit]),
                    Indexed::MadeAgain => {
                        let made = insert(&[], &key, element.clone());
                        setup.extend([delete(), Op::Commit, made, Op::Commit]);
                    }
                }
                if !taken(&setup, version) {
                    not_taken.push(format!("grove version {number}, {kind}, {state:?}"));
                    continue;
                }
                let given = namespaces_of(&setup, version);
                let hosted: Vec<&PagesEntry> =
                    given.iter().filter(|entry| entry.host.is_some()).collect();
                let rooted = hosted.iter().filter(|entry| entry.root_key.is_some());
                let rooted = rooted.count();
                println!(
                    "grove version {number}, {kind}, {state:?} in the pages: {} namespaces, {} \
                     with a host, {rooted} of them with a root",
                    given.len(),
                    hosted.len()
                );
                // A writer that wrote every page of its store is given
                // no namespace of them.
                assert_eq!(
                    (given.len(), hosted.len(), rooted),
                    (0, 0, 0),
                    "grove version {number}, {kind}, {state:?}: {given:?}"
                );
                // What is done where the tree stands or stood: entries
                // are put and read, with a tree made at the key first
                // or into the tree as the pages have it.
                let written = |made: bool| {
                    let made = made.then(|| insert(&[], &key, element.clone()));
                    let ops = [
                        put(b"c"),
                        Op::Commit,
                        get(&under, b"c"),
                        get(&under, b"a"),
                        all_of(&under),
                        put(b"d"),
                        Op::Commit,
                        all_of(&under),
                    ];
                    let first = [get(&[], &key)].into_iter().chain(made);
                    first.chain(ops).collect::<Vec<Op>>()
                };
                let dropped = vec![get(&[], &key), delete(), Op::Commit];
                let replaced = vec![
                    get(&[], &key),
                    put_over(&[], &key, item(b"over the tree")),
                    Op::Commit,
                    delete(),
                    Op::Commit,
                ];
                let histories: Vec<(&str, Vec<Op>)> = match state {
                    Indexed::Deleted => vec![("made again", written(true))],
                    _ => vec![
                        ("written into", written(false)),
                        ("dropped", [dropped, written(true)].concat()),
                        ("replaced", [replaced, written(true)].concat()),
                    ],
                };
                for (what, ops) in histories {
                    let named = format!("grove version {number}, {kind}, {state:?}, {what}");
                    let asked = kinds_of_answer(&setup, &ops, version);
                    println!("{named}: {asked:?}");
                    asked.none_asked(&named);
                    kinds.add(&asked);
                    // On the grove versions that leave what a tree held
                    // where an item is written over it (1 to 3),
                    // RocksDB keeps the records, and the tree made at
                    // the key again has them.
                    let kept = state == Indexed::Filled && what == "replaced" && number <= 3;
                    let over = kept.then(|| Listed {
                        name: "an element written over a tree that held elements",
                        parts: "cost, root hash",
                        line: "at a place of the open difference: an element written over a \
                               tree that held elements"
                            .to_owned(),
                        writer_as_rocksdb: false,
                        by_both_cursors: false,
                    });
                    match held_as_listed(&named, &setup, ops, version, over.as_ref()) {
                        Ok(run) => {
                            ran += 1;
                            println!("{named}: {}", outcome(&run));
                        }
                        Err(error) => wrong.push(error),
                    }
                }
            }
        }
    }
    println!("{ran} runs ended as today's engine's; {kinds:?}; not taken: {not_taken:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert!(ran > 0, "no grove version took an indexed tree");
}

/// The pages hold a subtree under an element that is no tree, and one
/// that no element hosts: a record written through a handle of the
/// engine by the path of a key that holds an item, and one written
/// through a handle by the prefix of a key that holds nothing. The
/// cell of an item names no root and nothing has a cell, so neither
/// subtree is answered for by a cell. The key is then written: deleted
/// or put over with an item, and a tree is made at it, into which an
/// item is put. RocksDB keeps the record under the prefix whatever is
/// done to the key, and today's engine drops the subtree with its
/// element and refuses a tree over a subtree that nothing hosts, so
/// the writer is held to today's engine wherever the two differ.
#[test]
fn a_subtree_under_what_is_no_tree_in_the_pages_is_dropped_replaced_and_made_again() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut kinds = Kinds::default();
    for (number, version) in grove_versions() {
        for under_an_item in [true, false] {
            let (key, setup) = under_what_is_no_tree(under_an_item);
            let what = match under_an_item {
                true => "a subtree under an item",
                false => "a subtree under no element",
            };
            assert!(taken(&setup, version), "grove version {number}, {what}");
            // A writer that wrote every page of its store is given
            // no namespace of them.
            let given = namespaces_of(&setup, version);
            assert!(
                given.is_empty(),
                "grove version {number}, {what}: {given:?}"
            );
            for how in [How::Dropped, How::Replaced] {
                let named = format!("grove version {number}, {what}, {how:?}");
                let ops = history(&[], &key, how);
                let asked = kinds_of_answer(&setup, &ops, version);
                asked.none_asked(&named);
                kinds.add(&asked);
                let listed = match under_an_item {
                    true => Listed {
                        name: "a subtree under an element that is no tree is dropped with a \
                               write of the element",
                        parts: "stored records",
                        line: format!(
                            "RocksDB: aux /{} key {}",
                            hex::encode(&key),
                            hex::encode(b"a record")
                        ),
                        writer_as_rocksdb: false,
                        by_both_cursors: false,
                    },
                    false => Listed {
                        name: "a subtree that is entered under no element takes no write by \
                               the path of an element",
                        parts: "cost, error, root hash",
                        line: "LigninDB: failed NotSupported".to_owned(),
                        writer_as_rocksdb: false,
                        by_both_cursors: false,
                    },
                };
                match held_as_listed(&named, &setup, ops, version, Some(&listed)) {
                    Ok(run) => {
                        ran += 1;
                        println!("{named}: {}", outcome(&run));
                    }
                    Err(error) => wrong.push(error),
                }
            }
        }
    }
    println!("{ran} runs ended as today's engine's; {kinds:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// The key and the setup of a subtree under what is no tree: under an
/// item, entered by a record that a handle wrote by its path, or under
/// no element, entered by a record that a handle wrote by its prefix.
fn under_what_is_no_tree(under_an_item: bool) -> (Vec<u8>, Vec<Op>) {
    let key = b"no tree".to_vec();
    let mut setup = vec![
        insert(&[], b"beside", Element::empty_tree()),
        insert(&[b"beside".to_vec()], b"k", item(b"v")),
    ];
    if under_an_item {
        setup.push(insert(&[], &key, item(b"an item")));
    }
    setup.push(Op::Commit);
    setup.push(by_handle(std::slice::from_ref(&key), !under_an_item));
    (key, setup)
}

/// A tree that was dropped flat, in the pages, with the record of its
/// drop pending: the tree's records are gone from what LigninDB reads
/// and its mark stands. Over the pages a tree is made at its path
/// again, and an item is put there and a tree over the item. RocksDB
/// keeps the records of the dropped tree until the drain: the named
/// open difference of today's engine that the differential runner has
/// as `Family::DroppedTree`, which it knows by the drop. Here the drop
/// is in the pages, so the writer is held to today's engine. The record
/// of the drop is also drained through the writer: first of all, which
/// removes it with the marks of the prefix, as RocksDB removes the
/// records, so that the two do not differ and the writer is held to
/// RocksDB; and after a tree was made at the path again, where the
/// drain leaves the record of a path that is live.
#[test]
fn a_tree_whose_flat_drop_is_pending_in_the_pages_is_made_again_as_on_rocksdb() {
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut kinds = Kinds::default();
    for (number, version) in grove_versions() {
        if !Features::for_grove_version(version).flat_drop {
            continue;
        }
        let tree = b"dropped".to_vec();
        let setup = vec![
            insert(&[], b"beside", Element::empty_tree()),
            insert(&[b"beside".to_vec()], b"k", item(b"v")),
            insert(&[], &tree, Element::empty_tree()),
            insert(std::slice::from_ref(&tree), b"a", item(b"1")),
            insert(std::slice::from_ref(&tree), b"b", item(b"2")),
            Op::Commit,
            Op::Write(Write::DropFlat {
                path: Vec::new(),
                key: tree.clone(),
            }),
            Op::Commit,
        ];
        let under = vec![tree.clone()];
        let histories: Vec<(&str, Vec<Op>)> = vec![
            (
                "made again",
                vec![
                    get(&[], &tree),
                    insert(&[], &tree, Element::empty_tree()),
                    Op::Commit,
                    all_of(&under),
                    insert(&under, b"new", item(b"in the tree made again")),
                    Op::Commit,
                    get(&under, b"new"),
                    get(&under, b"a"),
                    all_of(&under),
                    all_of(&[]),
                ],
            ),
            (
                "an item, and a tree over it",
                vec![
                    get(&[], &tree),
                    insert(&[], &tree, item(b"where the tree was")),
                    Op::Commit,
                    put_over(&[], &tree, Element::empty_tree()),
                    all_of(&under),
                    insert(&under, b"new", item(b"in the tree made again")),
                    Op::Commit,
                    get(&under, b"a"),
                    all_of(&under),
                    all_of(&[]),
                ],
            ),
            (
                "drained, and made again",
                vec![
                    Op::FlushPendingDrops,
                    get(&[], &tree),
                    insert(&[], &tree, Element::empty_tree()),
                    Op::Commit,
                    all_of(&under),
                    insert(&under, b"new", item(b"in the tree made again")),
                    Op::Commit,
                    Op::FlushPendingDrops,
                    get(&under, b"a"),
                    all_of(&under),
                    all_of(&[]),
                ],
            ),
            (
                "made again, and drained while the path is live",
                vec![
                    insert(&[], &tree, Element::empty_tree()),
                    insert(&under, b"new", item(b"in the tree made again")),
                    Op::Commit,
                    Op::FlushPendingDrops,
                    get(&under, b"new"),
                    get(&under, b"a"),
                    all_of(&under),
                    all_of(&[]),
                ],
            ),
        ];
        for (what, ops) in histories {
            let named = format!("grove version {number}, a pending flat drop, {what}");
            let asked = kinds_of_answer(&setup, &ops, version);
            asked.none_asked(&named);
            kinds.add(&asked);
            let listed = Listed {
                name: "the subtree of a tree that was dropped flat, while the record of its drop \
                       is pending",
                parts: "stored records",
                line: format!(
                    "RocksDB: node /{} key {}",
                    hex::encode(&tree),
                    hex::encode(b"a")
                ),
                writer_as_rocksdb: false,
                by_both_cursors: false,
            };
            // The difference shows where a tree stands at the path
            // while the record is pending.
            let listed = (!what.starts_with("drained")).then_some(&listed);
            match held_as_listed(&named, &setup, ops, version, listed) {
                Ok(run) => {
                    ran += 1;
                    println!("{named}: {}", outcome(&run));
                }
                Err(error) => wrong.push(error),
            }
        }
    }
    println!("{ran} runs ended as today's engine's; {kinds:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert!(ran > 0 || setting("KEEPS_NOTHING_GROVE_VERSION", 0) != 0);
}

/// The operations of a stream that the suite's tests take where
/// `KEEPS_NOTHING_SUITE_OPS` names no other count.
const SUITE_OPS: u64 = 400;

/// The whole blocks of a stream in two parts: the commit in the middle
/// ends the first. `None` where the blocks are fewer than two.
fn split_at_a_block(ops: &[Op]) -> Option<(&[Op], &[Op])> {
    let commits = ops.iter().enumerate();
    let commits: Vec<usize> = commits
        .filter(|(_, op)| matches!(op, Op::Commit))
        .map(|(at, _)| at)
        .collect();
    let split = commits.get(commits.len().saturating_sub(1) / 2)?;
    let (first, rest) = ops.split_at(split + 1);
    (!rest.is_empty()).then_some((first, rest))
}

/// Every workload of the suite, split at a block: the blocks before it
/// are written through the writer and made pages, and the blocks after
/// it go through the writer over those pages. No more
/// than `KEEPS_NOTHING_SUITE_OPS` operations of a stream are taken, and
/// `KEEPS_NOTHING_SUITE_ONLY` names one workload to run alone.
fn the_workloads_of_the_suite_go_on(part: usize) {
    let most = setting("KEEPS_NOTHING_SUITE_OPS", SUITE_OPS) as usize;
    let only = std::env::var("KEEPS_NOTHING_SUITE_ONLY").ok();
    let version = GroveVersion::latest();
    let features = Features::for_grove_version(version);
    let mut wrong = Vec::new();
    let mut owed: Vec<(&str, usize, String)> = Vec::new();
    let mut ran = 0;
    for (at, workload) in Workload::suite(features).into_iter().enumerate() {
        if at % SUITE_PARTS != part {
            continue;
        }
        if only.as_deref().is_some_and(|only| only != workload.name()) {
            continue;
        }
        let ops = whole_blocks(workload.stream(SEED), most);
        let Some((setup, rest)) = split_at_a_block(&ops) else {
            let name = workload.name();
            println!("{name}: fewer than two blocks within {most} operations");
            continue;
        };
        let named = format!(
            "{}, {} operations in the pages and {} over them",
            workload.name(),
            setup.len(),
            rest.len()
        );
        match held(
            &named,
            setup,
            rest.to_vec(),
            version,
            Stored::Every(8),
            None,
        ) {
            Ok(run) => {
                ran += 1;
                println!("{named}: {}", outcome(&run));
            }
            Err(Wrong {
                owed: Some((step, parts)),
                said,
            }) => {
                println!("{said}");
                owed.push((workload.name(), step, parts));
            }
            Err(other) => wrong.push(other.said),
        }
    }
    println!("{ran} workloads ended as today's engine's; owed: {owed:?}");
    assert!(ran > 0 || only.is_some(), "no workload ran");
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    // The table is of the streams at their default length.
    if only.is_some() || std::env::var_os("KEEPS_NOTHING_SUITE_OPS").is_some() {
        return;
    }
    let suite = Workload::suite(features);
    let of_this_part = |name: &str| {
        let at = suite.iter().position(|workload| workload.name() == name);
        at.is_some_and(|at| at % SUITE_PARTS == part)
    };
    let expected: Vec<(&str, usize, String)> = OWED
        .iter()
        .filter(|(name, ..)| of_this_part(name))
        .map(|(name, step, parts, _)| (*name, *step, (*parts).to_owned()))
        .collect();
    assert_eq!(
        owed, expected,
        "what the writer owes, in the order of the suite"
    );
}

/// The workloads whose later blocks the writer does not yet take as
/// RocksDB and today's engine do, each with the step and the parts of
/// its first difference and with what it is. Each shows again, in the
/// same step and the same lines, where the writer asks the pages'
/// directory for every prefix: none is of the open of a subtree
/// through its host. A workload leaves this list when the writer is
/// repaired, and the test fails until its line is taken out. The list
/// is empty: every workload of the suite ends as RocksDB's does.
const OWED: [(&str, usize, &str, &str); 0] = [];

/// The tests of the suite: every so many-th workload each, since the
/// tests of a file run beside each other.
const SUITE_PARTS: usize = 4;

/// Every kind of answer occurs in the workloads of the suite as the
/// tests below split them, and for each answer of a cell a host is
/// found by its place and a host is searched for by its key: a change
/// of the workloads that takes one of them away is seen here. The
/// counts are of the operations alone, with no other engine beside
/// the writer.
#[test]
#[ignore = "pages that a store is opened with: 2b"]
fn every_kind_of_answer_occurs_in_the_workloads_of_the_suite() {
    let version = GroveVersion::latest();
    let features = Features::for_grove_version(version);
    let mut kinds = Kinds::default();
    for workload in Workload::suite(features) {
        let ops = whole_blocks(workload.stream(SEED), SUITE_OPS as usize);
        let Some((setup, rest)) = split_at_a_block(&ops) else {
            continue;
        };
        let asked = kinds_of_answer(setup, rest, version);
        println!("{}: {asked:?}", workload.name());
        kinds.add(&asked);
    }
    println!("the suite: {kinds:?}");
    let occurred = [
        ("from the namespaces", kinds.among_the_namespaces),
        ("a Merk by the cell", kinds.a_merk_by_the_cell),
        ("none by the cell", kinds.none_by_the_cell),
        (
            "none with no Merk of the host",
            kinds.none_with_no_merk_of_the_host,
        ),
        ("unsaid", kinds.unsaid),
        ("the directory", kinds.directory),
        ("a Merk by a host found by its place", kinds.placed[0]),
        ("none by a host found by its place", kinds.placed[1]),
        ("unsaid by a host found by its place", kinds.placed[2]),
        ("a Merk by a host that was searched for", kinds.searched[0]),
        ("none by a host that was searched for", kinds.searched[1]),
        ("unsaid by a host that was searched for", kinds.searched[2]),
    ];
    for (kind, times) in occurred {
        assert!(times > 0, "{kind} did not occur: {kinds:?}");
    }
}

#[test]
fn the_workloads_of_the_suite_go_on_over_pages_of_their_first_blocks_as_on_rocksdb_part_1() {
    the_workloads_of_the_suite_go_on(0);
}

#[test]
fn the_workloads_of_the_suite_go_on_over_pages_of_their_first_blocks_as_on_rocksdb_part_2() {
    the_workloads_of_the_suite_go_on(1);
}

#[test]
fn the_workloads_of_the_suite_go_on_over_pages_of_their_first_blocks_as_on_rocksdb_part_3() {
    the_workloads_of_the_suite_go_on(2);
}

#[test]
fn the_workloads_of_the_suite_go_on_over_pages_of_their_first_blocks_as_on_rocksdb_part_4() {
    the_workloads_of_the_suite_go_on(3);
}

/// A namespace with a host and no root: a tree of flat records with no
/// keyed child, and a Merk with no node.
#[cfg(debug_assertions)]
fn hosted_with_no_root(entry: &PagesEntry) -> bool {
    entry.host.is_some() && entry.root_key.is_none()
}

/// A namespace with no host and no tree type: a subtree that a handle
/// entered under no element. The Merk of the root has no host either,
/// and has a tree type.
#[cfg(debug_assertions)]
fn unhosted_and_no_merk(entry: &PagesEntry) -> bool {
    entry.host.is_none() && entry.tree_type.is_empty()
}

/// A namespace with a host and a root that the cell of the host does
/// not name: a tree of flat records with a keyed child is one.
#[cfg(debug_assertions)]
fn hosted_and_not_named(entry: &PagesEntry) -> bool {
    entry.host.is_some() && entry.root_key.is_some()
}

/// The writer is opened over pages that hold a subtree which no host's
/// cell answers for, and is not given that subtree among the
/// namespaces: it takes the cell's word, which is that nothing hangs
/// there. A build with debug assertions asks the pages' directory
/// beside every answer, and the first ask of the prefix stops there,
/// before the drop of the tree is lost. With every namespace given,
/// the same operations run to their end. The test is of a build with
/// debug assertions alone.
///
/// The cases: a tree of flat records with records in it, whose entry
/// has no root; one with a keyed child, on the grove versions that
/// take one, whose entry has a root that the element cannot name; and
/// a tree that was emptied, whose Merk has no node.
#[cfg(debug_assertions)]
#[test]
#[ignore = "pages that a store is opened with: 2b"]
fn a_namespace_that_the_writer_is_not_given_is_caught_by_the_directory_asked_beside() {
    let flat = |with_child: bool| {
        let tree = b"flat".to_vec();
        let mut setup = vec![insert(&[], b"beside", Element::empty_tree())];
        match with_child {
            true => setup.push(Op::Batch(vec![
                BatchOp::InsertOrReplace {
                    path: Vec::new(),
                    key: tree.clone(),
                    element: Element::empty_mmr_tree(),
                },
                BatchOp::InsertOrReplace {
                    path: vec![tree.clone()],
                    key: b"child".to_vec(),
                    element: item(b"a keyed child"),
                },
            ])),
            false => setup.push(insert(&[], &tree, Element::empty_mmr_tree())),
        }
        for _ in 0..3 {
            setup.push(Op::Write(Write::Append {
                path: vec![tree.clone()],
                entry: AppendEntry::Mmr(b"a leaf".to_vec()),
            }));
        }
        setup.push(Op::Commit);
        (tree, setup)
    };
    let emptied = || {
        let tree = b"emptied".to_vec();
        let setup = vec![
            insert(&[], b"beside", Element::empty_tree()),
            insert(&[], &tree, Element::empty_tree()),
            insert(std::slice::from_ref(&tree), b"a", item(b"1")),
            Op::Commit,
            Op::Write(Write::Delete {
                path: vec![tree.clone()],
                key: b"a".to_vec(),
            }),
            Op::Commit,
        ];
        (tree, setup)
    };
    type LeftOut = fn(&PagesEntry) -> bool;
    type Planted = (&'static str, (Vec<u8>, Vec<Op>), LeftOut);
    let mut caught = 0;
    let mut unasked = Vec::new();
    for (number, version) in grove_versions() {
        let cases: Vec<Planted> = vec![
            ("a tree of flat records", flat(false), hosted_with_no_root),
            (
                "a tree of flat records with a keyed child",
                flat(true),
                hosted_and_not_named,
            ),
            ("a Merk with no node", emptied(), hosted_with_no_root),
            (
                "a subtree under an item",
                under_what_is_no_tree(true),
                hosted_with_no_root,
            ),
            (
                "a subtree under no element",
                under_what_is_no_tree(false),
                unhosted_and_no_merk,
            ),
        ];
        for (what, (tree, setup), left_out) in cases {
            let named = format!("grove version {number}, {what}");
            // The pages hold the case where the writer is given a
            // namespace that the plant names: a grove version that
            // refuses the keyed child has none.
            let given = namespaces_of(&setup, version);
            if !given.iter().any(left_out) {
                println!("{named}: no such namespace among {given:?}");
                assert!(what.ends_with("a keyed child"), "{named}: {given:?}");
                continue;
            }
            for how in [How::Dropped, How::Replaced] {
                let ops = history(&[], &tree, how);
                // With every namespace given, each answer is what the
                // directory holds: the run would panic otherwise.
                kinds_of_answer(&setup, &ops, version);
                let scratch = tempfile::tempdir().expect("a directory");
                let case = Case::of(SEED, version, ops).keeping_the_put_contract(false);
                let ran = on_a_large_stack(|| {
                    run(
                        &case,
                        &loaded::<Reference>("RocksDB", &setup, version),
                        &over_pages_but(&setup, version, left_out),
                        scratch.path(),
                        Stored::Every(1),
                        &|| false,
                    )
                });
                let ran = ran.unwrap_or_else(|error| panic!("{named}, {how:?}: {error:?}"));
                // Where every ask of the prefix comes with no host, the
                // directory answers and the namespaces are not looked
                // at: the run ends as it does with all of them given.
                let Some(divergence) = ran.divergence else {
                    unasked.push(format!("{named}, {how:?}"));
                    continue;
                };
                let said = divergence.candidate.join("\n");
                assert!(
                    divergence.parts.contains(&Part::Panic) && said.contains("by their directory"),
                    "{named}, {how:?}: {:?}\n{said}",
                    divergence.parts
                );
                caught += 1;
            }
        }
    }
    println!("{caught} namespaces left out were caught; not asked for through a host: {unasked:?}");
    assert!(caught >= 4, "{caught}");
    let of_the_trees = |named: &String| named.contains("flat records") || named.contains("no node");
    assert!(!unasked.iter().any(of_the_trees), "{unasked:?}");
}

/// The engine on the writer that keeps nothing, over the pages that it
/// made of `loaded`: from there on it hands its commits over at `at`
/// bytes of groups, or with `None` at the size of these tests,
/// and a hand-over is tried behind every commit between.
fn over_pages_handing_over(
    loaded: &[Op],
    version: &'static GroveVersion,
    at: Option<usize>,
) -> Side<LigninEngine> {
    let loaded = loaded.to_vec();
    let side = Side::opened_by("LigninDB keeping nothing, over pages", move |dir| {
        let engine = LigninEngine::open_keeping_nothing(dir, &Options::default());
        let db = made_pages(engine, &loaded, version)?;
        if let Some(at) = at {
            db.engine().unkept_hand_over_at(at);
        }
        db.engine().unkept_try_every_commit();
        Ok(db)
    });
    side.keeping_nothing()
}

/// An item that takes backward references lies in a tree one, two or
/// three levels below a tree, and the pages have it: the hand-over is
/// between the item and its reference. Then a reference to it is put,
/// which changes the value of the item and none of its hashes, so that
/// its commit states the one node with nothing over it. Then the tree
/// above is deleted with what is in it, which takes the reference with
/// the item; with `back` it is deleted first in a transaction that is
/// rolled back. An item is put beside it afterwards.
///
/// Behind the delete the trees are also made again under the same
/// keys, and an item is put into the innermost: the Merk that stood
/// under a prefix and the one that stands there now are then of one
/// hand-over, at the last two sizes.
///
/// In place of the delete the tree is also moved to another key,
/// cleared, and written over by an item. GroveDB refuses each of the
/// three while an element in the tree takes part in a backward
/// reference, on every engine, and the history goes on with the tree
/// as it was: that step fails alike, and no other does.
/// [`a_tree_that_leaves_unchecked_above_an_item_whose_reference_came_behind_a_hand_over_is_as_on_rocksdb`]
/// has the calls by which such a tree does leave.
///
/// Each history is held to RocksDB to its end, in its answers, its
/// costs, its root hashes and the stored records after every
/// operation, on the grove versions that have such items, on a writer
/// that hands over behind every commit, at 300 bytes of groups, at the
/// size of these tests and never. At the last two the reference
/// and the leaving of the tree are of one group.
#[test]
fn a_tree_that_leaves_above_an_item_whose_reference_came_behind_a_hand_over_is_as_on_rocksdb() {
    use lignin_testkit::workload::TransactionOp;

    let top = vec![b"top".to_vec()];
    let refs = vec![b"top".to_vec(), b"refs".to_vec()];
    let outer = || Write::Delete {
        path: top.clone(),
        key: b"outer".to_vec(),
    };
    let leaves: [(&str, Op, bool); 4] = [
        ("deleted", Op::Write(outer()), true),
        (
            "moved",
            Op::Batch(vec![BatchOp::Move {
                path: top.clone(),
                key: b"outer".to_vec(),
                new_key: b"other".to_vec(),
            }]),
            false,
        ),
        (
            "cleared",
            Op::Write(Write::ClearSubtree {
                path: vec![b"top".to_vec(), b"outer".to_vec()],
            }),
            false,
        ),
        (
            "written over by an item",
            put_over(&top, b"outer", item(b"an item over the tree")),
            false,
        ),
    ];
    let mut ran = 0;
    for number in [4, 5] {
        let version = &GROVE_VERSIONS[number - 1];
        for depth in 1..=3u8 {
            let (setup, at_item) = a_tree_above_an_item_that_takes_references(depth);
            let reference = a_reference_to_the_item(&at_item);
            let ways = leaves.iter().flat_map(|way| [(way, false), (way, true)]);
            // Only a tree that left is made again.
            for ((how, leave, taken), again) in ways.filter(|((.., taken), again)| *taken || !again)
            {
                for back in [false, true] {
                    for at in [Some(1), Some(300), None, Some(usize::MAX)] {
                        let named = format!(
                            "grove version {number}, the item {depth} below the tree, the tree \
                             {how}, made again {again}, deleted and rolled back before {back}, \
                             handed over at {at:?}"
                        );
                        let mut ops = vec![insert(&refs, b"far", reference.clone()), Op::Commit];
                        if back {
                            ops.push(Op::Write(outer()));
                            ops.push(Op::Transaction(TransactionOp::Rollback));
                        }
                        let leaves_at = ops.len();
                        ops.push(leave.clone());
                        ops.push(Op::Commit);
                        if again {
                            let mut made = top.clone();
                            for key in &at_item[1..] {
                                ops.push(insert(&made, key, Element::empty_tree()));
                                made.push(key.clone());
                            }
                            ops.push(insert(
                                &made,
                                b"k0",
                                item(b"an item in the tree made again"),
                            ));
                            ops.push(Op::Commit);
                        }
                        ops.push(insert(&top, b"after", item(b"an item after it")));
                        ops.push(Op::Commit);
                        let steps = ops.len() as u64;
                        let case = Case::of(SEED, version, ops).keeping_the_put_contract(false);
                        let scratch = tempfile::tempdir().expect("a directory");
                        let run = on_a_large_stack(|| {
                            let reference = loaded::<Reference>("RocksDB", &setup, version);
                            let writer = over_pages_handing_over(&setup, version, at);
                            run(
                                &case,
                                &reference,
                                &writer,
                                scratch.path(),
                                Stored::Every(1),
                                &|| false,
                            )
                        })
                        .expect("the run");
                        if let Some(divergence) = &run.divergence {
                            let report = divergence.report(&case, "RocksDB", "the writer");
                            panic!("{named}:\n{}", report.join("\n"));
                        }
                        assert_eq!(run.cut_short, None, "{named}");
                        assert_eq!(run.ended_at, None, "{named}");
                        assert_eq!(run.tally.steps, steps, "{named}");
                        let failed = match taken {
                            true => vec![],
                            false => vec![leaves_at],
                        };
                        assert_eq!(run.failed_steps, failed, "{named}");
                        ran += 1;
                    }
                }
            }
        }
    }
    assert_eq!(ran, 2 * 3 * (4 + 1) * 2 * 4);
}

/// A tree `outer` in the tree `top`, trees one inside the other below
/// it to `depth` levels, and in the last of them an item that takes
/// backward references, after three items: it is no root of its Merk.
/// A tree `refs` is beside `outer`. The operations that make it, and
/// the path of the tree that holds the item.
fn a_tree_above_an_item_that_takes_references(depth: u8) -> (Vec<Op>, Path) {
    let top = vec![b"top".to_vec()];
    let mut at_item = vec![b"top".to_vec(), b"outer".to_vec()];
    let mut setup = vec![
        insert(&[], b"top", Element::empty_tree()),
        insert(&top, b"refs", Element::empty_tree()),
        insert(&top, b"outer", Element::empty_tree()),
    ];
    for level in 0..depth {
        let key = [b'i', b'0' + level];
        setup.push(insert(&at_item, b"a", item(b"an item before the tree")));
        setup.push(insert(&at_item, &key, Element::empty_tree()));
        setup.push(insert(&at_item, b"z", item(b"an item after the tree")));
        at_item.push(key.to_vec());
    }
    for beside in [b"k0", b"k1", b"k2"] {
        setup.push(insert(&at_item, beside, item(b"an item beside it")));
    }
    let target = Element::new_item_allowing_bidirectional_references(vec![7; 11]);
    setup.push(insert(&at_item, b"target", target));
    setup.push(Op::Commit);
    (setup, at_item)
}

/// A reference to the item `target` of the tree at `at_item` that
/// leaves with its target where a delete keeps the references up.
fn a_reference_to_the_item(at_item: &[Vec<u8>]) -> Element {
    use grovedb::reference_path::ReferencePathType;

    let mut to = at_item.to_vec();
    to.push(b"target".to_vec());
    let to = ReferencePathType::AbsolutePathReference(to);
    Element::new_bidirectional_reference_with_options(to, None, true, None)
}

/// How the tree `outer` leaves by a call that declares the check of
/// backward references off, which GroveDB takes on the caller's word.
#[derive(Clone, Copy, Debug)]
enum Unchecked {
    /// Deleted with what is in it.
    Deleted,
    /// Cleared, the trees in it with it.
    Cleared,
    /// Cleared by a clear that looks for no tree.
    ClearedLookingForNoTree,
    /// Written over by an item.
    WrittenOver,
}

/// The calls of
/// [`a_tree_that_leaves_unchecked_above_an_item_whose_reference_came_behind_a_hand_over_is_as_on_rocksdb`]
/// on one database, each a commit of its own: what each answered, with
/// the root hash after it, and what the database stores at the end.
fn leaves_unchecked<E: StreamEngine>(
    db: &GroveDb<E>,
    version: &GroveVersion,
    at_item: &[Vec<u8>],
    how: Unchecked,
    back: bool,
    again: bool,
) -> (Vec<String>, Result<Vec<Record>, String>) {
    let top = vec![b"top".to_vec()];
    let refs = vec![b"top".to_vec(), b"refs".to_vec()];
    let outer = vec![b"top".to_vec(), b"outer".to_vec()];
    let unchecked = BackwardsReferences::DontCheck;
    let delete = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: true,
        base_root_storage_is_free: true,
        validate_tree_at_path_exists: false,
        backwards_references: unchecked,
    };
    let mut answers = Vec::new();
    let mut tell = |named: &str, answer: String| {
        let root = db.root_hash(None, version).value.map(hex::encode);
        answers.push(format!("{named}: {answer}, root {root:?}"));
    };
    let said = |answer: Result<(), grovedb::Error>| format!("{answer:?}");
    let read = |answer: Result<Element, grovedb::Error>| format!("{answer:?}");

    let reference = a_reference_to_the_item(at_item);
    let put = db.insert(refs.as_slice(), b"far", reference, None, None, version);
    tell("reference", said(put.value));
    tell(
        "followed",
        read(db.get(refs.as_slice(), b"far", None, version).value),
    );
    if back {
        let transaction = db.start_transaction();
        let in_it = Some(&transaction);
        let deleted = db.delete(
            top.as_slice(),
            b"outer",
            Some(delete.clone()),
            in_it,
            version,
        );
        tell("deleted in a transaction", said(deleted.value));
        let followed = db.get(refs.as_slice(), b"far", in_it, version);
        tell("followed in it", read(followed.value));
        tell("rolled back", said(db.rollback_transaction(&transaction)));
        drop(transaction);
        tell(
            "followed",
            read(db.get(refs.as_slice(), b"far", None, version).value),
        );
    }
    let clear = |check_for_subtrees| ClearOptions {
        check_for_subtrees,
        allow_deleting_subtrees: true,
        trying_to_clear_with_subtrees_returns_error: true,
        backwards_references: unchecked,
    };
    let left = match how {
        Unchecked::Deleted => said(
            db.delete(top.as_slice(), b"outer", Some(delete), None, version)
                .value,
        ),
        Unchecked::Cleared | Unchecked::ClearedLookingForNoTree => {
            let options = clear(matches!(how, Unchecked::Cleared));
            let cleared = db.clear_subtree(outer.as_slice(), Some(options), None, version);
            format!("{cleared:?}")
        }
        Unchecked::WrittenOver => {
            let options = InsertOptions {
                validate_insertion_does_not_override: false,
                validate_insertion_does_not_override_tree: false,
                base_root_storage_is_free: true,
                backwards_references: unchecked,
            };
            let over = item(b"an item over the tree");
            let put = db.insert(top.as_slice(), b"outer", over, Some(options), None, version);
            said(put.value)
        }
    };
    tell("left", left);
    if again {
        // The trees again under the same keys, below the tree that
        // was cleared or with it, and an item in the innermost.
        let cleared = matches!(how, Unchecked::Cleared);
        let mut made = at_item[..1 + usize::from(cleared)].to_vec();
        for key in &at_item[made.len()..] {
            let tree = Element::empty_tree();
            let put = db.insert(made.as_slice(), key, tree, None, None, version);
            tell("made again", said(put.value));
            made.push(key.clone());
        }
        let inside = item(b"an item in the tree made again");
        let put = db.insert(made.as_slice(), b"k0", inside, None, None, version);
        tell("written", said(put.value));
        let got = db.get(made.as_slice(), b"k0", None, version);
        tell("read in it", read(got.value));
    }
    tell(
        "followed",
        read(db.get(refs.as_slice(), b"far", None, version).value),
    );
    tell(
        "where it was",
        read(db.get(top.as_slice(), b"outer", None, version).value),
    );
    let after = item(b"an item after it");
    let put = db.insert(top.as_slice(), b"after", after, None, None, version);
    tell("after", said(put.value));
    tell(
        "read",
        read(db.get(top.as_slice(), b"after", None, version).value),
    );
    (answers, records_of(db, version))
}

/// What `db` stores where a walk from its root comes to.
fn records_of<E: StreamEngine>(
    db: &GroveDb<E>,
    version: &GroveVersion,
) -> Result<Vec<Record>, String> {
    let transaction = db.start_transaction();
    stored(db, &transaction, version, &BTreeSet::new()).map(|listing| listing.records)
}

/// The histories of
/// [`a_tree_that_leaves_above_an_item_whose_reference_came_behind_a_hand_over_is_as_on_rocksdb`]
/// where the tree leaves by a call that declares the check of backward
/// references off: deleted, cleared with the trees in it, cleared by a
/// clear that looks for no tree, and written over by an item. GroveDB
/// takes each on the caller's word and walks nothing, so the tree
/// leaves with the item in it, and the reference is left with nothing
/// to follow. With `back` the tree is deleted so first in a
/// transaction that is rolled back. No call moves such a tree: a move
/// of an element that takes part in backward references is refused on
/// every engine. Behind the delete, and behind the clear that takes
/// the trees in the tree with it, the trees are also made again under
/// the same keys and an item is put into the innermost.
///
/// The calls are GroveDB's own, each a commit of its own, on RocksDB,
/// on today's engine and on the writer over pages that hold the item,
/// at the four sizes of a hand-over. On the writer every commit is
/// tried, so a hand-over that would be refused is the answer of its
/// commit. Every answer and the root hash after it are those of
/// today's engine, and what the database stores at the end is what
/// RocksDB stores, before and after the commits are handed over; that
/// hand-over is taken, and the writer counts no refusal.
///
/// Today's engine answers as RocksDB does but for one read, which is
/// on its list (`docs/lignindb/engine.md`): RocksDB keeps the records
/// of the trees under a tree that an item was written over, and of
/// those whose element a clear that looks for no tree took, and
/// follows the reference into them; LigninDB drops those subtrees.
/// The test holds that the difference shows in that read and in no
/// other answer.
#[test]
fn a_tree_that_leaves_unchecked_above_an_item_whose_reference_came_behind_a_hand_over_is_as_on_rocksdb(
) {
    let ways = [
        Unchecked::Deleted,
        Unchecked::Cleared,
        Unchecked::ClearedLookingForNoTree,
        Unchecked::WrittenOver,
    ];
    let (ran, differ) = on_a_large_stack(|| {
        let (mut ran, mut differ) = (0, Vec::new());
        for number in [4, 5] {
            let version = &GROVE_VERSIONS[number - 1];
            for depth in 1..=3u8 {
                let (setup, at_item) = a_tree_above_an_item_that_takes_references(depth);
                // The trees are made again where the call took them
                // with what they held. Where it left their records,
                // RocksDB reads on where a tree was.
                let taken = |how| matches!(how, Unchecked::Deleted | Unchecked::Cleared);
                let ways = ways.into_iter().flat_map(|how| [(how, false), (how, true)]);
                for (how, again) in ways.filter(|(how, again)| !again || taken(*how)) {
                    for back in [false, true] {
                        let dir = tempfile::tempdir().expect("a directory");
                        let rocksdb = GroveDb::<Reference>::open_with_engine(dir.path());
                        let rocksdb = rocksdb.expect("a database");
                        load(&rocksdb, &setup, version);
                        let (answers, records) =
                            leaves_unchecked(&rocksdb, version, &at_item, how, back, again);
                        let records = records.expect("what RocksDB stores");
                        // RocksDB takes the call by which the tree leaves.
                        let left = |answer: &String| answer.starts_with("left: Ok(");
                        let left_at = answers.iter().position(left).expect("the call is taken");
                        let dir = tempfile::tempdir().expect("a directory");
                        let today = GroveDb::<LigninEngine>::open_with_engine(dir.path());
                        let today = today.expect("a database");
                        load(&today, &setup, version);
                        let (todays, _) =
                            leaves_unchecked(&today, version, &at_item, how, back, again);
                        // The read of the reference where the tree was.
                        let reads_on = match how {
                            Unchecked::WrittenOver => true,
                            Unchecked::ClearedLookingForNoTree => depth > 1,
                            Unchecked::Deleted | Unchecked::Cleared => false,
                        };
                        let listed: Vec<usize> =
                            reads_on.then_some(left_at + 1).into_iter().collect();
                        let answered_otherwise: Vec<usize> = (0..answers.len().max(todays.len()))
                            .filter(|at| answers.get(*at) != todays.get(*at))
                            .collect();
                        assert_eq!(
                            answered_otherwise, listed,
                            "grove version {number}, {depth} below, {how:?}, {back}:\n{answers:#?}\n\
                             {todays:#?}"
                        );
                        for at in [Some(1), Some(300), None, Some(usize::MAX)] {
                            let named = format!(
                                "grove version {number}, the item {depth} below the tree, the \
                                 tree {how:?}, made again {again}, deleted and rolled back \
                                 before {back}, handed over at {at:?}"
                            );
                            ran += 1;
                            let dir = tempfile::tempdir().expect("a directory");
                            let engine =
                                LigninEngine::open_keeping_nothing(dir.path(), &Options::default());
                            let db = made_pages(engine, &setup, version).expect("the pages");
                            if let Some(at) = at {
                                db.engine().unkept_hand_over_at(at);
                            }
                            db.engine().unkept_try_every_commit();
                            let (answered, stores) =
                                leaves_unchecked(&db, version, &at_item, how, back, again);
                            if answered != todays {
                                let at = todays.iter().zip(&answered).position(|(a, b)| a != b);
                                let at = at.unwrap_or(todays.len().min(answered.len()));
                                differ.push(format!(
                                    "{named}: answer {at}\n  today's engine: {:?}\n  the writer: \
                                     {:?}",
                                    todays.get(at),
                                    answered.get(at)
                                ));
                                continue;
                            }
                            let mut listed = vec![("at the end", stores)];
                            let handed = db.engine().unkept_hand_over();
                            let handed = handed.expect("the engine writes through the writer");
                            if let Err(refused) = handed {
                                differ.push(format!("{named}: the hand-over: {refused}"));
                                continue;
                            }
                            let (_, refused) = db.engine().unkept_pages().expect("the writer");
                            if refused != [0, 0, 0] {
                                differ.push(format!("{named}: refused {refused:?}"));
                                continue;
                            }
                            listed.push(("after the hand-over", records_of(&db, version)));
                            for (when, stores) in listed {
                                match stores {
                                    Err(error) => differ.push(format!("{named}, {when}: {error}")),
                                    Ok(stores) => {
                                        if let Some(first) = first_difference(&records, &stores) {
                                            differ.push(format!(
                                                "{named}, {when}, stored otherwise: {first:?}"
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        (ran, differ)
    });
    assert!(
        differ.is_empty(),
        "{} of {ran}:\n{}",
        differ.len(),
        differ.join("\n")
    );
    assert_eq!(ran, 2 * 3 * (4 + 2) * 2 * 4);
}
