//! The write transaction and its scope.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use lignin_format::{tree_page::Side, CellAddress, CommitVersion};
use lignin_store::{
    load::LoadBuffers,
    stats::{OpenWrite, Stats},
};
use lignin_tree::{
    directory::{Directory, DirectoryError, MerkId},
    fragment::FragmentError,
    node::{Lease, NodeError, NodeHandle},
    value::{read_placed, read_value, ValueBuf},
};

#[cfg(any(test, feature = "held_reads"))]
use super::pages::held;
use super::{
    check::check,
    commits::Watch,
    error::{BatchError, TxnError, WholeFault},
    frames::{stored_key, Awake, Frames, LeftKeys, Parked, Unbound, Woken},
    key::{Column, KeySet, Subtree, Unit},
    load::{cover, is_load, spill, Loaded},
    opened::{Opened, WrittenBelow},
    pages::{child_keys, find, follow, handle_at, CommittedPages, NodePages, Walked},
    path::WritePath,
    places::{Place, Places},
    reads::{Reads, Since},
    unlinked,
    view::{ChildKeys, FlatKinds, Kinds, NodeRecord, NodeView, SubtreeView},
    write::{Applied, Batch, HostNode, Hosted, MerkWrite, Moving, SubtreeWrite, ValuePut},
    write_set::{EntryId, Mark, NodeValue, Own, OwnSubtree, Restated, Said, WriteSet},
};
use crate::{
    savepoint::Undo,
    scope::table::{MarkKey, Scopes, Who},
    snapshot::{OperationGuard, VersionPin},
};

/// What a write transaction holds at one moment: for whoever bounds its
/// memory, and for the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TxnStats {
    /// The writes in the write set (`transactions.md` ST5).
    pub writes: usize,
    /// The bytes the write set's arenas hold.
    pub write_set_bytes: usize,
    /// How many of the writes a commit outside the transaction has met: the
    /// overlap set (WT7). The transaction's commit fails while it is not
    /// zero (CF2).
    pub overlapped: usize,
    /// The version the private frames are built over, if the transaction
    /// has frames.
    pub base: Option<CommitVersion>,
    /// The version the transaction keeps pinned, if it pins one (PN1).
    pub pinned: Option<CommitVersion>,
    /// The private copies of tree pages the transaction holds in the
    /// buffer pool. They cannot be evicted (WT4).
    pub tree_pages: usize,
    /// The private copies of flat pages it holds.
    pub flat_pages: usize,
    /// The tree pages whose cells hold values out of line that the
    /// transaction's commit writes: its own new values, and those of cells
    /// it carried to another page.
    pub value_pages: usize,
    /// The nodes of its frames that have a stale hash, for an evaluation
    /// that is asked for or for its commit to make. None on existing
    /// GroveVersions.
    pub stale_nodes: usize,
    /// How many times the frames were made again from the write set: after
    /// a commit outside the transaction (WT7), a rollback to a mark, or an
    /// operation that failed half way.
    pub rebuilds: u64,
    /// How many reads of a node went through a handle that was still good
    /// (PN8): no keyed lookup was made for them.
    pub handles_followed: u64,
    /// How many reads of a node that named no handle, or one that had
    /// ended, went to where the transaction last saw the node: no keyed
    /// lookup was made for them either.
    pub places_followed: u64,
    /// How many reads of a node were answered by its key: in the write
    /// set, by a search down from the root of its Merk, or, for a key
    /// that an earlier search found no node under, by what that search
    /// found.
    pub keyed_reads: u64,
    /// How many entries of the subtree directory the transaction opened to
    /// say what it had written below a Merk that a batch of it drops or
    /// clears (`transactions.md` CV9): one for each subtree it asked,
    /// whether to list it in the index of its frames or because the index
    /// lists it under such a Merk (`txn::below`). A test bounds the work
    /// of such batches by it.
    pub below_opened: u64,
}

/// What a transaction keeps between its operations.
struct State<'s> {
    set: WriteSet,
    /// The tree types that keep flat records, as the batch that is being
    /// applied was given them ([`Scope::apply_by_kind`]), and `None`
    /// outside such a call.
    kinds: Option<Kinds>,
    /// The version the write set's kept values are read at (WT3): pinned
    /// from the transaction's first write until the frames are made over
    /// another version, or until the transaction has its own copy of every
    /// committed byte its write set refers to.
    base: Option<VersionPin<'s>>,
    /// The private frames, as they are kept between two operations.
    frames: Option<Parked<'s>>,
    /// The values that the transaction's loads put into the value log,
    /// with the hold on their files (`super::load`): from the first of
    /// them until the write set is empty again, or until the commit takes
    /// them with the frames.
    loaded: Loaded,
    /// The watch on the key sets of the commits: from the transaction's
    /// first write or the first node it is shown, whichever comes first,
    /// until it has no write and remembers no lease.
    watch: Option<Watch<'s>>,
    /// The versions of the leases the transaction has shown nodes under,
    /// and the key sets of the commits it took in since: what a write that
    /// keeps a value is checked against (`super::reads`).
    reads: Reads,
    /// The lease that committed nodes are shown under where they are asked
    /// for as committed ([`Self::committed_node_in`]), and the version it
    /// is for.
    ///
    /// [`Self::committed_node_in`]: WriteTxn::committed_node_in
    committed: Option<(Lease, CommitVersion)>,
    /// The transaction among the open write transactions of the store's
    /// counts, from its first write until its write set is empty again:
    /// while it can hold private copies, and with them the log
    /// (`lignin_store::stats`, "What an operator watches").
    open: Option<OpenWrite<'s>>,
    /// The lease committed pages are read under where the transaction has
    /// no frames, and the version it is for (PN8).
    lease: Lease,
    lease_at: Option<CommitVersion>,
    /// Where the committed nodes are that the transaction found by their
    /// keys while it had no frames, under [`Self::lease`]
    /// (`super::places`). Frames that are made under that lease take it
    /// with them.
    seen: Places,
    /// The committed cells shown under [`Self::lease`] (`pages::Walked`),
    /// which answer a search by key as the committed pages of its version
    /// do.
    walked: Walked,
    /// The subtree directory of the committed version that was read last,
    /// with the subtrees that were opened through it: for the committed
    /// records the transaction reads beside its own.
    directory: Option<Opened>,
    /// What the transaction keeps, where it is served by key, of the
    /// written subtrees that one committed version has below a Merk
    /// ([`WrittenBelow`]): of the version of the batch that asked it
    /// last, and of none before a batch asked.
    written: WrittenBelow,
    /// The version and the number of operations of the write set at which
    /// the frames could not be made: the write set names what the
    /// committed state does not hold.
    stuck: Option<(CommitVersion, usize)>,
    /// The layout that a refusal stopped, where [`Self::stuck`] says that
    /// the frames could not be made: the refusal is told again from here
    /// ([`Self::kept_refusal`]), and the frames are not made again to tell
    /// it.
    stopped: Option<Stopped>,
    /// The subtrees the transaction looked at and found entered with no
    /// root, each with the version of its last such look: what a load
    /// that is refused is dated with ([`WriteTxn::since_look`]). A look
    /// that finds anything else forgets the subtree. At most
    /// [`KEPT_LOOKS`] are kept, none across a write that is taken out of
    /// the write set, which the look may have seen, and none across a
    /// write of the transaction that drops, clears or moves a subtree
    /// ([`forget_looks`]).
    looks: HashMap<Subtree, CommitVersion>,
    /// The scopes that are open, what each has claimed, and the pending
    /// marks (`crate::scope`).
    scopes: Scopes,
    /// For each subtree the transaction has written under: the Merks it
    /// is below in the committed version the transaction last looked at,
    /// or none where that version has not entered it (CF5,
    /// `WriteTxn::meet_below`).
    under: HashMap<Subtree, Option<Vec<MerkId>>>,
    /// What each enter if it is absent that the transaction made stated
    /// of where its subtree hangs (CF5, `WriteTxn::meet_below`).
    above: Vec<Above>,
    /// The commits whose key sets were taken and that were not looked at
    /// for what their drops cover (`WriteTxn::meet_below`): the look that
    /// was owed them failed on a read, and the next one makes it.
    owed: Vec<(CommitVersion, Arc<KeySet>)>,
    /// The next look at what the drops of commits cover fails once it has
    /// read where the subtrees hang, as a read of the directory does: for
    /// a test of a read that fails there.
    #[cfg(test)]
    refuse_look: bool,
    /// The transaction is rolled back where the next read of a record or
    /// a node through a cursor comes to take its lock: for a test of a
    /// rollback by another thread at that moment.
    #[cfg(test)]
    rolls_back: bool,
    /// The version up to which the transaction last took the commits in
    /// ([`WriteTxn::take_in`]), for a test's model of what it saw there.
    #[cfg(all(test, not(loom)))]
    looked: Option<CommitVersion>,
    /// The savepoints that are set, oldest first, each the place of the
    /// write set at which it was set (WT8, `crate::savepoint`).
    savepoints: Vec<Mark>,
    /// The undo scopes that are open, and whether the transaction is
    /// poisoned (`crate::savepoint`).
    undo: Undo,
    buffers: LoadBuffers,
    key: Vec<u8>,
    rebuilds: u64,
    followed: u64,
    placed: u64,
    keyed: u64,
    /// The entries of the directory that were opened to say what the
    /// transaction wrote below a Merk ([`TxnStats::below_opened`]), over
    /// every layout of its frames.
    below_opened: u64,
}

impl State<'_> {
    /// The refusal that stopped the layout of the transaction's writes,
    /// where that layout would be made of what it was made of then
    /// ([`Laid`]): no scope's writes were laid out since, and no mark
    /// changed. `None` where no layout was stopped, and where it would
    /// be another one now.
    fn kept_refusal(&self) -> Option<TxnError> {
        self.stuck?;
        let stopped = self.stopped.as_ref()?;
        let laid = Laid::of(&self.set, &self.scopes, stopped.laid.ops.len());
        let same = laid == stopped.laid;
        same.then(|| refusal_again(&stopped.refusal)).flatten()
    }

    /// Gives up everything a transaction holds beside its write set.
    fn release(&mut self) {
        self.frames = None;
        self.base = None;
        self.stuck = None;
        if self.set.is_empty() {
            self.unwatch();
            self.open = None;
            self.under.clear();
            self.above.clear();
            self.owed.clear();
            // No write is left that could name a value of a load: what the
            // loads put into the value log is dead space from here on.
            self.loaded = Loaded::default();
        }
    }

    /// Gives the watch on the commits up where nothing needs it: the
    /// transaction has no write, remembers no lease, and no read of a
    /// node is under way that a cursor makes of its own version
    /// ([`Reads::any`]). A lease is remembered from when a cursor over
    /// the nodes of a Merk is opened with it ([`WriteTxn::pin_shown`]),
    /// whether or not a node was shown under it since, until the
    /// transaction ends or the key sets it holds reach back to the
    /// lease's version no more ([`Reads::took`]). The handle of a node
    /// that was shown can still come back in a write that keeps the
    /// node's value, and the commits are watched for that: with no
    /// write, for the newest key sets only, which are all that its reads
    /// are dated with ([`Commits`](super::Commits)).
    fn unwatch(&mut self) {
        if !self.set.is_empty() {
            return;
        }
        match &mut self.watch {
            Some(watch) if self.reads.any() => watch.hold_newest(),
            _ => self.watch = None,
        }
    }

    /// Takes the places that the transaction of the commit of `at` kept
    /// ([`Commits::take_handed`](super::Commits::take_handed)), where the
    /// transaction has no write and no frames and has not read `at` yet:
    /// committed pages of `at` are read under a new lease from here on,
    /// which the table is of ([`Places::relet`]).
    fn take_handed(&mut self, path: &WritePath<'_>, at: CommitVersion) {
        if self.lease_at == Some(at) || !self.set.is_empty() || self.frames.is_some() {
            return;
        }
        if let Some((from, mut places)) = path.commits.take_handed(at) {
            self.renew_lease();
            self.lease_at = Some(at);
            places.relet(from, self.lease);
            self.seen = places;
        }
    }

    /// Ends every node handle the transaction issued (PN8).
    fn renew_lease(&mut self) {
        self.lease = Lease::take();
        self.lease_at = None;
        self.walked.forget();
    }

    /// Ends the transaction's writes: the write set, the savepoints, and
    /// everything that is held for them (WT9).
    ///
    /// The handles of the nodes it showed end with it, and it forgets when
    /// it showed them: a write that keeps a value by a handle of a lease
    /// it has shown no node under since is taken to be met
    /// (`super::reads`). That holds of the lease of a cursor too, also
    /// while a read of a node that the cursor makes of its own version
    /// is under way: such a read dates the lease when it finds a node,
    /// and again when it ends, if it found one ([`Reads::ended`]). The
    /// key sets that the transaction holds are not given up at its end
    /// while such a read is under way ([`Reads::clear`]).
    fn end(&mut self) {
        self.set.clear();
        self.savepoints.clear();
        self.undo = Undo::default();
        self.scopes.clear_marks();
        self.reads.clear();
        self.looks.clear();
        self.stopped = None;
        self.committed = None;
        self.release();
        self.renew_lease();
    }

    /// The place after the transaction's last write, and after the last
    /// change of its pending marks.
    fn mark(&self) -> Mark {
        let mut mark = self.set.mark();
        mark.pending = self.scopes.marks_len();
        mark
    }

    /// Forgets what the enters of operations noted that the write set
    /// has no more.
    fn forget_above(&mut self) {
        (self.above).retain(|above| self.set.has_op(above.serial));
    }

    /// Takes out the writes after `mark`, and says whether `mark` is a
    /// place of the write set still.
    fn rewind(&mut self, mark: Mark) -> bool {
        if !self.set.holds(mark) {
            return false;
        }
        // The pending marks that were set or taken off after the mark go
        // with the writes after it (WT8). The frames know the cells of the
        // marked elements, so they are made again with them.
        let marks = self.scopes.rewind_marks(mark.pending);
        self.looks.clear();
        if self.set.rewind(mark) || marks {
            // The frames are made again from what is left, over the latest
            // version of that moment (WT8). The base stays pinned until
            // then: what is left may keep committed values.
            self.frames = None;
            self.stuck = None;
            self.renew_lease();
            self.forget_above();
            if self.set.is_empty() {
                self.release();
            }
        }
        true
    }
}

/// What a read of the transaction's own node is given beside the key.
enum Beside<'c> {
    /// A handle of the node, which is followed while it is good (PN8).
    Hint(Option<NodeHandle>),
    /// Where the keys of the children of a cell go, for a cursor that
    /// reads them with the node.
    Children(Option<&'c mut ChildKeys>),
}

/// What a batch keeps of the committed state, and what is known of the
/// reads it kept it from (`transactions.md` CF2a; `crate::txn`, "A kept
/// value and the read it is of").
///
/// The places are those of the batch's nodes among the entries the write
/// set makes of it: the nodes and then the deletes of each Merk, in order.
struct Kept<'b> {
    /// The nodes whose kept value a commit outside the transaction wrote
    /// since its writer read it, or may have: their entries are met.
    met: Vec<(EntryId, Unit, &'b [u8])>,
    /// The first node that keeps a value and names no read, where the
    /// transaction has no write of the key: with a node there, the batch
    /// is refused for it, and with none for a value that is not there.
    unread: Option<(EntryId, Subtree, &'b [u8])>,
}

impl<'b> Kept<'b> {
    /// Looks at every node of `batch` that keeps its value, for a write at
    /// the version `at` that has taken in every commit up to it. `current`
    /// is the lease a handle of the operation's own view is of.
    ///
    /// A keep whose handle is of `current` costs one comparison: no commit
    /// was taken in since its node was read. Only the others are looked up.
    fn of(
        set: &WriteSet,
        reads: &Reads,
        at: CommitVersion,
        current: Lease,
        batch: &Batch<'b>,
    ) -> Self {
        let mut kept = Self {
            met: Vec::new(),
            unread: None,
        };
        let mut entry: EntryId = 0;
        for merk in batch.merks {
            let unit = Unit::data(merk.subtree);
            for node in merk.nodes {
                entry += 1;
                let lease = node.at.map(|handle| handle.lease());
                if node.value != ValuePut::Keep || lease == Some(current) {
                    continue;
                }
                let since = lease.map(|lease| reads.since(lease, at, unit, node.key));
                if since == Some(Since::Unwritten) || batch.leaves(merk.subtree) {
                    // What the batch itself drops or clears has no value:
                    // it is refused for that where it is applied.
                    continue;
                }
                match (set.own(unit, node.key), since) {
                    // The committed value, and no read of it is named.
                    (Own::Unwritten, None) => {
                        _ = kept
                            .unread
                            .get_or_insert((entry - 1, merk.subtree, node.key))
                    }
                    // The committed value, which a commit wrote since the
                    // read that is named, or may have.
                    (Own::Unwritten, Some(_)) => kept.met.push((entry - 1, unit, node.key)),
                    // The transaction wrote the node and stated no value
                    // for it: it has the committed value still, and the
                    // read that is named is as far back as any.
                    (Own::Node(id), Some(_)) if !set.states_value(id) => {
                        kept.met.push((entry - 1, unit, node.key))
                    }
                    // A value the transaction stated is its own to keep.
                    // A node it wrote before is shown to it as its record,
                    // which has no handle: a keep that names none is of
                    // that record, which is there only since the write
                    // that the conflict rule looks from. What it deleted
                    // has no value, and is refused where it is applied.
                    _ => {}
                }
            }
            entry += merk.removed.len() as EntryId;
        }
        kept
    }
}

/// How many subtrees one inside the other the hosts of a transaction's own
/// subtrees are followed through: the depth the directory takes.
const MAX_DEPTH: usize = 1 << 16;

/// One operation of a transaction: its guard, and the one version it reads
/// committed records at (RD4).
struct Op<'s> {
    guard: OperationGuard<'s>,
    at: CommitVersion,
}

/// What a cursor brings to a call into its transaction.
pub(crate) struct Pinned<'a, 's> {
    /// The subtree directory of the version the cursor reads, which the
    /// cursor keeps from call to call.
    pub(crate) opened: &'a mut Option<Opened>,
    /// The guard of the cursor's operation.
    pub(crate) guard: &'a OperationGuard<'s>,
    /// The version the cursor reads.
    pub(crate) at: CommitVersion,
    /// The answer the cursor has of its committed side: the count of
    /// [`WriteSet::left`] it is of, and whether the side is read. It is
    /// asked again once the count is another.
    pub(crate) seen: Option<(u64, bool)>,
    /// The lease under which a cursor over the nodes of a Merk reads the
    /// nodes of its own version.
    pub(crate) lease: Option<Lease>,
}

/// Says whether the subtree of a read is of a tree that keeps its data as
/// flat records ([`WriteTxn::keeps_flat`]), where the read comes to a flat
/// record under its key.
type Kind<'k, 's> = &'k mut dyn FnMut(&WriteTxn<'s>, &mut State<'s>) -> Result<bool, TxnError>;

/// What a cursor has as its committed side
/// ([`WriteTxn::committed_side`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sided {
    /// The count of [`WriteSet::left`] that the answer is of.
    pub(crate) left: u64,
    /// Whether the side is read.
    pub(crate) reads: bool,
    /// The prefix it is read under, where that was asked again.
    pub(crate) under: Option<Subtree>,
}

/// Whether `error` says that a batch names what is not there: the tree
/// pages or the subtree directory refused it, and no page is damaged.
fn is_refusal(error: &TxnError) -> bool {
    match error {
        TxnError::Batch(_)
        | TxnError::Fragment(FragmentError::Write(_) | FragmentError::NoRoom { .. }) => true,
        TxnError::Directory(error) => !matches!(
            error,
            DirectoryError::Flat(_) | DirectoryError::Damaged { .. }
        ),
        _ => false,
    }
}

/// What a layout is made of beside the version it is made over and the
/// operations themselves ([`WriteTxn::build`]): which of the operations
/// are laid out, and the marks of the scopes.
#[derive(Debug, PartialEq, Eq)]
struct Laid {
    /// For each operation, whether it is laid out.
    ops: Vec<bool>,
    /// [`Scopes::ever_marked`].
    ever_marked: BTreeSet<MarkKey>,
    /// [`Scopes::laid_marks`].
    marks: BTreeSet<MarkKey>,
}

impl Laid {
    /// Of the first `ops` operations of `set`.
    fn of(set: &WriteSet, scopes: &Scopes, ops: usize) -> Self {
        Self {
            ops: (0..ops.min(set.ops())).map(|op| set.laid(op)).collect(),
            ever_marked: scopes.ever_marked(),
            marks: scopes.laid_marks(),
        }
    }
}

/// A layout that a refusal stopped ([`State::stopped`]).
#[derive(Debug)]
struct Stopped {
    /// A copy of the refusal ([`refusal_again`]).
    refusal: TxnError,
    /// What the layout was made of.
    laid: Laid,
}

/// A copy of `error` where it is a refusal ([`is_refusal`]): the one that
/// stops a layout is kept and told again, to a read or a write that a move
/// decides and to a commit, without the frames being made again for it.
fn refusal_again(error: &TxnError) -> Option<TxnError> {
    use DirectoryError as D;
    let directory = |refused: &DirectoryError| {
        Some(match *refused {
            D::Flat(_) | D::Damaged { .. } => return None,
            D::Exists { prefix } => D::Exists { prefix },
            D::NotFound { prefix } => D::NotFound { prefix },
            D::NoParent { parent } => D::NoParent { parent },
            D::HostTaken { parent, position } => D::HostTaken { parent, position },
            D::Inside { prefix } => D::Inside { prefix },
            D::NoHost { prefix } => D::NoHost { prefix },
            D::Unnamed { prefix } => D::Unnamed { prefix },
            D::NotEmpty { prefix } => D::NotEmpty { prefix },
            D::UnknownRoot { address } => D::UnknownRoot { address },
            D::RootTaken { address } => D::RootTaken { address },
            D::Twice { prefix } => D::Twice { prefix },
            D::TooLong { what, len } => D::TooLong { what, len },
            D::TooDeep => D::TooDeep,
            D::IdsExhausted => D::IdsExhausted,
            D::InUse { prefix } => D::InUse { prefix },
            D::Nested { id } => D::Nested { id },
            D::NotDropped { id } => D::NotDropped { id },
        })
    };
    match error {
        TxnError::Batch(refused) => Some(TxnError::Batch(refused.clone())),
        TxnError::Fragment(FragmentError::Write(refused)) => {
            Some(TxnError::Fragment(FragmentError::Write(*refused)))
        }
        TxnError::Fragment(FragmentError::NoRoom { page }) => {
            Some(TxnError::Fragment(FragmentError::NoRoom { page: *page }))
        }
        TxnError::Directory(refused) => directory(refused).map(TxnError::Directory),
        _ => None,
    }
}

/// Where an enter if it is absent put its subtree, as the transaction
/// had the subtrees when it made the enter.
#[derive(Debug)]
struct Above {
    /// The serial of the operation that made the enter.
    serial: u64,
    subtree: Subtree,
    /// The subtrees that the host the enter states was in or below, by
    /// their names, the nearest first.
    names: Vec<Subtree>,
}

/// How a transaction with no frames has a subtree once the operations of
/// its write set before one are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// It has none: it dropped the subtree, alone or with one above it
    /// that it had written under, and has not entered it since.
    Gone,
    /// The one the committed version has, if that has one: no write of
    /// the transaction made the subtree.
    Committed,
    /// Its own, which its operation of this number entered.
    Own(usize),
}

/// An answer of [`ByKey`], or the standing it rests on that is not worked
/// out yet: of a subtree, once the operations before one are made.
enum Step<T> {
    Done(T),
    Needs((Subtree, usize)),
}

/// What a write set says of the subtrees over one committed version, for
/// a transaction that has no frames to ask, and for a scope whose writes
/// are kept in the write set beside them.
///
/// **A subtree is the committed one, the transaction's own, or gone**
/// ([`Standing`]). An enter of a subtree that is new makes it the
/// transaction's own. An enter if it is absent
/// ([`SubtreeWrite::EnterIfAbsent`]) does so where the subtree was not
/// there before it: the transaction had dropped it, a subtree above it had
/// left since it was entered, or the committed version does not have it.
/// The drops and the clears of the operation's own batch come before its
/// enter. Where the subtree was there, it stays the one it was, whatever
/// the enter states of it: by key no write to a subtree is judged
/// ([`SubtreeWrite`]).
///
/// **Where a subtree hangs follows from which one it is.** The
/// transaction's own hangs on the host that the enter which made it
/// states, and the committed one where the committed directory has it.
///
/// **One answer can rest on another**: what a subtree is on what its host
/// was when the subtree was entered, up a line of hosts. An answer that
/// another rests on is worked out first and kept, one after another and
/// not one inside another, so a line as long as the directory takes
/// (`MAX_DEPTH`) is followed.
struct ByKey<'a, 's> {
    path: &'a WritePath<'s>,
    guard: &'a OperationGuard<'s>,
    set: &'a WriteSet,
    opened: &'a mut Opened,
    /// What was worked out already, by subtree and operation.
    stands: HashMap<(Subtree, usize), Standing>,
}

impl<'a, 's> ByKey<'a, 's> {
    /// The answers of `set` over the committed version `at`, whose
    /// directory is kept in `slot`.
    fn new(
        path: &'a WritePath<'s>,
        guard: &'a OperationGuard<'s>,
        at: CommitVersion,
        set: &'a WriteSet,
        slot: &'a mut Option<Opened>,
    ) -> Result<Self, TxnError> {
        Ok(Self {
            opened: Opened::at(slot, path, guard, at)?,
            path,
            guard,
            set,
            stands: HashMap::new(),
        })
    }

    /// How the transaction has `subtree` once its operations before `end`
    /// are made. A subtree that it entered and wrote nothing into is its
    /// own here also where a subtree above it left since: no drop names
    /// it, and [`Self::below`] says whether one took it.
    fn standing(&mut self, subtree: Subtree, end: usize) -> Result<Standing, TxnError> {
        if let Some(stands) = self.stands.get(&(subtree, end)) {
            return Ok(*stands);
        }
        // What is asked, and under it what each answer waits for. An
        // answer waits only for answers of fewer operations, so the line
        // ends. An answer that waits for none is given at once.
        let mut wanted = match self.try_standing(subtree, end)? {
            Step::Done(stands) => {
                self.stands.insert((subtree, end), stands);
                return Ok(stands);
            }
            Step::Needs(first) => vec![(subtree, end), first],
        };
        while let Some(&(subtree, end)) = wanted.last() {
            if self.stands.contains_key(&(subtree, end)) {
                wanted.pop();
                continue;
            }
            match self.try_standing(subtree, end)? {
                Step::Done(stands) => {
                    self.stands.insert((subtree, end), stands);
                    wanted.pop();
                }
                Step::Needs(first) => wanted.push(first),
            }
        }
        Ok(self.stands[&(subtree, end)])
    }

    /// [`Self::standing`], from the answers that are worked out.
    fn try_standing(&mut self, subtree: Subtree, end: usize) -> Result<Step<Standing>, TxnError> {
        let set = self.set;
        let Said { base, if_absent } = set.subtree(&subtree, end);
        let mut stands = match base {
            OwnSubtree::Gone => Standing::Gone,
            OwnSubtree::Entered { op, .. } => Standing::Own(op),
            OwnSubtree::Unwritten { .. } => Standing::Committed,
        };
        for (_, at) in if_absent.iter().rev() {
            // Whether the subtree was there when the operation `at` came
            // to its enters: the leaves of that operation come first.
            let there = match stands {
                Standing::Own(since) => {
                    let left = set.left_in(since + 1..at + 1);
                    left.is_empty()
                        || match self.try_below(subtree, &left, Some((since, at + 1)))? {
                            Step::Done(gone) => !gone,
                            Step::Needs(first) => return Ok(Step::Needs(first)),
                        }
                }
                Standing::Committed => {
                    let left = set.taking_in(0..at + 1);
                    let entered = (self.opened.root(self.path, self.guard, &subtree)?).is_some();
                    entered && !(self.opened).below_taken(self.path, self.guard, &subtree, &left)?
                }
                Standing::Gone => false,
            };
            if !there {
                stands = Standing::Own(*at);
            }
        }
        Ok(Step::Done(stands))
    }

    /// Whether `subtree` is below one of `leaving`: by the hosts of the
    /// subtrees that are the transaction's own, and by the committed
    /// directory from the first that is the committed one.
    ///
    /// With `since`, `subtree` is the transaction's own, entered in the
    /// first of the two operations, and `leaving` left in the operations
    /// after it and before the second. A host that was entered again in
    /// them, as a subtree that is new, left in between, with what it
    /// hosted, whatever it is below now: a subtree is entered so only
    /// after it left. Each host is taken as it stood when the subtree it
    /// hosts was entered: one that was entered again later, if it was
    /// absent, left with a subtree above it, which is found from where it
    /// hung then. With no `since`, `subtree` is taken as it stands after
    /// every operation.
    ///
    /// That holds for the write sets the frames take. One answer is not
    /// the frames': a clear of a Merk with no node leaves the directory as
    /// it is, and here it takes what the transaction entered below that
    /// Merk. An element hosts a subtree, so no writer of a grove enters
    /// one below a Merk with no node.
    fn below(
        &mut self,
        subtree: Subtree,
        leaving: &[Subtree],
        since: Option<(usize, usize)>,
    ) -> Result<bool, TxnError> {
        loop {
            match self.try_below(subtree, leaving, since)? {
                Step::Done(below) => return Ok(below),
                Step::Needs((host, end)) => drop(self.standing(host, end)?),
            }
        }
    }

    /// [`Self::below`], from the answers that are worked out.
    fn try_below(
        &mut self,
        subtree: Subtree,
        leaving: &[Subtree],
        since: Option<(usize, usize)>,
    ) -> Result<Step<bool>, TxnError> {
        let set = self.set;
        let again = |host: &Subtree| {
            since.is_some_and(|(entered, end)| set.enters_anew(host, entered + 1..end))
        };
        let (mut at, mut end) = (subtree, set.ops());
        let mut stands = match since {
            Some((entered, _)) => Some(Standing::Own(entered)),
            None => self.stands.get(&(subtree, end)).copied(),
        };
        for _ in 0..MAX_DEPTH {
            let entered = match stands {
                None => return Ok(Step::Needs((at, end))),
                Some(Standing::Gone) => return Ok(Step::Done(false)),
                Some(Standing::Committed) => {
                    let below = (self.opened).below(self.path, self.guard, &at, leaving)?;
                    return Ok(Step::Done(below));
                }
                Some(Standing::Own(entered)) => entered,
            };
            let Some(host) = set.host_in(&at, entered) else {
                return Ok(Step::Done(false));
            };
            if leaving.contains(&host) || again(&host) {
                return Ok(Step::Done(true));
            }
            (at, end) = (host, entered + 1);
            stands = self.stands.get(&(at, end)).copied();
        }
        Ok(Step::Done(false))
    }

    /// Those of the subtrees the set has an entry under that are below
    /// one of `leaving`, the subtrees that a batch drops or clears, and
    /// are none of them: each as [`Self::below`] says of it where it is
    /// taken as it stands after every operation, in the order of the
    /// prefixes.
    ///
    /// **Which subtrees are asked.** A written subtree that is below a
    /// subtree of `leaving` stands as the transaction's own or as the
    /// committed one. Where it is the transaction's own, an operation of
    /// the set enters it. Where it is the committed one, its entry of the
    /// version has, among the ids of the Merks it is below, the id of the
    /// Merk that the version has under a subtree of `leaving`
    /// ([`Opened::below_taken`]), and the list of the version, which the
    /// transaction keeps in `written`, has it under that id
    /// ([`WrittenBelow`]).
    /// So [`Self::below`] is asked of two kinds of subtrees outside
    /// `leaving`: every one that the set enters and has an entry under
    /// ([`WriteSet::entered`]), however it stands, and every one that the
    /// list has under the id of such a Merk. They can be all the written
    /// subtrees.
    ///
    /// **The list is brought up to date first.** It is begun again where
    /// it is of another version than the one this reads, and where an
    /// operation was taken out of the set since it was begun. The
    /// subtrees that were put off, and those that the set has numbered
    /// since the list took its count, are asked: one that `leaving` names
    /// is put off, one that stands as the committed one is opened and
    /// listed under what its entry says, and any other is left out. A
    /// read that fails there ends the call, and the list has taken
    /// nothing of the subtrees that were asked at this call.
    ///
    /// **What is asked of the directory.** Where the walk over every
    /// written subtree answers (`Self::cut_by_every_written`: `below` of
    /// each written subtree outside `leaving`, in the order of the
    /// prefixes), every entry that this asks for is one that the walk
    /// asks for at the same call. So a call that the walk answers is
    /// answered here. Where a read fails, the two can end at different
    /// entries: this asks in another order, and the walk ends at its
    /// first read that fails.
    ///
    /// Entries are asked for in three places. Bringing the list up to
    /// date asks how a written subtree outside `leaving` stands, and
    /// opens one that stands as the committed one: the walk does both
    /// for that subtree. The ids of the Merks under `leaving` are looked
    /// up only where a subtree of [`WrittenBelow::standing`] outside
    /// `leaving` still stands as the committed one, which is asked of
    /// them until one does, and those that do not are forgotten: for
    /// such a subtree the walk opens every subtree of `leaving`. And
    /// `below` of each subtree that is asked makes the reads it makes in
    /// the walk, which can open the hosts of a subtree that is the
    /// transaction's own and the subtrees of `leaving`, whatever the
    /// list holds.
    ///
    /// A written subtree that is asked nothing here has no read made for
    /// it: a read that the walk makes for it, and that fails, ends the
    /// call of the walk and not this one.
    fn cut(
        &mut self,
        written: &mut WrittenBelow,
        leaving: &[Subtree],
    ) -> Result<Vec<Subtree>, TxnError> {
        #[cfg(any(test, feature = "held_reads"))]
        self.opened.note_asked();
        let cut = self.cut_listed(written, leaving);
        #[cfg(any(test, feature = "held_reads"))]
        {
            let asked = self.opened.asked();
            if let Ok(cut) = &cut {
                self.held_to_every_written(leaving, cut, &asked)?;
            }
        }
        cut
    }

    /// What [`Self::cut`] answers, before it is held to the walk over
    /// every written subtree.
    fn cut_listed(
        &mut self,
        written: &mut WrittenBelow,
        leaving: &[Subtree],
    ) -> Result<Vec<Subtree>, TxnError> {
        let (set, end) = (self.set, self.set.ops());
        let at = Some(self.opened.version());
        if written.at != at || written.taken_out != set.taken_out() {
            *written = WrittenBelow {
                at,
                taken_out: set.taken_out(),
                ..WrittenBelow::default()
            };
        }
        // What is asked, each with how the list takes it: `None` for one
        // that is put off, `Some(None)` for one that does not stand as
        // the committed one, and otherwise the ids of the Merks that the
        // version has it below.
        let mut asked = Vec::new();
        let put_off = written.list.again().into_iter();
        for subtree in put_off.chain(set.written_after(written.list.taken())) {
            let listed = match leaving.contains(&subtree) {
                true => None,
                false => Some(match self.standing(subtree, end)? {
                    Standing::Committed => {
                        let above = self.opened.lineage(self.path, self.guard, &subtree)?;
                        Some(above.unwrap_or_default())
                    }
                    Standing::Gone | Standing::Own(_) => None,
                }),
            };
            asked.push((subtree, listed));
        }
        for (subtree, listed) in asked {
            match listed {
                None => {
                    written.list.list(subtree, std::iter::empty());
                    written.list.ask_again(&subtree);
                }
                Some(None) => written.list.forget(&subtree),
                Some(Some(above)) => {
                    written.list.list(subtree, above.into_iter());
                    written.standing.insert(subtree);
                }
            }
        }
        written.list.take(set.first_writes());

        // Whether a written subtree outside `leaving` stands as the
        // committed one: those that stood so are asked until one does.
        let stands = loop {
            let outside = |subtree: &&Subtree| !leaving.contains(subtree);
            let Some(subtree) = written.standing.iter().find(outside).copied() else {
                break false;
            };
            if self.standing(subtree, end)? == Standing::Committed {
                break true;
            }
            written.standing.remove(&subtree);
            written.list.forget(&subtree);
        };
        let mut ask = BTreeSet::new();
        if stands {
            for left in leaving {
                if let Some(id) = self.opened.id(self.path, self.guard, left)? {
                    ask.extend(written.list.under(id));
                }
            }
        }
        ask.extend(set.entered().filter(|entered| set.writes_under(entered)));
        let mut cut = Vec::new();
        for subtree in ask {
            if leaving.contains(&subtree) {
                continue;
            }
            #[cfg(test)]
            cut_held::asked();
            if self.below(subtree, leaving, None)? {
                cut.push(subtree);
            }
            if self.stands.get(&(subtree, end)) != Some(&Standing::Committed) {
                written.standing.remove(&subtree);
                written.list.forget(&subtree);
            }
        }
        Ok(cut)
    }
}

/// [`ByKey::cut`] is held, at every call, to the answer that asks every
/// subtree the set has an entry under, in a test build of this crate and
/// in a build with the feature `held_reads`. A read of the directory
/// that fails ends the call with its error before anything is compared.
#[cfg(any(test, feature = "held_reads"))]
impl ByKey<'_, '_> {
    /// [`Self::cut`] by every subtree the set has an entry under: each
    /// that is none of `leaving` is asked whether it is below one.
    fn cut_by_every_written(&mut self, leaving: &[Subtree]) -> Result<Vec<Subtree>, TxnError> {
        let set = self.set;
        let mut cut = Vec::new();
        for written in set.written().filter(|written| !leaving.contains(written)) {
            if self.below(written, leaving, None)? {
                cut.push(written);
            }
        }
        Ok(cut)
    }

    /// Holds `cut`, which [`Self::cut`] answered after it asked for the
    /// entries of `asked`, to [`Self::cut_by_every_written`]: the two
    /// answer the same, and the walk asks for every entry of `asked`.
    /// How the subtrees stand is worked out again for the walk, so that
    /// what it asks for is all that it rests on.
    fn held_to_every_written(
        &mut self,
        leaving: &[Subtree],
        cut: &[Subtree],
        asked: &[Subtree],
    ) -> Result<(), TxnError> {
        self.stands.clear();
        self.opened.note_asked();
        let by_every = self.cut_by_every_written(leaving);
        let asked_by_every: HashSet<Subtree> = self.opened.asked().into_iter().collect();
        let by_every = by_every?;
        assert_eq!(
            cut, by_every,
            "the written subtrees below {leaving:?}: by the list of the version, and by every \
             written subtree"
        );
        let alone: Vec<&Subtree> = (asked.iter())
            .filter(|asked| !asked_by_every.contains(asked))
            .collect();
        assert!(
            alone.is_empty(),
            "the entries of {alone:?} were asked for by the list of the version alone, for a batch \
             that takes {leaving:?}"
        );
        #[cfg(test)]
        {
            let outside = |written: &Subtree| !leaving.contains(written);
            cut_held::count(self.set.written().filter(outside).count(), cut.len());
        }
        Ok(())
    }
}

/// What the calls of [`ByKey::cut`] on this thread asked, for a test.
#[cfg(test)]
pub(crate) mod cut_held {
    use std::cell::Cell;

    /// The calls that were held, on this thread.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub(crate) struct Compared {
        /// Every call that was held.
        pub(crate) calls: u64,
        /// The subtrees that were asked whether they are below: in the
        /// calls that were held, and in a call that a read which failed
        /// ended, which is none of `calls`.
        pub(crate) asked: u64,
        /// The subtrees that the walk over every written subtree asked
        /// that of: those the set had an entry under, outside what the
        /// batch took.
        pub(crate) written: u64,
        /// The subtrees that were found below.
        pub(crate) found: u64,
    }

    thread_local! {
        static COMPARED: Cell<Compared> = const {
            Cell::new(Compared {
                calls: 0,
                asked: 0,
                written: 0,
                found: 0,
            })
        };
    }

    pub(super) fn asked() {
        let mut compared = COMPARED.get();
        compared.asked += 1;
        COMPARED.set(compared);
    }

    pub(super) fn count(written: usize, found: usize) {
        let mut compared = COMPARED.get();
        compared.calls += 1;
        compared.written += written as u64;
        compared.found += found as u64;
        COMPARED.set(compared);
    }

    /// What was held on this thread since this was last asked.
    pub(crate) fn compared() -> Compared {
        COMPARED.replace(Compared::default())
    }
}

/// A write transaction (`transactions.md` section 7).
///
/// - **It reads its own writes, and for everything else the latest
///   committed state at the moment of each read** (RD3). It has no
///   snapshot: a commit made outside it while it is open is seen by its
///   next read of every key it has not written.
/// - **Its write set is the truth** (WT3). Its private frames, in the
///   buffer pool, are derived from it and are made again whenever a commit
///   lands outside it (WT7), and after a rollback to a mark.
/// - **Nobody else sees its writes** (RD8): they are in private copies and
///   in its own memory until a commit installs them.
/// - **It holds no page while it has written nothing** (PN1), and dropping
///   it is a rollback (WT9). Once it has been shown a node it watches the
///   commits, for a write that keeps the node's value (`crate::txn`, "A
///   kept value and the read it is of").
///
/// It is shared between threads (WT11). Its writes go through a [`Scope`];
/// reads may also be made outside one. Each call is one operation (RD4)
/// and holds the transaction's own lock for its length.
pub struct WriteTxn<'s> {
    path: WritePath<'s>,
    state: Mutex<State<'s>>,
}

const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    fn moved<T: Send>() {}
    shared::<WriteTxn<'static>>();
    moved::<Scope<'static, 'static>>();
};

/// How many looks at subtrees a transaction remembers
/// ([`State::looks`]). A transaction that looks at more subtrees with no
/// root than this forgets the earlier looks: a load that such a look
/// would have dated is refused as it is with no look.
const KEPT_LOOKS: usize = 1_024;

/// Notes that the transaction was shown `view` of `subtree` at the
/// version `at`: a look that a later load into the subtree is dated with
/// where it shows the subtree entered with no root, and that forgets the
/// subtree otherwise.
fn note_look(
    looks: &mut HashMap<Subtree, CommitVersion>,
    subtree: Subtree,
    at: CommitVersion,
    view: Option<&SubtreeView<'_>>,
) {
    if !view.is_some_and(|view| view.root_key.is_none()) {
        looks.remove(&subtree);
        return;
    }
    if looks.len() >= KEPT_LOOKS && !looks.contains_key(&subtree) {
        looks.clear();
    }
    looks.insert(subtree, at);
}

/// Forgets every look where `batch`, which the write set has just taken,
/// drops, clears or moves a subtree: what leaves with such a write is the
/// directory's to say, so a refusal of a load after it may be the
/// transaction's own doing, and no look tells it as a conflict (LD6). A
/// drop of a subtree if it is entered is such a write where it took its
/// subtree, which `took` names, and none where it took nothing.
fn forget_looks(looks: &mut HashMap<Subtree, CommitVersion>, batch: &Batch<'_>, took: &[Subtree]) {
    let leaves = |write: &SubtreeWrite<'_>| match write {
        SubtreeWrite::DropIfEntered { subtree, .. } => took.contains(subtree),
        other => other.leaves(),
    };
    if batch.subtrees.iter().any(leaves) || batch.moves().next().is_some() {
        looks.clear();
    }
}

/// A subtree that is entered once the subtrees of a batch have left and
/// are entered ([`WriteTxn::entered_after`]).
#[derive(Debug, Clone, Copy)]
struct Entered {
    /// Whether the batch itself enters it: its Merk has no node then,
    /// whatever was under its prefix before.
    by_the_batch: bool,
}

impl<'s> WriteTxn<'s> {
    pub(crate) fn new(path: WritePath<'s>) -> Self {
        Self {
            path,
            state: Mutex::new(State {
                set: WriteSet::new(),
                kinds: None,
                base: None,
                frames: None,
                loaded: Loaded::default(),
                watch: None,
                reads: Reads::default(),
                committed: None,
                open: None,
                lease: Lease::take(),
                lease_at: None,
                seen: Places::default(),
                walked: Walked::default(),
                directory: None,
                written: WrittenBelow::default(),
                stuck: None,
                stopped: None,
                looks: HashMap::new(),
                scopes: Scopes::default(),
                under: HashMap::new(),
                above: Vec::new(),
                owed: Vec::new(),
                #[cfg(test)]
                refuse_look: false,
                #[cfg(test)]
                rolls_back: false,
                #[cfg(all(test, not(loom)))]
                looked: None,
                savepoints: Vec::new(),
                undo: Undo::default(),
                buffers: LoadBuffers::new(),
                key: Vec::new(),
                rebuilds: 0,
                followed: 0,
                placed: 0,
                keyed: 0,
                below_opened: 0,
            }),
        }
    }

    /// The write path the transaction was begun from.
    pub(crate) fn path(&self) -> &WritePath<'s> {
        &self.path
    }

    /// The counts of the store the transaction is of, for the layer above
    /// to tell what the engine cannot see: the hashes it computes itself
    /// ([`Stats::count_hashes`]).
    pub fn counts(&self) -> &'s Stats {
        self.path.stats
    }

    fn lock(&self) -> MutexGuard<'_, State<'s>> {
        self.state.lock().unwrap_or_else(|poisoned| {
            // An operation panicked, and its frames may hold a part of a
            // batch. The write set does not (WT10): the frames are made
            // again from it.
            let mut state = PoisonError::into_inner(poisoned);
            state.frames = None;
            state.stuck = None;
            state.renew_lease();
            if state.set.is_empty() {
                // The operation that panicked may have been a first write,
                // which pins a version and starts to watch the commits
                // before it adds anything. Nothing was added, so nothing
                // is held (PN1).
                state.release();
            }
            self.state.clear_poison();
            state
        })
    }

    /// The state, for a call that needs every scope closed: a rollback of
    /// the transaction and its commit (SC8, CM1).
    fn closed(&self) -> Result<MutexGuard<'_, State<'s>>, TxnError> {
        let state = self.lock();
        if state.scopes.any_open() {
            return Err(TxnError::ScopeOpen);
        }
        Ok(state)
    }

    /// What the transaction holds now.
    pub fn stats(&self) -> TxnStats {
        let state = self.lock();
        let frames = state.frames.as_ref();
        TxnStats {
            writes: state.set.len(),
            write_set_bytes: state.set.bytes(),
            overlapped: state.set.met(),
            base: frames.map(|frames| frames.base()),
            pinned: state.base.as_ref().map(VersionPin::version),
            tree_pages: frames.map_or(0, |frames| frames.tree.copies()),
            flat_pages: frames.map_or(0, |frames| frames.flat.copies()),
            value_pages: frames.map_or(0, |frames| frames.values.pages().count()),
            stale_nodes: frames.map_or(0, |frames| frames.hashes.len()),
            rebuilds: state.rebuilds,
            handles_followed: state.followed,
            places_followed: state.placed,
            keyed_reads: state.keyed,
            below_opened: state.below_opened,
        }
    }

    /// Tells the transaction where the node under `key` of the Merk
    /// `subtree` is: `handle`, which the transaction showed the node with
    /// when the caller read it for that Merk. It is for a caller that
    /// will name the node by its key alone in a later write, as the
    /// delete of a node does: that write can then follow the place, and
    /// not look for the key. Nothing of that is promised: the place has
    /// to be taken, to be kept still when the write names the key, and
    /// to be good then, and not every write asks for it
    /// (`super::places`, "What a told place is good for").
    ///
    /// What is told is a hint for that write and nothing more. It is
    /// checked before it is followed, as the handle of a put is
    /// ([`NodePut::at`](super::NodePut::at)): by its lease, by the cells
    /// that left its page, and by the key of the cell. A place that fails
    /// the check costs the search it was told to spare. No read is
    /// answered from a told place, and it changes nothing the transaction
    /// found or wrote under the key. It is dropped, with no effect, where
    /// the handle is of another lease than the transaction reads under,
    /// where its table has something of the key already, and where the
    /// key is new to the table and it has no room for it, by the number
    /// of its keys or by their bytes. The call does not say whether the
    /// place was taken.
    ///
    /// As with every handle a caller names, a cell does not say which
    /// Merk it is in: a good handle of another Merk whose node has the
    /// same key would be followed.
    pub fn place(&self, subtree: Subtree, key: &[u8], handle: NodeHandle) {
        let mut state = self.lock();
        let state = &mut *state;
        match state.frames.as_mut() {
            Some(frames) => {
                let lease = frames.tree.lease();
                frames.seen.tell(lease, subtree, key, handle);
            }
            None => state.seen.tell(state.lease, subtree, key, handle),
        }
    }

    /// How many keys the transaction keeps a place of
    /// (`super::places`): beside its frames, and with them.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn places(&self) -> (usize, usize) {
        let state = self.lock();
        let framed = state.frames.as_ref().map_or(0, |frames| frames.seen.len());
        (state.seen.len(), framed)
    }

    /// Rolls the transaction back (WT9): its write set, its private frames
    /// and its version pin go, the page ids it allocated return to the
    /// allocator, and every node handle read through it ends. Its
    /// savepoints and its undo scopes go, and so does its poison
    /// (`crate::savepoint`). It stays usable, and writes made through it
    /// afterwards start fresh.
    ///
    /// It is refused while a scope is open.
    pub fn rollback(&self) -> Result<(), TxnError> {
        self.closed()?.end();
        Ok(())
    }

    /// Holds the transaction for one call on its marks and its savepoints
    /// (`crate::savepoint`).
    pub(crate) fn hold(&self) -> Held<'_, 's> {
        Held(self.lock())
    }

    /// The place after the transaction's last write: what a savepoint
    /// remembers (WT8).
    #[cfg_attr(
        any(not(test), loom),
        expect(dead_code, reason = "a savepoint takes its mark through `Held`")
    )]
    pub(crate) fn mark(&self) -> Mark {
        self.lock().mark()
    }

    /// Takes out every write that was made after `mark`, with its
    /// first-write version and its place in the overlap set (WT8, CF4). The
    /// frames are made again from what is left, and every node handle read
    /// through the transaction ends (PN8).
    ///
    /// A mark is a place of the write set until a write from before it is
    /// taken out: by a rollback, by the transaction's commit, or by going
    /// back to an earlier mark. For a mark that is one no more, nothing is
    /// changed and `false` is returned.
    #[cfg_attr(
        any(not(test), loom),
        expect(dead_code, reason = "a savepoint goes back to its mark through `Held`")
    )]
    pub(crate) fn rewind(&self, mark: Mark) -> bool {
        let mut state = self.lock();
        // A scope's writes are taken out with the scope, and with nothing
        // else, while it is open (SC8).
        !state.scopes.any_open() && state.rewind(mark)
    }

    /// Takes in the key sets of the commits that were published up to `at`
    /// since the transaction last looked: the entries they meet go into
    /// the overlap set (WT7, CF3).
    ///
    /// What a drop covers without naming it is met as well: the subtrees
    /// below a dropped one (CF5, [`Self::meet_below`]).
    fn take_in(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
    ) -> Result<(), TxnError> {
        if let Some(watch) = &mut state.watch {
            let taken = state.owed.len();
            watch.take(at, &mut state.owed);
            for (version, keys) in &state.owed[taken..] {
                state.set.meet(*version, keys);
                state.reads.took(*version, keys);
            }
        }
        // The key sets are taken once. A look that fails on a read leaves
        // its commits owed, so that no drop goes unmet.
        let owed: Vec<_> = std::mem::take(&mut state.owed);
        let looked = self.meet_below(state, guard, at, &owed);
        if looked.is_err() {
            state.owed = owed;
        }
        #[cfg(all(test, not(loom)))]
        if looked.is_ok() {
            state.looked = Some(at);
        }
        looked
    }

    /// The version up to which the transaction last took the commits in
    /// ([`Self::take_in`]), if it has done so.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn looked_at(&self) -> Option<CommitVersion> {
        self.lock().looked
    }

    /// Whether the transaction watches the key sets of the commits.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn watches(&self) -> bool {
        self.lock().watch.is_some()
    }

    /// Has the transaction's next look at what the drops of commits cover
    /// fail once it has read where the subtrees hang, as a page read
    /// after that does.
    #[cfg(test)]
    pub(crate) fn refuse_look(&self) {
        self.lock().refuse_look = true;
    }

    /// What the index of the frames holds of the subtrees that the
    /// transaction wrote below a Merk (`super::below`), and the id that
    /// the directory of the frames has each of `subtrees` under: for a
    /// test. `None` for a transaction with no frames.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn below_shown(
        &self,
        subtrees: &[Subtree],
    ) -> Option<(super::below::Shown, Vec<Option<MerkId>>)> {
        let mut state = self.lock();
        let guard = self.path.versions.guard();
        let frames = Woken::wake(&mut state.frames, &guard)?;
        let id = |subtree: &Subtree| {
            let entry = frames.entry(subtree).expect("a read of the directory");
            entry.map(|entry| entry.id())
        };
        let ids = subtrees.iter().map(id).collect();
        Some((frames.written_below.shown(), ids))
    }

    /// What the transaction keeps of the written subtrees that the
    /// committed version it read last has below a Merk
    /// ([`WrittenBelow`]), and the id that this version has each of
    /// `subtrees` under: for a test. Where what it keeps is of another
    /// version, which the next batch that asks begins again, an empty
    /// one is shown. `None` where no directory of a version is kept.
    #[cfg(all(test, not(loom)))]
    #[allow(clippy::type_complexity)]
    pub(crate) fn cut_shown(
        &self,
        subtrees: &[Subtree],
    ) -> Option<(super::below::Shown, Vec<Subtree>, Vec<Option<MerkId>>)> {
        let mut state = self.lock();
        let guard = self.path.versions.guard();
        let State {
            directory, written, ..
        } = &mut *state;
        let opened = directory.as_mut()?;
        let id = |subtree: &Subtree| {
            let id = opened.id(&self.path, &guard, subtree);
            id.expect("a read of the directory")
        };
        let ids = subtrees.iter().map(id).collect();
        let none = WrittenBelow::default();
        let written = match written.at == Some(opened.version()) {
            true => &*written,
            false => &none,
        };
        let standing = written.standing.iter().copied().collect();
        Some((written.list.shown(), standing, ids))
    }

    /// Brings the transaction to the commits that were published up to
    /// `at` (WT7): the entries they meet go into the overlap set, and
    /// frames that are built over another version go.
    fn observe(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
    ) -> Result<(), TxnError> {
        self.take_in(state, guard, at)?;
        if state.set.met() > 0 {
            // Before it gives up the version it read them at, the
            // transaction takes its own copy of every committed byte its
            // write set refers to (WT3, WT7). From here on it serves its
            // records by key, and pins nothing.
            if let Some(base) = state.base.as_ref().map(VersionPin::version) {
                self.keep_values(state, guard, base)?;
                state.base = None;
            }
            state.frames = None;
        } else if (state.frames.as_ref()).is_some_and(|frames| frames.base() != at) {
            // The frames are made again over `at`. The base stays pinned
            // until they are.
            state.frames = None;
        }
        Ok(())
    }

    /// Gives every written node that keeps a committed value the
    /// transaction's own copy of it, read at `version` under `guard`.
    fn keep_values(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        version: CommitVersion,
    ) -> Result<(), TxnError> {
        let keeping = state.set.keeping();
        if keeping.is_empty() {
            return Ok(());
        }
        let path = &self.path;
        let lease = Lease::take();
        for id in keeping {
            // Where the transaction moved the node's subtree before the
            // write, the committed state has the node under the prefix
            // the subtree was taken from.
            let gone = TxnError::Damaged("a node whose value is kept is gone");
            let subtree = state.set.committed_under_at(id).ok_or(gone)?;
            let root = self.committed_root(state, guard, version, &subtree)?;
            let mut pages = path.committed_pages(guard, version, lease, &mut state.buffers);
            // No commit wrote the key since the transaction did, or the
            // entry would be met: the node it kept the value of is there.
            let address = find(&mut pages, root, state.set.key(id))?
                .ok_or(TxnError::Damaged("a node whose value is kept is gone"))?;
            let value = Self::read_value(&mut pages, address)?;
            state.set.keep(id, &value);
        }
        Ok(())
    }

    /// Begins an operation (RD4, WT7): takes its guard, reads the latest
    /// version, and brings the transaction to it. Afterwards one of these
    /// holds:
    ///
    /// - the transaction has frames over the version the operation reads
    ///   at, which show its write set applied to that version (WT7a)
    /// - it has none, and serves its records by key: its write set is
    ///   empty, or a commit outside it has met one of its writes (WT7b), or
    ///   its write set names what the committed state does not hold
    fn begin(&self, state: &mut State<'s>, writing: bool) -> Result<Op<'s>, TxnError> {
        let path = &self.path;
        // The guard is taken before the latest version is read (PN5), and
        // the watch before the version a first write is dated with (WT5).
        let guard = path.versions.guard();
        if writing {
            // The write is dated with the version that is read below, and
            // every commit after it is compared with it (CF3).
            self.watch(state).hold_all();
        }
        if writing && state.open.is_none() {
            state.open = Some(path.stats.write_opened());
        }
        if state.stuck.is_none() {
            // What a layout that is stopped no more was made of is kept
            // no longer.
            state.stopped = None;
        }
        let mut at = guard.latest();
        loop {
            self.observe(state, &guard, at)?;
            let framed = state.frames.is_some();
            if let Some((stopped_at, ops)) = state.stuck
                && stopped_at == at
            {
                if state.kept_refusal().is_none() {
                    // The layout would be made of other writes or marks
                    // than the one that was stopped: it is made again.
                    state.stuck = None;
                } else if ops < state.set.ops() && state.set.has_loads() {
                    // Writes are laid out in their order, so a layout
                    // that was stopped at this version is stopped with
                    // more of them too. Where the transaction holds a
                    // load, it is not tried again for each write: a try
                    // lays out again every load that it comes to.
                    state.stuck = Some((at, state.set.ops()));
                }
            }
            let by_key = state.set.met() > 0 || state.stuck == Some((at, state.set.ops()));
            if framed || by_key || (state.set.is_empty() && !writing) {
                break;
            }
            // The frames are made over a version the transaction pins. If a
            // commit was published since the latest version was read, that
            // one is taken in first.
            let pin = path.versions.pin();
            if pin.version() != at {
                at = pin.version();
                continue;
            }
            // Frames over the version that the transaction read last, with
            // no write of its own, are made under the lease it read the
            // committed pages of that version under: its pages are those
            // pages until it changes them, so every handle of that lease
            // names in the frames the cell it named. The transaction
            // reads committed pages under another lease from here on.
            state.take_handed(path, at);
            let adopted = state.set.is_empty() && state.lease_at == Some(at);
            let lease = match adopted {
                true => std::mem::replace(&mut state.lease, Lease::take()),
                false => Lease::take(),
            };
            let walked = std::mem::take(&mut state.walked);
            let seen = std::mem::take(&mut state.seen);
            state.lease_at = None;
            let built = Self::build(
                path,
                &guard,
                at,
                lease,
                &state.set,
                &state.scopes,
                &mut state.loaded,
            );
            match built {
                Ok(mut frames) => {
                    if !state.set.is_empty() {
                        state.rebuilds += 1;
                    }
                    if adopted {
                        frames.seen = seen;
                        frames.tree.adopt_walked(walked);
                    }
                    state.frames = Some(frames);
                    state.base = Some(pin);
                    // Whatever stopped a layout over an earlier version
                    // stops this one no more.
                    state.stuck = None;
                }
                Err(error) if is_refusal(&error) => {
                    // The values the write set keeps are read at the
                    // version it kept them at, while that is pinned: at
                    // `at` a commit that met no key of the transaction may
                    // have dropped a subtree above one it wrote.
                    let kept = state.base.as_ref().map_or(at, VersionPin::version);
                    self.keep_values(state, &guard, kept)?;
                    state.base = None;
                    state.stuck = Some((at, state.set.ops()));
                    let laid = Laid::of(&state.set, &state.scopes, state.set.ops());
                    state.stopped = refusal_again(&error).map(|refusal| Stopped { refusal, laid });
                }
                Err(error) => return Err(error),
            }
            break;
        }
        state.take_handed(path, at);
        if state.lease_at != Some(at) {
            state.lease = Lease::take();
            state.lease_at = Some(at);
            state.walked.forget();
        }
        Ok(Op { guard, at })
    }

    /// Begins an operation that shows a node. The node's handle may come
    /// back in a write that keeps the node's value, and the transaction
    /// then has to say what the commits did to the node's key since
    /// (CF2a). So it watches them from here on, as it does from its first
    /// write: the watch stands before the operation reads the version the
    /// node is shown at, and no commit after that version goes unseen.
    ///
    /// Whoever shows the node then says under which lease
    /// (`Reads::note`). A read of the transaction's own view (`own`) is
    /// refused first where a move decides what is under the subtree and
    /// the reader has no frames that show it ([`Self::guard_moved`]); the
    /// committed read is never refused for a move (RD10). Then the read
    /// is claimed for `who` (SC2). An operation that does not begin, or
    /// whose read is refused, gives the watch up again where nothing else
    /// needs it ([`State::unwatch`]), and one that is refused for a move
    /// has claimed nothing.
    fn begin_shown(
        &self,
        state: &mut State<'s>,
        who: Who,
        unit: Unit,
        own: bool,
    ) -> Result<Op<'s>, TxnError> {
        self.watch(state);
        let begun = self.begin(state, false).and_then(|op| {
            if own {
                self.guard_moved(state, &op, who, unit.subtree)?;
            }
            self.claim_read(state, &op.guard, op.at, who, unit)?;
            Ok(op)
        });
        if begun.is_err() {
            state.unwatch();
        }
        begun
    }

    /// Starts to watch the key sets of the commits, if the transaction
    /// does not watch them yet, and gives its watch.
    fn watch<'a>(&self, state: &'a mut State<'s>) -> &'a mut Watch<'s> {
        let commits = &self.path.commits;
        state.watch.get_or_insert_with(|| commits.watch())
    }

    /// Takes a guard and pins the latest version for a cursor over the
    /// nodes of a Merk, which shows them under its own `lease`. The
    /// transaction watches from before the version is pinned, as for any
    /// node it shows ([`Self::begin_shown`]), and dates the lease with it.
    ///
    /// All of it is done under the transaction's lock, so that no
    /// operation of another thread takes a key set in between the two.
    pub(crate) fn pin_shown(&self, lease: Lease) -> (OperationGuard<'s>, VersionPin<'s>) {
        let mut state = self.lock();
        self.watch(&mut state);
        // The guard is taken before the latest version is read (PN5).
        let guard = self.path.versions.guard();
        let pin = self.path.versions.pin();
        state.reads.note(lease, pin.version());
        (guard, pin)
    }

    fn write(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
    ) -> Result<Applied, TxnError> {
        let path = &self.path;
        // What the batch says a subtree is not under is held first
        // ([`SubtreeWrite::NotUnder`]), once the batch has the shape of
        // one and its scope has its claims: where it does not hold, that
        // is the answer, before any refusal of what the batch writes.
        let Some(mut frames) = Woken::wake(&mut state.frames, &op.guard) else {
            self.admit_by_key(state, op, batch)?;
            return self.write_by_key(state, op, batch);
        };
        frames.not_under(batch)?;
        // A batch that is given the tree types that keep flat records is
        // judged by the pages alone (ST1).
        if state.kinds.is_none() {
            state.set.admits(batch)?;
        }
        frames.kinds = state.kinds;
        Self::date_moves(&state.set, &state.reads, op.at, &mut frames, batch)?;
        Self::date_drops(&state.set, &state.reads, op.at, frames.lease(), batch)?;
        // A value that is kept is one its writer read: when, and what the
        // commits did to its key since (CF2a).
        let kept = Kept::of(&state.set, &state.reads, op.at, frames.lease(), batch);
        if let Some((_, subtree, key)) = kept.unread {
            // A keep that names no read of a node the frames have. One of
            // a node they do not have is refused below, as that.
            let root = frames.root(&subtree)?;
            if find(&mut frames.tree, root, key)?.is_some() {
                return Err(BatchError::NoRead { subtree }.into());
            }
        }
        // What the transaction wrote below a Merk that the batch drops or
        // clears goes with it: the directory says which, before the batch.
        let cut = match batch.has_leaves() {
            true => match frames.below(batch, &state.set, &mut state.below_opened) {
                Ok(cut) => cut,
                // The batch is refused before anything is applied: the
                // refusal is told as one of the application is.
                Err(refused) => {
                    drop(frames);
                    return Err(self.told(state, op, batch, refused));
                }
            },
            false => Vec::new(),
        };
        if !kept.met.is_empty() {
            // The write hands its nodes back by their handles. That of a
            // met node names bytes its writer never read, under the hashes
            // it stated, at this write's version: no read of the committed
            // state. It would pass for one once a rollback has taken the
            // write out. So the write is made under a lease of its own,
            // which is not dated: a keep by a handle of it is taken to be
            // met. What was read before the write, through these frames
            // or of the committed pages they were made over, is of the
            // lease that ends here and keeps its date.
            frames.end_handles();
        }
        match frames.apply(path, batch, None, &mut state.loaded) {
            Ok(applied) => {
                let stored = frames.take_stored();
                let (empty, left) = (frames.empty_before(), frames.left_with_moves());
                let took = frames.took();
                let first = state
                    .set
                    .add(batch, op.at, empty, &cut, left, &stored, took);
                state.set.tell_both(frames.both);
                forget_looks(&mut state.looks, batch, took);
                if !kept.met.is_empty() {
                    for (offset, unit, key) in &kept.met {
                        state.set.meet_kept(first + offset, *unit, key);
                    }
                    // The lease the write was made under, which is its
                    // own, is not dated. The frames go at the next
                    // operation, and show no node before that.
                    state.reads.forget_frames(frames.lease());
                } else if let Some(handle) =
                    (applied.nodes.first()).or_else(|| applied.carried.first().map(|(_, to)| to))
                {
                    // The handles of the report are of the lease that the
                    // write was made under. It has ended where the write
                    // may have left a node of its Merk with no link to it,
                    // and a keep by one of its handles names this write
                    // all the same: that lease is the one to date.
                    state.reads.note_frames(handle.lease(), op.at);
                }
                Ok(applied)
            }
            Err(refused) => {
                if refused.dirty {
                    // The frames hold a part of the batch. They are made
                    // again from the write set, which does not (WT10).
                    frames.discard();
                    state.renew_lease();
                    let (set, scopes) = (&state.set, &state.scopes);
                    let lease = Lease::take();
                    let frames = Self::build(
                        path,
                        &op.guard,
                        op.at,
                        lease,
                        set,
                        scopes,
                        &mut state.loaded,
                    );
                    if let Ok(frames) = frames {
                        state.frames = Some(frames);
                        state.rebuilds += 1;
                        state.stuck = None;
                    }
                } else {
                    drop(frames);
                }
                let refused = self.told(state, op, batch, refused.error);
                Err(self.since_look(state, op, batch, refused))
            }
        }
    }

    /// Dates each move of `batch` at the read of the node that hosts the
    /// moved subtree before the batch, as a kept value is dated at the
    /// read it is kept from (CF2a, [`Kept::of`]): the host's value hash
    /// commits to the Merk as the mover read it, and the move carries the
    /// cells as they are now.
    ///
    /// The batch is refused, with nothing changed, where a commit outside
    /// the transaction wrote that node's key since the read the move
    /// names, or may have ([`BatchError::ValueTaken`]), and where the
    /// node is the committed state's and the move names no read
    /// ([`BatchError::NoRead`]). A node the transaction wrote itself with
    /// its value stated needs no date: a commit that wrote its key since
    /// meets that write.
    fn date_moves(
        set: &WriteSet,
        reads: &Reads,
        at: CommitVersion,
        frames: &mut Awake<'s, '_>,
        batch: &Batch<'_>,
    ) -> Result<(), TxnError> {
        for moving in batch.moves() {
            // A subtree that is not entered, or has no host, is refused
            // for that where the batch is applied.
            let Some(entry) = frames.entry(&moving.from)? else {
                continue;
            };
            let Some(host) = entry.host() else {
                continue;
            };
            let subtree = Subtree::new(*host.parent);
            let unit = Unit::data(subtree);
            let lease = moving.read.map(|handle| handle.lease());
            if lease == Some(frames.lease()) {
                continue;
            }
            let since = lease.map(|lease| reads.since(lease, at, unit, host.key));
            match (set.own(unit, host.key), since) {
                (_, Some(Since::Unwritten)) => {}
                (Own::Unwritten, None) => {
                    let root = frames.root(&subtree)?;
                    if find(&mut frames.tree, root, host.key)?.is_some() {
                        return Err(BatchError::NoRead { subtree }.into());
                    }
                }
                (Own::Unwritten, Some(_)) => {
                    return Err(BatchError::ValueTaken { subtree }.into());
                }
                (Own::Node(id), Some(_)) if !set.states_value(id) => {
                    return Err(BatchError::ValueTaken { subtree }.into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Dates each drop of `batch` that names the read of the node its
    /// subtree is entered under ([`SubtreeWrite::DropUnder`]), as a move
    /// is dated at the read of its host ([`Self::date_moves`]). `current`
    /// is the lease a handle of the operation's own view is of.
    ///
    /// The batch is refused, with nothing changed, where a commit
    /// outside the transaction wrote that node's key since the read, or
    /// may have ([`BatchError::ValueTaken`]). No date is needed where
    /// the transaction gave the node its value itself: its newest write
    /// under the node's key is the node with a value that it stated, in
    /// that write or in one before it whose value the later writes keep,
    /// or a removal, or a flat record.
    fn date_drops(
        set: &WriteSet,
        reads: &Reads,
        at: CommitVersion,
        current: Lease,
        batch: &Batch<'_>,
    ) -> Result<(), TxnError> {
        for write in batch.subtrees {
            let SubtreeWrite::DropUnder {
                host,
                read: Some(read),
                ..
            } = write
            else {
                continue;
            };
            let unit = Unit::data(host.subtree);
            if read.lease() == current
                || reads.since(read.lease(), at, unit, host.key) == Since::Unwritten
            {
                continue;
            }
            let own = match set.own(unit, host.key) {
                Own::Unwritten => false,
                Own::Node(id) => set.states_value(id),
                Own::Deleted | Own::Put(_) => true,
            };
            if !own {
                let subtree = host.subtree;
                return Err(BatchError::ValueTaken { subtree }.into());
            }
        }
        Ok(())
    }

    /// Whether the transaction has `subtree` entered under the node
    /// `host`, by what its write set says over the committed version that
    /// `op` reads ([`Self::said`]).
    fn hangs_under(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        subtree: Subtree,
        host: HostNode<'_>,
    ) -> Result<bool, TxnError> {
        self.said(state, op, subtree, |view| {
            let at = view.and_then(|view| view.host);
            at.is_some_and(|at| at.subtree == host.subtree && at.key == host.key)
        })
    }

    /// What `batch` states of subtrees as a whole where it is taken by
    /// key, and the subtrees that its drops of a subtree if it is entered
    /// take ([`SubtreeWrite::DropIfEntered`]), or `None` for a batch that
    /// states nothing which is judged where it is laid out
    /// ([`Batch::is_judged`]).
    ///
    /// Nothing is held against the directory by key: a drop that names a
    /// node is a drop, and what is removed under a subtree if it is
    /// entered is taken as it is stated. A drop of a subtree if it is
    /// entered is a drop where the transaction has the subtree entered
    /// under the node it names ([`Self::said`]), and nothing otherwise.
    /// A statement that a subtree is not entered under a node
    /// ([`SubtreeWrite::NotUnder`]) was held to that before the batch
    /// came here ([`Self::admit_by_key`]), and is nothing more.
    #[allow(clippy::type_complexity)]
    fn judged_by_key<'b>(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'b>,
    ) -> Result<Option<(Vec<SubtreeWrite<'b>>, Vec<Subtree>)>, TxnError> {
        if !batch.is_judged() {
            return Ok(None);
        }
        let mut took = Vec::new();
        let mut subtrees = Vec::with_capacity(batch.subtrees.len());
        for write in batch.subtrees {
            match *write {
                SubtreeWrite::DropUnder { subtree, .. } => {
                    subtrees.push(SubtreeWrite::Drop { subtree });
                }
                SubtreeWrite::DropIfEntered { subtree, host } => {
                    if self.hangs_under(state, op, subtree, host)? {
                        subtrees.push(SubtreeWrite::Drop { subtree });
                        took.push(subtree);
                    }
                }
                SubtreeWrite::RemoveIfEntered { .. } => {}
                SubtreeWrite::NotUnder { .. } => {}
                _ => subtrees.push(*write),
            }
        }
        Ok(Some((subtrees, took)))
    }

    /// Why a read or a write is not answered for where a move decides:
    /// where a commit has met a write of the transaction, that is a
    /// conflict ([`BatchError::MovedByKey`]); where its writes cannot be
    /// laid out
    /// over the version it reads, it is the refusal of that layout; and
    /// for a scope that keeps its writes in the write set beside the
    /// frames, and for a cursor that reads another version than the
    /// frames are laid out over, [`BatchError::MoveBeside`]. In that
    /// order: the first that holds is the answer.
    fn unlaid(&self, state: &State<'s>, guard: &OperationGuard<'s>, subtree: Subtree) -> TxnError {
        if state.set.met() > 0 {
            return BatchError::MovedByKey { subtree }.into();
        }
        if let Some(refused) = self.layout_refused(state, guard) {
            return refused;
        }
        BatchError::MoveBeside { subtree }.into()
    }

    /// The refusal of the layout of the transaction's writes, where they
    /// cannot be laid out over the version it reads, and `None` where no
    /// layout of all of them was stopped or one is made now.
    fn layout_refused(&self, state: &State<'s>, guard: &OperationGuard<'s>) -> Option<TxnError> {
        let (at, _) = state.stuck.filter(|(_, ops)| *ops == state.set.ops())?;
        // The refusal that stopped the layout is told again as it was
        // kept: frames that are made again lay out every load they come
        // to, and append its values again.
        if let Some(refused) = state.kept_refusal() {
            return Some(refused);
        }
        let mut loaded = Loaded::default();
        let (set, scopes) = (&state.set, &state.scopes);
        let lease = Lease::take();
        Self::build(&self.path, guard, at, lease, set, scopes, &mut loaded).err()
    }

    /// Whether `who` is answered from the write set over the committed
    /// state, and not from frames that show the transaction's writes: a
    /// commit has met one of them, they cannot be laid out, or `who` is a
    /// scope whose writes are kept in the write set.
    fn by_key(state: &State<'s>, who: Who) -> bool {
        state.set.met() > 0
            || state.stuck.is_some_and(|(_, ops)| ops == state.set.ops())
            || who.id().is_some_and(|id| !state.scopes.laid(id))
    }

    /// Refuses the read or the write of `subtree` by `who` where a move
    /// of the transaction decides what is under it ([`Opened::moved`])
    /// and `who` has no frames that show the move over the committed
    /// version `at` that it reads: `who` is answered from the write set
    /// ([`Self::by_key`]), or the frames are laid out over another
    /// version, which is so for a cursor that was opened before a commit
    /// that the transaction has taken in since. The refusal is that of
    /// [`Self::unlaid`]. `opened` keeps the directory of `at`.
    fn refuse_moved(
        &self,
        state: &State<'s>,
        opened: &mut Option<Opened>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        who: Who,
        subtree: Subtree,
    ) -> Result<(), TxnError> {
        if !state.set.has_moves() {
            return Ok(());
        }
        let beside = (state.frames.as_ref()).is_some_and(|frames| frames.base() != at);
        if !beside && !Self::by_key(state, who) {
            return Ok(());
        }
        let opened = Opened::at(opened, &self.path, guard, at)?;
        match opened.moved(&self.path, guard, &state.set, &subtree)? {
            true => Err(self.unlaid(state, guard, subtree)),
            false => Ok(()),
        }
    }

    /// [`Self::refuse_moved`], in an operation of the transaction.
    fn guard_moved(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        who: Who,
        subtree: Subtree,
    ) -> Result<(), TxnError> {
        let mut opened = state.directory.take();
        let refused = self.refuse_moved(state, &mut opened, &op.guard, op.at, who, subtree);
        state.directory = opened;
        refused
    }

    /// Before a read of flat records of `unit` by `who`: of the record
    /// under `key`, or with no key of all of them, as a cursor reads
    /// them. A node that a change set of the transaction left with no
    /// link to it is a flat record of its key from that write on
    /// (`MerkWrite`, "Unlinked records"), and which nodes a change set
    /// leaves is known where it is laid out on the transaction's pages.
    /// So where `who` would be answered from the write set over the
    /// committed state ([`Self::by_key`]), and a node can have been left
    /// that the read would show:
    ///
    /// - the writes of a scope that keeps them in the write set are laid
    ///   out first (LT4), as they are before the hashes of a Merk are
    ///   made;
    /// - a transaction that a commit has met is refused the read
    ///   ([`BatchError::RecordsByKey`]), and one whose writes cannot be
    ///   laid out is told the refusal of that layout.
    ///
    /// A node can have been left where a change set of the transaction
    /// names the Merk of the unit's subtree and the committed tree of
    /// that Merk holds a node: under `key`, with no write of the
    /// transaction under it, or any node at all for a cursor. Every
    /// other read is answered by key as ever: of a subtree that no change
    /// set of the transaction names, under a key that the transaction
    /// wrote, and under a key that the committed tree has no node under.
    ///
    /// The refusal is of this read alone. Nothing is written, claimed or
    /// kept for it, and the same read is answered once the transaction
    /// has its pages again. A reader of its pages is asked nothing here.
    fn guard_records(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        who: Who,
        unit: Unit,
        key: Option<&[u8]>,
    ) -> Result<(), TxnError> {
        if unit.column != Column::Data || !Self::by_key(state, who) || !state.set.wrote_nodes(unit)
        {
            return Ok(());
        }
        if key.is_some_and(|key| !matches!(state.set.own(unit, key), Own::Unwritten)) {
            return Ok(());
        }
        let Some(root) = self.committed_root(state, guard, at, &unit.subtree)? else {
            return Ok(());
        };
        if let Some(key) = key {
            let lease = match state.committed {
                Some((lease, version)) if version == at => lease,
                _ => {
                    let lease = Lease::take();
                    state.committed = Some((lease, at));
                    lease
                }
            };
            let mut pages = (self.path).committed_pages(guard, at, lease, &mut state.buffers);
            if find(&mut pages, Some(root), key)?.is_none() {
                return Ok(());
            }
        }
        if let Some(id) = who.id() {
            self.lay(state, id)?;
        }
        if state.set.met() > 0 {
            let subtree = unit.subtree;
            return Err(BatchError::RecordsByKey { subtree }.into());
        }
        if state.frames.is_none() {
            let refused = self.layout_refused(state, guard);
            return Err(refused.unwrap_or(TxnError::Damaged(
                "a transaction with writes has no frames, and no layout of them was refused",
            )));
        }
        Ok(())
    }

    /// [`Self::guard_records`], for the read of a cursor of flat records,
    /// which begins no operation. The cursor is held to the committed
    /// tree of the version `at` that it reads under `guard`: its
    /// committed side is pinned there (RD6), and a node of that tree is
    /// what its read would leave out. A rollback, and a refusal that
    /// stopped a batch on the pages, leave the transaction no pages until
    /// its next operation makes them again of the writes that stand
    /// (WT7). Where a change set of the transaction names the Merk of the
    /// unit's subtree, the cursor's read makes them as an operation does,
    /// so that it shows the records of the nodes which that change set
    /// left.
    fn guard_records_now(
        &self,
        state: &mut State<'s>,
        (guard, at): (&OperationGuard<'s>, CommitVersion),
        who: Who,
        unit: Unit,
        key: Option<&[u8]>,
    ) -> Result<(), TxnError> {
        if unit.column != Column::Data || state.set.is_empty() {
            return Ok(());
        }
        if state.frames.is_none() && state.set.wrote_nodes(unit) {
            self.begin(state, false)?;
        }
        self.guard_records(state, guard, at, who, unit, key)
    }

    /// Refuses `batch`, which `who` writes, where `who` has no frames
    /// that show the transaction's moves ([`Self::by_key`]) and
    ///
    /// - the batch states a move: a move is laid out when it is stated,
    ///   or not made;
    /// - the write set holds a move and the batch drops or clears a
    ///   subtree, whichever one: what such a write takes is asked of the
    ///   committed directory and of the transaction's own enters
    ///   ([`ByKey`]), and those do not have a moved subtree where it is.
    ///   A drop of a subtree if it is entered
    ///   ([`SubtreeWrite::DropIfEntered`]) is such a drop where the
    ///   transaction has the subtree entered under the node the drop
    ///   names ([`Self::hangs_under`]), and no drop where it has not: it
    ///   is asked last, of a subtree that the next rule found no move to
    ///   decide;
    /// - or the batch writes or reads a subtree that a move decides
    ///   ([`Self::refuse_moved`]): one it changes, puts a record under,
    ///   enters, states anew, enters a subtree under, or names as one
    ///   that a node it puts hosts, whose entry the batch reads (SC2).
    ///
    /// The refusal is that of [`Self::unlaid`]. Where that is
    /// [`BatchError::MovedByKey`] or [`BatchError::MoveBeside`], it names
    /// the first subtree in that order: the prefix the first move takes a
    /// subtree from, the first subtree that is dropped or cleared, the
    /// written subtree, or the first subtree that a drop if entered would
    /// take. The refusal of a layout that stopped is that
    /// layout's own, as it is. It is asked before the batch takes a claim
    /// (SC3) and
    /// before it is judged by what the write set holds
    /// ([`WriteSet::admits`]): a batch that is refused here has claimed
    /// nothing.
    fn guard_batch(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        who: Who,
        batch: &Batch<'_>,
    ) -> Result<(), TxnError> {
        if !Self::by_key(state, who) {
            return Ok(());
        }
        if let Some(moving) = batch.moves().next() {
            return Err(self.unlaid(state, &op.guard, moving.from));
        }
        if !state.set.has_moves() {
            return Ok(());
        }
        fn if_entered<'b>(write: &SubtreeWrite<'b>) -> Option<(Subtree, HostNode<'b>)> {
            match *write {
                SubtreeWrite::DropIfEntered { subtree, host } => Some((subtree, host)),
                _ => None,
            }
        }
        let mut leaves = batch.subtrees.iter().filter(|write| write.leaves());
        if let Some(first) = leaves.find(|write| if_entered(write).is_none()) {
            return Err(self.unlaid(state, &op.guard, first.subtree()));
        }
        let merks = batch.merks.iter().map(|merk| merk.subtree);
        let records = batch.records.iter().map(|record| record.unit().subtree);
        let hosts = batch.subtrees.iter().filter_map(|write| {
            let host = write.entering()?.host?;
            Some(host.subtree)
        });
        let named = batch.subtrees.iter().map(SubtreeWrite::subtree);
        let nodes = batch.merks.iter().flat_map(|merk| merk.nodes);
        let hosted = nodes.flat_map(|node| match node.hosted {
            Hosted::Set(hosted) => hosted,
            Hosted::Keep => &[],
        });
        let written = merks.chain(records).chain(hosts).chain(named);
        // Each subtree is asked once, the first the batch names first.
        let mut asked = HashSet::new();
        let written: Vec<Subtree> = (written.chain(hosted.copied()))
            .filter(|subtree| asked.insert(*subtree))
            .collect();
        for subtree in written {
            self.guard_moved(state, op, who, subtree)?;
        }
        for (subtree, host) in batch.subtrees.iter().filter_map(if_entered) {
            if self.hangs_under(state, op, subtree, host)? {
                return Err(self.unlaid(state, &op.guard, subtree));
            }
        }
        Ok(())
    }

    /// The prefix under which the committed version `at`, whose directory
    /// `opened` keeps, has the records that the transaction reads as
    /// those of `subtree` beside its own (RD3), or none where it reads no
    /// committed record there (CV9).
    ///
    /// For a subtree that no move of the transaction names or took out,
    /// that is the subtree's own prefix, where the version has the
    /// subtree entered, the transaction has not taken it with a subtree
    /// above it that it dropped or cleared ([`Opened::seen`]), and it
    /// does not leave with a move ([`Opened::leaves_with_a_move`]). All
    /// of that is asked of the write set and of the directory of `at`,
    /// and none of it of the transaction's frames: it is answered alike
    /// with frames and without, and for a cursor of whichever version.
    ///
    /// For one that a move names, it is the prefix that the moves took
    /// the subtree from ([`WriteSet::committed_under`]), where the
    /// transaction's own writes left the Merk the one it was: the Merk
    /// that its frames have under `subtree` is the Merk that the version
    /// has under that prefix. The frames show every move, drop, clear and
    /// enter that is laid out. A Merk keeps its id through a move. A
    /// clear of a Merk with a node gives it another id and leaves it the
    /// subtree it was, with its flat records but those of its data, which
    /// the entry of the clear deletes: the frames remember the id it had
    /// ([`Awake::before_clears`]). A subtree that the transaction
    /// dropped, alone or with one above it, and entered again is another
    /// Merk, under another id, and so is one that the transaction entered
    /// itself where the version has none. For such a subtree the frames
    /// are laid out over `at`: whoever has no frames that show the moves
    /// over the version it reads was refused the read before this is
    /// asked ([`Self::refuse_moved`]).
    fn committed_side(
        &self,
        state: &mut State<'s>,
        opened: &mut Option<Opened>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: Subtree,
    ) -> Result<Option<Subtree>, TxnError> {
        let path = &self.path;
        let State { set, frames, .. } = state;
        let opened = Opened::at(opened, path, guard, at)?;
        if !set.moves(&subtree) {
            let reads = !opened.leaves_with_a_move(path, guard, set, &subtree)?
                && opened.seen(path, guard, set, &subtree)?.is_some();
            return Ok(reads.then_some(subtree));
        }
        let Some(under) = set.committed_under(subtree) else {
            return Ok(None);
        };
        let shown = Woken::wake(frames, guard).filter(|frames| frames.base() == at);
        let Some(frames) = shown else {
            return Err(TxnError::Damaged(
                "a move is read with no frames that show it",
            ));
        };
        let own = frames.entry(&subtree)?;
        let own = own.map(|entry| frames.before_clears(entry.id()));
        let committed = opened.id(path, guard, &under)?;
        Ok((own.is_some() && own == committed).then_some(under))
    }

    /// What a cursor of `who` over `unit` has as its committed side
    /// ([`Self::sided`]), for a seek or a step of the cursor.
    ///
    /// While the write set holds a move, the call begins as an operation
    /// of the transaction does ([`Self::begin`]), at the latest version.
    /// So a commit that met the transaction, and writes that cannot be
    /// laid out over the version at which the call begins, are known to
    /// a cursor that is the first to call after the commit. Whoever has
    /// no frames that show the moves over the cursor's version is then
    /// refused where a move decides what is under the subtree
    /// ([`Self::refuse_moved`]), by the directory of that version. The
    /// read is claimed after that (SC3).
    pub(crate) fn cursor_side(
        &self,
        who: Who,
        unit: Unit,
        pinned: Pinned<'_, 's>,
    ) -> Result<Sided, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let Pinned {
            opened,
            guard,
            at,
            seen,
            ..
        } = pinned;
        if state.set.has_moves() {
            self.begin(state, false)?;
            self.refuse_moved(state, opened, guard, at, who, unit.subtree)?;
        }
        self.claim_read_now(state, who, unit)?;
        self.sided(state, opened, guard, at, seen, unit.subtree)
    }

    /// The read of the record under the key `key` that a cursor of `who`
    /// over `unit` stands on, as one look at what the transaction holds:
    /// the refusal and the claim of [`Self::cursor_side`], then the
    /// transaction's own record, which is appended to `out`, or that it
    /// deleted the record, and otherwise the cursor's committed side
    /// ([`Self::sided`]), under which the cursor then reads the record of
    /// its own version (RD6).
    pub(crate) fn cursor_record(
        &self,
        who: Who,
        unit: Unit,
        key: &[u8],
        pinned: Pinned<'_, 's>,
        out: &mut Vec<u8>,
    ) -> Result<Result<bool, Sided>, TxnError> {
        #[cfg(test)]
        self.interleave();
        let mut state = self.lock();
        let state = &mut *state;
        let Pinned {
            opened,
            guard,
            at,
            seen,
            ..
        } = pinned;
        if state.set.has_moves() {
            self.begin(state, false)?;
            self.refuse_moved(state, opened, guard, at, who, unit.subtree)?;
        }
        self.guard_records_now(state, (guard, at), who, unit, Some(key))?;
        self.claim_read_now(state, who, unit)?;
        // As a read by key: the record that the transaction's pages keep
        // of a node which one of its writes left with no link to it.
        if self.left_record(state, guard, unit, key, out)? {
            return Ok(Ok(true));
        }
        match state.set.own(unit, key) {
            Own::Put(value) => {
                out.extend_from_slice(value);
                return Ok(Ok(true));
            }
            Own::Deleted => return Ok(Ok(false)),
            Own::Node(_) => return Err(TxnError::NodeAsRecord { unit }),
            Own::Unwritten => {}
        }
        let side = self.sided(state, opened, guard, at, seen, unit.subtree)?;
        Ok(Err(side))
    }

    /// The committed side of a cursor over `subtree` that reads the
    /// version `at` through `opened`: the answer the cursor has (`seen`)
    /// while the count of [`WriteSet::left`] stands, and otherwise what
    /// [`Self::committed_side`] says now.
    fn sided(
        &self,
        state: &mut State<'s>,
        opened: &mut Option<Opened>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        seen: Option<(u64, bool)>,
        subtree: Subtree,
    ) -> Result<Sided, TxnError> {
        let left = state.set.left();
        if let Some((_, reads)) = seen.filter(|(seen, _)| *seen == left) {
            let under = None;
            return Ok(Sided { left, reads, under });
        }
        let under = self.committed_side(state, opened, guard, at, subtree)?;
        let reads = under.is_some();
        Ok(Sided { left, reads, under })
    }

    /// Has the transaction rolled back, as by another thread, at the
    /// moment the next read of a record or a node through a cursor comes
    /// to take the transaction's lock.
    #[cfg(test)]
    pub(crate) fn roll_back_before_cursor_read(&self) {
        self.lock().rolls_back = true;
    }

    #[cfg(test)]
    fn interleave(&self) {
        let rolls_back = std::mem::take(&mut self.lock().rolls_back);
        if rolls_back {
            self.rollback().expect("no scope is open");
        }
    }

    /// The refusal `error` of `batch`, which says so where a commit outside
    /// the transaction is its cause ([`BatchError::ValueTaken`], CF2a): a
    /// node of the batch has no value to keep, or its Merk is not entered,
    /// because such a commit took the node away after the read the keep
    /// names. Every other refusal is as it was, and so is this one where a
    /// read that would tell fails.
    fn told(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
        error: TxnError,
    ) -> TxnError {
        let TxnError::Batch(refused) = &error else {
            return error;
        };
        if let Some(subtree) = Self::taken_from_move(&state.reads, batch, refused) {
            return BatchError::ValueTaken { subtree }.into();
        }
        let (subtree, not_entered) = match refused {
            BatchError::NoValue { subtree } => (*subtree, false),
            BatchError::NotEntered { subtree } => (*subtree, true),
            _ => return error,
        };
        if matches!(self.taken(state, op, batch, subtree), Ok(true)) {
            return BatchError::ValueTaken { subtree }.into();
        }
        // A subtree that the batch writes into, or enters a subtree under,
        // and that a commit which the transaction took in dropped or
        // moved: the key set of that commit names it.
        let written = !batch.leaves(subtree) && batch.moves().all(|moving| moving.from != subtree);
        let named = |keys: &KeySet| keys.subtrees.contains(&subtree);
        match not_entered && written && state.reads.any_since(None, named) {
            true => BatchError::ValueTaken { subtree }.into(),
            false => error,
        }
    }

    /// The subtree that a batch with a move was refused for, where a
    /// commit that the transaction took in since the read the move names
    /// explains the refusal ([`Reads::any_since`]):
    ///
    /// - the moved subtree is not entered, and such a commit wrote every
    ///   key of the Merk its host is in, or took a subtree out, whichever;
    /// - a prefix the move brings a subtree to has one, and such a commit
    ///   wrote the key of the node that hosts the moved subtree
    ///   afterwards, or a key under a prefix the move brings a subtree to.
    ///
    /// A commit that wrote the key of the node which hosts the moved
    /// subtree before is told before the batch is applied
    /// ([`Self::date_moves`]).
    fn taken_from_move(reads: &Reads, batch: &Batch<'_>, refused: &BatchError) -> Option<Subtree> {
        let (subtree, moving) = match refused {
            BatchError::NotEntered { subtree } => (
                *subtree,
                batch.moves().find(|moving| moving.from == *subtree)?,
            ),
            BatchError::Entered { subtree } => {
                let mut moves = batch.moves();
                let brings = |moving: &Moving<'_>| moving.targets().any(|to| to == *subtree);
                (*subtree, moves.find(brings)?)
            }
            _ => return None,
        };
        let lease = moving.read.map(|handle| handle.lease());
        let host = moving.host;
        let explains = |keys: &KeySet| match refused {
            BatchError::NotEntered { .. } => {
                keys.covers_unit(Unit::data(host.subtree)) || keys.takes_any()
            }
            _ => {
                let under = |to: Subtree| {
                    Column::ALL
                        .iter()
                        .any(|column| keys.touches(Unit::new(*column, to)))
                };
                keys.meets_key(Unit::data(host.subtree), host.key) || moving.targets().any(under)
            }
        };
        reads.any_since(lease, explains).then_some(subtree)
    }

    /// Whether commits outside the transaction are why `batch` has no
    /// value to keep in the Merk `subtree`: every node of that Merk whose
    /// value the batch keeps and that is not there is one such a commit
    /// took away, and there is one. A commit took a node away where the
    /// keep names a read the transaction can date, the key set of a commit
    /// since that read holds the node's key, and the committed version the
    /// operation reads has no node under it.
    ///
    /// What is not there for another reason leaves the refusal what it
    /// was: a node the transaction deleted itself, a Merk that it dropped
    /// or cleared itself or that is below one it did, a keep that names no
    /// read, and a read it cannot date. Where the Merk is not entered in
    /// the committed version and the transaction has dropped or cleared
    /// anything, it does not say whose drop it was. A drop of a Merk above
    /// this one by a commit outside is not told either: its key set does
    /// not name this subtree.
    ///
    /// Only a refusal asks, so no write that is taken pays for it.
    fn taken(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
        subtree: Subtree,
    ) -> Result<bool, TxnError> {
        if batch.leaves(subtree) {
            return Ok(false);
        }
        let Some(merk) = batch.merks.iter().find(|merk| merk.subtree == subtree) else {
            return Ok(false);
        };
        let (path, guard) = (&self.path, &op.guard);
        let State {
            directory,
            set,
            reads,
            buffers,
            lease,
            ..
        } = state;
        // What the committed version has of the Merk, and whether what the
        // transaction dropped or cleared itself hides it.
        let opened = Opened::at(directory, path, guard, op.at)?;
        let entered = opened.root(path, guard, &subtree)?;
        let hidden = match entered {
            Some(_) => opened.seen(path, guard, set, &subtree)?.is_none(),
            None => set.leaving().next().is_some(),
        };
        if hidden {
            return Ok(false);
        }
        let unit = Unit::data(subtree);
        let mut pages = path.committed_pages(guard, op.at, *lease, buffers);
        let mut taken = false;
        for node in merk.nodes {
            if node.value != ValuePut::Keep {
                continue;
            }
            match set.own(unit, node.key) {
                Own::Unwritten => {}
                // Its own node is there, with a value to keep.
                Own::Node(_) => continue,
                Own::Deleted | Own::Put(_) => return Ok(false),
            }
            if find(&mut pages, entered.flatten(), node.key)?.is_some() {
                continue;
            }
            let since = node
                .at
                .map(|handle| reads.since(handle.lease(), op.at, unit, node.key));
            if since != Some(Since::Written) {
                return Ok(false);
            }
            taken = true;
        }
        Ok(taken)
    }

    /// Checks a batch that is taken by key against what the transaction
    /// has written, as one that is given no tree types is checked
    /// ([`WriteSet::admits`]): by key nothing asks the tree type of a
    /// subtree. The refusal is that of [`Self::kinds_by_key`]. Nothing is
    /// added to the write set here.
    ///
    /// Before that, the batch is held to what it says a subtree is not
    /// under ([`SubtreeWrite::NotUnder`]): where the transaction has the
    /// subtree under that node ([`Self::hangs_under`]), the batch is
    /// refused for it ([`BatchError::EnteredSince`]).
    fn admit_by_key(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
    ) -> Result<(), TxnError> {
        for (subtree, host) in batch.not_under() {
            if self.hangs_under(state, op, subtree, host)? {
                return Err(BatchError::EnteredSince { subtree }.into());
            }
        }
        let admitted = state.set.admits(batch);
        admitted.map_err(|refused| Self::kinds_by_key(state, refused))
    }

    /// The refusal of nodes and flat records in one data column
    /// ([`BatchError::NotFlat`], [`BatchError::NotMerk`]) as a batch that
    /// is taken by key is told it. A batch that was given the tree types
    /// that keep flat records, in a transaction that a commit has met,
    /// is told a conflict ([`BatchError::BothByKey`]): pages would say
    /// whether the tree type of the subtree takes both, and it has none.
    /// Every other batch is told the refusal as it is.
    fn kinds_by_key(state: &State<'s>, refused: BatchError) -> TxnError {
        let subtree = match refused {
            BatchError::NotFlat { unit } => unit.subtree,
            BatchError::NotMerk { subtree } => subtree,
            refused => return refused.into(),
        };
        match state.kinds.is_some() && state.set.met() > 0 {
            true => BatchError::BothByKey { subtree }.into(),
            false => refused.into(),
        }
    }

    /// Adds a batch to a write set that is served by key: no page is
    /// changed, and every value the batch keeps is copied now. What a
    /// move decides is refused before ([`Self::guard_batch`]).
    fn write_by_key(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
    ) -> Result<Applied, TxnError> {
        let path = &self.path;
        // The lease a handle of this operation's view is of: the frames',
        // for a scope that keeps its writes in the write set beside them.
        let current = (state.frames.as_ref()).map_or(state.lease, |frames| frames.tree.lease());
        Self::date_drops(&state.set, &state.reads, op.at, current, batch)?;
        // What the batch states of a subtree as its writer found it is
        // taken by key as it is here, and judged where it is laid out.
        let judged = self.judged_by_key(state, op, batch)?;
        let stated = batch;
        let took = judged.as_ref().map_or(&[][..], |(_, took)| took);
        let batch = &match &judged {
            Some((subtrees, _)) => Batch { subtrees, ..*batch },
            None => *batch,
        };
        // What a drop or a clear takes with it is the directory's to say,
        // which the frames have: by key a load is taken beside neither
        // (LD6).
        if batch.has_leaves()
            && let Some(load) = batch.merks.iter().find(|merk| is_load(merk))
        {
            let subtree = load.subtree;
            return Err(BatchError::LoadBeside { subtree }.into());
        }
        for record in batch.records {
            // The transaction has written no node of the subtree since it
            // last dropped or cleared it, or the write set would not admit
            // the record: the subtree holds nodes if it has a root.
            let unit = record.unit();
            let flat = unit.column != Column::Data || batch.leaves(unit.subtree);
            if !flat && self.rooted(state, op, &unit.subtree)? {
                return Err(Self::kinds_by_key(state, BatchError::NotFlat { unit }));
            }
        }
        let read = Kept::of(&state.set, &state.reads, op.at, current, batch);
        let mut kept = Vec::new();
        let mut empty = Vec::with_capacity(batch.merks.len());
        let mut entry: EntryId = 0;
        for merk in batch.merks {
            let subtree = merk.subtree;
            let left = batch.leaves(subtree);
            let rootless = left || !self.rooted(state, op, &subtree)?;
            if is_load(merk) {
                // A load is the whole of a Merk that is entered and had no
                // root: both are checked where the write is taken (LD6).
                let refused = match self.entered_after(state, op, batch, subtree) {
                    Err(refused) => Some(refused),
                    Ok(None) => Some(BatchError::NotEntered { subtree }.into()),
                    Ok(Some(entered)) if !rootless && !entered.by_the_batch => {
                        let fault = WholeFault::HasRoot;
                        Some(BatchError::NotWhole { subtree, fault }.into())
                    }
                    Ok(Some(_)) => None,
                };
                if let Some(refused) = refused {
                    // Told as where the batch is laid out: by what the
                    // commits did that the transaction took in (CF10),
                    // and then by its look (LD6).
                    let refused = self.told(state, op, batch, refused);
                    return Err(self.since_look(state, op, batch, refused));
                }
            }
            empty.push(rootless);
            for node in merk.nodes {
                entry += 1;
                if node.value != ValuePut::Keep {
                    continue;
                }
                let unread = read.unread.is_some_and(|(at, ..)| at == entry - 1);
                let value = match state.set.own(Unit::data(subtree), node.key) {
                    // What the batch itself drops or clears is gone before
                    // its nodes are written, the transaction's own node
                    // with it.
                    _ if left => None,
                    Own::Node(id) => match state.set.node_value(id) {
                        Some(NodeValue::Bytes(value)) => Some(value.to_vec()),
                        // A value that a load put into the value log.
                        Some(NodeValue::Stored(stored)) => {
                            let (values, mut buf) = (path.values, ValueBuf::new());
                            let value = read_placed(values, stored.pointer, stored.owner, &mut buf);
                            Some(value?.to_vec())
                        }
                        // The node is one of the frames, which hold its
                        // value: the batch is one that is not laid out.
                        None => self.framed_value(state, op, &subtree, node.key)?,
                    },
                    Own::Deleted | Own::Put(_) => None,
                    Own::Unwritten => {
                        let seen = self.seen(state, &op.guard, op.at, &subtree)?;
                        let root = seen.flatten();
                        let mut pages =
                            path.committed_pages(&op.guard, op.at, state.lease, &mut state.buffers);
                        match find(&mut pages, root, node.key)? {
                            // An unlinked record under the key is no
                            // node, and has no value to keep.
                            None => None,
                            // A committed value, and no read of it is
                            // named: refused before the value is read.
                            Some(_) if unread => {
                                return Err(BatchError::NoRead { subtree }.into());
                            }
                            Some(address) => Some(Self::read_value(&mut pages, address)?),
                        }
                    }
                };
                let Some(value) = value else {
                    let refused = BatchError::NoValue { subtree }.into();
                    return Err(self.told(state, op, batch, refused));
                };
                kept.push((entry - 1, value));
            }
            entry += merk.removed.len() as EntryId;
        }
        let cut = self.cut(state, op, batch)?;
        // A load that is taken by key has no page. Its values that are too
        // long for a cell go into the value log all the same, for no page,
        // and the write set keeps where they are: when its frames are
        // made, the load is laid out from there.
        let stored = spill(path, &mut state.loaded, batch)?;
        if batch.has_leaves() {
            // The cells of a Merk that leaves stay in their pages: every
            // handle that was read before ends (PN8).
            state.renew_lease();
            state.lease_at = Some(op.at);
        }
        let first = state
            .set
            .add(stated, op.at, &empty, &cut, &[], &stored, took);
        forget_looks(&mut state.looks, batch, took);
        for (offset, value) in kept {
            state.set.keep(first + offset, &value);
        }
        // No handle is handed back: the records have no cells.
        for (offset, unit, key) in &read.met {
            state.set.meet_kept(first + offset, *unit, key);
        }
        Ok(Applied::default())
    }

    /// The bytes of the value of the committed cell at `address`, wherever
    /// the value is.
    fn read_value(
        pages: &mut CommittedPages<'_, 's>,
        address: CellAddress,
    ) -> Result<Vec<u8>, TxnError> {
        let node = pages.pinned(address)?;
        let mut buf = ValueBuf::new();
        Ok(read_value(pages.values, &node, &mut buf)?.to_vec())
    }

    fn get_in(
        &self,
        who: Who,
        unit: Unit,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin(state, false)?;
        self.guard_moved(state, &op, who, unit.subtree)?;
        self.guard_records(state, &op.guard, op.at, who, unit, Some(key))?;
        self.claim_read(state, &op.guard, op.at, who, unit)?;
        // A node that a write of the transaction left with no link to it
        // is a record of its key in the transaction's pages. The write
        // set has the node it wrote there before, or nothing.
        if self.left_record(state, &op.guard, unit, key, out)? {
            return Ok(true);
        }
        match state.set.own(unit, key) {
            Own::Put(value) => {
                out.extend_from_slice(value);
                Ok(true)
            }
            Own::Deleted => Ok(false),
            Own::Node(_) => Err(TxnError::Damaged("a Merk node is read as a flat record")),
            // No record is read under a subtree that is not entered, or
            // that went with one the transaction dropped or moved. The
            // committed state has the records of a subtree that the
            // transaction moved under the prefix it took the subtree from.
            Own::Unwritten => {
                let mut opened = state.directory.take();
                let under = self.committed_side(state, &mut opened, &op.guard, op.at, unit.subtree);
                state.directory = opened;
                match under? {
                    Some(under) => {
                        let unit = Unit::new(unit.column, under);
                        self.committed_record(state, &op, unit, key, out)
                    }
                    None => Ok(false),
                }
            }
        }
    }

    fn committed_record(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        unit: Unit,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TxnError> {
        let path = &self.path;
        stored_key(&mut state.key, &unit.subtree, key);
        let tree = path.keyspaces.of(unit.column);
        Ok(tree.get(&path.committed(&op.guard, op.at), &state.key, out)?)
    }

    /// Appends to `out` the bytes of the unlinked record that the
    /// committed version `at` holds under `key` of `subtree`, and says
    /// whether it holds one (`super::unlinked`). The caller has found no
    /// node of the Merk's tree under the key.
    ///
    /// No record is read under a subtree without its entry. Whether the
    /// subtree holds unlinked records at all is looked up once for the
    /// version ([`Opened::has_unlinked`]), and where it holds none,
    /// nothing else is read.
    fn committed_unlinked(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: &Subtree,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TxnError> {
        let path = &self.path;
        let opened = Opened::at(&mut state.directory, path, guard, at)?;
        let entered = opened.root(path, guard, subtree)?.is_some();
        if !entered || !opened.has_unlinked(path, guard, subtree)? {
            return Ok(false);
        }
        let pages = path.committed(guard, at);
        Ok(unlinked::get(
            &path.keyspaces.data,
            &pages,
            subtree,
            key,
            out,
        )?)
    }

    /// Whether the committed version `at` holds unlinked records under
    /// `subtree`, for a cursor that reads that version beside the
    /// transaction's writes. The cursor pins `at` and has found the subtree
    /// entered there. What the transaction found for the version is not
    /// looked up again.
    pub(crate) fn committed_has_unlinked(
        &self,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: &Subtree,
    ) -> Result<bool, TxnError> {
        let mut state = self.lock();
        let path = &self.path;
        // The transaction keeps the directory of one version, the one it
        // read last: a cursor of another version asks for itself.
        if (state.directory.as_ref()).is_some_and(|opened| opened.version() != at) {
            let pages = path.committed(guard, at);
            return Ok(unlinked::any(&path.keyspaces.data, &pages, subtree)?);
        }
        let opened = Opened::at(&mut state.directory, path, guard, at)?;
        opened.has_unlinked(path, guard, subtree)
    }

    fn committed_get_in(
        &self,
        who: Who,
        unit: Unit,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin(state, false)?;
        self.claim_read(state, &op.guard, op.at, who, unit)?;
        let opened = Opened::at(&mut state.directory, &self.path, &op.guard, op.at)?;
        match opened.root(&self.path, &op.guard, &unit.subtree)? {
            Some(_) => self.committed_record(state, &op, unit, key, out),
            None => Ok(false),
        }
    }

    /// The root cell of the Merk `subtree` in the committed version `at`,
    /// read under `guard`: none for a Merk with no node, and for a subtree
    /// that is not entered there.
    fn committed_root(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: &Subtree,
    ) -> Result<Option<CellAddress>, TxnError> {
        let opened = Opened::at(&mut state.directory, &self.path, guard, at)?;
        Ok(opened.root(&self.path, guard, subtree)?.flatten())
    }

    /// Whether the committed version `at` has records of `subtree` for the
    /// transaction to read beside its own, and where the root of its Merk
    /// is: `None` for a subtree that is not entered there, or that is
    /// below one the transaction dropped or cleared ([`Opened::seen`]).
    fn seen(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: &Subtree,
    ) -> Result<Option<Option<CellAddress>>, TxnError> {
        let State { directory, set, .. } = state;
        let opened = Opened::at(directory, &self.path, guard, at)?;
        opened.seen(&self.path, guard, set, subtree)
    }

    /// Whether the Merk `subtree` has a root as a transaction with no
    /// frames sees it: the one its writes gave it last, and otherwise the
    /// committed one.
    fn rooted(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        subtree: &Subtree,
    ) -> Result<bool, TxnError> {
        if state.set.enters_if_absent(subtree) {
            // Whether such an enter found the subtree, with the root it
            // had, is what a read of the subtree asks.
            return self.said(state, op, *subtree, |view| {
                view.is_some_and(|view| view.root_key.is_some())
            });
        }
        match state.set.rooted(subtree) {
            Some(rooted) => Ok(rooted),
            None => {
                let seen = self.seen(state, &op.guard, op.at, subtree)?;
                Ok(seen.flatten().is_some())
            }
        }
    }

    /// Shows `read` what the subtree directory holds of `subtree` as `who`
    /// sees it, or `None` for a subtree that is not entered: the frames'
    /// directory, which has the enters, drops, clears and roots of every
    /// write that is laid out, and otherwise what the write set says of
    /// the subtree over the entry of the committed version the operation
    /// reads.
    ///
    /// The write set answers where the transaction has no frames, and for
    /// a scope whose writes are kept in it (`crate::scope`): the frames do
    /// not show those. Every write of the set is asked, laid out or not.
    /// A unit that `who` reads has no write of another open scope, and no
    /// other open scope has taken a subtree above it (SC3).
    ///
    /// The entry of a Merk is of the Merk's unit (SC2): the read claims
    /// its data column.
    fn subtree_in<R>(
        &self,
        who: Who,
        subtree: Subtree,
        read: impl FnOnce(Option<SubtreeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin(state, false)?;
        self.guard_moved(state, &op, who, subtree)?;
        self.claim_read(state, &op.guard, op.at, who, Unit::data(subtree))?;
        if who.id().is_none_or(|id| state.scopes.laid(id))
            && let Some(frames) = Woken::wake(&mut state.frames, &op.guard)
        {
            let entry = frames.entry(&subtree)?;
            let view = entry.as_ref().map(SubtreeView::of);
            note_look(&mut state.looks, subtree, op.at, view.as_ref());
            return Ok(read(view));
        }
        let (rootless, shown) = self.said(state, &op, subtree, |view| {
            let rootless = view.is_some_and(|view| view.root_key.is_none());
            (rootless, read(view))
        })?;
        let looked = rootless.then_some(SubtreeView::ROOTLESS);
        note_look(&mut state.looks, subtree, op.at, looked.as_ref());
        Ok(shown)
    }

    /// Shows `read` what the transaction's write set says of `subtree`
    /// over the committed version that `op` reads, or `None` for a subtree
    /// that is not entered: what a transaction with no frames answers.
    ///
    /// The subtree is the committed one, the transaction's own, or gone
    /// ([`ByKey::standing`]). The committed one is shown as the committed
    /// version has it, with the root the transaction's writes gave it and
    /// not where the transaction took a subtree above it. Its own is
    /// shown as the enter that made it states it.
    fn said<R>(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        subtree: Subtree,
        read: impl FnOnce(Option<SubtreeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let State { directory, set, .. } = state;
        self.said_over(set, directory, &op.guard, op.at, subtree, read)
    }

    /// [`Self::said`] of the write set `set` over the committed version
    /// `at`, whose directory is kept in `slot`.
    fn said_over<R>(
        &self,
        set: &WriteSet,
        slot: &mut Option<Opened>,
        guard: &OperationGuard<'s>,
        at: CommitVersion,
        subtree: Subtree,
        read: impl FnOnce(Option<SubtreeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let ops = set.ops();
        let mut by_key = ByKey::new(&self.path, guard, at, set, slot)?;
        let Said { base, if_absent } = set.subtree(&subtree, ops);
        let entered = match by_key.standing(subtree, ops)? {
            Standing::Gone => return Ok(read(None)),
            Standing::Committed => {
                let (root, stated) = match base {
                    OwnSubtree::Unwritten { root, stated } => (root, stated),
                    OwnSubtree::Entered { .. } | OwnSubtree::Gone => (None, Restated::default()),
                };
                let opened = by_key.opened;
                let entry = opened.seen_entry(&self.path, guard, set, &subtree)?;
                return Ok(read(entry.map(|entry| {
                    let view = SubtreeView::of(entry);
                    stated.of(SubtreeView {
                        root_key: root.unwrap_or(view.root_key),
                        ..view
                    })
                })));
            }
            Standing::Own(entered) => entered,
        };
        let view = match base {
            OwnSubtree::Entered { view, op } if op == entered => Some(view),
            _ => (if_absent.iter()).find_map(|(view, at)| (*at == entered).then_some(*view)),
        };
        // A subtree that was entered and not written is named by no drop:
        // it went with a subtree above it that left since.
        let left = set.left_after(entered);
        let gone = !left.is_empty() && by_key.below(subtree, &left, Some((entered, ops)))?;
        Ok(read(view.filter(|_| !gone)))
    }

    /// Whether `subtree` is entered once the subtrees of `batch` are
    /// entered, as a transaction with no frames to ask says it
    /// ([`ByKey`]), or `None` for one that is not. It is asked for a load
    /// that is taken by key, whose batch drops and clears nothing
    /// ([`BatchError::LoadBeside`]) and holds no move
    /// ([`Self::guard_batch`]): what was entered before the batch
    /// ([`Self::said`]) is entered then.
    ///
    /// - A subtree that the batch enters as a new one
    ///   ([`SubtreeWrite::Enter`]) is entered, and its Merk has no node
    ///   then. The enter is refused where the subtree is entered before
    ///   the batch ([`BatchError::Entered`]);
    /// - a subtree that the batch enters if it is absent is the one that
    ///   is entered before the batch, or a new one;
    /// - an enter that makes a subtree is refused where the host it names
    ///   is in a subtree that is not entered, by an enter that stands
    ///   before it or from before the batch
    ///   ([`BatchError::NotEntered`]);
    /// - any other subtree is entered where it is entered before the
    ///   batch.
    fn entered_after(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
        subtree: Subtree,
    ) -> Result<Option<Entered>, TxnError> {
        let stays = self.said(state, op, subtree, |view| view.is_some())?;
        let enters = || batch.subtrees.iter().filter_map(SubtreeWrite::entering);
        let found = Entered {
            by_the_batch: false,
        };
        let Some((at, enter)) = enters()
            .enumerate()
            .find(|(_, enter)| enter.subtree == subtree)
        else {
            return Ok(stays.then_some(found));
        };
        match (stays, enter.if_absent) {
            (true, true) => return Ok(Some(found)),
            (true, false) => return Err(BatchError::Entered { subtree }.into()),
            (false, _) => {}
        }
        if let Some(host) = enter.host {
            let subtree = host.subtree;
            let entered_before = enters().take(at).any(|enter| enter.subtree == subtree);
            if !entered_before && !self.said(state, op, subtree, |view| view.is_some())? {
                return Err(BatchError::NotEntered { subtree }.into());
            }
        }
        Ok(Some(Entered { by_the_batch: true }))
    }

    /// The refusal `error` of `batch`, which says so where a commit
    /// outside the transaction is why a load of the batch was refused
    /// ([`BatchError::MerkTaken`], `transactions.md` LD6). All of this
    /// holds then:
    ///
    /// - the refusal is that the load's subtree is not entered, or that
    ///   its Merk has a root;
    /// - the transaction remembers a look at the subtree that found it
    ///   entered with no root ([`State::looks`]), at an earlier version
    ///   than the operation reads;
    /// - the batch drops, clears and moves no subtree: where it does, it
    ///   may be why. Nor did a write of the transaction since the look,
    ///   which forgets every look ([`forget_looks`]);
    /// - no write of the transaction says anything of the Merk's root, an
    ///   enter of the subtree if it was absent aside
    ///   ([`WriteSet::states_root`]);
    /// - the committed version that the operation reads is why
    ///   ([`Self::outside`]).
    ///
    /// Every other refusal is as it was, and so is this one where a read
    /// that would tell fails.
    fn since_look(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
        error: TxnError,
    ) -> TxnError {
        let (subtree, rooted) = match &error {
            TxnError::Batch(BatchError::NotWhole {
                subtree,
                fault: WholeFault::HasRoot,
            }) => (*subtree, true),
            TxnError::Batch(BatchError::NotEntered { subtree }) => (*subtree, false),
            _ => return error,
        };
        let loads = |merk: &MerkWrite<'_>| merk.subtree == subtree && is_load(merk);
        let looked = state.looks.get(&subtree);
        if !looked.is_some_and(|looked| *looked < op.at)
            || !batch.merks.iter().any(loads)
            || batch.moves().next().is_some()
            || state.set.states_root(&subtree).is_some()
            || self.leaves_now(state, op, batch)
        {
            return error;
        }
        match self.outside(state, op, subtree, rooted).unwrap_or(false) {
            true => BatchError::MerkTaken { subtree }.into(),
            false => error,
        }
    }

    /// Whether `batch` drops or clears a subtree as the transaction has
    /// the subtrees now: a drop of a subtree if it is entered counts
    /// where the subtree hangs under the node it names
    /// ([`Self::hangs_under`]), and where the read that would tell fails.
    fn leaves_now(&self, state: &mut State<'s>, op: &Op<'s>, batch: &Batch<'_>) -> bool {
        batch.subtrees.iter().any(|write| match *write {
            SubtreeWrite::DropIfEntered { subtree, host } => {
                (self.hangs_under(state, op, subtree, host)).unwrap_or(true)
            }
            _ => write.leaves(),
        })
    }

    /// Whether the committed version that `op` reads is why a load into
    /// `subtree` is refused, and no write of the transaction: with
    /// `rooted`, that version has the subtree with a root, and otherwise
    /// it has no subtree there. The write set says nothing that puts
    /// another subtree in its place or takes it out
    /// ([`Standing::Committed`]), and no move of the transaction decides
    /// what is under it ([`Opened::moved`]).
    fn outside(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        subtree: Subtree,
        rooted: bool,
    ) -> Result<bool, TxnError> {
        let State { directory, set, .. } = state;
        let mut by_key = ByKey::new(&self.path, &op.guard, op.at, set, directory)?;
        if by_key.standing(subtree, set.ops())? != Standing::Committed {
            return Ok(false);
        }
        let opened = by_key.opened;
        if set.has_moves() && opened.moved(&self.path, &op.guard, set, &subtree)? {
            return Ok(false);
        }
        let entered = opened.root(&self.path, &op.guard, &subtree)?;
        Ok(match rooted {
            true => entered.flatten().is_some(),
            false => entered.is_none(),
        })
    }

    /// Whether `subtree` is of a tree that keeps its data as flat records,
    /// by `flat`, as the transaction has the subtree over the committed
    /// version `at`: the tree type of its own enter or statement, and
    /// otherwise of the entry that version has. With no `flat` it is not.
    ///
    /// The directory of the version is the transaction's own, or `pinned`
    /// for a cursor, which keeps the one of the version it pinned. Frames
    /// that are laid out over `at` show the same, and are asked first.
    fn keeps_flat(
        &self,
        state: &mut State<'s>,
        pinned: Option<&mut Option<Opened>>,
        (guard, at): (&OperationGuard<'s>, CommitVersion),
        (who, subtree): (Who, Subtree),
        flat: Option<FlatKinds>,
    ) -> Result<bool, TxnError> {
        let Some(flat) = flat else {
            return Ok(false);
        };
        let read = |view: Option<SubtreeView<'_>>| view.is_some_and(|view| flat(view.tree_type));
        if who.id().is_none_or(|id| state.scopes.laid(id))
            && let Some(frames) =
                Woken::wake(&mut state.frames, guard).filter(|frames| frames.base() == at)
        {
            let entry = frames.entry(&subtree)?;
            return Ok(read(entry.as_ref().map(SubtreeView::of)));
        }
        let State { directory, set, .. } = state;
        let slot = pinned.unwrap_or(directory);
        self.said_over(set, slot, guard, at, subtree, read)
    }

    /// Those of the subtrees the transaction has written that are below
    /// one that `batch` drops or clears, where the transaction has no
    /// frames to ask ([`ByKey::cut`]).
    fn cut(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        batch: &Batch<'_>,
    ) -> Result<Vec<Subtree>, TxnError> {
        let leaving = batch.leaving();
        if leaving.is_empty() {
            return Ok(Vec::new());
        }
        let State {
            directory,
            set,
            written,
            ..
        } = state;
        ByKey::new(&self.path, &op.guard, op.at, set, directory)?.cut(written, &leaving)
    }

    /// Shows `read` the node under `key` as the transaction has it: in its
    /// frames, which show its whole view, or as the record it wrote. Where
    /// it serves its records by key and has written none under `key`,
    /// `read` is handed back: the node is then a committed one.
    fn own_node<R, F>(
        &self,
        state: &mut State<'s>,
        op: &Op<'s>,
        (subtree, key): (Subtree, &[u8]),
        beside: Beside<'_>,
        kind: Kind<'_, 's>,
        read: F,
    ) -> Result<Result<R, F>, TxnError>
    where
        F: FnOnce(Option<NodeView<'_>>) -> R,
    {
        let (hint, children) = match beside {
            Beside::Hint(hint) => (hint, None),
            Beside::Children(children) => (None, children),
        };
        // A flat record that the frames have under the key, where no node
        // of the tree is there.
        let record = 'framed: {
            let Some(mut frames) = Woken::wake(&mut state.frames, &op.guard) else {
                break 'framed None;
            };
            // The frames show the transaction's view (WT3): the node is
            // where a good handle says, or where its key leads to.
            let followed = hint.and_then(|handle| frames.follow(handle, key));
            let at = match followed {
                Some(at) => {
                    state.followed += 1;
                    Some(at)
                }
                None => {
                    let entry = frames.entry(&subtree)?;
                    let root = entry.as_ref().and_then(|entry| entry.root());
                    // Where the frames last saw the node, or where its key
                    // leads to (`super::places`).
                    let root = root.map(|root| root.address);
                    let (found, kept) = frames.sought(&subtree, root, key)?;
                    match kept && found.is_some() {
                        true => state.placed += 1,
                        false => state.keyed += 1,
                    }
                    if found.is_none() && entry.is_some() {
                        // No node of the tree is under the key, which can
                        // hold an unlinked record.
                        let mut record = Vec::new();
                        if frames.unlinked(&self.path, &subtree, key, &mut record)? {
                            let own = frames.left_own(&subtree, key);
                            break 'framed Some((record, own));
                        }
                    }
                    found
                }
            };
            if at.is_some() {
                state.reads.note_frames(frames.lease(), op.at);
            }
            if let (Some(at), Some(children)) = (at, children) {
                child_keys(&mut frames.tree, at, children)?;
            }
            return show_framed(&mut frames, at, read).map(Ok);
        };
        if let Some((record, left_own)) = record {
            // The frames are let go: what kind of tree the subtree is of
            // is asked of the state. A node that the transaction itself
            // left unlinked is its node, under whatever tree: the record
            // that its own write left in that form. A node that a write
            // left with no link to it under a tree that keeps flat
            // records is a flat record of that tree, also where the
            // transaction wrote the node before.
            let own = state.set.own(Unit::data(subtree), key);
            let its_node = left_own && matches!(own, Own::Node(_));
            if !its_node && kind(self, state)? {
                return Ok(Ok(read(Some(NodeView::flat(key, &record)))));
            }
            let node = unlinked::decode(key, &record)?;
            return Ok(Ok(read(Some(NodeView::unlinked(node)))));
        }
        let own = state.set.own(Unit::data(subtree), key);
        if own != Own::Unwritten {
            state.keyed += 1;
        }
        match own {
            Own::Node(id) => {
                let record = NodeView::record(&state.set, id, self.path.values);
                Ok(Ok(read(Some(record))))
            }
            Own::Deleted => Ok(Ok(read(None))),
            Own::Put(_) => self.own_flat(state, subtree, key, kind, read).map(Ok),
            Own::Unwritten => Ok(Err(read)),
        }
    }

    /// Shows `read` the flat record that the transaction has put under
    /// `key` in the data column of `subtree`, where `kind` says that the
    /// subtree is of a tree that keeps its data as flat records, and
    /// under any other subtree the unlinked record that it is, as the
    /// frames show it.
    fn own_flat<R>(
        &self,
        state: &mut State<'s>,
        subtree: Subtree,
        key: &[u8],
        kind: Kind<'_, 's>,
        read: impl FnOnce(Option<NodeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let raw = kind(self, state)?;
        let Own::Put(value) = state.set.own(Unit::data(subtree), key) else {
            return Err(TxnError::Damaged("a flat record is read as a Merk node"));
        };
        match raw {
            true => Ok(read(Some(NodeView::flat(key, value)))),
            false => {
                let node = unlinked::decode(key, value)?;
                Ok(read(Some(NodeView::unlinked(node))))
            }
        }
    }

    fn node_in<R>(
        &self,
        who: Who,
        subtree: Subtree,
        key: &[u8],
        hint: Option<NodeHandle>,
        flat: Option<FlatKinds>,
        read: impl FnOnce(Option<NodeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin_shown(state, who, Unit::data(subtree), true)?;
        // What kind of tree the subtree is of, as this operation reads it.
        let kind: Kind<'_, 's> =
            &mut |txn, state| txn.keeps_flat(state, None, (&op.guard, op.at), (who, subtree), flat);
        let read = match self.unlaid_node(state, &op, who, (subtree, key), kind, read)? {
            Ok(shown) => return Ok(shown),
            Err(read) => read,
        };
        let beside = Beside::Hint(hint);
        let read = match self.own_node(state, &op, (subtree, key), beside, kind, read)? {
            Ok(shown) => return Ok(shown),
            Err(read) => read,
        };
        // What the transaction dropped hides the Merks below it, also from
        // a handle.
        let seen = self.seen(state, &op.guard, op.at, &subtree)?;
        let root = seen.flatten();
        let lease = state.lease;
        let mut pages = (self.path).committed_pages(&op.guard, op.at, lease, &mut state.buffers);
        let followed = (hint.filter(|_| root.is_some()))
            .and_then(|handle| follow(&mut pages, lease, handle, key));
        // Where the transaction last saw the committed node under this
        // lease, or where its key leads to (`super::places`).
        let kept = match followed {
            Some(_) => None,
            None if root.is_none() => None,
            None => state.seen.get(lease, &subtree, key),
        };
        let kept = match kept {
            Some(Place::At(handle)) => follow(&mut pages, lease, handle, key).map(Some),
            Some(Place::Absent) => Some(None),
            // No read is answered from what a caller told.
            Some(Place::Told(_)) | None => None,
        };
        let at = match (followed, kept) {
            (Some(at), _) => {
                state.followed += 1;
                Some(at)
            }
            (None, Some(Some(at))) => {
                #[cfg(any(test, feature = "held_reads"))]
                held::to_the_search(&mut pages, &subtree, root, key, held::Answer::Kept(at))?;
                state.placed += 1;
                Some(at)
            }
            (None, Some(None)) => {
                #[cfg(any(test, feature = "held_reads"))]
                held::to_the_search(&mut pages, &subtree, root, key, held::Answer::Absent)?;
                state.keyed += 1;
                None
            }
            (None, None) => {
                state.keyed += 1;
                let found = match state.walked.find(root, key) {
                    Some(found) => {
                        #[cfg(any(test, feature = "held_reads"))]
                        held::to_the_search(&mut pages, &subtree, root, key, walked_answer(found))?;
                        found
                    }
                    None => find(&mut pages, root, key)?,
                };
                match found {
                    Some(at) => {
                        let handle = handle_at(&mut pages, at)?;
                        state.seen.put(subtree, key, handle);
                    }
                    None if root.is_some() => state.seen.put_absent(lease, subtree, key),
                    None => {}
                }
                found
            }
        };
        if at.is_none() {
            // No node of the tree is shown: there is no handle to watch
            // the commits for. The key can hold an unlinked record, which
            // has none.
            state.unwatch();
            let (guard, mut record) = (&op.guard, Vec::new());
            let held = seen.is_some()
                && self.committed_unlinked(state, guard, op.at, &subtree, key, &mut record)?;
            if held && kind(self, state)? {
                return Ok(read(Some(NodeView::flat(key, &record))));
            }
            let node = held.then(|| unlinked::decode(key, &record)).transpose()?;
            return Ok(read(node.map(NodeView::unlinked)));
        }
        state.reads.note(lease, op.at);
        show_walked(&mut pages, &mut state.walked, at, read)
    }

    /// The read of the node under the key `key` that a cursor of `who`
    /// over the Merk `subtree` stands on, as one operation of the
    /// transaction: what it holds is looked at once, under its lock, and
    /// every answer is of that moment.
    ///
    /// It begins as an operation does, and watches from here on, as one
    /// that may show a node; a call that fails gives the watch up again
    /// where nothing else needs it ([`State::unwatch`]). Whoever has no
    /// frames that show the transaction's moves over the cursor's version
    /// is refused where a move decides what is under the subtree, by the
    /// directory of that version, as a seek is ([`Self::cursor_side`]).
    /// Then `read`
    /// is shown the transaction's own node, or that it deleted the node,
    /// if it has a write that covers the key. With none, `read` is handed
    /// back with the cursor's committed side ([`Self::sided`]), and
    /// nothing committed is read: the cursor then reads the node of its
    /// own version (RD6) under the prefix it was told, under its own
    /// lease, and says what it read ([`Self::cursor_read`]). From here
    /// until it has, the read is under way ([`Reads::begun`]): the watch
    /// stays, and the key sets that are taken in meanwhile are kept, as
    /// many as are kept for a lease, whatever else the transaction gives
    /// up, also where it ends ([`State::end`]). It answers for no keep
    /// before it has found a node ([`Self::cursor_shown`]).
    ///
    /// `children`, where it is given, takes the key of each child of a
    /// node that is shown from a cell of the frames, in the same operation.
    /// A record of the write set names its children itself.
    pub(crate) fn cursor_node<R, F>(
        &self,
        who: Who,
        (subtree, key): (Subtree, &[u8]),
        children: Option<&mut ChildKeys>,
        pinned: Pinned<'_, 's>,
        flat: Option<FlatKinds>,
        read: F,
    ) -> Result<Result<R, (F, Sided)>, TxnError>
    where
        F: FnOnce(Option<NodeView<'_>>) -> R,
    {
        #[cfg(test)]
        self.interleave();
        let mut state = self.lock();
        let state = &mut *state;
        let Pinned {
            opened,
            guard,
            at,
            seen,
            lease,
        } = pinned;
        let unit = Unit::data(subtree);
        self.watch(state);
        let shown: Result<Result<R, (F, Sided)>, TxnError> = (|| {
            let op = self.begin(state, false)?;
            self.refuse_moved(state, opened, guard, at, who, subtree)?;
            self.claim_read(state, &op.guard, op.at, who, unit)?;
            // What kind of tree the subtree is of, as the transaction has
            // it over the version the cursor keeps.
            let kind: Kind<'_, 's> = &mut |txn, state| {
                txn.keeps_flat(state, Some(&mut *opened), (guard, at), (who, subtree), flat)
            };
            let read = match self.unlaid_node(state, &op, who, (subtree, key), kind, read)? {
                Ok(shown) => return Ok(Ok(shown)),
                Err(read) => read,
            };
            // What the transaction holds under a key it wrote is its
            // own, and so is a node that one of its writes left with no
            // link to it: the frames keep that one as a record, where
            // the cursor's version has a node of the tree.
            let unwritten = state.set.own(unit, key) == Own::Unwritten
                && !Self::left_out(state, &op, &subtree, key);
            let read = match unwritten {
                true => read,
                false => {
                    let beside = Beside::Children(children);
                    match self.own_node(state, &op, (subtree, key), beside, kind, read)? {
                        Ok(shown) => return Ok(Ok(shown)),
                        Err(read) => read,
                    }
                }
            };
            let side = self.sided(state, opened, guard, at, seen, subtree)?;
            Ok(Err((read, side)))
        })();
        match (&shown, lease) {
            // The cursor's own read is under way from here on, until the
            // cursor says what it read.
            (Ok(Err(_)), Some(lease)) => state.reads.begun(lease),
            (Ok(_), _) => {}
            (Err(_), _) => state.unwatch(),
        }
        shown
    }

    /// Appends to `out` the record that the transaction's pages keep
    /// under `key` in the data column of a subtree, of a node that a
    /// write of the transaction left with no link to it
    /// (`Awake::left_out`), and says whether they keep one: a reader of
    /// flat records is shown it from that write on, as after the commit.
    /// A newest write of the key that is not laid out is not in the
    /// pages, and the write set answers for it. A transaction whose
    /// pages left no node is answered without them.
    fn left_record(
        &self,
        state: &mut State<'s>,
        guard: &OperationGuard<'s>,
        unit: Unit,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, TxnError> {
        let leaves = (state.frames.as_ref()).is_some_and(|frames| frames.leaves());
        if unit.column != Column::Data || !leaves {
            return Ok(false);
        }
        // A flat record that the transaction put under the key, or its
        // delete of one, stands in the place of the record of the node.
        if matches!(state.set.own(unit, key), Own::Put(_) | Own::Deleted) {
            return Ok(false);
        }
        if (state.set.newest(unit, key)).is_some_and(|newest| state.set.unlaid(newest)) {
            return Ok(false);
        }
        let Some(mut frames) = Woken::wake(&mut state.frames, guard) else {
            return Ok(false);
        };
        if !frames.left_out(&unit.subtree, key) {
            return Ok(false);
        }
        frames.unlinked(&self.path, &unit.subtree, key, out)
    }

    /// Whether the frames keep, under `key` of `subtree`, the record of
    /// a node that a write of the transaction left with no link to it
    /// (`Awake::left_out`). A transaction whose frames left none is
    /// answered without them.
    fn left_out(state: &mut State<'s>, op: &Op<'s>, subtree: &Subtree, key: &[u8]) -> bool {
        if !(state.frames.as_ref()).is_some_and(|frames| frames.leaves()) {
            return false;
        }
        Woken::wake(&mut state.frames, &op.guard)
            .is_some_and(|mut frames| frames.left_out(subtree, key))
    }

    /// A cursor found a node that has a handle in the read of its own
    /// version, `pinned`, under its `lease`, that [`Self::cursor_node`]
    /// handed back to it, and is about to give the node to its caller. An
    /// unlinked record has no handle, and is not told. The lease is dated at
    /// `pinned`, if the transaction does not remember it, and the
    /// transaction watches, as when the read has ended
    /// ([`Self::cursor_read`]): the caller can hand the node's handle to
    /// another thread before that.
    pub(crate) fn cursor_shown(&self, lease: Lease, pinned: CommitVersion) {
        let mut state = self.lock();
        let state = &mut *state;
        self.watch(state);
        state.reads.note(lease, pinned);
    }

    /// A cursor ended the read of a node of its own version, `pinned`,
    /// under its `lease`, that [`Self::cursor_node`] handed back to it:
    /// `shown` says whether it was shown a node that has a handle, which
    /// an unlinked record has not. The transaction's lock
    /// was not held over that read, so what the transaction holds is
    /// looked at here, as it is now.
    ///
    /// A node that was shown dates the lease at `pinned` here as well, if
    /// the transaction does not remember it: it may have ended since the
    /// node was found. The transaction watches from here on: a keep by
    /// the node's handle is answered for where the key sets it holds
    /// reach back to `pinned`, and is taken to be met otherwise
    /// ([`Reads::since`]). With no node shown, the watch is given up
    /// where nothing else needs it ([`State::unwatch`]).
    pub(crate) fn cursor_read(&self, lease: Lease, pinned: CommitVersion, shown: bool) {
        let mut state = self.lock();
        let state = &mut *state;
        if shown {
            self.watch(state);
        }
        state.reads.ended(lease, pinned, shown);
        if !shown {
            state.unwatch();
        }
    }

    fn committed_node_in<R>(
        &self,
        who: Who,
        subtree: Subtree,
        key: &[u8],
        flat: Option<FlatKinds>,
        read: impl FnOnce(Option<NodeView<'_>>) -> R,
    ) -> Result<R, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin_shown(state, who, Unit::data(subtree), false)?;
        let root = self.committed_root(state, &op.guard, op.at, &subtree)?;
        // The committed node is found by its key, in the committed tree:
        // the transaction may have rebuilt the tree around it (RD10). It is
        // read under a lease that no other read uses, so no handle to it
        // is followed into the transaction's frames. The lease is one for
        // each version.
        let lease = match state.committed {
            Some((lease, at)) if at == op.at => lease,
            _ => {
                let lease = Lease::take();
                state.committed = Some((lease, op.at));
                lease
            }
        };
        let mut pages = (self.path).committed_pages(&op.guard, op.at, lease, &mut state.buffers);
        let at = find(&mut pages, root, key)?;
        if at.is_none() {
            state.unwatch();
            // The committed record under the key can be an unlinked one:
            // a delete with no cost is charged from it as from a node.
            let (guard, mut record) = (&op.guard, Vec::new());
            let held = self.committed_unlinked(state, guard, op.at, &subtree, key, &mut record)?;
            if held && let Some(flat) = flat {
                // The committed record is read by the tree type that the
                // same committed version has the subtree entered with.
                let opened = Opened::at(&mut state.directory, &self.path, guard, op.at)?;
                let entered = opened.tree_type(&self.path, guard, &subtree)?;
                if entered.is_some_and(flat) {
                    return Ok(read(Some(NodeView::flat(key, &record))));
                }
            }
            let node = held.then(|| unlinked::decode(key, &record)).transpose()?;
            return Ok(read(node.map(NodeView::unlinked)));
        }
        state.reads.note(lease, op.at);
        show_committed(&mut pages, at, read)
    }

    fn child_in<R>(
        &self,
        who: Who,
        subtree: Subtree,
        parent: NodeHandle,
        side: Side,
        read: impl FnOnce(Option<NodeView<'_>>) -> R,
    ) -> Result<Option<R>, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        let op = self.begin_shown(state, who, Unit::data(subtree), true)?;
        if Self::reads_by_key(state, who, Unit::data(subtree)) {
            state.unwatch();
            return Ok(None);
        }
        if let Some(mut frames) = Woken::wake(&mut state.frames, &op.guard) {
            if parent.lease() != frames.lease() {
                return Ok(None);
            }
            let child = frames.tree.page(parent.page(), |page| {
                let node = page.resolve(parent)?;
                Some(node.link(side).map(|link| link.child))
            });
            let child = match child {
                Ok(Some(child)) => child,
                // The cell left its page, or a write of the transaction
                // freed the page: the handle has ended. Any other failure
                // is of the read.
                Ok(None) | Err(TxnError::PageFreed { .. }) => return Ok(None),
                Err(error) => return Err(error),
            };
            state.followed += 1;
            if child.is_some() {
                state.reads.note_frames(frames.lease(), op.at);
            }
            return Ok(Some(show_framed(&mut frames, child, read)?));
        }
        if parent.lease() != state.lease {
            state.unwatch();
            return Ok(None);
        }
        // The parent's handle is of this lease, so the lease is dated
        // already: by the read that showed the parent.
        let unit = Unit::data(subtree);
        let lease = state.lease;
        let mut pages = (self.path).committed_pages(&op.guard, op.at, lease, &mut state.buffers);
        let mut key = std::mem::take(&mut state.key);
        key.clear();
        let child = pages.page(parent.page(), |page| {
            let node = page.resolve(parent)?;
            key.extend_from_slice(node.key());
            Some(node.link(side).map(|link| link.child))
        });
        // The handle is of this lease, which is of the version that is
        // read: the page of the parent's cell is a page of it, and a
        // failure is of the read.
        let child = match child {
            Ok(child) => child,
            Err(error) => {
                state.key = key;
                return Err(error);
            }
        };
        // A node the transaction has written since is its record now, and
        // that is read by its key (RD5).
        let stale = !matches!(state.set.own(unit, &key), Own::Unwritten);
        let (Some(child), false) = (child, stale) else {
            state.key = key;
            return Ok(None);
        };
        state.followed += 1;
        let shown = match child {
            None => Ok(read(None)),
            Some(address) => {
                // The overlay is by record (RD5): the child is the
                // transaction's node under the child's key if it wrote one.
                key.clear();
                let found = pages.page(address.page(), |page| {
                    let node = page.node(address.slot())?;
                    key.extend_from_slice(node.key());
                    Some(())
                })?;
                found.ok_or(NodeError::NoNode { address })?;
                match state.set.own(unit, &key) {
                    Own::Unwritten => {
                        show_walked(&mut pages, &mut state.walked, Some(address), read)
                    }
                    Own::Node(id) => {
                        let record = NodeView::record(&state.set, id, self.path.values);
                        Ok(read(Some(record)))
                    }
                    Own::Deleted => Ok(read(None)),
                    Own::Put(_) => Err(TxnError::Damaged("a flat record is read as a Merk node")),
                }
            }
        };
        state.key = key;
        shown.map(Some)
    }

    /// [`WriteSet::written_beside`], of the write set as it is now.
    pub(crate) fn written_beside(&self, from: &Subtree, back: bool) -> Option<Subtree> {
        self.lock().set.written_beside(from, back)
    }

    /// Whether the transaction's newest write of the record key hides or
    /// replaces the committed record, and with what: `read` is shown the
    /// write set, and the keys of `unit` whose nodes the transaction's
    /// writes left with no link, which its pages keep as records. A
    /// cursor of flat records hands in the guard and the version it
    /// reads (`records`), and is held to what a read of a flat record by
    /// key is held to first ([`Self::guard_records_now`]).
    pub(crate) fn with_set<R>(
        &self,
        who: Who,
        unit: Unit,
        records: Option<(&OperationGuard<'s>, CommitVersion)>,
        read: impl FnOnce(&WriteSet, LeftKeys<'_>) -> R,
    ) -> Result<R, TxnError> {
        let mut state = self.lock();
        let state = &mut *state;
        if let Some(pinned) = records {
            self.guard_records_now(state, pinned, who, unit, None)?;
        }
        self.claim_read_now(state, who, unit)?;
        let state = &*state;
        let left = match (unit.column, &state.frames) {
            (Column::Data, Some(frames)) => frames.left_keys(),
            _ => LeftKeys::none(),
        };
        Ok(read(&state.set, left))
    }

    /// Commits a transaction that has written nothing, and says whether it
    /// was one: such a commit succeeds and takes no version (CV2), so it
    /// needs no commit lock (CM3 step 1). What [`Self::seal`] does for an
    /// empty write set is done here: the transaction is ended as by any
    /// commit. Its savepoints go (WT8), its handles end, and it gives up
    /// its watch on the commits and what it remembers of its reads.
    ///
    /// It is refused while a scope is open or a pending mark stands (CM1),
    /// as the commit is, and while an undo scope is open or the
    /// transaction is poisoned ([`TxnError::Undo`]).
    pub(crate) fn seal_empty(&self) -> Result<bool, TxnError> {
        let mut state = self.closed()?;
        state.undo.closed().map_err(TxnError::Undo)?;
        if !state.scopes.finalized() {
            return Err(TxnError::NotFinalized);
        }
        if !state.set.is_empty() {
            return Ok(false);
        }
        state.end();
        Ok(true)
    }

    /// Hands the transaction to its commit (`transactions.md` CM3 steps 1
    /// to 4). The caller holds the commit lock, so the latest version does
    /// not move.
    ///
    /// The commits published since the transaction last looked are taken
    /// in. If one of them met a write of the transaction, the commit fails
    /// with a conflict (CF2) and the transaction is ended, its writes
    /// discarded (CM5). Otherwise its frames are made over the latest
    /// version, if they are not (WT7a), and handed over with the key set
    /// of the commit: the transaction is empty afterwards.
    ///
    /// It is refused while a scope is open (CM1), while an undo scope is
    /// open or the transaction is poisoned ([`TxnError::Undo`]), and for a
    /// write set that cannot be laid out over the committed state. The
    /// transaction is then as it was.
    pub(crate) fn seal(&self) -> Result<Sealed<'s>, TxnError> {
        let mut state = self.closed()?;
        let state = &mut *state;
        state.undo.closed().map_err(TxnError::Undo)?;
        if !state.scopes.finalized() {
            return Err(TxnError::NotFinalized);
        }
        if state.set.is_empty() {
            // The savepoints of a transaction that commits are ignored
            // (WT8), also where it commits nothing, and it is ended as by
            // any commit.
            state.end();
            return Ok(Sealed::Empty);
        }
        // The conflict is decided before anything else is read, so that no
        // error of a read the transaction has no more use for stands in
        // its place (CF6). What a drop covers below the subtree it names
        // is read from the subtree directory: a write that is met without
        // it is the conflict, whatever that read came to.
        let taken = {
            let guard = self.path.versions.guard();
            self.take_in(state, &guard, guard.latest())
        };
        if state.set.met() > 0 {
            state.end();
            return Ok(Sealed::Conflict);
        }
        taken?;
        let op = self.begin(state, false)?;
        // The values of its loads are covered before the frames are taken:
        // a refusal leaves the transaction as it was.
        self.cover(state)?;
        self.hosts_stand(state, &op)?;
        let Some(frames) = state.frames.take() else {
            if state.set.met() > 0 {
                // A commit was published since: the caller does not hold
                // the commit lock.
                state.end();
                return Ok(Sealed::Conflict);
            }
            // The write set names what the committed state does not hold.
            // The refusal that stopped the layout is the commit's answer,
            // as it was kept: no layout is made to tell it again.
            let stopped =
                (state.kept_refusal()).filter(|_| state.stuck == Some((op.at, state.set.ops())));
            if let Some(refused) = stopped {
                return Err(refused);
            }
            let (set, scopes) = (&state.set, &state.scopes);
            let lease = Lease::take();
            let built = Self::build(
                &self.path,
                &op.guard,
                op.at,
                lease,
                set,
                scopes,
                &mut state.loaded,
            );
            return Err(match built {
                Err(error) => error,
                Ok(_) => TxnError::Damaged("frames that could not be made are made"),
            });
        };
        if state.set.writes_nothing() {
            // Its drops if entered took nothing where they were laid out
            // just now, and it has no other write: it commits nothing
            // (CV2).
            drop(frames);
            state.end();
            return Ok(Sealed::Empty);
        }
        let keys = state.set.key_set();
        let pin = state.base.take();
        // The hold on the values of its loads goes to the commit, which
        // counts those that cells hold (`log-format.md` LG16).
        let loaded = std::mem::take(&mut state.loaded);
        state.end();
        let mut frames = frames;
        frames.settle_places();
        let lease = frames.tree.lease();
        let (unbound, flat) = frames.into_unbound();
        let Unbound {
            tree,
            values,
            hashes,
            directory,
            dropped,
            seen,
            ..
        } = unbound;
        Ok(Sealed::Ready(Box::new(Parts {
            base: op.at,
            pin,
            tree,
            values,
            hashes,
            flat,
            directory,
            dropped,
            keys,
            loaded,
            places: (lease, seen),
        })))
    }

    /// Holds two kinds of subtree to their hosts where the transaction's
    /// writes are laid out for its commit, and refuses the commit, with
    /// the transaction as it was, where one does not stand. Which
    /// subtrees they are is kept by the frames, where the batches are
    /// applied: it goes with a subtree to the prefix that a move of the
    /// transaction takes it to, and a refusal names the subtree by the
    /// prefix it has at the commit.
    ///
    /// - A subtree whose entry an enter if absent under an element made
    ///   ([`BatchError::HostAbsent`]): the Merk of its host is searched
    ///   for the host's key, and the commit is refused where no node is
    ///   found. The search is left out where the transaction's newest
    ///   write under that key is a node which its frames keep in its
    ///   tree: one that they did not keep as an unlinked record, and
    ///   that no later write left with no link to it (`MerkWrite`,
    ///   "Unlinked records").
    /// - A subtree that the transaction cleared
    ///   ([`BatchError::ClearedAlone`]): where it is entered with no node
    ///   under an element, the commit is refused where the cell of the
    ///   element has a pointer at its position, or the Merk of the host
    ///   has no node under the element's key.
    ///
    /// The first is asked first. Both are asked at the commit and not
    /// where a batch is taken: a writer can enter a subtree, or clear
    /// one, with one batch and write the node of its host with a later
    /// one. With no frames nothing is asked: the commit is then refused
    /// for what stopped the layout.
    fn hosts_stand(&self, state: &mut State<'s>, op: &Op<'s>) -> Result<(), TxnError> {
        let State { frames, set, .. } = state;
        if !frames
            .as_ref()
            .is_some_and(|frames| frames.holds_to_hosts())
        {
            return Ok(());
        }
        let Some(mut frames) = Woken::wake(frames, &op.guard) else {
            return Ok(());
        };
        let wrote =
            |above: &Subtree, key: &[u8]| matches!(set.own(Unit::data(*above), key), Own::Node(_));
        if let Some(subtree) = frames.unhosted(wrote)? {
            return Err(BatchError::HostAbsent { subtree }.into());
        }
        match frames.pointed_at()? {
            Some(subtree) => Err(BatchError::ClearedAlone { subtree }.into()),
            None => Ok(()),
        }
    }

    /// Makes a transaction that holds a load ready for its commit, before
    /// the commit lock is taken: its frames are made over the latest
    /// version, which lays its loads out again if a commit of another
    /// landed since its last operation, and a durable manifest covers the
    /// values they put into the value log ([`cover`]). A transaction with
    /// no load is left as it is.
    ///
    /// The commit does the same under the commit lock ([`Self::seal`]),
    /// and finds it done where this covered every value and the frames
    /// are still the ones it covered. What this comes to is the seal's to
    /// say, which decides the conflict before anything else (CF6): an
    /// error here is returned by no one, and the seal does the work that
    /// this left.
    pub(crate) fn prepare_loads(&self) {
        let mut state = self.lock();
        let state = &mut *state;
        if !state.set.has_loads() {
            return;
        }
        if self.begin(state, false).is_ok() {
            let _ = self.cover(state);
        }
    }

    /// Has a durable manifest cover the values that the loads of the
    /// transaction appended for its frames. With no frames nothing is
    /// covered: the values are appended when the frames are made.
    fn cover(&self, state: &State<'s>) -> Result<(), TxnError> {
        if state.frames.is_none() {
            return Ok(());
        }
        Ok(cover(&self.path, &state.loaded)?)
    }

    /// How many stretches of value-log files hold the values of the
    /// transaction's loads.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn loaded_runs(&self) -> usize {
        self.lock().loaded.runs()
    }
}

/// A transaction that is held for one call on its marks and its savepoints
/// (`crate::savepoint`): the call has the transaction's own lock, so the
/// write set and the scope are what it reads them to be until it returns.
pub(crate) struct Held<'t, 's>(MutexGuard<'t, State<'s>>);

impl Held<'_, '_> {
    /// Whether a scope is open.
    pub(crate) fn scope_open(&self) -> bool {
        self.0.scopes.any_open()
    }

    /// The savepoints that are set, oldest first.
    pub(crate) fn savepoints(&mut self) -> &mut Vec<Mark> {
        &mut self.0.savepoints
    }

    /// The undo scopes that are open, and the poison.
    pub(crate) fn undo(&mut self) -> &mut Undo {
        &mut self.0.undo
    }

    /// [`WriteTxn::mark`].
    pub(crate) fn mark(&self) -> Mark {
        self.0.mark()
    }

    /// [`WriteTxn::rewind`].
    pub(crate) fn rewind(&mut self, mark: Mark) -> bool {
        self.0.rewind(mark)
    }
}

impl fmt::Debug for WriteTxn<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteTxn")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

/// What a write transaction is when it is handed to its commit.
pub(crate) enum Sealed<'s> {
    /// The write set is empty: the commit succeeds and takes no version
    /// (CV2).
    Empty,
    /// A commit outside the transaction wrote a key after the transaction
    /// first wrote it (CF2). The transaction is ended.
    Conflict,
    /// The transaction's frames over the latest version, to install.
    Ready(Box<Parts<'s>>),
}

/// The frames of a transaction that commits (CM3 steps 6 and 7).
///
/// Parts that are dropped and not installed give up their private copies
/// and the page ids they took, as a rollback does (CM5).
pub(crate) struct Parts<'s> {
    /// The latest version, which the frames are built over.
    pub(crate) base: CommitVersion,
    /// The pin on it. The commit keeps it until it has installed.
    pub(crate) pin: Option<VersionPin<'s>>,
    /// The private tree pages, with the run of each.
    pub(crate) tree: super::pages::TreePages<'s>,
    /// The values of tree cells that are out of line: those the commit
    /// logs, and the pointers it releases.
    pub(crate) values: lignin_tree::value::TreeValues,
    /// The hashes that are stale in the tree pages. The commit evaluates
    /// them all before it logs a page (CM3 step 5), with the rules of its
    /// caller and [`TreeValues::reader`](lignin_tree::value::TreeValues::reader)
    /// for the values.
    pub(crate) hashes: lignin_tree::hash::Hashes,
    /// The flat pages (`lignin_tree::flat`, "What a commit writes"). The
    /// commit takes the writer out, under its own guard, when it installs
    /// them.
    pub(crate) flat: super::frames::FlatFrames<'s, 's, super::path::Idle>,
    /// The subtree directory as the flat pages have it: the handle of the
    /// version the commit publishes, for the readers after it
    /// (`lignin_tree::directory`, "A handle is of the pages it was loaded
    /// from").
    pub(crate) directory: Directory,
    /// What each Merk that the transaction dropped or cleared left: the
    /// reclaimer's work (TREE-09), which begins when no pin can read it
    /// (CL6). The same is in the directory's own records
    /// ([`Directory::drops`]).
    pub(crate) dropped: Vec<lignin_tree::directory::Dropped>,
    /// The key set of the commit (CF1).
    pub(crate) keys: super::key::KeySet,
    /// The values that the transaction's loads put into the value log,
    /// with the hold on their files: the commit acquires the pointers that
    /// cells of the tree pages hold, and gives the hold up when they are
    /// counted (`super::load`).
    pub(crate) loaded: Loaded,
    /// Where the transaction saw the nodes it asked for by their keys,
    /// which the commit hands over with the version it publishes
    /// ([`Commits::hand_over`](super::Commits::hand_over)).
    pub(crate) places: (Lease, Places),
}

/// Shows the cell at `at` in the frames, or no node.
fn show_framed<R>(
    frames: &mut Awake<'_, '_>,
    at: Option<CellAddress>,
    read: impl FnOnce(Option<NodeView<'_>>) -> R,
) -> Result<R, TxnError> {
    let Some(address) = at else {
        return Ok(read(None));
    };
    let Unbound {
        tree,
        values,
        source,
        hashes,
        ..
    } = &mut **frames;
    let stale = hashes.stale(address);
    let shown = tree.shown_node(address, |node, committed| {
        let view = NodeView::framed(node, values, source, committed, stale);
        read(Some(view))
    })?;
    Ok(shown.ok_or(NodeError::NoNode { address })?)
}

/// Shows the committed cell at `at`, or no node, and keeps it among the
/// cells walked under the lease of `pages`.
fn show_walked<R>(
    pages: &mut CommittedPages<'_, '_>,
    walked: &mut Walked,
    at: Option<CellAddress>,
    read: impl FnOnce(Option<NodeView<'_>>) -> R,
) -> Result<R, TxnError> {
    let Some(address) = at else {
        return Ok(read(None));
    };
    let node = pages.pinned(address)?;
    walked.note(&node.node());
    Ok(read(Some(NodeView::committed(&node, pages.values))))
}

/// What the cells walked answered, as a hold of the table of places names
/// it.
#[cfg(any(test, feature = "held_reads"))]
fn walked_answer(found: Option<CellAddress>) -> held::Answer {
    match found {
        Some(at) => held::Answer::Kept(at),
        None => held::Answer::Absent,
    }
}

/// Shows the committed cell at `at`, or no node.
pub(crate) fn show_committed<R>(
    pages: &mut CommittedPages<'_, '_>,
    at: Option<CellAddress>,
    read: impl FnOnce(Option<NodeView<'_>>) -> R,
) -> Result<R, TxnError> {
    let Some(address) = at else {
        return Ok(read(None));
    };
    let node = pages.pinned(address)?;
    Ok(read(Some(NodeView::committed(&node, pages.values))))
}

macro_rules! reads {
    () => {
        /// Appends the value of the flat record under `key` in `unit` to
        /// `out`, and says whether there is one: the transaction's own
        /// write if it has one that covers the key, and otherwise the
        /// record of the latest committed state (RD3).
        ///
        /// In a data column, a node that a change set of the transaction
        /// left with no link to it is such a record of its key
        /// (`MerkWrite`, "Unlinked records"), which the transaction's
        /// pages show. Where the read would be answered by key, with no
        /// pages, a change set of the transaction names the Merk of the
        /// unit's subtree, and the committed tree of that Merk holds a
        /// node under `key` that the transaction wrote nothing under, it
        /// is refused: in a transaction that a commit has met with
        /// [`BatchError::RecordsByKey`], a conflict, and where the writes
        /// cannot be laid out with the refusal of that layout. The
        /// refusal is of the read alone, and the read is answered once
        /// the transaction has its pages again.
        pub fn get(&self, unit: Unit, key: &[u8], out: &mut Vec<u8>) -> Result<bool, TxnError> {
            self.txn().get_in(self.who(), unit, key, out)
        }

        /// The committed read of the flat record under `key` in `unit`
        /// (RD10): the record of the latest committed state, whatever the
        /// transaction has written there. A delete with no cost is charged
        /// from it (`cost-model.md` D2).
        pub fn committed_get(
            &self,
            unit: Unit,
            key: &[u8],
            out: &mut Vec<u8>,
        ) -> Result<bool, TxnError> {
            self.txn().committed_get_in(self.who(), unit, key, out)
        }

        /// Shows `read` the node under `key` in the Merk `subtree`, or
        /// `None` if there is none (RD3, RD5): the transaction's own node
        /// if it wrote one under that key, and otherwise the committed
        /// node.
        ///
        /// This is the read by key. `read` runs inside the operation: it
        /// must not call the transaction.
        pub fn node<R>(
            &self,
            subtree: Subtree,
            key: &[u8],
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn()
                .node_in(self.who(), subtree, key, None, None, read)
        }

        /// As [`Self::node`], or through `hint` as [`Self::follow`], for
        /// a caller whose subtrees can be of trees that keep their data
        /// as flat records and no Merk. Where no node of the Merk's tree
        /// is under `key` and the data column holds a flat record there,
        /// and `flat` says of the subtree's tree type that such a tree
        /// keeps flat records, `read` is shown that record as it is
        /// stored ([`NodeView::flat_record`]), and not as an unlinked
        /// record. The tree type is the one this operation reads the
        /// subtree with: the record and what says how to read it are of
        /// one state.
        pub fn node_by_kind<R>(
            &self,
            subtree: Subtree,
            key: &[u8],
            hint: Option<NodeHandle>,
            flat: FlatKinds,
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn()
                .node_in(self.who(), subtree, key, hint, Some(flat), read)
        }

        /// As [`Self::node`], through `handle` while that is still good
        /// (PN8): the same node, found without a keyed lookup. A handle
        /// that has ended is not followed, and the node is found by `key`.
        ///
        /// A handle is good for the cell it names, and a cell does not say
        /// which Merk it is in. So `handle` is one that was read for
        /// `subtree`: a good handle of another Merk whose node has the same
        /// key would be followed.
        pub fn follow<R>(
            &self,
            subtree: Subtree,
            handle: NodeHandle,
            key: &[u8],
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn()
                .node_in(self.who(), subtree, key, Some(handle), None, read)
        }

        /// Shows `read` the child on `side` of the node `parent` names, as
        /// the parent's cell links it, or `None` if no node is there: the
        /// descent by page pointer.
        ///
        /// The outer `None` says that `parent` is no longer good, or names
        /// a node the transaction has written since: the caller then reads
        /// the child by its key ([`Self::node`]). Where the transaction
        /// serves its records by key (WT7b), the child is its own node
        /// under the child's key if it wrote one (RD5).
        ///
        /// A read of the page of the parent's cell that fails is the error
        /// of this read, and no ended handle. A page that a write of the
        /// transaction freed is none: the handles into it have ended.
        pub fn child<R>(
            &self,
            subtree: Subtree,
            parent: NodeHandle,
            side: Side,
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<Option<R>, TxnError> {
            self.txn().child_in(self.who(), subtree, parent, side, read)
        }

        /// The committed read of the node under `key` in the Merk
        /// `subtree` (RD10): the node of the latest committed state,
        /// whatever the transaction has written there, or `None` if the
        /// key has no committed node. It shows what a delete with no cost
        /// is charged from: the length of the value, the feature, and the
        /// key length and aggregate of each child, all as committed.
        ///
        /// A handle taken from it is not followed by the other reads.
        pub fn committed_node<R>(
            &self,
            subtree: Subtree,
            key: &[u8],
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn()
                .committed_node_in(self.who(), subtree, key, None, read)
        }

        /// As [`Self::committed_node`], for a caller whose subtrees can be
        /// of trees that keep their data as flat records and no Merk
        /// ([`Self::node_by_kind`]): a committed flat record under `key`
        /// is shown as it is stored where `flat` says so of the tree type
        /// that the same committed version has the subtree entered with.
        pub fn committed_node_by_kind<R>(
            &self,
            subtree: Subtree,
            key: &[u8],
            flat: FlatKinds,
            read: impl FnOnce(Option<NodeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn()
                .committed_node_in(self.who(), subtree, key, Some(flat), read)
        }

        /// Shows `read` what the subtree directory holds of `subtree`
        /// (`lignin_tree::directory`), or `None` for a subtree that is not
        /// entered: the key of the root of its Merk, its tree type and the
        /// element that hosts it. It is the open by prefix: one lookup in
        /// the directory of the transaction's frames, or with no write of
        /// its own in the committed one.
        ///
        /// The transaction's own writes are in it: a subtree it entered,
        /// the root its change sets left a Merk with, and `None` for a
        /// subtree it dropped and for one below a subtree it dropped or
        /// cleared. For a subtree it has not written it is the entry of the
        /// latest committed state (RD3). A transaction that serves its
        /// records by key (WT7b) answers from its write set, and also
        /// looks up the committed entry of each subtree it took out. So
        /// does a scope whose writes are not laid out (`crate::scope`).
        ///
        /// The read claims the data column of `subtree` (SC2, SC3): it is
        /// refused with [`TxnError::ScopeOverlap`] where another open
        /// scope writes that unit, or has dropped or cleared a subtree
        /// above it.
        ///
        /// `read` runs inside the operation: it must not call the
        /// transaction.
        pub fn subtree<R>(
            &self,
            subtree: Subtree,
            read: impl FnOnce(Option<SubtreeView<'_>>) -> R,
        ) -> Result<R, TxnError> {
            self.txn().subtree_in(self.who(), subtree, read)
        }

        /// A cursor over the flat records of `unit`, not positioned (RD6).
        /// Its committed side is the latest committed state of this
        /// moment, which it keeps pinned. A read of the value under its
        /// key is refused by the rule of [`Self::get`], and a move of it
        /// where the committed tree of the Merk holds any node: both by
        /// the tree of the version it keeps pinned, where [`Self::get`]
        /// asks the latest. Where a rollback left the transaction no
        /// pages, its read makes them again as an operation does.
        pub fn cursor(&self, unit: Unit) -> $crate::txn::Cursor<'_, 's> {
            $crate::txn::Cursor::flat(self.txn(), self.who(), unit)
        }

        /// A cursor over the nodes of the Merk `subtree`, in key order, not
        /// positioned (RD6). Its committed side is the Merk as the latest
        /// committed state of this moment has it, which the cursor keeps
        /// pinned, and it reads that under a lease of its own (PN1).
        pub fn merk_cursor(
            &self,
            subtree: Subtree,
        ) -> Result<$crate::txn::MerkCursor<'_, 's>, TxnError> {
            $crate::txn::Cursor::merk(self.txn(), self.who(), subtree, None)
        }

        /// As [`Self::merk_cursor`], for a caller whose subtrees can be
        /// of trees that keep their data as flat records and no Merk
        /// ([`Self::node_by_kind`]). The cursor shows a flat record of
        /// such a subtree as it is stored
        /// ([`NodeView::flat_record`]): a record of its version by the
        /// tree type that version has the subtree entered with, and a
        /// record the transaction has put by the subtree as the
        /// transaction has it over that version.
        pub fn merk_cursor_by_kind(
            &self,
            subtree: Subtree,
            flat: FlatKinds,
        ) -> Result<$crate::txn::MerkCursor<'_, 's>, TxnError> {
            $crate::txn::Cursor::merk(self.txn(), self.who(), subtree, Some(flat))
        }

        /// Makes the stale hashes of the Merk `subtree` with `rules`, and
        /// returns the Merk's root hash: what the rules make of the cell
        /// of its root node, or `None` for a Merk with no node
        /// (`lignin_tree::hash`, `transactions.md` CM3 step 5;
        /// `crate::txn`, "An evaluation before the commit").
        ///
        /// Every stale hash of the Merk is made once: those that the
        /// evaluation of the root comes to, and those of a node that no
        /// stale hash leads to. With them, the stale hashes of each Merk
        /// that a node hosts where the value hash of the host is stale,
        /// as far as the root hash of that Merk is made from them. A
        /// node of `subtree` that is read afterwards has its hashes, and
        /// none of them is stale ([`NodeView::stale`]). A commit that
        /// follows makes none of them again. Where the Merk has no stale
        /// hash, the call reads the root's cell, changes nothing and
        /// adds nothing. No page is copied for a read. The calls of
        /// `rules` are counted as hashes of the store, also where they
        /// panic.
        ///
        /// **It is a write** of every node it makes a hash of: of the
        /// node as its cell has it afterwards, with every hash stated
        /// and the value kept. The writes are one operation of the write
        /// set for each Merk. So a rollback to a savepoint from before
        /// the call takes the made hashes out with the other writes
        /// after it, the rollback of the scope that made the call does,
        /// and frames that are made again have them again.
        ///
        /// Through a scope it claims a read of `subtree`, as a read of its
        /// entry does, then a read of each Merk it comes to through the pointer
        /// of a host, before it reads anything of that Merk, and a write of
        /// each Merk it makes a hash in, together or not at all (SC3). The
        /// writes are asked for after every host and every read that can refuse
        /// the call, and before a hash is made: a Merk that another open scope
        /// has read refuses the call there. They are taken once every hash is
        /// made. So a call that ends at its rules, with their error or with a
        /// panic, leaves the scope the reads it was granted and no write, as a
        /// call that is refused does. The Merk under a host is the one that the
        /// subtree directory has entered there, and one that another open scope
        /// writes refuses the call as a host that is behind does, so the answer
        /// is the same whether the writes of the scopes beside the caller are
        /// laid out or not, once the caller's own writes are laid out. A scope
        /// that keeps its writes in the write set has them laid out first
        /// ([`Scope::lay_out`]), also where the call is then refused, and is
        /// refused as there where they cannot be laid out beside what another
        /// scope laid out before.
        /// Through the transaction,
        /// a stale hash is made only while no scope is open
        /// ([`TxnError::ScopeOpen`]): a write goes through a scope (SC1).
        /// A Merk with no stale hash is read through the transaction
        /// beside open scopes too, as any read through it is: the call
        /// gives its root hash, and is refused only a Merk that a scope
        /// writes.
        ///
        /// It is refused before a hash is made, with no page and no
        /// write of the transaction changed. The reads that a scope was
        /// granted before the refusal stay with it, as the claims of a
        /// batch that is refused for what it says do:
        ///
        /// - for a subtree that is not entered
        ///   ([`BatchError::NotEntered`]);
        /// - as a conflict, where a commit outside has met a write of
        ///   the transaction ([`BatchError::EvaluatedByKey`]), and with
        ///   the refusal of the layout where its writes cannot be laid
        ///   out;
        /// - with [`TxnError::ScopeOverlap`], which names the unit that
        ///   stands against the call. At the read of `subtree`, which is
        ///   the first thing claimed: its data unit where another open
        ///   scope writes it, or that of a Merk above it which another
        ///   open scope dropped or cleared. And when the writes are asked
        ///   for, after the walk: the data unit of a Merk that the call
        ///   would make a hash in, `subtree` or one under a host, which
        ///   another open scope has read;
        /// - with [`TxnError::Hash`] of
        ///   [`HostBehind`](lignin_tree::hash::HashError::HostBehind),
        ///   which names the cell of a host with a stale value hash that
        ///   is behind the Merks it hosts, when the walk comes to that
        ///   host. The host is marked pending as the caller is shown the
        ///   marks ([`Scope::is_pending`]). Or it points elsewhere than
        ///   at the root of a Merk that is entered under it there, as
        ///   after a clear or a drop. Or the read of the data unit of
        ///   the Merk under it is refused: another open scope writes
        ///   that Merk, or dropped or cleared one above it. A scope that
        ///   has only read the Merk under a host lets the walk go on,
        ///   and stands against the call later, as above, if a hash is
        ///   to be made in that Merk.
        ///
        /// Where a rule refuses a hash, or the evaluation does not read a page
        /// or a value, the error is [`TxnError::Hash`]. A page or a record of
        /// the subtree directory that is not read outside the evaluation is
        /// told as any read tells it ([`TxnError::Node`],
        /// [`TxnError::Directory`]): while the call finds what it comes to,
        /// before a hash is made, or while it reads the nodes it made a hash
        /// of, afterwards. In each case the write set is what it was, and every
        /// hash that was stale is stale: a call that fails adds no entry to the
        /// write set. Of claims it leaves the reads its scope was granted. If
        /// a hash was stored before the error, which is so of every error
        /// after the evaluation, the frames are made again from the write set,
        /// and every node handle read through the transaction has ended (PN8).
        ///
        /// `rules` are called inside the operation, under the
        /// transaction's lock. A rule computes from what it is given:
        /// it must not call the transaction, nor enter any operation of
        /// the database that takes a lock. One that commits another
        /// transaction of the same database waits for the commit lock
        /// while this transaction's lock is held, and a commit that
        /// holds that lock can be waiting for this transaction.
        pub fn evaluate<R: lignin_tree::hash::HashRules>(
            &self,
            subtree: Subtree,
            rules: &mut R,
        ) -> Result<Option<lignin_format::tree_page::Hash>, TxnError> {
            self.txn().evaluate_in(self.who(), subtree, rules)
        }
    };
}

impl<'s> WriteTxn<'s> {
    fn txn(&self) -> &Self {
        self
    }

    reads!();
}

#[path = "../scope/engine.rs"]
mod scopes;

#[path = "evaluate.rs"]
mod evaluate;

#[cfg(test)]
pub(crate) use evaluate::counted::take_marks as counted_marks;
pub use scopes::Scope;

#[cfg(test)]
mod kept {
    //! What a transaction keeps beside its write set, asked of the two
    //! functions that keep it: the refusal of a layout that is stopped,
    //! and the looks at subtrees with no root.

    use lignin_format::{PageId, SlotId};
    use lignin_tree::fragment::WriteError;

    use super::*;

    /// Every refusal that stops a layout ([`is_refusal`]) is kept as it
    /// is: the copy says what the refusal says, variant by variant. What
    /// is no refusal is not kept.
    #[test]
    fn a_refusal_that_stops_a_layout_is_kept_as_it_is() {
        use DirectoryError as D;
        let prefix = [7; 32];
        let subtree = Subtree::new(prefix);
        let page = PageId::new(3).expect("a page id");
        let address = CellAddress::new(page, SlotId::new(4).expect("a slot"));
        let id = MerkId::new(9).expect("an id");
        let position = 1;
        let directory = [
            D::Exists { prefix },
            D::NotFound { prefix },
            D::NoParent { parent: prefix },
            D::HostTaken {
                parent: prefix,
                position,
            },
            D::Inside { prefix },
            D::NoHost { prefix },
            D::Unnamed { prefix },
            D::NotEmpty { prefix },
            D::UnknownRoot { address },
            D::RootTaken { address },
            D::Twice { prefix },
            D::TooLong {
                what: "a key",
                len: 70_000,
            },
            D::TooDeep,
            D::IdsExhausted,
            D::InUse { prefix },
            D::Nested { id },
            D::NotDropped { id },
        ];
        let others = [
            TxnError::Batch(BatchError::NotEntered { subtree }),
            TxnError::Batch(BatchError::Entered { subtree }),
            TxnError::Fragment(FragmentError::Write(WriteError::KeyChanged { node: 3 })),
            TxnError::Fragment(FragmentError::NoRoom { page: None }),
            TxnError::Fragment(FragmentError::NoRoom { page: Some(page) }),
        ];
        let refusals = (directory.into_iter().map(TxnError::Directory)).chain(others);
        let mut kept = 0;
        for refused in refusals {
            assert!(is_refusal(&refused), "{refused}");
            let again = refusal_again(&refused).expect("a refusal is kept");
            assert_eq!(format!("{again:?}"), format!("{refused:?}"));
            assert_eq!(again.to_string(), refused.to_string());
            kept += 1;
        }
        assert_eq!(kept, 22);

        let damaged = D::Damaged {
            key: vec![1],
            what: "an entry",
        };
        for other in [
            TxnError::Damaged("a page"),
            TxnError::ScopeOpen,
            TxnError::Directory(damaged),
        ] {
            assert!(!is_refusal(&other), "{other}");
            assert!(refusal_again(&other).is_none(), "{other}");
        }
    }

    /// A transaction keeps its looks at [`KEPT_LOOKS`] subtrees. A look
    /// again at one of them keeps the others, and so does a look that
    /// shows a root or no subtree, which forgets that subtree alone. A
    /// look at one subtree more forgets the others (LD6).
    #[test]
    fn a_look_at_one_subtree_more_than_are_kept_forgets_the_others() {
        let subtree = |number: usize| {
            let mut prefix = [0; 32];
            let number = u64::try_from(number).expect("a count");
            prefix[..8].copy_from_slice(&number.to_be_bytes());
            Subtree::new(prefix)
        };
        let version = |raw| CommitVersion::new(raw).expect("a version");
        let (rootless, rooted) = (
            SubtreeView::ROOTLESS,
            SubtreeView {
                root_key: Some(b"root"),
                ..SubtreeView::ROOTLESS
            },
        );
        let mut looks = HashMap::new();
        for number in 0..KEPT_LOOKS {
            note_look(&mut looks, subtree(number), version(5), Some(&rootless));
        }
        assert_eq!(looks.len(), KEPT_LOOKS);

        note_look(&mut looks, subtree(3), version(6), Some(&rootless));
        assert_eq!(looks.len(), KEPT_LOOKS);
        assert_eq!(looks[&subtree(3)], version(6));
        assert_eq!(looks[&subtree(2)], version(5));

        note_look(&mut looks, subtree(4), version(6), Some(&rooted));
        note_look(&mut looks, subtree(5), version(6), None);
        assert_eq!(looks.len(), KEPT_LOOKS - 2);
        assert!(!looks.contains_key(&subtree(4)) && !looks.contains_key(&subtree(5)));
        // A subtree that was not remembered, shown with a root: nothing
        // is forgotten for it.
        let unseen = subtree(KEPT_LOOKS + 7);
        note_look(&mut looks, unseen, version(6), Some(&rooted));
        assert_eq!(looks.len(), KEPT_LOOKS - 2);

        note_look(&mut looks, subtree(4), version(7), Some(&rootless));
        note_look(&mut looks, subtree(5), version(7), Some(&rootless));
        assert_eq!(looks.len(), KEPT_LOOKS);
        note_look(&mut looks, subtree(KEPT_LOOKS), version(7), Some(&rootless));
        assert_eq!(looks.len(), 1);
        assert_eq!(looks[&subtree(KEPT_LOOKS)], version(7));
    }
}
