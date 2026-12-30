//! What a commit changes of where Merks stand and of what hosts them.
//!
//! A commit first makes what stands after it: the Merk under each
//! prefix that it changes, or that nothing stands there ([`After`]).
//! [`changes`] holds that against the view before the commit and gives
//! one list: each Merk that stood and stands no more, that stands and
//! did not, and that another node hosts, or the same node at another
//! place. What the commit states of standing and of hosts is made from
//! this list, and the view that the commit publishes is laid from the
//! same [`After`]: the statement and the view have one source.
//!
//! What a batch listed while it was applied (what a move left, what a
//! drop took) is kept for the conflict rule, and for what the batch
//! alone knows of a Merk that this list names: the root that a drop
//! found. Nothing is decided from those lists.
//!
//! A Merk is asked for by its generation. A move brings a Merk under
//! another prefix with its generation, so the node that hosts a Merk
//! is named by the Merk that the node is in, by its generation, with
//! the key of the node and the place. A Merk that a move carries below
//! the moved one hangs under the same node before and after, and is no
//! change.

use std::{collections::BTreeMap, sync::Arc};

use lignin_tree::layer::Generation;

use super::stands::Standing;
use crate::txn::Subtree;

/// What stands after a commit, under each prefix where the commit
/// changes it. The view that the commit publishes is laid from it.
#[derive(Debug, Default)]
pub(super) struct After {
    /// The Merk under a prefix from the commit on, or `None` where
    /// nothing stands there. A later entry of a prefix stands for an
    /// earlier one.
    pub(super) stands: Vec<(Subtree, Option<Arc<Standing>>)>,
}

impl After {
    /// What the commit lays under `subtree`, or `None` where it lays
    /// nothing there.
    pub(super) fn under(&self, subtree: Subtree) -> Option<&Option<Arc<Standing>>> {
        let laid = (self.stands.iter().rev()).find(|(prefix, _)| *prefix == subtree);
        laid.map(|(_, merk)| merk)
    }
}

/// The node that hosts a Merk: the Merk that the node is in, by its
/// generation, the key of the node, and the place of the hosted Merk
/// among those of the node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostNode {
    pub(super) of: Generation,
    pub(super) key: Box<[u8]>,
    pub(super) position: u8,
}

/// A Merk as one view has it.
#[derive(Debug, Clone)]
pub(super) struct Stands {
    /// The prefix that it stands under.
    pub(super) subtree: Subtree,
    pub(super) merk: Arc<Standing>,
    /// The node that hosts it: `None` of a Merk that no element hosts,
    /// and of one under whose host's prefix nothing stands.
    pub(super) host: Option<HostNode>,
}

/// A Merk under a prefix that a commit lays, or under a name that it
/// leaves.
#[derive(Debug, Clone)]
pub(super) struct Change {
    pub(super) merk: Generation,
    /// As the view before the commit has it, where it stood.
    pub(super) before: Option<Stands>,
    /// As the view after the commit has it, where it stands.
    pub(super) after: Option<Stands>,
}

impl Change {
    /// Whether the commit changes where the Merk stands or what hosts
    /// it: it stood and stands no more, it stands and did not, or
    /// another node hosts it, or the same node at another place.
    pub(super) fn changes(&self) -> bool {
        match (&self.before, &self.after) {
            (Some(before), Some(after)) => before.host != after.host,
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
        }
    }
}

/// The Merks under the prefixes that a commit lays and under the names
/// that it leaves, by their generations.
#[derive(Debug, Default)]
pub(super) struct Changes {
    all: BTreeMap<Generation, Change>,
}

impl Changes {
    /// The Merks of which the commit changes where they stand or what
    /// hosts them, in the order of their generations. A Merk of the
    /// list that stands after the commit as it stood before it, under
    /// the same prefix and the same host, is not among them:
    /// [`Self::after`] answers for it.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Change> {
        self.all.values().filter(|change| change.changes())
    }

    /// The prefix under which the Merk of `merk` stands after the
    /// commit, for a Merk of the list: `Some(None)` where it stands no
    /// more. `None` of a Merk that the commit neither lays nor leaves,
    /// which stands as it did.
    pub(super) fn after(&self, merk: Generation) -> Option<Option<Subtree>> {
        let change = self.all.get(&merk)?;
        Some(change.after.as_ref().map(|after| after.subtree))
    }
}

/// Holds what stands after a commit against the view before it.
///
/// `committed` gives the Merk that stands under a prefix for the view
/// before the commit. `under_left_names` are the Merks that stand for
/// that view and that are, or are below, a Merk whose name the commit
/// leaves: what a drop, a clear or a move took, with everything below
/// it, whether a batch named it or not. `stands_after` says of a Merk
/// that the commit leaves neither its name nor a name above it.
pub(super) fn changes(
    after: &After,
    committed: &dyn Fn(Subtree) -> Option<Arc<Standing>>,
    under_left_names: Vec<(Subtree, Arc<Standing>)>,
    stands_after: &dyn Fn(&Standing) -> bool,
) -> Changes {
    let mut all: BTreeMap<Generation, Change> = BTreeMap::new();
    if after.stands.is_empty() && under_left_names.is_empty() {
        return Changes { all };
    }
    let of = |all: &mut BTreeMap<Generation, Change>, merk: Generation| {
        let none = Change {
            merk,
            before: None,
            after: None,
        };
        let _ = all.entry(merk).or_insert(none);
    };
    // Before the commit: what stands under each prefix that the commit
    // lays, and what stands under a name that it leaves.
    let host_before = |merk: &Standing| {
        let host = merk.host.as_ref()?;
        Some(HostNode {
            of: committed(host.subtree)?.generation,
            key: host.key.clone(),
            position: host.position,
        })
    };
    let laid =
        (after.stands.iter()).filter_map(|(subtree, _)| Some((*subtree, committed(*subtree)?)));
    for (subtree, merk) in laid.chain(under_left_names) {
        let (generation, host) = (merk.generation, host_before(&merk));
        of(&mut all, generation);
        if let Some(change) = all.get_mut(&generation) {
            // A Merk stands under one prefix.
            debug_assert!(
                (change.before.as_ref()).is_none_or(|known| known.subtree == subtree),
                "the Merk of the {generation:?} stood under two prefixes for the view before the \
                 commit"
            );
            change.before = Some(Stands {
                subtree,
                merk,
                host,
            });
        }
    }
    // After it: what the commit lays, where it stands. The Merk that
    // the node of a host is in is the one that the commit lays under
    // the host's prefix, or else the one that stood there and stands
    // still.
    let host_after = |merk: &Standing| {
        let host = merk.host.as_ref()?;
        let above = match after.under(host.subtree) {
            Some(laid) => laid.clone(),
            None => committed(host.subtree),
        };
        Some(HostNode {
            of: above.filter(|above| stands_after(above))?.generation,
            key: host.key.clone(),
            position: host.position,
        })
    };
    for (at, (subtree, laid)) in after.stands.iter().enumerate() {
        let later = &after.stands[at + 1..];
        if later.iter().any(|(prefix, _)| prefix == subtree) {
            continue;
        }
        let Some(merk) = laid.as_ref().filter(|merk| stands_after(merk)) else {
            continue;
        };
        let (generation, host) = (merk.generation, host_after(merk));
        of(&mut all, generation);
        if let Some(change) = all.get_mut(&generation) {
            change.after = Some(Stands {
                subtree: *subtree,
                merk: Arc::clone(merk),
                host,
            });
        }
    }
    Changes { all }
}
