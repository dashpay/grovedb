//! Recovery: what an open reads of a store, in the order that makes one
//! state of it.
//!
//! # Rules
//!
//! - **RC1. The base, then the records, then the groups.** An open reads
//!   the base that the manifest names; applies the write-back records
//!   behind the base's position in the journal, in their order, up to the
//!   journal's end, and no record from before that position; and takes
//!   the groups of the commits above the last covered commit from the
//!   log.
//! - **RC2. One boundary decides for everything:** the commit that the
//!   last record covers, or the base where there is none. At or below it
//!   the table comes from the records, above it what a commit did comes
//!   from its group.
//! - **RC3. A record is applied only as a whole and only where it fits.**
//!   It makes the epoch after the one before it, covers no commit below
//!   the one before it covered, and frees exactly the places that its
//!   pages left. A record that does not is damage, and the store is not
//!   opened.
//! - **RC4. An adoption is nothing new only where number and place both
//!   agree with the table.** A page that a commit adopted enters the
//!   table at its place. Where the table has that number at that place
//!   already, nothing changes. The same number at another place, or the
//!   same place under another number, is damage.
//! - **RC5. An open changes nothing before all of this has read.**

use std::{path::Path, sync::Arc};

use lignin_format::{
    v2::{manifest::Manifest, Adopted, Place},
    CommitVersion,
};
use lignin_io::Vfs;

use super::{
    base::{check_free_map, read_table, space_of, Lies, ReadPlace},
    error::Error,
    journal::{read_journal, Recorded},
    log::{read_log, LogRead},
    rules::Rules,
    space::{PlaceState, Space},
    table::{Edit, Head, Table},
};

/// What an open read of a store.
#[derive(Debug)]
pub(crate) struct Recovered {
    /// The table of the base, and the places the base's pages lie at.
    pub(crate) base_table: Arc<Table>,
    pub(crate) lies: Lies,
    /// The table as the records left it. It shares every part with the
    /// base's that no record changed.
    pub(crate) table: Table,
    /// The places as the records left them: taken are those the table
    /// names and those of the base's own pages.
    pub(crate) space: Space,
    /// The records behind the base's position, which no base holds yet.
    pub(crate) records: Vec<Recorded>,
    /// The groups of the commits above the covered one.
    pub(crate) log: LogRead,
    /// The pages those commits adopted, in the order of the commits.
    pub(crate) adoptions: Vec<(CommitVersion, Adopted)>,
}

/// Applies `record` to `table` (RC3, RC4), and answers the table of the
/// epoch it makes, which is given the order `order`.
pub(crate) fn apply(table: &Table, record: &Recorded, order: u64) -> Result<Table, Error> {
    let before = table.head();
    if before.epoch.next() != Some(record.epoch) {
        return Err(Error::Damaged {
            what: "a record of the journal does not make the epoch after the one before it",
        });
    }
    if record.covers < before.covers || record.counter < before.counter {
        return Err(Error::Damaged {
            what:
                "a record of the journal covers a commit or has a counter below the one before it",
        });
    }
    let mut edit = Edit::of(table);
    for adopted in &record.adopted {
        match edit.place(adopted.page) {
            Some(place) if place == adopted.place => {}
            Some(_) => {
                return Err(Error::Damaged {
                    what: "a record adopts a page that the table has at another place",
                });
            }
            None => {
                edit.set(adopted.page, Some(adopted.place));
            }
        }
    }
    let mut left: Vec<Place> = Vec::with_capacity(record.freed.len());
    for page in &record.pages {
        match (edit.set(page.page, page.place), page.place) {
            (Some(old), _) => left.push(old),
            (None, Some(_)) => {}
            (None, None) => {
                return Err(Error::Damaged {
                    what: "a record gives up a page that the table does not have",
                });
            }
        }
    }
    left.sort_unstable();
    if left != record.freed {
        return Err(Error::Damaged {
            what: "a record frees other places than its pages left",
        });
    }
    if let Some(root) = record.flat_root
        && edit.place(root).is_none()
    {
        return Err(Error::Damaged {
            what: "a record names a root of the flat tree that the table does not have",
        });
    }
    let head = Head {
        epoch: record.epoch,
        covers: record.covers,
        counter: record.counter,
        flat_root: record.flat_root,
    };
    Ok(edit.finish(head, Arc::from(record.moved.as_slice()), order))
}

/// The page files of a store, as its manifest names them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageFiles<'a> {
    /// The files by their numbers, with whether they are the store's own.
    pub(crate) files: &'a [(u8, bool)],
    /// The last place of each file of its own that the manifest says is
    /// written.
    pub(crate) extents: &'a [(u8, u32)],
    /// The highest index a place may have.
    pub(crate) limit: u32,
}

/// Reads the store at `dir` that `manifest` names (RC1, RC5): its base
/// through `read`, its journal and its log.
pub(crate) fn recover(
    vfs: &dyn Vfs,
    dir: &Path,
    manifest: &Manifest,
    read: &dyn ReadPlace,
    pages: PageFiles<'_>,
    rules: Rules,
) -> Result<Recovered, Error> {
    let PageFiles {
        files,
        extents,
        limit,
    } = pages;
    let base = &manifest.base;
    let (base_table, lies) = read_table(base, read, Arc::default())?;
    // The base is what its table and its own pages say, and its free map
    // says the same.
    let at_base = space_of(&base_table, &lies, files, limit)?;
    check_free_map(&at_base, &base.free_map, extents, read)?;

    let records = read_journal(vfs, dir, &manifest.files, base.journal, rules)?;
    // The table that the ledger goes on from is another state than the
    // base's, which shares its parts.
    let mut order = base_table.order() + 1;
    let mut table = Edit::of(&base_table).finish(base_table.head(), base_table.moved_list(), order);
    for record in &records {
        order += 1;
        table = apply(&table, record, order)?;
    }
    let space = space_of(&table, &lies, files, limit)?;
    let named = |place: Place| files.iter().any(|(file, _)| *file == place.file());
    if table.pages().any(|(_, place)| !named(place)) {
        return Err(Error::Damaged {
            what: "the table names a place in a page file that the manifest does not name",
        });
    }

    let covered = table.head().covers;
    let log = read_log(vfs, dir, &manifest.files, base.log.file, covered, rules)?;
    let mut adoptions = Vec::new();
    for facts in &log.facts {
        for adopted in &facts.adopted {
            match table.place(adopted.page) {
                // Nothing new: number and place agree with the table.
                Some(place) if place == adopted.place => {}
                Some(_) => {
                    return Err(Error::Damaged {
                        what: "a commit adopts a page that the table has at another place",
                    });
                }
                None if space.state(adopted.place) != PlaceState::Free => {
                    return Err(Error::Damaged {
                        what: "a commit adopts a page at a place that another page has",
                    });
                }
                None => adoptions.push((facts.version, *adopted)),
            }
        }
    }
    // Two commits that adopt one place, or one number.
    let mut places: Vec<Place> = adoptions.iter().map(|(_, adopted)| adopted.place).collect();
    let mut numbers: Vec<_> = adoptions.iter().map(|(_, adopted)| adopted.page).collect();
    places.sort_unstable();
    numbers.sort_unstable();
    if places.windows(2).any(|pair| pair[0] == pair[1])
        || numbers.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(Error::Damaged {
            what: "two commits adopt one page or one place",
        });
    }
    // The account goes to the ledger with the adopted places still free:
    // it holds them itself.
    Ok(Recovered {
        base_table: Arc::new(base_table),
        lies,
        table,
        space,
        records,
        log,
        adoptions,
    })
}

#[cfg(test)]
mod tests;
