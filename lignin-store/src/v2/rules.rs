//! The rules of the store that a test can take out, one at a time.
//!
//! A rule that keeps a store whole across a crash is shown by a run that
//! fails without it. [`Rules`] is how the crash campaign and the model
//! tests take one out: the store asks [`Rules::holds`] at the place where
//! the rule is kept, and a store that was given [`Rules::ALL`] keeps every
//! one of them.
//!
//! This is a check and no API. Taking a rule out is possible only in the
//! tests of this crate and under the feature `planted`, which the test kit
//! switches on; without it [`Rules::holds`] is the constant `true`.

use std::fmt;

/// A rule of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Rule {
    /// A place that a session was given is given to no other.
    Reserved,
    /// A place is given out only where it is free.
    FreePlaces,
    /// A place that left the newest state of the table is not free while a
    /// state that is still held names it.
    HeldTables,
    /// The manifest of a making is the last thing it makes durable.
    ManifestLast,
    /// A record of a kind that this version does not give, in frames
    /// whose checksums hold, is no end of the journal: the store is
    /// refused, and nothing is cut.
    KnownKinds,
    /// The log is durable up to the commit a write-back covers before the
    /// record of the write-back is appended.
    LogFirst,
    /// The images of a write-back are durable before its record is
    /// appended.
    PagesFirst,
    /// The images of a load are durable before a commit can adopt them.
    LoadFirst,
    /// A durable manifest names a page file before a record names a place
    /// in it.
    FileNamedFirst,
    /// The table of a base is the one its last record left, without the
    /// pages that commits adopted since.
    BaseAsRecorded,
    /// The free map of a base is made from what its table and its own
    /// pages name, and not from the account of the running store.
    CleanFreeMap,
    /// The pages of a base are durable before the manifest names them.
    BasePagesFirst,
    /// No record that lies before the position of the base in the journal
    /// is applied.
    FromPosition,
    /// Only the commits above the covered one bring the pages they
    /// adopted: at and below it the table is the records'.
    AboveCovered,
    /// A file of the log is named no more only once a durable record
    /// covers every commit in it.
    LogCut,
    /// The file of the journal before a base is removed only once the
    /// manifest of the base is durable.
    JournalCut,
    /// The pages of the base in force keep their places until the
    /// manifest of the next base is durable.
    BaseKept,
    /// The log turns to a file only once a durable manifest names it.
    ReadyNamed,
    /// A sync of the log covers the files that the log turned from before
    /// the file that takes groups.
    BeforeFirst,
    /// A manifest names a file that the log turned from closed only once
    /// the file is durable to its end.
    ClosedOnceDurable,
    /// An open follows a start record only where it says the end of the
    /// file before it.
    StartGoesOn,
    /// A write-back frees no place that the table of a pin names.
    PinnedKept,
    /// A pin that is made takes back the places that its table names and
    /// that a record has freed.
    TakenBack,
    /// A pin that is released frees only what it alone held.
    ReleaseAlone,
    /// The pages of a pin's table are durable before the record of the
    /// pin is appended.
    PinPagesFirst,
    /// The log is durable up to the last commit before the record of a
    /// pin is appended.
    PinLogFirst,
    /// What the release of a pin frees is free only once the record of
    /// the release is durable.
    ReleaseDurable,
    /// A hole is made of a place only while the place is free.
    PunchFree,
    /// The marker of a checkpoint's pin is durable, with its name,
    /// before the record of the pin is appended.
    MarkerFirst,
    /// A checkpoint is given the names of its markers last: behind its
    /// manifest.
    NamesLast,
    /// A look releases the pin of a checkpoint only where its marker has
    /// one name, or says that the pin is released.
    OneName,
    /// A look releases the pin of a checkpoint only where it is given
    /// the guard of the marker alone.
    GuardAsked,
    /// A marker says that its pin is released, durably, before the
    /// record of the release is appended.
    ReleasedFirst,
    /// The store of a checkpoint opens only where its markers say that
    /// its pins are held.
    MarkersHold,
    /// The groups of the commits that no record covers are copied into
    /// the log of a checkpoint.
    GroupsCopied,
    /// The files of a checkpoint that is made of copies are durable
    /// before its manifest names them.
    CopySynced,
}

impl Rule {
    /// Every rule.
    pub const ALL: [Self; 36] = [
        Self::Reserved,
        Self::FreePlaces,
        Self::HeldTables,
        Self::ManifestLast,
        Self::KnownKinds,
        Self::LogFirst,
        Self::PagesFirst,
        Self::LoadFirst,
        Self::FileNamedFirst,
        Self::BaseAsRecorded,
        Self::CleanFreeMap,
        Self::BasePagesFirst,
        Self::FromPosition,
        Self::AboveCovered,
        Self::LogCut,
        Self::JournalCut,
        Self::BaseKept,
        Self::ReadyNamed,
        Self::BeforeFirst,
        Self::ClosedOnceDurable,
        Self::StartGoesOn,
        Self::PinnedKept,
        Self::TakenBack,
        Self::ReleaseAlone,
        Self::PinPagesFirst,
        Self::PinLogFirst,
        Self::ReleaseDurable,
        Self::PunchFree,
        Self::MarkerFirst,
        Self::NamesLast,
        Self::OneName,
        Self::GuardAsked,
        Self::ReleasedFirst,
        Self::MarkersHold,
        Self::GroupsCopied,
        Self::CopySynced,
    ];

    /// The rule's name, as a run of the campaign is told it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::FreePlaces => "free-places",
            Self::HeldTables => "held-tables",
            Self::ManifestLast => "manifest-last",
            Self::KnownKinds => "known-kinds",
            Self::LogFirst => "log-first",
            Self::PagesFirst => "pages-first",
            Self::LoadFirst => "load-first",
            Self::FileNamedFirst => "file-named-first",
            Self::BaseAsRecorded => "base-as-recorded",
            Self::CleanFreeMap => "clean-free-map",
            Self::BasePagesFirst => "base-pages-first",
            Self::FromPosition => "from-position",
            Self::AboveCovered => "above-covered",
            Self::LogCut => "log-cut",
            Self::JournalCut => "journal-cut",
            Self::BaseKept => "base-kept",
            Self::ReadyNamed => "ready-named",
            Self::BeforeFirst => "before-first",
            Self::ClosedOnceDurable => "closed-once-durable",
            Self::StartGoesOn => "start-goes-on",
            Self::PinnedKept => "pinned-kept",
            Self::TakenBack => "taken-back",
            Self::ReleaseAlone => "release-alone",
            Self::PinPagesFirst => "pin-pages-first",
            Self::PinLogFirst => "pin-log-first",
            Self::ReleaseDurable => "release-durable",
            Self::PunchFree => "punch-free",
            Self::MarkerFirst => "marker-first",
            Self::NamesLast => "names-last",
            Self::OneName => "one-name",
            Self::GuardAsked => "guard-asked",
            Self::ReleasedFirst => "released-first",
            Self::MarkersHold => "markers-hold",
            Self::GroupsCopied => "groups-copied",
            Self::CopySynced => "copy-synced",
        }
    }

    /// The rule with this name.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rule| rule.name() == name)
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Which rules a store keeps: all of them, or all but those a test took
/// out.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Rules {
    out: u64,
}

impl Rules {
    /// Every rule is kept.
    pub const ALL: Self = Self { out: 0 };

    /// Whether `rule` is kept.
    #[inline]
    pub const fn holds(&self, rule: Rule) -> bool {
        #[cfg(any(test, feature = "planted"))]
        {
            self.out & (1 << rule as u8) == 0
        }
        #[cfg(not(any(test, feature = "planted")))]
        {
            let _ = rule;
            true
        }
    }

    /// These rules without `rule`: a planted defect, for a run that must
    /// find it.
    #[cfg(any(test, feature = "planted"))]
    #[must_use]
    pub const fn without(self, rule: Rule) -> Self {
        Self {
            out: self.out | 1 << rule as u8,
        }
    }
}

impl fmt::Debug for Rules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let out = Rule::ALL.into_iter().filter(|rule| !self.holds(*rule));
        f.debug_struct("Rules")
            .field("out", &out.collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{Rule, Rules};

    #[test]
    fn every_rule_holds_until_it_is_taken_out() {
        assert_eq!(Rules::ALL, Rules::default());
        for rule in Rule::ALL {
            assert!(Rules::ALL.holds(rule), "{rule}");
            let without = Rules::ALL.without(rule);
            assert!(!without.holds(rule), "{rule}");
            for other in Rule::ALL.into_iter().filter(|other| *other != rule) {
                assert!(without.holds(other), "{rule} out, {other}");
            }
            assert_eq!(
                format!("{without:?}"),
                format!("Rules {{ out: [{rule:?}] }}")
            );
        }
        assert_eq!(format!("{:?}", Rules::ALL), "Rules { out: [] }");
    }

    #[test]
    fn a_rule_has_one_name() {
        for rule in Rule::ALL {
            assert_eq!(Rule::named(rule.name()), Some(rule));
            assert_eq!(rule.to_string(), rule.name());
        }
        assert_eq!(Rule::named("no such rule"), None);
        let mut names: Vec<_> = Rule::ALL.iter().map(|rule| rule.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Rule::ALL.len());
    }
}
