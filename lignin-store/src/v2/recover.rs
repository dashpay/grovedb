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
//! - **RC6. The pins that stand are those of the base and those made
//!   behind it, less those released,** and only their tables are read:
//!   the pages of a pin that was released may hold anything by then. A
//!   place that the pages of a write-back left and that its record does
//!   not free is one that a pin holds: a pin that stands, whose table
//!   names it, or one that a later record releases and frees.
//! - **RC7. The record of a pin is held to its lists as far as the open
//!   can read what was durable then.** A pin that stands takes back every
//!   place that its table names and that neither the table nor a pin
//!   named when it was made, where every pin of that moment still stands.
//!   A release frees no place that the table names, and it frees each
//!   place that a write-back behind the base left for its pin (RC6). Its
//!   list is held to nothing else: the table of the pin it releases is
//!   not read any more, so a place more that nothing names, or one less
//!   that the pin held from before the base, is not found. No account
//!   rests on the list: the account of the places that an open makes is
//!   of the table as the records leave it and of the pins that stand,
//!   and of nothing that a release says.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use lignin_format::{
    v2::{manifest::Manifest, Adopted, Epoch, PageNumber, Place},
    CommitVersion,
};
use lignin_io::Vfs;

use super::{
    base::{check_free_map, read_pin_table, read_table, space_of, Lies, ReadPlace},
    error::Error,
    journal::{read_entries, Entry, Recorded},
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
    pub(crate) records: Vec<Entry>,
    /// The pins that stand, each with the table of the state it holds and
    /// the places that table lies in.
    pub(crate) pins: Vec<(u64, Table, Lies)>,
    /// The groups of the commits above the covered one.
    pub(crate) log: LogRead,
    /// The pages those commits adopted, in the order of the commits.
    pub(crate) adoptions: Vec<(CommitVersion, Adopted)>,
}

/// Applies `record` to `table` as [`apply_with`] does, in a store with no
/// pin.
#[cfg(test)]
pub(crate) fn apply(table: &Table, record: &Recorded, order: u64) -> Result<Table, Error> {
    apply_with(table, record, order, &|_, _| false)
}

/// Applies `record` to `table` (RC3, RC4), and answers the table of the
/// epoch it makes, which is given the order `order`. `held` says whether
/// a pin holds the place that a page had.
pub(crate) fn apply_with(
    table: &Table,
    record: &Recorded,
    order: u64,
    held: &dyn Fn(PageNumber, Place) -> bool,
) -> Result<Table, Error> {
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
    let mut left: Vec<(Place, PageNumber)> = Vec::with_capacity(record.freed.len());
    for page in &record.pages {
        match (edit.set(page.page, page.place), page.place) {
            (Some(old), _) => left.push((old, page.page)),
            (None, Some(_)) => {}
            (None, None) => {
                return Err(Error::Damaged {
                    what: "a record gives up a page that the table does not have",
                });
            }
        }
    }
    left.sort_unstable();
    // It frees the places that its pages left, but for those that a pin
    // holds, and no other.
    let mut freed = record.freed.iter().peekable();
    for (place, page) in left {
        if freed.next_if_eq(&&place).is_none() && !held(page, place) {
            return Err(Error::Damaged {
                what: "a record frees other places than its pages left",
            });
        }
    }
    if freed.next().is_some() {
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
    let records = read_entries(vfs, dir, &manifest.files, base.journal, rules)?;
    // The pins that stand where the journal ends: those of the base and
    // those made behind it, less those released. Only their tables are
    // read: the pages of a pin that was released may hold anything by
    // now.
    let mut standing: BTreeMap<u64, (Epoch, Vec<Place>)> = (manifest.pins.iter())
        .map(|pin| (pin.id, (pin.epoch, pin.directory.clone())))
        .collect();
    let mut released_of_base = false;
    for entry in &records {
        match entry {
            Entry::WriteBack(_) => {}
            Entry::PinMade(pin) => {
                let pinned = (pin.epoch, pin.directory.clone());
                if standing.insert(pin.id, pinned).is_some() {
                    return Err(Error::Damaged {
                        what: "a record makes a pin under an id that a pin has",
                    });
                }
            }
            Entry::PinReleased { id, .. } => {
                if standing.remove(id).is_none() {
                    return Err(Error::Damaged {
                        what: "a record releases a pin that the store does not have",
                    });
                }
                released_of_base |= manifest.pins.iter().any(|pin| pin.id == *id);
            }
        }
    }
    let mut pins = Vec::with_capacity(standing.len());
    for (id, (epoch, directory)) in standing {
        let (pinned, lay) = read_pin_table(epoch, &directory, read, Arc::default())?;
        pins.push((id, pinned, lay));
    }
    // The base is what its table, its own pages and its pins say, and
    // its free map says the same. Where a pin of the base was released
    // behind it, what that pin held cannot be made again from its table:
    // the map is then held only to leave nothing free that is named.
    let of_base: Vec<(&Table, &Lies)> = (pins.iter())
        .filter(|(id, ..)| manifest.pins.iter().any(|pin| pin.id == *id))
        .map(|(_, pinned, lay)| (pinned, lay))
        .collect();
    let at_base = space_of(&base_table, &lies, &of_base, files, limit)?;
    check_free_map(&at_base, &base.free_map, extents, read, !released_of_base)?;

    // The table that the ledger goes on from is another state than the
    // base's, which shares its parts.
    let mut order = base_table.order() + 1;
    let mut table = Edit::of(&base_table).finish(base_table.head(), base_table.moved_list(), order);
    // The pins that stand at each point of the journal, by their ids,
    // and the table of each that stands at its end.
    let mut now: Vec<u64> = manifest.pins.iter().map(|pin| pin.id).collect();
    let read = |id: u64| {
        (pins.iter())
            .find(|(pin, ..)| *pin == id)
            .map(|(_, pinned, _)| pinned)
    };
    for (at, entry) in records.iter().enumerate() {
        let record = match entry {
            Entry::WriteBack(record) => record,
            Entry::PinMade(made) => {
                // What it takes back (RC7), where the tables of all the
                // pins of this moment can be read.
                if let Some(pinned) = read(made.id)
                    && now.iter().all(|id| read(*id).is_some())
                {
                    let named = |page: PageNumber, place: Place| {
                        table.place(page) == Some(place)
                            || made.taken_back.binary_search(&place).is_ok()
                            || (now.iter().filter_map(|id| read(*id)))
                                .any(|other| other.place(page) == Some(place))
                    };
                    if pinned.pages().any(|(page, place)| !named(page, place)) {
                        return Err(Error::Damaged {
                            what: "the record of a pin does not take back a place that its table names and nothing else named",
                        });
                    }
                }
                now.push(made.id);
                continue;
            }
            Entry::PinReleased { id, freed } => {
                now.retain(|pin| pin != id);
                if (table.pages()).any(|(_, place)| freed.binary_search(&place).is_ok()) {
                    return Err(Error::Damaged {
                        what: "the record of a release frees a place that the table names",
                    });
                }
                continue;
            }
        };
        // A place that the pages of a record left and that it does not
        // free is one that a pin holds: a pin that stands, whose table
        // names it, or one that a later record releases, which frees it.
        let held = |page: PageNumber, place: Place| {
            (pins.iter()).any(|(_, pinned, _)| pinned.place(page) == Some(place))
                || records[at + 1..].iter().any(|later| {
                    matches!(later, Entry::PinReleased { freed, .. }
                        if freed.binary_search(&place).is_ok())
                })
        };
        order += 1;
        table = apply_with(&table, record, order, &held)?;
    }
    let all: Vec<(&Table, &Lies)> = (pins.iter())
        .map(|(_, pinned, lay)| (pinned, lay))
        .collect();
    let space = space_of(&table, &lies, &all, files, limit)?;
    let named = |place: Place| files.iter().any(|(file, _)| *file == place.file());
    if table.pages().any(|(_, place)| !named(place)) {
        return Err(Error::Damaged {
            what: "the table names a place in a page file that the manifest does not name",
        });
    }

    let covered = table.head().covers;
    let log = read_log(vfs, dir, &manifest.files, base.log, covered, rules)?;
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
                // A place that the table of a pin names for the page is
                // taken by the pin, and the commit adopts it all the same.
                None if space.state(adopted.place) != PlaceState::Free
                    && !(pins.iter()).any(|(_, pinned, _)| {
                        pinned.place(adopted.page) == Some(adopted.place)
                    }) =>
                {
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
        pins,
        log,
        adoptions,
    })
}

#[cfg(test)]
mod tests;
