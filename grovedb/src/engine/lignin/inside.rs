//! The hosts that are behind inside a subtree that leaves
//! (`transactions.md` CV9, `tree-layout.md` D1).
//!
//! A subtree that is dropped keeps its cells in their pages until the
//! reclaimer takes them, and so does every Merk below it
//! (`tree-layout.md` D2). The walk of the reclaimer follows every pointer
//! it finds there, and so does the physical checker of the store.
//!
//! A host that a write stopped below holds pointers that are behind
//! ([`stopped`](super::stopped)): they name the roots of before the write,
//! of which one can be gone since, and another a root no more. While the
//! host is marked nothing follows them, and the finalize names the roots
//! again. A host inside a subtree that is dropped is never finalized:
//! GroveDB takes its boundary and its mark away once the element above
//! is removed (`stop-points.md`, section 3), and the cell of the host
//! would keep the pointers it has for good.
//!
//! So **before a group that drops a subtree is applied, every host inside
//! that subtree which is behind is written, by a write of its own that
//! names its Merks as the directory has them**
//! (`LigninNodeStore::name_hosted`): the node is put again with the value,
//! the feature, the hashes and the links it has, and its cell comes to
//! point at the roots of this moment, or at none for a Merk that holds no
//! node. The group writes nothing below a subtree that it drops
//! ([`gone`](super::gone)), so those are the roots that the drop leaves.
//!
//! - **Which hosts.** GroveDB keeps a mark for every subtree a write
//!   stopped at, in the meta column of the root subtree and under a key
//!   that begins with the path of the subtree
//!   (`crate::propagation::record::mark_key`). The marks strictly under
//!   the path of a dropped subtree are read as the transaction has them
//!   before the group. Each is of a subtree whose host is inside what
//!   leaves, and the host is behind where the boundary of the subtree says
//!   that a write stopped at it and that no finalize carried it, and the
//!   element of the host is a tree that keeps a Merk: what the engine
//!   marks a host by ([`stopped::look`](super::stopped::look)). A
//!   boundary that was given and that no write stopped at is of a host
//!   that names its roots, and a tree that keeps its data flat has no
//!   root for a cell to point at.
//! - **Which subtrees.** Those that the looks of the group found entered
//!   under a node that the group removes ([`gone`](super::gone)), and
//!   under an element that the group writes over a tree
//!   ([`over`](super::over)), each by the path that the handles of the
//!   group told for the Merk of that node; the looks state no drop under
//!   a node of a Merk whose path no handle told. A clear of a Merk is the
//!   removal of each of its nodes. A subtree that is dropped where a
//!   moved one goes ([`moved`](super::moved)) is a Merk with no node, and
//!   holds no host.
//! - **What is written.** The node of the host, and the node above it in
//!   its Merk; where the host is the root of its Merk, the element of that
//!   Merk as well, and so on up ([`restore::elements_above`]), as for a
//!   Merk that a restore hands over. It is no write of a record for the
//!   cost rules and is charged nothing, and nothing that GroveDB reads
//!   changes by it: not a value, not a hash, not a link.
//! - **A host that the store does not take the naming of fails the
//!   group**, with the store's refusal and nothing of the group applied:
//!   a key that holds no node, or an element whose first Merk is not
//!   entered under it (`LigninNodeStore::name_hosted`). A write that
//!   stopped at a subtree wrote it through a handle that names its
//!   element, so no operation of GroveDB leaves such a host.
//! - **The mark stays.** The host is behind in the engine's eyes until
//!   GroveDB takes its boundary away, in a group of its own after this
//!   one. Nothing is written between the two.
//! - **A group that is refused leaves the naming.** It is a write of the
//!   transaction, and goes with a rollback of it. A host that is named
//!   and marked points at the roots its Merks have, which a later write
//!   that stops below it leaves behind again as any other. A group that
//!   is looked for and applied once more names its hosts once more.
//!
//! On grove versions 1 to 5 no write stops and no mark is ever put: the
//! look reads nothing while no mark was put in the process
//! (`crate::propagation::a_mark_was_put`), and a group is applied as it
//! was before this look.

use std::collections::BTreeSet;

use grovedb_merk::store::lignin::{
    LigninHost, LigninNodeStore, LigninSettled, LigninSubtree, LigninView,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, Error, FlatStore, RawIterator};

use super::{
    enter::{element_read, hosting, Hosting},
    error::{failed, merk_error},
    named, restore, stopped, ROOT,
};
use crate::propagation::record::{mark_key, marked_path};

/// The paths of the subtrees strictly under `path` that have a mark of
/// GroveDB, as the transaction has the marks.
fn marked_inside(view: LigninView<'_>, path: &[Vec<u8>]) -> Result<Vec<Vec<Vec<u8>>>, Error> {
    #[cfg(test)]
    super::looked_for_marks_inside();
    let root = LigninNodeStore::read_only(view, LigninSubtree::alone(ROOT));
    let meta = root.meta();
    let mut cursor = FlatStore::cursor(&meta);
    let under = mark_key(path);
    cursor.seek(&under).unwrap();
    let mut marked = Vec::new();
    while cursor.valid().unwrap() {
        let Some(key) = cursor.key().unwrap() else {
            break;
        };
        if !key.starts_with(&under) {
            break;
        }
        let at =
            marked_path(key).map_err(|error| failed(format!("a group of batches: {error}")))?;
        if at.len() > path.len() {
            marked.push(at);
        }
        cursor.next().unwrap();
    }
    cursor.status()?;
    Ok(marked)
}

/// Names the Merks of the host of the subtree at `path` in its node, if
/// the host is behind.
fn name(view: LigninView<'_>, path: &[Vec<u8>]) -> Result<(), Error> {
    let Some((key, above)) = path.split_last() else {
        return Ok(());
    };
    let segments: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
    let own = build_prefix(SubtreePath::from(segments.as_slice())).value;
    if !stopped::stopped_before(view, own)? {
        return Ok(());
    }
    let above = SubtreePath::from(&segments[..above.len()]);
    let merk = named(above.clone(), true).value;
    let element = LigninHost {
        subtree: merk.prefix,
        key: key.clone(),
        hosted: vec![own],
    };
    // What the element hosts, as the transaction has the element: the
    // group writes nothing inside a subtree that it drops.
    let hosted: Vec<[u8; 32]> = match element_read(view, &element)? {
        Some(Some(read)) => match hosting(&read, own)? {
            Hosting::One(Some(tree_type)) if !tree_type.uses_non_merk_data_storage() => vec![own],
            Hosting::Many(hosted) => hosted.into_iter().map(|(prefix, _)| prefix).collect(),
            Hosting::One(_) | Hosting::Nothing => return Ok(()),
        },
        Some(None) | None => return Ok(()),
    };
    let elements = restore::elements_above(view, above, key)?;
    let handle = LigninNodeStore::immediate(view, merk);
    (handle.name_hosted(key, &hosted, &elements)).map_err(merk_error)?;
    #[cfg(test)]
    super::named_a_host_first();
    Ok(())
}

/// Names again the Merks of every host that is behind inside a subtree
/// which the group drops, before the group is applied (see the module
/// documentation). `under` are the nodes that the looks of the group found
/// such a subtree entered under, each by the subtree it is in and its key.
pub(super) fn name_first(
    view: LigninView<'_>,
    parts: &[LigninSettled],
    under: &BTreeSet<(&[u8; 32], &[u8])>,
) -> Result<(), Error> {
    // No transaction of the process has a mark: nothing is read.
    if !crate::propagation::a_mark_was_put() {
        return Ok(());
    }
    // A subtree that one look drops can be below one that the other
    // drops: a host is named once.
    let mut marked = BTreeSet::new();
    for (subtree, key) in under {
        let Some(path) = parts.iter().find_map(|part| part.path(subtree)) else {
            continue;
        };
        let mut dropped = path.to_vec();
        dropped.push(key.to_vec());
        marked.extend(marked_inside(view, &dropped)?);
    }
    for path in &marked {
        name(view, path)?;
    }
    Ok(())
}
