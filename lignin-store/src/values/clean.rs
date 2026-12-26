//! Cleaning a value-log file: moving its live values to another file and
//! giving their owners the new pointers.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use lignin_format::{value_log::ValuePointer, CommitVersion, FileId, FormatVersion, PageId};

use super::{
    counts::ValueChange,
    error::{Miscount, OwnersError, ValueStoreError},
    store::{CountStep, ValueStore},
    walk::ValueWalk,
    writer::{ValueHold, ValueWriter},
};
use crate::segment::ManifestStore;

/// How many times [`ValueStore::install`] tries a page step again after it
/// was refused with [`Refusal::Busy`], each time with a fresh look at the
/// page ([`ValueOwners::find`]).
///
/// The look of [`ValueStore::copy_live`] is made before the copies are made
/// durable, and a page that most commits change is superseded by then. A
/// look just before the step leaves a commit little time to come between.
pub const BUSY_RETRIES: u32 = 3;

/// How long [`ValueStore::install`] waits before it looks at a page again
/// after a refused step: time for a write transaction that holds a private
/// copy of it to commit. It holds no lock of the store while it waits.
pub const BUSY_RETRY_WAIT: Duration = Duration::from_micros(200);

/// The cells that own values, as the cleaner sees them.
///
/// The store knows no cell: the layers above it do. This is what they answer
/// for the cleaner. Both methods are about the page version that is current
/// when they are called, never about an older one.
pub trait ValueOwners {
    /// What a look at a page found: whatever the implementation needs to
    /// tell, in the page step, whether the page is still as it was looked
    /// at. The version of the page that was current is enough. An
    /// implementation that also refuses a page which a write transaction
    /// copied and gave up in between keeps a count of those copies in it.
    type Found;

    /// Looks in the page `page` for a cell that holds `pointer`.
    ///
    /// `Some` proves the value is live, and that cell is its owner. `None`
    /// says only that the owner is not in this page: the page does not
    /// exist, the value is dead, or its cell was carried to another page
    /// without it.
    fn find(&self, page: PageId, pointer: ValuePointer)
        -> Result<Option<Self::Found>, OwnersError>;

    /// Gives the cell of [`step.page()`](PointerRewrite::page) that holds
    /// [`step.from()`](PointerRewrite::from) the pointer
    /// [`step.to()`](PointerRewrite::to) instead, in one page step. `found`
    /// is what [`Self::find`] gave for that cell.
    ///
    /// The step is one step with respect to every commit that installs a
    /// version of that page and to the making of any private copy of it. In
    /// it, the implementation checks that:
    ///
    /// 1. the page version it changes is the current one, and is the one
    ///    that was looked at: no commit has superseded the page since
    /// 2. a cell of it still holds `from`
    /// 3. no open write transaction holds a private copy of the page
    ///
    /// If one fails, it installs nothing and returns [`Rewrite::Refused`]. If
    /// all hold, it stores the rewrite with the pages, so that a recovery
    /// which keeps it also applies [`step.change()`](PointerRewrite::change)
    /// to the counts, installs the new pointer, calls
    /// [`step.install`](PointerRewrite::install) inside the same step, and
    /// returns what that gave.
    ///
    /// The store's lock on the counts was taken before this is called and is
    /// held until `step` is installed or dropped, so that the page's lock is
    /// the last one taken. The implementation calls no method of the store
    /// that reads or changes the counts while it has `step`.
    fn rewrite(&self, step: PointerRewrite<'_>, found: Self::Found)
        -> Result<Rewrite, OwnersError>;
}

impl<O: ValueOwners + ?Sized> ValueOwners for &O {
    type Found = O::Found;

    fn find(
        &self,
        page: PageId,
        pointer: ValuePointer,
    ) -> Result<Option<Self::Found>, OwnersError> {
        (**self).find(page, pointer)
    }

    fn rewrite(
        &self,
        step: PointerRewrite<'_>,
        found: Self::Found,
    ) -> Result<Rewrite, OwnersError> {
        (**self).rewrite(step, found)
    }
}

/// One pointer rewrite, handed to [`ValueOwners::rewrite`].
#[derive(Debug)]
pub struct PointerRewrite<'a> {
    counts: CountStep<'a>,
    counted: &'a AtomicBool,
    page: PageId,
    from: ValuePointer,
    to: ValuePointer,
}

impl PointerRewrite<'_> {
    /// The page whose cell owns the value.
    pub fn page(&self) -> PageId {
        self.page
    }

    /// The pointer the cell holds now.
    pub fn from(&self) -> ValuePointer {
        self.from
    }

    /// The pointer the cell is to hold: the same value, in another file,
    /// with the same owner.
    pub fn to(&self) -> ValuePointer {
        self.to
    }

    /// What the rewrite does to the counts: one fewer live value in the file
    /// of [`Self::from`], one more in the file of [`Self::to`].
    pub fn change(&self) -> ValueChange {
        ValueChange::moved(self.from, self.to)
    }

    /// Counts the rewrite. Call it inside the page step that installs the
    /// new pointer, and nowhere else.
    ///
    /// `latest` is the latest commit version at that moment.
    ///
    /// This takes no lock: the rewrite came with the store's lock on the
    /// counts, which was taken before the page step began and is given back
    /// here, or when the rewrite is dropped.
    ///
    /// The value this returns is the only way to report the rewrite
    /// installed. If it was called and [`ValueOwners::rewrite`] then returns
    /// anything else, the store no longer knows which of the two pointers
    /// the cell holds, and keeps the file of the old one for good.
    pub fn install(self, latest: CommitVersion) -> Installed {
        self.counted.store(true, Ordering::Release);
        let change = self.change();
        let miscount = self.counts.apply(&change, latest).err();
        Installed { miscount }
    }

    /// [`Self::install`], by an owner that says which page version it
    /// gave the new pointer: the one that the version `born` bore, which
    /// the page step replaces and whose version the new one keeps
    /// ([`ValueStore::apply_born`]). The file of [`Self::to`] can then go,
    /// once it is empty, while a pin on a version below `born` is held.
    pub fn install_born(self, latest: CommitVersion, born: CommitVersion) -> Installed {
        self.counted.store(true, Ordering::Release);
        let change = self.change();
        let miscount = self.counts.apply_born(&change, latest, born).err();
        Installed { miscount }
    }
}

/// Proof that a pointer rewrite was counted, from
/// [`PointerRewrite::install`].
#[derive(Debug)]
pub struct Installed {
    miscount: Option<ValueStoreError>,
}

/// What became of a pointer rewrite.
#[derive(Debug)]
pub enum Rewrite {
    /// The cell holds the new pointer and the counts have changed.
    Installed(Installed),
    /// Nothing was installed and nothing was counted.
    Refused(Refusal),
}

/// Why a pointer rewrite was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No cell of the current page version holds the old pointer any more:
    /// the value died, or was appended again, after the cleaner looked.
    OwnerGone,
    /// The page cannot take a rewrite now: a commit has superseded it since
    /// the cleaner looked, or an open write transaction holds a private copy
    /// of it. The value is tried again later.
    Busy,
}

/// What one cleaning pass over a file did, from [`ValueStore::install`] or
/// [`ValueStore::clean`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Values that were moved: their owners hold the new pointers.
    pub moved: u64,
    /// Values whose back pointer named a page that holds no cell with the
    /// pointer. Nothing was done with them.
    pub unowned: u64,
    /// Values that had an owner when the pass looked and none when the
    /// rewrite was to be installed ([`Refusal::OwnerGone`]).
    pub gone: u64,
    /// Values whose rewrite was refused for now ([`Refusal::Busy`]).
    pub busy: u64,
    /// The file's count of live values after the pass.
    pub live: u64,
    /// The bytes the pass appended to the other file: the records of every
    /// value it copied, whether its rewrite was installed or not.
    pub copied_bytes: u64,
}

impl Cleaned {
    /// Whether the file holds no live value any more.
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
}

#[derive(Debug)]
struct Move<F> {
    page: PageId,
    from: ValuePointer,
    to: ValuePointer,
    found: F,
}

/// The live values of one file, copied to another file and not yet owned
/// there: the first half of a cleaning pass, from [`ValueStore::copy_live`].
///
/// It holds the file the copies are in. Dropping it gives the copies up:
/// they are dead space.
///
/// `F` is what the owners' look found for each value
/// ([`ValueOwners::Found`]).
#[derive(Debug)]
pub struct CopiedValues<F> {
    file: FileId,
    session: u64,
    began: u64,
    moves: Vec<Move<F>>,
    unowned: u64,
    copied_bytes: u64,
    hold: ValueHold,
}

impl<F> CopiedValues<F> {
    /// The file that is being cleaned.
    pub fn file(&self) -> FileId {
        self.file
    }

    /// How many values were copied.
    pub fn len(&self) -> usize {
        self.moves.len()
    }

    /// Whether no value was copied, so that nothing has to be made durable
    /// before [`ValueStore::install`].
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
    }
}

impl ValueStore {
    /// The first half of a cleaning pass over the closed file `file`: copies
    /// each of its live values to the file of the writer `to`.
    ///
    /// It walks the file. For each value it asks `owners` whether the page
    /// the value's back pointer names holds the pointer to it
    /// ([`ValueOwners::find`]). If not, it goes on to the next value. If
    /// so, it appends the value to `to` with the same back pointer. A value
    /// that a change of this session released, and none acquired again
    /// before the pass began, is passed over without asking: no cell holds
    /// it, and the look would load its owner's page for nothing, so neither
    /// is that page read, nor an error of reading it reported, for it.
    ///
    /// `to` must be a writer of this store
    /// ([`ValueStoreError::WrongStore`]).
    ///
    /// Nothing points at the copies yet. Before [`Self::install`], make them
    /// durable and have the manifest cover them: sync `to` and replace the
    /// manifest ([`Self::commit`]). [`Self::clean`] does all three.
    ///
    /// If this fails part way, the copies made so far are dead space.
    pub fn copy_live<O: ValueOwners + ?Sized>(
        &self,
        file: FileId,
        to: &mut ValueWriter,
        owners: &O,
    ) -> Result<CopiedValues<O::Found>, ValueStoreError> {
        self.check_writable()?;
        self.check_own(to.session())?;
        let source = self.file(file)?;
        if !source.is_closed() {
            return Err(ValueStoreError::NotClosed { file });
        }
        // A value and its owner have one encoding in a format version, so a
        // copy for the same owner is the value's records as they are. A
        // version with other records has to say here how they are copied.
        match source.version() {
            FormatVersion::V1 => {}
        }

        let (began, released) = self.begin_pass(file);
        let mut copies = CopiedValues {
            file,
            session: self.session(),
            began,
            moves: Vec::new(),
            unowned: 0,
            copied_bytes: 0,
            hold: ValueHold::new(),
        };
        let mut walk = ValueWalk::new(source);
        while let Some(walked) = walk.next_walked()? {
            let (page, from) = (walked.value.owner(), walked.pointer);
            let offset = u32::try_from(from.offset());
            if offset.is_ok_and(|offset| released.binary_search(&offset).is_ok()) {
                copies.unowned += 1;
                continue;
            }
            let Some(found) = owners.find(page, from).map_err(ValueStoreError::Owners)? else {
                copies.unowned += 1;
                continue;
            };
            let to = to.append_records(&mut copies.hold, from.value_len(), walked.records)?;
            copies.copied_bytes += walked.records.len() as u64;
            copies.moves.push(Move {
                page,
                from,
                to,
                found,
            });
        }
        Ok(copies)
    }

    /// The second half of a cleaning pass: has the owner of each copied
    /// value take the pointer to the copy.
    ///
    /// For each copy it asks `owners` to install the new pointer in one page
    /// step ([`ValueOwners::rewrite`]). A step refused with
    /// [`Refusal::Busy`] is tried again, up to [`BUSY_RETRIES`] times: it
    /// waits [`BUSY_RETRY_WAIT`], holding no lock of the store, looks at
    /// the page again ([`ValueOwners::find`]) and makes the step with what
    /// that look found, an ordinary step under the same checks. A look that
    /// finds no cell of the page holding the pointer ends the tries as
    /// [`Refusal::OwnerGone`] does. If the last try is refused, the copy is dead space and the
    /// value stays where it was.
    ///
    /// Fails with [`ValueStoreError::NotCovered`], and installs nothing, if
    /// the durable manifest does not cover every copy: a page must not point
    /// at a value that a crash could take away. Fails with
    /// [`ValueStoreError::WrongStore`] for copies another store made.
    ///
    /// If it fails part way, the rewrites installed so far stand, and the
    /// other copies are dead space. A rewrite that could not be counted as
    /// reported does not stop the pass: the pass is carried out as far as it
    /// goes and then fails with that [`ValueStoreError::Miscounted`], before
    /// any other error.
    ///
    /// A pass that ran to its end fails with
    /// [`ValueStoreError::OwnersNotFound`] if the file is left with live
    /// values although no rewrite was refused and no value of the file was
    /// counted while the pass ran: the owners of those values are not in the
    /// pages their records name. The rewrites the pass installed stand.
    pub fn install<O: ValueOwners + ?Sized>(
        &self,
        copies: CopiedValues<O::Found>,
        owners: &O,
    ) -> Result<Cleaned, ValueStoreError> {
        self.check_writable()?;
        self.check_own(copies.session)?;
        if let Some(uncovered) = copies.moves.iter().find(|copy| !self.covers(copy.to)) {
            return Err(ValueStoreError::NotCovered {
                pointer: uncovered.to,
            });
        }
        let mut cleaned = Cleaned {
            unowned: copies.unowned,
            copied_bytes: copies.copied_bytes,
            ..Cleaned::default()
        };
        let mut miscount = None;
        let mut failed = None;
        let CopiedValues {
            file,
            began,
            moves,
            hold,
            ..
        } = copies;
        for Move {
            page,
            from,
            to,
            found,
        } in moves
        {
            let mut look = Some(found);
            let mut retries = 0;
            let outcome = loop {
                let Some(found) = look.take() else {
                    break Ok(Rewrite::Refused(Refusal::OwnerGone));
                };
                let counted = AtomicBool::new(false);
                let step = PointerRewrite {
                    counts: self.count_step(),
                    counted: &counted,
                    page,
                    from,
                    to,
                };
                let outcome = owners.rewrite(step, found);
                let counted = counted.into_inner();
                if counted && !matches!(outcome, Ok(Rewrite::Installed(_))) {
                    self.mark_miscounted(from.file());
                    miscount.get_or_insert(ValueStoreError::Miscounted {
                        pointer: from,
                        why: Miscount::NotInstalled,
                    });
                }
                let busy = matches!(outcome, Ok(Rewrite::Refused(Refusal::Busy)));
                if counted || !busy || retries == BUSY_RETRIES {
                    break outcome;
                }
                retries += 1;
                std::thread::sleep(BUSY_RETRY_WAIT);
                match owners.find(page, from) {
                    Ok(again) => look = again,
                    Err(error) => break Err(error),
                }
            };
            match outcome {
                Ok(Rewrite::Installed(installed)) => {
                    cleaned.moved += 1;
                    miscount = miscount.or(installed.miscount);
                }
                Ok(Rewrite::Refused(Refusal::OwnerGone)) => cleaned.gone += 1,
                Ok(Rewrite::Refused(Refusal::Busy)) => cleaned.busy += 1,
                Err(error) => {
                    failed = Some(ValueStoreError::Owners(error));
                    break;
                }
            }
        }
        let refused = cleaned.busy != 0 || failed.is_some();
        let (live, conclusive) = self.end_pass(file, began, refused);
        cleaned.live = live;
        drop(hold);
        let not_found =
            (conclusive && live != 0).then_some(ValueStoreError::OwnersNotFound { file, cleaned });
        miscount.or(failed).or(not_found).map_or(Ok(cleaned), Err)
    }

    /// Cleans the closed file `file`: moves each of its live values to the
    /// file of the writer `to`, and has its owner take the new pointer.
    ///
    /// 1. [`Self::copy_live`] copies the values whose owners it finds.
    /// 2. The copies are made durable and the manifest is replaced, so that
    ///    it covers every copy before a page points at one.
    /// 3. [`Self::install`] has each owner take the new pointer.
    ///
    /// No value's bytes, length or owner change, and no value is removed. The
    /// file is deleted by [`Self::drop_empty`], and only once its count of
    /// live values is zero. A pass that finds no owner for a value the count
    /// includes leaves the file as it is
    /// ([`ValueStoreError::OwnersNotFound`]).
    ///
    /// The manifest is needed for step 2 alone. A caller that must not keep
    /// it from others for the length of a pass makes the three steps itself.
    ///
    /// This replaces the manifest and tells the store what the new one
    /// names and covers, and it deletes nothing. The manifest it writes may
    /// stop naming a file that [`Self::drop_empty`] took out: call
    /// [`Self::manifest_replaced`] afterwards, as after any replacement, to
    /// have that file deleted.
    pub fn clean<O: ValueOwners + ?Sized>(
        &self,
        file: FileId,
        to: &mut ValueWriter,
        manifest: &mut ManifestStore,
        owners: &O,
    ) -> Result<Cleaned, ValueStoreError> {
        self.check_same_dir(manifest)?;
        let copies = self.copy_live(file, to, owners)?;
        if !copies.is_empty() {
            to.sync()?;
            manifest.update(|current| self.describe(current))?;
            self.name_files(manifest.manifest()?);
        }
        self.install(copies, owners)
    }
}
