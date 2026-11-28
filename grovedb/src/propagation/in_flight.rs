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
//! subtree is.
//!
//! So on a grove version whose writes stop, the transaction is noted here
//! while the caller's code runs, and a write or a finalize of a
//! transaction that is noted is refused: from inside a callback a
//! transaction is read, and no more.
//!
//! Nothing of it is stored. A transaction is noted by its place, which
//! its caller cannot move while the call borrows it, and the note is taken
//! away when the callback returns, by a panic too. The view of a write
//! scope is a transaction of its own here: a call through one is noted on
//! the view, and not on the transaction the scope is of.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The transactions that a callback is running on: each by its place, once
/// for each callback.
#[derive(Default)]
pub(crate) struct OpenCalls {
    on: Mutex<Vec<usize>>,
}

/// A transaction of a caller's, in a call on it that calls its caller
/// back.
#[derive(Clone, Copy)]
pub(crate) struct CallsBack<'a> {
    calls: &'a OpenCalls,
    transaction: usize,
}

/// A callback that is running on a transaction, until it is dropped.
pub(crate) struct Inside<'a>(CallsBack<'a>);

fn place<T>(transaction: &T) -> usize {
    std::ptr::from_ref(transaction) as usize
}

impl OpenCalls {
    fn on(&self) -> MutexGuard<'_, Vec<usize>> {
        self.on.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `transaction`, for a call on it that calls its caller back.
    pub(crate) fn calling_back<T>(&self, transaction: &T) -> CallsBack<'_> {
        CallsBack {
            calls: self,
            transaction: place(transaction),
        }
    }

    /// Whether a callback is running on `transaction`.
    pub(crate) fn has_one_on<T>(&self, transaction: &T) -> bool {
        self.on().contains(&place(transaction))
    }

    /// How many callbacks are running, on any transaction.
    #[cfg(test)]
    pub(crate) fn how_many(&self) -> usize {
        self.on().len()
    }
}

impl<'a> CallsBack<'a> {
    /// Notes the transaction while the caller's code runs: until what is
    /// returned is dropped.
    pub(crate) fn inside(self) -> Inside<'a> {
        self.calls.on().push(self.transaction);
        Inside(self)
    }
}

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        let mut on = self.0.calls.on();
        if let Some(at) = on.iter().position(|open| *open == self.0.transaction) {
            on.swap_remove(at);
        }
    }
}

/// Runs `callback`, the code of a caller, with its transaction noted.
pub(crate) fn inside<T>(calling_back: Option<CallsBack<'_>>, callback: impl FnOnce() -> T) -> T {
    let _inside = calling_back.map(CallsBack::inside);
    callback()
}
