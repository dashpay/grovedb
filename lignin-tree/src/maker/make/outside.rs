//! The values that lie outside their records, for the maker of one
//! group: which value page each lies in after the group.
//!
//! # How a Merk's value pages are found
//!
//! A value page names no Merk, and a record that hosts a Merk says only
//! whether every value of it lies in pages of its own. So the pages of a
//! Merk are found from its records: each names the page of its value.
//!
//! - A Merk of at most [`SMALL_MERK`] nodes is read whole when a value
//!   of it needs a place: every value it has outside its records is then
//!   at hand.
//! - Of a larger Merk the maker asks, on each side of the new value's
//!   key, the nearest node whose own value does not wait for a page.
//!
//! # Where a value goes
//!
//! - **Into a page of the Merk's own.** Of a Merk that is read whole it
//!   is the page that holds the nearest key below the value's, and
//!   where no value below it lies in such a page, the nearest above. Of
//!   a larger Merk only those two nodes are asked: the page of the one
//!   below where it is a page of the Merk's own, else that of the one
//!   above where that is one. A page that then holds too much shares
//!   with pages around it, or they become more
//!   ([`Layout::after_insert`]); the pages around one that lost a value
//!   become one fewer where they then hold little enough, and a page
//!   that lost its last value leaves its Merk's pages
//!   ([`Layout::after_delete`]).
//! - **Into a shared page,** where a value comes to a Merk that is read
//!   whole and has no page of its own. Its values stay together in one
//!   page while they are less than half a page and the page has room.
//!   With half a page of them the Merk gets pages of its own. Otherwise
//!   they go together to the first shared page with room among those
//!   that the records in the spine page of the Merk's root name, then
//!   those in its host's page, of which no more than
//!   [`NEAR_VALUES`] are asked, and to a new page where there is none.
//! - A value of a larger Merk whose two neighbours lie in no page of the
//!   Merk's own goes alone into a shared page: the one it lay in, a
//!   neighbour's, one of the neighbourhood, a new one.
//!
//! A value that replaces the value of the same node in a page of a
//! Merk's own takes its place there. Whenever a value's entry goes to
//! another page, its record is written again: the record at hand, or
//! the one found by its key from the root of its Merk.

use std::cmp::Ordering;

use lignin_format::v2::{
    long::PageList,
    value::{self, EntryValue, ValuePage},
    Error as FormatError, Generation, Identity, LongIndexPage, PageNumber,
};
use lignin_store::v2::{Error as StoreError, Pages};

use super::{Host, Layout, To, Val, Vat};
use crate::maker::{
    error::{GroupFault, MakeError},
    held,
    values::{long_plan, Body, Entry, ENTRY_HEAD},
};

/// How many pages of a Merk's own share out what they hold where one
/// holds too much or lost a value.
const WINDOW: usize = 3;
/// The bytes that each page keeps to spare where pages share.
const SPARE: usize = 256;
/// The most nodes of a Merk that is read whole to find its values.
pub(super) const SMALL_MERK: usize = 64;
/// The most value pages that are read to find a shared page with room.
const NEAR_VALUES: usize = 8;
/// The bytes that the entries of a page of a Merk's own may take.
const ROOM: usize = value::OWN_ROOM;
/// The bytes of values with which a Merk gets pages of its own.
const HALF: usize = value::OWN_ROOM / 2;

/// The next page of a Merk's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// The page is its Merk's last.
    None,
    /// The page with this number, which was not read.
    At(PageNumber),
    /// The value page in memory with this index.
    In(usize),
}

/// One entry of a value page in memory.
#[derive(Debug)]
pub(super) struct Ve {
    pub entry: Entry,
    /// Of a value that is longer than a page and that the group stated:
    /// the bytes that go into pages of their own.
    pub fresh: Option<Vec<u8>>,
    /// The bytes the entry takes in a page.
    pub len: usize,
}

/// One value page in memory.
#[derive(Debug)]
pub(super) struct Vp {
    /// Its number in the epoch below, or `None` for a new page.
    pub number: Option<PageNumber>,
    /// It is a page of a Merk's own.
    pub own: bool,
    /// Its entries, in a page of a Merk's own in the order of the keys.
    pub entries: Vec<Ve>,
    pub next: Next,
    /// The hint at the page before, as it was read.
    pub before: Option<PageNumber>,
    /// The page before, where it is known.
    pub prev: Option<usize>,
    /// A key that is no higher than any the page holds or held.
    pub low: Vec<u8>,
    /// It is made again.
    pub dirty: bool,
    /// It lost an entry and was not looked at since.
    pub lost: bool,
    /// It holds nothing any more.
    pub gone: bool,
}

impl Vp {
    fn new(own: bool) -> Self {
        Self {
            number: None,
            own,
            entries: Vec::new(),
            next: Next::None,
            before: None,
            prev: None,
            low: Vec::new(),
            dirty: true,
            lost: false,
            gone: false,
        }
    }

    fn used(&self) -> usize {
        self.entries.iter().map(|entry| entry.len).sum()
    }
}

/// What the group did to the value of one node, where a value page is
/// in it.
#[derive(Debug)]
pub(super) struct Vop {
    pub key: Vec<u8>,
    pub identity: Identity,
    /// The node's record, or `None` for a node that is removed.
    pub rec: Option<usize>,
    /// The page that its value lay in.
    pub old: Option<Vat>,
    /// The value it has now, where that lies outside its record.
    pub new: Option<Vec<u8>>,
}

/// A Merk that the walk met.
#[derive(Debug)]
pub(super) struct Mrk {
    pub generation: Generation,
    pub root: Option<To>,
    /// The record that hosts it and its position there, or the root of
    /// the group that names it.
    pub host: Result<(usize, usize), usize>,
    /// Every value of it lies in value pages of its own: what was said
    /// in the epoch below, then what holds.
    pub own: bool,
    pub ops: Vec<Vop>,
    /// It has more nodes than are read whole.
    large: bool,
}

impl Mrk {
    pub fn new(
        generation: Generation,
        root: Option<To>,
        host: Result<(usize, usize), usize>,
        own: bool,
    ) -> Self {
        Self {
            generation,
            root,
            host,
            own,
            ops: Vec::new(),
            large: false,
        }
    }
}

/// How many of the entries of `sizes`, which follow each other, each of
/// `into` pages takes when they are shared out to about the same fill,
/// or `None` where the last page would not hold what is left.
fn parts_of(sizes: &[usize], into: usize) -> Option<Vec<usize>> {
    let mut left: usize = sizes.iter().sum();
    let mut parts = Vec::with_capacity(into);
    let mut at = 0;
    for part in 0..into {
        let (target, last) = (left / (into - part), part + 1 == into);
        let (from, mut used) = (at, 0);
        while let Some(&bytes) = sizes.get(at) {
            let full = used + bytes > ROOM || (!last && used + bytes / 2 > target);
            if full && at > from {
                break;
            }
            at += 1;
            used += bytes;
        }
        if used > ROOM {
            return None;
        }
        left -= used;
        parts.push(at - from);
    }
    (at == sizes.len()).then_some(parts)
}

/// How many of the entries of `sizes` each page takes when every page
/// takes as many as it holds.
fn in_order(sizes: &[usize]) -> Vec<usize> {
    let (mut parts, mut used, mut count) = (Vec::new(), 0, 0);
    for &bytes in sizes {
        if used + bytes > ROOM && count > 0 {
            parts.push(count);
            (used, count) = (0, 0);
        }
        used += bytes;
        count += 1;
    }
    parts.push(count);
    parts
}

impl Layout {
    /// Takes a Merk that the walk met.
    pub(super) fn merk(&mut self, merk: Mrk) -> Result<usize, MakeError> {
        let generation = merk.generation;
        let index = self.merks.len();
        if self.by_generation.insert(generation, index).is_some() {
            return Err(GroupFault::MerkTwice { generation }.into());
        }
        self.merks.push(merk);
        Ok(index)
    }

    /// The record that `to` names, read with its page where it was not.
    fn rec_at<P: Pages>(&mut self, pages: &P, to: To) -> Result<usize, MakeError> {
        if let Some(index) = self.rec_of(to) {
            return Ok(index);
        }
        match to {
            To::Page(place) => {
                self.load(pages, place.page())?;
                (self.by_place.get(&place).copied())
                    .ok_or(MakeError::Broken("a record names a place with no record"))
            }
            To::New(identity) => Err(GroupFault::NoEntry { identity }.into()),
        }
    }

    /// The record under `key` in the Merk.
    fn seek<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        key: &[u8],
    ) -> Result<Option<usize>, MakeError> {
        let mut at = self.merks[merk].root;
        while let Some(to) = at {
            let index = self.rec_at(pages, to)?;
            let rec = &self.recs[index];
            let link = match key.cmp(rec.key.get(self.image_of(rec))) {
                Ordering::Equal => return Ok(Some(index)),
                Ordering::Less => &rec.left,
                Ordering::Greater => &rec.right,
            };
            at = link.as_ref().map(|link| link.to);
        }
        Ok(None)
    }

    /// The record of the Merk with the nearest key below `key`, or with
    /// the nearest above it.
    fn beside<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        key: &[u8],
        above: bool,
    ) -> Result<Option<usize>, MakeError> {
        let mut at = self.merks[merk].root;
        let mut nearest = None;
        while let Some(to) = at {
            let index = self.rec_at(pages, to)?;
            let rec = &self.recs[index];
            let order = rec.key.get(self.image_of(rec)).cmp(key);
            let (is_nearer, goes_right) = match above {
                false => (order == Ordering::Less, order == Ordering::Less),
                true => (order == Ordering::Greater, order != Ordering::Greater),
            };
            if is_nearer {
                nearest = Some(index);
            }
            let link = if goes_right { &rec.right } else { &rec.left };
            at = link.as_ref().map(|link| link.to);
        }
        Ok(nearest)
    }

    /// Every record of the Merk in the order of the keys, or `None`
    /// where it has more than `most`.
    fn whole<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        most: usize,
    ) -> Result<Option<Vec<usize>>, MakeError> {
        let (mut order, mut stack) = (Vec::new(), Vec::new());
        let mut at = self.merks[merk].root;
        let mut met = 0;
        loop {
            while let Some(to) = at {
                met += 1;
                if met > most {
                    return Ok(None);
                }
                let index = self.rec_at(pages, to)?;
                stack.push(index);
                at = self.recs[index].left.as_ref().map(|link| link.to);
            }
            let Some(index) = stack.pop() else {
                return Ok(Some(order));
            };
            order.push(index);
            at = self.recs[index].right.as_ref().map(|link| link.to);
        }
    }

    /// Takes the value page `page` into memory.
    fn vtake(&mut self, number: PageNumber, page: &ValuePage<'_>) -> Result<usize, MakeError> {
        let mut entries = Vec::with_capacity(page.count());
        for entry in page.entries() {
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
            let entry = Entry {
                node: held::NONE,
                identity: entry.identity,
                merk_len: entry.merk_len,
                key: entry.key.into(),
                body,
            };
            entries.push(Ve {
                len: entry.len(),
                entry,
                fresh: None,
            });
        }
        let index = self.vps.len();
        self.vps.push(Vp {
            number: Some(number),
            own: page.is_own(),
            low: entries
                .first()
                .map_or(Vec::new(), |entry| entry.entry.key.to_vec()),
            entries,
            next: page.next().map_or(Next::None, Next::At),
            before: page.before(),
            prev: None,
            dirty: false,
            lost: false,
            gone: false,
        });
        self.by_vnumber.insert(number, index);
        self.report.value_read += 1;
        Ok(index)
    }

    /// Reads the value page `number`, if it was not read.
    fn vload<P: Pages>(&mut self, pages: &P, number: PageNumber) -> Result<usize, MakeError> {
        if let Some(&index) = self.by_vnumber.get(&number) {
            return Ok(index);
        }
        let image = pages.page(number)?;
        let page = ValuePage::from_opened(&image)?;
        self.vtake(number, &page)
    }

    /// Reads the page `number` where it is a value page: what a hint
    /// names may be anything, or nothing.
    fn vtry<P: Pages>(
        &mut self,
        pages: &P,
        number: PageNumber,
    ) -> Result<Option<usize>, MakeError> {
        if let Some(&index) = self.by_vnumber.get(&number) {
            return Ok(Some(index));
        }
        let image = match pages.page(number) {
            Ok(image) => image,
            Err(StoreError::NoPage { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match ValuePage::from_opened(&image) {
            Ok(page) => self.vtake(number, &page).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// The value page in memory that a record names.
    fn vpage<P: Pages>(&mut self, pages: &P, at: Vat) -> Result<usize, MakeError> {
        match at {
            Vat::In(page) => Ok(page),
            Vat::At(number) => self.vload(pages, number),
            Vat::Waiting => Err(MakeError::Broken(
                "a value that waits is asked for its page",
            )),
        }
    }

    /// The value page that the record's value lies in, or `None` for a
    /// value in its record and for one that waits for its place.
    fn vof<P: Pages>(&mut self, pages: &P, rec: usize) -> Result<Option<usize>, MakeError> {
        match self.recs[rec].value {
            Val::Inline(_)
            | Val::Outside {
                page: Vat::Waiting, ..
            } => Ok(None),
            Val::Outside { page, .. } => self.vpage(pages, page).map(Some),
        }
    }

    /// Says that the record's value lies in `page`.
    fn name_value(&mut self, rec: usize, page: usize) -> Result<(), MakeError> {
        match &mut self.recs[rec].value {
            Val::Outside { page: at, .. } => *at = Vat::In(page),
            Val::Inline(_) => return Err(MakeError::Broken("a value in its record has a page")),
        }
        self.recs[rec].kept = false;
        let spine = self.recs[rec].page;
        self.report.spine_for_values += u64::from(!self.pages[spine].dirty);
        self.touch(rec);
        Ok(())
    }

    /// The record of the node `identity` under `key` is told that its
    /// value went to `page`.
    fn repoint<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        key: &[u8],
        identity: Identity,
        page: usize,
    ) -> Result<(), MakeError> {
        let rec = (self.seek(pages, merk, key)?)
            .filter(|&rec| self.recs[rec].identity == identity)
            .ok_or(MakeError::Broken("a value's node is not under its key"))?;
        self.report.values_moved += 1;
        self.name_value(rec, page)
    }

    /// The next page of a Merk's own after `page`.
    fn vnext<P: Pages>(&mut self, pages: &P, page: usize) -> Result<Option<usize>, MakeError> {
        match self.vps[page].next {
            Next::None => Ok(None),
            Next::In(next) => Ok(Some(next)),
            Next::At(number) => {
                let next = self.vload(pages, number)?;
                self.vps[page].next = Next::In(next);
                self.vps[next].prev = Some(page);
                Ok(Some(next))
            }
        }
    }

    /// Whether the page `from` is the one before `page`.
    fn leads(&self, from: usize, page: usize) -> bool {
        let held = &self.vps[from];
        let names = match held.next {
            Next::None => false,
            Next::In(next) => next == page,
            Next::At(number) => self.vps[page].number == Some(number),
        };
        held.own && !held.gone && from != page && names
    }

    /// The page before `page` among the pages of its Merk's own, or
    /// `None` for the Merk's first.
    ///
    /// The hint of the page is held to what it names, and a few pages on
    /// from there. Where that does not lead back, the page is found
    /// through the spine: from the page of the nearest value below, on
    /// until a page names this one.
    fn vbefore<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        page: usize,
    ) -> Result<Option<usize>, MakeError> {
        if let Some(prev) = self.vps[page].prev.filter(|&prev| self.leads(prev, page)) {
            return Ok(Some(prev));
        }
        let mut at = match self.vps[page].before {
            Some(number) => self.vtry(pages, number)?,
            None => None,
        };
        for step in 0..=WINDOW {
            let Some(from) = at.filter(|&from| self.vps[from].own && !self.vps[from].gone) else {
                break;
            };
            if from == page {
                break;
            }
            if self.leads(from, page) {
                self.vps[page].prev = Some(from);
                return Ok(Some(from));
            }
            if step == WINDOW {
                break;
            }
            at = self.vnext(pages, from)?;
        }
        // A page with no hint is its Merk's first, or was when it was
        // made: that is no hint that failed.
        self.report.before_by_spine += u64::from(self.vps[page].before.is_some());
        let mut key = self.vps[page].low.clone();
        let mut from = loop {
            let Some(rec) = self.beside(pages, merk, &key, false)? else {
                return Ok(None);
            };
            match self.vof(pages, rec)? {
                Some(below) if self.vps[below].own && below != page => break below,
                _ => key = self.key(rec).to_vec(),
            }
        };
        let mut steps = 0usize;
        while !self.leads(from, page) {
            let lost = MakeError::Broken("the value pages of a Merk do not lead to one of them");
            from = self.vnext(pages, from)?.ok_or(lost)?;
            steps += 1;
            if steps > 1 << 24 {
                return Err(MakeError::Broken("the value pages of a Merk go round"));
            }
        }
        self.vps[page].prev = Some(from);
        Ok(Some(from))
    }

    /// The pages of a Merk's own from `count - 1` before `page` to
    /// `count - 1` after it, and where `page` is among them.
    fn around<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        page: usize,
        count: usize,
    ) -> Result<(Vec<usize>, usize), MakeError> {
        let mut window = Vec::new();
        let mut at = page;
        while window.len() + 1 < count {
            match self.vbefore(pages, merk, at)? {
                Some(before) => {
                    window.push(before);
                    at = before;
                }
                None => break,
            }
        }
        window.reverse();
        let position = window.len();
        window.push(page);
        at = page;
        while window.len() < position + count {
            match self.vnext(pages, at)? {
                Some(next) => {
                    window.push(next);
                    at = next;
                }
                None => break,
            }
        }
        Ok((window, position))
    }

    fn held(&self, window: &[usize]) -> usize {
        window.iter().map(|&page| self.vps[page].used()).sum()
    }

    /// Whether what the pages of `window` hold fits `into` pages.
    fn fits(&self, window: &[usize], into: usize) -> bool {
        let sizes: Vec<usize> = (window.iter())
            .flat_map(|&page| &self.vps[page].entries)
            .map(|entry| entry.len)
            .collect();
        parts_of(&sizes, into).is_some()
    }

    /// Shares the entries of the pages of `window`, which follow each
    /// other, out again into `into` pages of about the same fill, or,
    /// where the entries do not fit so, into as many as they fill in
    /// their order. A page more is put in the middle of those there
    /// were, further ones behind the last; a page fewer is the last.
    /// The record of each entry that goes to another page is written
    /// again.
    fn spread<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        window: &[usize],
        into: usize,
    ) -> Result<(), MakeError> {
        let (Some(&first), Some(&last)) = (window.first(), window.last()) else {
            return Ok(());
        };
        let after = self.vps[last].next;
        let mut all: Vec<(Ve, usize)> = Vec::new();
        for &page in window {
            let entries = std::mem::take(&mut self.vps[page].entries);
            all.extend(entries.into_iter().map(|entry| (entry, page)));
        }
        if all.is_empty() {
            return Err(MakeError::Broken("pages with no value share"));
        }
        let sizes: Vec<usize> = all.iter().map(|(entry, _)| entry.len).collect();
        let parts = parts_of(&sizes, into).unwrap_or_else(|| in_order(&sizes));
        let fresh = match into > window.len() {
            true => window.len().div_ceil(2),
            false => usize::MAX,
        };
        let mut entries = all.into_iter();
        let mut made: Vec<usize> = Vec::with_capacity(parts.len());
        let mut moved: Vec<(Vec<u8>, Identity, usize)> = Vec::new();
        for (part, count) in parts.into_iter().enumerate() {
            if count == 0 {
                continue;
            }
            let kept = match part.cmp(&fresh) {
                Ordering::Less => window.get(part).copied(),
                Ordering::Equal => None,
                Ordering::Greater => window.get(part - 1).copied(),
            };
            let page = kept.unwrap_or_else(|| {
                self.vps.push(Vp::new(true));
                self.vps.len() - 1
            });
            for (entry, from) in entries.by_ref().take(count) {
                if from != page {
                    moved.push((entry.entry.key.to_vec(), entry.entry.identity, page));
                }
                self.vps[page].entries.push(entry);
            }
            let held = &mut self.vps[page];
            if page != first {
                held.low = held.entries[0].entry.key.to_vec();
            }
            held.dirty = true;
            held.lost = false;
            made.push(page);
        }
        if made.first() != Some(&first) {
            return Err(MakeError::Broken(
                "the first of the pages that share is not the first after",
            ));
        }
        for pair in made.windows(2) {
            self.vps[pair[0]].next = Next::In(pair[1]);
            self.vps[pair[1]].prev = Some(pair[0]);
        }
        if let Some(&end) = made.last() {
            self.vps[end].next = after;
            if let Next::In(after) = after {
                self.vps[after].prev = Some(end);
            }
        }
        for &page in window {
            if !made.contains(&page) {
                self.vps[page].gone = true;
                self.vps[page].lost = false;
            }
        }
        for (key, identity, page) in moved {
            self.repoint(pages, merk, &key, identity, page)?;
        }
        match into.cmp(&window.len()) {
            Ordering::Equal => self.report.value_shared += 1,
            Ordering::Greater => self.report.value_split += 1,
            Ordering::Less => self.report.value_joined += 1,
        }
        Ok(())
    }

    /// A page of a Merk's own took a value. Where it holds too much, the
    /// pages from it to the nearest page within the window that lets
    /// them share out what they hold do so: pages that together keep
    /// [`SPARE`] bytes to spare for each of them, and whose entries fit
    /// when they are shared out. Where no page does, the pages of the
    /// window that hold the least become one more, or as many more as
    /// their entries need.
    fn after_insert<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        page: usize,
    ) -> Result<(), MakeError> {
        self.vps[page].lost = false;
        if self.vps[page].used() <= ROOM {
            return Ok(());
        }
        let (window, at) = self.around(pages, merk, page, WINDOW)?;
        for distance in 1..WINDOW {
            let sides = [
                at.checked_sub(distance).map(|from| (from, at)),
                (at + distance < window.len()).then_some((at, at + distance)),
            ];
            let shares = (sides.into_iter().flatten())
                .filter(|&(from, to)| {
                    let count = to - from + 1;
                    self.held(&window[from..=to]) + SPARE * count <= count * ROOM
                        && self.fits(&window[from..=to], count)
                })
                .min_by_key(|&(from, to)| self.held(&window[from..=to]));
            if let Some((from, to)) = shares {
                return self.spread(pages, merk, &window[from..=to], to - from + 1);
            }
        }
        let len = WINDOW.min(window.len());
        let first = at.saturating_sub(len - 1);
        let last = at.min(window.len() - len);
        let from = (first..=last)
            .min_by_key(|&from| self.held(&window[from..from + len]))
            .ok_or(MakeError::Broken("no window of value pages"))?;
        self.spread(pages, merk, &window[from..from + len], len + 1)
    }

    /// A page of a Merk's own lost a value. One that lost its last
    /// leaves the pages of its Merk, and the page before it, where there
    /// is one, is written again. Otherwise the pages of the window that
    /// hold the least, up to three, become one fewer where their entries
    /// fit so and fill no more than nine tenths of those pages together.
    fn after_delete<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        page: usize,
    ) -> Result<(), MakeError> {
        self.vps[page].lost = false;
        if self.vps[page].entries.is_empty() {
            let before = self.vbefore(pages, merk, page)?;
            let next = self.vps[page].next;
            if let Some(before) = before {
                self.vps[before].next = next;
                self.vps[before].dirty = true;
            }
            if let Next::In(after) = next {
                self.vps[after].prev = before;
            }
            self.vps[page].gone = true;
            return Ok(());
        }
        let (window, at) = self.around(pages, merk, page, WINDOW)?;
        let len = WINDOW.min(window.len());
        if len < 2 {
            return Ok(());
        }
        let first = at.saturating_sub(len - 1);
        let last = at.min(window.len() - len);
        let from = (first..=last)
            .min_by_key(|&from| self.held(&window[from..from + len]))
            .ok_or(MakeError::Broken("no window of value pages"))?;
        let joined = &window[from..from + len];
        if self.held(joined) <= (len - 1) * ROOM * 9 / 10 && self.fits(joined, len - 1) {
            self.spread(pages, merk, joined, len - 1)?;
        }
        Ok(())
    }

    /// Puts an entry into a page of a Merk's own, by its key.
    fn put_own(&mut self, page: usize, entry: Ve) {
        let held = &mut self.vps[page];
        let at = (held.entries).partition_point(|other| other.entry.key < entry.entry.key);
        if at == 0 && entry.entry.key[..] < held.low[..] {
            held.low = entry.entry.key.to_vec();
        }
        held.entries.insert(at, entry);
        held.dirty = true;
    }

    /// The entry of the value of the record `rec`, which stayed where it
    /// was, states the length of Merk's record as the record is now. A
    /// page that nothing else changed is made again for it.
    fn restate<P: Pages>(&mut self, pages: &P, rec: usize) -> Result<(), MakeError> {
        let held = &self.recs[rec];
        let Val::Outside { page, len, .. } = held.value else {
            return Err(MakeError::Broken("a value in its record has an entry"));
        };
        let (identity, merk_len) = (held.identity, held.merk_len(len as usize));
        let page = self.vpage(pages, page)?;
        let held = &mut self.vps[page];
        let entry = (held.entries.iter_mut())
            .find(|entry| entry.entry.identity == identity)
            .ok_or(MakeError::Broken(
                "a value page without a value that it is named for",
            ))?;
        entry.entry.merk_len = merk_len;
        if !held.dirty {
            held.dirty = true;
            self.report.value_for_length += 1;
        }
        Ok(())
    }

    /// The entry of the value `bytes` of the record `rec`. It states the
    /// length of Merk's record as the record is now.
    fn ventry(&self, rec: usize, bytes: Vec<u8>) -> Result<Ve, MakeError> {
        let (identity, key) = (self.recs[rec].identity, self.key(rec));
        let merk_len = self.recs[rec].merk_len(bytes.len());
        let (body, fresh) = match value::is_whole(key.len(), bytes.len()) {
            true => (Body::Whole(bytes.into_boxed_slice()), None),
            false => {
                let len = u32::try_from(bytes.len()).map_err(|_| MakeError::value_length())?;
                let level = value::list_level(key.len(), len);
                let most = value::MAX_ENTRY - ENTRY_HEAD;
                let (tail, shape) = long_plan(key.len(), len, most, level);
                let listed = shape.listed(level) as usize;
                let (in_pages, tail) = bytes.split_at(bytes.len() - tail);
                let body = Body::Long {
                    len,
                    level,
                    list: vec![0; PageNumber::ENCODED_LEN * listed].into_boxed_slice(),
                    tail: tail.into(),
                };
                (body, Some(in_pages.to_vec()))
            }
        };
        let entry = Entry {
            node: held::NONE,
            identity,
            merk_len,
            key: key.into(),
            body,
        };
        Ok(Ve {
            len: entry.len(),
            entry,
            fresh,
        })
    }

    /// The pages of a value that is longer than a page are given up, the
    /// index pages that list them too.
    fn give_up_long<P: Pages>(&mut self, pages: &P, entry: &Ve) -> Result<(), MakeError> {
        if entry.fresh.is_some() {
            return Ok(());
        }
        self.give_up_body(pages, &entry.entry.body)
    }

    /// The pages that a body lists, of a value that is longer than a
    /// page and lies in the epoch below, are given up.
    pub(super) fn give_up_body<P: Pages>(
        &mut self,
        pages: &P,
        body: &Body,
    ) -> Result<(), MakeError> {
        let Body::Long { level, list, .. } = body else {
            return Ok(());
        };
        let numbers = |list: PageList<'_>| -> Result<Vec<PageNumber>, MakeError> {
            (list.iter())
                .map(|number| number.map_err(|fault| FormatError::Page(fault).into()))
                .collect()
        };
        let list = PageList::new(list).ok_or(MakeError::Broken("a list of no whole numbers"))?;
        let mut listed = numbers(list)?;
        for _ in 0..*level {
            let mut below = Vec::new();
            for &number in &listed {
                let image = pages.page(number)?;
                below.extend(numbers(LongIndexPage::from_opened(&image)?.pages())?);
            }
            self.long_gone.extend(std::mem::replace(&mut listed, below));
        }
        self.long_gone.extend(listed);
        Ok(())
    }

    /// The first shared page that takes `bytes` more among those that
    /// the records in the spine page of the Merk's root name, then those
    /// in its host's page: of the first [`NEAR_VALUES`] value pages that
    /// those records name.
    fn shared_with_room<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        bytes: usize,
    ) -> Result<Option<usize>, MakeError> {
        let mut spine: Vec<usize> = Vec::new();
        if let Some(root) = self.merks[merk].root {
            let root = self.rec_at(pages, root)?;
            spine.push(self.recs[root].page);
        }
        if let Ok((host, _)) = self.merks[merk].host {
            let page = self.recs[host].page;
            if !spine.contains(&page) {
                spine.push(page);
            }
        }
        let mut seen: Vec<Vat> = Vec::new();
        for page in spine {
            for rec in self.pages[page].recs.clone() {
                let at = match self.recs[rec].value {
                    Val::Outside { page, .. } if page != Vat::Waiting => page,
                    _ => continue,
                };
                if seen.contains(&at) {
                    continue;
                }
                if seen.len() == NEAR_VALUES {
                    return Ok(None);
                }
                seen.push(at);
                let near = self.vpage(pages, at)?;
                let held = &self.vps[near];
                if !held.own && !held.gone && held.used() + bytes <= value::SHARED_ROOM {
                    return Ok(Some(near));
                }
            }
        }
        Ok(None)
    }

    fn shared_or_new<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        bytes: usize,
    ) -> Result<usize, MakeError> {
        Ok(match self.shared_with_room(pages, merk, bytes)? {
            Some(page) => page,
            None => {
                self.vps.push(Vp::new(false));
                self.vps.len() - 1
            }
        })
    }

    /// Gives the value of a Merk that was read whole its place. `nodes`
    /// are the Merk's records in the order of the keys, `rec` among
    /// them; `lay` is the shared page that the value lay in.
    fn enter_small<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        rec: usize,
        entry: Ve,
        nodes: &[usize],
        lay: Option<usize>,
    ) -> Result<(), MakeError> {
        let at = (nodes.iter().position(|&node| node == rec))
            .ok_or(MakeError::Broken("a node is not in its Merk"))?;
        let mut of: Vec<Option<usize>> = Vec::with_capacity(nodes.len());
        for &node in nodes {
            of.push(self.vof(pages, node)?);
        }
        // A page of the Merk's own: that of the nearest value below, and
        // else of the nearest above.
        let own = |page: &Option<usize>| page.filter(|&page| self.vps[page].own);
        let nearest = (of[..at].iter().rev().find_map(own)).or(of[at + 1..].iter().find_map(own));
        if let Some(page) = nearest {
            self.put_own(page, entry);
            self.name_value(rec, page)?;
            return self.after_insert(pages, merk, page);
        }
        // The values that the Merk has in shared pages.
        let mine: Vec<(usize, usize)> = (nodes.iter().zip(&of))
            .filter_map(|(&node, page)| page.map(|page| (node, page)))
            .collect();
        let mut before = 0;
        for &(node, page) in &mine {
            let identity = self.recs[node].identity;
            let held = (self.vps[page].entries.iter()).find(|held| held.entry.identity == identity);
            before += held
                .ok_or(MakeError::Broken(
                    "a value page without a value that it is named for",
                ))?
                .len;
        }
        let after = before + entry.len;
        let home = match mine.first() {
            Some(&(_, first)) => mine.iter().all(|&(_, page)| page == first).then_some(first),
            None => lay.filter(|&page| !self.vps[page].gone),
        };
        if let Some(page) = home
            && after < HALF
            && self.vps[page].used() + entry.len <= value::SHARED_ROOM
        {
            self.vps[page].entries.push(entry);
            self.vps[page].dirty = true;
            return self.name_value(rec, page);
        }
        // They leave the pages they lie in.
        let mut all: Vec<(Ve, usize)> = Vec::with_capacity(mine.len() + 1);
        for &(node, page) in &mine {
            let identity = self.recs[node].identity;
            let held = &mut self.vps[page];
            let position = (held.entries.iter())
                .position(|held| held.entry.identity == identity)
                .ok_or(MakeError::Broken("a value left its page twice"))?;
            all.push((held.entries.remove(position), node));
            held.dirty = true;
        }
        self.report.values_moved += all.len() as u64;
        all.push((entry, rec));
        if after >= HALF {
            // Pages of the Merk's own, each as far as it takes them.
            all.sort_by(|one, other| one.0.entry.key.cmp(&other.0.entry.key));
            self.vps.push(Vp::new(true));
            let mut page = self.vps.len() - 1;
            for (entry, node) in all {
                let held = &self.vps[page];
                if held.used() + entry.len > ROOM && !held.entries.is_empty() {
                    self.vps.push(Vp::new(true));
                    let next = self.vps.len() - 1;
                    self.vps[page].next = Next::In(next);
                    self.vps[next].prev = Some(page);
                    page = next;
                }
                if self.vps[page].entries.is_empty() {
                    self.vps[page].low = entry.entry.key.to_vec();
                }
                self.vps[page].entries.push(entry);
                self.name_value(node, page)?;
            }
            self.report.promoted += 1;
            return Ok(());
        }
        let page = self.shared_or_new(pages, merk, after)?;
        for (entry, node) in all {
            self.vps[page].entries.push(entry);
            self.name_value(node, page)?;
        }
        self.vps[page].dirty = true;
        self.merks[merk].own = false;
        Ok(())
    }

    /// Gives the value of a Merk that is not read whole its place: by
    /// the nearest node on each side that has its own.
    fn enter_large<P: Pages>(
        &mut self,
        pages: &P,
        merk: usize,
        rec: usize,
        entry: Ve,
        lay: Option<usize>,
    ) -> Result<(), MakeError> {
        let mut beside: [Option<usize>; 2] = [None, None];
        for (side, above) in [false, true].into_iter().enumerate() {
            let mut key = self.key(rec).to_vec();
            while let Some(node) = self.beside(pages, merk, &key, above)? {
                let waits = matches!(
                    self.recs[node].value,
                    Val::Outside {
                        page: Vat::Waiting,
                        ..
                    }
                );
                if !waits {
                    beside[side] = self.vof(pages, node)?;
                    break;
                }
                key = self.key(node).to_vec();
            }
        }
        let own = (beside.iter().flatten().copied()).find(|&page| self.vps[page].own);
        if let Some(page) = own {
            self.put_own(page, entry);
            self.name_value(rec, page)?;
            return self.after_insert(pages, merk, page);
        }
        self.merks[merk].own = false;
        let takes = |page: &usize| {
            let held = &self.vps[*page];
            !held.own && !held.gone && held.used() + entry.len <= value::SHARED_ROOM
        };
        let known = (lay.into_iter().chain(beside.into_iter().flatten())).find(takes);
        let page = match known {
            Some(page) => page,
            None => self.shared_or_new(pages, merk, entry.len)?,
        };
        self.vps[page].entries.push(entry);
        self.vps[page].dirty = true;
        self.name_value(rec, page)
    }

    /// Lays out the values of one Merk that the group changed.
    fn lay_merk<P: Pages>(&mut self, pages: &P, merk: usize) -> Result<(), MakeError> {
        let mut ops = std::mem::take(&mut self.merks[merk].ops);
        // A Merk with no node has no value in a page of its own.
        if self.merks[merk].root.is_none() {
            self.merks[merk].own = false;
        }
        if ops.is_empty() {
            return Ok(());
        }
        ops.sort_by(|one, other| {
            (one.key.as_slice(), one.new.is_some())
                .cmp(&(other.key.as_slice(), other.new.is_some()))
        });
        // What leaves its page. A value that replaces one in a page of
        // the Merk's own takes its place there. Each page that an entry
        // left is kept with what it held before.
        let mut lost: Vec<(usize, usize)> = Vec::new();
        let mut enters: Vec<(usize, Vec<u8>, Option<usize>)> = Vec::new();
        for op in ops {
            let mut lay = None;
            let mut new = op.new;
            if let Some(old) = op.old {
                let page = self.vpage(pages, old)?;
                let position = (self.vps[page].entries.iter())
                    .position(|entry| entry.entry.identity == op.identity)
                    .ok_or(MakeError::Broken(
                        "a value page without a value that it is named for",
                    ))?;
                if lost.iter().all(|&(other, _)| other != page) {
                    lost.push((page, self.vps[page].used()));
                }
                let entry = self.vps[page].entries.remove(position);
                self.give_up_long(pages, &entry)?;
                self.vps[page].dirty = true;
                self.vps[page].lost = true;
                match (self.vps[page].own, op.rec, new.take()) {
                    (true, Some(rec), Some(bytes)) => {
                        let entry = self.ventry(rec, bytes)?;
                        self.vps[page].entries.insert(position, entry);
                        self.name_value(rec, page)?;
                    }
                    (_, _, bytes) => {
                        new = bytes;
                        lay = Some(page);
                    }
                }
            }
            if let (Some(rec), Some(bytes)) = (op.rec, new) {
                enters.push((rec, bytes, lay));
            }
        }
        // The pages of the Merk's own that an entry left: first those
        // that lost their last, then the others. One that holds too much
        // with what took an entry's place shares as after any value that
        // came; one that holds less than before, as after any that left.
        for emptied in [true, false] {
            for &(page, before) in &lost {
                let held = &self.vps[page];
                if !held.own || held.gone || !held.lost || held.entries.is_empty() != emptied {
                    continue;
                }
                let used = held.used();
                if used > ROOM {
                    self.after_insert(pages, merk, page)?;
                } else if used < before {
                    self.after_delete(pages, merk, page)?;
                } else {
                    self.vps[page].lost = false;
                }
            }
        }
        // What goes into a page, in the order of the keys.
        for (rec, bytes, lay) in enters {
            let entry = self.ventry(rec, bytes)?;
            let nodes = match self.merks[merk].large {
                true => None,
                false => self.whole(pages, merk, SMALL_MERK)?,
            };
            match nodes {
                Some(nodes) => self.enter_small(pages, merk, rec, entry, &nodes, lay)?,
                None => {
                    self.merks[merk].large = true;
                    self.enter_large(pages, merk, rec, entry, lay)?;
                }
            }
        }
        // Whether every value of the Merk lies in pages of its own. What
        // was said of it stays set while no value that the group stated
        // lies in its record or in a shared page. It is set anew of a
        // Merk that is read whole and has a node: where no value lies in
        // its record, the value pages are asked, up to the first that is
        // shared.
        if !self.merks[merk].own
            && !self.merks[merk].large
            && let Some(nodes) = self.whole(pages, merk, SMALL_MERK)?
        {
            let outside = |rec: &usize| matches!(self.recs[*rec].value, Val::Outside { .. });
            let mut own = !nodes.is_empty() && nodes.iter().all(outside);
            for node in nodes {
                if !own {
                    break;
                }
                own = (self.vof(pages, node)?).is_some_and(|page| self.vps[page].own);
            }
            self.merks[merk].own = own;
        }
        Ok(())
    }

    /// Lays out the values that the group changed, and says of each
    /// Merk whether every value of it lies in pages of its own.
    pub(super) fn lay_values<P: Pages>(&mut self, pages: &P) -> Result<(), MakeError> {
        for merk in 0..self.merks.len() {
            self.lay_merk(pages, merk)?;
        }
        // The values that stayed under records of another length, when
        // every other change of the value pages is made: a page that is
        // made again only now is made for the length alone.
        for rec in std::mem::take(&mut self.relen) {
            self.restate(pages, rec)?;
        }
        for held in &mut self.vps {
            if !held.gone && held.entries.is_empty() {
                if held.own {
                    return Err(MakeError::Broken(
                        "a page of a Merk's own holds nothing and stays",
                    ));
                }
                held.gone = true;
            }
        }
        for merk in 0..self.merks.len() {
            let own = self.merks[merk].own;
            let Ok((host, position)) = self.merks[merk].host else {
                continue;
            };
            let said = match &mut self.recs[host].hosting {
                Host::Merks(hosted) => hosted.get_mut(position),
                _ => None,
            };
            let changes = match said {
                Some(said) if said.own_value_pages != own => {
                    said.own_value_pages = own;
                    true
                }
                _ => false,
            };
            if changes {
                self.recs[host].kept = false;
                self.touch(host);
            }
        }
        Ok(())
    }
}
