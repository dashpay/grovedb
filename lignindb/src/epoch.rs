//! A view of the new store of pages beside a database.
//!
//! The new store of pages (`lignin_store::v2`) stands beside the store of
//! this crate, and nothing here writes it. A view of one of its epochs
//! holds the state of one commit as pages of that store. A reader of a
//! snapshot of that commit can be given such a view, and reads the pages
//! of the epoch then in place of the pages of the snapshot.
//!
//! Nothing gives a reader one by itself: a caller makes the view and
//! hands it over, as the tests and the bench of the reader do.

use lignin_format::CommitVersion;
use lignin_store::v2::{PageNumber, View};

/// The pages of one state of the new store's table.
pub type Pages = View;

/// The pages of one epoch of the new store, and the commit of a database
/// whose state they hold.
#[derive(Clone)]
pub struct EpochView {
    pages: Pages,
    holds: CommitVersion,
}

impl std::fmt::Debug for EpochView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EpochView")
            .field("holds", &self.holds)
            .finish_non_exhaustive()
    }
}

impl EpochView {
    /// The view of `pages`, which hold the state of the commit `holds`.
    /// Whoever makes it answers for that: nothing here compares the two
    /// stores.
    pub fn new(pages: Pages, holds: CommitVersion) -> Self {
        Self { pages, holds }
    }

    /// The pages of the epoch.
    pub fn pages(&self) -> &Pages {
        &self.pages
    }

    /// The root of the flat tree of the epoch, where it has one.
    pub fn flat_root(&self) -> Option<PageNumber> {
        self.pages.table().head().flat_root
    }

    /// The commit whose state the pages hold.
    pub fn holds(&self) -> CommitVersion {
        self.holds
    }
}
