//! Savepoints: undo marks over the write set of a write transaction
//! (`transactions.md` WT8, SC8).
//!
//! A savepoint is a [`Mark`]: the place of the write set
//! at the moment it was set. A transaction keeps its savepoints in a stack,
//! and three calls of [`WriteTxn`] work on the newest one:
//!
//! | Call | Does |
//! | --- | --- |
//! | [`WriteTxn::set_savepoint`] | puts a savepoint on the stack |
//! | [`WriteTxn::rollback_to_savepoint`] | takes out every write made after the newest savepoint, and removes that savepoint |
//! | [`WriteTxn::pop_savepoint`] | removes the newest savepoint and undoes nothing: the writes after it belong to the savepoint below it |
//!
//! [`WriteTxn::savepoints`] says how many are set.
//!
//! An undo scope is the same mark on a second stack, with the rules of the
//! undo scopes of the RocksDB engine ([Undo scopes](#undo-scopes)).
//!
//! No example runs here, for the reason [`crate::txn`] gives: a write
//! transaction is begun where the database is opened (TXN-07). The tests
//! are in `txn/tests/savepoints.rs`, on the store of the transaction's own
//! tests.
//!
//! # What a rollback to a savepoint restores
//!
//! **The write set is cut back to the savepoint, and nothing else is kept.**
//! The private frames of a transaction are derived from its write set
//! (WT3), so the rollback gives them up and the next operation makes them
//! again from the writes that are left. Nothing is undone page by page, and
//! so nothing can be left over: the values, the shape of every Merk, the
//! page each cell is in, which hashes are stale and the entries of the
//! subtree directory are all what the remaining writes make them.
//!
//! - **The root hash of every Merk is the one it had at the savepoint**,
//!   while no commit landed outside the transaction since: the nodes, their
//!   hashes and their links are the same records. The acceptance tests read
//!   it from the transaction before the savepoint and after the rollback,
//!   and prove it against every node below the root both times.
//! - **A subtree is what it was at the savepoint.** One that was dropped
//!   after it is there again, with every Merk below it and the flat
//!   records beside them (CV9); one that was cleared has its nodes; one
//!   that was entered is entered no more, and a write to it is refused. An
//!   enter writes no record, but it is a part of its operation in the
//!   write set and is cut with it.
//! - **The hashes that were stale at the savepoint are stale, and no
//!   other.** No copy of the marks is kept at a savepoint: a node the
//!   remaining writes left stale is marked when its frame is made again,
//!   and the commit makes its hashes (CM3 step 5).
//! - **What the transaction has not written is read as it is now, not as it
//!   was at the savepoint** (WT8, case A4b). A key that was first written
//!   after the savepoint is written by the transaction no more, and a read
//!   of it gives the latest committed record, including one a commit made
//!   outside the transaction in between.
//! - **The conflict rule sees what is left** (CF4, GM6). A write that the
//!   rollback took out is in no overlap set, so a transaction whose only
//!   overlapped writes came after the savepoint commits again (cases A4,
//!   B6). A write from before the savepoint keeps its first-write version
//!   (cases A5, A16, B7).
//! - **The page ids the rolled-back writes took go back at once** (ID1).
//!   They are given up with the frames, before the call returns. The frames
//!   that are made again take ids of their own.
//! - **Every node handle read through the transaction ends** (PN8): the
//!   rollback takes a new lease, because a frame that is made again and
//!   changed again would repeat its count of departures. A handle from
//!   before is not followed, and its node is found by its key. That holds
//!   for a handle read before the savepoint as well, and for the handles a
//!   drop or a clear ended: the rollback across it gives the nodes back,
//!   not the handles.
//!
//! All of this is for a savepoint that a write was made after. With none,
//! the rollback removes the savepoint and nothing else: the frames stay,
//! and so do the handles (choice 2).
//!
//! # Scopes, commit and rollback
//!
//! - **A savepoint is set, taken or popped only while no scope is open**
//!   (SC8): each of the three calls is refused at once with
//!   [`SavepointError::ScopesOpen`] and changes nothing. A scope that is
//!   rolled back takes out its own writes only, which all came after every
//!   savepoint, so the stack is what it was when the scope was opened.
//! - **A rollback of the whole transaction removes its savepoints** (WT9),
//!   with everything else it holds.
//! - **A commit ignores them** (WT8). Savepoints that are still set do not
//!   hold a commit back, and a transaction that its commit has ended has
//!   none. Dropping a transaction is a rollback.
//!
//! # Undo scopes
//!
//! An undo scope is a group of writes that its caller keeps or takes out
//! as one. It is a [`Mark`] as a savepoint is, on a stack of its own, and
//! five calls work on that stack:
//!
//! | Call | Does |
//! | --- | --- |
//! | [`WriteTxn::begin_undo_scope`] | opens a scope: the place after the transaction's last write goes on the stack |
//! | [`WriteTxn::finish_undo_scope`] | closes the innermost scope and undoes nothing: its writes belong to the scope around it, or to none |
//! | [`WriteTxn::rollback_undo_scope`] | closes the innermost scope and takes out every write made since it was opened |
//! | [`WriteTxn::undo_scope_depth`] | how many are open |
//! | [`WriteTxn::is_poisoned`] | whether the transaction is poisoned |
//!
//! **A rollback of a scope is a rollback to its mark**, the one a
//! rollback to a savepoint makes, and everything said above of what that
//! restores holds of it. The engine keeps no copy of the values a scope
//! replaced and writes nothing to undo one: the writes after the mark
//! leave the write set, and so they leave the reads, the conflict rule and
//! the commit. Nothing of the rollback can fail half way.
//!
//! **What it costs follows the writes that are left, not those of the
//! scope.** The rollback itself drops the entries after the mark. Where
//! it took one out, the transaction gives up its private frames, and the
//! next operation lays out every write that is still in the write set
//! ([`TxnStats::rebuilds`](crate::txn::TxnStats::rebuilds)). So a scope
//! that is rolled back late in a long transaction costs a layout of the
//! whole transaction, and a caller that rolls back often pays that each
//! time. A scope that is finished, and one that is rolled back with no
//! write in it, cost nothing of the kind.
//!
//! The rules are those of the undo scopes of the RocksDB engine
//! (`grovedb_storage::rocksdb_storage::Tx`), which a caller of GroveDB
//! meets on either engine:
//!
//! - **Scopes nest, and closing is positional.** A close acts on the
//!   innermost scope, whoever opened it. A caller that has to know that it
//!   closed its own compares the depth before its open with the depth
//!   after its close.
//! - **A close with no scope open is refused**
//!   ([`SavepointError::NoUndoScope`]) and changes nothing: the
//!   transaction is not poisoned by it.
//! - **A commit is refused while a scope is open**, as the transaction's
//!   commit ([`TxnError::Undo`](crate::txn::TxnError::Undo) from the seal
//!   of the transaction, which the commit reports as refused), and the
//!   transaction is as it was. A caller that ends a transaction with its
//!   commit however that ends, as GroveDB does, loses the writes.
//! - **A rollback to a savepoint and a pop are refused while a scope is
//!   open** ([`SavepointError::UndoScopeOpen`]), and no savepoint leaves
//!   the stack.
//! - **A savepoint that is asked for inside a scope poisons the
//!   transaction.** None is set, and the call says so
//!   ([`SavepointError::Poisoned`]).
//! - **A poisoned transaction is read and no more.** No write scope is
//!   opened on it ([`WriteTxn::scope`]), and every write of a transaction
//!   goes through one, so nothing is written. The calls on its savepoints
//!   and its undo scopes are refused, and so is its commit. Only a
//!   rollback of the whole transaction clears the poison, with every scope
//!   and every savepoint.
//! - **A savepoint that was set before a scope is rolled back to once the
//!   scope is closed.** While a scope is open no savepoint is set, taken
//!   or popped, so every savepoint on the stack is from before every open
//!   scope, and the mark of each is a place of the write set for as long
//!   as it is on its stack.
//!
//! An undo scope is not a write scope ([`crate::scope`]): it claims
//! nothing and no thread writes through it. Like the calls on the
//! savepoints, the three calls that open or close one are refused while a
//! write scope is open ([`SavepointError::ScopesOpen`]), with nothing
//! changed and nothing poisoned.
//!
//! # Threads
//!
//! Each call holds the transaction's own lock (LT7 level 2) for its length,
//! as every other call of the transaction does. The check for an open
//! scope, the mark and the change of the stack are one step: no scope can
//! open, and no write can land, between them.
//!
//! # Choices made here that the plan left open
//!
//! 1. **A pop is refused while a scope is open**, like the other two calls.
//!    SC8 names setting and rolling back; a pop undoes nothing and could be
//!    allowed. It is refused so that one rule covers the stack: nobody
//!    changes it beside an open scope.
//! 2. **A rollback to a savepoint that no write was made after changes
//!    nothing but the stack.** The frames stay, and so do the node handles:
//!    no frame is put back, which is what a new lease is for.
//! 3. **A commit that ends the transaction removes its savepoints**,
//!    whatever its outcome: published, a conflict, or nothing to commit. A
//!    commit that fails with an error leaves the transaction as it was,
//!    its savepoints included: a scope is open, the write set cannot be
//!    laid out, or a page was not read.
//! 4. **Savepoints have no names.** A rollback goes to the newest one, as
//!    on RocksDB, which is all Platform uses
//!    (`platform-requirements.md` P-12).
//! 5. **Their number is not bounded.** A savepoint costs one
//!    [`Mark`] in the transaction's memory, and Platform
//!    leaves one on the stack for every state transition of a block.
//! 6. **The errors are a type of their own** ([`SavepointError`]), not
//!    variants of [`TxnError`](crate::txn::TxnError): the calls on
//!    savepoints and on undo scopes read no page and can fail in the ways
//!    it names only.
//!
//! # What is not here
//!
//! - **Pending marks** (SC9). They are the scopes' ([`crate::scope`]), and
//!   a [`Mark`] remembers how many changes the
//!   transaction's marks had taken: a rollback to a savepoint takes back
//!   every change that a scope merged after it (WT8). No element is marked
//!   on existing GroveVersions: the marks are set with stop points
//!   (GROVE-11).
//! - **Memory that a rollback gives back late.** The transaction's own
//!   copies of committed values (WT3), which it makes when a commit outside
//!   it meets one of its writes, are kept apart from the writes and go when
//!   the write set is empty. A copy that was made for a write a rollback
//!   then took out stays until then. That is the write set's rule
//!   ([`crate::txn`]), and it costs memory, never a wrong read.

use std::{error::Error, fmt};

use crate::txn::{Held, Mark, WriteTxn};

/// Why a call on the savepoints or the undo scopes of a write transaction
/// was refused. The transaction is what it was before the call, with one
/// exception: [`Self::Poisoned`] from [`WriteTxn::set_savepoint`] is of a
/// call that poisoned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavepointError {
    /// A scope of the transaction is open (`transactions.md` SC8).
    ScopesOpen,
    /// The transaction has no savepoint to roll back to or to pop (WT8,
    /// case A17).
    NoSavepoint,
    /// An undo scope of the transaction is open: no savepoint is rolled
    /// back to or popped, and the transaction is not committed.
    UndoScopeOpen,
    /// The transaction has no undo scope to finish or to roll back.
    NoUndoScope,
    /// The transaction is poisoned: a savepoint was asked for inside an
    /// undo scope, by this call or by one before it. It is read and no
    /// more until it is rolled back as a whole.
    Poisoned,
}

impl fmt::Display for SavepointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ScopesOpen => "a scope of the transaction is open",
            Self::NoSavepoint => "the transaction has no savepoint",
            Self::UndoScopeOpen => "undo scope still open",
            Self::NoUndoScope => "no undo scope",
            Self::Poisoned => {
                "transaction poisoned, roll back the entire transaction or discard it"
            }
        })
    }
}

impl Error for SavepointError {}

/// The undo scopes of a write transaction that are open, oldest first, each
/// the place of the write set at which it was opened, and whether the
/// transaction is poisoned.
#[derive(Debug, Default)]
pub(crate) struct Undo {
    scopes: Vec<Mark>,
    poisoned: bool,
}

impl Undo {
    /// Refuses what a poisoned transaction does not take: a write, and
    /// every call on its savepoints and its undo scopes.
    pub(crate) fn sound(&self) -> Result<(), SavepointError> {
        match self.poisoned {
            true => Err(SavepointError::Poisoned),
            false => Ok(()),
        }
    }

    /// Refuses what needs every undo scope closed on a transaction that is
    /// not poisoned: a rollback to a savepoint, a pop and the commit.
    pub(crate) fn closed(&self) -> Result<(), SavepointError> {
        self.sound()?;
        match self.scopes.is_empty() {
            true => Ok(()),
            false => Err(SavepointError::UndoScopeOpen),
        }
    }

    /// Whether a savepoint may be set. Asked inside a scope, it poisons the
    /// transaction: a rollback to a savepoint from inside a scope would
    /// take writes out from under the scopes around it.
    fn takes_a_savepoint(&mut self) -> bool {
        self.poisoned |= !self.scopes.is_empty();
        !self.poisoned
    }

    /// Closes the innermost scope and gives the place it was opened at.
    fn close(&mut self) -> Result<Mark, SavepointError> {
        self.sound()?;
        self.scopes.pop().ok_or(SavepointError::NoUndoScope)
    }
}

impl<'s> WriteTxn<'s> {
    /// Holds the transaction for a call that changes the stack of its
    /// savepoints, which none does while a scope is open (SC8).
    fn unscoped(&self) -> Result<Held<'_, 's>, SavepointError> {
        let held = self.hold();
        if held.scope_open() {
            return Err(SavepointError::ScopesOpen);
        }
        Ok(held)
    }

    /// Sets a savepoint (`transactions.md` WT8): the place after the
    /// transaction's last write goes on the stack of its savepoints.
    ///
    /// It is refused while a scope is open (SC8).
    ///
    /// Asked inside an undo scope, it sets no savepoint and poisons the
    /// transaction ([`SavepointError::Poisoned`]), and a transaction that
    /// is poisoned takes none.
    pub fn set_savepoint(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        if !held.undo().takes_a_savepoint() {
            return Err(SavepointError::Poisoned);
        }
        let mark = held.mark();
        held.savepoints().push(mark);
        Ok(())
    }

    /// Rolls back to the newest savepoint and removes it (WT8): every write
    /// made after it goes, with its first-write version and its place in
    /// the overlap set (CF4), and the page ids those writes took return to
    /// the allocator (ID1). The frames are made again from the writes that
    /// are left, and every node handle read through the transaction ends
    /// (PN8). With no write after the savepoint, only the savepoint goes.
    ///
    /// The transaction then reads its remaining writes over the latest
    /// committed state of each read, not the state the database had when
    /// the savepoint was set.
    ///
    /// It is refused while a scope is open (SC8), while an undo scope is
    /// open ([`SavepointError::UndoScopeOpen`]), on a transaction that is
    /// poisoned, and with no savepoint set
    /// ([`SavepointError::NoSavepoint`]). Nothing is changed then.
    pub fn rollback_to_savepoint(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        held.undo().closed()?;
        let mark = (held.savepoints().pop()).ok_or(SavepointError::NoSavepoint)?;
        // Whatever takes a write from before a savepoint out removes the
        // savepoint with it: a rollback and a commit clear the stack, and a
        // scope is opened after every savepoint that is set.
        let placed = held.rewind(mark);
        assert!(placed, "a savepoint is a place of the write set");
        Ok(())
    }

    /// Removes the newest savepoint and undoes nothing (WT8): the writes
    /// made after it now belong to the savepoint below it, or to none.
    ///
    /// It is refused while a scope is open, while an undo scope is open,
    /// on a transaction that is poisoned, and with no savepoint set
    /// ([`SavepointError::NoSavepoint`]).
    pub fn pop_savepoint(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        held.undo().closed()?;
        (held.savepoints().pop()).ok_or(SavepointError::NoSavepoint)?;
        Ok(())
    }

    /// How many savepoints are set.
    pub fn savepoints(&self) -> usize {
        self.hold().savepoints().len()
    }

    /// Opens an undo scope: the place after the transaction's last write
    /// goes on the stack of its undo scopes. Scopes nest.
    ///
    /// It is refused while a write scope is open
    /// ([`SavepointError::ScopesOpen`]) and on a transaction that is
    /// poisoned.
    pub fn begin_undo_scope(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        held.undo().sound()?;
        let mark = held.mark();
        held.undo().scopes.push(mark);
        Ok(())
    }

    /// Closes the innermost undo scope and undoes nothing: the writes made
    /// since it was opened belong to the scope around it, or to none.
    ///
    /// It is refused while a write scope is open, on a transaction that is
    /// poisoned, and with no undo scope open
    /// ([`SavepointError::NoUndoScope`]), which does not poison.
    pub fn finish_undo_scope(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        held.undo().close()?;
        Ok(())
    }

    /// Closes the innermost undo scope and takes out every write made
    /// since it was opened, as [`Self::rollback_to_savepoint`] takes out
    /// the writes after a savepoint: with their first-write versions and
    /// their places in the overlap set (CF4), and with the page ids they
    /// took (ID1). The frames are made again from the writes that are
    /// left, and every node handle read through the transaction ends
    /// (PN8). With no write since the open, only the scope goes.
    ///
    /// It is refused as [`Self::finish_undo_scope`] is, and nothing is
    /// changed then.
    pub fn rollback_undo_scope(&self) -> Result<(), SavepointError> {
        let mut held = self.unscoped()?;
        let mark = held.undo().close()?;
        // No write from before an open scope is taken out while it is
        // open: a rollback and a commit close every scope, a rollback to
        // a savepoint is refused, and a scope is closed innermost first.
        let placed = held.rewind(mark);
        assert!(placed, "an undo scope is a place of the write set");
        Ok(())
    }

    /// How many undo scopes are open.
    ///
    /// Closing is positional, so one close too many succeeds on the scope
    /// of somebody else, and a scope that is left open is found only by
    /// the commit, which refuses it. A caller compares the depth before
    /// its open with the depth after its close.
    pub fn undo_scope_depth(&self) -> usize {
        self.hold().undo().scopes.len()
    }

    /// Whether the transaction is poisoned: a savepoint was asked for
    /// inside an undo scope. It is read and no more until
    /// [`Self::rollback`], which clears the poison with every scope and
    /// every savepoint.
    pub fn is_poisoned(&self) -> bool {
        self.hold().undo().poisoned
    }
}
