//! Liveness accounting: what each segment holds that a link of the page
//! table points to, and what it holds beside that.

use std::collections::BTreeMap;

use lignin_format::{manifest::FileState, CommitVersion, FileId};

use crate::{
    alloc::Pinned,
    table::{trim_plan, Link},
};

/// What one segment holds, as one read of the page table found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentSpace {
    /// The segment.
    pub file: FileId,
    /// How a manifest written when the read began would have named the
    /// segment.
    pub state: FileState,
    /// Whether a writer of this session had the segment when the read
    /// began. A segment that has a writer is not cleaned: blocks are still
    /// appended to it.
    pub has_writer: bool,
    /// The bytes of its blocks: from the end of its file header to where
    /// its blocks end. The footer of a sealed segment is not counted.
    pub block_bytes: u64,
    /// The bytes of the blocks that a link of the page table points to,
    /// frames included.
    pub live_bytes: u64,
    /// How many such blocks there are.
    pub live_blocks: u64,
    /// Those of the live bytes that a version pin alone keeps: their links
    /// would be trimmed if nothing were pinned, and are not trimmed while
    /// the pins are as they are (`page-table.md` T11). They are the blocks
    /// of the page versions that a pin can see and that a reader of the
    /// latest version is not given.
    pub pinned_bytes: u64,
    /// Whether the page table points into the segment no more and it only
    /// waits to be deleted: for every operation that was running when that
    /// was found to end, for a table checkpoint that does not point into
    /// it, or for a checkpoint that is being created to let go of the
    /// files.
    pub retired: bool,
}

impl SegmentSpace {
    /// The bytes of the blocks that no link points to. A reader is given
    /// none of them at any version that can be asked for.
    pub fn dead_bytes(&self) -> u64 {
        self.block_bytes.saturating_sub(self.live_bytes)
    }
}

/// What the segments of a store hold: the result of the cleaner's
/// accounting ([`Cleaner::space`](super::Cleaner::space)).
///
/// **A block is live while a link of the page table points to it**, and
/// dead otherwise (`transactions.md` CL1). The table keeps the link of a
/// block for as long as a reader on a pinned version or on the latest one
/// can be given the block, so a version pin keeps the blocks of the page
/// versions it can see live, and [`Self::pinned_bytes`] says how many.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Space {
    /// The segments, in the order of their ids.
    pub segments: Vec<SegmentSpace>,
    /// The oldest pinned version the read went by.
    pub oldest_pin: Option<CommitVersion>,
}

impl Space {
    fn sum(&self, of: impl Fn(&SegmentSpace) -> u64) -> u64 {
        self.segments.iter().map(of).sum()
    }

    /// The bytes of all blocks of all segments.
    pub fn block_bytes(&self) -> u64 {
        self.sum(|segment| segment.block_bytes)
    }

    /// The bytes of the blocks a link points to.
    pub fn live_bytes(&self) -> u64 {
        self.sum(|segment| segment.live_bytes)
    }

    /// The bytes of the blocks no link points to.
    pub fn dead_bytes(&self) -> u64 {
        self.sum(SegmentSpace::dead_bytes)
    }

    /// The live bytes that a version pin alone keeps
    /// (`transactions.md` PN7).
    pub fn pinned_bytes(&self) -> u64 {
        self.sum(|segment| segment.pinned_bytes)
    }

    /// The bytes of the blocks of the segments that only wait to be
    /// deleted.
    pub fn retired_bytes(&self) -> u64 {
        self.sum(|segment| match segment.retired {
            true => segment.block_bytes,
            false => 0,
        })
    }

    /// The dead bytes in a hundred of all block bytes: the dead space of
    /// the store's segments. 0 for a store with no block.
    pub fn dead_percent(&self) -> f64 {
        percent(self.dead_bytes(), self.block_bytes())
    }

    /// What the segment `file` holds.
    pub fn segment(&self, file: FileId) -> Option<&SegmentSpace> {
        let at = self
            .segments
            .binary_search_by_key(&file, |segment| segment.file);
        at.ok().map(|at| &self.segments[at])
    }
}

/// What the value log holds
/// ([`Cleaner::value_space`](super::Cleaner::value_space)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValueSpace {
    /// The value-log files in the store.
    pub files: u64,
    /// The bytes of their values: from the end of each file header to the
    /// end of the file as a manifest written now would name it.
    pub bytes: u64,
    /// The bytes of the values that a cell of the latest version points
    /// to.
    pub live_bytes: u64,
    /// The bytes of the closed files that hold no live value and wait to
    /// be deleted: for the operations that were running when they were
    /// emptied, for a pin on a version that still points into them, or
    /// for a checkpoint that holds the files. They are dead, and no
    /// cleaning gives them back.
    pub waiting_bytes: u64,
}

impl ValueSpace {
    /// The bytes of the values that no cell of the latest version points
    /// to.
    pub fn dead_bytes(&self) -> u64 {
        self.bytes.saturating_sub(self.live_bytes)
    }

    /// The dead bytes in a hundred of all bytes of values.
    pub fn dead_percent(&self) -> f64 {
        percent(self.dead_bytes(), self.bytes)
    }
}

fn percent(part: u64, whole: u64) -> f64 {
    match whole {
        0 => 0.0,
        whole => part as f64 * 100.0 / whole as f64,
    }
}

/// Whether `part` is more than `percent` in a hundred of `whole`.
pub(super) fn is_over(part: u64, whole: u64, percent: u8) -> bool {
    u128::from(part) * 100 > u128::from(whole) * u128::from(percent)
}

/// Whether `part` is at least `percent` in a hundred of `whole`, and not
/// nothing.
pub(super) fn is_at_least(part: u64, whole: u64, percent: u8) -> bool {
    part != 0 && u128::from(part) * 100 >= u128::from(whole) * u128::from(percent)
}

/// The blocks that links point to, by segment, as a read of the page table
/// adds them up.
#[derive(Debug, Default)]
pub(super) struct Live {
    segments: BTreeMap<FileId, (u64, u64, u64)>,
    /// Which links of the chain in hand a trim removes now, and which it
    /// would remove with nothing pinned.
    goes: Vec<bool>,
    unpinned: Vec<bool>,
}

impl Live {
    /// Counts the links of `chain`, the whole chain of one page, oldest
    /// first. `pinned` is the versions that pins are on, and `latest` the
    /// latest version. A link is kept by a pin alone if a trim removes it
    /// once nothing is pinned and does not remove it now
    /// (`page-table.md` T11).
    pub(super) fn chain(&mut self, chain: &[Link], pinned: &Pinned, latest: CommitVersion) {
        let bound = latest.max(pinned.from());
        // With one link, or with no pin below the latest version, a pin
        // keeps nothing that a trim with none removes.
        let pins = chain.len() > 1 && (!pinned.below().is_empty() || pinned.from() < bound);
        if pins {
            trim_plan(chain, pinned, &mut self.goes);
            trim_plan(chain, &Pinned::from_oldest(bound), &mut self.unpinned);
        }
        for (at, link) in chain.iter().enumerate() {
            let Some(location) = link.location() else {
                continue;
            };
            let (bytes, blocks, kept) = self.segments.entry(location.file).or_default();
            *bytes += u64::from(location.len);
            *blocks += 1;
            if pins && self.unpinned[at] && !self.goes[at] {
                *kept += u64::from(location.len);
            }
        }
    }

    /// The live bytes, the live blocks and the bytes a pin alone keeps of
    /// the segment `file`.
    pub(super) fn of(&self, file: FileId) -> (u64, u64, u64) {
        self.segments.get(&file).copied().unwrap_or_default()
    }
}
