//! The calls on a transaction that call their caller back and have not
//! returned.
//!
//! Some calls of GroveDB call their caller while they hold work that is
//! not applied: a batch asks for the flags of a value it replaces, a batch
//! and a delete ask how the bytes of a removal are split, a batch in two
//! segments asks for its second segment, and a dump writes into the
//! caller's sink. A finalize of the same transaction from inside such a
//! callback would carry through Merks that the call holds changed and not
//! applied, and the call would then put its own nodes over what the
//! finalize wrote: a host that is behind, with no mark. So such a call is
//! noted here while it runs, and
//! [`GroveDb::finalize`](crate::GroveDb::finalize) refuses a transaction
//! that has one.
//!
//! Nothing of it is stored. A transaction is noted by its place, which
//! its caller cannot move while the call borrows it, and the note is taken
//! away when the call returns, with an error or a panic too. The view of a
//! write scope is a transaction of its own here: a call through one is
//! noted on the view, and not on the transaction the scope is of.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The transactions that a call which calls its caller back is open on:
/// each by its place, once for each such call.
#[derive(Default)]
pub(crate) struct OpenCalls {
    on: Mutex<Vec<usize>>,
}

/// One call that is open on a transaction, until it is dropped.
pub(crate) struct OpenCall<'a> {
    calls: &'a OpenCalls,
    transaction: usize,
}

fn place<T>(transaction: &T) -> usize {
    std::ptr::from_ref(transaction) as usize
}

impl OpenCalls {
    fn on(&self) -> MutexGuard<'_, Vec<usize>> {
        self.on.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a call on `transaction`, until what is returned is dropped.
    pub(crate) fn open<T>(&self, transaction: &T) -> OpenCall<'_> {
        let transaction = place(transaction);
        self.on().push(transaction);
        OpenCall {
            calls: self,
            transaction,
        }
    }

    /// Whether a call is open on `transaction`.
    pub(crate) fn has_one_on<T>(&self, transaction: &T) -> bool {
        self.on().contains(&place(transaction))
    }

    /// How many calls are open, on any transaction.
    #[cfg(test)]
    pub(crate) fn how_many(&self) -> usize {
        self.on().len()
    }
}

impl Drop for OpenCall<'_> {
    fn drop(&mut self) {
        let mut on = self.calls.on();
        if let Some(at) = on.iter().position(|open| *open == self.transaction) {
            on.swap_remove(at);
        }
    }
}
