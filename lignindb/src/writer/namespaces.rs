//! The subtrees of the pages that the record of no host answers for.
//!
//! A subtree that stands is opened through the record of the element
//! that hosts it: the cell of that node names the root of each Merk the
//! element hosts. Some subtrees have no such record to be found by: a
//! Merk that no element hosts; a subtree whose Merk has no node, which
//! the cell of its host names no root for, and a subtree that keeps its
//! data as flat records is one of these; and a subtree whose host has
//! no node, or a node whose cell does not name it, as where the node
//! was removed and the subtree was left. These are few, and a session
//! is given all of them when it is opened.
//!
//! So a prefix that is none of them, and that the cell of its host does
//! not name, has no subtree in the pages: there is no third place where
//! one could be entered.

use std::collections::BTreeMap;

use super::stands::PagesEntry;
use crate::txn::Subtree;

/// The prefixes under which the pages hold a subtree that the record of
/// no host answers for, each with what the pages hold of it.
#[derive(Debug, Default)]
pub struct Namespaces(BTreeMap<Subtree, PagesEntry>);

impl Namespaces {
    /// In a test whose pages name every root of a hosted Merk in the
    /// cell of its host: those among `entered`, which is every subtree
    /// that the pages have entered, that have no host or no root.
    #[cfg(test)]
    pub(super) fn among(entered: impl IntoIterator<Item = (Subtree, PagesEntry)>) -> Self {
        let unanswered =
            |(_, entry): &(Subtree, PagesEntry)| entry.host.is_none() || entry.root_key.is_none();
        Self(entered.into_iter().filter(unanswered).collect())
    }

    /// These: `unanswered` is every subtree of the pages that the cell
    /// of no host answers for, each with what the pages hold of it, as
    /// whoever walked the pages found them.
    pub fn these(unanswered: impl IntoIterator<Item = (Subtree, PagesEntry)>) -> Self {
        Self(unanswered.into_iter().collect())
    }

    /// Takes out the ones that `left_out` names
    /// (`Session::leaving_out`).
    pub(super) fn leave_out(&mut self, left_out: impl Fn(&PagesEntry) -> bool) {
        self.0.retain(|_, entry| !left_out(entry));
    }

    /// How many they are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What the pages hold of the subtree under `subtree`, where it is
    /// one of them.
    pub(super) fn get(&self, subtree: Subtree) -> Option<&PagesEntry> {
        self.0.get(&subtree)
    }
}
