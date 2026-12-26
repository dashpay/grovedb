//! Spine pages from held records: which records share a page, and the
//! image of a page.

use std::collections::VecDeque;

use lignin_format::v2::{
    spine::{self, HostedMerk},
    Image, NodePlace, PageNumber, Place, Slot, SpineBuilder,
};

use super::{
    error::MakeError,
    held::{Arena, At, ValueAt, NONE},
};

/// The bytes of a slot in a page's directory.
const SLOT_ENTRY: usize = 2;
/// What a record is shorter by for each child or hosted root that lies in
/// its own page: a slot where a page number and a slot would stand.
const NEAR: usize = NodePlace::ENCODED_LEN - Slot::ENCODED_LEN;

/// The least a page is filled to before the next one is begun, in percent.
pub(super) const LEAST_FILL: u8 = 50;

/// The bytes of a spine page that records and their slots may take where
/// pages are filled to `fill` percent.
pub(super) fn room(fill: u8) -> usize {
    spine::ROOM * usize::from(fill.clamp(LEAST_FILL, 100)) / 100
}

/// Lays out everything that is held under `root`, from the top: the
/// records of each page, in the order of their slots, and the bytes that
/// they and their slots take.
///
/// A page takes a record, then the records that one names (its children,
/// then the roots it hosts), then theirs, level by level, until one does
/// not fit. What is left over begins later pages, in the order it was
/// met, and a page that has taken all of one subtree goes on with the
/// next that waits. So a page holds the top of a subtree as far down as
/// it has room for, a small Merk lies in the page of its host, and small
/// subtrees beside each other share a page.
///
/// `begun` names a page of the plan that holds records already: its
/// position, the bytes they take with their slots, and how many they are.
/// That page takes what fits behind them, which may be nothing.
pub(super) fn plan(
    arena: &Arena,
    root: u32,
    room: usize,
    begun: Option<(usize, usize, usize)>,
) -> Vec<(Vec<u32>, usize)> {
    let mut pages = Vec::new();
    let mut waiting = VecDeque::from([root]);
    let mut near = VecDeque::new();
    while !waiting.is_empty() {
        let (mut used, held) = match begun {
            Some((position, used, held)) if position == pages.len() => (used, held),
            _ => (0, 0),
        };
        let mut page = Vec::new();
        loop {
            let (next, is_near) = match near.pop_front() {
                Some(next) => (next, true),
                None => match waiting.pop_front() {
                    Some(next) => (next, false),
                    None => break,
                },
            };
            let record = arena.get(next);
            // The record that names a near one is in this page, and is
            // shorter for it.
            let size = usize::from(record.alone) + SLOT_ENTRY - if is_near { NEAR } else { 0 };
            let count = held + page.len();
            if (used + size > room && count > 0) || count == Slot::PER_PAGE {
                match is_near {
                    true => near.push_front(next),
                    false => waiting.push_front(next),
                }
                break;
            }
            used += size;
            page.push(next);
            near.extend(record.held_below().filter(|&below| below != NONE));
        }
        waiting.extend(near.drain(..));
        pages.push((page, used));
    }
    pages
}

fn place_of(arena: &Arena, at: At) -> Option<NodePlace> {
    match at {
        At::Page(place) => Some(place),
        At::Held(index) => arena.get(index).placed,
    }
}

/// The image of the spine page `number` at `place` with `records` in its
/// slots, each of which has its place, as has every record they name.
/// `page` says in which value page a value outside its record lies. With
/// the image come the bytes its records and their slots take.
pub(super) fn image(
    arena: &Arena,
    records: &[u32],
    number: PageNumber,
    place: Place,
    page: &dyn Fn(ValueAt) -> Option<PageNumber>,
) -> Result<(Image, usize), MakeError> {
    const UNPLACED: MakeError =
        MakeError::Broken("a record of a page that is made names one without a place");
    const NO_PAGE: MakeError =
        MakeError::Broken("a record of a page that is made has a value in no page");
    let mut builder = SpineBuilder::new(number);
    let mut merks: Vec<HostedMerk> = Vec::new();
    for (slot, &index) in records.iter().enumerate() {
        let record = arena.get(index);
        let named = (record.left.iter().chain(&record.right).map(|link| link.at)).chain(
            match &record.hosting {
                super::held::HeldHosting::Merks(merks) => merks.as_ref(),
                _ => &[],
            }
            .iter()
            .filter_map(|merk| merk.root),
        );
        for at in named {
            place_of(arena, at).ok_or(UNPLACED)?;
        }
        if record.value != ValueAt::Inline {
            page(record.value).ok_or(NO_PAGE)?;
        }
        let node = record.node(
            &|at| place_of(arena, at).unwrap_or(NodePlace::new(number, Slot::MIN)),
            &|at| page(at).unwrap_or(number),
            &mut merks,
        );
        let slot = Slot::new(slot).ok_or(MakeError::Broken(
            "a page was planned with too many records",
        ))?;
        builder.push(slot, &node)?;
    }
    let used = builder.used();
    Ok((builder.finish(place)?, used))
}
