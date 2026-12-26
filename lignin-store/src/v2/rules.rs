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
}

impl Rule {
    /// Every rule.
    pub const ALL: [Self; 5] = [
        Self::Reserved,
        Self::FreePlaces,
        Self::HeldTables,
        Self::ManifestLast,
        Self::KnownKinds,
    ];

    /// The rule's name, as a run of the campaign is told it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::FreePlaces => "free-places",
            Self::HeldTables => "held-tables",
            Self::ManifestLast => "manifest-last",
            Self::KnownKinds => "known-kinds",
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
