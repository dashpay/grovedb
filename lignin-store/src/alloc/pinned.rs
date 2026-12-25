//! The versions that pins are on: the answer to the fourth question a
//! reclaimer may ask ([`Pins::pinned`](super::Pins::pinned)), and the exact
//! test of `transactions.md` PV3 on it.

use lignin_format::CommitVersion;

/// The versions that version pins are on, and the version from which every
/// later pin comes.
///
/// **What an answer says:** every pin that was held when it was given, and
/// every pin that is taken later, is on one of the versions of
/// [`Self::below`], or on [`Self::from`] or a later version. That stays
/// true: a pin is taken on the latest published version of its moment,
/// which never goes down, and a pin that is given back takes nothing away
/// from it. An answer can name a version that no pin is on any more, and
/// one that a reader announced and did not keep. It then says less than it
/// could, and nothing false.
///
/// An answer that knows the oldest pin alone has no version below
/// [`Self::from`] ([`Self::from_oldest`]), and its test is the simple one
/// of PV3: nothing that was superseded at or below the oldest pin is
/// needed.
///
/// Like the oldest pin, an answer speaks of pins only. An operation that
/// holds no pin reads the latest version of its beginning under its guard
/// (PN5), so whoever reclaims by an answer starts an epoch after it was
/// given and waits for the guards of before that epoch, as for the oldest
/// pin (PN6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    /// Ascending, each once, each below `from`.
    below: Vec<CommitVersion>,
    from: CommitVersion,
}

impl Pinned {
    /// The answer of whoever knows the oldest pin alone: no pin is below
    /// `oldest`, and any version from it on may be pinned.
    pub const fn from_oldest(oldest: CommitVersion) -> Self {
        Self {
            below: Vec::new(),
            from: oldest,
        }
    }

    /// Makes this the answer [`Self::from_oldest`] gives, and keeps the
    /// room it has for versions.
    pub fn reset(&mut self, from: CommitVersion) {
        self.below.clear();
        self.from = from;
    }

    /// Notes a pin on `version`. A version at or above [`Self::from`] is
    /// covered by it and is not kept.
    pub fn add(&mut self, version: CommitVersion) {
        if version >= self.from {
            return;
        }
        if let Err(at) = self.below.binary_search(&version) {
            self.below.insert(at, version);
        }
    }

    /// The version from which every later pin comes: the latest published
    /// version when the answer was given, or the oldest pin for an answer
    /// that knows no more. A pin that is not on a version of
    /// [`Self::below`] is on this version or a later one.
    pub fn from(&self) -> CommitVersion {
        self.from
    }

    /// The pinned versions below [`Self::from`], ascending, each once.
    pub fn below(&self) -> &[CommitVersion] {
        &self.below
    }

    /// The oldest version a pin can be on, *H* of PN3: what
    /// [`Pins::oldest_pin`](super::Pins::oldest_pin) answers.
    pub fn oldest(&self) -> CommitVersion {
        self.below.first().copied().unwrap_or(self.from)
    }

    /// Whether a pin is, or can come to be, on `version`.
    pub fn holds(&self, version: CommitVersion) -> bool {
        version >= self.from || self.below.binary_search(&version).is_ok()
    }

    /// Narrows this answer by `other`, an answer about the pins of the
    /// same keeper that was given earlier or later: afterwards a version
    /// may be pinned by this answer only if it may be by both.
    ///
    /// Each of the two is true of every pin that was held when the later
    /// one was given and of every pin that is taken after that, so what
    /// both say is true of those pins as well. It is never less than
    /// either says: a version that one of them rules out stays ruled out.
    pub fn meet(&mut self, other: &Self) {
        let from = self.from.max(other.from);
        let mut below: Vec<CommitVersion> = (self.below.iter())
            .chain(&other.below)
            .copied()
            .filter(|pin| *pin < from && self.holds(*pin) && other.holds(*pin))
            .collect();
        below.sort_unstable();
        below.dedup();
        self.below = below;
        self.from = from;
    }

    /// The exact test of PV3: whether a pin can see what was born at
    /// `born` and superseded at `superseded`, with `None` for what nothing
    /// has superseded. It is seen by a pin on a version *s* with `born` ≤
    /// *s* < `superseded`, and such a pin is, or can come to be, where
    /// `superseded` is above [`Self::from`] or a version of
    /// [`Self::below`] lies in that range.
    ///
    /// What this calls unseen no pin sees, now or later. A reclaimer still
    /// waits for the operations that were running when it asked (PN6).
    pub fn sees(&self, born: CommitVersion, superseded: Option<CommitVersion>) -> bool {
        let Some(superseded) = superseded else {
            return true;
        };
        if superseded > self.from {
            return true;
        }
        let first = self.below.partition_point(|pinned| *pinned < born);
        self.below
            .get(first)
            .is_some_and(|pinned| *pinned < superseded)
    }
}
