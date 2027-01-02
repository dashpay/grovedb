//! What stands after the commits of a group, decided from what the
//! commits state and from what the pages name, with no view of the
//! session and no prefix.
//!
//! A commit states, in the entries of the log
//! (`docs/lignindb/v2-log.md`): the nodes that it wrote, each behind
//! the entry of its Merk; the entry of a Merk that no element hosts,
//! and the removal of that entry's row; and the drop record of a Merk.
//! The record of a node names the Merks that it hosts by their
//! generations. That is all the fold reads.
//!
//! **A Merk stands** where it is the base Merk, or has its entry among
//! the namespaces, or is named in the record of a node that is not
//! removed, in a Merk that stands. The record of a node is the newest
//! whole record that a commit of the group states of it; where the
//! commits state hashes of it alone, it is the record that its cell in
//! the pages has. So a Merk is held to its host by generation and
//! node: a Merk that another took the prefix of is another Merk, and
//! what was said of it is not said of the one that stands there now.
//!
//! **A Merk that stands no more** is under a drop record, where one
//! names it or a Merk that its hosts lead to, or under nothing. The
//! commit that took it states the top alone: the removal of the node
//! that hosted it, the record of that node without it, the removal of
//! its entry, or its drop record. Every Merk below follows from the
//! hosts, in as many steps as it lies deep, and only the Merks that
//! the commits of the group name are asked.

#![cfg_attr(not(debug_assertions), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet};

/// What an entry of a node says of what the node hosts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Told<G> {
    /// Its whole record: the Merks that it hosts, by their place.
    Record(Vec<G>),
    /// Hashes alone: it hosts what the entry before says, or its cell.
    Change,
    /// It is removed.
    Removed,
}

/// One thing that a commit states.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Said<G, N> {
    /// An entry of `node`, behind the entry of the Merk `merk`.
    Node {
        /// The Merk that the node is of.
        merk: G,
        /// The node.
        node: N,
        /// What the entry says.
        told: Told<G>,
    },
    /// The entry of a Merk among the namespaces: no element hosts it.
    Entry(G),
    /// The row of that entry is removed.
    EntryGone(G),
    /// The drop record of a Merk.
    Dropped(G),
}

/// What the pages name, asked for a node of which the commits state no
/// whole record, and for a Merk of whose entry they say nothing.
pub(super) trait Named<G, N> {
    /// The Merks that the cell of `node` hosts, or `None` where the
    /// pages have no record of the node.
    fn hosted(&self, node: N) -> Option<Vec<G>>;
    /// Whether `merk` has an entry among the namespaces.
    fn entered(&self, merk: G) -> bool;
}

/// What became of a Merk that the commits name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Stood<G> {
    /// It stands.
    Stands,
    /// It stands no more, under the drop record of this Merk: itself,
    /// or one that its hosts lead to.
    Under(G),
    /// It stands no more, and no root of the group leads to it.
    Nothing,
}

/// Why the commits are no group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Unfolded<G, N> {
    /// A node is stated behind the entries of two Merks.
    TwoMerks(N),
    /// Hashes are stated of a node that has no record: none that a
    /// commit states, and none in the pages.
    NoRecord(N),
    /// Two nodes that are not removed name one Merk.
    TwoHosts(G),
    /// The hosts of a Merk lead back to it.
    Circle(G),
}

/// The commits of a group, folded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Folded<G, N> {
    /// The newest entry of each node that the commits state, with its
    /// Merk: a whole record where one was stated, also under hashes
    /// that a later commit stated.
    pub(super) nodes: BTreeMap<N, (G, Told<G>)>,
    /// The node that hosts a Merk, and the Merk of that node, for each
    /// Merk that a node of the group names and that is not removed.
    pub(super) hosts: BTreeMap<G, (G, N)>,
    /// The entries among the namespaces that the commits put, and with
    /// `false` those whose row they removed.
    pub(super) entries: BTreeMap<G, bool>,
    /// The Merks that the commits state a drop record of.
    pub(super) dropped: BTreeSet<G>,
    /// What became of each Merk that the commits name: by an entry of
    /// a node of it, by a whole record that names it as hosted, by its
    /// entry, or by its drop record.
    pub(super) stood: BTreeMap<G, Stood<G>>,
}

impl<G: Ord + Copy, N> Folded<G, N> {
    /// What became of `merk`, where the commits say it: of a Merk that
    /// they name, and of one that a record which they state whole
    /// names, by the Merk of the node that hosts it. `None` of a Merk
    /// that no commit of the group says anything of.
    pub(super) fn of(&self, merk: G) -> Option<Stood<G>> {
        let named = self.stood.get(&merk);
        let hosted = || self.stood.get(&self.hosts.get(&merk)?.0);
        named.or_else(hosted).copied()
    }
}

/// Folds the commits of a group, in their order, over what the pages
/// name. `base` is the base Merk, where the commits or the pages name
/// one.
pub(super) fn fold<G, N, P>(
    base: Option<G>,
    commits: &[Vec<Said<G, N>>],
    pages: &P,
) -> Result<Folded<G, N>, Unfolded<G, N>>
where
    G: Ord + Copy,
    N: Ord + Copy,
    P: Named<G, N>,
{
    let mut nodes: BTreeMap<N, (G, Told<G>)> = BTreeMap::new();
    let mut entries = BTreeMap::new();
    let mut dropped = BTreeSet::new();
    let mut named = BTreeSet::new();
    for said in commits.iter().flatten() {
        match said {
            Said::Node { merk, node, told } => {
                named.insert(*merk);
                // A Merk that a whole record names as hosted is named
                // by the commits, also where a later entry of the node
                // names it no more: it is asked what became of it.
                if let Told::Record(hosted) = told {
                    named.extend(hosted.iter().copied());
                }
                let newest = match (nodes.get(node), told) {
                    (Some((of, _)), _) if of != merk => return Err(Unfolded::TwoMerks(*node)),
                    // Hashes say nothing of what the node hosts: the
                    // record before them holds.
                    (Some((_, before @ Told::Record(_))), Told::Change) => before.clone(),
                    (_, told) => told.clone(),
                };
                nodes.insert(*node, (*merk, newest));
            }
            Said::Entry(merk) => {
                named.insert(*merk);
                entries.insert(*merk, true);
            }
            Said::EntryGone(merk) => {
                named.insert(*merk);
                entries.insert(*merk, false);
            }
            Said::Dropped(merk) => {
                named.insert(*merk);
                dropped.insert(*merk);
            }
        }
    }
    // Each Merk is held to the one node that names it and stays.
    let mut hosts: BTreeMap<G, (G, N)> = BTreeMap::new();
    for (node, (merk, told)) in &nodes {
        let hosted = match told {
            Told::Record(hosted) => hosted.clone(),
            Told::Change => pages.hosted(*node).ok_or(Unfolded::NoRecord(*node))?,
            Told::Removed => continue,
        };
        for below in hosted {
            if hosts.insert(below, (*merk, *node)).is_some() {
                return Err(Unfolded::TwoHosts(below));
            }
        }
    }
    let stood = stood_of(base, &named, &hosts, &entries, &dropped, pages)?;
    Ok(Folded {
        nodes,
        hosts,
        entries,
        dropped,
        stood,
    })
}

/// What became of each Merk of `named`, by the hosts, the entries and
/// the drop records that the commits state.
fn stood_of<G, N, P>(
    base: Option<G>,
    named: &BTreeSet<G>,
    hosts: &BTreeMap<G, (G, N)>,
    entries: &BTreeMap<G, bool>,
    dropped: &BTreeSet<G>,
    pages: &P,
) -> Result<BTreeMap<G, Stood<G>>, Unfolded<G, N>>
where
    G: Ord + Copy,
    P: Named<G, N>,
{
    let mut stood = BTreeMap::new();
    for merk in named {
        // From the Merk up through its hosts, to the first of which
        // the answer is known.
        let mut way = Vec::new();
        let mut at = *merk;
        let answer = loop {
            if let Some(known) = stood.get(&at) {
                break *known;
            }
            if way.contains(&at) {
                return Err(Unfolded::Circle(at));
            }
            way.push(at);
            if Some(at) == base {
                break Stood::Stands;
            }
            if dropped.contains(&at) {
                break Stood::Under(at);
            }
            let entered = entries.get(&at).copied();
            if entered.unwrap_or_else(|| pages.entered(at)) {
                break Stood::Stands;
            }
            match hosts.get(&at) {
                Some((above, _)) => at = *above,
                None => break Stood::Nothing,
            }
        };
        for passed in way {
            stood.insert(passed, answer);
        }
    }
    Ok(stood)
}

/// The commits of a group, taken one by one: what [`fold`] makes of
/// all of them at once, kept so that a commit costs by what it states.
/// A debug build holds what it says to the view after every commit.
#[derive(Debug, Clone)]
pub(super) struct Folding<G, N> {
    /// The newest entry of each node, as [`Folded::nodes`].
    nodes: BTreeMap<N, (G, Told<G>)>,
    /// What each node that is not removed hosts by its newest entry.
    hosted_by: BTreeMap<N, Vec<G>>,
    /// As [`Folded::hosts`].
    hosts: BTreeMap<G, (G, N)>,
    entries: BTreeMap<G, bool>,
    dropped: BTreeSet<G>,
    named: BTreeSet<G>,
}

impl<G: Ord + Copy, N: Ord + Copy> Folding<G, N> {
    /// No commit yet.
    pub(super) const fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            hosted_by: BTreeMap::new(),
            hosts: BTreeMap::new(),
            entries: BTreeMap::new(),
            dropped: BTreeSet::new(),
            named: BTreeSet::new(),
        }
    }

    /// Takes what one commit states, over what the pages name.
    pub(super) fn take<P: Named<G, N>>(
        &mut self,
        said: &[Said<G, N>],
        pages: &P,
    ) -> Result<(), Unfolded<G, N>> {
        let mut stated: BTreeSet<N> = BTreeSet::new();
        for said in said {
            match said {
                Said::Node { merk, node, told } => {
                    self.named.insert(*merk);
                    if let Told::Record(hosted) = told {
                        self.named.extend(hosted.iter().copied());
                    }
                    let newest = match (self.nodes.get(node), told) {
                        (Some((of, _)), _) if of != merk => return Err(Unfolded::TwoMerks(*node)),
                        (Some((_, before @ Told::Record(_))), Told::Change) => before.clone(),
                        (_, told) => told.clone(),
                    };
                    // What the node hosts is asked again only where
                    // its newest entry says something else than the
                    // one before: hashes behind hashes, or behind a
                    // whole record, leave it as it is.
                    let before = self.nodes.insert(*node, (*merk, newest));
                    if before.as_ref() != self.nodes.get(node) {
                        stated.insert(*node);
                    }
                }
                Said::Entry(merk) => {
                    self.named.insert(*merk);
                    self.entries.insert(*merk, true);
                }
                Said::EntryGone(merk) => {
                    self.named.insert(*merk);
                    self.entries.insert(*merk, false);
                }
                Said::Dropped(merk) => {
                    self.named.insert(*merk);
                    self.dropped.insert(*merk);
                }
            }
        }
        // What the nodes that the commit states host is made anew:
        // each lets go of what it hosted, and then each takes what its
        // newest entry names.
        for node in &stated {
            for merk in self.hosted_by.remove(node).unwrap_or_default() {
                if self.hosts.get(&merk).is_some_and(|(_, by)| by == node) {
                    self.hosts.remove(&merk);
                }
            }
        }
        for node in &stated {
            let Some((merk, told)) = self.nodes.get(node) else {
                continue;
            };
            let hosted = match told {
                Told::Record(hosted) => hosted.clone(),
                Told::Change => pages.hosted(*node).ok_or(Unfolded::NoRecord(*node))?,
                Told::Removed => continue,
            };
            for below in &hosted {
                if self.hosts.insert(*below, (*merk, *node)).is_some() {
                    return Err(Unfolded::TwoHosts(*below));
                }
            }
            self.hosted_by.insert(*node, hosted);
        }
        Ok(())
    }

    /// What became of each Merk that the commits taken so far name, as
    /// [`Folded::stood`].
    pub(super) fn stood<P: Named<G, N>>(
        &self,
        base: Option<G>,
        pages: &P,
    ) -> Result<BTreeMap<G, Stood<G>>, Unfolded<G, N>> {
        stood_of(
            base,
            &self.named,
            &self.hosts,
            &self.entries,
            &self.dropped,
            pages,
        )
    }

    /// The node that hosts each Merk, as [`Folded::hosts`].
    pub(super) const fn hosts(&self) -> &BTreeMap<G, (G, N)> {
        &self.hosts
    }
}
