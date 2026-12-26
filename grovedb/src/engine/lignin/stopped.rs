//! Where a group says that a write stopped below an element, and the
//! pending marks that the engine keeps by it (`transactions.md` SC9,
//! `tree-layout.md` T3).
//!
//! From grove version 6 a write of GroveDB stops at a stop point: it
//! writes the Merk it changed and not the element that hosts it, and a
//! finalize rewrites that element later (`docs/lignindb/stop-points.md`).
//! GroveDB keeps what such a write left in a record of the subtree's own
//! meta column, the boundary of the subtree
//! (`crate::propagation::record`), and stages every change of that record
//! in the batch of the write that makes it, through a handle that was
//! opened by the path of the subtree and so names the element that hosts
//! it. The engine reads the change where the group is applied, as it
//! reads a pending-drop record there ([`behind`](super::behind)):
//!
//! - **A group that puts a boundary as stopped leaves the cell of the host
//!   behind**: the roots that the cell points at are those of before the
//!   write. The host is marked pending before the group is applied, so
//!   that neither this write nor a later one follows them, and the mark is
//!   taken back where the transaction refuses the group. A subtree whose
//!   boundary says so already has its host marked. A tree that keeps its
//!   data flat has no root for a cell to point at, and its host is not
//!   marked.
//! - **In a group of more than one batch, a Merk that the group stops at
//!   is one whose element a later write names it in**, as the Merk that
//!   the first batch of a partial batch writes is named by the second
//!   ([`enter`](super::enter)): the group is not refused because none of
//!   its batches puts the element's node.
//! - **A group that puts a boundary as carried puts the node of the host
//!   too**: a finalize rewrote the element. The node names every Merk the
//!   element hosts ([`LigninSettled::host`]), so that its cell points at
//!   the roots the directory has, and the mark is taken off once the
//!   group is applied.
//! - **A group that removes a boundary takes the mark off its host** once
//!   it is applied: the element was removed or written over, with the
//!   subtree and what was left of the write that stopped at it.
//!
//! A mark is a pair of a subtree and a key, and the engine keeps it for a
//! key that holds no node as for any other: nothing takes it off but the
//! group that says so.
//!
//! On grove versions 1 to 5 no boundary is ever written, and a group is
//! applied as it was before this look.

use std::collections::{BTreeMap, BTreeSet};

use grovedb_costs::cost_model::Keyspace;
use grovedb_merk::store::lignin::{
    LigninHost, LigninNodeStore, LigninOutcome, LigninSettled, LigninSubtree, LigninView,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, Error, FlatStore};

use super::{
    enter::{hosting_of, Hosting},
    error::{failed, merk_error},
    over::prefix_under,
};
use crate::propagation::record::{Boundary, BOUNDARY_KEY};

/// The element under a key of a subtree.
type Host = ([u8; 32], Vec<u8>);

/// What a group says of stop points.
#[derive(Debug, Default)]
pub(super) struct Stops {
    /// The Merks that the group stops at: no batch of it writes the
    /// element of one, whose node names the Merk again at the finalize.
    pub(super) stopping: BTreeSet<[u8; 32]>,
    /// The hosts that the group leaves behind and that are not marked.
    behind: Vec<Host>,
    /// The hosts that the group rewrites after a carry, each with the
    /// Merks its element hosts.
    pub(super) carried: Vec<LigninHost>,
    /// The hosts whose mark is taken off once the group is applied.
    caught_up: Vec<Host>,
}

impl Stops {
    /// Whether the group says nothing of stop points.
    pub(super) fn says_nothing(&self) -> bool {
        self.stopping.is_empty()
            && self.behind.is_empty()
            && self.carried.is_empty()
            && self.caught_up.is_empty()
    }
}

/// The prefix of the subtree at `path`.
fn prefix_of(path: &[Vec<u8>]) -> [u8; 32] {
    let segments: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
    build_prefix(SubtreePath::from(segments.as_slice())).value
}

fn boundary(bytes: &[u8]) -> Result<Boundary, Error> {
    Boundary::decode(bytes).map_err(|error| failed(format!("a group of batches: {error}")))
}

/// Whether the transaction holds a boundary of the subtree `prefix` that
/// says a write stopped at it and that no finalize carried: its host is
/// marked. One that says it was carried is of a host whose mark was taken
/// off with the group that put it so.
fn stopped_before(view: LigninView<'_>, prefix: [u8; 32]) -> Result<bool, Error> {
    let handle = LigninNodeStore::read_only(view, LigninSubtree::alone(prefix));
    match handle.meta().get(BOUNDARY_KEY).value? {
        Some(held) => {
            let held = boundary(&held)?;
            Ok(held.stopped && !held.carried)
        }
        None => Ok(false),
    }
}

/// What `parts` say of stop points, read before the group is applied.
pub(super) fn look(view: LigninView<'_>, parts: &[LigninSettled]) -> Result<Stops, Error> {
    // What the group leaves of the boundary of each subtree: the last
    // part that holds an outcome for the record says.
    let mut left: BTreeMap<[u8; 32], (&LigninHost, Option<&[u8]>)> = BTreeMap::new();
    for part in parts {
        for subtree in part.written() {
            let Some(host) = &subtree.host else {
                continue;
            };
            let held = part.held(Keyspace::Meta, &subtree.prefix);
            for (_, outcome) in held.filter(|(key, _)| *key == BOUNDARY_KEY) {
                let put = match outcome {
                    LigninOutcome::Put(value) => value,
                    LigninOutcome::Removed => None,
                };
                left.insert(subtree.prefix, (host, put));
            }
        }
    }
    let mut stops = Stops::default();
    for (prefix, (host, put)) in left {
        let at = (host.subtree, host.key.clone());
        let Some(put) = put else {
            stops.caught_up.push(at);
            continue;
        };
        let put = boundary(put)?;
        let keeps_a_merk =
            (put.left.as_ref()).is_some_and(|left| !left.tree_type.uses_non_merk_data_storage());
        if put.carried {
            let own = host.hosted.first().copied().unwrap_or(prefix);
            let hosted = match hosting_of(view, parts, host, own)? {
                Hosting::Many(hosted) => hosted.into_iter().map(|(merk, _)| merk).collect(),
                Hosting::One(Some(tree)) if !tree.uses_non_merk_data_storage() => vec![own],
                Hosting::One(_) | Hosting::Nothing => Vec::new(),
            };
            if !hosted.is_empty() {
                stops.carried.push(LigninHost {
                    subtree: host.subtree,
                    key: host.key.clone(),
                    hosted,
                });
            }
            stops.caught_up.push(at);
        } else if put.stopped && keeps_a_merk {
            stops.stopping.insert(prefix);
            if !stopped_before(view, prefix)? {
                stops.behind.push(at);
            }
        }
    }
    Ok(stops)
}

/// What each element on the way up from a Merk that the group stops at
/// hosts, by position, as the group leaves the element: the element that
/// hosts the Merk of the host, and so on up to the root of the grove. A
/// batch that holds the hosts of the Merks it stops at
/// ([`LigninSettled::hold_hosts`]) puts again nodes of the Merks above
/// them, and a node of the batch that hosts such a Merk names it. An
/// element that the group removes, and one that is no tree, hosts nothing
/// that is said here. The path of a Merk is the one its handle was
/// opened by; a Merk whose handle was told none has nothing said above
/// it.
pub(super) fn above(
    view: LigninView<'_>,
    parts: &[LigninSettled],
    stopping: &BTreeSet<[u8; 32]>,
) -> Result<Vec<LigninHost>, Error> {
    let mut said: BTreeMap<Host, LigninHost> = BTreeMap::new();
    for merk in stopping {
        let Some(path) = parts.iter().find_map(|part| part.path(merk)) else {
            continue;
        };
        // The Merk at `path[..depth]` is hosted by the element under
        // `path[depth - 1]` of the Merk at `path[..depth - 1]`.
        for depth in (1..path.len()).rev() {
            let (key, above) = (&path[depth - 1], &path[..depth - 1]);
            let at = (prefix_of(above), key.clone());
            if said.contains_key(&at) {
                break;
            }
            let own = prefix_under(above, key);
            let host = LigninHost {
                subtree: at.0,
                key: key.clone(),
                hosted: vec![own],
            };
            let hosted = match hosting_of(view, parts, &host, own)? {
                Hosting::Many(hosted) => hosted.into_iter().map(|(merk, _)| merk).collect(),
                Hosting::One(Some(tree)) if !tree.uses_non_merk_data_storage() => vec![own],
                Hosting::One(_) | Hosting::Nothing => continue,
            };
            said.insert(at, LigninHost { hosted, ..host });
        }
    }
    Ok(said.into_values().collect())
}

impl Stops {
    /// Marks the hosts that the group leaves behind, before the group is
    /// applied.
    pub(super) fn fall_behind(&self, view: LigninView<'_>) -> Result<(), Error> {
        for (set, (subtree, key)) in self.behind.iter().enumerate() {
            let marked = view.set_pending(subtree, key, true).map_err(merk_error);
            #[cfg(test)]
            let marked = marked.and_then(|()| match super::fails_to_mark(set) {
                true => Err(failed("a test has no host marked")),
                false => Ok(()),
            });
            if let Err(error) = marked {
                // The group is not applied: the marks that were set for it
                // are taken back, this one too where it was set.
                for (subtree, key) in &self.behind[..=set] {
                    let _ = view.set_pending(subtree, key, false);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    /// Takes the marks of [`Self::fall_behind`] back: the transaction took
    /// nothing of the group.
    pub(super) fn refused(&self, view: LigninView<'_>) -> Result<(), Error> {
        for (subtree, key) in &self.behind {
            view.set_pending(subtree, key, false).map_err(merk_error)?;
        }
        Ok(())
    }

    /// Takes the mark off every host that the group named again or took
    /// away, once the group is applied.
    pub(super) fn applied(&self, view: LigninView<'_>) -> Result<(), Error> {
        #[cfg(test)]
        if !self.caught_up.is_empty() && super::fails_to_take_a_mark_off() {
            return Err(failed("a test has no mark taken off"));
        }
        for (subtree, key) in &self.caught_up {
            view.set_pending(subtree, key, false).map_err(merk_error)?;
        }
        Ok(())
    }
}
