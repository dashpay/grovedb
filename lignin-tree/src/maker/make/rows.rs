//! The flat tree, changed by the rows of a group.
//!
//! Each row of a group is put into the leaf that its key leads to, or
//! taken out of it, and every page that changes is made once.
//!
//! - A page that holds too much becomes two, divided where the fuller
//!   of the two is least full, or three where two do not hold it, and
//!   the branch above is told what divides them. A leaf's divider is
//!   the shortest key that does.
//! - A page that lost an entry and is under half takes in the page
//!   behind it under the same branch, or goes into the one before it
//!   where it is the branch's last, if the two then fill no more than
//!   nine tenths. A leaf with no row and a branch with no separator
//!   always do: two branches that one page does not hold share out what
//!   they have, and the branch above them, which then has another key
//!   between them, is held to its room like any page that took a key.
//! - A root that is a branch with one child gives way to the child, and
//!   a root that is a leaf and loses its last row is given up: the tree
//!   has no page until a row comes.
//!
//! A row that is put with the bytes it has changes no page, unless its
//! value is longer than a leaf's entry holds: that lies in pages of its
//! own and is made again. Of the pages it had, the index pages are read,
//! so that every page of it is given up.

use lignin_format::v2::{
    flat::{self, FlatBranch, FlatLeaf},
    value::EntryValue,
    PageKind, PageNumber,
};
use lignin_store::v2::Pages;

use super::Layout;
use crate::maker::{
    error::MakeError,
    flat::{CHILD, DIRECTORY_ENTRY, LONG_HEAD, SUFFIX_LEN},
    values::{long_plan, Body},
};

/// A page of the flat tree that a branch or the store names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fref {
    /// The page with this number in the epoch below.
    At(PageNumber),
    /// The flat page in memory with this index.
    In(usize),
}

/// One row in a leaf in memory.
#[derive(Debug)]
pub(super) struct Fe {
    pub key: Vec<u8>,
    pub body: Body,
    /// Of a value that is longer than a leaf's entry and that the group
    /// stated: the bytes that go into pages of their own.
    pub fresh: Option<Vec<u8>>,
    /// The root of the group, by its index, whose place the value holds
    /// and gets when the pages have their numbers.
    pub root: Option<usize>,
}

impl Fe {
    /// The row `key` with the value `value`.
    pub fn of(key: &[u8], value: &[u8]) -> Result<Self, MakeError> {
        let (body, fresh) = match flat::is_whole(key.len(), value.len()) {
            true => (Body::Whole(value.into()), None),
            false => {
                let len = u32::try_from(value.len()).map_err(|_| MakeError::value_length())?;
                let level = flat::list_level(key.len(), len);
                let most = flat::MAX_ENTRY.saturating_sub(SUFFIX_LEN);
                let (tail, shape) = long_plan(key.len(), len, most, level);
                let listed = shape.listed(level) as usize;
                let (in_pages, tail) = value.split_at(value.len() - tail);
                let body = Body::Long {
                    len,
                    level,
                    list: vec![0; PageNumber::ENCODED_LEN * listed].into_boxed_slice(),
                    tail: tail.into(),
                };
                (body, Some(in_pages.to_vec()))
            }
        };
        Ok(Self {
            key: key.to_vec(),
            body,
            fresh,
            root: None,
        })
    }

    /// The bytes the entry takes in a leaf whose keys share nothing.
    fn len(&self) -> usize {
        let body = match &self.body {
            Body::Whole(value) => value.len(),
            Body::Long { list, tail, .. } => LONG_HEAD + list.len() + tail.len(),
        };
        DIRECTORY_ENTRY + SUFFIX_LEN + self.key.len() + body
    }
}

/// A separator of a branch, and the page behind it.
type Sep = (Vec<u8>, Fref);

/// What a branch holds: its first child, and its separators.
type Held = (Fref, Vec<Sep>);

/// What a flat page in memory holds.
#[derive(Debug)]
pub(super) enum Fk {
    Leaf(Vec<Fe>),
    Branch {
        level: u8,
        first: Fref,
        seps: Vec<Sep>,
    },
}

/// One flat page in memory.
#[derive(Debug)]
pub(super) struct Fp {
    /// Its number in the epoch below, or `None` for a new page.
    pub number: Option<PageNumber>,
    pub kind: Fk,
    /// It is made again.
    pub dirty: bool,
    /// It holds nothing any more.
    pub gone: bool,
}

/// The bytes that keys take once in a page: what the first and the last
/// share at their front.
fn shared(first: Option<&[u8]>, last: Option<&[u8]>) -> usize {
    match (first, last) {
        (Some(first), Some(last)) => flat::common_prefix_len(first, last),
        _ => 0,
    }
}

/// The bytes that the prefix, the directory and the entries of a leaf
/// take.
fn leaf_used(entries: &[Fe]) -> usize {
    let (first, last) = (entries.first(), entries.last());
    let shared = shared(first.map(|held| &*held.key), last.map(|held| &*held.key));
    let sum: usize = entries.iter().map(Fe::len).sum();
    shared + sum - entries.len() * shared
}

/// The bytes that the prefix, the directory and the separators of a
/// branch take.
fn branch_used(seps: &[Sep]) -> usize {
    let (first, last) = (seps.first(), seps.last());
    let shared = shared(first.map(|held| &*held.0), last.map(|held| &*held.0));
    let sum: usize = (seps.iter())
        .map(|(separator, _)| DIRECTORY_ENTRY + separator.len() + CHILD)
        .sum();
    shared + sum - seps.len() * shared
}

impl Fp {
    fn used(&self) -> usize {
        match &self.kind {
            Fk::Leaf(entries) => leaf_used(entries),
            Fk::Branch { seps, .. } => branch_used(seps),
        }
    }

    fn room(&self) -> usize {
        match &self.kind {
            Fk::Leaf(_) => flat::LEAF_ROOM,
            Fk::Branch { .. } => flat::BRANCH_ROOM,
        }
    }

    /// A leaf with no row, or a branch with no separator: no page.
    fn is_none(&self) -> bool {
        match &self.kind {
            Fk::Leaf(entries) => entries.is_empty(),
            Fk::Branch { seps, .. } => seps.is_empty(),
        }
    }
}

/// Shares the rows that one leaf does not hold out to leaves: two that
/// are as full as each other, and more where one of those holds too
/// much.
fn leaves_of(mut entries: Vec<Fe>) -> Vec<Vec<Fe>> {
    if entries.len() < 2 || leaf_used(&entries) <= flat::LEAF_ROOM {
        return vec![entries];
    }
    let fuller = |at: &usize| leaf_used(&entries[..*at]).max(leaf_used(&entries[*at..]));
    let at = (1..entries.len()).min_by_key(fuller).unwrap_or(1);
    let behind = entries.split_off(at);
    let mut parts = leaves_of(entries);
    parts.extend(leaves_of(behind));
    parts
}

/// Shares the separators that one branch does not hold out to branches,
/// and gives the separators that go up between them.
fn branches_of(first: Fref, mut seps: Vec<Sep>) -> (Vec<Held>, Vec<Vec<u8>>) {
    if seps.len() < 3 || branch_used(&seps) <= flat::BRANCH_ROOM {
        return (vec![(first, seps)], Vec::new());
    }
    let fuller = |at: &usize| branch_used(&seps[..*at]).max(branch_used(&seps[*at + 1..]));
    let at = (1..seps.len() - 1).min_by_key(fuller).unwrap_or(1);
    let mut behind = seps.split_off(at);
    let (up, behind_first) = behind.remove(0);
    let (mut parts, mut ups) = branches_of(first, seps);
    let (more, more_ups) = branches_of(behind_first, behind);
    parts.extend(more);
    ups.push(up);
    ups.extend(more_ups);
    (parts, ups)
}

/// What became of two pages under one branch that were held against
/// each other.
enum Joint {
    /// They are as they were.
    Apart,
    /// The page behind went into the one before it.
    One,
    /// They shared out what they hold, and another key divides them.
    Shared,
}

impl Layout {
    fn fnew(&mut self, kind: Fk) -> usize {
        self.fps.push(Fp {
            number: None,
            kind,
            dirty: true,
            gone: false,
        });
        self.fps.len() - 1
    }

    /// Reads the flat page that `at` names, if it was not read.
    fn fload<P: Pages>(&mut self, pages: &P, at: Fref) -> Result<usize, MakeError> {
        let number = match at {
            Fref::In(index) => return Ok(index),
            Fref::At(number) => number,
        };
        if let Some(&index) = self.by_fnumber.get(&number) {
            return Ok(index);
        }
        let image = pages.page(number)?;
        let kind = match PageKind::from_code(image[0])? {
            PageKind::FlatBranch => {
                let branch = FlatBranch::from_opened(&image)?;
                let first =
                    (branch.child(0)?).ok_or(MakeError::Broken("a branch with no first child"))?;
                let mut seps = Vec::with_capacity(branch.count());
                for position in 0..branch.count() {
                    let (suffix, child) = (branch.separator(position)?).ok_or(
                        MakeError::Broken("a branch with fewer separators than it counts"),
                    )?;
                    seps.push(([branch.prefix(), suffix].concat(), Fref::At(child)));
                }
                Fk::Branch {
                    level: branch.level(),
                    first: Fref::At(first),
                    seps,
                }
            }
            _ => {
                let leaf = FlatLeaf::from_opened(&image)?;
                let mut entries = Vec::with_capacity(leaf.count());
                for entry in leaf.entries() {
                    let entry = entry?;
                    let body = match entry.value {
                        EntryValue::Whole(bytes) => Body::Whole(bytes.into()),
                        EntryValue::Long {
                            len,
                            level,
                            list,
                            tail,
                        } => Body::Long {
                            len,
                            level,
                            list: list.as_bytes().into(),
                            tail: tail.into(),
                        },
                    };
                    entries.push(Fe {
                        key: [leaf.prefix(), entry.suffix].concat(),
                        body,
                        fresh: None,
                        root: None,
                    });
                }
                Fk::Leaf(entries)
            }
        };
        drop(image);
        let index = self.fps.len();
        self.fps.push(Fp {
            number: Some(number),
            kind,
            dirty: false,
            gone: false,
        });
        self.by_fnumber.insert(number, index);
        self.report.flat_read += 1;
        Ok(index)
    }

    /// Reads the child at `index` of the branch `branch`, and names it
    /// there by where it is in memory.
    fn fchild<P: Pages>(
        &mut self,
        pages: &P,
        branch: usize,
        index: usize,
    ) -> Result<usize, MakeError> {
        let none = MakeError::Broken("a flat page that is no branch has a child");
        let at = match &self.fps[branch].kind {
            Fk::Branch { first, seps, .. } => match index.checked_sub(1) {
                None => *first,
                Some(position) => seps.get(position).ok_or(none)?.1,
            },
            Fk::Leaf(_) => return Err(none),
        };
        let child = self.fload(pages, at)?;
        // A page that a branch names by its number lies one level under
        // the branch, and a leaf under a branch of the first level: no
        // way down the flat tree leads in a round.
        if let Fref::At(page) = at {
            let under = match &self.fps[branch].kind {
                Fk::Branch { level, .. } => level.checked_sub(1),
                Fk::Leaf(_) => None,
            };
            let found = match &self.fps[child].kind {
                Fk::Branch { level, .. } => *level,
                Fk::Leaf(_) => 0,
            };
            if under != Some(found) {
                return Err(MakeError::FlatLevel { page });
            }
        }
        if let Fk::Branch { first, seps, .. } = &mut self.fps[branch].kind {
            match index.checked_sub(1) {
                None => *first = Fref::In(child),
                Some(position) => seps[position].1 = Fref::In(child),
            }
        }
        Ok(child)
    }

    /// Puts the row `key`, or takes it out where `entry` is `None`.
    pub(super) fn row<P: Pages>(
        &mut self,
        pages: &P,
        key: &[u8],
        entry: Option<Fe>,
    ) -> Result<(), MakeError> {
        let Some(root) = self.flat_root else {
            if let Some(entry) = entry {
                let leaf = self.fnew(Fk::Leaf(vec![entry]));
                self.flat_root = Some(Fref::In(leaf));
            }
            return Ok(());
        };
        let mut path: Vec<(usize, usize)> = Vec::new();
        let mut at = self.fload(pages, root)?;
        self.flat_root = Some(Fref::In(at));
        while let Fk::Branch { seps, .. } = &self.fps[at].kind {
            let index = seps.partition_point(|(separator, _)| separator.as_slice() <= key);
            let child = self.fchild(pages, at, index)?;
            path.push((at, index));
            at = child;
        }
        let Fk::Leaf(entries) = &mut self.fps[at].kind else {
            return Err(MakeError::Broken("the way of a row ends in no leaf"));
        };
        let found = entries.binary_search_by(|held| held.key.as_slice().cmp(key));
        let (old, lost) = match (found, entry) {
            (Ok(position), Some(entry)) => {
                let held = &entries[position];
                let same = held.body == entry.body && entry.fresh.is_none() && entry.root.is_none();
                if same && held.fresh.is_none() && held.root.is_none() {
                    return Ok(());
                }
                let lost = entry.len() < held.len();
                (Some(std::mem::replace(&mut entries[position], entry)), lost)
            }
            (Ok(position), None) => (Some(entries.remove(position)), true),
            (Err(position), Some(entry)) => {
                entries.insert(position, entry);
                (None, false)
            }
            (Err(_), None) => return Ok(()),
        };
        self.fps[at].dirty = true;
        if let Some(old) = old.filter(|old| old.fresh.is_none()) {
            self.give_up_body(pages, &old.body)?;
        }
        self.settle_flat(pages, path, at, lost)
    }

    /// Restores the pages from `at` upwards: `path` is the branches above
    /// it, each with the index of the child the way went through, and
    /// `lost` says that `at` lost an entry.
    fn settle_flat<P: Pages>(
        &mut self,
        pages: &P,
        mut path: Vec<(usize, usize)>,
        mut at: usize,
        mut lost: bool,
    ) -> Result<(), MakeError> {
        loop {
            if self.fps[at].used() > self.fps[at].room() {
                let (ups, behind) = self.split_flat(at)?;
                if behind.is_empty() {
                    return Err(MakeError::Broken(
                        "a flat page holds too much and is not shared out",
                    ));
                }
                let news = ups.into_iter().zip(behind.into_iter().map(Fref::In));
                match path.pop() {
                    Some((parent, index)) => {
                        let Fk::Branch { seps, .. } = &mut self.fps[parent].kind else {
                            return Err(MakeError::Broken("a flat page under a leaf"));
                        };
                        for (offset, new) in news.enumerate() {
                            seps.insert(index + offset, new);
                        }
                        self.fps[parent].dirty = true;
                        at = parent;
                    }
                    None => {
                        let level = match &self.fps[at].kind {
                            Fk::Leaf(_) => 1,
                            Fk::Branch { level, .. } => (level.checked_add(1))
                                .ok_or(MakeError::Broken("a flat tree of more than 255 levels"))?,
                        };
                        let root = self.fnew(Fk::Branch {
                            level,
                            first: Fref::In(at),
                            seps: news.collect(),
                        });
                        self.flat_root = Some(Fref::In(root));
                        at = root;
                    }
                }
                lost = false;
                continue;
            }
            let is_none = self.fps[at].is_none();
            if !lost || (!is_none && self.fps[at].used() * 2 >= self.fps[at].room()) {
                return Ok(());
            }
            let Some(&(parent, index)) = path.last() else {
                // The root: a tree with no row has no page, and a branch
                // with one child gives way to it.
                match &self.fps[at].kind {
                    Fk::Leaf(entries) if entries.is_empty() => self.flat_root = None,
                    Fk::Branch { first, seps, .. } if seps.is_empty() => {
                        self.flat_root = Some(*first)
                    }
                    _ => return Ok(()),
                }
                self.fps[at].gone = true;
                return Ok(());
            };
            // The page behind it under the same branch, or else the one
            // before it.
            let count = match &self.fps[parent].kind {
                Fk::Branch { seps, .. } => seps.len(),
                Fk::Leaf(_) => return Err(MakeError::Broken("a flat page under a leaf")),
            };
            if count == 0 {
                return Err(MakeError::Broken(
                    "a branch with one child above a page that changed",
                ));
            }
            let before = if index < count { index } else { index - 1 };
            let left = self.fchild(pages, parent, before)?;
            let right = self.fchild(pages, parent, before + 1)?;
            // The branch above lost what divided two pages that are one
            // now, or holds another divider between two that shared out:
            // it may hold too little, or too much.
            lost = match self.join_flat(parent, before, left, right, is_none)? {
                Joint::Apart => return Ok(()),
                Joint::One => true,
                Joint::Shared => false,
            };
            path.pop();
            at = parent;
        }
    }

    /// Shares what the page `at` holds out to it and to new pages behind
    /// it, and gives what divides each from the one before it.
    fn split_flat(&mut self, at: usize) -> Result<(Vec<Vec<u8>>, Vec<usize>), MakeError> {
        let kind = std::mem::replace(&mut self.fps[at].kind, Fk::Leaf(Vec::new()));
        let (mut ups, mut behind) = (Vec::new(), Vec::new());
        match kind {
            Fk::Leaf(entries) => {
                let mut parts = leaves_of(entries).into_iter();
                let first = parts.next().unwrap_or_default();
                let mut last = first.last().map(|held| held.key.clone());
                self.fps[at].kind = Fk::Leaf(first);
                for part in parts {
                    let (Some(before), Some(begins)) = (last, part.first()) else {
                        return Err(MakeError::Broken("a leaf with no row is made"));
                    };
                    ups.push(flat::shortest_separator(&before, &begins.key).to_vec());
                    last = part.last().map(|held| held.key.clone());
                    behind.push(self.fnew(Fk::Leaf(part)));
                }
            }
            Fk::Branch { level, first, seps } => {
                let (parts, between) = branches_of(first, seps);
                let mut parts = parts.into_iter();
                let (first, seps) = (parts.next())
                    .ok_or(MakeError::Broken("a branch is shared out to no branch"))?;
                self.fps[at].kind = Fk::Branch { level, first, seps };
                for (first, seps) in parts {
                    behind.push(self.fnew(Fk::Branch { level, first, seps }));
                }
                ups = between;
            }
        }
        self.fps[at].dirty = true;
        self.report.flat_split += behind.len() as u64;
        Ok((ups, behind))
    }

    /// Puts what the page `right` holds into `left`, the page before it
    /// under the branch `parent`, where the two then fill no more than
    /// nine tenths, or a page where `must` says that one of them is no
    /// page as it is. Two branches of which one is no page share out
    /// what they hold where a page does not take it, and the branch
    /// above then has another divider between them.
    fn join_flat(
        &mut self,
        parent: usize,
        before: usize,
        left: usize,
        right: usize,
        must: bool,
    ) -> Result<Joint, MakeError> {
        let fits = |used: usize, room: usize| used <= room * 9 / 10 || (must && used <= room);
        let divider = match &self.fps[parent].kind {
            Fk::Branch { seps, .. } => seps[before].0.clone(),
            Fk::Leaf(_) => return Err(MakeError::Broken("a flat page under a leaf")),
        };
        let one = std::mem::replace(&mut self.fps[left].kind, Fk::Leaf(Vec::new()));
        let other = std::mem::replace(&mut self.fps[right].kind, Fk::Leaf(Vec::new()));
        let mut up = None;
        let joined = match (one, other) {
            (Fk::Leaf(mut entries), Fk::Leaf(behind)) => {
                let held = entries.len();
                entries.extend(behind);
                let joined = fits(leaf_used(&entries), flat::LEAF_ROOM);
                if !joined {
                    self.fps[right].kind = Fk::Leaf(entries.split_off(held));
                }
                self.fps[left].kind = Fk::Leaf(entries);
                joined
            }
            (
                Fk::Branch {
                    level,
                    first,
                    mut seps,
                },
                Fk::Branch {
                    first: behind_first,
                    seps: behind,
                    ..
                },
            ) => {
                let held = seps.len();
                seps.push((divider, behind_first));
                seps.extend(behind);
                let joined = fits(branch_used(&seps), flat::BRANCH_ROOM);
                if !joined {
                    // As they were, or each with a separator where one
                    // had none.
                    let at = match must {
                        true => {
                            let fuller = |at: &usize| {
                                branch_used(&seps[..*at]).max(branch_used(&seps[*at + 1..]))
                            };
                            (1..seps.len().saturating_sub(1))
                                .min_by_key(fuller)
                                .ok_or(MakeError::Broken("two branches hold no separator each"))?
                        }
                        false => held,
                    };
                    let mut behind = seps.split_off(at);
                    let (divides, first) = behind.remove(0);
                    self.fps[right].kind = Fk::Branch {
                        level,
                        first,
                        seps: behind,
                    };
                    up = must.then_some(divides);
                }
                self.fps[left].kind = Fk::Branch { level, first, seps };
                joined
            }
            _ => {
                return Err(MakeError::Broken(
                    "two pages under one branch are a leaf and a branch",
                ))
            }
        };
        if !joined && up.is_none() {
            return Ok(Joint::Apart);
        }
        let Fk::Branch { seps, .. } = &mut self.fps[parent].kind else {
            return Err(MakeError::Broken("a flat page under a leaf"));
        };
        let joint = match up {
            Some(divides) => {
                seps[before].0 = divides;
                self.fps[right].dirty = true;
                Joint::Shared
            }
            None => {
                seps.remove(before);
                self.fps[right].gone = true;
                self.report.flat_joined += 1;
                Joint::One
            }
        };
        self.fps[left].dirty = true;
        self.fps[parent].dirty = true;
        Ok(joint)
    }
}
