//! The fringe of one state of the pages: for each line and each of its
//! ends, the outermost prefixes that have a record
//! (`docs/lignindb/v2-flat-page.md`, 8.3).
//!
//! A cursor that has left the keys of its subtree stands on the nearest
//! record of another subtree that way, or nowhere. Which of the two is a
//! question of the line: whether a prefix beyond the subtree's own has a
//! record. The fringe of an end holds every prefix that has one from a
//! *bound* outwards, the bound itself counted, and nothing inside the
//! bound. So a subtree inside the bound has at least as many records
//! beyond it as the fringe has prefixes, and for a subtree at the bound
//! or further out the prefixes of the fringe beyond it are all there are.
//!
//! - [`Fringe`] is the fringe of every line in memory. Whoever knows the
//!   namespaces of a state says each of them once ([`Fringe::see`]), with
//!   the generations of the namespaces above it and the lines that hold a
//!   record of it. It gives its rows ([`Fringe::rows`]) and says what lies
//!   beyond a prefix ([`Fringe::beyond`]).
//! - [`beyond_in_rows`] says the same from the rows of a flat tree, and
//!   [`marks_beyond`] counts the marks of flat drops, which are rows of
//!   their own and in no fringe.
//! - [`Beyond::answer`] is the one rule by which a count is answered from
//!   either, or left to a count of the records themselves.
//!
//! The roots column has no fringe: neither engine has a cursor of it, so
//! no reader steps along that line.

use std::{collections::BTreeMap, ops::Bound};

use lignin_format::v2::{
    rows::{read_bound, Column, Columns, End, Generations, Prefix, Row},
    value::EntryValue,
    Generation,
};
use lignin_store::v2::Pages;

use crate::flat_rows::{FlatRows, RowsError};

#[cfg(test)]
mod tests;

/// The lines that have a fringe, in the order of their codes.
pub const LINES: [Column; 3] = [Column::Data, Column::Aux, Column::Meta];

/// A bound's row whose value is no prefix.
pub const NO_BOUND: &str = "the bound of a fringe is no prefix";
/// A line that has no fringe was asked for.
pub const NO_LINE: &str = "a line that has no fringe";

/// The lines that hold a record of a namespace, in the order of
/// [`LINES`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OnLines(pub [bool; 3]);

impl OnLines {
    /// The lines of a namespace whose entry names `columns` and whose
    /// Merk has a node or has none. A node of a Merk is a record of the
    /// data line, and so is a flat record of the data column, which a
    /// record that no node links is too.
    pub const fn of(columns: Columns, has_node: bool) -> Self {
        Self([
            has_node || columns.has(Column::Data),
            columns.has(Column::Aux),
            columns.has(Column::Meta),
        ])
    }

    /// Whether the namespace has a record on any of them.
    pub const fn any(&self) -> bool {
        self.0[0] || self.0[1] || self.0[2]
    }
}

/// Where a line is among [`LINES`].
fn line_at(line: Column) -> Option<usize> {
    LINES.iter().position(|of| *of == line)
}

/// The end that says what lies behind a subtree, or with `back` before
/// it.
pub const fn end_of(back: bool) -> End {
    match back {
        true => End::Low,
        false => End::High,
    }
}

/// What a fringe says of one prefix: how many of its prefixes lie beyond
/// it, and whether those are all that have a record there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Beyond {
    /// The prefixes of the fringe beyond the prefix, counted up to the
    /// limit that was asked.
    pub rows: usize,
    /// Whether the prefix is at the bound or further out.
    pub at_bound: bool,
}

/// What the rows say to a count of the records beyond a subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// This many, counted up to the limit.
    Count(usize),
    /// Prefixes with a record lie there, fewer than the limit, and the
    /// rows do not say how many records each has: the records are
    /// counted.
    Records,
}

impl Beyond {
    /// The count of the records beyond a subtree up to `limit`, where
    /// `marks` marks of flat drops lie there, each of which counts as one
    /// record.
    ///
    /// A prefix of the fringe has at least one record. So with as many
    /// prefixes and marks as the limit, the limit is answered. With no
    /// prefix beyond a subtree at the bound or further out, there is
    /// none, and the marks are all. Otherwise prefixes lie there whose
    /// records nothing here counts.
    pub const fn answer(&self, marks: usize, limit: usize) -> Answer {
        if self.rows.saturating_add(marks) >= limit {
            return Answer::Count(limit);
        }
        match self.at_bound && self.rows == 0 {
            true => Answer::Count(marks),
            false => Answer::Records,
        }
    }
}

/// One end of one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    end: End,
    /// The prefixes that are kept, each with the generations of the
    /// namespaces above it, from the top down.
    kept: BTreeMap<Prefix, Vec<Generation>>,
    /// Whether a prefix that has a record was not kept: it lies inside
    /// the bound.
    cut: bool,
}

impl Side {
    const fn new(end: End) -> Self {
        Self {
            end,
            kept: BTreeMap::new(),
            cut: false,
        }
    }

    /// The innermost prefix that is kept.
    fn innermost(&self) -> Option<&Prefix> {
        let innermost = match self.end {
            End::Low => self.kept.last_key_value(),
            End::High => self.kept.first_key_value(),
        };
        innermost.map(|(prefix, _)| prefix)
    }

    /// Whether `prefix` lies inside `of`: further from this end.
    fn inside(&self, prefix: &Prefix, of: &Prefix) -> bool {
        match self.end {
            End::Low => prefix > of,
            End::High => prefix < of,
        }
    }

    fn see(&mut self, length: usize, prefix: &Prefix, above: &[Generation]) {
        if self.kept.len() >= length && !self.kept.contains_key(prefix) {
            // A prefix inside every one that is kept takes no place.
            match self.innermost() {
                Some(innermost) if !self.inside(prefix, innermost) => {}
                _ => {
                    self.cut = true;
                    return;
                }
            }
        }
        self.kept.insert(*prefix, above.to_vec());
        if self.kept.len() > length {
            match self.end {
                End::Low => self.kept.pop_last(),
                End::High => self.kept.pop_first(),
            };
            self.cut = true;
        }
    }

    /// The bound: the prefix from which outwards, itself counted, every
    /// prefix that has a record is kept. Where every one is kept it is
    /// the prefix furthest from this end. Where one was left out and none
    /// is kept, as in a fringe of no length, it is the prefix at this end
    /// itself, beyond which no prefix lies: such an end answers for no
    /// other subtree, and what lies beyond those is left to the records.
    pub fn bound(&self) -> Prefix {
        match (self.cut, self.innermost(), self.end) {
            (true, Some(innermost), _) => *innermost,
            (true, None, End::Low) => [0; 32],
            (true, None, End::High) => [0xff; 32],
            (false, _, End::Low) => [0xff; 32],
            (false, _, End::High) => [0; 32],
        }
    }

    /// The prefixes that are kept, in ascending order, each with the
    /// generations above it.
    pub fn kept(&self) -> impl Iterator<Item = (&Prefix, &[Generation])> {
        (self.kept.iter()).map(|(prefix, above)| (prefix, above.as_slice()))
    }

    /// What lies beyond `prefix`, its prefixes counted up to `limit`.
    pub fn beyond(&self, prefix: &Prefix, limit: usize) -> Beyond {
        let bound = self.bound();
        let (rows, at_bound) = match self.end {
            End::Low => (
                self.kept.range(..*prefix).take(limit).count(),
                *prefix <= bound,
            ),
            End::High => {
                let behind = (Bound::Excluded(*prefix), Bound::Unbounded);
                (
                    self.kept.range(behind).take(limit).count(),
                    *prefix >= bound,
                )
            }
        };
        Beyond { rows, at_bound }
    }
}

/// The fringe of every line of one state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fringe {
    length: usize,
    /// For each of [`LINES`], its low end and its high end.
    sides: [[Side; 2]; 3],
}

impl Fringe {
    /// A fringe of no namespace, each of whose ends keeps `length`
    /// prefixes. The length is its maker's to say: whoever makes a store
    /// or reads a state decides it, and nothing here has one of its own.
    /// With a length of none it keeps no prefix and answers only where a
    /// line has no record, or for the subtree at an end of all prefixes.
    pub fn new(length: usize) -> Self {
        let line = || [Side::new(End::Low), Side::new(End::High)];
        Self {
            length,
            sides: [line(), line(), line()],
        }
    }

    /// Takes a namespace that has a record on the lines `on`: its
    /// prefix, and the generations of the namespaces above it, from the
    /// top down. A namespace that is said twice is kept as it was said
    /// last.
    pub fn see(&mut self, prefix: &Prefix, above: &[Generation], on: OnLines) {
        for (sides, on) in self.sides.iter_mut().zip(on.0) {
            if on {
                for side in sides {
                    side.see(self.length, prefix, above);
                }
            }
        }
    }

    /// One end of a line, or `None` for a line that has no fringe.
    pub fn side(&self, line: Column, end: End) -> Option<&Side> {
        Some(&self.sides[line_at(line)?][end as usize])
    }

    /// What lies beyond `prefix` on `line`, behind it or with `back`
    /// before it, the prefixes counted up to `limit`. `None` for a line
    /// that has no fringe.
    pub fn beyond(
        &self,
        line: Column,
        prefix: &Prefix,
        back: bool,
        limit: usize,
    ) -> Option<Beyond> {
        let side = self.side(line, end_of(back))?;
        Some(side.beyond(prefix, limit))
    }

    /// The rows of the fringe, in the order of their keys: for each line
    /// and each end the bound, and then a row for each prefix that is
    /// kept. The bound of an end is a row also where the line has no
    /// record: a state that keeps a fringe is known by it.
    pub fn rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut rows = Vec::new();
        let sides = LINES.iter().zip(&self.sides);
        for (line, side) in
            sides.flat_map(|(line, sides)| sides.iter().map(move |side| (*line, side)))
        {
            let end = side.end;
            // A line of the fringe is a column of records, so its rows
            // have keys.
            let key = |row: Row<'_>| row.key().unwrap_or_default();
            rows.push((key(Row::Bound { line, end }), side.bound().to_vec()));
            for (prefix, above) in side.kept() {
                let mut value = Vec::with_capacity(above.len() * Generation::ENCODED_LEN);
                Generations::write(above, &mut value);
                rows.push((key(Row::Fringe { line, end, prefix }), value));
            }
        }
        rows
    }
}

/// The key under `head` that names `prefix`.
fn under(head: &[u8], prefix: &Prefix) -> Vec<u8> {
    let mut key = Vec::with_capacity(head.len() + prefix.len());
    key.extend_from_slice(head);
    key.extend_from_slice(prefix);
    key
}

/// How many rows whose key is `head` and then a prefix have a prefix
/// behind `prefix`, or with `back` before it, counted up to `limit`.
fn count_beyond<P: Pages>(
    rows: &mut FlatRows<'_, P>,
    head: &[u8],
    prefix: &Prefix,
    back: bool,
    limit: usize,
) -> Result<usize, RowsError> {
    if limit == 0 {
        return Ok(0);
    }
    let own = under(head, prefix);
    let mut on = match back {
        true => rows.seek_before(&own)?,
        false => match rows.seek(&own)? {
            // The row of the prefix itself is not beyond it.
            true if rows.key() == Some(&own[..]) => rows.step()?,
            found => found,
        },
    };
    let mut count = 0;
    // A row that is `head` alone names no prefix.
    while on
        && rows
            .key()
            .is_some_and(|key| key.len() > head.len() && key.starts_with(head))
    {
        count += 1;
        if count == limit {
            break;
        }
        on = match back {
            true => rows.back()?,
            false => rows.step()?,
        };
    }
    Ok(count)
}

/// What the fringe that the rows of a flat tree hold says of `prefix` on
/// `line`: what lies behind it, or with `back` before it, the prefixes
/// counted up to `limit`. `None` where the rows hold no bound of that end:
/// the state keeps no fringe.
pub fn beyond_in_rows<P: Pages>(
    rows: &mut FlatRows<'_, P>,
    line: Column,
    prefix: &Prefix,
    back: bool,
    limit: usize,
) -> Result<Option<Beyond>, RowsError> {
    if line_at(line).is_none() {
        return Err(RowsError::Shape(NO_LINE));
    }
    let end = end_of(back);
    let head = (Row::Bound { line, end }).key().unwrap_or_default();
    if !rows.seek(&head)? || rows.key() != Some(&head[..]) {
        return Ok(None);
    }
    let bound = match rows.value()? {
        Some(EntryValue::Whole(value)) => {
            *read_bound(value).map_err(|_| RowsError::Shape(NO_BOUND))?
        }
        _ => return Err(RowsError::Shape(NO_BOUND)),
    };
    let at_bound = match end {
        End::Low => *prefix <= bound,
        End::High => *prefix >= bound,
    };
    let rows = count_beyond(rows, &head, prefix, back, limit)?;
    Ok(Some(Beyond { rows, at_bound }))
}

/// How many marks of flat drops the rows of a flat tree hold on `line`
/// behind `prefix`, or with `back` before it, counted up to `limit`. The
/// marks of a line are whole: every one is a row.
pub fn marks_beyond<P: Pages>(
    rows: &mut FlatRows<'_, P>,
    line: Column,
    prefix: &Prefix,
    back: bool,
    limit: usize,
) -> Result<usize, RowsError> {
    let mark = Row::Mark { line, prefix };
    let Ok(own) = mark.key() else {
        return Err(RowsError::Shape(NO_LINE));
    };
    count_beyond(rows, &own[..own.len() - prefix.len()], prefix, back, limit)
}
