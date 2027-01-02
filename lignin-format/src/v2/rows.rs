//! The rows of the flat tree: what a key's first byte says the row is, and
//! the rows that stand where the directory of subtrees stood.
//!
//! See `docs/lignindb/v2-flat-page.md`.
//!
//! The first byte of a key of the flat tree is its *column*:
//!
//! ```text
//! code  column      the key behind the code            the value
//!    1  data        prefix (32), generation (5),       the record's value
//!    2  aux         the record's own key
//!    3  roots
//!    4  meta
//!   16  namespaces  prefix (32), generation (5)        a namespace's entry
//!   17  marks       line (1), prefix (32)              nothing
//!   18  fringe      line (1), end (1)                  the bound: a prefix
//!                                                      (32)
//!                   line (1), end (1), prefix (32)     the generations of
//!                                                      the namespaces
//!                                                      above (5 each)
//!   19  drops       prefix (32), generation (5)        a namespace's entry
//! ```
//!
//! A generation in a key has its highest byte first, so that keys are in
//! the order of their fields. A *line* is the code of one of the four
//! columns of records, and an *end* is 0 for the low end of the line and
//! 1 for the high end.
//!
//! The entry of a namespace, which a drop record holds too:
//!
//! ```text
//! 0  the tree type, as the one byte its writer gives it
//! 1  flags
//! 2  the columns that hold records of the namespace: bit 0 data, bit 1
//!    aux, bit 2 roots, bit 3 meta
//! 3  the place of the Merk's root (5), where the flags say it has one
//! ```
//!
//! ```text
//! bit  flag
//!   0  no element hosts the Merk: what a host would say of it is here
//!   1  the Merk has a root
//!   2  the Merk holds a record that no node links
//!   3  every value of the Merk lies in value pages of the Merk's own
//! ```
//!
//! The bits 1 and 3 are zero in the entry of a Merk that an element hosts,
//! whose host has them, and such an entry names a column. Bit 2 is in such
//! an entry what the host's record says of the Merk, which is the truth of
//! it. An entry with bit 2 set names the data column, where a record that
//! no node links lies. A drop record hosts what was dropped, so its bit 0
//! is set.

use super::{
    error::Fault,
    flat::{name_head, split_name, NAME_HEAD},
    ids::{Generation, NodePlace, Slot},
};

/// The prefix of a namespace: the 32 bytes its storage is named by.
pub type Prefix = [u8; 32];

/// What the first byte of a key of the flat tree says its row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Column {
    /// Flat records of the data column.
    Data = 1,
    /// Auxiliary records.
    Aux = 2,
    /// The root key of the base Merk.
    Roots = 3,
    /// Records of the meta column.
    Meta = 4,
    /// The entries of the namespaces that no element hosts or that hold
    /// flat records.
    Namespaces = 16,
    /// The marks that flat drops leave on the lines.
    Marks = 17,
    /// The outermost prefixes of each line, and their bounds.
    Fringe = 18,
    /// The drop records.
    Drops = 19,
}

impl Column {
    /// The four columns of records, in the order of their codes.
    pub const RECORDS: [Self; 4] = [Self::Data, Self::Aux, Self::Roots, Self::Meta];

    /// The byte written to disk.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The column with this code.
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Data,
            2 => Self::Aux,
            3 => Self::Roots,
            4 => Self::Meta,
            16 => Self::Namespaces,
            17 => Self::Marks,
            18 => Self::Fringe,
            19 => Self::Drops,
            _ => return None,
        })
    }

    /// Whether the column holds records: data, aux, roots and meta do, and
    /// each of them has a line.
    pub const fn holds_records(self) -> bool {
        (self as u8) <= Self::Meta as u8
    }

    /// The code of a column of records, as a field that names a line.
    const fn line(self) -> Result<u8, Fault> {
        match self.holds_records() {
            true => Ok(self as u8),
            false => Err(Fault::Column),
        }
    }

    /// The column of records that a field names as a line.
    const fn of_line(code: u8) -> Result<Self, Fault> {
        match Self::from_code(code) {
            Some(column) if column.holds_records() => Ok(column),
            _ => Err(Fault::Column),
        }
    }
}

/// The columns that hold records of a namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Columns(u8);

impl Columns {
    /// No column.
    pub const NONE: Self = Self(0);

    const BITS: u8 = 0b1111;

    /// These columns and `column`, or `None` for a column that holds no
    /// records.
    pub const fn with(self, column: Column) -> Option<Self> {
        match column.holds_records() {
            true => Some(Self(self.0 | (1 << (column as u8 - 1)))),
            false => None,
        }
    }

    /// Whether `column` is among them.
    pub const fn has(self, column: Column) -> bool {
        column.holds_records() && self.0 & (1 << (column as u8 - 1)) != 0
    }

    /// Whether there is none.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The byte written to disk.
    pub(crate) const fn code(self) -> u8 {
        self.0
    }

    /// The columns of this byte, or the fault of a bit that is none.
    pub(crate) const fn from_code(code: u8) -> Result<Self, Fault> {
        match code & !Self::BITS {
            0 => Ok(Self(code)),
            _ => Err(Fault::Reserved),
        }
    }
}

/// An end of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum End {
    /// Where the line's lowest prefixes are.
    Low = 0,
    /// Where its highest are.
    High = 1,
}

/// A key of the flat tree, by what its row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row<'a> {
    /// A flat record.
    Record {
        /// Its column: one that holds records.
        column: Column,
        /// The prefix of its namespace.
        prefix: &'a Prefix,
        /// The generation of its namespace.
        generation: Generation,
        /// The record's own key.
        key: &'a [u8],
    },
    /// The entry of a namespace. Its value is a [`NamespaceEntry`].
    Namespace {
        /// The namespace's prefix.
        prefix: &'a Prefix,
        /// Its generation.
        generation: Generation,
    },
    /// The mark that a flat drop left on a line at `prefix`. It has no
    /// value.
    Mark {
        /// The line.
        line: Column,
        /// The prefix that was dropped.
        prefix: &'a Prefix,
    },
    /// The bound of the fringe of one end of a line. Its value is the
    /// prefix from which outwards, itself counted, the fringe holds every
    /// prefix that has a record.
    Bound {
        /// The line.
        line: Column,
        /// The end.
        end: End,
    },
    /// One of the outermost prefixes of one end of a line. Its value is
    /// the [`Generations`] of the namespaces above it.
    Fringe {
        /// The line.
        line: Column,
        /// The end.
        end: End,
        /// The prefix.
        prefix: &'a Prefix,
    },
    /// A drop record. Its value is a [`Dropped`].
    Drop {
        /// The prefix of what was dropped.
        prefix: &'a Prefix,
        /// Its generation.
        generation: Generation,
    },
}

/// The prefix that fills what is left of a key, or the fault of fewer
/// bytes or more.
fn only_prefix(bytes: &[u8]) -> Result<&Prefix, Fault> {
    bytes.try_into().map_err(|_| match bytes.len() {
        0..=31 => Fault::Cut,
        _ => Fault::Trailing,
    })
}

impl<'a> Row<'a> {
    /// What the key `key` is the key of, or the fault of a key that is no
    /// row's.
    pub fn of(key: &'a [u8]) -> Result<Self, Fault> {
        let (&code, rest) = key.split_first().ok_or(Fault::Cut)?;
        let column = Column::from_code(code).ok_or(Fault::Column)?;
        let name = || match key.len() {
            0..NAME_HEAD => Err(Fault::Cut),
            _ => split_name(key).ok_or(Fault::NoGeneration),
        };
        // The name of a row that is nothing but its name.
        let bare = || match name()? {
            (_, prefix, generation, []) => Ok((prefix, generation)),
            _ => Err(Fault::Trailing),
        };
        Ok(match column {
            Column::Data | Column::Aux | Column::Roots | Column::Meta => {
                let (_, prefix, generation, key) = name()?;
                Self::Record {
                    column,
                    prefix,
                    generation,
                    key,
                }
            }
            Column::Namespaces => {
                let (prefix, generation) = bare()?;
                Self::Namespace { prefix, generation }
            }
            Column::Drops => {
                let (prefix, generation) = bare()?;
                Self::Drop { prefix, generation }
            }
            Column::Marks => {
                let (&line, prefix) = rest.split_first().ok_or(Fault::Cut)?;
                Self::Mark {
                    line: Column::of_line(line)?,
                    prefix: only_prefix(prefix)?,
                }
            }
            Column::Fringe => {
                let ([line, end], prefix) = rest.split_first_chunk().ok_or(Fault::Cut)?;
                let line = Column::of_line(*line)?;
                let end = match end {
                    0 => End::Low,
                    1 => End::High,
                    _ => return Err(Fault::Reserved),
                };
                match prefix {
                    [] => Self::Bound { line, end },
                    _ => Self::Fringe {
                        line,
                        end,
                        prefix: only_prefix(prefix)?,
                    },
                }
            }
        })
    }

    /// Appends the row's key to `out`, or says why it is none: a column
    /// that holds no records where one that does is asked for. Nothing is
    /// appended then.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        match *self {
            Self::Record {
                column,
                prefix,
                generation,
                key,
            } => {
                out.extend_from_slice(&name_head(column.line()?, prefix, generation));
                out.extend_from_slice(key);
            }
            Self::Namespace { prefix, generation } => {
                out.extend_from_slice(&name_head(Column::Namespaces.code(), prefix, generation));
            }
            Self::Drop { prefix, generation } => {
                out.extend_from_slice(&name_head(Column::Drops.code(), prefix, generation));
            }
            Self::Mark { line, prefix } => {
                out.extend_from_slice(&[Column::Marks.code(), line.line()?]);
                out.extend_from_slice(prefix);
            }
            Self::Bound { line, end } => {
                out.extend_from_slice(&[Column::Fringe.code(), line.line()?, end as u8]);
            }
            Self::Fringe { line, end, prefix } => {
                out.extend_from_slice(&[Column::Fringe.code(), line.line()?, end as u8]);
                out.extend_from_slice(prefix);
            }
        }
        Ok(())
    }

    /// The row's key.
    pub fn key(&self) -> Result<Vec<u8>, Fault> {
        let mut out = Vec::with_capacity(NAME_HEAD);
        self.write(&mut out)?;
        Ok(out)
    }

    /// Whether the log states a put of the row in an entry of its own and
    /// not as a flat put: the entry of a namespace and a drop record,
    /// whose root the log names by identity.
    pub const fn has_own_entry(&self) -> bool {
        matches!(self, Self::Namespace { .. } | Self::Drop { .. })
    }
}

/// No element hosts the Merk.
pub(crate) const UNHOSTED: u8 = 1;
/// The Merk has a root.
pub(crate) const ROOT: u8 = 1 << 1;
/// The Merk holds a record that no node links.
pub(crate) const UNLINKED: u8 = 1 << 2;
const OWN_VALUES: u8 = 1 << 3;
const ENTRY_BITS: u8 = 0b1111;

/// The bytes of a namespace's entry before its root's place.
const ENTRY_HEAD: usize = 3;

/// The first bytes of a namespace's entry, in a page and in the log: the
/// tree type, the flags and the columns.
pub(crate) struct EntryHead {
    /// The type of the tree.
    pub(crate) tree_type: u8,
    /// The flags, of which only those in `known` are set.
    pub(crate) flags: u8,
    /// The columns that hold records.
    pub(crate) columns: Columns,
}

impl EntryHead {
    /// Reads the three bytes, of which the flags may have the bits
    /// `known`, for a drop record where `dropped` says so.
    pub(crate) fn read(bytes: [u8; ENTRY_HEAD], known: u8, dropped: bool) -> Result<Self, Fault> {
        let [tree_type, flags, columns] = bytes;
        if flags & !known != 0 {
            return Err(Fault::Reserved);
        }
        let columns = Columns::from_code(columns)?;
        // Whether a Merk has a root and where its values lie is said here
        // only where no element hosts it, and a drop record hosts.
        if flags & UNHOSTED == 0 && (flags & !UNLINKED != 0 || dropped) {
            return Err(Fault::HostedFlags);
        }
        Self::check(flags, columns)?;
        Ok(Self {
            tree_type,
            flags,
            columns,
        })
    }

    /// What the flags and the columns of an entry hold each other to. A
    /// record that no node links is a flat record of the data column, so
    /// an entry that says the Merk holds one names that column. And the
    /// entry of a Merk that an element hosts names a column: one that
    /// names none says nothing.
    fn check(flags: u8, columns: Columns) -> Result<(), Fault> {
        if flags & UNLINKED != 0 && !columns.has(Column::Data) {
            return Err(Fault::Column);
        }
        if flags & UNHOSTED == 0 && columns.is_empty() {
            return Err(Fault::Empty);
        }
        Ok(())
    }

    /// The three bytes, or the fault of an entry that is none
    /// ([`Self::check`]).
    pub(crate) fn bytes(tree_type: u8, flags: u8, columns: Columns) -> Result<[u8; 3], Fault> {
        Self::check(flags, columns)?;
        Ok([tree_type, flags, columns.code()])
    }
}

/// Reads a place that has to name a record.
fn read_place(bytes: [u8; NodePlace::ENCODED_LEN]) -> Result<NodePlace, Fault> {
    let fault = match Slot::decode(bytes[4]) {
        Some(_) => Fault::NoPage,
        None => Fault::NoSlot,
    };
    NodePlace::decode(bytes).ok_or(fault)
}

/// What only its host says of a Merk, for a Merk that no element hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Unhosted {
    /// The place of the Merk's root, or `None` for a Merk with no node.
    pub root: Option<NodePlace>,
    /// Every value of the Merk lies in value pages of the Merk's own.
    pub own_value_pages: bool,
}

impl Unhosted {
    fn flags(&self) -> u8 {
        UNHOSTED
            | (u8::from(self.root.is_some()) * ROOT)
            | (u8::from(self.own_value_pages) * OWN_VALUES)
    }
}

/// The entry of a namespace among the namespaces.
///
/// A namespace has one where no element hosts its Merk, and where it
/// holds flat records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceEntry {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The columns that hold records of the namespace.
    pub columns: Columns,
    /// The Merk holds a record that no node links. Of a Merk that an
    /// element hosts the host's record says so too, and is the one to
    /// believe: the entry says the same.
    pub unlinked: bool,
    /// What only a host would say of the Merk, where no element hosts it.
    pub unhosted: Option<Unhosted>,
}

impl NamespaceEntry {
    /// The bytes of the longest entry.
    pub const MAX_LEN: usize = ENTRY_HEAD + NodePlace::ENCODED_LEN;

    /// Appends the entry to `out`, or says why it is none: an entry of a
    /// namespace that an element hosts and that holds no record, or one
    /// whose Merk holds a record that no node links and that does not
    /// name the data column. Nothing is appended then.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        let flags =
            self.unhosted.map_or(0, |merk| merk.flags()) | (u8::from(self.unlinked) * UNLINKED);
        out.extend_from_slice(&EntryHead::bytes(self.tree_type, flags, self.columns)?);
        if let Some(root) = self.unhosted.and_then(|merk| merk.root) {
            out.extend_from_slice(&root.encode());
        }
        Ok(())
    }

    /// Reads an entry from the value of its row.
    pub fn read(value: &[u8]) -> Result<Self, Fault> {
        Self::read_as(value, false)
    }

    fn read_as(value: &[u8], dropped: bool) -> Result<Self, Fault> {
        let (head, rest) = value.split_first_chunk().ok_or(Fault::Cut)?;
        let head = EntryHead::read(*head, ENTRY_BITS, dropped)?;
        let (root, rest) = match head.flags & ROOT {
            0 => (None, rest),
            _ => {
                let (place, rest) = rest.split_first_chunk().ok_or(Fault::Cut)?;
                (Some(read_place(*place)?), rest)
            }
        };
        if !rest.is_empty() {
            return Err(Fault::Trailing);
        }
        Ok(Self {
            tree_type: head.tree_type,
            columns: head.columns,
            unlinked: head.flags & UNLINKED != 0,
            unhosted: (head.flags & UNHOSTED != 0).then_some(Unhosted {
                root,
                own_value_pages: head.flags & OWN_VALUES != 0,
            }),
        })
    }
}

/// What a drop record holds of the subtree that was dropped: the bytes of
/// a namespace's entry, of a Merk that the record hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    /// The type of the tree, as the one byte its writer gives it.
    pub tree_type: u8,
    /// The columns that hold records of the subtree's own namespace.
    pub columns: Columns,
    /// The subtree's Merk holds a record that no node links.
    pub unlinked: bool,
    /// The subtree's Merk.
    pub merk: Unhosted,
}

impl Dropped {
    /// The bytes of the longest one.
    pub const MAX_LEN: usize = NamespaceEntry::MAX_LEN;

    /// Appends it to `out`, or says why it is none: its Merk holds a record
    /// that no node links and it does not name the data column. Nothing is
    /// appended then.
    pub fn write(&self, out: &mut Vec<u8>) -> Result<(), Fault> {
        let flags = self.merk.flags() | (u8::from(self.unlinked) * UNLINKED);
        out.extend_from_slice(&EntryHead::bytes(self.tree_type, flags, self.columns)?);
        if let Some(root) = self.merk.root {
            out.extend_from_slice(&root.encode());
        }
        Ok(())
    }

    /// Reads one from the value of its row.
    pub fn read(value: &[u8]) -> Result<Self, Fault> {
        let entry = NamespaceEntry::read_as(value, true)?;
        Ok(Self {
            tree_type: entry.tree_type,
            columns: entry.columns,
            unlinked: entry.unlinked,
            merk: entry.unhosted.ok_or(Fault::HostedFlags)?,
        })
    }
}

/// The generations of the namespaces above a prefix of the fringe, from
/// the top down, read where they lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Generations<'a>(&'a [[u8; Generation::ENCODED_LEN]]);

impl<'a> Generations<'a> {
    /// The generations that `value` holds, or the fault of bytes that are
    /// no whole generations.
    pub fn read(value: &'a [u8]) -> Result<Self, Fault> {
        let (fields, rest) = value.as_chunks();
        if !rest.is_empty() {
            return Err(Fault::Cut);
        }
        match fields
            .iter()
            .all(|field| Generation::decode(*field).is_some())
        {
            true => Ok(Self(fields)),
            false => Err(Fault::NoGeneration),
        }
    }

    /// Appends `generations` to `out`, as the value of their row.
    pub fn write(generations: &[Generation], out: &mut Vec<u8>) {
        out.extend(
            generations
                .iter()
                .flat_map(|generation| generation.encode()),
        );
    }

    /// How many there are.
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there is none: the prefix is of a namespace at the top.
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The generations, from the top down.
    pub fn iter(&self) -> impl Iterator<Item = Generation> + 'a {
        (self.0.iter()).filter_map(|field| Generation::decode(*field))
    }
}

/// Reads the value of a bound's row: the prefix from which outwards,
/// itself counted, the fringe holds every prefix of its line that has a
/// record.
pub fn read_bound(value: &[u8]) -> Result<&Prefix, Fault> {
    only_prefix(value)
}

/// Checks the value `value` of the row with the key `key`, and says what
/// the row is. The value of a record is its own and is not looked at.
pub fn check_row<'a>(key: &'a [u8], value: &[u8]) -> Result<Row<'a>, Fault> {
    let row = Row::of(key)?;
    match row {
        Row::Record { .. } => Ok(()),
        Row::Namespace { .. } => NamespaceEntry::read(value).map(|_| ()),
        Row::Drop { .. } => Dropped::read(value).map(|_| ()),
        Row::Mark { .. } if value.is_empty() => Ok(()),
        Row::Mark { .. } => Err(Fault::Trailing),
        Row::Bound { .. } => read_bound(value).map(|_| ()),
        Row::Fringe { .. } => Generations::read(value).map(|_| ()),
    }?;
    Ok(row)
}

#[cfg(test)]
mod tests;
