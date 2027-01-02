//! A write that moves nothing: every cell it names keeps its length, and
//! every pointer in those cells names what it named.
//!
//! A hash update is such a write, and so is one that gives a node a value
//! of the stored length it has: no cell arrives or leaves, and no page
//! gains or loses a byte. The placement rules of
//! `docs/lignindb/tree-layout.md`, sections 5 to 8, have nothing of such a
//! write to place, so it is made where the cells are, with no plan (F6).
//!
//! # Which write is one
//!
//! [`apply`] makes a write here that
//!
//! - deletes no node and lets go of no root;
//! - names a cell for every node, each cell once, under the key the cell
//!   has;
//! - names by no pointer a node that it does not have;
//! - states for every cell a feature, an aggregate in each link and a value
//!   of the stored length the cell has for it, and a link on the sides the
//!   cell has one;
//! - keeps the hosted roots of every cell, or states as many as the cell
//!   has;
//! - names by every link and hosted-root pointer the cell that the
//!   pointer names in the pages, and by every root pointer the root
//!   that it named;
//! - points at no cell twice, and at none by a root pointer and a cell;
//! - names by every root pointer that is not anchored a node of the write
//!   whose cell is marked as the root of its fragment, or nothing;
//! - reaches every one of its nodes from one that none of them points at;
//! - writes no cell that hosts a Merk and is behind
//!   ([`Pages::host_is_behind`]).
//!
//! A write that is not one of these is left as it is and planned: the
//! plan is what refuses a write that states a tree wrongly, with the
//! error it has for that.
//!
//! # What it reads
//!
//! The cells the write names, and no other cell. A planned write reads
//! cells that the write does not name where it measures a fragment, and
//! refuses the write if one of them names no cell or closes a circle
//! ([`WriteError::NoNode`](super::WriteError::NoNode),
//! [`WriteError::TwoPointers`](super::WriteError::TwoPointers)). A write
//! that is made here reads none of them.
//!
//! # What it changes
//!
//! Each cell is brought to what the write says part by part: the feature,
//! the value hash, the key-value hash, each link, the value. A part that
//! is what the write says is not written. The cells of one page are
//! changed in one step, in the order of the write. The report has the
//! handle of every node, and the used bytes of each page that was opened
//! for the write are noted as hints.
//!
//! The tests hold a write that is made here to what its plan makes of a
//! copy of the pages, where that plan carries nothing (`tests::grove`).
//!
//! # What it leaves to a later write
//!
//! A planned write applies L1 and M1 to every fragment it holds
//! (`tree-layout.md` 6.1 and section 7), whatever it changed in them. A
//! write that is made here carries nothing: the fragments it holds are as
//! they were, and those rules are applied to them by the next write that
//! is planned and holds them.

use std::collections::{BTreeMap, HashMap, HashSet};

use lignin_format::{
    tree_page::{HashField, Side},
    CellAddress, PageId,
};

use super::{
    apply::{cell_value, node_mut, put_value, tree_link},
    error::FragmentError,
    pages::{used_bytes, Hints, Pages, Values},
    report::Report,
    write::{HostedWrite, NodeWrite, Target, Write},
};
use crate::{
    mixing::Mixing,
    node::{ChangeSink, NodeError, NodeMut, NodeRef},
};

/// The cell a pointer of `write` names, if any, where it is one the pages
/// had before the write. `kept` is what the pointer names in the pages.
/// `None` for a pointer to a node that the write does not have: the plan
/// refuses it.
fn named(
    write: &Write<'_>,
    target: Target,
    kept: Option<CellAddress>,
) -> Option<Option<CellAddress>> {
    match target {
        Target::Kept => Some(kept),
        Target::At(address) => Some(Some(address)),
        Target::Node(node) => write.nodes.get(node).map(|node| node.at),
    }
}

/// Whether a pointer that the write states as `stated` names what it names
/// in the pages, `kept`.
fn stays(write: &Write<'_>, stated: Option<Target>, kept: Option<CellAddress>) -> bool {
    match stated {
        None => kept.is_none(),
        Some(target) => named(write, target, kept) == Some(kept),
    }
}

/// Whether `node` leaves the cell `old` its length and what its pointers
/// name. `pointed` takes the cells that `old` points at.
fn keeps(
    write: &Write<'_>,
    node: &NodeWrite<'_>,
    old: &NodeRef<'_>,
    pointed: &mut Vec<CellAddress>,
) -> bool {
    if old.key() != node.key || old.feature().len() != node.feature.len() {
        return false;
    }
    for (side, link) in Side::BOTH.into_iter().zip([node.left, node.right]) {
        match (old.link(side), link) {
            (None, None) => {}
            (Some(old), Some(link)) => {
                let same = old.aggregate.len() == link.aggregate.len()
                    && stays(write, Some(link.child), Some(old.child));
                if !same {
                    return false;
                }
                pointed.push(old.child);
            }
            _ => return false,
        }
    }
    let stored = old.hosted_roots();
    match node.hosted {
        HostedWrite::Keep => pointed.extend(stored.flatten()),
        HostedWrite::Set(roots) => {
            if roots.len() != stored.len() {
                return false;
            }
            for (root, old) in roots.iter().zip(stored) {
                if !stays(write, *root, old) {
                    return false;
                }
                pointed.extend(old);
            }
        }
    }
    cell_value(node.value).is_none_or(|value| value.stored_len() == old.value().stored_len())
}

/// Whether every node leads, parent by parent, to one that has none.
/// `parent` has for each node the node that points at it.
fn rooted(parent: &[Option<usize>]) -> bool {
    let mut led = vec![false; parent.len()];
    let mut path = Vec::new();
    for node in 0..parent.len() {
        let mut at = node;
        path.clear();
        while !led[at] {
            path.push(at);
            match parent[at] {
                None => break,
                Some(_) if path.len() > parent.len() => return false,
                Some(above) => at = above,
            }
        }
        for at in path.drain(..) {
            led[at] = true;
        }
    }
    true
}

/// Brings a cell whose pointers stay to what `node` says: every part that
/// is not what the write says is written, and no other.
fn sync<S: ChangeSink, V: Values>(
    cell: &mut NodeMut<'_, '_, S>,
    node: &NodeWrite<'_>,
    values: &mut V,
) -> Result<(), NodeError> {
    // Each change below is of one field, so the cell as it is now says
    // what each field was before the changes that come before it.
    let (feature, value_hash, kv_hash, links) = {
        let now = cell.node();
        let links = [(Side::Left, node.left), (Side::Right, node.right)].map(|(side, link)| {
            let (link, old) = link.zip(now.link(side))?;
            let fits = old.heights == link.heights
                && old.child_key_len == link.child_key_len
                && old.aggregate == link.aggregate;
            Some((link, old.child, fits, old.hash == link.hash))
        });
        (
            now.feature() != node.feature,
            now.value_hash() != node.value_hash,
            now.kv_hash() != node.kv_hash,
            links,
        )
    };
    if feature {
        cell.set_feature(node.feature)?;
    }
    if value_hash {
        cell.set_hash(HashField::Value, node.value_hash)?;
    }
    if kv_hash {
        cell.set_hash(HashField::KeyValue, node.kv_hash)?;
    }
    for (side, link) in Side::BOTH.into_iter().zip(links) {
        match link {
            None | Some((_, _, true, true)) => {}
            Some((link, _, true, false)) => cell.set_hash(HashField::Child(side), link.hash)?,
            Some((link, child, false, _)) => cell.set_link(side, Some(tree_link(&link, child)))?,
        }
    }
    if let Some(value) = cell_value(node.value) {
        put_value(cell, value, values)?;
    }
    Ok(())
}

/// Makes `write` where its cells are, if it moves nothing (module
/// documentation), and reports it as a planned write is reported. Returns
/// `None`, with no page changed, for a write that is to be planned.
///
/// An error is one of the pages, and leaves them as an error in the
/// second step of a planned write does: between two states.
pub(super) fn apply<P: Pages, V: Values>(
    pages: &mut P,
    values: &mut V,
    hints: &mut Hints,
    write: &Write<'_>,
) -> Result<Option<Report>, FragmentError> {
    if !write.removed.is_empty() || !write.dropped.is_empty() {
        return Ok(None);
    }
    let mut cells: HashMap<CellAddress, usize, Mixing> = HashMap::default();
    let mut by_page: BTreeMap<PageId, Vec<(usize, CellAddress)>> = BTreeMap::new();
    for (index, node) in write.nodes.iter().enumerate() {
        let Some(at) = node.at else {
            return Ok(None);
        };
        if cells.insert(at, index).is_some() {
            return Ok(None);
        }
        by_page.entry(at.page()).or_default().push((index, at));
    }

    // What every cell holds is read before anything is changed.
    let mut pointed = Vec::new();
    let mut ends = Vec::with_capacity(write.nodes.len());
    let mut marked = vec![false; write.nodes.len()];
    let mut hosts = Vec::new();
    for (&id, nodes) in &by_page {
        let kept = pages.read(id, |view| {
            nodes.iter().all(|&(index, at)| {
                let node = &write.nodes[index];
                view.node(at.slot()).is_some_and(|old| {
                    if old.hosted_roots().len() > 0 {
                        hosts.push(at);
                    }
                    let kept = keeps(write, node, &old, &mut pointed);
                    marked[index] = old.is_fragment_root();
                    ends.push((index, pointed.len()));
                    kept
                })
            })
        })?;
        if !kept {
            return Ok(None);
        }
    }
    if hosts.into_iter().any(|host| pages.host_is_behind(host)) {
        return Ok(None);
    }

    // The nodes are a tree as the write states them: what the plan of a
    // write holds it to, by a pointer to a cell that has one and by a
    // circle of nodes.
    let mut once: HashSet<CellAddress, Mixing> = HashSet::default();
    let mut parent = vec![None; write.nodes.len()];
    let mut from = 0;
    for (index, end) in ends {
        for at in &pointed[from..end] {
            if !once.insert(*at) {
                return Ok(None);
            }
            if let Some(below) = cells.get(at) {
                parent[*below] = Some(index);
            }
        }
        from = end;
    }
    if !rooted(&parent) {
        return Ok(None);
    }
    let mut roots = Vec::with_capacity(write.roots.len());
    for root in write.roots {
        let now = root.was;
        if !stays(write, root.now, now) || now.is_some_and(|now| !once.insert(now)) {
            return Ok(None);
        }
        // To a plan, the root that a pointer names without anchoring it is
        // the root of its fragment, and the plan marks it so in a page
        // that the write changes. Here it is a node of the write that has
        // the mark.
        let free = now.filter(|_| !root.anchored);
        if free.is_some_and(|now| !cells.get(&now).is_some_and(|node| marked[*node])) {
            return Ok(None);
        }
        roots.push(now);
    }

    let mut handles = vec![None; write.nodes.len()];
    for (&id, nodes) in &by_page {
        let used = pages.write(id, |page| {
            for &(index, at) in nodes {
                let mut cell = node_mut(page, at)?;
                sync(&mut cell, &write.nodes[index], values)?;
                handles[index] = Some(cell.handle());
            }
            Ok(used_bytes(&page.view()))
        })?;
        hints.note(id, used);
    }
    let handle = |handle: Option<_>| handle.expect("every node of the write was written");
    Ok(Some(Report {
        nodes: handles.into_iter().map(handle).collect(),
        roots,
        ..Report::default()
    }))
}
