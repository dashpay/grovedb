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
//!
//! The view of a write scope is another way to the transaction the scope
//! is of. An engine whose scopes show a view of their own keeps the view
//! in one place for as long as the scope lives and says here which
//! transaction it is of ([`view_of`]), so that a view of a transaction
//! that is noted is found before anything is read through it.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex, MutexGuard, PoisonError,
};

/// The places of the transactions that a callback is running on, once for
/// each callback.
static RUNNING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// How many callbacks are running: the length of [`RUNNING`], which a
/// write asks before it takes a lock. While none runs, which is nearly
/// always, a write takes none.
static HOW_MANY_RUN: AtomicUsize = AtomicUsize::new(0);

fn running() -> MutexGuard<'static, Vec<usize>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The views of write scopes that are open: the place of each, with the
/// place of the transaction its scope is of.
static VIEWS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn views() -> MutexGuard<'static, Vec<(usize, usize)>> {
    VIEWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The view of a write scope that is said here to be of a transaction,
/// until it is dropped. The engines whose scopes show a view of their own
/// are built with LigninDB.
#[cfg(feature = "lignin_storage")]
pub(crate) struct ViewOf(usize);

/// Says that `view`, which stays where it is until what is returned is
/// dropped, is the view of a write scope of the transaction at `of`.
#[cfg(feature = "lignin_storage")]
pub(crate) fn view_of<T>(view: &T, of: usize) -> ViewOf {
    let view = place(view);
    views().push((view, of));
    ViewOf(view)
}

#[cfg(feature = "lignin_storage")]
impl Drop for ViewOf {
    fn drop(&mut self) {
        let mut views = views();
        if let Some(at) = views.iter().position(|(view, _)| *view == self.0) {
            views.swap_remove(at);
        }
    }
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
    HOW_MANY_RUN.load(Ordering::Acquire) != 0 && running().contains(&place)
}

/// Whether a callback is running on `transaction`, or, where it is the
/// view of a write scope, on the transaction the scope is of.
pub(crate) fn runs_on<T>(transaction: &T) -> bool {
    if HOW_MANY_RUN.load(Ordering::Acquire) == 0 {
        return false;
    }
    let place = place(transaction);
    let of = (views().iter())
        .find(|(view, _)| *view == place)
        .map(|(_, of)| *of);
    runs_at(place) || of.is_some_and(runs_at)
}

/// How many views of write scopes are said to be of the transaction at
/// `of`.
#[cfg(all(test, feature = "lignin_storage"))]
pub(crate) fn views_of(of: usize) -> usize {
    (views().iter()).filter(|(_, said)| *said == of).count()
}

impl CallsBack {
    /// Notes the transaction while the caller's code runs: until what is
    /// returned is dropped.
    pub(crate) fn inside(self) -> Inside {
        let mut running = running();
        running.push(self.transaction);
        HOW_MANY_RUN.store(running.len(), Ordering::Release);
        Inside(self.transaction)
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        let mut running = running();
        if let Some(at) = running.iter().position(|noted| *noted == self.0) {
            running.swap_remove(at);
        }
        HOW_MANY_RUN.store(running.len(), Ordering::Release);
    }
}

/// Runs `callback`, the code of a caller, with its transaction noted.
pub(crate) fn inside<T>(calling_back: Option<CallsBack>, callback: impl FnOnce() -> T) -> T {
    let _inside = calling_back.map(CallsBack::inside);
    callback()
}
