//! A base: the table and the places of one epoch as pages, and the
//! manifest that names them.
//!
//! A base is what an open starts from (`docs/lignindb/v2-files.md`,
//! section 4): the pages of the table, the pages of their directory, and
//! the pages of the free map, each at a place of its own, and the manifest
//! with the places of the directory and of the free map. This module
//! writes those pages from a state of the table and the account of the
//! places, and reads them back.
//!
//! **The free map is made from what is taken.** A place is free in it
//! unless something that the base itself makes durable names it: the
//! table, or a page the base lies in. What only the store that runs
//! holds is free in it, because a crash forgets it.

use std::sync::Arc;

use lignin_format::v2::{
    free::first_index,
    manifest::Base,
    table::{table_directory_page, table_page},
    FreeMapBuilder, FreeMapPage, Image, Place, TableDirectoryPage, TablePage, FREE_MAP_PLACES,
    PAGE_SIZE, TABLE_ENTRIES,
};

use super::{
    error::Error,
    space::{PlaceState, Space},
    table::{Edit, Head, Lineage, Table},
};

/// A page of a base, to write at its place.
pub(crate) struct OwnPage {
    pub(crate) place: Place,
    pub(crate) image: Image,
}

impl std::fmt::Debug for OwnPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OwnPage({:?})", self.place)
    }
}

/// The pages a base lies in, by their places.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Lies {
    /// The table pages, by their indexes; `None` where no page number of
    /// the index's range is in use.
    pub(crate) table: Vec<Option<Place>>,
    /// The directory pages, by their indexes.
    pub(crate) directory: Vec<Place>,
    /// The pages of the free map: file by file, and in a file by the
    /// index they begin at.
    pub(crate) free_map: Vec<Place>,
}

impl Lies {
    /// Every place the base lies in.
    pub(crate) fn places(&self) -> impl Iterator<Item = Place> + '_ {
        (self.table.iter().flatten())
            .chain(&self.directory)
            .chain(&self.free_map)
            .copied()
    }
}

fn format(error: lignin_format::v2::Error) -> Error {
    Error::File(error)
}

/// How many pages the free map of a file has whose highest place that is
/// not free has the index `extent`.
fn free_map_pages(extent: u32) -> u32 {
    extent.div_ceil(FREE_MAP_PLACES as u32)
}

/// Takes the lowest free place for a page of the base, and notes it in
/// `taken`.
fn take(space: &mut Space, taken: &mut Vec<Place>) -> Result<Place, Error> {
    let place = space.lowest_free(None).ok_or(Error::NoPlace)?;
    (space.change(place, PlaceState::Free, PlaceState::Taken)).map_err(Error::Misplaced)?;
    taken.push(place);
    Ok(place)
}

/// Runs the layout `lay`, which notes each place it takes. Where it
/// fails, those places are free again: a layout that was not made holds
/// nothing, so that no place is left taken which no base, no pin and no
/// record names.
fn all_or_none<T>(
    space: &mut Space,
    lay: impl FnOnce(&mut Space, &mut Vec<Place>) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut taken = Vec::new();
    let laid = lay(space, &mut taken);
    if laid.is_err() {
        for place in taken {
            (space.change(place, PlaceState::Taken, PlaceState::Free)).map_err(Error::Misplaced)?;
        }
    }
    laid
}

/// Lays the base of `table` out: gives each of its pages a place, which
/// `space` has as taken from here on, and makes the images. A layout that
/// fails takes no place: `space` is as it was.
///
/// `shared` is a base that is in force and its table: a table page of it
/// whose part did not change is not written again, and stays where it
/// lies.
pub(crate) fn lay_out(
    table: &Table,
    space: &mut Space,
    shared: Option<(&Table, &Lies)>,
) -> Result<(Lies, Vec<OwnPage>), Error> {
    lay_out_with(table, space, shared, &[], true)
}

/// A pin as the account of the places has it: its table, and the pages
/// that table lies in.
pub(crate) type PinPlaces<'a> = (&'a Table, &'a Lies);

/// As [`lay_out`], for a store whose pins `pins` stand: what they hold is
/// not free in the map. With `clean` false it is the planted defect of
/// `Rule::CleanFreeMap`: the free map says what `space` says, with every
/// place that the running store holds or has given out.
pub(crate) fn lay_out_with(
    table: &Table,
    space: &mut Space,
    shared: Option<(&Table, &Lies)>,
    pins: &[PinPlaces<'_>],
    clean_map: bool,
) -> Result<(Lies, Vec<OwnPage>), Error> {
    all_or_none(space, |space, taken| {
        base_pages(table, space, shared, pins, clean_map, taken)
    })
}

/// The layout of [`lay_out_with`], which notes each place it takes in
/// `taken`.
fn base_pages(
    table: &Table,
    space: &mut Space,
    shared: Option<(&Table, &Lies)>,
    pins: &[PinPlaces<'_>],
    clean_map: bool,
    taken: &mut Vec<Place>,
) -> Result<(Lies, Vec<OwnPage>), Error> {
    let (mut lies, mut pages) = table_pages(table, space, shared, taken)?;
    // The free map is of what the table and the base's own pages name,
    // and of nothing else that the store holds or has taken while it
    // runs. It has a page for every 32,672 places up to the last one that
    // is taken so, and its own pages are among those places.
    // A file that the store inherited has no page of the map: the account
    // of the base has to know it as one.
    let files: Vec<(u8, bool)> = space.files().collect();
    let clean = loop {
        let clean = space_of(table, &lies, pins, &files, space.limit())?;
        let needed: u32 = clean
            .own_files()
            .map(|file| free_map_pages(clean.taken_extent(file)))
            .sum();
        if lies.free_map.len() as u32 >= needed {
            break clean;
        }
        lies.free_map.push(take(space, taken)?);
    };
    lies.free_map.sort_unstable();
    let mut places = lies.free_map.clone().into_iter();
    let mut ordered = Vec::with_capacity(lies.free_map.len());
    for file in clean.own_files() {
        for page in 0..free_map_pages(clean.taken_extent(file)) {
            let place = places.next().ok_or(Error::Damaged {
                what: "the free map has fewer places than pages",
            })?;
            let mut builder = FreeMapBuilder::new(file, page).map_err(format)?;
            let first = first_index(page).ok_or(Error::NoPlace)?;
            let last = first
                .saturating_add(FREE_MAP_PLACES as u32 - 1)
                .min(Place::MAX_INDEX);
            for index in first..=last {
                let at = Place::new(file, index).ok_or(Error::NoPlace)?;
                let free = match clean_map {
                    true => clean.state(at) != PlaceState::Taken,
                    false => space.state(at) == PlaceState::Free,
                };
                if free {
                    builder.free(at).map_err(format)?;
                }
            }
            pages.push(OwnPage {
                place,
                image: builder.finish(place),
            });
            ordered.push(place);
        }
    }
    lies.free_map = ordered;
    Ok((lies, pages))
}

/// How many pages the table of `table` is written as where none of them
/// is shared with another table: its table pages and their directory
/// pages. It is what a pin writes.
pub(crate) fn table_page_count(table: &Table) -> usize {
    let parts = table.parts();
    parts.iter().flatten().count() + parts.len().div_ceil(TABLE_ENTRIES)
}

/// Takes `count` places for the pages of a table, the lowest that are
/// free, which `space` has as taken from here on. All of them or none:
/// where one is not found, `space` is as it was.
pub(crate) fn take_places(space: &mut Space, count: usize) -> Result<Vec<Place>, Error> {
    all_or_none(space, |space, taken| {
        for _ in 0..count {
            take(space, taken)?;
        }
        Ok(taken.clone())
    })
}

/// Makes the pages of the table of `table`, with no free map and none of
/// them shared, at `places`: as many as [`table_page_count`] says, in
/// the order of a layout, the table pages by their indexes and then
/// their directory pages. No account of places is read or changed.
pub(crate) fn table_pages_at(
    table: &Table,
    places: &[Place],
) -> Result<(Lies, Vec<OwnPage>), Error> {
    let mut left = places.iter().copied();
    let mut next = || left.next().ok_or(Error::NoPlace);
    let mut lies = Lies::default();
    let mut pages = Vec::with_capacity(places.len());
    for (index, part) in table.parts().iter().enumerate() {
        let Some(part) = part else {
            lies.table.push(None);
            continue;
        };
        let place = next()?;
        let number = u32::try_from(index).map_err(|_| Error::NoNumber)?;
        let image = table_page(number, part.written(), place).map_err(format)?;
        pages.push(OwnPage { place, image });
        lies.table.push(Some(place));
    }
    for (index, entries) in lies.table.chunks(TABLE_ENTRIES).enumerate() {
        let last = (entries.iter())
            .rposition(Option::is_some)
            .ok_or(Error::Damaged {
                what: "the table has a gap of a whole directory page, which its format does not \
                       write",
            })?;
        let place = next()?;
        let image = table_directory_page(index as u32, &entries[..=last], place).map_err(format)?;
        pages.push(OwnPage { place, image });
        lies.directory.push(place);
    }
    Ok((lies, pages))
}

/// The layout of the pages of a table for a base, which notes each place
/// it takes in `taken`. A table page of `shared` whose part did not
/// change is not written again, and stays where it lies.
fn table_pages(
    table: &Table,
    space: &mut Space,
    shared: Option<(&Table, &Lies)>,
    taken: &mut Vec<Place>,
) -> Result<(Lies, Vec<OwnPage>), Error> {
    let mut lies = Lies::default();
    let mut pages = Vec::new();
    for (index, part) in table.parts().iter().enumerate() {
        let Some(part) = part else {
            lies.table.push(None);
            continue;
        };
        let kept = shared.and_then(|(before, lay)| {
            (table.shares_part(before, index)).then(|| lay.table.get(index).copied().flatten())?
        });
        let place = match kept {
            Some(place) => place,
            None => {
                let place = take(space, taken)?;
                let number = u32::try_from(index).map_err(|_| Error::NoNumber)?;
                let image = table_page(number, part.written(), place).map_err(format)?;
                pages.push(OwnPage { place, image });
                place
            }
        };
        lies.table.push(Some(place));
    }
    for (index, places) in lies.table.chunks(TABLE_ENTRIES).enumerate() {
        let last = places.iter().rposition(Option::is_some).ok_or(Error::Damaged {
            what: "the table has a gap of a whole directory page, which its format does not write",
        })?;
        let place = take(space, taken)?;
        let image = table_directory_page(index as u32, &places[..=last], place).map_err(format)?;
        pages.push(OwnPage { place, image });
        lies.directory.push(place);
    }
    Ok((lies, pages))
}

/// The last place of each page file of `files` that the base of `table`,
/// which lies in `lies`, or one of the pins `pins` has taken: what a
/// manifest says of the length of a page file.
pub(crate) fn extents_of(
    table: &Table,
    lies: &Lies,
    pins: &[PinPlaces<'_>],
    files: &[(u8, bool)],
    limit: u32,
) -> Result<Vec<(u8, u32)>, Error> {
    let clean = space_of(table, lies, pins, files, limit)?;
    Ok((files.iter())
        .map(|(file, _)| (*file, clean.taken_extent(*file)))
        .collect())
}

/// What reads a page of a base: the bytes at a place.
pub(crate) trait ReadPlace {
    fn read(&self, place: Place, image: &mut Image) -> Result<(), Error>;
}

/// Reads the table pages that the directory pages at `directory` name:
/// the places of the page numbers, and where the table pages lie, by
/// their indexes.
fn read_directory(
    directory: &[Place],
    read: &dyn ReadPlace,
    lineage: Arc<Lineage>,
) -> Result<(Edit, Vec<Option<Place>>), Error> {
    let mut table_pages = Vec::new();
    let mut edit = Edit::of(&Table::empty(lineage));
    let mut image = [0; PAGE_SIZE];
    for (index, &place) in directory.iter().enumerate() {
        read.read(place, &mut image)?;
        let directory = TableDirectoryPage::open(&image, index as u32, place).map_err(format)?;
        directory.check().map_err(format)?;
        let mut page = [0; PAGE_SIZE];
        for position in 0..TABLE_ENTRIES {
            let at = directory.place(position).map_err(format)?;
            table_pages.push(at);
            let Some(at) = at else { continue };
            let number = (index * TABLE_ENTRIES + position) as u32;
            read.read(at, &mut page)?;
            let table = TablePage::open(&page, number, at).map_err(format)?;
            table.check().map_err(format)?;
            for entry in 0..table.count() {
                if let Some(place) = table.place(entry).map_err(format)? {
                    let page = lignin_format::v2::TablePosition::number(number, entry).ok_or(
                        Error::Damaged {
                            what: "a table page names a page number that is none",
                        },
                    )?;
                    edit.set(page, Some(place));
                }
            }
        }
    }
    while let Some(None) = table_pages.last() {
        table_pages.pop();
    }
    Ok((edit, table_pages))
}

/// Reads the table of a pin of the epoch `epoch` whose directory pages
/// lie at `directory`, and the places it lies in. Of what its state
/// stood for, a pin's record keeps the epoch alone.
pub(crate) fn read_pin_table(
    epoch: lignin_format::v2::Epoch,
    directory: &[Place],
    read: &dyn ReadPlace,
    lineage: Arc<Lineage>,
) -> Result<(Table, Lies), Error> {
    let (edit, table_pages) = read_directory(directory, read, lineage)?;
    let lies = Lies {
        table: table_pages,
        directory: directory.to_vec(),
        free_map: Vec::new(),
    };
    let head = Head {
        epoch,
        ..Head::EMPTY
    };
    Ok((edit.finish(head, Arc::from(Vec::new()), 0), lies))
}

/// Reads the table of the base `base` and the places it lies in.
pub(crate) fn read_table(
    base: &Base,
    read: &dyn ReadPlace,
    lineage: Arc<Lineage>,
) -> Result<(Table, Lies), Error> {
    let (edit, table_pages) = read_directory(&base.directory, read, lineage)?;
    let lies = Lies {
        table: table_pages,
        directory: base.directory.clone(),
        free_map: base.free_map.clone(),
    };
    let head = Head {
        epoch: base.epoch,
        covers: base.covers,
        counter: base.counter,
        flat_root: base.flat_root,
    };
    let table = edit.finish(head, Arc::from(base.moved.clone()), 0);
    if table.highest() != base.pages {
        return Err(Error::Damaged {
            what:
                "the table of the base does not end at the highest page number the manifest names",
        });
    }
    Ok((table, lies))
}

/// The account of the places of a base: a place is taken where the table
/// names it, the base lies in it, the table of one of the pins `pins`
/// names it or that table lies in it, and free otherwise. `files` are the
/// page files, each with whether the store writes it.
pub(crate) fn space_of(
    table: &Table,
    lies: &Lies,
    pins: &[PinPlaces<'_>],
    files: &[(u8, bool)],
    limit: u32,
) -> Result<Space, Error> {
    let mut space = Space::new(limit);
    for &(file, own) in files {
        space.add_file(file, own);
    }
    for place in table.pages().map(|(_, place)| place).chain(lies.places()) {
        (space.change(place, PlaceState::Free, PlaceState::Taken)).map_err(|_| Error::Damaged {
            what: "the base names one place twice",
        })?;
    }
    // A pin names many places that the table names too, and holds the
    // rest. The pages of its table are its own.
    for (pinned, _) in pins {
        for (_, place) in pinned.pages() {
            if space.state(place) == PlaceState::Free {
                (space.change(place, PlaceState::Free, PlaceState::Taken))
                    .map_err(Error::Misplaced)?;
            }
        }
    }
    for place in pins.iter().flat_map(|(_, lies)| lies.places()) {
        (space.change(place, PlaceState::Free, PlaceState::Taken)).map_err(|_| Error::Damaged {
            what: "a page of a pin's table lies at a place that something else names",
        })?;
    }
    Ok(space)
}

/// Holds the free map of a base against the account of its places: the
/// map has a page for every 32,672 places of each page file the store
/// writes, up to the last place the manifest gives the file (`files`), and
/// a place is free in it exactly where it is not taken. With `exact`
/// false the map may have more places as not free than `space` has as
/// taken, and none that is taken as free.
pub(crate) fn check_free_map(
    space: &Space,
    free_map: &[Place],
    files: &[(u8, u32)],
    read: &dyn ReadPlace,
    exact: bool,
) -> Result<(), Error> {
    let mut places = free_map.iter().copied();
    let mut image = [0; PAGE_SIZE];
    for &(file, extent) in files {
        for page in 0..free_map_pages(extent) {
            let place = places.next().ok_or(Error::Damaged {
                what: "the manifest names fewer pages of the free map than its files need",
            })?;
            let first = first_index(page).ok_or(Error::NoPlace)?;
            let last = first
                .saturating_add(FREE_MAP_PLACES as u32 - 1)
                .min(Place::MAX_INDEX);
            read.read(place, &mut image)?;
            let map = FreeMapPage::open(&image, file, first, place).map_err(format)?;
            map.check().map_err(format)?;
            for index in first..=last {
                let at = Place::new(file, index).ok_or(Error::NoPlace)?;
                let taken = space.state(at) == PlaceState::Taken;
                let agrees = match map.is_free(index) {
                    Some(free) => free != taken || (!exact && !free),
                    None => false,
                };
                if !agrees {
                    return Err(Error::Damaged {
                        what: "the free map of the base is not what its table and its own pages leave free",
                    });
                }
            }
        }
    }
    if places.next().is_some() {
        return Err(Error::Damaged {
            what: "the manifest names more pages of the free map than its files need",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
