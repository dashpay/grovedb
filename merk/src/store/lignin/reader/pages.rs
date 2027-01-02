//! The lower half of the reader on the pages of a snapshot.
//!
//! A snapshot reads one version. A node is named by the address of its
//! cell, which a link and a hosted-root pointer hold, and is read in its
//! page: no node is built. The page of the last record read stays pinned,
//! and a record in the same page is read from it.
//!
//! A Merk is reached from the root Merk: the cell of the element that
//! hosts it names its root (`tree-layout.md` C3). Merk's own path finds
//! the root in the subtree directory, under the prefix of the Merk's
//! path. A build that checks itself holds the first root that a host's
//! cell names to the directory's ([`Lower::hosted`]).
//!
//! What it leaves to Merk's path ([`Stop::Passed`]): a grove with no root
//! subtree, a tree that keeps flat records, a subtree that the directory
//! holds under a path which no element hosts a Merk at, and a miss by key
//! or a range in a subtree that holds unlinked records, which a read by
//! key and a cursor show among the nodes (`lignindb::txn`, "Unlinked
//! records") and the links of the cells do not lead to.

use std::cmp::Ordering;

use grovedb_storage::prefix::build_prefix;
use lignin_format::{
    tree_page::{CellValue, Side},
    CellAddress,
};
use lignin_tree::{
    node::{LoadBuffers, NodeReader, PinnedNode, PinnedPage},
    value::ValueBuf,
};
use lignindb::{
    snapshot::{Opened, Operation, OperationGuard},
    txn::{Column, StandIns, Subtree},
};

use super::{
    super::{
        access::fault,
        directory::keeps_flat_records,
        feature::{decode_aggregate, decode_feature, encode_aggregate, encode_feature, Tp12},
        left::Left,
        refused, LigninSnapshot, MODEL,
    },
    seam::{Answer, HashOf, Lower, Names, Record, Row, Rule, Span, Stop, Visit},
};
use crate::{
    cost_model, merk::defaults::ROOT_KEY_KEY, tree::AggregateData, CryptoHash, Error, Link,
    TreeFeatureType,
};

/// The prefix of the subtree that no element hosts.
const BASE: [u8; 32] = [0; 32];

/// A grove with no root subtree.
pub const NO_BASE: Rule = Rule("a grove with no root subtree");
/// A tree that keeps its data as flat records and in no Merk.
pub const FLAT_RECORDS: Rule = Rule("a tree that keeps flat records");
/// A subtree that the directory holds under a path which no element on
/// the way down from the root hosts a Merk at.
pub const NOT_HOSTED: Rule = Rule("a subtree that no element on its path hosts");
/// A miss by key or a range in a subtree that holds unlinked records.
pub const UNLINKED: Rule = Rule("a miss or a range in a subtree that holds unlinked records");

fn unread(error: impl std::fmt::Display) -> Stop {
    Stop::Failed(refused(&error.to_string()))
}

/// The reads of this process that went below a host whose cell names no
/// root while the subtree directory holds one for the Merk, in a build
/// that checks itself ([`cells_that_name_no_root_over_one`]).
#[cfg(debug_assertions)]
static NO_ROOT_NAMED_OVER_ONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many reads of this process the lower half over pages made below a
/// host whose cell names no root for a Merk that the subtree directory
/// holds a root for. `None` in a build that does not check itself, which
/// does not look.
///
/// A cell that names a root names the one the directory holds
/// (`tree-layout.md` C3), and a build that checks itself asserts it. A
/// cell that names none over an entry with a root is the one state that
/// C3 excepts: two writers leave it, where a commit of the one enters the
/// Merk while a group of the other writes the element over. The read goes
/// by the cell there, in every build, and is counted here. No run of one
/// writer makes that state, so such a run holds this count at 0.
pub fn cells_that_name_no_root_over_one() -> Option<u64> {
    #[cfg(debug_assertions)]
    {
        Some(NO_ROOT_NAMED_OVER_ONE.load(std::sync::atomic::Ordering::Relaxed))
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

/// What a node of a tree with no aggregate holds for its feature and for
/// the aggregate of a link, as a cell has them, and how long Merk's record
/// has each: the feature, and a link to a child with an empty key.
struct Plain {
    feature: Tp12,
    aggregate: Tp12,
    feature_len: usize,
    link_len: usize,
}

fn plain() -> &'static Plain {
    use std::sync::OnceLock;

    use ed::Encode;
    static PLAIN: OnceLock<Plain> = OnceLock::new();
    PLAIN.get_or_init(|| {
        let keyless = Link::Reference {
            hash: [0; 32],
            child_heights: (0, 0),
            key: Vec::new(),
            aggregate_data: AggregateData::NoAggregateData,
        };
        Plain {
            feature: encode_feature(&TreeFeatureType::BasicMerkNode),
            aggregate: encode_aggregate(&AggregateData::NoAggregateData),
            feature_len: (TreeFeatureType::BasicMerkNode.encoding_length())
                .expect("a feature has a length"),
            link_len: keyless.encoding_length().expect("a link has a length"),
        }
    })
}

const fn side(left: bool) -> Side {
    match left {
        true => Side::Left,
        false => Side::Right,
    }
}

/// The name of a Merk on pages: the cell of the root that its host's cell
/// or the subtree directory names.
#[derive(Debug, Clone, Copy)]
pub struct PageMerk {
    root: Option<CellAddress>,
}

/// A walk of the keys of a Merk on pages: the root it goes down from, and
/// the prefix of the Merk's subtree, by which the store says what lies
/// beside it.
#[derive(Debug, Clone, Copy)]
pub struct PageKeys {
    root: Option<CellAddress>,
    prefix: [u8; 32],
}

/// The record of a node on pages: the node's cell in its pinned page.
#[derive(Debug, Clone)]
pub struct PageRecord<'a>(PinnedNode<'a>);

impl Record for PageRecord<'_> {
    type Link = CellAddress;

    fn key(&self) -> &[u8] {
        self.0.node().key()
    }

    fn value_len(&self) -> u32 {
        self.0.node().value_len()
    }

    fn record_len(&self) -> Result<usize, Error> {
        let node = self.0.node();
        // A node of a tree with no aggregate, which most are, is measured
        // with no decoding: the lengths of its parts are known.
        let plain = plain();
        let link_len = |side| match node.link(side) {
            None => Some(None),
            Some(link) if link.aggregate == plain.aggregate.as_slice() => {
                Some(Some(usize::from(link.child_key_len) + plain.link_len))
            }
            Some(_) => None,
        };
        if let (true, Some(left), Some(right)) =
            (self.is_plain(), link_len(Side::Left), link_len(Side::Right))
        {
            let value_len = node.value_len() as usize;
            return Ok(MODEL.node_record_len(value_len, plain.feature_len, left, right));
        }
        let feature = decode_feature(node.feature())?;
        let child = |side| -> Result<_, Error> {
            node.link(side)
                .map(|link| Ok((link.child_key_len, decode_aggregate(link.aggregate)?)))
                .transpose()
        };
        cost_model::node_record_len_from_sizes(
            MODEL,
            node.value_len() as usize,
            &feature,
            child(Side::Left)?,
            child(Side::Right)?,
        )
    }

    fn feature(&self) -> Result<TreeFeatureType, Error> {
        decode_feature(self.0.node().feature())
    }

    fn is_plain(&self) -> bool {
        self.0.node().feature() == plain().feature.as_slice()
    }

    fn child(&self, left: bool) -> Option<CellAddress> {
        self.0.node().link(side(left)).map(|link| link.child)
    }

    fn has_child(&self, left: bool) -> bool {
        self.0.node().has_link(side(left))
    }

    fn child_aggregate(&self, left: bool) -> Result<Option<AggregateData>, Error> {
        let link = self.0.node().link(side(left));
        link.map(|link| decode_aggregate(link.aggregate))
            .transpose()
    }
}

/// The lower half of the reader on the pages of one operation of a
/// snapshot.
pub struct Pages<'a, 'o> {
    operation: &'a Operation<'o>,
    reader: NodeReader<'a, OperationGuard<'o>>,
    /// The subtree that no element hosts, where the snapshot's version has
    /// it. A value that is not in its cell is read through it, whichever
    /// Merk the cell is of.
    base: Option<Opened<'a, 'o>>,
    /// The page the last record was read in.
    page: Option<PinnedPage<'a>>,
    buffers: LoadBuffers,
    value: ValueBuf,
    /// The subtree whose aux keyspace keeps the marks of flat drops, where
    /// the lower half was told one ([`Self::left_behind_in`]).
    left_behind: Option<[u8; 32]>,
}

impl std::fmt::Debug for Pages<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pages").finish_non_exhaustive()
    }
}

impl<'a, 'o> Pages<'a, 'o> {
    /// The lower half on `operation`, an operation of `snapshot`.
    pub fn new(snapshot: &LigninSnapshot<'_>, operation: &'a Operation<'o>) -> Result<Self, Stop> {
        Ok(Self {
            base: snapshot.opened(operation, &BASE)?,
            operation,
            reader: operation.nodes(),
            page: None,
            buffers: LoadBuffers::new(),
            value: ValueBuf::new(),
            left_behind: None,
        })
    }

    /// The same lower half, which counts beside a Merk what flat drops
    /// left behind, by the marks kept in the aux keyspace of `home`, as a
    /// cursor of a handle that was told the same does
    /// (`LigninNodeStore::left_behind_in`).
    #[must_use]
    pub fn left_behind_in(mut self, home: [u8; 32]) -> Self {
        self.left_behind = Some(home);
        self
    }

    /// A walk of the keys of the subtree `prefix`, from the root that the
    /// subtree directory has for it, for a test that names a subtree with
    /// no host.
    #[cfg(test)]
    pub(in crate::store::lignin) fn keys_of(&mut self, prefix: [u8; 32]) -> Result<PageKeys, Stop> {
        let opened = (self.operation.open(Subtree::new(prefix))).map_err(unread)?;
        if let Some(opened) = &opened
            && opened.holds_unlinked().map_err(unread)?
        {
            return Err(Stop::Passed(UNLINKED));
        }
        Ok(PageKeys {
            root: opened.and_then(|opened| opened.root()),
            prefix,
        })
    }

    /// The page of `address`, pinned: the one the last record was read in
    /// where that is it, and one the buffer pool is asked for otherwise.
    fn page(&mut self, address: CellAddress) -> Result<PinnedPage<'a>, Stop> {
        if let Some(page) = &self.page
            && page.id() == address.page()
        {
            return Ok(page.clone());
        }
        let page = (self.reader.pin(address.page(), &mut self.buffers)).map_err(unread)?;
        self.page = Some(page.clone());
        Ok(page)
    }

    /// The node at `address`, an address that a page stores.
    fn node(&mut self, address: CellAddress) -> Result<PinnedNode<'a>, Stop> {
        let page = self.page(address)?;
        let handle = (page.view().node(address.slot()))
            .ok_or_else(|| unread("a link names a slot that holds no cell"))?
            .handle();
        page.into_node(handle)
            .ok_or_else(|| unread("a node left its pinned page"))
    }

    /// Refuses a read of the Merk at `path` that an unlinked record of its
    /// subtree could answer.
    fn no_unlinked<S: AsRef<[u8]>>(&self, path: &[S]) -> Result<(), Stop> {
        match path.is_empty() {
            true => self.no_unlinked_under(None),
            false => self.no_unlinked_under(Some(build_prefix(path.into()).value)),
        }
    }

    /// [`Self::no_unlinked`] of the Merk whose subtree has the prefix
    /// `prefix`, or of the root Merk with none.
    fn no_unlinked_under(&self, prefix: Option<[u8; 32]>) -> Result<(), Stop> {
        let holds = |opened: &Opened<'_, '_>| opened.holds_unlinked().map_err(unread);
        let holds = match (prefix, &self.base) {
            (None, Some(base)) => holds(base)?,
            (None, None) => return Err(Stop::Passed(NO_BASE)),
            (Some(prefix), _) => {
                let opened = (self.operation.open(Subtree::new(prefix))).map_err(unread)?;
                // A tree that nothing was written into is in no directory,
                // and holds no record of any kind.
                match &opened {
                    Some(opened) => holds(opened)?,
                    None => false,
                }
            }
        };
        match holds {
            true => Err(Stop::Passed(UNLINKED)),
            false => Ok(()),
        }
    }

    /// Refuses the read of a subtree with the prefix `prefix` that no
    /// element hosts, where the subtree directory has it.
    fn none_under(&self, prefix: [u8; 32]) -> Result<(), Stop> {
        let opened = (self.operation.open(Subtree::new(prefix))).map_err(unread)?;
        match opened {
            Some(_) => Err(Stop::Passed(NOT_HOSTED)),
            None => Ok(()),
        }
    }

    /// The value of `node`, read through the value log where it is not in
    /// the cell.
    fn value_of<'r>(
        base: Option<&'r Opened<'a, 'o>>,
        node: &'r PinnedNode<'r>,
        buf: &'r mut ValueBuf,
    ) -> Result<&'r [u8], Stop> {
        if let CellValue::Inline(value) = node.node().value() {
            return Ok(value);
        }
        let base = base.ok_or(Stop::Passed(NO_BASE))?;
        let view = base.view_of(node);
        view.value(buf).map_err(|error| Stop::Failed(fault(error)))
    }

    /// Shows `visit` the node at `address` and the nodes below it that are
    /// at or after `from` in the order of `span`, and answers whether the
    /// walk goes on.
    fn visit_from(
        &mut self,
        address: CellAddress,
        from: Option<&[u8]>,
        span: &Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        let node = self.node(address)?;
        // The side the walk comes from, and the side it goes on to.
        let (before, after) = match span.ascending {
            true => (Side::Left, Side::Right),
            false => (Side::Right, Side::Left),
        };
        let own = node.node().key().cmp(from.unwrap_or_default());
        let within = from.is_none()
            || own == Ordering::Equal
            || (own == Ordering::Greater) == span.ascending;
        if within {
            // Every key before this one in the walk's order may be before
            // `from`, and none is where this key is `from`.
            let exact = from.is_some() && own == Ordering::Equal;
            let child = node.node().link(before).map(|link| link.child);
            if let (false, Some(child)) = (exact, child)
                && !self.visit_from(child, from, span, visit)?
            {
                return Ok(false);
            }
            if span.is_past(node.node().key()) {
                visit(Row {
                    key: node.node().key(),
                    value: None,
                    record_len: 0,
                })?;
                return Ok(false);
            }
            let record_len = PageRecord(node.clone()).record_len()?;
            let value = Self::value_of(self.base.as_ref(), &node, &mut self.value)?;
            let row = Row {
                key: node.node().key(),
                value: Some(value),
                record_len,
            };
            if !visit(row)? {
                return Ok(false);
            }
        }
        match node.node().link(after).map(|link| link.child) {
            // Every key after a node within the walk is within it.
            Some(child) => {
                let from = if within { None } else { from };
                self.visit_from(child, from, span, visit)
            }
            None => Ok(true),
        }
    }
}

impl<'a, 'o> Lower for Pages<'a, 'o> {
    type Keys = PageKeys;
    type Link = CellAddress;
    type Merk = PageMerk;
    type Record = PageRecord<'a>;

    fn reads_one_state(&self) -> bool {
        true
    }

    fn base(&mut self) -> Result<PageMerk, Stop> {
        let base = self.base.as_ref().ok_or(Stop::Passed(NO_BASE))?;
        if keeps_flat_records(base.entry().tree_type()) {
            return Err(Stop::Passed(FLAT_RECORDS));
        }
        Ok(PageMerk { root: base.root() })
    }

    fn base_root_key(&mut self) -> Result<Option<Vec<u8>>, Stop> {
        let base = self.base.as_ref().ok_or(Stop::Passed(NO_BASE))?;
        let mut root_key = Vec::new();
        let found = (base.get(Column::Roots, ROOT_KEY_KEY, &mut root_key)).map_err(unread)?;
        Ok(found.then_some(root_key))
    }

    fn hosted<S: AsRef<[u8]>>(
        &mut self,
        host: &PageRecord<'a>,
        position: usize,
        path: &[S],
    ) -> Result<PageMerk, Stop> {
        let root = host.0.node().hosted_roots().nth(position).flatten();
        // In a build that checks itself, a root that the host's cell
        // names is held to the one the subtree directory has for the path
        // (`tree-layout.md` C3). A cell that names none over an entry
        // with a root is the state that C3 excepts: it is counted, and
        // the read goes by the cell as it does in every build.
        #[cfg(debug_assertions)]
        if position == 0 {
            let prefix = build_prefix(path.into()).value;
            let opened = (self.operation.open(Subtree::new(prefix))).map_err(unread)?;
            let entered = opened.as_ref().and_then(|opened| opened.root());
            match root {
                Some(_) => assert_eq!(
                    entered,
                    root,
                    "the root that the directory holds for the Merk under {:?} against the one \
                     its host's cell names",
                    hex::encode(host.key()),
                ),
                None if entered.is_some() => {
                    NO_ROOT_NAMED_OVER_ONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                None => {}
            }
        }
        let _ = path;
        Ok(PageMerk { root })
    }

    fn none_at<S: AsRef<[u8]>>(&mut self, path: &[S]) -> Result<(), Stop> {
        self.none_under(build_prefix(path.into()).value)
    }

    fn root(&mut self, merk: &PageMerk) -> Result<Option<CellAddress>, Stop> {
        Ok(merk.root)
    }

    fn record(
        &mut self,
        _merk: &PageMerk,
        link: &CellAddress,
    ) -> Result<Answer<PageRecord<'a>>, Stop> {
        self.node(*link)
            .map(|node| Answer::Record(PageRecord(node)))
    }

    fn find<S: AsRef<[u8]>>(
        &mut self,
        merk: &PageMerk,
        path: &[S],
        key: &[u8],
    ) -> Result<Option<PageRecord<'a>>, Stop> {
        let mut at = merk.root;
        while let Some(address) = at {
            let page = self.page(address)?;
            let node = (page.view().node(address.slot()))
                .ok_or_else(|| unread("a link names a slot that holds no cell"))?;
            let side = match key.cmp(node.key()) {
                Ordering::Equal => {
                    let handle = node.handle();
                    let node = page.into_node(handle);
                    let node = node.ok_or_else(|| unread("a node left its pinned page"))?;
                    return Ok(Some(PageRecord(node)));
                }
                Ordering::Less => Side::Left,
                Ordering::Greater => Side::Right,
            };
            at = node.link(side).map(|link| link.child);
        }
        // A read by key shows an unlinked record where the tree has no
        // node under the key.
        self.no_unlinked(path)?;
        Ok(None)
    }

    fn hash(
        &mut self,
        _merk: &PageMerk,
        record: &PageRecord<'a>,
        of: HashOf,
    ) -> Result<CryptoHash, Stop> {
        let node = record.0.node();
        match of {
            HashOf::Value => Ok(*node.value_hash()),
            HashOf::KeyValue => Ok(*node.kv_hash()),
            HashOf::Child { left } => (node.link(side(left)))
                .map(|link| *link.hash)
                .ok_or_else(|| unread("the hash of a child that a node does not have")),
        }
    }

    fn value<'r>(
        &'r mut self,
        _merk: &PageMerk,
        record: &'r PageRecord<'a>,
    ) -> Result<&'r [u8], Stop> {
        Self::value_of(self.base.as_ref(), &record.0, &mut self.value)
    }

    fn keys<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&PageMerk>,
        path: &[S],
    ) -> Result<PageKeys, Stop> {
        // The prefix is hashed once, for the check of the subtree and for
        // what the store says lies beside it.
        let prefix = build_prefix(path.into()).value;
        match merk {
            // A cursor shows the unlinked records of the subtree among
            // the nodes.
            Some(_) => self.no_unlinked_under((!path.is_empty()).then_some(prefix))?,
            // And the records of a subtree that no element hosts.
            None => self.none_under(prefix)?,
        }
        Ok(PageKeys {
            root: merk.and_then(|merk| merk.root),
            prefix,
        })
    }

    fn values(
        &mut self,
        keys: &mut PageKeys,
        span: Span<'_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Stop> {
        match keys.root {
            Some(root) => self.visit_from(root, span.from, &span, visit),
            None => Ok(true),
        }
    }

    fn beside(
        &mut self,
        keys: &mut PageKeys,
        back: bool,
        limit: usize,
        _own: &mut dyn FnMut() -> Result<[u8; 32], Stop>,
        _names: &mut dyn Names,
    ) -> Result<usize, Stop> {
        let subtree = Subtree::new(keys.prefix);
        let count = |marks: Option<StandIns<'_>>| {
            let beside = (self.operation).beside_with(Column::Data, subtree, back, limit, marks);
            beside.map_err(unread)
        };
        match Left::of(self.left_behind, cost_model::Keyspace::Data, &keys.prefix) {
            Some(left) => left.beside(back, |marks| count(Some(marks))),
            None => count(None),
        }
    }
}
