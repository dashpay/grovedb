//! The pages of the new store as the writer reads them.
//!
//! A node of a Merk is a record of a spine page, named by its place: a
//! page number and a slot. A record holds the node's identity, and of
//! each child the place of its record and what Merk's link says of it,
//! but for the child's identity and key, which are in the child's own
//! record. So a node is read with the records of its children, as Merk's
//! own read of a node reads them for their keys.
//!
//! Nothing here knows a rule of Merk. The two hashes that a page does not
//! keep are made by whoever knows how ([`Made`]): the hash of a key with
//! its value hash, of every node, and the hash of a value whose record
//! goes without it.
//!
//! Every read is of one state of the table: the [`Pages`] that a
//! [`Lower`] is made on.

use std::{fmt, ops::Bound};

use lignin_format::v2::{
    rows::{NamespaceEntry, Prefix, Row},
    spine::{Found as Way, Hosting, SpinePage, SpineRecord, Value, DEEPEST},
    EntryValue, Error as FormatError, FlatBranch, FlatLeaf, Generation, Hash, HostedMerk, Identity,
    LongIndexPage, LongPage, NodePlace, PageKind, PageList, PageNumber, ValuePage,
};
use lignin_store::v2::{Error as StoreError, Pages};
use lignin_tree::{
    layer::{Below, HostedBelow, Key, Record, Small, UnderBelow},
    maker::group::Named,
};

/// The hashes that a page does not keep, as their maker makes them.
pub trait Made {
    /// The hash of `value`, for a record that goes without the hash of
    /// its value: its writer made that hash from the value alone.
    fn value_hash(&self, value: &[u8]) -> Hash;

    /// The hash of the key `key` with the hash `value_hash` of its value.
    fn kv_hash(&self, key: &[u8], value_hash: &Hash) -> Hash;

    /// The bytes that stand under the key of a node which no node of
    /// its Merk links, where the pages keep such a node as a flat
    /// record of the data column: `record` is the node, and `value` its
    /// value. They are what the maker of the tree keeps under the key
    /// of a node. The trait provides a maker that makes none.
    fn unlinked(&self, _record: &Record, _value: &[u8]) -> Result<Vec<u8>, String> {
        Err("the maker of the hashes makes no flat record of a node".to_owned())
    }
}

impl<M: Made + ?Sized> Made for &M {
    fn value_hash(&self, value: &[u8]) -> Hash {
        (**self).value_hash(value)
    }

    fn kv_hash(&self, key: &[u8], value_hash: &Hash) -> Hash {
        (**self).kv_hash(key, value_hash)
    }

    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        (**self).unlinked(record, value)
    }
}

impl<M: Made + ?Sized> Made for std::sync::Arc<M> {
    fn value_hash(&self, value: &[u8]) -> Hash {
        (**self).value_hash(value)
    }

    fn kv_hash(&self, key: &[u8], value_hash: &Hash) -> Hash {
        (**self).kv_hash(key, value_hash)
    }

    fn unlinked(&self, record: &Record, value: &[u8]) -> Result<Vec<u8>, String> {
        (**self).unlinked(record, value)
    }
}

/// Why the pages gave no answer.
#[derive(Debug)]
pub enum LowerError {
    /// The store did not give a page.
    Store(StoreError),
    /// A page is not of the kind or the form that its use needs.
    Format(FormatError),
    /// What the pages hold is not what a builder of pages writes.
    Broken(&'static str),
    /// A way passed more records than a Merk is deep, or more levels than
    /// a flat tree has: the links lead in a round.
    TooDeep,
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "the store gave no page: {error}"),
            Self::Format(error) => write!(f, "a page does not read: {error}"),
            Self::Broken(what) => write!(f, "the pages are no store's: {what}"),
            Self::TooDeep => f.write_str("a way through the pages does not end"),
        }
    }
}

impl std::error::Error for LowerError {}

impl From<StoreError> for LowerError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<FormatError> for LowerError {
    fn from(error: FormatError) -> Self {
        Self::Format(error)
    }
}

/// What a node's record says of one child, with the child's identity and
/// key from the child's own record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    /// The child.
    pub identity: Identity,
    /// The place of its record.
    pub place: NodePlace,
    /// Its key.
    pub key: Key,
    /// Its hash.
    pub hash: Hash,
    /// The heights of its two subtrees.
    pub heights: (u8, u8),
    /// The aggregate under it, in Merk's own bytes.
    pub aggregate: Small,
}

/// What hangs under a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosted {
    /// Nothing.
    Nothing,
    /// A subtree, though the node's element is no tree.
    Under,
    /// The Merks the node's element hosts, by position.
    Merks(Vec<HostedMerk>),
}

/// A node as the pages hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// The node.
    pub identity: Identity,
    /// The place of its record.
    pub place: NodePlace,
    /// Its key.
    pub key: Key,
    /// Its feature, in Merk's own bytes.
    pub feature: Small,
    /// The hash of its value.
    pub value_hash: Hash,
    /// The hash of its key with its value hash.
    pub kv_hash: Hash,
    /// The child on the left.
    pub left: Option<Child>,
    /// The child on the right.
    pub right: Option<Child>,
    /// The length of its value.
    pub value_len: u32,
    /// The length of Merk's own record of the node, as the record states
    /// it.
    pub merk_len: u64,
    /// What hangs under it.
    pub hosted: Hosted,
    /// Its value, where the read asked for it.
    pub value: Option<Vec<u8>>,
}

/// A row of the flat tree as a step beside a key comes to it: its key,
/// and its value where the step asked for it.
pub type RowBeside = (Vec<u8>, Option<Vec<u8>>);

/// The pages of one state of the table, read for the writer.
#[derive(Debug)]
pub struct Lower<'p, P, M> {
    pages: &'p P,
    made: M,
}

fn broken<T>(what: &'static str) -> Result<T, LowerError> {
    Err(LowerError::Broken(what))
}

/// The pages as the epoch that a group of the layer is sealed over: the
/// places that the hand-over which made the epoch gave, and what the
/// record of a host says of the Merks it hosts.
impl<P: Pages, M: Made> Below for Lower<'_, P, M> {
    type Error = LowerError;

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn hosted(&self, host: Identity, at: NodePlace) -> Result<Vec<HostedBelow>, LowerError> {
        let Some(hosted) = self.hosted_at(at, host)? else {
            return broken("the record of a host is not at the place that was made exact");
        };
        let Hosted::Merks(merks) = hosted else {
            return Ok(Vec::new());
        };
        let said = merks.iter().map(|merk| {
            let root = match merk.root {
                Some(place) => Some(Named {
                    identity: self.identity_at(place)?,
                    at: Some(place),
                }),
                None => None,
            };
            Ok(HostedBelow {
                tree_type: merk.tree_type,
                generation: merk.generation,
                unlinked: merk.unlinked,
                root,
            })
        });
        said.collect()
    }

    fn follows(&self, value: &[u8], value_hash: &Hash) -> bool {
        self.made.value_hash(value) == *value_hash
    }

    fn goes_without(&self, identity: Identity, at: NodePlace) -> Result<bool, LowerError> {
        let pin = self.pages.page(at.page())?;
        let page = SpinePage::from_opened(&pin)?;
        match page.record(at.slot())? {
            Some(record) if record.identity()? == identity => Ok(record.value_hash()?.is_none()),
            _ => broken("the record of a node is not at the place that was made exact"),
        }
    }

    /// A reader of pages alone knows no element that hosts a prefix:
    /// whoever knows the hosts answers this ([`super::Over`]).
    fn under(&self, _: &Prefix) -> Result<Option<UnderBelow>, LowerError> {
        broken("a prefix is asked of a reader that knows no host")
    }
}

impl<'p, P: Pages, M: Made> Lower<'p, P, M> {
    /// A reader of `pages`, whose hashes `made` makes.
    pub const fn new(pages: &'p P, made: M) -> Self {
        Self { pages, made }
    }

    /// The node under `key` in the Merk whose root's record is at `root`,
    /// or `None` where the Merk has no such node.
    pub fn find(
        &self,
        root: NodePlace,
        key: &[u8],
        with_value: bool,
    ) -> Result<Option<Node>, LowerError> {
        let mut at = root;
        for _ in 0..DEEPEST {
            let pin = self.pages.page(at.page())?;
            let page = SpinePage::from_opened(&pin)?;
            match page.find(at.slot(), key)? {
                Way::Here(slot) => {
                    let Some(record) = page.record(slot)? else {
                        return broken("a search ended at a slot with no record");
                    };
                    let place = NodePlace::new(page.number(), slot);
                    return self.node_of(&page, place, &record, with_value).map(Some);
                }
                Way::Elsewhere(next) => at = next,
                Way::Nowhere(_) => return Ok(None),
            }
        }
        Err(LowerError::TooDeep)
    }

    /// The node `identity`, where its record is at `place`: `None` where
    /// the state has no such page, the slot holds no record, or the
    /// record there is of another node. A place is a hint, and one that
    /// does not hold is no error.
    pub fn at(
        &self,
        place: NodePlace,
        identity: Identity,
        with_value: bool,
    ) -> Result<Option<Node>, LowerError> {
        let pin = match self.pages.page(place.page()) {
            Ok(pin) => pin,
            Err(StoreError::NoPage { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // A hint may name a page of another kind by now.
        if pin[0] != PageKind::Spine.code() {
            return Ok(None);
        }
        let page = SpinePage::from_opened(&pin)?;
        let Some(record) = page.record(place.slot())? else {
            return Ok(None);
        };
        if record.identity()? != identity {
            return Ok(None);
        }
        self.node_of(&page, place, &record, with_value).map(Some)
    }

    /// What the record of the node `identity` hosts, where its record is
    /// at `place`: `None` where the place does not hold, as for
    /// [`Self::at`]. Nothing but the record's own bytes is read, and no
    /// hash is made.
    pub fn hosted_at(
        &self,
        place: NodePlace,
        identity: Identity,
    ) -> Result<Option<Hosted>, LowerError> {
        let pin = match self.pages.page(place.page()) {
            Ok(pin) => pin,
            Err(StoreError::NoPage { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if pin[0] != PageKind::Spine.code() {
            return Ok(None);
        }
        let page = SpinePage::from_opened(&pin)?;
        let Some(record) = page.record(place.slot())? else {
            return Ok(None);
        };
        if record.identity()? != identity {
            return Ok(None);
        }
        Ok(Some(match record.hosting()? {
            Hosting::Nothing => Hosted::Nothing,
            Hosting::Under => Hosted::Under,
            Hosting::Merks(merks) => Hosted::Merks(merks.iter().collect()),
        }))
    }

    /// The identity and the key of the node whose record is at `place`,
    /// which a page names. No hash is made.
    pub fn named_at(&self, place: NodePlace) -> Result<(Identity, Key), LowerError> {
        let pin = self.pages.page(place.page())?;
        let page = SpinePage::from_opened(&pin)?;
        match page.record(place.slot())? {
            Some(record) => Ok((record.identity()?, Key::new(record.key()?))),
            None => broken("a page names a slot with no record"),
        }
    }

    /// The identity of the node whose record is at `place`, which a page
    /// names: the place of a root in a host's record or in the entry of
    /// a namespace.
    pub fn identity_at(&self, place: NodePlace) -> Result<Identity, LowerError> {
        let pin = self.pages.page(place.page())?;
        let page = SpinePage::from_opened(&pin)?;
        match page.record(place.slot())? {
            Some(record) => Ok(record.identity()?),
            None => broken("a page names a slot with no record"),
        }
    }

    /// The identity and the key of the node at `place`, read in `page`
    /// where it lies there.
    fn named(
        &self,
        page: &SpinePage<'_>,
        place: NodePlace,
        key_len: u8,
    ) -> Result<(Identity, Key), LowerError> {
        fn of(record: Option<SpineRecord<'_>>, key_len: u8) -> Result<(Identity, Key), LowerError> {
            let Some(record) = record else {
                return broken("a link names a slot with no record");
            };
            let key = record.key()?;
            if key.len() != usize::from(key_len) {
                return broken("a link states another length of its child's key");
            }
            Ok((record.identity()?, Key::new(key)))
        }
        if place.page() == page.number() {
            return of(page.record(place.slot())?, key_len);
        }
        let pin = self.pages.page(place.page())?;
        let other = SpinePage::from_opened(&pin)?;
        of(other.record(place.slot())?, key_len)
    }

    fn node_of(
        &self,
        page: &SpinePage<'_>,
        place: NodePlace,
        record: &SpineRecord<'_>,
        with_value: bool,
    ) -> Result<Node, LowerError> {
        let key = record.key()?;
        let stored = record.value()?;
        let value_hash = match (record.value_hash()?, &stored) {
            (Some(hash), _) => *hash,
            (None, Value::Inline(bytes)) => self.made.value_hash(bytes),
            (None, Value::Outside { .. }) => {
                return broken("a record goes without the hash of a value that lies outside it");
            }
        };
        let mut children = [None, None];
        for (child, link) in children.iter_mut().zip([record.left()?, record.right()?]) {
            let Some(link) = link else {
                continue;
            };
            let (identity, key) = self.named(page, link.child, link.key_len)?;
            *child = Some(Child {
                identity,
                place: link.child,
                key,
                hash: *link.hash,
                heights: (link.heights.left, link.heights.right),
                aggregate: Small::new(link.aggregate),
            });
        }
        let [left, right] = children;
        let hosted = match record.hosting()? {
            Hosting::Nothing => Hosted::Nothing,
            Hosting::Under => Hosted::Under,
            Hosting::Merks(merks) => Hosted::Merks(merks.iter().collect()),
        };
        let identity = record.identity()?;
        let value = match with_value {
            true => Some(self.value_of(identity, &stored)?),
            false => None,
        };
        Ok(Node {
            identity,
            place,
            key: Key::new(key),
            feature: Small::new(record.feature()?),
            value_hash,
            kv_hash: self.made.kv_hash(key, &value_hash),
            left,
            right,
            value_len: u32::try_from(stored.len())
                .or_else(|_| broken("a value of four gigabytes or more"))?,
            merk_len: record.merk_record_len()?,
            hosted,
            value,
        })
    }

    /// The value of the node `identity`, whose record is at `place`.
    pub fn value(&self, place: NodePlace, identity: Identity) -> Result<Vec<u8>, LowerError> {
        let pin = self.pages.page(place.page())?;
        let page = SpinePage::from_opened(&pin)?;
        let Some(record) = page.record(place.slot())? else {
            return broken("a value is asked of a slot with no record");
        };
        if record.identity()? != identity {
            return broken("a value is asked of the record of another node");
        }
        self.value_of(identity, &record.value()?)
    }

    fn value_of(&self, identity: Identity, stored: &Value<'_>) -> Result<Vec<u8>, LowerError> {
        match *stored {
            Value::Inline(bytes) => Ok(bytes.to_vec()),
            Value::Outside { page, len, .. } => {
                let pin = self.pages.page(page)?;
                let values = ValuePage::from_opened(&pin)?;
                let Some((_, entry)) = values.find(identity)? else {
                    return broken("a value page holds no value of the node that names it");
                };
                let mut out = Vec::with_capacity(len as usize);
                self.whole(entry.value, &mut out)?;
                if out.len() != len as usize {
                    return broken("a value is of another length than its record says");
                }
                Ok(out)
            }
        }
    }

    /// Appends the bytes of `value`: those in its entry, behind those of
    /// its long pages where it has them.
    fn whole(&self, value: EntryValue<'_>, out: &mut Vec<u8>) -> Result<(), LowerError> {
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
        let Some(in_pages) = (len as usize).checked_sub(tail.len()) else {
            return broken("the tail of a long value is longer than the value");
        };
        let from = out.len();
        let mut numbers = numbers_of(list)?;
        // The levels fall: a list of level 2 names index pages of level
        // 2, whose lists name those of level 1.
        for index_level in (1..=level).rev() {
            let mut below = Vec::new();
            for number in numbers {
                let pin = self.pages.page(number)?;
                let index = LongIndexPage::from_opened(&pin)?;
                if index.level() != index_level {
                    return broken("an index page of a long value is of another level");
                }
                below.extend(numbers_of(index.pages())?);
            }
            numbers = below;
        }
        for number in numbers {
            let pin = self.pages.page(number)?;
            out.extend_from_slice(LongPage::from_opened(&pin)?.bytes());
            if out.len() - from > in_pages {
                return broken("the pages of a long value hold more than its length");
            }
        }
        if out.len() - from != in_pages {
            return broken("the pages of a long value hold less than its length");
        }
        out.extend_from_slice(tail);
        Ok(())
    }

    /// The nearest key from `from` on, or with `back` from `from` back,
    /// under which the Merk whose root's record is at `root` has a node.
    pub fn beside(
        &self,
        root: NodePlace,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, LowerError> {
        // Whether `key` is on the asked side of the bound.
        let within = |key: &[u8]| match (from, back) {
            (Bound::Unbounded, _) => true,
            (Bound::Included(from), false) => key >= from,
            (Bound::Excluded(from), false) => key > from,
            (Bound::Included(from), true) => key <= from,
            (Bound::Excluded(from), true) => key < from,
        };
        let mut best: Option<Vec<u8>> = None;
        let mut at = Some(root);
        let mut passed = 0;
        while let Some(place) = at {
            passed += 1;
            if passed > DEEPEST {
                return Err(LowerError::TooDeep);
            }
            let pin = self.pages.page(place.page())?;
            let page = SpinePage::from_opened(&pin)?;
            let Some(record) = page.record(place.slot())? else {
                return broken("a link names a slot with no record");
            };
            let key = record.key()?;
            // A key on the asked side is the nearest so far, and a nearer
            // one lies toward the bound; else every key on the asked side
            // lies away from it.
            let toward_bound = match within(key) {
                true => {
                    best = Some(key.to_vec());
                    !back
                }
                false => back,
            };
            at = match toward_bound {
                true => record.left_child()?,
                false => record.right_child()?,
            };
        }
        Ok(best)
    }

    /// The leaf of the flat tree under `root` that `key` belongs in, or
    /// with `before` the leaf of the keys just below `key`; with no key
    /// the first leaf, or with `back` the last. With the leaf come its
    /// edges, as the branches on the way state them: the separator that
    /// every key of the leaf is at or above, and the one that every key
    /// of it is below.
    fn leaf(
        &self,
        root: PageNumber,
        key: Option<&[u8]>,
        before: bool,
        back: bool,
    ) -> Result<Leaf, LowerError> {
        let mut found = Leaf {
            page: root,
            low: None,
            high: None,
        };
        let mut above: Option<u8> = None;
        loop {
            let pin = self.pages.page(found.page)?;
            match PageKind::from_code(pin[0])? {
                PageKind::FlatLeaf => return Ok(found),
                PageKind::FlatBranch => {
                    let branch = FlatBranch::from_opened(&pin)?;
                    // A branch lies below the level of the one above it,
                    // so a way down passes as many pages as the root's
                    // level says, whatever the pages name.
                    if above.is_some_and(|above| branch.level() >= above) || branch.level() == 0 {
                        return Err(LowerError::TooDeep);
                    }
                    above = Some(branch.level());
                    let whole = |suffix: &[u8]| [branch.prefix(), suffix].concat();
                    let index = match key {
                        None if back => branch.count(),
                        None => 0,
                        Some(key) => {
                            // The count of the separators that are not
                            // above the key; the keys just below a key
                            // that is a separator lie under the child
                            // before it.
                            let index = branch.child_index(key)?;
                            let at_separator = match index.checked_sub(1) {
                                Some(last) if before => (branch.separator(last)?)
                                    .is_some_and(|(suffix, _)| whole(suffix) == key),
                                _ => false,
                            };
                            index - usize::from(at_separator)
                        }
                    };
                    if let Some(last) = index.checked_sub(1)
                        && let Some((suffix, _)) = branch.separator(last)?
                    {
                        found.low = Some(whole(suffix));
                    }
                    if let Some((suffix, _)) = branch.separator(index)? {
                        found.high = Some(whole(suffix));
                    }
                    let Some(child) = branch.child(index)? else {
                        return broken("a branch has fewer children than it counts");
                    };
                    found.page = child;
                }
                _ => return broken("a page of the flat tree is of another kind"),
            }
        }
    }

    /// The value of the row `key` of the flat tree whose root is `root`.
    pub fn row(&self, root: Option<PageNumber>, key: &[u8]) -> Result<Option<Vec<u8>>, LowerError> {
        let Some(root) = root else {
            return Ok(None);
        };
        let pin = self
            .pages
            .page(self.leaf(root, Some(key), false, false)?.page)?;
        let leaf = FlatLeaf::from_opened(&pin)?;
        let Some(value) = leaf.get(key)? else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(value.len());
        self.whole(value, &mut out)?;
        Ok(Some(out))
    }

    /// The nearest row from `from` on, or with `back` from `from` back,
    /// of the flat tree whose root is `root` ([`RowBeside`]).
    pub fn row_beside(
        &self,
        root: Option<PageNumber>,
        from: Bound<&[u8]>,
        back: bool,
        with_value: bool,
    ) -> Result<Option<RowBeside>, LowerError> {
        let Some(root) = root else {
            return Ok(None);
        };
        // The bound as the walk has it: of the caller first, and then
        // the edge of each leaf that held no row on the asked side.
        let mut bound: Option<(Vec<u8>, bool)> = match from {
            Bound::Unbounded => None,
            Bound::Included(key) => Some((key.to_vec(), true)),
            Bound::Excluded(key) => Some((key.to_vec(), false)),
        };
        // A leaf with no row on the asked side is followed by one that
        // has one, in a tree that a builder made: a leaf with no row is
        // the root of a tree with none.
        for _ in 0..LEAVES_WITH_NO_ROW {
            let key = bound.as_ref().map(|(key, _)| key.as_slice());
            let before = back && bound.as_ref().is_some_and(|(_, included)| !included);
            let at = self.leaf(root, key, before, back)?;
            let pin = self.pages.page(at.page)?;
            let leaf = FlatLeaf::from_opened(&pin)?;
            let count = leaf.count();
            let position = match &bound {
                None if back => count.checked_sub(1),
                None => (count > 0).then_some(0),
                Some((key, included)) => match (leaf.search(key)?, back) {
                    (Ok(found), _) if *included => Some(found),
                    (Ok(found), false) => (found + 1 < count).then_some(found + 1),
                    (Ok(found), true) => found.checked_sub(1),
                    (Err(would), false) => (would < count).then_some(would),
                    (Err(would), true) => would.checked_sub(1),
                },
            };
            if let Some(position) = position {
                let Some(entry) = leaf.entry(position)? else {
                    return broken("a leaf has fewer rows than it counts");
                };
                let key = [leaf.prefix(), entry.suffix].concat();
                let value = match with_value {
                    true => {
                        let mut out = Vec::with_capacity(entry.value.len());
                        self.whole(entry.value, &mut out)?;
                        Some(out)
                    }
                    false => None,
                };
                return Ok(Some((key, value)));
            }
            // The next leaf that way lies behind this leaf's edge: every
            // key of it is at or above the high edge, or below the low
            // one.
            bound = match back {
                false => at.high.map(|edge| (edge, true)),
                true => at.low.map(|edge| (edge, false)),
            };
            if bound.is_none() {
                return Ok(None);
            }
        }
        broken("leaf after leaf of the flat tree holds no row")
    }

    /// The entry of the namespace under `prefix` among the namespaces of
    /// the flat tree whose root is `root`, with its generation: the one
    /// of the highest generation, where the tree holds more than one.
    pub fn namespace(
        &self,
        root: Option<PageNumber>,
        prefix: &Prefix,
    ) -> Result<Option<(Generation, NamespaceEntry)>, LowerError> {
        let last = Row::Namespace {
            prefix,
            generation: Generation::MAX,
        };
        let Ok(last) = last.key() else {
            return broken("a prefix makes no key of a namespace");
        };
        let found = self.row_beside(root, Bound::Included(&last), true, true)?;
        let Some((key, Some(value))) = found else {
            return Ok(None);
        };
        match Row::of(&key) {
            Ok(Row::Namespace {
                prefix: found,
                generation,
            }) if found == prefix => match NamespaceEntry::read(&value) {
                Ok(entry) => Ok(Some((generation, entry))),
                Err(_) => broken("the entry of a namespace does not read"),
            },
            _ => Ok(None),
        }
    }
}

/// How many leaves in a row a walk passes that hold no row on its side
/// before it gives up: one is what a bound at a leaf's edge brings.
const LEAVES_WITH_NO_ROW: usize = 4;

/// A leaf of the flat tree as a way down found it.
struct Leaf {
    page: PageNumber,
    /// The separator that every key of the leaf is at or above.
    low: Option<Vec<u8>>,
    /// The separator that every key of the leaf is below.
    high: Option<Vec<u8>>,
}

fn numbers_of(list: PageList<'_>) -> Result<Vec<PageNumber>, LowerError> {
    let numbers: Result<Vec<PageNumber>, _> = list.iter().collect();
    numbers.or_else(|_| broken("a list of a long value names no page"))
}

#[cfg(all(test, not(loom)))]
pub(super) mod tests;
