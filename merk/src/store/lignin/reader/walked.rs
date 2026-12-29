//! What a walk over a whole view makes: the fringe of a view that keeps
//! none (`docs/lignindb/v2-reader.md`, Q34), and the Merks of a view by
//! the prefixes of their subtrees (Q37).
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
    seam::{Hosts, Hung, Named, Names, Stop},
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

/// What fails the making of the Merks of a view by their prefixes: two
/// of them under one prefix.
pub const TWICE: &str = "two Merks of a view are under one prefix";

/// The Merks of one view by the prefixes of their subtrees
/// (`docs/lignindb/v2-reader.md`, Q37): each that an element hosts, as
/// its host's record names it, and each that no element hosts, as the
/// entry of its namespace does.
///
/// It is of one view and is good for no other: a commit moves a Merk's
/// root to another place.
#[derive(Clone)]
pub struct ByPrefix<M> {
    /// In the order of the prefixes.
    merks: Vec<([u8; 32], Hung<M>)>,
}

impl<M> std::fmt::Debug for ByPrefix<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let merks = self.merks.len();
        f.debug_struct("ByPrefix").field("merks", &merks).finish()
    }
}

impl<M> ByPrefix<M> {
    /// The Merk of the subtree under `prefix`, where the view has one.
    pub fn get(&self, prefix: &[u8; 32]) -> Option<&Hung<M>> {
        let at = self.merks.binary_search_by(|(held, _)| held.cmp(prefix));
        at.ok().map(|at| &self.merks[at].1)
    }

    /// How many Merks it holds.
    pub fn len(&self) -> usize {
        self.merks.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.merks.is_empty()
    }

    /// The Merks in the order of their prefixes.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8; 32], &Hung<M>)> {
        self.merks.iter().map(|(prefix, hung)| (prefix, hung))
    }

    /// The bytes of memory that it holds.
    pub fn bytes(&self) -> usize {
        self.merks.capacity() * std::mem::size_of::<([u8; 32], Hung<M>)>()
    }
}

/// The Merks of the view of `lower` by their prefixes: one pass over
/// the entries among the namespaces, and one walk over the hosts from
/// the Merk that no element hosts.
///
/// A Merk that hangs below one which no host leads to and which is not
/// the root Merk is not among them: no path is known that leads there.
pub fn by_prefix<L: Hosts>(
    lower: &mut L,
    names: &mut dyn Names,
) -> Result<ByPrefix<L::Merk>, Stop> {
    let mut merks = Vec::new();
    // What an entry names: a Merk that no element hosts. The root Merk
    // is one, and so is a subtree under an element that is no tree.
    let mut behind = None;
    loop {
        let last = lower.entries(behind.as_ref(), PIECE, &mut |named| {
            merks.extend(named.unhosted.map(|hung| (named.prefix, hung)));
            Ok(true)
        })?;
        match last {
            Some(last) => behind = Some(last),
            None => break,
        }
    }
    // What a host's record names. A subtree under an element that is no
    // tree is shown with what its entry says, and is held already.
    if let Some(root) = Root::base(lower)? {
        let mut walk = Walk::new(root);
        loop {
            let ended = walk.piece(lower, names, PIECE, &mut |shown| {
                if !shown.under {
                    merks.push((shown.prefix, shown.hung.clone()));
                }
                Ok(())
            })?;
            if ended {
                break;
            }
        }
    }
    merks.sort_unstable_by_key(|(prefix, _)| *prefix);
    if merks.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Stop::Failed(refused(TWICE)));
    }
    merks.shrink_to_fit();
    Ok(ByPrefix { merks })
}
