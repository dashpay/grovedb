//! A walk over the pages of one state of the table that holds them to
//! what a reader relies on, and the walk of the top of the spine.
//!
//! The format's whole check (`docs/lignindb/v2-format.md`, R4) reads one
//! page. What it cannot see is what one page says of another: that a link
//! names a record, that a value lies where its record says, that its
//! entry states the length of Merk's record that the record states, that
//! the value pages of a Merk follow each other in the order of the keys,
//! that no node has two records. [`Walk`] holds the pages to those, from the
//! roots down, and shows every record and every row it passes to its
//! caller.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use lignin_format::v2::{
    flat::{FlatBranch, FlatLeaf},
    long::{self, LongIndexPage, LongPage, PageList},
    spine::{Hosting, Node, Value},
    value::{EntryValue, ValuePage},
    Error as FormatError, Identity, Image, MerkLen, NodePlace, PageKind, PageNumber, Slot,
    SpinePage,
};

use lignin_store::v2::{Error as StoreError, Pages};

/// The records that a way from a root passes at most. A link states
/// the heights of the two sides of its child in a byte each, so a child
/// has 256 levels at most, and the Merk from its root 257.
pub(super) const DEEPEST: usize = 257;

/// What a walk found that a reader may not find.
#[derive(Debug)]
pub enum CheckError {
    /// The store did not give a page.
    Store(StoreError),
    /// A page is not in its form, or is of another kind than what names
    /// it says.
    Page {
        /// The page.
        page: PageNumber,
        /// What the format says of it.
        error: FormatError,
    },
    /// A link or a root names a slot that holds no record.
    NoRecord(NodePlace),
    /// A node has two records.
    TwoRecords(Identity),
    /// A node has two entries in value pages.
    TwoValues(Identity),
    /// The keys of a Merk do not ascend from a record's left to its
    /// right.
    KeyOrder(NodePlace),
    /// A link states another length of its child's key than the child's
    /// key has.
    ChildKey(NodePlace),
    /// The links of a Merk lead deeper than any Merk is.
    TooDeep(NodePlace),
    /// The value page a record names has no entry of the record's node,
    /// or one with another key or of another length.
    NoValue(NodePlace),
    /// The entry of a record's value states another length of Merk's
    /// record than the record: another length, `FF FF` where the record
    /// states a length, or a length where the record states `FF FF`.
    MerkLength(NodePlace),
    /// The pages of a long value do not hold what its entry says.
    LongValue(PageNumber),
    /// The value pages of a Merk's own do not follow each other in the
    /// order of the Merk's keys.
    Chain(PageNumber),
    /// A record says that every value of a Merk lies in value pages of
    /// the Merk's own, and this record's does not.
    NotOwn(NodePlace),
    /// A page is reached twice where it may be reached once: a page of a
    /// long value, or a page of the flat tree.
    Twice(PageNumber),
    /// A key of the flat tree lies outside what the branch above its page
    /// says, or the keys do not ascend.
    FlatOrder(PageNumber),
    /// A branch of the flat tree is not one level above its children.
    FlatLevel(PageNumber),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "the page store: {error}"),
            Self::Page { page, error } => write!(f, "page {page}: {error}"),
            Self::NoRecord(place) => write!(f, "nothing lies at {place}, which a record names"),
            Self::TwoRecords(identity) => write!(f, "the node {identity} has two records"),
            Self::TwoValues(identity) => {
                write!(f, "the node {identity} has two entries in value pages")
            }
            Self::KeyOrder(place) => write!(
                f,
                "the key of the record at {place} is out of its Merk's order"
            ),
            Self::ChildKey(place) => {
                write!(
                    f,
                    "a link of the record at {place} states another length of its child's key"
                )
            }
            Self::TooDeep(place) => write!(f, "the links at {place} lead deeper than a Merk is"),
            Self::NoValue(place) => write!(
                f,
                "the value of the record at {place} is not in the page it names"
            ),
            Self::MerkLength(place) => write!(
                f,
                "the entry of the value of the record at {place} states another length of \
                 Merk's record than the record"
            ),
            Self::LongValue(page) => {
                write!(f, "the pages of a long value of page {page} do not hold it")
            }
            Self::Chain(page) => write!(f, "the value page {page} is out of its Merk's chain"),
            Self::NotOwn(place) => {
                write!(
                    f,
                    "the value of the record at {place} is in no value page of its Merk's own"
                )
            }
            Self::Twice(page) => write!(f, "page {page} is reached twice"),
            Self::FlatOrder(page) => write!(f, "the keys of the flat page {page} are out of order"),
            Self::FlatLevel(page) => {
                write!(f, "the flat page {page} is not one level under its branch")
            }
        }
    }
}

impl std::error::Error for CheckError {}

impl From<StoreError> for CheckError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// A record that a walk passes.
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    /// Where the record lies.
    pub place: NodePlace,
    /// The record, whole.
    pub node: Node<'a>,
    /// The node's value, wherever it lies.
    pub value: &'a [u8],
    /// The keys of the node's children, from the children's own records:
    /// the left one's and the right one's, each of no byte where the node
    /// has no such child.
    pub child_keys: [&'a [u8]; 2],
    /// The node that hosts the record's Merk and the position of the Merk
    /// under it, or `None` for a Merk that the walk was given.
    pub host: Option<(Identity, usize)>,
    /// How many spine pages the way to the record passes, its own
    /// counted, from the root of the Merk that the walk was given: down
    /// the links of each Merk, and from a host to the root it hosts.
    pub pages: u32,
}

/// What a walk counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Census {
    /// The Merks it walked that have a root.
    pub merks: u64,
    /// The records.
    pub records: u64,
    /// The bytes the records and their slots take.
    pub spine_bytes: u64,
    /// The values that lie outside their records.
    pub outside: u64,
    /// The rows of the flat tree.
    pub rows: u64,
}

/// A Merk that waits to be walked.
struct Hosted {
    root: NodePlace,
    own_value_pages: bool,
    host: Option<(Identity, usize)>,
    /// The page of the host's record, and how many pages the way to it
    /// passes.
    above: Option<(PageNumber, u32)>,
}

/// How many pages the way to a record in `page` passes, where the record
/// above it lies in the page `above.0` on a way of `above.1` pages.
fn pages_to(page: PageNumber, above: Option<(PageNumber, u32)>) -> u32 {
    match above {
        None => 1,
        Some((before, pages)) => pages + u32::from(before != page),
    }
}

/// Where the next value of a Merk lies in the chain of its own value
/// pages.
#[derive(Clone, Copy)]
struct Chain {
    page: PageNumber,
    position: usize,
}

/// A walk over the pages of one state of the table.
pub struct Walk<'p, P: Pages> {
    pages: &'p P,
    /// Every page that was reached, with its kind. A spine page and a
    /// value page are held to their whole check when they are reached
    /// first.
    reached: HashMap<PageNumber, PageKind>,
    records: HashSet<Identity>,
    /// The nodes whose value a record was followed to.
    values: HashSet<Identity>,
    /// The nodes that have an entry in a value page that was reached.
    entries: HashSet<Identity>,
    census: Census,
}

impl<'p, P: Pages> Walk<'p, P> {
    /// A walk that has reached nothing.
    pub fn new(pages: &'p P) -> Self {
        Self {
            pages,
            reached: HashMap::new(),
            records: HashSet::new(),
            values: HashSet::new(),
            entries: HashSet::new(),
            census: Census::default(),
        }
    }

    /// What the walk counted so far.
    pub const fn census(&self) -> Census {
        self.census
    }

    /// Every page the walk reached, with its kind.
    pub const fn reached(&self) -> &HashMap<PageNumber, PageKind> {
        &self.reached
    }

    /// How many entries of the value pages that were reached belong to
    /// no record the walk passed: values that nothing names.
    pub fn unnamed_values(&self) -> usize {
        self.entries.len() - self.values.len()
    }

    /// The pages among `held` that the walk did not reach: pages of the
    /// table that nothing names.
    pub fn lost(&self, held: impl IntoIterator<Item = PageNumber>) -> Vec<PageNumber> {
        let mut lost: Vec<PageNumber> = (held.into_iter())
            .filter(|page| !self.reached.contains_key(page))
            .collect();
        lost.sort_unstable_by_key(|page| page.get());
        lost
    }

    fn fail(page: PageNumber) -> impl Fn(FormatError) -> CheckError {
        move |error| CheckError::Page { page, error }
    }

    /// Notes that `page` is reached as a page of `kind`, and says whether
    /// it is for the first time.
    fn reach(&mut self, page: PageNumber, kind: PageKind) -> Result<bool, CheckError> {
        match self.reached.insert(page, kind) {
            None => Ok(true),
            Some(before) if before == kind => Ok(false),
            Some(before) => Err(CheckError::Page {
                page,
                error: FormatError::WrongPageKind {
                    found: before,
                    expected: kind,
                },
            }),
        }
    }

    fn spine(&mut self, image: &'_ Image, page: PageNumber) -> Result<(), CheckError> {
        if self.reach(page, PageKind::Spine)? {
            let spine = SpinePage::from_opened(image).map_err(Self::fail(page))?;
            if spine.number() != page {
                return Err(Self::fail(page)(FormatError::WrongNumber {
                    found: spine.number().get(),
                    expected: page.get(),
                }));
            }
            spine.check().map_err(Self::fail(page))?;
        }
        Ok(())
    }

    /// Walks the Merk under `root` and every Merk that hangs below it, in
    /// the order of the keys of each, and shows each record to `seen`.
    ///
    /// `own_value_pages` is what the host of the Merk, or its entry among
    /// the namespaces, says of its values.
    pub fn merk(
        &mut self,
        root: NodePlace,
        own_value_pages: bool,
        seen: &mut dyn FnMut(&Seen<'_>),
    ) -> Result<(), CheckError> {
        let mut waiting = vec![Hosted {
            root,
            own_value_pages,
            host: None,
            above: None,
        }];
        while let Some(merk) = waiting.pop() {
            self.one_merk(&merk, &mut waiting, seen)?;
        }
        Ok(())
    }

    fn one_merk(
        &mut self,
        merk: &Hosted,
        waiting: &mut Vec<Hosted>,
        seen: &mut dyn FnMut(&Seen<'_>),
    ) -> Result<(), CheckError> {
        self.census.merks += 1;
        let store = self.pages;
        // The records from which the walk went left, each with the pages
        // of the way to it and with its depth, the root's being one.
        let mut path: Vec<(NodePlace, u32, usize)> = Vec::new();
        let mut down = Some((merk.root, pages_to(merk.root.page(), merk.above), 1));
        let mut last_key: Option<Vec<u8>> = None;
        let mut chain: Option<Chain> = None;
        let mut value = Vec::new();
        let mut child_keys = [Vec::new(), Vec::new()];
        loop {
            // Down the left links, as far as they go.
            while let Some((place, pages, depth)) = down {
                if depth > DEEPEST {
                    return Err(CheckError::TooDeep(place));
                }
                let image = store.page(place.page())?;
                self.spine(&image, place.page())?;
                let spine = SpinePage::from_opened(&image).map_err(Self::fail(place.page()))?;
                let record = (spine
                    .record(place.slot())
                    .map_err(Self::fail(place.page()))?)
                .ok_or(CheckError::NoRecord(place))?;
                path.push((place, pages, depth));
                let left = record.left_child().map_err(Self::fail(place.page()))?;
                let above = Some((place.page(), pages));
                down = left.map(|left| (left, pages_to(left.page(), above), depth + 1));
            }
            let Some((place, pages, depth)) = path.pop() else {
                break;
            };
            let image = store.page(place.page())?;
            let spine = SpinePage::from_opened(&image).map_err(Self::fail(place.page()))?;
            let node = (spine.node(place.slot()).map_err(Self::fail(place.page()))?)
                .ok_or(CheckError::NoRecord(place))?;
            if !self.records.insert(node.identity) {
                return Err(CheckError::TwoRecords(node.identity));
            }
            if last_key.as_deref().is_some_and(|last| last >= node.key) {
                return Err(CheckError::KeyOrder(place));
            }
            last_key = Some(node.key.to_vec());
            for (side, link) in [&node.left, &node.right].into_iter().enumerate() {
                child_keys[side].clear();
                if let Some(link) = link {
                    self.key_of(link.child, &mut child_keys[side])?;
                    if child_keys[side].len() != usize::from(link.key_len) {
                        return Err(CheckError::ChildKey(place));
                    }
                }
            }
            value.clear();
            match node.value {
                Value::Inline(bytes) => {
                    if merk.own_value_pages {
                        return Err(CheckError::NotOwn(place));
                    }
                    value.extend_from_slice(bytes);
                }
                Value::Outside { page, len, .. } => {
                    let is_own = self.value(place, &node, page, len, &mut chain, &mut value)?;
                    if merk.own_value_pages && !is_own {
                        return Err(CheckError::NotOwn(place));
                    }
                }
            }
            if let Hosting::Merks(merks) = &node.hosting {
                for (position, hosted) in merks.iter().enumerate() {
                    if let Some(root) = hosted.root {
                        waiting.push(Hosted {
                            root,
                            own_value_pages: hosted.own_value_pages,
                            host: Some((node.identity, position)),
                            above: Some((place.page(), pages)),
                        });
                    }
                }
            }
            self.census.records += 1;
            self.census.spine_bytes += 2 + node.encoded_len(place.page()).unwrap_or(0) as u64;
            seen(&Seen {
                place,
                node,
                value: &value,
                child_keys: [&child_keys[0], &child_keys[1]],
                host: merk.host,
                pages,
            });
            let above = Some((place.page(), pages));
            let right = node.right.map(|link| link.child);
            down = right.map(|right| (right, pages_to(right.page(), above), depth + 1));
        }
        // The chain ends with the Merk's last value.
        if let Some(chain) = chain {
            let image = store.page(chain.page)?;
            let page = ValuePage::from_opened(&image).map_err(Self::fail(chain.page))?;
            if chain.position != page.count() || page.next().is_some() {
                return Err(CheckError::Chain(chain.page));
            }
        }
        Ok(())
    }

    /// Appends the key of the record at `place` to `out`.
    fn key_of(&mut self, place: NodePlace, out: &mut Vec<u8>) -> Result<(), CheckError> {
        let image = self.pages.page(place.page())?;
        let spine = SpinePage::from_opened(&image).map_err(Self::fail(place.page()))?;
        let record = (spine
            .record(place.slot())
            .map_err(Self::fail(place.page()))?)
        .ok_or(CheckError::NoRecord(place))?;
        out.extend_from_slice(record.key().map_err(Self::fail(place.page()))?);
        Ok(())
    }

    /// Reads the value of `node` from the value page `number` into `out`,
    /// and says whether the page is one of a Merk's own. Such a page is
    /// held to its place in the chain.
    fn value(
        &mut self,
        place: NodePlace,
        node: &Node<'_>,
        number: PageNumber,
        len: u32,
        chain: &mut Option<Chain>,
        out: &mut Vec<u8>,
    ) -> Result<bool, CheckError> {
        let pages = self.pages;
        let image = pages.page(number)?;
        let page = ValuePage::from_opened(&image).map_err(Self::fail(number))?;
        let kind = match page.is_own() {
            true => PageKind::ValueOwn,
            false => PageKind::ValueShared,
        };
        if self.reach(number, kind)? {
            if page.number() != number {
                return Err(Self::fail(number)(FormatError::WrongNumber {
                    found: page.number().get(),
                    expected: number.get(),
                }));
            }
            page.check().map_err(Self::fail(number))?;
            // No node has an entry in two value pages.
            for entry in page.entries() {
                let identity = entry.map_err(Self::fail(number))?.identity;
                if !self.entries.insert(identity) {
                    return Err(CheckError::TwoValues(identity));
                }
            }
        }
        let (position, entry) = (page.find(node.identity).map_err(Self::fail(number))?)
            .ok_or(CheckError::NoValue(place))?;
        if entry.key != node.key || entry.value.len() != len as usize {
            return Err(CheckError::NoValue(place));
        }
        // The entry states the length of Merk's record in the two bytes
        // that the record stores for it: a row of a range is charged what
        // a fetch of the node is.
        if entry.merk_len != MerkLen::of(node.lengths().merk_record_len()) {
            return Err(CheckError::MerkLength(place));
        }
        self.values.insert(node.identity);
        if page.is_own() {
            // The values of a Merk's own pages are met in the order of
            // the chain: entry by entry, and from a page to its next.
            let expected = match *chain {
                None => Chain {
                    page: number,
                    position: 0,
                },
                Some(at) if at.page == number => at,
                Some(at) => {
                    let image = pages.page(at.page)?;
                    let before = ValuePage::from_opened(&image).map_err(Self::fail(at.page))?;
                    if at.position != before.count() || before.next() != Some(number) {
                        return Err(CheckError::Chain(number));
                    }
                    Chain {
                        page: number,
                        position: 0,
                    }
                }
            };
            if expected.position != position {
                return Err(CheckError::Chain(number));
            }
            *chain = Some(Chain {
                page: number,
                position: position + 1,
            });
        }
        self.entry_value(number, entry.value, out)?;
        self.census.outside += 1;
        Ok(page.is_own())
    }

    /// Appends the bytes of the value of an entry of the page `holder`.
    fn entry_value(
        &mut self,
        holder: PageNumber,
        value: EntryValue<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), CheckError> {
        let (len, level, list, tail) = match value {
            EntryValue::Whole(bytes) => {
                out.extend_from_slice(bytes);
                return Ok(());
            }
            EntryValue::Long {
                len,
                level,
                list,
                tail,
            } => (len, level, list, tail),
        };
        let wrong = || CheckError::LongValue(holder);
        let in_pages = (len as usize).checked_sub(tail.len()).ok_or_else(wrong)?;
        let from = out.len();
        self.long(holder, list, level, in_pages, out)?;
        if out.len() - from != in_pages {
            return Err(wrong());
        }
        out.extend_from_slice(tail);
        Ok(())
    }

    /// Appends the bytes that the pages of `list` hold, which is a list
    /// of `level`: of long pages, or of index pages above them. Of
    /// `in_pages` bytes every long page but the last is full.
    fn long(
        &mut self,
        holder: PageNumber,
        list: PageList<'_>,
        level: u8,
        in_pages: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), CheckError> {
        let wrong = || CheckError::LongValue(holder);
        let from = out.len();
        let mut numbers: Vec<PageNumber> = (list.iter())
            .collect::<Result<_, _>>()
            .map_err(|_| wrong())?;
        for index_level in (1..=level).rev() {
            let mut below = Vec::new();
            for (position, &number) in numbers.iter().enumerate() {
                let image = self.pages.page(number)?;
                let page = LongIndexPage::from_opened(&image).map_err(Self::fail(number))?;
                if !self.reach(number, PageKind::LongIndex)? {
                    return Err(CheckError::Twice(number));
                }
                page.check().map_err(Self::fail(number))?;
                let listed = page.pages();
                let is_last = position + 1 == numbers.len();
                if page.level() != index_level || (!is_last && listed.len() != long::INDEX_ENTRIES)
                {
                    return Err(wrong());
                }
                for number in listed.iter() {
                    below.push(number.map_err(|_| wrong())?);
                }
            }
            numbers = below;
        }
        for (position, &number) in numbers.iter().enumerate() {
            let image = self.pages.page(number)?;
            let page = LongPage::from_opened(&image).map_err(Self::fail(number))?;
            if !self.reach(number, PageKind::Long)? {
                return Err(CheckError::Twice(number));
            }
            page.check().map_err(Self::fail(number))?;
            let is_last = position + 1 == numbers.len();
            if !is_last && page.bytes().len() != long::LONG_ROOM {
                return Err(wrong());
            }
            out.extend_from_slice(page.bytes());
        }
        if out.len() - from != in_pages {
            return Err(wrong());
        }
        Ok(())
    }

    /// Walks the flat tree under `root` in the order of its keys, and
    /// shows each row to `seen`: its key and its value.
    pub fn flat(
        &mut self,
        root: PageNumber,
        seen: &mut dyn FnMut(&[u8], &[u8]),
    ) -> Result<(), CheckError> {
        /// A page that waits, with the keys the branches above it allow:
        /// from the first, and below the second.
        struct Under {
            page: PageNumber,
            level: Option<u8>,
            from: Option<Vec<u8>>,
            below: Option<Vec<u8>>,
        }
        let pages = self.pages;
        let mut waiting = vec![Under {
            page: root,
            level: None,
            from: None,
            below: None,
        }];
        let mut last: Option<Vec<u8>> = None;
        let mut value = Vec::new();
        let mut key = Vec::new();
        while let Some(under) = waiting.pop() {
            let number = under.page;
            let image = pages.page(number)?;
            let fail = Self::fail(number);
            let kind = PageKind::from_code(image[0]).map_err(&fail)?;
            if !self.reach(number, kind)? {
                return Err(CheckError::Twice(number));
            }
            let within = |key: &[u8]| {
                under.from.as_deref().is_none_or(|from| key >= from)
                    && under.below.as_deref().is_none_or(|below| key < below)
            };
            if kind == PageKind::FlatBranch {
                let branch = FlatBranch::from_opened(&image).map_err(&fail)?;
                branch.check().map_err(&fail)?;
                if branch.number() != number
                    || under.level.is_some_and(|level| level != branch.level())
                {
                    return Err(CheckError::FlatLevel(number));
                }
                // The children, the last one first, so that the first is
                // walked first.
                let mut bounds: Vec<Vec<u8>> = Vec::with_capacity(branch.count());
                let mut children = vec![branch
                    .child(0)
                    .map_err(&fail)?
                    .ok_or(CheckError::FlatLevel(number))?];
                for position in 0..branch.count() {
                    let (suffix, child) = (branch.separator(position).map_err(&fail)?)
                        .ok_or(CheckError::FlatOrder(number))?;
                    let separator = [branch.prefix(), suffix].concat();
                    if !within(&separator) {
                        return Err(CheckError::FlatOrder(number));
                    }
                    bounds.push(separator);
                    children.push(child);
                }
                let level = branch.level().checked_sub(1);
                for (position, &page) in children.iter().enumerate().rev() {
                    waiting.push(Under {
                        page,
                        level,
                        from: match position {
                            0 => under.from.clone(),
                            _ => Some(bounds[position - 1].clone()),
                        },
                        below: match bounds.get(position) {
                            Some(bound) => Some(bound.clone()),
                            None => under.below.clone(),
                        },
                    });
                }
                continue;
            }
            let leaf = FlatLeaf::from_opened(&image).map_err(&fail)?;
            leaf.check().map_err(&fail)?;
            if leaf.number() != number || under.level.is_some_and(|level| level != 0) {
                return Err(CheckError::FlatLevel(number));
            }
            for entry in leaf.entries() {
                let entry = entry.map_err(&fail)?;
                key.clear();
                key.extend_from_slice(leaf.prefix());
                key.extend_from_slice(entry.suffix);
                if !within(&key) || last.as_deref().is_some_and(|last| last >= key.as_slice()) {
                    return Err(CheckError::FlatOrder(number));
                }
                value.clear();
                self.entry_value(number, entry.value, &mut value)?;
                self.census.rows += 1;
                seen(&key, &value);
                last = Some(key.clone());
            }
        }
        Ok(())
    }
}

/// The pages of the top of the spine: the page of `root` as level 1, and
/// as each further level the pages that the records of the level above
/// name and that are in no level above, up to `levels`.
///
/// It is what an open brings in before its first read, and what a
/// write-back names so that the pool keeps it.
pub fn top<P: Pages>(
    pages: &P,
    root: NodePlace,
    levels: u8,
) -> Result<Vec<(PageNumber, u8)>, CheckError> {
    let fail = |page: PageNumber| move |error| CheckError::Page { page, error };
    let mut top = Vec::new();
    let mut seen = HashSet::new();
    let mut level = vec![root.page()];
    seen.insert(root.page());
    for depth in 1..=levels {
        let mut below = Vec::new();
        for &number in &level {
            top.push((number, depth));
            if depth == levels {
                continue;
            }
            let image = pages.page(number)?;
            let page = SpinePage::from_opened(&image).map_err(fail(number))?;
            for slot in 0..page.slots() {
                let Some(slot) = Slot::new(slot) else {
                    continue;
                };
                let Some(record) = page.record(slot).map_err(fail(number))? else {
                    continue;
                };
                let children = [
                    record.left_child().map_err(fail(number))?,
                    record.right_child().map_err(fail(number))?,
                ];
                let hosting = record.hosting().map_err(fail(number))?;
                let roots = match &hosting {
                    Hosting::Merks(merks) => Some(merks.iter().filter_map(|merk| merk.root)),
                    _ => None,
                };
                for place in children
                    .into_iter()
                    .flatten()
                    .chain(roots.into_iter().flatten())
                {
                    if seen.insert(place.page()) {
                        below.push(place.page());
                    }
                }
            }
        }
        below.sort_unstable_by_key(|page| page.get());
        level = below;
    }
    Ok(top)
}
