//! What a test sees of the opens and the stops that GroveDB makes, on its
//! own thread.

use std::cell::RefCell;

use grovedb_costs::OperationCost;

use super::Path;

/// What was observed while [`observing`] ran.
#[derive(Clone, Debug, Default)]
pub(crate) struct Observed {
    /// Each Merk that was opened through its path, in the order of the
    /// opens, with what the open was charged.
    pub opened: Vec<(Path, OperationCost)>,
    /// Each Merk that a write stopped at, in the order of the stops,
    /// with what the write was charged for the Merk's root and for
    /// the mark.
    pub stopped: Vec<(Path, OperationCost, OperationCost)>,
    /// Each path that a write took marks at or under, with how many
    /// it took and what it was charged for them.
    pub took: Vec<(Path, usize, OperationCost)>,
}

thread_local! {
    static OBSERVED: RefCell<Option<Observed>> = const { RefCell::new(None) };
}

/// Runs `body`, and answers with it what it opened and where it
/// stopped.
#[cfg(feature = "full")]
pub(crate) fn observing<T>(body: impl FnOnce() -> T) -> (T, Observed) {
    let before = OBSERVED.replace(Some(Observed::default()));
    let answer = body();
    let observed = OBSERVED.replace(before).unwrap_or_default();
    (answer, observed)
}

pub(crate) fn opened(path: Path, cost: &OperationCost) {
    OBSERVED.with_borrow_mut(|observed| {
        if let Some(observed) = observed {
            observed.opened.push((path, cost.clone()));
        }
    });
}

pub(crate) fn took(path: &[Vec<u8>], marks: usize, charged: &OperationCost) {
    OBSERVED.with_borrow_mut(|observed| {
        if let Some(observed) = observed {
            (observed.took).push((path.to_vec(), marks, charged.clone()));
        }
    });
}

pub(crate) fn stopped(path: &[Vec<u8>], root: &OperationCost, mark: &OperationCost) {
    OBSERVED.with_borrow_mut(|observed| {
        if let Some(observed) = observed {
            (observed.stopped).push((path.to_vec(), root.clone(), mark.clone()));
        }
    });
}
