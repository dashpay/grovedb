//! Undo scopes around the writes of a stream.
//!
//! No workload opens an undo scope, as Platform's batch processing does
//! around the items of a batch. Whoever applies a stream puts them around
//! what the workloads write, in one of two ways:
//!
//! - [`scoped`], for a stream whose operations may fail, as the
//!   differential fuzzer's may: stretches of writes go into scopes, one
//!   inside another, each rolled back or finished. What the stream writes
//!   after a scope that was rolled back can then be refused, and two
//!   engines have to refuse it alike.
//! - [`rewound_and_made_again`], for a stream every operation of which has
//!   to be taken, as the crash campaign's has: what a scope that is rolled
//!   back held is made again right after the rollback, so the stream
//!   leaves what it left without the scopes, and the blocks it commits
//!   were rewound on their way.

use super::{Op, Rng, TransactionOp};

/// The deepest that the undo scopes of [`scoped`] are nested.
pub const SCOPE_DEPTH: usize = 4;

/// Whether `op` is a write of the block's transaction: what a case opens
/// an undo scope before.
pub fn writes_the_block(op: &Op) -> bool {
    let writes = matches!(
        op,
        Op::Write(_)
            | Op::Batch(_)
            | Op::PartialBatch(_)
            | Op::FlagsBatch(_)
            | Op::FlagsPartialBatch(_)
            | Op::FlagsHandoverBatch(_)
    );
    writes && !op.commits_by_itself()
}

/// Puts stretches of the writes of `ops` into undo scopes, and says how
/// many it opened. `ops` is a stream with no step on an undo scope: one
/// that it holds is passed on as it is, and what is said here is of the
/// scopes that are put in.
///
/// Before a write of the block a scope is opened one time in five, up to
/// [`SCOPE_DEPTH`] inside one another. After a write the innermost open
/// scope is closed one time in three, rolled back or finished by an even
/// draw. After such a rollback, half the time, the last read the block
/// made inside its transaction, if it made one, is made again: what a
/// caller reads by key and by cursor after a rewind.
///
/// A commit refuses an open scope, a savepoint that is asked for inside
/// one poisons the transaction, and a rollback to a savepoint is refused
/// there. So before an operation that ends the transaction, and before a
/// step on its savepoints, every open scope is closed, and the scopes of
/// a case are inside the savepoints its workloads set. One time in forty
/// they are left open instead, and the stream asks for exactly that.
///
/// Before an operation that commits beside the block
/// ([`Op::commits_beside_the_block`]) every open scope is closed, every
/// time. The storage of the RocksDB engine asks of a caller of undo
/// scopes that its transaction be the one writer from its first read to
/// its commit, and with a scope open its transaction can answer a root
/// hash from before a commit beside it (`docs/lignindb/engine.md`, "Undo
/// scopes", "What differs between the engines"). A stream that held
/// a scope open there would compare the engines where the caller breaks
/// that rule. A workload puts such an operation where its own block
/// holds no write, so a scope is open there only where a case put it
/// behind a block that another of its streams left open, or where the
/// stream is damaged ([`commits_beside_an_open_scope`]).
///
/// In the transaction of such an operation no scope is rolled back
/// before it: where the draw says so, the scope is finished. The storage
/// of the RocksDB engine undoes a scope by writes of its transaction,
/// which stay there: "the undone writes and the writes compensating them
/// all remain in it" (`Tx::rollback_undo_scope`). With them its
/// transaction can answer a root hash from before a commit beside it
/// (`docs/lignindb/engine.md`, "Undo scopes", "What differs between the
/// engines"), and a stream that made such a commit there would break
/// the same rule ([`commits_behind_a_rolled_back_scope`]).
pub fn scoped(ops: Vec<Op>, rng: &mut Rng) -> (Vec<Op>, usize) {
    scoped_with(ops, rng, None)
}

/// The places of the operations of `ops` that commit beside the block
/// ([`Op::commits_beside_the_block`]) while an undo scope that the stream
/// opened is open: none, in a stream of [`scoped`] and in one of
/// [`rewound_and_made_again`].
///
/// A scope is open from its open to its close or to the operation that
/// ends its transaction, as the stream states them: a close closes the
/// innermost one.
pub fn commits_beside_an_open_scope(ops: &[Op]) -> Vec<usize> {
    let mut open = 0usize;
    let mut places = Vec::new();
    for (at, op) in ops.iter().enumerate() {
        match op {
            Op::Transaction(TransactionOp::BeginUndoScope) => open += 1,
            Op::Transaction(TransactionOp::FinishUndoScope | TransactionOp::RollbackUndoScope) => {
                open = open.saturating_sub(1)
            }
            op if op.ends_transaction() => open = 0,
            op if op.commits_beside_the_block() && open > 0 => places.push(at),
            _ => {}
        }
    }
    places
}

/// The places of the operations of `ops` that commit beside the block
/// ([`Op::commits_beside_the_block`]) behind an undo scope that the
/// stream rolled back in their transaction: none, in a stream of
/// [`scoped`]. A stream of [`rewound_and_made_again`] is not held to it.
///
/// A scope is rolled back where the stream has a rollback of a scope
/// while one that it opened is open, as [`commits_beside_an_open_scope`]
/// counts the open ones. A transaction reaches up to the operation that
/// ends it.
pub fn commits_behind_a_rolled_back_scope(ops: &[Op]) -> Vec<usize> {
    let (mut open, mut rolled_back) = (0usize, false);
    let mut places = Vec::new();
    for (at, op) in ops.iter().enumerate() {
        match op {
            Op::Transaction(TransactionOp::BeginUndoScope) => open += 1,
            Op::Transaction(TransactionOp::FinishUndoScope) => open = open.saturating_sub(1),
            Op::Transaction(TransactionOp::RollbackUndoScope) => {
                rolled_back |= open > 0;
                open = open.saturating_sub(1);
            }
            op if op.ends_transaction() => (open, rolled_back) = (0, false),
            op if op.commits_beside_the_block() && rolled_back => places.push(at),
            _ => {}
        }
    }
    places
}

/// A rule of [`scoped`] for the operations that commit beside the block.
/// A test takes one out, to see that it is the rule that keeps a stream
/// from what its check finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// Every open scope is closed before such an operation
    /// ([`commits_beside_an_open_scope`]).
    Closed,
    /// No scope is rolled back before such an operation in its
    /// transaction ([`commits_behind_a_rolled_back_scope`]).
    Finished,
}

/// [`scoped`] without the rule `without`, where one is named.
pub(crate) fn scoped_with(ops: Vec<Op>, rng: &mut Rng, without: Option<Rule>) -> (Vec<Op>, usize) {
    // Whether an operation that commits beside the block stands at a
    // place, or behind it in the transaction of that place.
    let mut beside_ahead = vec![false; ops.len() + 1];
    for (at, op) in ops.iter().enumerate().rev() {
        beside_ahead[at] = match op {
            op if op.ends_transaction() => false,
            op if op.commits_beside_the_block() => true,
            _ => beside_ahead[at + 1],
        };
    }
    let finished = |at: usize| without != Some(Rule::Finished) && beside_ahead[at];
    // A close by an even draw. Where it has to be a finish the draw is
    // made all the same: a stream in which no draw is turned is the
    // stream as it was drawn before there was the rule.
    let close = |rng: &mut Rng, finished: bool| {
        let rolled_back = rng.chance(1, 2);
        Op::Transaction(match rolled_back && !finished {
            true => TransactionOp::RollbackUndoScope,
            false => TransactionOp::FinishUndoScope,
        })
    };
    let mut out = Vec::with_capacity(ops.len() + ops.len() / 2);
    let (mut open, mut opened) = (0, 0);
    let mut last_read: Option<Op> = None;
    for (at, op) in ops.into_iter().enumerate() {
        let ends = op.ends_transaction();
        let on_savepoints = matches!(
            op,
            Op::Transaction(TransactionOp::SetSavepoint | TransactionOp::RollbackToSavepoint)
        );
        if (ends || on_savepoints) && open > 0 && rng.chance(39, 40) {
            for _ in 0..open {
                out.push(close(rng, finished(at)));
            }
            open = 0;
        }
        if without != Some(Rule::Closed) && open > 0 && op.commits_beside_the_block() {
            for _ in 0..open {
                out.push(close(rng, finished(at)));
            }
            open = 0;
        }
        let writes = writes_the_block(&op);
        if writes && open < SCOPE_DEPTH && rng.chance(1, 5) {
            out.push(Op::Transaction(TransactionOp::BeginUndoScope));
            open += 1;
            opened += 1;
        }
        if matches!(op, Op::Transaction(TransactionOp::BlockRead(_))) {
            last_read = Some(op.clone());
        }
        out.push(op);
        if ends {
            // Whatever ends the transaction ends its scopes with it.
            open = 0;
            last_read = None;
        }
        if writes && open > 0 && rng.chance(1, 3) {
            let close = close(rng, finished(at + 1));
            let rewound = close == Op::Transaction(TransactionOp::RollbackUndoScope);
            out.push(close);
            open -= 1;
            if let (true, Some(read)) = (rewound && rng.chance(1, 2), &last_read) {
                out.push(read.clone());
            }
        }
    }
    (out, opened)
}

/// The most operations of one scope of [`rewound_and_made_again`].
const STRETCH: usize = 3;

/// Puts stretches of the writes of `ops` into undo scopes and makes again
/// what a scope that is rolled back held, and says how many scopes it
/// rolled back.
///
/// Before a write of the block, one time in six, a scope is opened over
/// that write and up to two operations after it that are writes of the
/// block or reads inside it. Then, by an even draw of three:
///
/// - the scope is rolled back, and the stretch is made again;
/// - the scope is finished;
/// - where the stretch has more than one operation, a second scope is
///   opened after the first of them, rolled back after the last, the
///   operations it held are made again, and the scope around is finished.
///
/// A scope is open over operations of its stretch alone, which are
/// writes of the block and reads inside it: it is closed before the
/// operation after the stretch, so no commit, no rollback and no step on
/// a savepoint or a snapshot meets one that is open. Every operation of
/// the stream is applied last with every write before it in place: a
/// stream that applies without a failure still does.
pub fn rewound_and_made_again(ops: Vec<Op>, rng: &mut Rng) -> (Vec<Op>, usize) {
    let step = Op::Transaction;
    let held = |op: &Op| {
        writes_the_block(op) || matches!(op, Op::Transaction(TransactionOp::BlockRead(_)))
    };
    let mut out = Vec::with_capacity(ops.len() + ops.len() / 3);
    let mut rewound = 0;
    let mut at = 0;
    while at < ops.len() {
        if !writes_the_block(&ops[at]) || !rng.chance(1, 6) {
            out.push(ops[at].clone());
            at += 1;
            continue;
        }
        let most = rng.between(1, STRETCH as u64) as usize;
        let len = (ops[at..].iter().take(most))
            .take_while(|op| held(op))
            .count();
        let stretch = &ops[at..at + len];
        out.push(step(TransactionOp::BeginUndoScope));
        match rng.below(3) {
            0 => {
                out.extend_from_slice(stretch);
                out.push(step(TransactionOp::RollbackUndoScope));
                out.extend_from_slice(stretch);
                rewound += 1;
            }
            2 if len > 1 => {
                out.push(stretch[0].clone());
                out.push(step(TransactionOp::BeginUndoScope));
                out.extend_from_slice(&stretch[1..]);
                out.push(step(TransactionOp::RollbackUndoScope));
                out.extend_from_slice(&stretch[1..]);
                out.push(step(TransactionOp::FinishUndoScope));
                rewound += 1;
            }
            _ => {
                out.extend_from_slice(stretch);
                out.push(step(TransactionOp::FinishUndoScope));
            }
        }
        at += len;
    }
    (out, rewound)
}

#[cfg(test)]
mod tests {
    use grovedb::Element;

    use std::collections::BTreeSet;

    use super::*;
    use crate::workload::{HandoverBatch, PartialBatch, Path, Read, Write};

    const SCOPES: u64 = 0x7363_6f70_6573;

    fn insert(path: Path) -> Op {
        Op::Write(Write::Insert {
            path,
            key: b"key".to_vec(),
            element: Element::new_item(vec![1]),
        })
    }

    /// A stream of inserts into one tree, with a savepoint, a rollback to
    /// it, a read inside the block and a commit among them, as a workload
    /// puts them.
    fn blocks() -> Vec<Op> {
        let step = |step| Op::Transaction(step);
        let mut ops = Vec::new();
        for block in 0..60 {
            for at in 0..40 {
                match at {
                    7 | 23 => ops.push(step(TransactionOp::SetSavepoint)),
                    31 => ops.push(step(TransactionOp::RollbackToSavepoint)),
                    12 | 35 => ops.push(step(TransactionOp::BlockRead(Read::GetAux {
                        key: vec![block, at],
                    }))),
                    _ => ops.push(insert(vec![vec![block], vec![at]])),
                }
            }
            ops.push(match block % 7 {
                3 => step(TransactionOp::Rollback),
                5 => step(TransactionOp::Abandon),
                _ => Op::Commit,
            });
        }
        ops
    }

    /// What [`scoped`] makes of a stream, over many draws: the operations
    /// of the stream in their order, with scopes opened before writes and
    /// closed after them, never deeper than [`SCOPE_DEPTH`], and closed
    /// before nearly everything that ends the transaction or is a step on
    /// its savepoints. Each kind of close is drawn, a read is made again
    /// after a rollback, and some scope is left open where the stream
    /// asks for what an engine refuses.
    #[test]
    fn undo_scopes_are_put_around_the_writes_of_a_stream() {
        let plain = blocks();
        let is_scope_step = |op: &Op| {
            matches!(
                op,
                Op::Transaction(
                    TransactionOp::BeginUndoScope
                        | TransactionOp::FinishUndoScope
                        | TransactionOp::RollbackUndoScope
                )
            )
        };
        let needs_closed = |op: &Op| {
            op.ends_transaction()
                || matches!(
                    op,
                    Op::Transaction(
                        TransactionOp::SetSavepoint | TransactionOp::RollbackToSavepoint
                    )
                )
        };
        let (mut finished, mut rewound, mut left_open, mut met_closed, mut read_again) =
            (0, 0, 0, 0, 0);
        for seed in 0..20 {
            let (ops, opened) = scoped(plain.clone(), &mut Rng::derive(seed, SCOPES, 1));
            let begun = |op: &&Op| **op == Op::Transaction(TransactionOp::BeginUndoScope);
            assert_eq!(ops.iter().filter(begun).count(), opened);
            assert!(opened > 100, "seed {seed}: {opened} scopes");
            // The stream is there, in its order.
            let mut rest = ops.iter();
            for op in &plain {
                assert!(rest.any(|kept| kept == op), "seed {seed}: {op:?} is gone");
            }
            let reads = |ops: &[Op]| {
                let read = |op: &&Op| matches!(op, Op::Transaction(TransactionOp::BlockRead(_)));
                ops.iter().filter(read).count()
            };
            read_again += reads(&ops) - reads(&plain);
            let added = ops.len() - plain.len();
            let steps = ops.iter().filter(|op| is_scope_step(op)).count();
            assert_eq!(added, steps + reads(&ops) - reads(&plain), "seed {seed}");

            let mut open = 0usize;
            for (at, op) in ops.iter().enumerate() {
                match op {
                    Op::Transaction(TransactionOp::BeginUndoScope) => {
                        open += 1;
                        assert!(open <= SCOPE_DEPTH, "seed {seed}, operation {at}");
                        assert!(
                            writes_the_block(&ops[at + 1]),
                            "seed {seed}, operation {at}"
                        );
                    }
                    Op::Transaction(
                        close @ (TransactionOp::FinishUndoScope | TransactionOp::RollbackUndoScope),
                    ) => {
                        assert!(open > 0, "seed {seed}: a close with no scope at {at}");
                        open -= 1;
                        match close {
                            TransactionOp::FinishUndoScope => finished += 1,
                            _ => rewound += 1,
                        }
                    }
                    op if needs_closed(op) => {
                        match open {
                            0 => met_closed += 1,
                            _ => left_open += 1,
                        }
                        if op.ends_transaction() {
                            open = 0;
                        }
                    }
                    _ => {}
                }
            }
        }
        assert!(finished > 1_000 && rewound > 1_000, "{finished} {rewound}");
        assert!(read_again > 100, "{read_again}");
        assert!(left_open > 0, "no scope was left open");
        assert!(met_closed > 20 * left_open, "{met_closed} {left_open}");
    }

    /// [`blocks`] as a damaged stream has them: with a conversion in a
    /// transaction of its own, and a flush of the pending drops, behind
    /// writes of a block, where a scope can be open.
    fn blocks_with_commits_beside() -> Vec<Op> {
        let mut ops = Vec::new();
        for (at, op) in blocks().into_iter().enumerate() {
            ops.push(op);
            match at % 11 {
                4 => ops.push(Op::Write(Write::ConvertToBigSumTree {
                    path: vec![vec![1]],
                    key: b"sums".to_vec(),
                    own_transaction: true,
                })),
                9 => ops.push(Op::FlushPendingDrops),
                _ => {}
            }
        }
        ops
    }

    /// Which operations commit beside the block: the conversion in a
    /// transaction of its own and the flush of the pending drops, and no
    /// other kind of operation, no step on the transaction and no write
    /// of the block. The conversion alone is a write that GroveDB commits
    /// by itself.
    #[test]
    fn two_operations_commit_beside_the_block() {
        let convert = |own_transaction| {
            Op::Write(Write::ConvertToBigSumTree {
                path: vec![vec![1]],
                key: b"sums".to_vec(),
                own_transaction,
            })
        };
        let step = Op::Transaction;
        let beside = [convert(true), Op::FlushPendingDrops];
        let read = || Read::GetAux { key: vec![1] };
        let partial = || PartialBatch {
            ops: Vec::new(),
            add_on: Vec::new(),
            pause_height: None,
        };
        let inside = [
            convert(false),
            insert(vec![vec![1]]),
            Op::Batch(Vec::new()),
            Op::PartialBatch(partial()),
            Op::FlagsBatch(Vec::new()),
            Op::FlagsPartialBatch(partial()),
            Op::FlagsHandoverBatch(HandoverBatch {
                ops: Vec::new(),
                full_handover_owners: BTreeSet::new(),
            }),
            Op::Commit,
            Op::Read(read()),
            step(TransactionOp::Rollback),
            step(TransactionOp::Abandon),
            step(TransactionOp::SetSavepoint),
            step(TransactionOp::RollbackToSavepoint),
            step(TransactionOp::OpenSnapshot),
            step(TransactionOp::CloseSnapshot),
            step(TransactionOp::SnapshotRead(read())),
            step(TransactionOp::BlockRead(read())),
            step(TransactionOp::BeginUndoScope),
            step(TransactionOp::FinishUndoScope),
            step(TransactionOp::RollbackUndoScope),
        ];
        for op in &beside {
            assert!(op.commits_beside_the_block(), "{op:?}");
            assert!(!writes_the_block(op), "{op:?}");
        }
        for op in &inside {
            assert!(!op.commits_beside_the_block(), "{op:?}");
            assert!(!op.commits_by_itself(), "{op:?}");
        }
        assert!(convert(true).commits_by_itself());
        assert!(!Op::FlushPendingDrops.commits_by_itself());
    }

    /// What [`commits_beside_an_open_scope`] finds: an operation that
    /// commits beside the block behind an open of a scope with no close
    /// and no end of the transaction between, and no other.
    #[test]
    fn a_commit_beside_an_open_scope_is_found_where_it_stands() {
        let step = Op::Transaction;
        let (begin, finish, rewind) = (
            step(TransactionOp::BeginUndoScope),
            step(TransactionOp::FinishUndoScope),
            step(TransactionOp::RollbackUndoScope),
        );
        let write = insert(vec![vec![1]]);
        let convert = Op::Write(Write::ConvertToBigSumTree {
            path: vec![vec![1]],
            key: b"sums".to_vec(),
            own_transaction: true,
        });
        let flush = Op::FlushPendingDrops;
        let found = |ops: &[&Op]| {
            let ops: Vec<Op> = ops.iter().map(|op| (*op).clone()).collect();
            commits_beside_an_open_scope(&ops)
        };
        assert_eq!(found(&[&begin, &write, &convert]), [2]);
        assert_eq!(found(&[&begin, &flush, &write, &flush]), [1, 3]);
        assert_eq!(found(&[&begin, &begin, &write, &rewind, &convert]), [4]);
        let none: [usize; 0] = [];
        assert_eq!(found(&[&write, &convert, &flush]), none);
        assert_eq!(found(&[&begin, &write, &finish, &convert]), none);
        assert_eq!(found(&[&begin, &write, &rewind, &flush]), none);
        assert_eq!(found(&[&begin, &write, &Op::Commit, &convert]), none);
        assert_eq!(
            found(&[&begin, &write, &step(TransactionOp::Abandon), &flush]),
            none
        );
        // A conversion in the block's transaction is a write of the block.
        let inside = Op::Write(Write::ConvertToBigSumTree {
            path: vec![vec![1]],
            key: b"sums".to_vec(),
            own_transaction: false,
        });
        assert_eq!(found(&[&begin, &inside, &write]), none);
    }

    /// No stream of [`scoped`] holds a scope open across an operation
    /// that commits beside the block, and the stream is there in its
    /// order. The rule that closes the scopes is what keeps it so: the
    /// same draws without it leave scopes open before hundreds of such
    /// operations. Right before such an operation stand as many closes
    /// as scopes were open, and hundreds of times that is two or more,
    /// of scopes one inside another. A stream of
    /// [`rewound_and_made_again`] has none either:
    /// its scopes are open over writes of the block and reads inside it
    /// alone.
    #[test]
    fn no_scope_is_open_where_an_operation_commits_beside_the_block() {
        let plain = blocks_with_commits_beside();
        let beside = |ops: &[Op]| {
            let commits = |op: &&Op| op.commits_beside_the_block();
            ops.iter().filter(commits).count()
        };
        assert!(beside(&plain) > 400, "{}", beside(&plain));
        let none: [usize; 0] = [];
        let is_close = |op: &Op| {
            matches!(
                op,
                Op::Transaction(TransactionOp::FinishUndoScope | TransactionOp::RollbackUndoScope)
            )
        };
        let (mut left_open, mut closed_for_it, mut nested) = (0, 0, 0);
        for seed in 0..20 {
            let (ops, opened) = scoped(plain.clone(), &mut Rng::derive(seed, SCOPES, 3));
            assert_eq!(commits_beside_an_open_scope(&ops), none, "seed {seed}");
            // How many scopes are open before each operation, and the
            // closes that stand right before one that commits beside the
            // block: as many as scopes were open before the first of them.
            let mut depths = Vec::with_capacity(ops.len());
            let mut open = 0usize;
            for op in &ops {
                depths.push(open);
                match op {
                    Op::Transaction(TransactionOp::BeginUndoScope) => open += 1,
                    op if is_close(op) => open = open.saturating_sub(1),
                    op if op.ends_transaction() => open = 0,
                    _ => {}
                }
            }
            for (at, op) in ops.iter().enumerate() {
                if op.commits_beside_the_block() {
                    let closes = ops[..at].iter().rev().take_while(|op| is_close(op));
                    let closes = closes.count();
                    assert_eq!(depths[at - closes], closes, "seed {seed}, operation {at}");
                    nested += usize::from(closes > 1);
                }
            }
            assert!(opened > 100, "seed {seed}: {opened} scopes");
            assert_eq!(beside(&ops), beside(&plain), "seed {seed}");
            let mut rest = ops.iter();
            for op in &plain {
                assert!(rest.any(|kept| kept == op), "seed {seed}: {op:?} is gone");
            }

            // The same draws with the rule taken out.
            let mut rng = Rng::derive(seed, SCOPES, 3);
            let (without, _) = scoped_with(plain.clone(), &mut rng, Some(Rule::Closed));
            let found = commits_beside_an_open_scope(&without);
            assert!(
                found.len() > 20,
                "seed {seed}: {} scopes left open are found",
                found.len()
            );
            left_open += found.len();
            closed_for_it += usize::from(ops != without);

            let mut rng = Rng::derive(seed, SCOPES, 4);
            let (made_again, _) = rewound_and_made_again(plain.clone(), &mut rng);
            assert_eq!(
                commits_beside_an_open_scope(&made_again),
                none,
                "seed {seed}"
            );
        }
        assert!(left_open > 1_000, "{left_open}");
        assert_eq!(closed_for_it, 20);
        assert!(nested > 100, "{nested}");
    }

    /// What [`commits_behind_a_rolled_back_scope`] finds: an operation
    /// that commits beside the block behind a rollback of a scope that
    /// was open, with no end of the transaction between, and no other.
    #[test]
    fn a_commit_behind_a_rolled_back_scope_is_found_where_it_stands() {
        let step = Op::Transaction;
        let (begin, finish, rewind) = (
            step(TransactionOp::BeginUndoScope),
            step(TransactionOp::FinishUndoScope),
            step(TransactionOp::RollbackUndoScope),
        );
        let write = insert(vec![vec![1]]);
        let convert = Op::Write(Write::ConvertToBigSumTree {
            path: vec![vec![1]],
            key: b"sums".to_vec(),
            own_transaction: true,
        });
        let flush = Op::FlushPendingDrops;
        let found = |ops: &[&Op]| {
            let ops: Vec<Op> = ops.iter().map(|op| (*op).clone()).collect();
            commits_behind_a_rolled_back_scope(&ops)
        };
        assert_eq!(found(&[&begin, &write, &rewind, &convert]), [3]);
        assert_eq!(
            found(&[&begin, &write, &rewind, &write, &flush, &convert]),
            [4, 5]
        );
        // The scope inside another is rolled back and the one around it
        // finished.
        assert_eq!(
            found(&[&begin, &begin, &write, &rewind, &finish, &convert]),
            [5]
        );
        let none: [usize; 0] = [];
        assert_eq!(found(&[&write, &convert, &flush]), none);
        assert_eq!(found(&[&begin, &write, &finish, &convert]), none);
        // A rollback with no scope open rolls nothing back.
        assert_eq!(found(&[&write, &rewind, &convert]), none);
        // The scope was rolled back in another transaction.
        assert_eq!(
            found(&[&begin, &write, &rewind, &Op::Commit, &convert]),
            none
        );
        assert_eq!(
            found(&[
                &begin,
                &write,
                &rewind,
                &step(TransactionOp::Rollback),
                &flush
            ]),
            none
        );
        // It is rolled back behind the operation.
        assert_eq!(found(&[&convert, &begin, &write, &rewind]), none);
        // A scope that is open there is of the other check.
        assert_eq!(found(&[&begin, &write, &convert]), none);
    }

    /// No stream of [`scoped`] rolls a scope back before an operation
    /// that commits beside the block, in the transaction of that
    /// operation, and it still rolls scopes back elsewhere. The rule is
    /// what keeps it so: the same draws without it have a rolled back
    /// scope before hundreds of such operations, and the two streams are
    /// one up to a rollback of the second that the first finishes. With
    /// that rule taken out the other holds: no scope is open at such an
    /// operation.
    #[test]
    fn no_scope_is_rolled_back_before_an_operation_that_commits_beside_the_block() {
        let plain = blocks_with_commits_beside();
        let none: [usize; 0] = [];
        let (rewind, finish) = (
            Op::Transaction(TransactionOp::RollbackUndoScope),
            Op::Transaction(TransactionOp::FinishUndoScope),
        );
        let (mut behind_a_rollback, mut rolled_back) = (0, 0);
        for seed in 0..20 {
            let (ops, _) = scoped(plain.clone(), &mut Rng::derive(seed, SCOPES, 5));
            assert_eq!(
                commits_behind_a_rolled_back_scope(&ops),
                none,
                "seed {seed}"
            );
            assert_eq!(commits_beside_an_open_scope(&ops), none, "seed {seed}");
            rolled_back += ops.iter().filter(|op| **op == rewind).count();

            // The same draws with the rule taken out.
            let mut rng = Rng::derive(seed, SCOPES, 5);
            let (without, _) = scoped_with(plain.clone(), &mut rng, Some(Rule::Finished));
            let found = commits_behind_a_rolled_back_scope(&without);
            assert!(
                found.len() > 100,
                "seed {seed}: {} operations behind a rolled back scope are found",
                found.len()
            );
            behind_a_rollback += found.len();
            assert_eq!(commits_beside_an_open_scope(&without), none, "seed {seed}");
            let part = (ops.iter().zip(&without))
                .position(|(with, without)| with != without)
                .expect("the rule turns a draw");
            assert_eq!(
                (&without[part], &ops[part]),
                (&rewind, &finish),
                "seed {seed}"
            );
            assert!(part < found[0], "seed {seed}: {part} {}", found[0]);
        }
        assert!(behind_a_rollback > 4_000, "{behind_a_rollback}");
        assert!(rolled_back > 100, "{rolled_back}");
    }

    /// A scope is closed at three places: after a write, before a step on
    /// savepoints, and before an operation that commits beside the block.
    /// At each of them the same draws with the rule taken out roll a scope
    /// back before such an operation, and with the rule no scope is
    /// rolled back. The stream is one transaction with a read between
    /// each write and the step behind it, so that a close right behind a
    /// write is the close after that write.
    #[test]
    fn a_rollback_is_turned_at_each_place_a_scope_is_closed() {
        let step = Op::Transaction;
        let read = |key: u8| step(TransactionOp::BlockRead(Read::GetAux { key: vec![key] }));
        let (rewind, finish) = (
            step(TransactionOp::RollbackUndoScope),
            step(TransactionOp::FinishUndoScope),
        );
        let (savepoint, flush) = (step(TransactionOp::SetSavepoint), Op::FlushPendingDrops);
        let plain = vec![
            insert(vec![vec![1]]),
            read(1),
            savepoint.clone(),
            insert(vec![vec![2]]),
            read(2),
            flush.clone(),
        ];
        let (mut after_a_write, mut before_the_savepoint, mut before_the_flush) = (0, 0, 0);
        for seed in 0..400 {
            let (ops, _) = scoped(plain.clone(), &mut Rng::derive(seed, SCOPES, 6));
            assert!(!ops.contains(&rewind), "seed {seed}: {ops:?}");

            let mut rng = Rng::derive(seed, SCOPES, 6);
            let (without, _) = scoped_with(plain.clone(), &mut rng, Some(Rule::Finished));
            for (at, op) in without.iter().enumerate() {
                if *op != rewind {
                    continue;
                }
                // The operation behind the closes that this one is among.
                let behind = (without[at..].iter()).find(|op| **op != rewind && **op != finish);
                if writes_the_block(&without[at - 1]) {
                    after_a_write += 1;
                } else if behind == Some(&savepoint) {
                    before_the_savepoint += 1;
                } else if behind == Some(&flush) {
                    before_the_flush += 1;
                } else {
                    panic!("seed {seed}: the rollback at {at} of {without:?}");
                }
            }
        }
        assert!(
            after_a_write > 5 && before_the_savepoint > 5 && before_the_flush > 5,
            "{after_a_write} {before_the_savepoint} {before_the_flush}"
        );
    }

    /// A stream with no operation that commits beside the block is made
    /// as it was before there were rules for such an operation: neither
    /// rule draws or turns anything there.
    #[test]
    fn a_stream_with_no_commit_beside_the_block_is_made_as_before() {
        let plain = blocks();
        for seed in 0..20 {
            let with = scoped(plain.clone(), &mut Rng::derive(seed, SCOPES, 1));
            for rule in [Rule::Closed, Rule::Finished] {
                let mut rng = Rng::derive(seed, SCOPES, 1);
                let without = scoped_with(plain.clone(), &mut rng, Some(rule));
                assert_eq!(with, without, "seed {seed}, without {rule:?}");
            }
        }
    }

    /// What [`rewound_and_made_again`] makes of a stream: with the
    /// operations of every scope that is rolled back taken out, and the
    /// steps on the scopes, it is the stream. Every scope is closed
    /// before an operation that is no write of the block and no read
    /// inside it, and each of the three shapes is drawn.
    #[test]
    fn what_a_rolled_back_scope_held_is_made_again() {
        let plain = blocks();
        let (mut rolled_back, mut finished, mut nested) = (0, 0, 0);
        for seed in 0..20 {
            let mut rng = Rng::derive(seed, SCOPES, 2);
            let (ops, rewound) = rewound_and_made_again(plain.clone(), &mut rng);
            // The stream as an engine is left with it: a scope that is
            // rolled back takes out what came after its open.
            let mut left: Vec<Op> = Vec::new();
            let mut opened: Vec<usize> = Vec::new();
            let mut rewinds = 0;
            for op in &ops {
                match op {
                    Op::Transaction(TransactionOp::BeginUndoScope) => {
                        nested += usize::from(!opened.is_empty());
                        opened.push(left.len());
                    }
                    Op::Transaction(TransactionOp::FinishUndoScope) => {
                        opened.pop().expect("a scope is open");
                        finished += 1;
                    }
                    Op::Transaction(TransactionOp::RollbackUndoScope) => {
                        left.truncate(opened.pop().expect("a scope is open"));
                        rewinds += 1;
                    }
                    op => {
                        let inside = writes_the_block(op)
                            || matches!(op, Op::Transaction(TransactionOp::BlockRead(_)));
                        assert!(
                            inside || opened.is_empty(),
                            "seed {seed}: {op:?} in a scope"
                        );
                        assert!(opened.len() <= 2, "seed {seed}");
                        left.push(op.clone());
                    }
                }
            }
            assert!(opened.is_empty(), "seed {seed}: a scope is left open");
            assert_eq!(left, plain, "seed {seed}");
            assert_eq!(rewinds, rewound, "seed {seed}");
            assert!(
                rewound > 50,
                "seed {seed}: {rewound} scopes were rolled back"
            );
            rolled_back += rewound;
        }
        assert!(
            finished > rolled_back / 2 && nested > 100,
            "{finished} {nested}"
        );
    }
}
