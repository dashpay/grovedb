//! The flat tree, built from its rows in the order of their keys.

use lignin_format::v2::{
    flat::{self, FlatBranchBuilder, FlatLeafBuilder},
    long::PageList,
    value::EntryValue,
    PageNumber,
};

use lignin_store::v2::Load;

use super::{
    error::MakeError,
    pack::LEAST_FILL,
    values::{long_plan, write_long, Body, ValueCounts},
};

/// The bytes of an entry's field in the directory of its page.
pub(super) const DIRECTORY_ENTRY: usize = 2;
/// The bytes of a leaf's entry before its suffix.
pub(super) const SUFFIX_LEN: usize = 2;
/// The bytes of a long value's entry between its suffix and its list.
pub(super) const LONG_HEAD: usize = 4 + 2;
/// The bytes of a branch's entry behind its suffix.
pub(super) const CHILD: usize = PageNumber::ENCODED_LEN;

/// What a builder of a flat tree counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlatCounts {
    /// The rows it was given.
    pub rows: u64,
    /// The leaves it made.
    pub leaves: u64,
    /// The branches it made.
    pub branches: u64,
    /// The bytes that the prefixes, directories and entries of its pages
    /// take.
    pub bytes: u64,
    /// The pages of the values that are longer than a leaf's entry.
    pub long: ValueCounts,
}

/// A page that is filled: its entries, each with the bytes it takes
/// beside its key, and what a page with those entries takes.
#[derive(Debug)]
struct Filling<T> {
    number: PageNumber,
    entries: Vec<(Box<[u8]>, T)>,
    /// The bytes of the entries with their whole keys and their fields of
    /// the directory.
    sum: usize,
}

impl<T> Filling<T> {
    fn new(number: PageNumber) -> Self {
        Self {
            number,
            entries: Vec::new(),
            sum: 0,
        }
    }

    /// The bytes that the keys of the page share at their front, where
    /// `next` is the key behind them.
    fn shared(&self, next: Option<&[u8]>) -> usize {
        let first = self.entries.first().map(|entry| &*entry.0);
        let last = next.or(self.entries.last().map(|entry| &*entry.0));
        match (first, last) {
            (Some(first), Some(last)) => flat::common_prefix_len(first, last),
            _ => next.map_or(0, <[u8]>::len),
        }
    }

    /// The bytes that the prefix, the directory and the entries take
    /// once an entry of `len` bytes with the key `key` is among them.
    fn with(&self, key: &[u8], len: usize) -> usize {
        let shared = self.shared(Some(key));
        shared + self.sum + len - (self.entries.len() + 1) * shared
    }

    fn used(&self) -> usize {
        let shared = self.shared(None);
        shared + self.sum - self.entries.len() * shared
    }
}

/// The flat tree of a store, built from all its rows in the order of
/// their keys: leaves, the branches above them, and the pages of values
/// that are longer than a leaf's entry.
///
/// It holds one page of each level in memory. A page takes rows until the
/// next would bring it over its fill, and its prefix is what its keys
/// share at their front. A leaf that ends hands the shortest key that
/// divides it from the next to the branch above.
///
/// The tree it builds is a whole one: the page [`Self::finish`] names is
/// a root. A store that has a flat tree already takes rows as entries of
/// its commits.
#[derive(Debug)]
pub struct FlatBulk {
    leaf_room: usize,
    branch_room: usize,
    leaf: Option<Filling<Body>>,
    /// The branches that are filled, from the level above the leaves
    /// upwards: the first child of each, and its separators.
    branches: Vec<(PageNumber, Filling<PageNumber>)>,
    last: Option<Box<[u8]>>,
    counts: FlatCounts,
    stopped: bool,
}

impl FlatBulk {
    /// A builder of pages that are `fill` percent full, 50 to 100.
    pub fn new(fill: u8) -> Self {
        let fill = usize::from(fill.clamp(LEAST_FILL, 100));
        Self {
            leaf_room: flat::LEAF_ROOM * fill / 100,
            branch_room: flat::BRANCH_ROOM * fill / 100,
            leaf: None,
            branches: Vec::new(),
            last: None,
            counts: FlatCounts::default(),
            stopped: false,
        }
    }

    /// Takes the next row: its key, which is above the key before it, and
    /// its value.
    pub fn push<L: Load>(
        &mut self,
        load: &mut L,
        key: &[u8],
        value: &[u8],
    ) -> Result<(), MakeError> {
        if self.stopped {
            return Err(MakeError::Stopped);
        }
        let result = self.take(load, key, value);
        self.stopped = result.is_err();
        result
    }

    fn take<L: Load>(&mut self, load: &mut L, key: &[u8], value: &[u8]) -> Result<(), MakeError> {
        if self.last.as_deref().is_some_and(|last| last >= key) {
            return Err(MakeError::RowOrder);
        }
        let body = match flat::is_whole(key.len(), value.len()) {
            true => Body::Whole(value.into()),
            false => {
                let len = u32::try_from(value.len())
                    .map_err(|_| MakeError::Broken("a value over 4 GiB"))?;
                let level = flat::list_level(key.len(), len);
                let most = flat::MAX_ENTRY.saturating_sub(SUFFIX_LEN);
                let (tail, _) = long_plan(key.len(), len, most, level);
                write_long(load, value, level, tail, &mut self.counts.long)?
            }
        };
        let len = DIRECTORY_ENTRY
            + SUFFIX_LEN
            + key.len()
            + match &body {
                Body::Whole(value) => value.len(),
                Body::Long { list, tail, .. } => LONG_HEAD + list.len() + tail.len(),
            };
        let is_full = (self.leaf.as_ref())
            .is_some_and(|leaf| !leaf.entries.is_empty() && leaf.with(key, len) > self.leaf_room);
        if is_full {
            // The leaf ends, and the branch above is told what divides it
            // from the next.
            let next = load.number()?;
            let ended = self.leaf.replace(Filling::new(next));
            let before = self
                .last
                .take()
                .ok_or(MakeError::Broken("a leaf with no last key"))?;
            if let Some(ended) = ended {
                let first = ended.number;
                self.make_leaf(load, ended)?;
                self.divide(load, 0, first, flat::shortest_separator(&before, key), next)?;
            }
        }
        let leaf = match &mut self.leaf {
            Some(leaf) => leaf,
            none => none.insert(Filling::new(load.number()?)),
        };
        leaf.entries.push((key.into(), body));
        leaf.sum += len;
        self.last = Some(key.into());
        self.counts.rows += 1;
        Ok(())
    }

    /// Tells the branch at `level` above the leaves that the page `child`
    /// begins with `separator`. `first` is the page before it, which is
    /// the branch's first child where the branch is new.
    fn divide<L: Load>(
        &mut self,
        load: &mut L,
        level: usize,
        first: PageNumber,
        separator: &[u8],
        child: PageNumber,
    ) -> Result<(), MakeError> {
        if self.branches.len() == level {
            self.branches.push((first, Filling::new(load.number()?)));
        }
        let len = DIRECTORY_ENTRY + separator.len() + CHILD;
        let room = self.branch_room;
        let (_, branch) = &mut self.branches[level];
        if branch.entries.len() >= 2 && branch.with(separator, len) > room {
            // The branch ends before its last separator, which divides it
            // from the next branch and whose child that one begins with.
            let (last, begins) = branch
                .entries
                .pop()
                .ok_or(MakeError::Broken("a branch with no separator"))?;
            branch.sum -= DIRECTORY_ENTRY + last.len() + CHILD;
            let next = load.number()?;
            let (first, ended) =
                std::mem::replace(&mut self.branches[level], (begins, Filling::new(next)));
            let before = ended.number;
            self.make_branch(load, level, first, ended)?;
            self.divide(load, level + 1, before, &last, next)?;
        }
        let (_, branch) = &mut self.branches[level];
        branch.entries.push((separator.into(), child));
        branch.sum += len;
        Ok(())
    }

    fn make_leaf<L: Load>(&mut self, load: &mut L, leaf: Filling<Body>) -> Result<(), MakeError> {
        let shared = leaf.shared(None);
        let prefix = leaf
            .entries
            .first()
            .map_or(&[][..], |entry| &entry.0[..shared]);
        let mut builder = FlatLeafBuilder::new(leaf.number, prefix)?;
        for (key, body) in &leaf.entries {
            let value = match body {
                Body::Whole(value) => EntryValue::Whole(value),
                Body::Long {
                    len,
                    level,
                    list,
                    tail,
                } => EntryValue::Long {
                    len: *len,
                    level: *level,
                    list: PageList::new(list)
                        .ok_or(MakeError::Broken("a list of no whole numbers"))?,
                    tail,
                },
            };
            builder.push(key, &value)?;
        }
        let place = load.place()?;
        load.write(leaf.number, place, &builder.finish(place)?)?;
        self.counts.leaves += 1;
        self.counts.bytes += leaf.used() as u64;
        Ok(())
    }

    fn make_branch<L: Load>(
        &mut self,
        load: &mut L,
        level: usize,
        first: PageNumber,
        branch: Filling<PageNumber>,
    ) -> Result<(), MakeError> {
        let shared = branch.shared(None);
        let prefix = branch
            .entries
            .first()
            .map_or(&[][..], |entry| &entry.0[..shared]);
        let above = u8::try_from(level + 1)
            .map_err(|_| MakeError::Broken("a flat tree of more than 255 levels"))?;
        let mut builder = FlatBranchBuilder::new(branch.number, above, prefix, first)?;
        for (separator, child) in &branch.entries {
            builder.push(separator, *child)?;
        }
        let place = load.place()?;
        load.write(branch.number, place, &builder.finish(place)?)?;
        self.counts.branches += 1;
        self.counts.bytes += branch.used() as u64;
        Ok(())
    }

    /// Ends the tree: makes the pages that were still filled, and says
    /// which page is the root, or `None` for a tree with no row.
    pub fn finish<L: Load>(
        mut self,
        load: &mut L,
    ) -> Result<(Option<PageNumber>, FlatCounts), MakeError> {
        if self.stopped {
            return Err(MakeError::Stopped);
        }
        let Some(leaf) = self.leaf.take() else {
            return Ok((None, self.counts));
        };
        let mut root = leaf.number;
        self.make_leaf(load, leaf)?;
        for (level, (first, branch)) in std::mem::take(&mut self.branches).into_iter().enumerate() {
            root = branch.number;
            self.make_branch(load, level, first, branch)?;
        }
        Ok((Some(root), self.counts))
    }
}
