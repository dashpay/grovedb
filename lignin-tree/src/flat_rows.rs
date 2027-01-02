//! A cursor over the rows of the flat tree of one state of the pages
//! (`docs/lignindb/v2-flat-page.md`): to the first row whose key is not
//! below a key, to the last row, and from a row to the one behind it or
//! before it.
//!
//! The flat tree has no link from a leaf to its neighbour. So the cursor
//! keeps the branches of its way down, each with the child that the way
//! takes, and reaches a neighbour leaf through the lowest of them that
//! has a child on that side. The pages of the way stay pinned for as
//! long as the cursor stands in them.
//!
//! It reads what the pages of one state hold, and sees no change that
//! is not in a page of that state.

use std::fmt;

use lignin_format::v2::{
    flat::{FlatBranch, FlatLeaf},
    value::EntryValue,
    Error as FormatError, PageKind, PageNumber,
};
use lignin_store::v2::{Error as StoreError, Pages};

#[cfg(test)]
mod tests;

/// Why a cursor of the flat rows did not read.
#[derive(Debug)]
pub enum RowsError {
    /// The store did not give a page.
    Store(StoreError),
    /// A page is not in its form.
    Page(FormatError),
    /// The pages are no flat tree: what is wrong with them.
    Shape(&'static str),
}

impl fmt::Display for RowsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "a page of the flat tree was not read: {error}"),
            Self::Page(error) => write!(f, "a page of the flat tree is not in its form: {error}"),
            Self::Shape(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for RowsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Page(error) => Some(error),
            Self::Shape(_) => None,
        }
    }
}

impl From<StoreError> for RowsError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<FormatError> for RowsError {
    fn from(error: FormatError) -> Self {
        Self::Page(error)
    }
}

/// A page that the flat tree names is a page of another kind.
pub const OTHER_KIND: &str = "a page of the flat tree is of another kind";
/// A branch names no child where the way goes on.
pub const NO_CHILD: &str = "a branch of the flat tree names no child";
/// A branch does not lie below the branch that names it, so a way down
/// would not end.
pub const NOT_BELOW: &str = "a branch of the flat tree is not below the branch that names it";
/// A leaf has no row, which no leaf of a tree has.
pub const NO_ROW: &str = "a leaf of the flat tree has no row";

/// Where a way down the tree goes at each branch, and to which row of
/// the leaf it ends in.
#[derive(Clone, Copy)]
enum Toward<'k> {
    /// To where a key belongs.
    Key(&'k [u8]),
    /// To the first row.
    First,
    /// To the last row.
    Last,
}

/// A cursor over the rows of the flat tree of one state.
///
/// It stands on a row or nowhere. A cursor that was not sought stands
/// nowhere, and so does one that stepped past either end; from nowhere a
/// step does nothing.
pub struct FlatRows<'v, P: Pages> {
    pages: &'v P,
    root: Option<PageNumber>,
    /// The branches of the way down, the root's first, each with the
    /// index of the child that the way takes and with its level.
    way: Vec<(P::Pin<'v>, usize, u8)>,
    /// The leaf that the way ends in, and the position in it.
    leaf: Option<(P::Pin<'v>, usize)>,
    /// The key of the row that the cursor stands on.
    key: Vec<u8>,
    /// Whether it stands on a row.
    on: bool,
}

impl<P: Pages> fmt::Debug for FlatRows<'_, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlatRows")
            .field("root", &self.root)
            .field("on", &self.on)
            .finish_non_exhaustive()
    }
}

impl<'v, P: Pages> FlatRows<'v, P> {
    /// A cursor over the flat tree of `pages` whose root is `root`. A
    /// state with no flat tree has no row.
    pub fn new(pages: &'v P, root: Option<PageNumber>) -> Self {
        Self {
            pages,
            root,
            way: Vec::new(),
            leaf: None,
            key: Vec::new(),
            on: false,
        }
    }

    /// Lets go of every page and stands nowhere.
    fn off(&mut self) {
        self.way.clear();
        self.leaf = None;
        self.key.clear();
        self.on = false;
    }

    /// Goes down from the page `number` to a leaf, and adds the branches
    /// it passes to the way.
    fn descend(&mut self, mut number: PageNumber, toward: Toward<'_>) -> Result<(), RowsError> {
        loop {
            let pin = self.pages.page(number)?;
            match PageKind::from_code(pin[0])? {
                PageKind::FlatBranch => {
                    let (index, child, level) = {
                        let branch = FlatBranch::from_opened(&pin)?;
                        let level = branch.level();
                        if (self.way.last()).is_some_and(|(_, _, above)| level >= *above) {
                            return Err(RowsError::Shape(NOT_BELOW));
                        }
                        let index = match toward {
                            Toward::Key(key) => branch.child_index(key)?,
                            Toward::First => 0,
                            Toward::Last => branch.count(),
                        };
                        let child = branch.child(index)?.ok_or(RowsError::Shape(NO_CHILD))?;
                        (index, child, level)
                    };
                    self.way.push((pin, index, level));
                    number = child;
                }
                PageKind::FlatLeaf => {
                    let at = {
                        let leaf = FlatLeaf::from_opened(&pin)?;
                        match toward {
                            Toward::Key(key) => {
                                let (Ok(at) | Err(at)) = leaf.search(key)?;
                                at
                            }
                            Toward::First => 0,
                            Toward::Last => leaf.count().saturating_sub(1),
                        }
                    };
                    self.leaf = Some((pin, at));
                    return Ok(());
                }
                _ => return Err(RowsError::Shape(OTHER_KIND)),
            }
        }
    }

    /// Takes the row at the position in the leaf, where the leaf has one
    /// there.
    fn stand(&mut self) -> Result<bool, RowsError> {
        self.on = false;
        let Some((pin, at)) = &self.leaf else {
            return Ok(false);
        };
        let leaf = FlatLeaf::from_opened(pin)?;
        let Some(entry) = leaf.entry(*at)? else {
            return Ok(false);
        };
        self.key.clear();
        self.key.extend_from_slice(leaf.prefix());
        self.key.extend_from_slice(entry.suffix);
        self.on = true;
        Ok(true)
    }

    /// Goes to the nearest row of another leaf: behind the leaf the
    /// cursor is in, or with `forward` unset before it. Nowhere where
    /// there is none.
    fn neighbour(&mut self, forward: bool) -> Result<bool, RowsError> {
        self.leaf = None;
        while let Some((pin, index, level)) = self.way.pop() {
            let beside = {
                let branch = FlatBranch::from_opened(&pin)?;
                let next = match forward {
                    true => Some(index + 1),
                    false => index.checked_sub(1),
                };
                match next {
                    Some(next) => branch.child(next)?.map(|child| (next, child)),
                    None => None,
                }
            };
            let Some((next, child)) = beside else {
                continue;
            };
            self.way.push((pin, next, level));
            let toward = match forward {
                true => Toward::First,
                false => Toward::Last,
            };
            self.descend(child, toward)?;
            return match self.stand()? {
                true => Ok(true),
                false => Err(RowsError::Shape(NO_ROW)),
            };
        }
        self.off();
        Ok(false)
    }

    /// Goes to the first row whose key is not below `key`. Answers
    /// whether there is one.
    pub fn seek(&mut self, key: &[u8]) -> Result<bool, RowsError> {
        self.off();
        let Some(root) = self.root else {
            return Ok(false);
        };
        self.descend(root, Toward::Key(key))?;
        match self.stand()? {
            true => Ok(true),
            false => self.neighbour(true),
        }
    }

    /// Goes to the last row of the tree. Answers whether there is one.
    pub fn last(&mut self) -> Result<bool, RowsError> {
        self.off();
        let Some(root) = self.root else {
            return Ok(false);
        };
        self.descend(root, Toward::Last)?;
        match self.stand()? {
            true => Ok(true),
            false => Err(RowsError::Shape(NO_ROW)),
        }
    }

    /// Goes to the last row whose key is below `key`. Answers whether
    /// there is one.
    pub fn seek_before(&mut self, key: &[u8]) -> Result<bool, RowsError> {
        match self.seek(key)? {
            true => self.back(),
            false => self.last(),
        }
    }

    /// Goes to the row behind the one the cursor stands on. Answers
    /// whether there is one; from nowhere it does nothing.
    pub fn step(&mut self) -> Result<bool, RowsError> {
        if !self.on {
            return Ok(false);
        }
        if let Some((_, at)) = &mut self.leaf {
            *at += 1;
        }
        match self.stand()? {
            true => Ok(true),
            false => self.neighbour(true),
        }
    }

    /// Goes to the row before the one the cursor stands on. Answers
    /// whether there is one; from nowhere it does nothing.
    pub fn back(&mut self) -> Result<bool, RowsError> {
        if !self.on {
            return Ok(false);
        }
        match &mut self.leaf {
            Some((_, at)) if *at > 0 => {
                *at -= 1;
                self.stand()
            }
            _ => self.neighbour(false),
        }
    }

    /// The key of the row that the cursor stands on.
    pub fn key(&self) -> Option<&[u8]> {
        self.on.then_some(&self.key[..])
    }

    /// The value of the row that the cursor stands on, as its entry has
    /// it: whole, or the pages of one that is longer than an entry.
    pub fn value(&self) -> Result<Option<EntryValue<'_>>, RowsError> {
        let (true, Some((pin, at))) = (self.on, &self.leaf) else {
            return Ok(None);
        };
        let leaf = FlatLeaf::from_opened(pin)?;
        Ok(leaf.entry(*at)?.map(|entry| entry.value))
    }

    /// How many rows have a key that begins with `head`, counted up to
    /// `limit`. The cursor is left on the last row that it counted, or
    /// where its search for a first one left it.
    pub fn count_under(&mut self, head: &[u8], limit: usize) -> Result<usize, RowsError> {
        let mut count = 0;
        let mut on = limit > 0 && self.seek(head)?;
        while on && self.key.starts_with(head) {
            count += 1;
            if count == limit {
                break;
            }
            on = self.step()?;
        }
        Ok(count)
    }
}
