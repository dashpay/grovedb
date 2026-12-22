//! The pinned versions by which chains may be trimmed, for write-back's
//! trims and for the cleaner's: one rule, kept in one place.

use std::collections::VecDeque;

use lignin_format::CommitVersion;

use crate::alloc::{Epoch, Pinned, Pins};

/// How many answers about the pinned versions wait for their operations
/// at once. An answer that has no room is not kept: a later call asks
/// again.
pub(super) const MAX_BOUNDS: usize = 8;

/// The pinned versions by which chains may be trimmed: an answer about the
/// pins that no running operation reads against.
///
/// A trim of the page table removes the links that no reader can be given
/// (`page-table.md` T11), and the pins are not every reader. An operation
/// that holds no pin reads the latest version of its beginning under its
/// guard, which the answer's bound can have passed since, and a link it
/// has not looked up yet is no location it has read (`transactions.md`
/// RD4, PN5): were the chain of a page that a commit superseded or freed
/// meanwhile trimmed by the pins alone, the operation would find no
/// version of the page, or another one. So an answer about the pins is
/// used only with an epoch of its own, as a file that is retired is
/// (PN6): once every operation guard of before that epoch is released.
/// An operation that begins later reads the latest version of its
/// beginning, which is the answer's bound or a later one.
///
/// **Each answer is narrowed by the one before it** ([`Pinned::meet`]),
/// so a version that one answer rules out stays ruled out by every answer
/// after it: a version that a reader had announced and did not keep can
/// show in what the pins say later though an earlier answer had ruled it
/// out, and both are true. An answer that differs from the last one, by
/// what it rules out or by its bound, is given an epoch if it has room
/// to wait, and one that is given none is not used ([`Self::ask`]).
#[derive(Debug, Default)]
pub(crate) struct TrimBound {
    /// Answers about the pinned versions, each with the epoch that was
    /// started once it was given: every pin is as it says, and it waits
    /// for the operations that held a guard when that epoch began. Each
    /// rules out what the one before it rules out.
    waiting: VecDeque<(Epoch, Pinned)>,
    /// The last of those answers whose operations have ended: neither a
    /// version pin nor a running operation reads what it calls unseen.
    at: Option<Pinned>,
    /// How many answers have become that one: what tells it from the one
    /// before it.
    turn: u64,
}

impl TrimBound {
    /// Returns the pinned versions by which chains may be trimmed now,
    /// with a number that goes up each time they are another answer, or
    /// `None` while no such answer is known.
    ///
    /// It asks `versions` for the pinned versions and narrows the answer
    /// by the last one it asked with. If the result differs from that
    /// one, and fewer than [`MAX_BOUNDS`] answers wait, it starts an
    /// epoch and keeps the answer with it: the last answer again, or one
    /// that has no room, starts none. Then it asks for the oldest
    /// guard, and every answer whose epoch that guard has reached is
    /// ready: the last answer that became ready is returned.
    pub(crate) fn ask<P: Pins + ?Sized>(&mut self, versions: &P) -> Option<(&Pinned, u64)> {
        let mut answer = Pinned::from_oldest(CommitVersion::EMPTY);
        versions.pinned(&mut answer);
        let last = self
            .waiting
            .back()
            .map(|(_, last)| last)
            .or(self.at.as_ref());
        // The last answer again is worth no epoch.
        let differs = last.is_none_or(|last| {
            answer.meet(last);
            answer != *last
        });
        if differs && self.waiting.len() < MAX_BOUNDS {
            self.waiting.push_back((versions.next_epoch(), answer));
        }
        let oldest_guard = versions.oldest_guard();
        while let Some((_, answer)) = self
            .waiting
            .pop_front_if(|(epoch, _)| *epoch <= oldest_guard)
        {
            self.at = Some(answer);
            self.turn += 1;
        }
        self.at.as_ref().map(|at| (at, self.turn))
    }

    /// How many answers wait for their operations.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.len()
    }
}
