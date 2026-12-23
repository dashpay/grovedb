//! The tree pages of a write transaction: private copies in the buffer
//! pool, laid over the committed pages of the version it reads.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

use lignin_format::{
    delta::{Delta, DeltaRun, DeltaRunWriter},
    tree_page::{CellValue, HashField, Side, TreeCell},
    value_log::ValuePointer,
    CellAddress, CommitVersion, PageId, PageSize, SlotId,
};
use lignin_store::{
    alloc::PageAllocator,
    cache::{BufferPool, CacheError, OwnerId, PageRef, PrivateRef},
    load::{LoadBuffers, PageLoader},
    stats::Stats,
    values::ValueStore,
};
use lignin_tree::{
    fragment::{FragmentError, PageMut, Pages},
    mixing::Mixing,
    node::{
        ChangeSink, Lease, NodeError, NodeHandle, NodePage, NodePageMut, NodeReader, NodeRef,
        PinnedNode,
    },
};

use super::{error::TxnError, view::ChildKeys};
use crate::snapshot::OperationGuard;

/// The most cells a descent by key passes before the pages are taken for
/// damaged. A Merk of 2^64 nodes is at most 93 levels deep.
const MAX_DEPTH: usize = 128;

/// Tree pages that nodes are read from: a transaction's own copies over
/// committed pages, or committed pages alone.
pub(crate) trait NodePages {
    /// Reads the tree page `page`.
    fn page<R>(
        &mut self,
        page: PageId,
        read: impl FnOnce(NodePage<'_>) -> R,
    ) -> Result<R, TxnError>;

    /// The counts of the store these pages are of, which are told of each
    /// search by key that goes on below the root of a Merk ([`find`]).
    fn stats(&self) -> Option<&Stats>;
}

/// The committed tree pages of a store, as the operation that holds
/// `guard` reads them at one version.
pub(crate) struct CommittedPages<'a, 's> {
    pub(crate) loader: PageLoader<'s>,
    pub(crate) values: &'s ValueStore,
    pub(crate) guard: &'a OperationGuard<'s>,
    pub(crate) at: CommitVersion,
    pub(crate) lease: Lease,
    pub(crate) buffers: &'a mut LoadBuffers,
    /// The counts of the store.
    pub(crate) stats: &'s Stats,
}

impl<'a> CommittedPages<'a, '_> {
    /// The node at `address`, pinned for the operation: what its value is
    /// read from, where that is not in its cell
    /// ([`read_value`](lignin_tree::value::read_value)).
    pub(crate) fn pinned(&mut self, address: CellAddress) -> Result<PinnedNode<'a>, TxnError> {
        let reader = NodeReader::new(self.loader, self.guard, self.lease, self.at);
        Ok(reader.node(address, self.buffers)?)
    }
}

impl NodePages for CommittedPages<'_, '_> {
    fn page<R>(
        &mut self,
        page: PageId,
        read: impl FnOnce(NodePage<'_>) -> R,
    ) -> Result<R, TxnError> {
        let frame = self.loader.get(page, self.at, self.buffers)?;
        Ok(read(NodePage::open(&frame, self.lease)?))
    }

    fn stats(&self) -> Option<&Stats> {
        Some(self.stats)
    }
}

/// Finds the node under `key` in the Merk whose root cell is at `root`, by
/// its key: down from the root, to the left where the key is smaller than
/// a node's and to the right where it is larger (`transactions.md` RD5).
///
/// This is the keyed lookup that a kept location is the shortcut for
/// (PN8). It reads one cell for each level. A search that goes on to a
/// cell below the root's is counted as one keyed lookup of the store
/// ([`Stats::count_keyed_lookups`]), whether or not it finds a node. One
/// that the root's cell answers is not, whether the root has the key or
/// has no child on the side of the key: the root is where the subtree
/// directory says it is, and no link was followed for the key.
pub(crate) fn find<P: NodePages>(
    pages: &mut P,
    root: Option<CellAddress>,
    key: &[u8],
) -> Result<Option<CellAddress>, TxnError> {
    search(pages, root, key, true)
}

/// The search of [`find`], which is told to the counts of the store where
/// `counted` says so.
fn search<P: NodePages>(
    pages: &mut P,
    root: Option<CellAddress>,
    key: &[u8],
    counted: bool,
) -> Result<Option<CellAddress>, TxnError> {
    let mut next = root;
    for level in 0..MAX_DEPTH {
        let Some(address) = next else {
            return Ok(None);
        };
        let step = pages.page(address.page(), |page| {
            let node = page.node(address.slot())?;
            Some(match key.cmp(node.key()) {
                Ordering::Equal => None,
                Ordering::Less => Some(node.link(Side::Left).map(|link| link.child)),
                Ordering::Greater => Some(node.link(Side::Right).map(|link| link.child)),
            })
        })?;
        match step.ok_or(NodeError::NoNode { address })? {
            None => return Ok(Some(address)),
            Some(child) => {
                if counted
                    && level == 0
                    && child.is_some()
                    && let Some(stats) = pages.stats()
                {
                    stats.count_keyed_lookups(1);
                }
                next = child;
            }
        }
    }
    match next {
        // The last cell that a search comes to has no child on the side
        // of the key: no node is under it.
        None => Ok(None),
        Some(_) => Err(TxnError::Damaged("a Merk deeper than any tree of nodes")),
    }
}

/// The most cells [`Walked`] keeps, and the most bytes of their keys.
const WALKED_CELLS: usize = 1 << 14;
const WALKED_KEY_BYTES: usize = 1 << 20;

/// The cells that tree pages showed a reader since the pages last changed:
/// the key of each and the child it links on either side, as its cell had
/// them. While nothing changed, a search by key from a root over these
/// cells ([`Walked::find`]) comes to what [`find`] comes to over the
/// pages, and reads no page.
#[derive(Debug, Default)]
pub(crate) struct Walked {
    cells: HashMap<CellAddress, WalkedCell, Mixing>,
    keys: Vec<u8>,
}

#[derive(Debug)]
struct WalkedCell {
    key: (u32, u32),
    links: [Option<CellAddress>; 2],
}

impl Walked {
    /// Keeps the key and the links of the cell of `node`.
    pub(crate) fn note(&mut self, node: &NodeRef<'_>) {
        let address = node.address();
        if self.cells.contains_key(&address) {
            return;
        }
        let key = node.key();
        if self.cells.len() >= WALKED_CELLS || self.keys.len() + key.len() > WALKED_KEY_BYTES {
            self.forget();
            if key.len() > WALKED_KEY_BYTES {
                return;
            }
        }
        let start = self.keys.len() as u32;
        self.keys.extend_from_slice(key);
        let links = [Side::Left, Side::Right].map(|side| node.link(side).map(|link| link.child));
        let cell = WalkedCell {
            key: (start, key.len() as u32),
            links,
        };
        self.cells.insert(address, cell);
    }

    /// Forgets every cell.
    pub(crate) fn forget(&mut self) {
        if !self.cells.is_empty() {
            self.cells.clear();
            self.keys.clear();
        }
    }

    /// What [`find`] answers of `key` from `root`, where every cell the
    /// search comes to is one of these: the cell under the key, or none.
    /// `None` where the search would come to another cell.
    pub(crate) fn find(
        &self,
        root: Option<CellAddress>,
        key: &[u8],
    ) -> Option<Option<CellAddress>> {
        #[cfg(test)]
        if walked_off::OFF.get() {
            return None;
        }
        let mut next = root;
        for _ in 0..MAX_DEPTH {
            let Some(address) = next else {
                return Some(None);
            };
            let cell = self.cells.get(&address)?;
            let (start, len) = (cell.key.0 as usize, cell.key.1 as usize);
            next = match key.cmp(&self.keys[start..start + len]) {
                Ordering::Equal => return Some(Some(address)),
                Ordering::Less => cell.links[0],
                Ordering::Greater => cell.links[1],
            };
        }
        None
    }
}

/// A switch for the tests of what the table of places spares
/// (`txn::tests::places`): while it is held, the cells walked answer no
/// search on this thread, and every read and write that the table does not
/// answer searches.
#[cfg(test)]
pub(crate) mod walked_off {
    use std::cell::Cell;

    thread_local! {
        pub(super) static OFF: Cell<bool> = const { Cell::new(false) };
    }

    /// Holds the switch until the guard is dropped.
    pub(crate) fn hold() -> Guard {
        OFF.set(true);
        Guard(())
    }

    pub(crate) struct Guard(());

    impl Drop for Guard {
        fn drop(&mut self) {
            OFF.set(false);
        }
    }
}

#[cfg(any(test, feature = "held_reads"))]
pub(crate) mod held {
    //! What a transaction's table of places answers of a key
    //! (`super::super::places`) is held, at every answer, to the search
    //! that it stands for ([`find`]): the cell that the key leads to from
    //! the root of its Merk, or none. That is so of a place that is
    //! followed, for a read and for a write, of a key that the table has
    //! with no cell, and of a place that a caller told and a write
    //! follows. A difference panics with both answers. It is so in a test
    //! build of this crate, and in a build with the feature `held_reads`,
    //! by which the tests of another crate hold the answers over their
    //! own calls.
    //!
    //! An evaluation of stale hashes inside a transaction
    //! (`evaluate.rs`) comes to its cells through
    //! the links of their parents and the pointers of their hosts, and
    //! keeps each node it made a hash of in the write set under the
    //! node's key, in the Merk it took the cell to be of. Each such cell
    //! is held to the same search: the key leads to it from the root of
    //! that Merk. And every key the transaction put a node under in the
    //! Merk that was asked for is searched for, with the same search: a
    //! cell with a stale hash is one the call comes to.
    //!
    //! The search of the hold is not counted as a keyed lookup, as that
    //! of [`find`] is. It reads the cells from the root to the key, which
    //! the answer did not: the store counts those reads of pages as it
    //! counts any other, and one that fails ends the call with its error.

    #[cfg(test)]
    use std::cell::Cell;

    use super::*;
    use crate::txn::key::Subtree;

    /// What the table answered.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Answer {
        /// The cell of a place that it kept.
        Kept(CellAddress),
        /// No cell: a search had found none.
        Absent,
        /// The cell of a place that a caller told.
        Told(CellAddress),
        /// The cell of a node that an evaluation made a hash of, which it
        /// keeps in the write set under the node's key.
        Evaluated(CellAddress),
    }

    /// How often an answer of the table was held to the search on this
    /// thread.
    #[cfg(test)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub(crate) struct Compared {
        /// A place that the table kept was followed.
        pub(crate) kept: u64,
        /// The table had the key with no cell.
        pub(crate) absent: u64,
        /// A place that a caller told was followed.
        pub(crate) told: u64,
        /// A node that an evaluation made a hash of was kept in the
        /// write set.
        pub(crate) evaluated: u64,
    }

    #[cfg(test)]
    thread_local! {
        static COMPARED: Cell<Compared> = const {
            Cell::new(Compared {
                kept: 0,
                absent: 0,
                told: 0,
                evaluated: 0,
            })
        };
    }

    /// The counts of this thread since they were last taken.
    #[cfg(test)]
    pub(crate) fn compared() -> Compared {
        COMPARED.replace(Compared::default())
    }

    /// The cell that `key` leads to from `root`: the search of a hold,
    /// which is not counted as a keyed lookup.
    pub(crate) fn sought<P: NodePages>(
        pages: &mut P,
        root: Option<CellAddress>,
        key: &[u8],
    ) -> Result<Option<CellAddress>, TxnError> {
        search(pages, root, key, false)
    }

    /// Holds what the table answered of `key` in the Merk `subtree`,
    /// whose root cell is at `root`, to the search from that root.
    pub(crate) fn to_the_search<P: NodePages>(
        pages: &mut P,
        subtree: &Subtree,
        root: Option<CellAddress>,
        key: &[u8],
        answer: Answer,
    ) -> Result<(), TxnError> {
        let found = search(pages, root, key, false)?;
        let answered = match answer {
            Answer::Kept(at) | Answer::Told(at) | Answer::Evaluated(at) => Some(at),
            Answer::Absent => None,
        };
        let whose = match answer {
            Answer::Evaluated(_) => "an evaluation keeps",
            Answer::Kept(_) | Answer::Told(_) | Answer::Absent => "the table of places answers",
        };
        assert!(
            found == answered,
            "{whose} {answer:?} of the key {key:02x?} in {subtree:?}, and the search from the \
             root {root:?} finds {found:?}",
        );
        #[cfg(test)]
        COMPARED.with(|compared| {
            let mut counts = compared.get();
            match answer {
                Answer::Kept(_) => counts.kept += 1,
                Answer::Absent => counts.absent += 1,
                Answer::Told(_) => counts.told += 1,
                Answer::Evaluated(_) => counts.evaluated += 1,
            }
            compared.set(counts);
        });
        Ok(())
    }
}

/// The handle of the node whose cell is at `address`, as these pages show
/// it.
pub(crate) fn handle_at<P: NodePages>(
    pages: &mut P,
    address: CellAddress,
) -> Result<NodeHandle, TxnError> {
    let handle = pages.page(address.page(), |page| {
        page.node(address.slot()).map(|node| node.handle())
    })?;
    Ok(handle.ok_or(NodeError::NoNode { address })?)
}

/// The cells that the cell at `at` links, on the left and on the right.
pub(crate) fn linked_children<P: NodePages>(
    pages: &mut P,
    at: CellAddress,
) -> Result<[Option<CellAddress>; 2], TxnError> {
    let children = pages.page(at.page(), |page| {
        let node = page.node(at.slot())?;
        Some([Side::Left, Side::Right].map(|side| node.link(side).map(|link| link.child)))
    })?;
    Ok(children.ok_or(NodeError::NoNode { address: at })?)
}

/// The cell that the cell at `parent` links on `side`, if that cell has
/// the key `key`.
pub(crate) fn linked_child<P: NodePages>(
    pages: &mut P,
    parent: CellAddress,
    side: Side,
    key: &[u8],
) -> Result<Option<CellAddress>, TxnError> {
    let child = pages.page(parent.page(), |page| {
        let node = page.node(parent.slot())?;
        Some(node.link(side).map(|link| link.child))
    })?;
    let Some(child) = child.ok_or(NodeError::NoNode { address: parent })? else {
        return Ok(None);
    };
    let same = pages.page(child.page(), |page| {
        page.node(child.slot()).map(|node| node.key() == key)
    })?;
    match same.ok_or(NodeError::NoNode { address: child })? {
        true => Ok(Some(child)),
        false => Ok(None),
    }
}

/// Reads the key of each child of the cell at `at` from the child's cell
/// (`tree-page.md` TP10).
pub(crate) fn child_keys<P: NodePages>(
    pages: &mut P,
    at: CellAddress,
    keys: &mut ChildKeys,
) -> Result<(), TxnError> {
    let children = pages.page(at.page(), |page| {
        let node = page.node(at.slot())?;
        Some([Side::Left, Side::Right].map(|side| (side, node.link(side).map(|link| link.child))))
    })?;
    for (side, child) in children.ok_or(NodeError::NoNode { address: at })? {
        let key = keys.slot(side);
        let Some(address) = child else {
            continue;
        };
        let read = pages.page(address.page(), |page| {
            let child = page.node(address.slot())?;
            key.extend_from_slice(child.key());
            Some(())
        })?;
        read.ok_or(NodeError::NoNode { address })?;
    }
    Ok(())
}

/// The address `handle` names, if the handle is of `lease` and its cell
/// has the key `key`.
pub(crate) fn follow<P: NodePages>(
    pages: &mut P,
    lease: Lease,
    handle: NodeHandle,
    key: &[u8],
) -> Option<CellAddress> {
    if handle.lease() != lease {
        return None;
    }
    let followed = pages.page(handle.page(), |page| {
        let node = page.resolve(handle)?;
        (node.key() == key).then(|| node.address())
    });
    followed.ok().flatten()
}

/// The sink of one private copy: every change the page took is put into
/// the run of that page, which the commit writes to the log
/// (`page-delta.md` PD1).
///
/// A record that gives a cell's field what an earlier record of the run
/// gave it, with nothing in between that the field's bytes depend on, is
/// written over the bytes of the earlier one instead of after the run: the
/// run then takes the page to the same bytes with one record fewer. So it
/// is for a hash ([`Merges::hashes`]) and for the place of a value out of
/// line ([`Merges::places`]).
struct RunSink<'r> {
    run: &'r mut Vec<u8>,
    merges: &'r mut Merges,
    /// The slots whose cells left the page.
    removed: &'r mut Vec<SlotId>,
}

/// Where the fields that a later record of a run may still overwrite are
/// in it ([`RunSink`]).
#[derive(Debug, Default)]
struct Merges {
    /// The hash of the last hash record of each field of a cell, while no
    /// later record set the link of that side or put, replaced or removed
    /// the cell.
    hashes: HashMap<(SlotId, HashField), usize, Mixing>,
    /// The place of the value of a cell, in the last record that gave it a
    /// value out of line, while no later record gave it a value in line or
    /// removed it.
    places: HashMap<SlotId, Place, Mixing>,
}

/// Where a run holds the place of a cell's value out of line.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// In a value record: the 16 bytes of the place.
    Record(usize),
    /// In the cell of an insert or a replace record: the value's length and
    /// the 12 bytes at the end of the cell.
    Cell { len: usize, place: usize },
}

/// Bytes of a record before its fields: the kind and the slot
/// (`page-delta.md` 2.2).
const RECORD_HEADER_LEN: usize = 1 + SlotId::ENCODED_LEN;
/// Bytes of a cell record before the cell: the header and the cell's
/// length, a `u16`.
const CELL_RECORD_HEADER_LEN: usize = RECORD_HEADER_LEN + 2;
/// Where a cell holds the length of its value, a `u32` (`tree-page.md`
/// 2.3). [`RunSink`] checks it against the length the cell decodes to.
const CELL_VALUE_LEN_AT: usize = 4;
/// Bytes of the place of a value out of line at the end of its cell, and
/// in a value record.
const CELL_PLACE_LEN: usize = TreeCell::VALUE_LOCATION_LEN;
const RECORD_PLACE_LEN: usize = ValuePointer::ENCODED_LEN;

impl Merges {
    fn clear(&mut self) {
        self.hashes.clear();
        self.places.clear();
    }

    fn forget(&mut self, slot: SlotId) {
        if !self.hashes.is_empty() {
            for field in HashField::ALL {
                self.hashes.remove(&(slot, field));
            }
        }
        self.places.remove(&slot);
    }
}

impl ChangeSink for RunSink<'_> {
    fn created(&mut self, page: PageId, departures: u64) {
        self.run.clear();
        self.merges.clear();
        DeltaRunWriter::new(page, Some(departures), self.run);
    }

    fn changed(&mut self, _: PageId, change: &Delta<'_>) {
        if let Delta::Remove { slot } = *change {
            self.removed.push(slot);
        }
        let start = self.run.len();
        match *change {
            Delta::Hash { slot, field, hash } => {
                if let Some(&at) = self.merges.hashes.get(&(slot, field)) {
                    self.run[at..at + hash.len()].copy_from_slice(hash);
                    return;
                }
                let at = start + change.encoded_len() - hash.len();
                self.merges.hashes.insert((slot, field), at);
            }
            Delta::Insert { slot, .. } | Delta::Replace { slot, .. } | Delta::Remove { slot } => {
                self.merges.forget(slot);
            }
            Delta::Link { slot, side, .. } => {
                self.merges.hashes.remove(&(slot, HashField::Child(side)));
            }
            Delta::Value {
                slot,
                value: CellValue::Inline(_),
            } => {
                self.merges.places.remove(&slot);
            }
            _ => {}
        }
        change
            .encode_into(self.run)
            .expect("a record that a page took is one a run takes");
        match *change {
            Delta::Insert { slot, cell } | Delta::Replace { slot, cell } => {
                if cell.value_place().is_some() {
                    let len = start + CELL_RECORD_HEADER_LEN + CELL_VALUE_LEN_AT;
                    debug_assert_eq!(
                        self.run[len..len + 4],
                        cell.value_len().to_le_bytes(),
                        "the length of the value is where the cell's layout has it"
                    );
                    let place = self.run.len() - CELL_PLACE_LEN;
                    self.merges.places.insert(slot, Place::Cell { len, place });
                }
            }
            Delta::Value {
                slot,
                value: CellValue::OutOfLine(_) | CellValue::Pending(_),
            } => {
                let new = start + RECORD_HEADER_LEN;
                match self.merges.places.get(&slot) {
                    Some(&Place::Record(at)) => {
                        self.run.copy_within(new..new + RECORD_PLACE_LEN, at);
                        self.run.truncate(start);
                    }
                    Some(&Place::Cell { len, place }) => {
                        self.run.copy_within(new..new + CELL_PLACE_LEN, place);
                        self.run
                            .copy_within(new + CELL_PLACE_LEN..new + RECORD_PLACE_LEN, len);
                        self.run.truncate(start);
                    }
                    None => {
                        self.merges.places.insert(slot, Place::Record(new));
                    }
                }
            }
            _ => {}
        }
    }
}

/// One private copy of a tree page.
#[derive(Debug)]
pub(crate) struct TreeCopy<'s> {
    /// The copy, in the buffer pool.
    pub(crate) frame: PrivateRef<'s>,
    /// Whether the transaction made the page.
    pub(crate) created: bool,
    /// The run of the page: the records that take it from what it was to
    /// what it is, in the order they were made (`DeltaRun`). A copy that is
    /// as the page was has a run with no record.
    pub(crate) run: Vec<u8>,
    /// What a later record may still overwrite in the run ([`RunSink`]).
    merges: Merges,
}

impl TreeCopy<'_> {
    /// Whether the copy is as the page was: its run has no record.
    pub(crate) fn is_unchanged(&self) -> bool {
        self.run.len() <= DeltaRun::HEADER_LEN
    }
}

/// The private tree pages of a write transaction, over the committed pages
/// of its base version (`transactions.md` WT3, WT4).
///
/// - A page is copied when a write first changes it, and from then on no
///   page step changes the page (PV7). A committed page that the
///   transaction frees keeps its copy for the same reason, until the commit
///   frees it.
/// - The id of a page the transaction made is the transaction's until its
///   commit publishes it, or until these pages are given up (ID1).
/// - Every change is told to the copy's run, which is what the commit logs.
pub(crate) struct TreePages<'s> {
    loader: PageLoader<'s>,
    pool: &'s BufferPool,
    ids: &'s PageAllocator,
    owner: OwnerId,
    at: CommitVersion,
    lease: Lease,
    size: PageSize,
    copies: BTreeMap<PageId, TreeCopy<'s>>,
    freed: BTreeMap<PageId, PrivateRef<'s>>,
    /// The ids of pages the transaction made and freed again, or could not
    /// start.
    unused: BTreeSet<PageId>,
    /// The cells of the elements that are marked pending
    /// (`transactions.md` SC9): hosts whose pointers to the roots they
    /// host can be behind, and are not followed (`tree-layout.md` T3).
    /// `lignindb::scope` keeps it.
    pub(crate) behind: HashSet<CellAddress>,
    /// While the pages are made again from the write set: the key of
    /// every element that was marked pending at some point of what is
    /// applied again. A host with one of these keys is taken to be behind,
    /// whichever Merk it is in.
    pub(crate) behind_keys: HashSet<Box<[u8]>>,
    buffers: LoadBuffers,
    /// The counts of the store, if the pages were given them.
    stats: Option<&'s Stats>,
    /// The cells shown since the pages last changed.
    walked: Walked,
    /// The pages made since they were last taken ([`Self::take_made`]).
    made: Vec<PageId>,
    /// The cells the writes took out of each page since this was last
    /// taken ([`Self::take_departed`]).
    departed: HashMap<PageId, Departed, Mixing>,
}

/// The cells that writes took out of one page: its count of departures
/// before the first of them (`tree-page.md` TP7), and the slots that the
/// cells left. Every other cell the page had then is in its slot still.
#[derive(Debug)]
pub(crate) struct Departed {
    pub(crate) before: u64,
    pub(crate) slots: Vec<SlotId>,
}

impl<'s> TreePages<'s> {
    pub(crate) fn new(
        loader: PageLoader<'s>,
        pool: &'s BufferPool,
        ids: &'s PageAllocator,
        owner: OwnerId,
        at: CommitVersion,
        lease: Lease,
        size: PageSize,
    ) -> Self {
        Self {
            loader,
            pool,
            ids,
            owner,
            at,
            lease,
            size,
            copies: BTreeMap::new(),
            freed: BTreeMap::new(),
            unused: BTreeSet::new(),
            behind: HashSet::new(),
            behind_keys: HashSet::new(),
            buffers: LoadBuffers::new(),
            stats: None,
            walked: Walked::default(),
            made: Vec::new(),
            departed: HashMap::default(),
        }
    }

    /// The same pages, which tell `stats` of each search by key that goes
    /// on below the root of a Merk.
    pub(crate) fn counted_in(mut self, stats: &'s Stats) -> Self {
        self.stats = Some(stats);
        self
    }

    /// The lease the pages are read and changed under.
    pub(crate) const fn lease(&self) -> Lease {
        self.lease
    }

    /// Reads and changes the pages under `lease` from here on: every
    /// handle that was issued under another has ended (PN8).
    pub(crate) fn set_lease(&mut self, lease: Lease) {
        self.walked.forget();
        self.departed.clear();
        self.lease = lease;
    }

    /// The cells these pages showed since they last changed.
    pub(crate) fn walked(&self) -> &Walked {
        &self.walked
    }

    /// Takes `walked` as the cells these pages showed: cells of the
    /// committed pages they are laid over, shown under their lease, while
    /// the pages have no copy yet.
    pub(crate) fn adopt_walked(&mut self, walked: Walked) {
        if self.copies.is_empty() && self.freed.is_empty() {
            self.walked = walked;
        }
    }

    /// The ids of the pages made since this was last asked, each under
    /// which a page that a commit freed before can be made anew.
    pub(crate) fn take_made(&mut self) -> std::vec::Drain<'_, PageId> {
        self.made.drain(..)
    }

    /// The cells that the writes took out of their pages since this was
    /// last asked, page by page.
    pub(crate) fn take_departed(&mut self) -> Vec<(PageId, Departed)> {
        match self.departed.is_empty() {
            true => Vec::new(),
            false => self.departed.drain().collect(),
        }
    }

    /// How many private copies the transaction holds: of pages it changed,
    /// made or freed.
    pub(crate) fn copies(&self) -> usize {
        self.copies.len() + self.freed.len()
    }

    fn check_live(&self, page: PageId) -> Result<(), TxnError> {
        if self.freed.contains_key(&page) || self.unused.contains(&page) {
            return Err(TxnError::PageFreed { page });
        }
        Ok(())
    }

    /// The transaction's copy of `page`, made now if it has none.
    fn copy(&mut self, page: PageId) -> Result<&mut TreeCopy<'s>, TxnError> {
        self.check_live(page)?;
        if !self.copies.contains_key(&page) {
            let owner = self.owner;
            // A copy that the pool has under this owner and that these
            // pages do not know was left by somebody else.
            if self.pool.private(owner, page).is_some() {
                return Err(CacheError::AlreadyPrivate { page, owner }.into());
            }
            // What was loaded is held while the copy is made: a page that
            // nothing pins can be evicted before the pool is asked again.
            let mut loaded = None;
            let frame = loop {
                match self.pool.make_private(owner, page, self.at) {
                    Ok(frame) => break frame,
                    Err(miss) => loaded = Some(self.loader.load(miss, &mut self.buffers)?),
                }
            };
            drop(loaded);
            let mut run = Vec::new();
            DeltaRunWriter::new(page, None, &mut run);
            let created = false;
            self.copies.insert(
                page,
                TreeCopy {
                    frame,
                    created,
                    run,
                    merges: Merges::default(),
                },
            );
        }
        Ok(self.copies.get_mut(&page).expect("the copy was just made"))
    }

    /// Gives the pages up: every copy is discarded, and the ids of the
    /// pages the transaction made go back (ID1). This is a rollback, and
    /// what a rebase does before it makes the pages again (WT7).
    ///
    /// Every copy is discarded and every id given back, also if one of
    /// them fails: the first error is returned, what could not be given
    /// back stays, and a later call gives it back.
    pub(crate) fn discard(&mut self) -> Result<(), TxnError> {
        self.walked.forget();
        self.departed.clear();
        let mut result = Ok(());
        let mut keep = |error: TxnError| {
            if result.is_ok() {
                result = Err(error);
            }
        };
        let pool = self.pool;
        self.copies
            .retain(|page, copy| match pool.discard(&copy.frame) {
                Ok(()) => {
                    if copy.created {
                        self.unused.insert(*page);
                    }
                    false
                }
                Err(error) => {
                    keep(error.into());
                    true
                }
            });
        self.freed.retain(|_, copy| match pool.discard(copy) {
            Ok(()) => false,
            Err(error) => {
                keep(error.into());
                true
            }
        });
        let ids = self.ids;
        self.unused.retain(|page| match ids.release(*page) {
            Ok(()) => false,
            Err(error) => {
                keep(error.into());
                true
            }
        });
        result
    }

    /// The copies of the pages the transaction changed or made, in
    /// ascending order of page id: what the commit logs, each with its run.
    pub(crate) fn written(&self) -> impl Iterator<Item = (PageId, &TreeCopy<'s>)> + '_ {
        self.copies.iter().map(|(page, copy)| (*page, copy))
    }

    /// The committed pages the transaction freed, in ascending order.
    pub(crate) fn freed(&self) -> impl Iterator<Item = PageId> + '_ {
        self.freed.keys().copied()
    }

    /// Ends the pages and hands what they hold to the commit.
    pub(crate) fn into_parts(mut self) -> TreeParts<'s> {
        TreeParts {
            written: std::mem::take(&mut self.copies).into_iter().collect(),
            freed: std::mem::take(&mut self.freed).into_iter().collect(),
            unused: std::mem::take(&mut self.unused).into_iter().collect(),
        }
    }
}

/// A transaction that is dropped gives its copies up.
impl Drop for TreePages<'_> {
    fn drop(&mut self) {
        // What the pool will not let go of now cannot be given up later
        // either: nothing is left that could.
        let _ = self.discard();
    }
}

/// What the tree pages of a transaction leave for its commit
/// (`transactions.md` CM3 step 7).
#[derive(Debug)]
pub(crate) struct TreeParts<'s> {
    /// The copies of the pages the transaction changed or made, in
    /// ascending order of page id. One that is as the page was is
    /// discarded, not installed.
    pub(crate) written: Vec<(PageId, TreeCopy<'s>)>,
    /// The copies of the committed pages the transaction freed, each kept
    /// until the commit frees its page.
    pub(crate) freed: Vec<(PageId, PrivateRef<'s>)>,
    /// The ids of the pages the transaction made and freed again.
    pub(crate) unused: Vec<PageId>,
}

impl TreePages<'_> {
    /// Reads the tree page `page`, and tells `read` which page it is
    /// shown: the transaction's copy, or the committed page, and then
    /// with the frame of it, which is held until `read` returns.
    ///
    /// A pending value of a committed page is read from the bytes that
    /// are with that frame (`TreeValues::read_shown`). The page is not
    /// loaded again for it: a page step of write-back can put another
    /// frame in the place of this one meanwhile, since the transaction
    /// has no copy of the page that would hold the step back (PV7).
    pub(crate) fn shown<R>(
        &mut self,
        page: PageId,
        read: impl for<'p> FnOnce(NodePage<'p>, Option<&'p PageRef<'p>>) -> R,
    ) -> Result<R, TxnError> {
        self.shown_walked(page, |page, committed, _| read(page, committed))
    }

    /// The node in the cell at `address`, as [`Self::shown`] shows its
    /// page, which is kept among the cells walked ([`Walked`]).
    pub(crate) fn shown_node<R>(
        &mut self,
        address: CellAddress,
        read: impl for<'p> FnOnce(NodeRef<'p>, Option<&'p PageRef<'p>>) -> R,
    ) -> Result<Option<R>, TxnError> {
        self.shown_walked(address.page(), |page, committed, walked| {
            let node = page.node(address.slot())?;
            walked.note(&node);
            Some(read(node, committed))
        })
    }

    fn shown_walked<R>(
        &mut self,
        page: PageId,
        read: impl for<'p> FnOnce(NodePage<'p>, Option<&'p PageRef<'p>>, &mut Walked) -> R,
    ) -> Result<R, TxnError> {
        self.check_live(page)?;
        match self.copies.get(&page) {
            Some(copy) => {
                let latch = copy.frame.read();
                let page = NodePage::open(&latch, self.lease)?;
                Ok(read(page, None, &mut self.walked))
            }
            None => {
                let frame = self.loader.get(page, self.at, &mut self.buffers)?;
                let page = NodePage::open(&frame, self.lease)?;
                Ok(read(page, Some(&frame), &mut self.walked))
            }
        }
    }
}

impl NodePages for TreePages<'_> {
    fn page<R>(
        &mut self,
        page: PageId,
        read: impl FnOnce(NodePage<'_>) -> R,
    ) -> Result<R, TxnError> {
        self.shown(page, |page, _| read(page))
    }

    fn stats(&self) -> Option<&Stats> {
        self.stats
    }
}

impl Pages for TreePages<'_> {
    fn read<R>(
        &mut self,
        page: PageId,
        read: impl FnOnce(NodePage<'_>) -> R,
    ) -> Result<R, FragmentError> {
        // A write is planned on the pages as they are and then applied, so
        // nothing may change them in between (`lignin_tree::fragment`,
        // "One writer"). What a write reads for its plan is therefore the
        // transaction's own copy: no page step is installed beside a
        // private copy (CL6), where a committed page that is only read can
        // lose the cells of a dropped Merk between the plan and the write.
        let lease = self.lease;
        let copy = self.copy(page).map_err(TxnError::into_pages)?;
        let latch = copy.frame.read();
        let view =
            NodePage::open(&latch, lease).map_err(|error| TxnError::from(error).into_pages())?;
        Ok(read(view))
    }

    fn write<R>(
        &mut self,
        page: PageId,
        change: impl FnOnce(&mut PageMut<'_, '_>) -> Result<R, NodeError>,
    ) -> Result<R, FragmentError> {
        self.walked.forget();
        let (size, lease) = (self.size, self.lease);
        let mut departed = std::mem::take(&mut self.departed);
        let mut removed = Vec::new();
        let written = (|| {
            let copy = self.copy(page).map_err(TxnError::into_pages)?;
            let mut latch =
                (copy.frame.write()).map_err(|error| TxnError::from(error).into_pages())?;
            let mut sink = RunSink {
                run: &mut copy.run,
                merges: &mut copy.merges,
                removed: &mut removed,
            };
            let sink: &mut dyn ChangeSink = &mut sink;
            let mut open = NodePageMut::open(&mut latch, size, lease, sink)?;
            let before = open.view().departures();
            Ok((change(&mut open), before))
        })();
        let (changed, before) = match written {
            Ok(written) => written,
            Err(error) => {
                self.departed = departed;
                return Err(error);
            }
        };
        if !removed.is_empty() {
            let out = departed.entry(page).or_insert_with(|| Departed {
                before,
                slots: Vec::new(),
            });
            out.slots.extend(removed);
        }
        self.departed = departed;
        Ok(changed?)
    }

    fn create(&mut self) -> Result<PageId, FragmentError> {
        self.walked.forget();
        let pages = |error: TxnError| error.into_pages();
        let page = self.ids.allocate().map_err(|error| pages(error.into()))?;
        self.made.push(page);
        let frame = match self.pool.new_private(self.owner, page) {
            Ok(frame) => frame,
            Err(error) => {
                // The id goes back when the pages are given up.
                self.unused.insert(page);
                return Err(pages(error.into()));
            }
        };
        let (created, run) = (true, Vec::new());
        self.copies.insert(
            page,
            TreeCopy {
                frame,
                created,
                run,
                merges: Merges::default(),
            },
        );
        let copy = self.copies.get_mut(&page).expect("the copy was just made");
        let mut latch = (copy.frame.write()).map_err(|error| pages(error.into()))?;
        let mut removed = Vec::new();
        let mut sink = RunSink {
            run: &mut copy.run,
            merges: &mut copy.merges,
            removed: &mut removed,
        };
        let sink: &mut dyn ChangeSink = &mut sink;
        NodePageMut::create(&mut latch, self.size, page, self.lease, sink)?;
        Ok(page)
    }

    fn host_is_behind(&mut self, host: CellAddress) -> bool {
        if self.behind.contains(&host) {
            return true;
        }
        if self.behind_keys.is_empty() {
            return false;
        }
        let keys = &self.behind_keys;
        let copies = &self.copies;
        // The pages are being made again: what was marked when the write
        // was first made is not known by its cell. A host that is taken to
        // be behind and is not keeps its pointers as they are, which is
        // what a write does for a host it cannot tell
        // (`lignin_tree::fragment`). So is a host whose page cannot be
        // read here: this answer cannot fail, and the write that asked
        // reads the page next.
        let marked = |page: NodePage<'_>| {
            (page.node(host.slot())).is_some_and(|node| keys.contains(node.key()))
        };
        match copies.get(&host.page()) {
            Some(copy) => NodePage::open(&copy.frame.read(), self.lease).map_or(true, marked),
            None => (self.loader.get(host.page(), self.at, &mut self.buffers))
                .map_or(true, |frame| {
                    NodePage::open(&frame, self.lease).map_or(true, marked)
                }),
        }
    }

    fn free(&mut self, page: PageId) -> Result<(), FragmentError> {
        self.walked.forget();
        let pages = |error: TxnError| error.into_pages();
        let pool = self.pool;
        let copy = self.copy(page).map_err(pages)?;
        if copy.created {
            // Nobody else has seen the page. Its id stays the
            // transaction's until no rollback can bring the page back.
            pool.discard(&copy.frame)
                .map_err(|error| pages(error.into()))?;
            self.copies.remove(&page);
            self.unused.insert(page);
        } else if let Some(copy) = self.copies.remove(&page) {
            self.freed.insert(page, copy.frame);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
