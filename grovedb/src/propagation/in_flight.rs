//! The callbacks of a caller that are running.
//!
//! Some calls of GroveDB call their caller while they hold work that is
//! not applied: a batch asks for the flags of a value it replaces, a batch
//! and a delete ask how the bytes of a removal are split, a batch in two
//! segments asks for its second segment, and a dump writes into the
//! caller's sink. What the caller does to the same transaction from there,
//! the call does not see. A finalize would carry through Merks that the
//! call holds changed and not applied, and the call would then put its own
//! nodes over what the finalize wrote: a host that is behind, with no
//! mark. A write that removes the host of a Merk the call stopped at would
//! leave the call to put its nodes, its boundary and its mark where no
//! subtree is. A rollback to a savepoint would bring back the boundary of
//! a write that a finalize has carried since, under the eyes of a dump.
//!
//! So on a grove version whose writes stop, the transaction is noted here
//! while the caller's code runs, and a write, a finalize and a rollback of
//! a transaction that is noted are refused, and so is a write scope on it:
//! from inside a callback a transaction is read, and no more.
//!
//! Nothing of it is stored, and it is no state of a `GroveDb`: the
//! engines ask it too, where they open a write scope. A transaction is
//! noted by its place, which its caller cannot move while the call borrows
//! it, and the note is taken away when the callback returns, by a panic
//! too.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The places of the transactions that a callback is running on, once for
/// each callback.
static RUNNING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn running() -> MutexGuard<'static, Vec<usize>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The place a transaction is noted by.
pub(crate) fn place<T>(transaction: &T) -> usize {
    std::ptr::from_ref(transaction).addr()
}

/// A transaction of a caller's, in a call on it that calls its caller
/// back.
#[derive(Clone, Copy)]
pub(crate) struct CallsBack {
    transaction: usize,
}

/// A callback that is running on a transaction, until it is dropped.
pub(crate) struct Inside(usize);

/// `transaction`, for a call on it that calls its caller back.
pub(crate) fn calling_back<T>(transaction: &T) -> CallsBack {
    CallsBack {
        transaction: place(transaction),
    }
}

/// Whether a callback is running on the transaction at `place`.
pub(crate) fn runs_at(place: usize) -> bool {
    running().contains(&place)
}

/// Whether a callback is running on `transaction`.
pub(crate) fn runs_on<T>(transaction: &T) -> bool {
    runs_at(place(transaction))
}

impl CallsBack {
    /// Notes the transaction while the caller's code runs: until what is
    /// returned is dropped.
    pub(crate) fn inside(self) -> Inside {
        running().push(self.transaction);
        Inside(self.transaction)
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        let mut running = running();
        if let Some(at) = running.iter().position(|noted| *noted == self.0) {
            running.swap_remove(at);
        }
    }
}

/// Runs `callback`, the code of a caller, with its transaction noted.
pub(crate) fn inside<T>(calling_back: Option<CallsBack>, callback: impl FnOnce() -> T) -> T {
    let _inside = calling_back.map(CallsBack::inside);
    callback()
}
