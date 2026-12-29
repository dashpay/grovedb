//! The fringe of a view that keeps none, made by a walk
//! (`docs/lignindb/v2-reader.md`, Q33).
//!
//! The namespaces of a view are those that its hosts lead to and those
//! that have an entry among the namespaces. The walk over the hosts
//! knows of each Merk the generations above it and whether it has a
//! node; an entry knows the columns that hold flat records of its
//! namespace, and its Merk where no element hosts it. A fringe is made
//! of both.
//!
//! The entries come in the order of their prefixes, so the outermost of
//! each line and end among them are known after one pass, and no more of
//! them are held than a fringe keeps, or one of each end where it keeps
//! none. The walk over the hosts then says each Merk it comes to with
//! what those entries add to it, and what is left of the entries
//! afterwards is a namespace that no host led to: the root Merk, or one
//! that no element hosts.

use std::collections::BTreeMap;

use lignin_format::v2::{rows::End, Generation};
use lignin_tree::fringe::{Fringe, OnLines, LINES};

use super::{
    super::refused,
    hosts::{Root, Walk},
    seam::{Hosts, Named, Names, Stop},
};

/// How many records a piece of the walk reads, and how many entries a
/// pass shows.
pub(super) const PIECE: usize = 4096;

/// The lines that hold a record of the namespace of an entry: those of
/// its columns, and the data line where its Merk has a node.
fn lines_of<M>(named: &Named<M>) -> OnLines {
    let has_node = (named.unhosted.as_ref()).is_some_and(|hung| hung.has_node);
    let [data, aux, _, meta] = named.lines;
    OnLines([data || has_node, aux, meta])
}

/// The fringe of the view of `lower`, each of whose ends keeps `length`
/// prefixes.
pub fn fringe<L: Hosts>(
    lower: &mut L,
    names: &mut dyn Names,
    length: usize,
) -> Result<Fringe, Stop> {
    // The outermost prefixes of each line and end that the entries name:
    // one of each end at the least, since a fringe of no length is still
    // told which of its lines hold a record.
    let mut outermost = Fringe::new(length.max(1));
    let mut behind = None;
    loop {
        let last = lower.entries(behind.as_ref(), PIECE, &mut |named| {
            outermost.see(&named.prefix, &[], lines_of(&named));
            Ok(true)
        })?;
        match last {
            Some(last) => behind = Some(last),
            None => break,
        }
    }
    let mut named: BTreeMap<[u8; 32], OnLines> = BTreeMap::new();
    for (at, line) in LINES.iter().enumerate() {
        let sides = [End::Low, End::High].map(|end| outermost.side(*line, end));
        for (prefix, _) in sides.into_iter().flatten().flat_map(|side| side.kept()) {
            named.entry(*prefix).or_default().0[at] = true;
        }
    }

    // The Merks that the hosts lead to, each with what its entry adds.
    let mut fringe = Fringe::new(length);
    let mut above = Vec::new();
    if let Some(root) = Root::base(lower)? {
        let mut walk = Walk::new(root);
        loop {
            let ended = walk.piece(lower, names, PIECE, &mut |shown| {
                let mut on = named.remove(&shown.prefix).unwrap_or_default();
                on.0[0] |= shown.hung.has_node;
                if on.any() {
                    above.clear();
                    for generation in shown.above {
                        let generation = Generation::new(*generation);
                        above.push(generation.ok_or_else(|| {
                            Stop::Failed(refused("a host states a generation that is none"))
                        })?);
                    }
                    fringe.see(&shown.prefix, &above, on);
                }
                Ok(())
            })?;
            if ended {
                break;
            }
        }
    }
    // What no host led to has no namespace above it.
    for (prefix, on) in named {
        fringe.see(&prefix, &[], on);
    }
    Ok(fringe)
}
