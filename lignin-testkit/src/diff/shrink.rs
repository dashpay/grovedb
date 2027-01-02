//! Shrinking a stream two engines answered differently.
//!
//! A case that diverges has hundreds of operations and the divergence
//! needs a few of them. [`shrink`] looks for those few: it runs shorter
//! streams on fresh databases and keeps a shorter one whenever it shows
//! the divergence again ([`Divergence::shows_again_as`]): the engines
//! differ in no part they did not differ in before.
//!
//! 1. Everything after the diverging step goes. The stream of a finding
//!    of the check at the end of a case that did not end at a named
//!    difference is left whole: the check is of all that was run.
//! 2. Runs of operations are taken out, first half the stream at a time,
//!    then a quarter, down to single operations, until no single operation
//!    can be taken out.
//! 3. Single operations are taken out of the batches that are left.
//! 4. Steps 2 and 3 repeat until step 3 takes nothing out.
//!
//! What is left is minimal in that sense: every operation, and every
//! operation of every batch, is needed for the engines to differ. It is
//! not the shortest stream there is. A [`Budget`] bounds the work, and a
//! stream shrunk on a spent budget says so.
//!
//! **How often what the engines store is compared.** The case is first
//! run once more as the run that found the divergence ran it, with what
//! the engines store compared on that run's schedule. Only that run says
//! whether the divergence shows again, and step 1 is made on what it
//! ran. The shrinker has a schedule of its own: a comparison after every
//! operation that is not a read, and after the last, where the
//! divergence is in what is stored, and no comparison of what is stored
//! where it is not. Where the first run shows the divergence and the
//! shrinker's schedule is another than the run's, the stream that step 1
//! left is run once on the shrinker's schedule. Where that run shows the
//! divergence too, or the two schedules are one, the shorter streams are
//! compared on the shrinker's schedule. Where it does not, they are
//! compared on the run's, and what was shrunk says so
//! ([`Shrunk::not_at`]); whether the stream that is left shows the
//! divergence on the shrinker's schedule is not tried again. The two
//! schedules can find different things. In the test of this module
//! that shrinks as the run compared, a comparison lists the keyspace of
//! a tree that is gone and does not hand it on, and a record that is
//! written there afterwards shows in the run whose comparisons had not
//! yet listed that keyspace, and not in the run whose comparisons had.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::{
    case::{batch_segments, Behind, Beside, Case},
    pair::{run, Divergence, Part, Side, Stored},
};
use crate::{
    golden::Error,
    workload::{Op, StreamEngine},
};

/// How much work a shrinking may do to take something out. The runs
/// that show the divergence again are made whatever the budget, and
/// count against it: one as the run that found it compared what the
/// engines store and, where that one shows it and the shrinker's own
/// schedule is another, one on that schedule. The budget is asked before
/// each run that would take something out, and once it is reached there
/// no such run is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// The count of runs, those that show the divergence again among
    /// them, at which the budget is reached.
    pub runs: u64,
    /// The time since the shrinking began at which the budget is reached.
    pub time: Duration,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            runs: 4000,
            time: Duration::from_secs(300),
        }
    }
}

/// What shrinking a diverging case came to.
#[derive(Clone, Debug)]
pub struct Shrunk {
    /// The shortest stream found on which the engines still differ.
    pub case: Case,
    /// How they differ on it.
    pub divergence: Divergence,
    /// How many streams were run.
    pub runs: u64,
    /// How long it took.
    pub took: Duration,
    /// Whether the divergence showed again when the case was run a second
    /// time, as the run that found it ran it. If not, nothing was shrunk:
    /// the case and the divergence here are the ones that were given.
    pub reproduced: bool,
    /// The schedule that was chosen for the runs that take something
    /// out: the shrinker's own, or the run's where [`Shrunk::not_at`] is
    /// set. Where the divergence did not show again it is the run's, and
    /// no such run was made.
    pub stored: Stored,
    /// The shrinker's own schedule, where the stream that step 1 left did
    /// not show the divergence on it: the stream was then shrunk as the
    /// run that found the divergence compared what the engines store
    /// ([`Shrunk::stored`]).
    pub not_at: Option<Stored>,
    /// Whether the divergence showed again and the budget was not reached
    /// when the shrinking ended: it then ended because it found no
    /// operation to take out. False otherwise, also where the last run
    /// that the budget had room for found none.
    pub minimal: bool,
}

/// The stream that is shrunk: the operations of a case, and what the
/// case does behind each of them and says of the readers there, which
/// goes where its operation goes.
#[derive(Clone)]
struct Stream {
    ops: Vec<Op>,
    /// One for each operation, or none at all ([`Case::behind`]).
    behind: Vec<Behind>,
    /// One for each operation, or none at all ([`Case::beside`]).
    beside: Vec<Beside>,
}

impl Stream {
    fn of(case: &Case) -> Self {
        Stream {
            ops: case.ops.clone(),
            behind: case.behind.clone(),
            beside: case.beside.clone(),
        }
    }

    /// The stream without its operations from `start` up to `end`.
    fn without(&self, start: usize, end: usize) -> Stream {
        let mut shorter = self.clone();
        shorter.ops.drain(start..end);
        if !shorter.behind.is_empty() {
            shorter.behind.drain(start..end);
        }
        if !shorter.beside.is_empty() {
            shorter.beside.drain(start..end);
        }
        shorter
    }

    fn truncate(&mut self, len: usize) {
        self.ops.truncate(len);
        self.behind.truncate(len);
        self.beside.truncate(len);
    }

    /// The case of `template` with this stream.
    fn case(self, template: &Case) -> Case {
        let case = template.with_ops(self.ops).doing(self.behind);
        case.read_beside(self.beside)
    }
}

struct Shrinker<'a, A: StreamEngine, B: StreamEngine> {
    template: &'a Case,
    target: &'a Divergence,
    reference: &'a Side<A>,
    candidate: &'a Side<B>,
    scratch: &'a Path,
    stored: Stored,
    budget: Budget,
    started: Instant,
    runs: u64,
}

impl<A: StreamEngine, B: StreamEngine> Shrinker<'_, A, B> {
    fn spent(&self) -> bool {
        self.runs >= self.budget.runs || self.started.elapsed() >= self.budget.time
    }

    /// Runs `shorter` in place of `ops`. If it shows the divergence again,
    /// it takes their place, cut after the step of the divergence where
    /// that is the step of an operation.
    fn keep_if_it_diverges(
        &mut self,
        shorter: Stream,
        ops: &mut Stream,
        divergence: &mut Divergence,
    ) -> Result<bool, Error> {
        self.runs += 1;
        let case = shorter.clone().case(self.template);
        let ran = run(
            &case,
            self.reference,
            self.candidate,
            self.scratch,
            self.stored,
            &|| false,
        )?;
        let ended = ran.ended_with.is_some();
        let Some(found) = ran
            .divergence
            .filter(|found| self.target.shows_again_as(found))
        else {
            return Ok(false);
        };
        let (mut kept, mut found) = (shorter, found);
        // A finding of the check at the end of a case that ended at a
        // named difference is at the step of that ending, behind which
        // nothing was run, and the stream is cut there. Of any other
        // case the check is of all that was run, and its step is that of
        // the last operation that both engines were given: what came
        // behind that, an operation that was left out or that one engine
        // alone was given, was part of the run that showed the finding.
        // So the stream stays whole.
        if ended || !found.parts.contains(&Part::Check) {
            let mut cut = kept.clone();
            cut.truncate(found.step + 1);
            // A finding behind an open or a hand-over is at the step
            // that the open or the hand-over follows. Cutting the stream
            // there makes that step its last, and where the run walks
            // over the stored records, a walk can come due behind it
            // that the longer stream need not have made there. So while
            // the budget has a run left the cut stream is run again, and
            // is kept only where it shows the divergence; else the
            // stream stays as long as the run that showed it.
            let behind =
                |part: &Part| matches!(part, Part::Opened | Part::HandedOver | Part::Beside);
            if cut.ops.len() == kept.ops.len() || !found.parts.iter().any(behind) {
                kept = cut;
            } else if !self.spent() {
                self.runs += 1;
                let case = cut.clone().case(self.template);
                let again = run(
                    &case,
                    self.reference,
                    self.candidate,
                    self.scratch,
                    self.stored,
                    &|| false,
                )?;
                let again = again.divergence;
                if let Some(again) = again.filter(|again| self.target.shows_again_as(again)) {
                    (kept, found) = (cut, again);
                }
            }
        }
        *ops = kept;
        *divergence = found;
        Ok(true)
    }

    /// Takes runs of operations out, from half the stream down to single
    /// operations, until no single operation can be taken out or the
    /// budget is spent.
    fn take_out_operations(
        &mut self,
        ops: &mut Stream,
        divergence: &mut Divergence,
    ) -> Result<(), Error> {
        let mut run_len = (ops.ops.len() / 2).max(1);
        loop {
            let mut taken_out = false;
            let mut start = 0;
            while start < ops.ops.len() && !self.spent() {
                let end = (start + run_len).min(ops.ops.len());
                let shorter = ops.without(start, end);
                if self.keep_if_it_diverges(shorter, ops, divergence)? {
                    taken_out = true;
                } else {
                    start = end;
                }
            }
            if self.spent() || (run_len == 1 && !taken_out) {
                return Ok(());
            }
            run_len = (run_len / 2).max(1);
        }
    }

    /// Takes single operations out of the batches. Returns whether a batch
    /// got shorter.
    fn take_out_of_batches(
        &mut self,
        ops: &mut Stream,
        divergence: &mut Divergence,
    ) -> Result<bool, Error> {
        let mut shortened = false;
        let mut at = 0;
        while at < ops.ops.len() {
            for segment in 0..batch_segments(&mut ops.ops[at]).len() {
                for op in (0..batch_segments(&mut ops.ops[at])[segment].len()).rev() {
                    if self.spent() {
                        return Ok(shortened);
                    }
                    let mut shorter = ops.clone();
                    batch_segments(&mut shorter.ops[at])[segment].remove(op);
                    shortened |= self.keep_if_it_diverges(shorter, ops, divergence)?;
                    // The stream is cut after the step the engines differ
                    // at, which may now be before this batch.
                    if at >= ops.ops.len() {
                        return Ok(shortened);
                    }
                }
            }
            at += 1;
        }
        Ok(shortened)
    }
}

/// Shrinks `case`, on which the two engines differ as `divergence` says
/// in a run that compared what they store as `compared` says.
///
/// Call it on a thread with a stack of
/// [`STACK_BYTES`](crate::golden::run::STACK_BYTES).
pub fn shrink<A: StreamEngine, B: StreamEngine>(
    case: &Case,
    divergence: &Divergence,
    reference: &Side<A>,
    candidate: &Side<B>,
    scratch: &Path,
    compared: Stored,
    budget: Budget,
) -> Result<Shrunk, Error> {
    // The shrinker's own schedule: a comparison after every operation
    // that is not a read where stored records differ, and none of what
    // is stored where they do not.
    let own = if divergence.parts.contains(&Part::Stored) {
        Stored::Every(1)
    } else {
        Stored::Never
    };
    let mut shrinker = Shrinker {
        template: case,
        target: divergence,
        reference,
        candidate,
        scratch,
        stored: compared,
        budget,
        started: Instant::now(),
        runs: 0,
    };
    // The case once more, as the run ran it.
    let mut ops = Stream::of(case);
    let mut found = divergence.clone();
    let reproduced = shrinker.keep_if_it_diverges(ops.clone(), &mut ops, &mut found)?;
    let mut not_at = None;
    if reproduced && own != compared {
        // The shrinker's own cadence, where the divergence shows at it.
        shrinker.stored = own;
        if !shrinker.keep_if_it_diverges(ops.clone(), &mut ops, &mut found)? {
            shrinker.stored = compared;
            not_at = Some(own);
        }
    }
    if reproduced {
        loop {
            shrinker.take_out_operations(&mut ops, &mut found)?;
            // A pass over the batches that takes nothing out leaves the
            // stream the pass over the operations left, from which no
            // operation can be taken.
            if !shrinker.take_out_of_batches(&mut ops, &mut found)? || shrinker.spent() {
                break;
            }
        }
    }
    Ok(Shrunk {
        case: if reproduced {
            ops.case(case)
        } else {
            case.clone()
        },
        divergence: found,
        runs: shrinker.runs,
        took: shrinker.started.elapsed(),
        reproduced,
        stored: shrinker.stored,
        not_at,
        minimal: reproduced && !shrinker.spent(),
    })
}

#[cfg(test)]
mod tests {
    use grovedb::Element;
    use grovedb_version::version::GroveVersion;

    use super::*;
    use crate::{
        diff::{
            engines::{Fault, StandIn},
            pair::testing::{
                added_by_the_last_of, rocksdb, scratch, stand_in, stand_in_with_a_stray_record,
                unhurried,
            },
        },
        golden::record::on_a_deep_stack,
        workload::{BatchOp, PartialBatch, Read, Write},
    };

    fn item(len: usize) -> Element {
        Element::new_item(vec![5; len])
    }

    fn insert(key: u8, element: Element) -> Op {
        Op::Write(Write::Insert {
            path: Vec::new(),
            key: vec![key],
            element,
        })
    }

    fn batch_insert(path: &[u8], key: u8, element: Element) -> BatchOp {
        BatchOp::InsertOrReplace {
            path: path.iter().map(|segment| vec![*segment]).collect(),
            key: vec![key],
            element,
        }
    }

    /// The divergence of `case` on RocksDB against `candidate`, and what
    /// shrinking it comes to.
    fn shrunk<B: StreamEngine>(
        case: &Case,
        candidate: &Side<B>,
        budget: Budget,
    ) -> (Divergence, Shrunk) {
        let reference = rocksdb();
        let scratch = scratch();
        on_a_deep_stack(|| {
            let divergence = run(
                case,
                &reference,
                candidate,
                scratch.path(),
                Stored::AtTheEnd,
                &|| false,
            )
            .expect("the case runs")
            .divergence
            .expect("the engines differ");
            let shrunk = shrink(
                case,
                &divergence,
                &reference,
                candidate,
                scratch.path(),
                Stored::AtTheEnd,
                budget,
            )
            .expect("the case shrinks");
            (divergence, shrunk)
        })
    }

    /// What a case does behind an operation goes where the operation
    /// goes, through every cut of the stream.
    #[test]
    fn what_is_done_behind_an_operation_stays_with_it() {
        let ops: Vec<Op> = (0..6)
            .map(|at| match at % 2 {
                0 => insert(at, item(1)),
                _ => Op::Commit,
            })
            .collect();
        let done = [
            Behind::Nothing,
            Behind::Opened,
            Behind::HandOver,
            Behind::HandedOverAndOpened,
            Behind::Nothing,
            Behind::HandOver,
        ];
        let template = Case::of(7, GroveVersion::latest(), ops.clone()).doing(done.to_vec());
        let stream = Stream::of(&template);
        let paired = |stream: &Stream| -> Vec<(Op, Behind)> {
            let ops = stream.ops.iter().cloned();
            ops.zip(stream.behind.iter().copied()).collect()
        };
        let whole = paired(&stream);
        for start in 0..ops.len() {
            for end in start..=ops.len() {
                let mut left: Vec<(Op, Behind)> = whole.clone();
                left.drain(start..end);
                let shorter = stream.without(start, end);
                assert_eq!(shorter.ops.len(), shorter.behind.len());
                assert_eq!(paired(&shorter), left, "{start} to {end}");
            }
            let mut cut = stream.clone();
            cut.truncate(start);
            assert_eq!(paired(&cut), whole[..start], "cut at {start}");
            let case = cut.case(&template);
            assert_eq!(case.ops, ops[..start]);
            assert_eq!(case.behind, done[..start]);
        }
        // A case that does nothing behind its operations has a stream
        // that does nothing behind them.
        let plain = Case::of(7, GroveVersion::latest(), ops.clone());
        let shorter = Stream::of(&plain).without(1, 3);
        assert!(shorter.behind.is_empty() && shorter.ops.len() == 4);
        assert!(shorter.case(&plain).behind.is_empty());
    }

    /// A stream of 58 operations of which two are needed, the tree and
    /// the batch that writes into it, and of that batch one operation of
    /// three. The other two write what is stored already, so they add no
    /// byte and the batch is charged wrongly with them and without.
    #[test]
    fn a_stream_shrinks_to_the_operations_the_divergence_needs() {
        let needed = [
            insert(200, Element::empty_tree()),
            Op::Batch(vec![batch_insert(&[200], 1, item(300))]),
        ];
        let when_added = added_by_the_last_of(&needed);
        let mut ops: Vec<Op> = (0..30).map(|key| insert(key, item(key as usize))).collect();
        ops.push(insert(200, Element::empty_tree()));
        ops.extend((30..45).map(|key| insert(key, item(key as usize))));
        ops.push(Op::Commit);
        ops.push(Op::Batch(vec![
            batch_insert(&[], 3, item(3)),
            batch_insert(&[200], 1, item(300)),
            batch_insert(&[], 4, item(4)),
        ]));
        ops.extend((45..55).map(|key| insert(key, item(key as usize))));
        let case = Case::of(9, GroveVersion::latest(), ops);

        let candidate = StandIn::side(Fault::AddedByte { when_added });
        let (divergence, shrunk) = shrunk(&case, &candidate, unhurried());
        assert_eq!(
            (divergence.step, &divergence.parts),
            (47, &vec![Part::Cost])
        );
        assert!(shrunk.reproduced && shrunk.minimal);
        assert_eq!(shrunk.case.ops, needed);
        assert_eq!(shrunk.divergence.step, 1);
        assert_eq!(shrunk.divergence.parts, [Part::Cost]);
        assert_eq!(shrunk.case.seed, 9);
        assert!(shrunk.runs < 100, "{} runs", shrunk.runs);
        assert!(shrunk.took > Duration::ZERO);
    }

    #[test]
    fn a_spent_budget_leaves_a_stream_that_still_diverges() {
        let needed = [insert(200, item(300))];
        let when_added = added_by_the_last_of(&needed);
        let mut ops: Vec<Op> = (0..40).map(|key| insert(key, item(key as usize))).collect();
        ops.push(insert(200, item(300)));
        let case = Case::of(0, GroveVersion::latest(), ops);
        let candidate = StandIn::side(Fault::AddedByte { when_added });

        // One run shows the divergence again as the run compared, which
        // was once at the end, one with no comparison of what is stored,
        // which is the shrinker's own for a divergence of a cost, and one
        // takes half the stream out.
        let few_runs = Budget {
            runs: 3,
            ..unhurried()
        };
        let (_, cut) = shrunk(&case, &candidate, few_runs);
        assert!(cut.reproduced && !cut.minimal);
        assert_eq!((cut.runs, cut.case.ops.len()), (3, 21));
        assert_eq!(cut.divergence.step + 1, cut.case.ops.len());
        assert_eq!((cut.stored, cut.not_at), (Stored::Never, None));

        // The runs that show it again are made whatever the budget.
        for nothing in [
            Budget {
                time: Duration::ZERO,
                ..unhurried()
            },
            Budget {
                runs: 0,
                ..unhurried()
            },
        ] {
            let (_, cut) = shrunk(&case, &candidate, nothing);
            assert!(cut.reproduced && !cut.minimal);
            assert_eq!((cut.runs, cut.case.ops.len()), (2, 41));
        }

        let (_, whole) = shrunk(&case, &candidate, unhurried());
        assert!(whole.minimal);
        assert_eq!(whole.case.ops, needed);
    }

    /// Only the tail of the stream goes when what differs is stored and
    /// not returned: the records are compared after every step.
    #[test]
    fn a_divergence_in_what_is_stored_shrinks_to_its_first_step() {
        let ops: Vec<Op> = (0..12).map(|key| insert(key, item(4))).collect();
        let case = Case::of(0, GroveVersion::latest(), ops);
        let (divergence, shrunk) = shrunk(&case, &stand_in_with_a_stray_record(), unhurried());
        assert_eq!(
            (divergence.step, &divergence.parts),
            (11, &vec![Part::Stored])
        );
        assert!(shrunk.reproduced && shrunk.minimal);
        assert_eq!(shrunk.case.ops.len(), 1, "any one operation shows it");
        assert_eq!(shrunk.divergence.parts, [Part::Stored]);
    }

    /// A divergence that does not show a second time is reported as that.
    #[test]
    fn a_divergence_that_does_not_show_again_is_not_shrunk() {
        let case = Case::of(0, GroveVersion::latest(), vec![insert(1, item(4))]);
        let claimed = Divergence {
            step: 0,
            parts: vec![Part::Cost],
            reference: Vec::new(),
            candidate: Vec::new(),
            family: None,
            at_no_operation: false,
        };
        let scratch = scratch();
        let shrunk = on_a_deep_stack(|| {
            shrink(
                &case,
                &claimed,
                &rocksdb(),
                &stand_in(),
                scratch.path(),
                Stored::Every(32),
                unhurried(),
            )
        })
        .expect("the case runs");
        assert!(!shrunk.reproduced && !shrunk.minimal);
        // The one run as the run compared; none at the shrinker's own.
        assert_eq!((shrunk.runs, shrunk.case.ops.len()), (1, 1));
        assert_eq!(shrunk.divergence, claimed);
        assert_eq!((shrunk.stored, shrunk.not_at), (Stored::Every(32), None));
    }

    /// A divergence in what is stored can show as the run that found it
    /// compared and not where what is stored is compared after every
    /// operation that is not a read: comparing more often finds less. The
    /// tree of this case is deleted, and no drop of it is pending: the
    /// first comparison behind the delete looks once more at the keyspace
    /// that the tree had, and no later one does.
    ///
    /// The candidate here writes a record under the prefix of the tree
    /// once the tree is gone, before the operation that follows the
    /// delete. Compared after every second write, the tree is reached
    /// after the second write and its keyspace is looked at again after
    /// the fourth, when the record is there. Compared after every write,
    /// the keyspace is looked at after the delete, before the record is
    /// there, and not again: the case has no divergence. The shrinker
    /// runs the case as the run compared, finds the divergence again,
    /// does not find it at its own cadence, and shrinks as the run
    /// compared: the reads go and the four writes stay. Run again, the
    /// four writes show the divergence compared after every second write
    /// and not compared after every write.
    #[test]
    fn a_divergence_that_shows_only_as_the_run_compared_is_shrunk_as_the_run_compared() {
        use grovedb::engine::Engine;
        use grovedb_path::SubtreePath;
        use grovedb_storage::StorageContext;

        use crate::diff::state::node_under;

        let (tree, first, second) = (200, 1, 2);
        let get = || {
            Op::Read(Read::Get {
                path: Vec::new(),
                key: vec![first],
            })
        };
        let needed = [
            insert(tree, Element::empty_tree()),
            insert(first, item(4)),
            Op::Write(Write::Delete {
                path: Vec::new(),
                key: vec![tree],
            }),
            insert(second, item(5)),
        ];
        let mut ops = Vec::new();
        for op in &needed {
            ops.extend([get(), op.clone()]);
        }
        ops.extend([get(), insert(3, item(6))]);
        let case = Case::of(0, GroveVersion::latest(), ops);
        // RocksDB, with a record written under the prefix of the tree once
        // the tree is gone and the first item stands.
        let candidate = rocksdb().planted_by(move |db, block, _| {
            let version = GroveVersion::latest();
            let stands = |key: u8| {
                let found = node_under(db, block, &[], &[key], version).expect("a read");
                found.is_some()
            };
            if stands(tree) || !stands(first) {
                return;
            }
            let path = [[tree]];
            let segments: Vec<&[u8]> = path.iter().map(|segment| segment.as_slice()).collect();
            let handle = db
                .engine()
                .immediate_subtree(SubtreePath::from(segments.as_slice()), block)
                .unwrap();
            StorageContext::put(&handle, b"stray", b"record", None, None)
                .unwrap()
                .expect("a record");
        });
        let scratch = scratch();
        let on = |case: &Case, stored: Stored| {
            let ran = run(
                case,
                &rocksdb(),
                &candidate,
                scratch.path(),
                stored,
                &|| false,
            );
            ran.expect("the case runs").divergence
        };
        let (divergence, shrunk, again) = on_a_deep_stack(|| {
            assert_eq!(on(&case, Stored::Every(1)), None);
            let divergence = on(&case, Stored::Every(2)).expect("the engines differ");
            let shrunk = shrink(
                &case,
                &divergence,
                &rocksdb(),
                &candidate,
                scratch.path(),
                Stored::Every(2),
                unhurried(),
            )
            .expect("the case shrinks");
            let again = [Stored::Every(2), Stored::Every(1)].map(|stored| on(&shrunk.case, stored));
            (divergence, shrunk, again)
        });
        // The fourth write, after four reads.
        assert_eq!(
            (divergence.step, divergence.parts.as_slice()),
            (7, &[Part::Stored][..])
        );
        assert!(shrunk.reproduced && shrunk.minimal);
        assert_eq!(
            (shrunk.stored, shrunk.not_at),
            (Stored::Every(2), Some(Stored::Every(1)))
        );
        assert_eq!(shrunk.case.ops, needed);
        assert_eq!(shrunk.divergence.parts, [Part::Stored]);
        let [as_the_run_compared, at_its_own] = again;
        let found = as_the_run_compared.expect("the engines differ");
        assert_eq!(
            (found.step, found.parts.as_slice()),
            (3, &[Part::Stored][..])
        );
        assert_eq!(at_its_own, None);
    }

    /// A shorter stream on which the engines differ in another way is not
    /// taken for the divergence: here the candidate panics on one size of
    /// write and is charged wrongly for none, so a stream that only shows
    /// the panic does not show a divergence in a cost.
    #[test]
    fn a_stream_that_differs_in_another_part_is_not_kept() {
        let ops = vec![insert(1, item(4)), insert(200, item(300))];
        let when_added = added_by_the_last_of(&ops);
        let case = Case::of(0, GroveVersion::latest(), ops);
        let claimed = Divergence {
            step: 1,
            parts: vec![Part::Cost],
            reference: Vec::new(),
            candidate: Vec::new(),
            family: None,
            at_no_operation: false,
        };
        let scratch = scratch();
        let shrunk = on_a_deep_stack(|| {
            shrink(
                &case,
                &claimed,
                &rocksdb(),
                &StandIn::side(Fault::Panic { when_added }),
                scratch.path(),
                Stored::Never,
                unhurried(),
            )
        })
        .expect("the case runs");
        assert!(!shrunk.reproduced);
        assert_eq!(shrunk.case.ops.len(), 2);
    }

    /// A batch applied in two segments loses what is not needed from both.
    #[test]
    fn a_batch_in_two_segments_is_shrunk_in_both() {
        let batch = |ops, add_on| {
            Op::PartialBatch(PartialBatch {
                ops,
                add_on,
                pause_height: None,
            })
        };
        let needed = [
            insert(200, Element::empty_tree()),
            batch(vec![batch_insert(&[200], 9, item(300))], Vec::new()),
        ];
        let when_added = added_by_the_last_of(&needed);
        let case = Case::of(
            0,
            GroveVersion::latest(),
            vec![
                insert(1, item(1)),
                insert(2, item(2)),
                insert(200, Element::empty_tree()),
                batch(
                    vec![
                        batch_insert(&[], 1, item(1)),
                        batch_insert(&[200], 9, item(300)),
                    ],
                    vec![batch_insert(&[], 2, item(2))],
                ),
            ],
        );
        let candidate = StandIn::side(Fault::AddedByte { when_added });
        let (divergence, shrunk) = shrunk(&case, &candidate, unhurried());
        assert_eq!(divergence.step, 3);
        assert!(shrunk.minimal);
        assert_eq!(shrunk.case.ops, needed);
    }
}
