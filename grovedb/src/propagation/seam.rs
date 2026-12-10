//! What a test has of the flag of the process and of the looks for marks.
//! The tests of one binary share the flag, and some test of it has put a
//! mark: so the half of the flag before a mark is asked through here.

use std::cell::Cell;

thread_local! {
    static BEFORE_ANY_MARK: Cell<bool> = const { Cell::new(false) };
    static LOOKS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn before_any_mark() -> bool {
    BEFORE_ANY_MARK.with(Cell::get)
}

pub(super) fn looked() {
    LOOKS.with(|looks| looks.set(looks.get() + 1));
}

/// Runs `body` on this thread as a process runs in which no mark was
/// put yet. `body` puts none: it writes on no grove version that
/// stops, and gives no boundary.
#[cfg(all(feature = "full", grovedb_test_engine))]
pub(crate) fn as_before_any_mark<T>(body: impl FnOnce() -> T) -> T {
    let was = BEFORE_ANY_MARK.with(|before| before.replace(true));
    let answer = body();
    BEFORE_ANY_MARK.with(|before| before.set(was));
    answer
}

/// `body`'s answer, and how often it looked for the marks of a
/// transaction on this thread.
#[cfg(all(feature = "full", grovedb_test_engine))]
pub(crate) fn looks_for_marks<T>(body: impl FnOnce() -> T) -> (T, usize) {
    let before = LOOKS.with(Cell::get);
    let answer = body();
    (answer, LOOKS.with(Cell::get) - before)
}
