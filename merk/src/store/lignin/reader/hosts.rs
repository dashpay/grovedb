//! The walk over the hosts of one view: from a Merk down, every Merk
//! that hangs from a record, with the prefix of its subtree and the
//! generations of the subtrees above it.
//!
//! A record says what hangs from it, and with which generation. It holds
//! no prefix: a prefix is the hash of a whole path
//! (`grovedb_storage::prefix::build_prefix`), and the subtrees of an
//! element that hosts more than one are named by the upper half of a
//! grove alone ([`Names::hosted`]). So the walk carries the path and makes
//! each prefix where it comes to the host, with the names that its caller
//! hands it. It is said in the terms of the seam ([`Hosts`]) and names
//! nothing of a store, so a lower half can make it as well as an upper.
//!
//! # Its order
//!
//! Depth first. The hosts of a Merk come in the order of their keys. At
//! a host the walk shows every Merk that hangs from it, by its position,
//! and then goes down into those that have a node, the first position
//! first, before it goes on to the next host. A Merk at a later position
//! is walked with the path of its host, as the one at the first is.
//!
//! # What it reads
//!
//! Every record of a Merk once, and no value but that of a host of more
//! than one Merk, whose element names the others. No record says which of
//! the records below it are hosts: a Merk of a million items with three
//! trees among them is read whole.
//!
//! # Pieces
//!
//! [`Walk::piece`] ends when it has read as many records as it was
//! given, and the next piece goes on from there. [`Walk::place`] says
//! where that is: the keys of the hosts on the way down from the root of
//! the walk, each with the position that was gone into, and the key that
//! the walk is behind in the deepest Merk. [`Walk::at`] begins a walk at
//! such a place under any lower half: it goes down by those keys, with
//! one read by key for each. Where a key of the way holds no record, or
//! nothing hangs at its position, the walk goes on behind that key in
//! the Merk above. What the two pieces then show together where the
//! records changed between them is no rule of this walk.
//!
//! # Where it begins
//!
//! At any Merk whose path is known ([`Root`]), with the generations
//! above it as its caller gives them. The path is needed and no prefix
//! does instead: the prefixes below a Merk are hashes of paths that
//! begin with its own.
//!
//! # Rounds
//!
//! A generation is given to one subtree and never to another. So no way
//! down a grove holds a generation twice, however deep the grove is, and
//! a way that does is of hosts that lead in a round: the walk fails
//! there by name ([`ROUND`]). The way begins with the generations that
//! the root of the walk is given with: a host that names one of those
//! fails the walk too, and so does a root that is given with one twice.
//! The walk has no other bound of depth. The way is kept in memory, a
//! key and a few words for each tree on it, and each prefix is the hash
//! of its whole path, as it is for every read of a grove.
//!
//! # What it does not show
//!
//! Its root, and what no host leads to: a Merk that no element hosts,
//! and a namespace that holds flat records and no Merk. Each of those
//! has an entry among the namespaces, which a lower half shows in the
//! order of the prefixes (`Hosts::entries`).

use std::collections::HashSet;

use grovedb_path::SubtreePath;
use grovedb_storage::prefix::build_prefix;

use super::seam::{Hangs, Hosts, Hung, Names, Record, Scan, Stop};
use crate::Error;

/// What fails a walk whose hosts lead in a round.
pub const ROUND: &str = "the hosts lead in a round: a generation comes twice on one way";

fn fault(what: impl std::fmt::Display) -> Stop {
    Stop::Failed(Error::CorruptedData(format!(
        "the walk over the hosts: {what}"
    )))
}

fn prefix_of(path: &[Vec<u8>]) -> [u8; 32] {
    build_prefix(SubtreePath::from(path)).value
}

/// Where a walk begins.
#[derive(Debug, Clone)]
pub struct Root<M> {
    /// The Merk.
    pub merk: M,
    /// The path of its subtree.
    pub path: Vec<Vec<u8>>,
    /// The generations of the subtrees above it, the topmost first, and
    /// its own last.
    pub generations: Vec<u64>,
}

impl<M> Root<M> {
    /// The Merk that no element hosts, where the view has one.
    pub fn base<L: Hosts<Merk = M>>(lower: &mut L) -> Result<Option<Self>, Stop> {
        let named = lower.entry(&prefix_of(&[]))?;
        let hung = named.and_then(|named| named.unhosted);
        Ok(hung.map(|hung| Self {
            merk: hung.merk,
            path: Vec::new(),
            generations: vec![hung.generation],
        }))
    }
}

/// A Merk that the walk came to.
#[derive(Debug)]
pub struct Shown<'w, M> {
    /// The path of its host. It is the path of the Merk's own subtree
    /// where the Merk is at the first position.
    pub path: &'w [Vec<u8>],
    /// Which of its host's Merks it is, from 0.
    pub position: usize,
    /// Whether its host's element is no tree.
    pub under: bool,
    /// The prefix of its subtree.
    pub prefix: [u8; 32],
    /// The generations of the subtrees above it, the topmost that the
    /// root of the walk was given with first. The last is that of the
    /// Merk which holds its host.
    pub above: &'w [u64],
    /// The Merk as the lower half names it, with its generation.
    pub hung: &'w Hung<M>,
}

/// One host on the way down to where a piece ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The host's key.
    pub key: Vec<u8>,
    /// The position of the Merk that the walk is in or below.
    pub position: usize,
}

/// Where a piece of a walk ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// The hosts on the way down from the root of the walk.
    pub way: Vec<Step>,
    /// The key that the walk is behind in the Merk at the end of the
    /// way, or `None` before its first key.
    pub behind: Option<Vec<u8>>,
}

/// A Merk that hangs from a host, as the walk shows it.
struct Below<M> {
    position: usize,
    under: bool,
    prefix: [u8; 32],
    hung: Hung<M>,
}

/// What hangs from `host`, a record of `merk` whose own path is `path`.
fn below<L: Hosts>(
    lower: &mut L,
    names: &mut dyn Names,
    merk: &L::Merk,
    host: &L::Record,
    path: &[Vec<u8>],
) -> Result<Vec<Below<L::Merk>>, Stop> {
    let own = prefix_of(path);
    let merks = match lower.hangs(host)? {
        Hangs::Nothing => return Ok(Vec::new()),
        Hangs::Under => {
            // Found as a Merk that no element hosts is: by the entry of
            // its namespace.
            let hung = lower.entry(&own)?.and_then(|named| named.unhosted);
            let hung = hung.map(|hung| Below {
                position: 0,
                under: true,
                prefix: own,
                hung,
            });
            return Ok(hung.into_iter().collect());
        }
        Hangs::Merks(merks) => merks,
    };
    let prefixes: Vec<[u8; 32]> = match merks.len() {
        // The one Merk of a host is that of its own path.
        1 => vec![own],
        _ => {
            let value = lower.value(merk, host)?;
            names.hosted(value, own)?
        }
    };
    if merks.len() > prefixes.len() {
        return Err(fault(
            "a record hosts more Merks than its element has subtrees",
        ));
    }
    let hung = merks.into_iter().zip(prefixes).enumerate();
    let hung = hung.map(|(position, (hung, prefix))| Below {
        position,
        under: false,
        prefix,
        hung,
    });
    Ok(hung.collect())
}

/// A Merk that the walk is in.
struct Frame<M> {
    merk: M,
    /// Which of its host's Merks it is.
    position: usize,
    /// The key that the walk is behind in it.
    behind: Option<Vec<u8>>,
    /// The Merks at later positions of the same host that have a node,
    /// each with its position and its generation, the nearest last.
    later: Vec<(usize, M, u64)>,
}

/// A walk over the hosts below one Merk.
pub struct Walk<M> {
    /// The path of the Merk that the walk is in.
    path: Vec<Vec<u8>>,
    /// The generations down to that of the Merk that the walk is in.
    generations: Vec<u64>,
    /// The generations of the Merks on the way, those that the root was
    /// given with among them.
    on_the_way: HashSet<u64>,
    /// Whether the root was given with a generation twice: a way that is
    /// a round before its first step.
    round_above: bool,
    /// The Merks from the root of the walk down to the one it is in.
    frames: Vec<Frame<M>>,
    read: u64,
}

impl<M> std::fmt::Debug for Walk<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Walk")
            .field("path", &self.path)
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

impl<M> Walk<M> {
    /// A walk that begins before the first key of `root`. Where the
    /// root is given with a generation twice, each piece of it fails by
    /// name ([`ROUND`]).
    pub fn new(root: Root<M>) -> Self {
        let on_the_way: HashSet<u64> = root.generations.iter().copied().collect();
        let round_above = on_the_way.len() != root.generations.len();
        Self {
            path: root.path,
            generations: root.generations,
            on_the_way,
            round_above,
            frames: vec![Frame {
                merk: root.merk,
                position: 0,
                behind: None,
                later: Vec::new(),
            }],
            read: 0,
        }
    }

    /// A walk below `root` that goes on from `place`, where a piece of a
    /// walk below the same Merk ended.
    pub fn at<L: Hosts<Merk = M>>(
        lower: &mut L,
        names: &mut dyn Names,
        root: Root<M>,
        place: &Place,
    ) -> Result<Self, Stop> {
        let mut walk = Self::new(root);
        if walk.round_above {
            return Err(fault(ROUND));
        }
        for step in &place.way {
            let Some(frame) = walk.frames.last_mut() else {
                return Ok(walk);
            };
            // Whatever is found under the key, the walk in this Merk is
            // behind it.
            frame.behind = Some(step.key.clone());
            let found = lower.find(&frame.merk, walk.path.as_slice(), &step.key)?;
            let Some(host) = found else {
                return Ok(walk);
            };
            walk.path.push(step.key.clone());
            let hung = below(lower, names, &frame.merk, &host, &walk.path)?;
            if walk.enter(hung, step.position)? != Some(step.position) {
                return Ok(walk);
            }
        }
        if let Some(frame) = walk.frames.last_mut() {
            frame.behind.clone_from(&place.behind);
        }
        Ok(walk)
    }

    /// How many records the pieces of this walk read.
    pub fn read(&self) -> u64 {
        self.read
    }

    /// Where the walk is, or `None` where it has ended.
    pub fn place(&self) -> Option<Place> {
        let deepest = self.frames.last()?;
        // The root of the walk has no host on the way.
        let below = &self.frames[1..];
        let keys = &self.path[self.path.len() - below.len()..];
        let way = keys.iter().zip(below).map(|(key, frame)| Step {
            key: key.clone(),
            position: frame.position,
        });
        Some(Place {
            way: way.collect(),
            behind: deepest.behind.clone(),
        })
    }

    /// Goes down into the first of `hung` that has a node and is at
    /// `from` or a later position, and answers its position. Those behind
    /// it wait their turn. With none, the walk leaves the host, whose
    /// key is the last of the path.
    fn enter(&mut self, hung: Vec<Below<M>>, from: usize) -> Result<Option<usize>, Stop> {
        let down = hung.into_iter().filter_map(|below| {
            let goes = below.position >= from && below.hung.has_node;
            goes.then_some((below.position, below.hung.merk, below.hung.generation))
        });
        let mut later: Vec<(usize, M, u64)> = down.collect();
        later.reverse();
        let Some((position, merk, generation)) = later.pop() else {
            self.path.pop();
            return Ok(None);
        };
        if !self.on_the_way.insert(generation) {
            return Err(fault(ROUND));
        }
        self.generations.push(generation);
        self.frames.push(Frame {
            merk,
            position,
            behind: None,
            later,
        });
        Ok(Some(position))
    }

    /// Leaves the Merk that the walk is in, at its end: for the next
    /// Merk of the same host that waits, or for the Merk above.
    fn leave(&mut self) -> Result<(), Stop> {
        let Some(frame) = self.frames.last_mut() else {
            return Ok(());
        };
        if let Some((position, merk, generation)) = frame.later.pop() {
            frame.merk = merk;
            frame.position = position;
            frame.behind = None;
            if let Some(own) = self.generations.last_mut() {
                self.on_the_way.remove(own);
                *own = generation;
            }
            return match self.on_the_way.insert(generation) {
                true => Ok(()),
                false => Err(fault(ROUND)),
            };
        }
        self.frames.pop();
        // The root of the walk keeps its path and its generations.
        if !self.frames.is_empty() {
            self.path.pop();
            if let Some(own) = self.generations.pop() {
                self.on_the_way.remove(&own);
            }
        }
        Ok(())
    }

    /// Goes on with the walk and shows `visit` each Merk that it comes
    /// to, until it has read `most` records, and one where `most` is
    /// none. It answers whether the walk has ended.
    ///
    /// A walk whose piece failed, or whose `visit` did, is not gone on
    /// with.
    pub fn piece<L: Hosts<Merk = M>>(
        &mut self,
        lower: &mut L,
        names: &mut dyn Names,
        most: usize,
        visit: &mut dyn FnMut(Shown<'_, M>) -> Result<(), Stop>,
    ) -> Result<bool, Stop> {
        if self.round_above {
            return Err(fault(ROUND));
        }
        let mut may = most.max(1);
        while let Some(frame) = self.frames.last_mut() {
            if may == 0 {
                return Ok(false);
            }
            let (scan, read) = lower.next_host(&frame.merk, frame.behind.as_deref(), may)?;
            may = may.saturating_sub(read);
            self.read += read as u64;
            let host = match scan {
                Scan::Paused(_) if read == 0 => {
                    return Err(fault("a search for a host stopped with no record read"));
                }
                Scan::Paused(key) => {
                    frame.behind = Some(key);
                    continue;
                }
                Scan::End => {
                    self.leave()?;
                    continue;
                }
                Scan::Host(host) => host,
            };
            frame.behind = Some(host.key().to_vec());
            self.path.push(host.key().to_vec());
            let hung = below(lower, names, &frame.merk, &host, &self.path)?;
            for below in &hung {
                visit(Shown {
                    path: &self.path,
                    position: below.position,
                    under: below.under,
                    prefix: below.prefix,
                    above: &self.generations,
                    hung: &below.hung,
                })?;
            }
            self.enter(hung, 0)?;
        }
        Ok(true)
    }
}
