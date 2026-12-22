//! The count of live values of each value-log file, and the changes the
//! layers above report to it.

use lignin_format::{value_log::ValuePointer, CommitVersion, FileId};

use super::error::Miscount;

/// What one change point does to the value log: the pointers that cells
/// start to hold and the pointers that cells stop holding.
///
/// A change point is the commit of a transaction or one page step of
/// background work. The layers above build one of these for each, store it
/// with the pages it belongs to, and hand it to
/// [`ValueStore::apply`](super::ValueStore::apply) at that point.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValueChange {
    acquired: Vec<ValuePointer>,
    released: Vec<ValuePointer>,
}

impl ValueChange {
    /// A change that touches no pointer.
    pub fn new() -> Self {
        Self::default()
    }

    /// The change a move makes: the cell that held `from` holds `to`.
    pub fn moved(from: ValuePointer, to: ValuePointer) -> Self {
        Self {
            acquired: vec![to],
            released: vec![from],
        }
    }

    /// A cell holds `pointer` from this change point on.
    pub fn acquire(&mut self, pointer: ValuePointer) {
        self.acquired.push(pointer);
    }

    /// A cell that held `pointer` before this change point no longer does:
    /// the cell was deleted, was given another value, had its value appended
    /// again, or went with a dropped page.
    pub fn release(&mut self, pointer: ValuePointer) {
        self.released.push(pointer);
    }

    /// The pointers cells start to hold.
    pub fn acquired(&self) -> &[ValuePointer] {
        &self.acquired
    }

    /// The pointers cells stop holding.
    pub fn released(&self) -> &[ValuePointer] {
        &self.released
    }

    /// Whether the change touches no pointer.
    pub fn is_empty(&self) -> bool {
        self.acquired.is_empty() && self.released.is_empty()
    }
}

/// The live values of one value-log file, as a checkpoint of the pages
/// stores them and [`ValueStore::recover`](super::ValueStore::recover) takes
/// them back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileCount {
    /// The file.
    pub file: FileId,
    /// How many cells of the latest version hold a pointer into the file.
    pub values: u64,
    /// The bytes those values take in the file, record headers included.
    pub bytes: u64,
    /// The count was found to be wrong: a pointer was released that it did
    /// not include. The file is kept whatever the count says.
    pub miscounted: bool,
}

/// A place in the sequence of changes applied to the counts.
///
/// [`ValueStore::applied`](super::ValueStore::applied) gives the place of
/// the last change applied.
/// [`ValueStore::mark_durable`](super::ValueStore::mark_durable) takes it
/// back once every change up to it is durable, and
/// [`ValueStore::drop_empty`](super::ValueStore::drop_empty) once every
/// operation that was running at it has ended.
///
/// A mark belongs to the store that gave it, for the session that store
/// lives: it means nothing to another store or after the database was opened
/// again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChangeMark {
    pub(super) session: u64,
    pub(super) change: u64,
}

/// When a file's count last became zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Emptied {
    /// The latest commit version at that change point.
    pub(super) version: CommitVersion,
    /// The place of that change.
    pub(super) change: u64,
}

impl Emptied {
    pub(super) const NEVER_HELD: Self = Self {
        version: CommitVersion::EMPTY,
        change: 0,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Account {
    pub(super) values: u64,
    pub(super) bytes: u64,
    pub(super) miscounted: bool,
    pub(super) emptied: Emptied,
    /// The place of the last change that touched the account.
    pub(super) changed: u64,
    /// The place of the last change that added a value to the account.
    pub(super) acquired: u64,
    /// The place the changes had reached when a cleaning pass last left the
    /// file with live values.
    pub(super) cleaned: Option<u64>,
    /// The oldest version that bore a page version which holds, or held, a
    /// pointer into the file, as far as whoever counted the pointers said:
    /// `None` while no pointer into the file was counted, and
    /// [`CommitVersion::EMPTY`], which is below every version a reader can
    /// be on, once a pointer was counted with no version said.
    pub(super) born: Option<CommitVersion>,
}

impl Account {
    pub(super) const EMPTY: Self = Self {
        values: 0,
        bytes: 0,
        miscounted: false,
        emptied: Emptied::NEVER_HELD,
        changed: 0,
        acquired: 0,
        cleaned: None,
        born: None,
    };

    /// The account of a file that a count of an earlier session speaks
    /// of. Which page versions hold its values is not known: they are
    /// taken to be as old as a page version can be.
    pub(super) fn from_count(count: &FileCount) -> Self {
        let counted = count.values != 0 || count.miscounted;
        Self {
            values: count.values,
            bytes: count.bytes,
            miscounted: count.miscounted,
            born: counted.then_some(CommitVersion::EMPTY),
            ..Self::EMPTY
        }
    }

    /// The account as a session takes it over from recovery: with the
    /// counts recovery reached, and empty, if it is, since `change`. The
    /// page versions that hold its values are taken to be as old as a page
    /// version can be.
    pub(super) fn handed_over(&self, change: u64) -> Self {
        Self {
            values: self.values,
            bytes: self.bytes,
            miscounted: self.miscounted,
            emptied: Emptied {
                version: CommitVersion::EMPTY,
                change,
            },
            born: self.is_counted().then_some(CommitVersion::EMPTY),
            ..Self::EMPTY
        }
    }

    pub(super) fn count(&self, file: FileId) -> FileCount {
        FileCount {
            file,
            values: self.values,
            bytes: self.bytes,
            miscounted: self.miscounted,
        }
    }

    pub(super) fn is_counted(&self) -> bool {
        self.values != 0 || self.miscounted
    }

    /// Counts one value of `extent` bytes that a cell starts to hold.
    /// `born` is the version that bore the page version of that cell, or
    /// `None` if the caller does not say: the value is then taken to be
    /// held by a page version as old as one can be.
    pub(super) fn acquire(&mut self, extent: u64, change: u64, born: Option<CommitVersion>) {
        self.values = self.values.saturating_add(1);
        self.bytes = self.bytes.saturating_add(extent);
        self.changed = change;
        self.acquired = change;
        let born = born.unwrap_or(CommitVersion::EMPTY);
        self.born = Some(self.born.map_or(born, |oldest| oldest.min(born)));
    }

    /// The version from which a reader can be given a value of the file:
    /// no page version that was born before it holds, or held, a pointer
    /// into the file.
    pub(super) fn readable_from(&self) -> CommitVersion {
        self.born.unwrap_or(CommitVersion::EMPTY)
    }

    /// Takes one value of `extent` bytes off the count.
    ///
    /// Fails, and marks the count wrong, if the account did not include the
    /// value: the count was already zero, the bytes counted are fewer than
    /// the value's, or bytes are left when the last value goes. Some cell
    /// then holds, or held, a pointer the account never counted.
    pub(super) fn release(
        &mut self,
        extent: u64,
        latest: CommitVersion,
        change: u64,
    ) -> Result<(), Miscount> {
        self.changed = change;
        if self.values == 0 {
            self.miscounted = true;
            return Err(Miscount::CountIsZero);
        }
        let known = extent <= self.bytes && (self.values != 1 || extent == self.bytes);
        self.values -= 1;
        self.bytes = self.bytes.saturating_sub(extent);
        if self.values == 0 {
            self.bytes = 0;
            self.emptied = Emptied {
                version: latest,
                change,
            };
        }
        if known {
            Ok(())
        } else {
            self.miscounted = true;
            Err(Miscount::BytesDisagree)
        }
    }
}
