//! Where `GroveDb` on LigninDB calls the reader
//! (`grovedb_merk::store::lignin::reader`), and the reader's upper half for
//! a grove.
//!
//! A read of `GroveDb` asks its engine first ([`Engine::read_element`] and
//! the calls beside it). This engine answers a read that the reader
//! covers, with the bytes and the `OperationCost` that the read has
//! through Merk, and says `None` for every other, which `GroveDb` then
//! makes through Merk. Which reads are passed on is a rule of the code
//! ([`Rule`]), and the engine counts them by rule
//! ([`LigninEngine::reader_counts`]). What the engines of a process had
//! counted when they were closed is kept in one sum
//! ([`counts_of_closed_engines`]).
//!
//! The reader is on on a new engine, and
//! [`LigninEngine::read_with_the_reader`] switches it. With it off every
//! read goes through Merk, as it did before the reader. In the tests of
//! this crate the environment can have the reader of a new engine off
//! (`GROVEDB_TEST_READER=off`).
//!
//! # The two halves here
//!
//! This file is on the lower side of the seam: it makes the lower half
//! for the kind of transaction the read is in, the pages of a snapshot's
//! operation or the view of a write transaction or scope. [`walk`] and
//! the modules beside it are the upper half. Of a store they name the
//! seam and nothing else, which a test of the engine holds them to
//! (`the_upper_half_names_nothing_of_a_store`).
//!
//! # What this file passes on
//!
//! In the tests of this crate, a read on a thread where a test has a
//! read of Merk's path fail: the fault is made in that path. It passes
//! on no other read by a rule of its own. A grove that a restore is
//! writing, or one that holds the mark of a restore which did not finish
//! (`GroveDb::has_incomplete_restore`), is read as any other.

mod charge;
mod prove;
mod query;
#[cfg(test)]
mod tests;
mod walk;

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex, PoisonError,
    },
};

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_merk::store::lignin::reader::{Keyed, Lower, Pages, Rule};
use grovedb_path::SubtreePath;
use grovedb_storage::flat::pending_prefix_drops_namespace;
use grovedb_version::version::GroveVersion;

use self::{
    prove::{Follow, Proving},
    query::Asked,
    walk::{Halt, Walk},
};
use super::{Kind, LigninEngine, LigninTransaction};
use crate::{
    element::query_options::QueryOptions,
    operations::proof::{GroveDBProof, ProveOptions},
    query_result_type::{QueryResultElements, QueryResultType},
    Element, Error, PathQuery, SizedQuery,
};

/// A read on a thread where a test has a read of Merk's path fail
/// (`crate::tests::faultable_reads`). The fault is made in that path, so
/// the read is made there.
#[cfg(test)]
const FAULT_ARMED: Rule = Rule("a read while a test has a read of Merk's path fail");

/// What an engine keeps of its reader: whether it is on, and how many
/// reads it answered and passed on.
#[derive(Debug)]
pub(super) struct Reader {
    on: AtomicBool,
    served: AtomicU64,
    /// Of the reads it answered, the path queries and the proofs.
    queries: AtomicU64,
    proofs: AtomicU64,
    passed: Mutex<BTreeMap<&'static str, u64>>,
}

impl Default for Reader {
    /// The reader of a new engine: on, but in the tests of this crate
    /// where the environment has it off (`GROVEDB_TEST_READER=off`), so
    /// that the suites can be run on Merk's path as they stand.
    fn default() -> Self {
        let off = cfg!(test)
            && std::env::var_os("GROVEDB_TEST_READER").is_some_and(|reader| reader == "off");
        Self {
            on: AtomicBool::new(!off),
            served: AtomicU64::default(),
            queries: AtomicU64::default(),
            proofs: AtomicU64::default(),
            passed: Mutex::default(),
        }
    }
}

/// How many reads the reader of an engine answered, and how many it
/// passed on to Merk's path, by the rule that passed them on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReaderCounts {
    /// The reads the reader answered, with an element, rows, a proof or
    /// the error of the read.
    pub served: u64,
    /// Of those, the path queries with no proof.
    pub queries: u64,
    /// Of those, the proofs.
    pub proofs: u64,
    /// The reads the reader passed on, by the words of the rule.
    pub passed: BTreeMap<&'static str, u64>,
}

impl ReaderCounts {
    /// How many reads the reader passed on.
    pub fn passed_on(&self) -> u64 {
        self.passed.values().sum()
    }

    /// Adds what `more` counted.
    fn add(&mut self, more: &Self) {
        self.served += more.served;
        self.queries += more.queries;
        self.proofs += more.proofs;
        for (rule, passed) in &more.passed {
            *self.passed.entry(rule).or_default() += passed;
        }
    }
}

/// What the readers of the engines that this process closed had counted.
static CLOSED: Mutex<ReaderCounts> = Mutex::new(ReaderCounts {
    served: 0,
    queries: 0,
    proofs: 0,
    passed: BTreeMap::new(),
});

/// How many reads the readers of the engines of this process answered
/// and passed on, summed over the engines that were closed. A program
/// that opens many engines one after the other, as a comparison of
/// engines does, reads here what their readers did in all.
pub fn counts_of_closed_engines() -> ReaderCounts {
    CLOSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

impl Reader {
    fn counts(&self) -> ReaderCounts {
        let passed = self.passed.lock();
        ReaderCounts {
            served: self.served.load(Ordering::Relaxed),
            queries: self.queries.load(Ordering::Relaxed),
            proofs: self.proofs.load(Ordering::Relaxed),
            passed: passed.unwrap_or_else(PoisonError::into_inner).clone(),
        }
    }
}

impl Drop for Reader {
    /// The counts of an engine that is closed go into the sum of the
    /// process.
    fn drop(&mut self) {
        let counts = self.counts();
        CLOSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add(&counts);
    }
}

/// What a read is of, by which the reader counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    /// One element.
    Elements,
    /// The rows of a path query with no proof.
    Query,
    /// The proof of a path query.
    Proof,
}

/// One read of `GroveDb` as the upper half makes it, on whichever lower
/// half its transaction has.
trait Read {
    /// What the read answers.
    type Answer;
    /// Which reads it is counted among.
    const OF: Of = Of::Elements;

    fn run<L: Lower>(
        self,
        walk: &mut Walk<'_, L>,
        cost: &mut OperationCost,
    ) -> Result<Self::Answer, Halt>;
}

impl Read for Proving<'_> {
    type Answer = GroveDBProof;

    const OF: Of = Of::Proof;

    fn run<L: Lower>(
        self,
        walk: &mut Walk<'_, L>,
        cost: &mut OperationCost,
    ) -> Result<GroveDBProof, Halt> {
        walk.proof(&self, cost)
    }
}

/// The segments of `path`, from the root.
fn segments<'p, B: AsRef<[u8]>>(path: &'p SubtreePath<'_, B>) -> Vec<&'p [u8]> {
    let mut segments: Vec<&[u8]> = path.clone().into_reverse_iter().collect();
    segments.reverse();
    segments
}

impl LigninEngine {
    /// Switches the reader on or off for the reads of this engine. With
    /// it off, every read goes through Merk.
    pub fn read_with_the_reader(&self, on: bool) {
        self.reader.on.store(on, Ordering::Relaxed);
    }

    /// How many reads the reader of this engine answered and how many it
    /// passed on, since the engine was made.
    pub fn reader_counts(&self) -> ReaderCounts {
        self.reader.counts()
    }

    /// Counts a read that is passed on by `rule`, and answers for it that
    /// the engine does not serve it.
    fn pass_on<T>(&self, rule: Rule) -> Option<T> {
        let mut passed = self.reader.passed.lock();
        let passed = passed
            .as_mut()
            .unwrap_or_else(|poisoned| poisoned.get_mut());
        *passed.entry(rule.0).or_default() += 1;
        None
    }

    /// Makes `read` with the reader, in `transaction`, and answers what
    /// the read answers through Merk, or `None` where the reader is off
    /// or passes the read on.
    fn serve<R: Read>(
        &self,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
        read: R,
    ) -> Option<CostResult<R::Answer, Error>> {
        if !self.reader.on.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(test)]
        if crate::tests::faultable_reads::a_read_is_armed() {
            return self.pass_on(FAULT_ARMED);
        }
        let mut cost = OperationCost::default();
        let answer = match &transaction.kind {
            Kind::Snapshot(snapshot, _) => {
                let operation = snapshot.snapshot().operation();
                match Pages::new(snapshot, &operation) {
                    Ok(lower) => {
                        let lower = lower.left_behind_in(*pending_prefix_drops_namespace());
                        read.run(&mut Walk::new(lower, grove_version), &mut cost)
                    }
                    Err(stop) => Err(stop.into()),
                }
            }
            Kind::Write(_) | Kind::Scope(_) => {
                let lower = Keyed::new(transaction.view());
                let lower = lower.left_behind_in(*pending_prefix_drops_namespace());
                read.run(&mut Walk::new(lower, grove_version), &mut cost)
            }
        };
        let answer = match answer {
            Ok(answer) => Ok(answer),
            Err(Halt::Failed(error)) => Err(error),
            Err(Halt::Passed(rule)) => return self.pass_on(rule),
        };
        self.reader.served.fetch_add(1, Ordering::Relaxed);
        match R::OF {
            Of::Elements => {}
            Of::Query => drop(self.reader.queries.fetch_add(1, Ordering::Relaxed)),
            Of::Proof => drop(self.reader.proofs.fetch_add(1, Ordering::Relaxed)),
        }
        Some(answer.wrap_with_cost(cost))
    }

    /// [`Engine::read_element`](crate::Engine::read_element) of this
    /// engine.
    pub(super) fn element_read<B: AsRef<[u8]>>(
        &self,
        path: &SubtreePath<'_, B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<Element, Error>> {
        struct Get<'r, P> {
            path: &'r P,
            segments: Vec<&'r [u8]>,
            key: &'r [u8],
            allow_cache: bool,
        }

        impl<P: std::fmt::Display> Read for Get<'_, P> {
            type Answer = Element;

            fn run<L: Lower>(
                self,
                walk: &mut Walk<'_, L>,
                cost: &mut OperationCost,
            ) -> Result<Element, Halt> {
                walk.get(&self.segments, self.path, self.key, self.allow_cache, cost)
            }
        }

        let read = Get {
            path,
            segments: segments(path),
            key,
            allow_cache,
        };
        self.serve(transaction, grove_version, read)
    }

    /// [`Engine::read_optional_element`](crate::Engine::read_optional_element)
    /// of this engine.
    pub(super) fn optional_element_read<B: AsRef<[u8]>>(
        &self,
        path: &SubtreePath<'_, B>,
        key: &[u8],
        allow_cache: bool,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<Option<Element>, Error>> {
        struct GetOptional<'r> {
            segments: Vec<&'r [u8]>,
            key: &'r [u8],
            allow_cache: bool,
        }

        impl Read for GetOptional<'_> {
            type Answer = Option<Element>;

            fn run<L: Lower>(
                self,
                walk: &mut Walk<'_, L>,
                cost: &mut OperationCost,
            ) -> Result<Option<Element>, Halt> {
                walk.get_optional(&self.segments, self.key, self.allow_cache, cost)
            }
        }

        let read = GetOptional {
            segments: segments(path),
            key,
            allow_cache,
        };
        self.serve(transaction, grove_version, read)
    }

    /// [`Engine::read_proof`](crate::Engine::read_proof) of this engine.
    pub(super) fn proof_read(
        &self,
        path_query: &PathQuery,
        prove_options: &ProveOptions,
        follow: Follow<'_>,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<GroveDBProof, Error>> {
        let read = Proving {
            path_query,
            prove_options,
            follow,
        };
        self.serve(transaction, grove_version, read)
    }

    /// [`Engine::read_query`](crate::Engine::read_query) of this engine.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(super) fn query_read(
        &self,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        inherited_instance_limit: Option<u16>,
        options: QueryOptions,
        result_type: QueryResultType,
        transaction: &LigninTransaction<'_>,
        grove_version: &GroveVersion,
    ) -> Option<CostResult<(QueryResultElements, u16, u16, u16), Error>> {
        struct PathQueried<'r> {
            path: &'r [&'r [u8]],
            sized_query: &'r SizedQuery,
            inherited_instance_limit: Option<u16>,
            asked: Asked,
        }

        impl Read for PathQueried<'_> {
            type Answer = (QueryResultElements, u16, u16, u16);

            const OF: Of = Of::Query;

            fn run<L: Lower>(
                self,
                walk: &mut Walk<'_, L>,
                cost: &mut OperationCost,
            ) -> Result<Self::Answer, Halt> {
                let (rows, skipped, consumed, counted) = walk.query(
                    self.path,
                    self.sized_query,
                    self.inherited_instance_limit,
                    self.asked,
                    None,
                    cost,
                )?;
                Ok((
                    QueryResultElements::from_elements(rows),
                    skipped,
                    consumed,
                    counted,
                ))
            }
        }

        let read = PathQueried {
            path,
            sized_query,
            inherited_instance_limit,
            asked: Asked {
                options,
                result_type,
            },
        };
        self.serve(transaction, grove_version, read)
    }
}
