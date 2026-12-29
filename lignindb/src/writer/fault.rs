//! Faults that a test plants in the writer: each takes one rule out, and
//! the test of the writer against a map by record key has to fail with
//! it. Outside a test build nothing is planted and every question here
//! is answered with a constant.

/// One rule of the writer, taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum Fault {
    /// A batch is applied as its handles read, whatever its stamp says:
    /// a written node is the one its handle named.
    StampIgnored,
    /// Under a changed stamp a node that keeps its value takes what its
    /// key has, and not the bytes its handle held.
    KeepTakesWhatIsThere,
    /// A transaction that a commit has met still reads by identity.
    MetReadsByIdentity,
    /// A write of a key does not look for the transaction's own newest
    /// write of the key first.
    OwnWriteNotAskedByKey,
    /// A rewind leaves the stamp as it was.
    RewindKeepsStamp,
    /// An application leaves the stamp as it was.
    ApplicationKeepsStamp,
    /// A rewind leaves the nodes of the writes it takes back.
    RewindKeepsNodes,
    /// A rewind leaves the notes of keys.
    RewindKeepsNotes,
    /// A rewind leaves the dates and the newest writes of record keys.
    RewindKeepsDates,
    /// A rewind leaves the flat records.
    RewindKeepsFlat,
    /// A removal of a key that has no node is not a write of the key.
    RemovalOfNothingUndated,
    /// A kept value of the committed state is not dated at its read.
    KeptValueUndated,
    /// A value that is stated over a node of the committed state which
    /// hosts a Merk is not dated at the read of its batch. A test of
    /// the dates plants it.
    StatedOverAHostUndated,
    /// A link to a key that has no node is laid by its key in a
    /// transaction that no commit has met.
    NoChildLaid,
    /// A commit is not compared with what open transactions wrote.
    CommitsNotCompared,
    /// A put of a node that its handle made takes a new identity with
    /// no lookup under a changed stamp too, and in a batch that is not
    /// tight.
    MadeWhateverTheStamp,
    /// A put of a node that its handle made takes a new identity with
    /// no lookup also after an application that was made by key or was
    /// not tight.
    MadeWhateverCameBefore,
    /// A link to a child that the same change set removes is taken as
    /// the node had it before.
    RemovedChildLinked,
    /// What the pages hold under a prefix answers whatever stands
    /// there: a Merk that was dropped, cleared or moved away is read
    /// still, under one that was made again too.
    EntryWhateverItsGeneration,
    /// The group of a commit states no entry of a Merk that nothing
    /// hosts: one that the commit entered, whose root it moved or that
    /// it marked is in the log as it was before.
    EntryLeftOut,
    /// The group of a commit states no drop record: a committed Merk
    /// that the commit took out is in the log as one that stands.
    DropRecordLeftOut,
    /// An enter if absent that finds a committed subtree is nothing of
    /// its transaction: it is not laid out again over a commit that
    /// takes the subtree out.
    FoundEnterForgotten,
    /// A write scope that merges lets its undo list go whatever mark of
    /// the transaction is open: a rewind of that mark leaves what the
    /// scope wrote.
    MergeForgetsItsWrites,
    /// What a write changes of a node is noted as that write's alone:
    /// what the transaction's writes before changed of the node is not
    /// in the group of its commit.
    ChangeOfTheNewestWriteAlone,
    /// A rewind puts a record back as one that the transaction changed
    /// nothing of: what it had changed of the node before the mark is
    /// not in the group of its commit.
    RewindForgetsWhatChanged,
    /// A cursor comes to a key that its transaction or a commit of its
    /// view left with no node.
    CursorShowsWhatWasRemoved,
    /// A cursor steps over a key under which its transaction or a
    /// commit of its view wrote a node.
    CursorMissesWhatChanged,
    /// A cursor reads the committed side from the newest view, and not
    /// from the view of its open.
    CursorReadsTheNewestView,
    /// A step of a cursor from no key counts the records of the
    /// subtrees that the pages have a record under, and of no other:
    /// a subtree that only the transaction or a commit of its view
    /// wrote a record under is passed.
    BesideAsksThePagesAlone,
    /// A step of a cursor from no key counts, in the data column, the
    /// nodes of the Merks beside its subtree alone, as the cursor of
    /// the nodes comes to them: a flat record of that column which the
    /// layer holds is not counted, and one of the pages which the layer
    /// removed is.
    BesideCountsNodesAlone,
    /// A move leaves under the old prefix what the transaction wrote by
    /// key into the Merk that goes: its newest write of each key.
    MoveLeavesOwnWrites,
    /// A move takes with the Merk the transaction's flat records of its
    /// data column alone.
    MoveLeavesFlatRecords,
    /// A move leaves under the prefix that it brings a Merk to what
    /// the transaction held there of a Merk that stood there before:
    /// its newest writes by key and its flat records.
    MoveKeepsWhatStoodThere,
    /// A Merk is looked for in the record of its host under the prefix
    /// that the record names, and not by its generation alone.
    HostedByThePrefixOfTheRecord,
    /// The committed read of a key shows what the transaction wrote
    /// under it.
    CommittedReadShowsItsWrites,
    /// A put that keeps a node's value and changes the length of Merk's
    /// record of it is not noted under its key.
    LengthUnnoted,
    /// A put over a record that says its length is not its page's does
    /// not say so of its own: a put is noted for its length only where
    /// it changes the length itself.
    LengthOfThisWriteAlone,
    /// A put that says what its node hosts and leaves out a Merk which
    /// hangs under the node does not name that Merk.
    LeftOutUnnamed,
    /// A commit passes over every Merk that it is the first to mark,
    /// as it passes over one at a place that the element of its host
    /// has not: it brings no host for its mark.
    PlaceUnasked,
    /// A change set of a batch whose stamp stands is applied as its
    /// handle read whatever the subtrees of the batch did under its
    /// prefix: into a Merk that the batch made again, cleared or
    /// brought with a move too.
    AsReadWhateverWasTaken,
    /// No rule of what is read: a batch that took a subtree out is
    /// applied by key in everything, as one whose stamp does not
    /// stand, and none of its Merks is tight afterwards.
    ByKeyBesideWhatWasTaken,
    /// What stands under a prefix is kept as it was worked out over a
    /// drop, a clear or a move of the transaction: over a name that is
    /// left and a prefix that is taken.
    StandingKeptOverATake,
    /// What stands under a prefix is kept over a rewind.
    StandingKeptOverARewind,
    /// What stands under a prefix is kept over a commit that the
    /// transaction takes in.
    StandingKeptOverACommit,
    /// What stands under a prefix is kept over an enter of the
    /// transaction under that prefix.
    StandingKeptOverAnEnter,
    /// A node that is put under a key of a tree that keeps flat records
    /// leaves the flat record under that key. The model writes no flat
    /// record into the data column: the tests of the kinds plant it.
    NodeLeavesFlatRecord,
    /// A change set into the Merk under a tree that keeps flat records
    /// is taken as tight where its batch is told so. The model enters
    /// no such tree: the tests of the kinds plant it.
    TightUnderFlatRecords,
    /// A key that a change set removes under a tree that keeps flat
    /// records leaves the flat record under that key. The model writes
    /// no flat record into the data column: the tests of the kinds
    /// plant it.
    RemovalLeavesFlatRecord,
    /// A flat record that is written or removed under a key of the data
    /// column leaves the node under that key. The tests of the kinds
    /// plant it.
    FlatRecordLeavesNode,
    /// The data column of a subtree is taken to hold no node where it
    /// is asked whether it may hold one. The tests of the kinds plant
    /// it.
    NoNodeBesideFlatRecords,
    /// A Merk that a move brought is not stated by the put of the node
    /// that hosts it from here on, where the element of that node names
    /// no Merk. The tests of the moves plant it.
    MoveSaysNothingOfWhatHangs,
    /// A flat record that takes the node under the key of its Merk's
    /// root leaves the root as it was stated. A test of the flat
    /// records plants it.
    RecordOverTheRootSaysNothing,
    /// A change set that removes the node under the key of its Merk's
    /// root and puts none there leaves the root as it was stated. A
    /// test of the commits plants it.
    RemovalOfTheRootSaysNothing,
    /// A commit that moved the root of a Merk, or is the first to mark
    /// it, and holds no entry of the node which hosts it brings no
    /// entry of that node into its group. A test of the commits plants
    /// it.
    HostNotBrought,
    /// A commit that is the first to mark a Merk states the record of
    /// the Merk's host as it changed, and not whole: its group does not
    /// say the mark. A test of the commits plants it.
    MarkLeavesTheHostInPart,
    /// The namespaces of the pages are not asked: a subtree that no
    /// host's record answers for is found only where a host's record
    /// answers for it, which is nowhere.
    NamespacesLeftOut,
    /// A commit is taken while a pending mark stands. The model sets no
    /// mark: the tests of the marks plant it.
    MarkLeftAtCommit,
    /// A rewind leaves the pending marks as they are. The tests of the
    /// marks plant it.
    RewindKeepsMarks,
    /// No rule: a commit ends where it has laid its nodes and not yet
    /// its flat records ([`fail_where_planted`]).
    CommitFailsInItsLay,
    /// A node of the pages that is removed by the place its handle told
    /// is stated with no place. The model is over no pages that a
    /// hand-over makes: the tests of the hand-over plant this and the
    /// four after it.
    RemovedWithNoPlace,
    /// The root of a Merk that is a node of the pages which no commit
    /// changed is stated with no place.
    RootOfPagesUnplaced,
    /// The root of a Merk that is dropped, where it is a node of the
    /// pages, is stated with no place.
    DroppedRootUnplaced,
    /// A hand-over leaves the hosts as the commits stated them: a Merk
    /// that was entered apart from the put of its host is named by no
    /// record.
    MadeMerkUnnamed,
    /// Over pages that hold only what the session handed over, the
    /// pages are asked all the same what is entered under a prefix.
    PagesSayWhatIsEntered,
    /// A Merk that the commits of the session made and a hand-over
    /// wrote is taken to hold no node where the layer notes none.
    NoNodeOfAMadeMerk,
    /// A hand-over leaves a node that the root of its Merk does not
    /// reach as the commits stated it: an entry of the group, or a
    /// record of the pages.
    UnlinkedLeftAsEntries,
    /// A hand-over tells the new pages the host of a Merk only where it
    /// wrote the Merk for the first time: a Merk that the record of its
    /// host names at another place since is looked for at the old one.
    HostsToldOnce,
    /// A hand-over takes a group that states a root of a Merk which
    /// does not link the root that the pages have of it, where that
    /// root is neither removed nor stated as a flat record: its record
    /// stays in a page where no reader finds it.
    RootOfThePagesLeft,
    /// A change set that is told tight and makes a node which none of
    /// its nodes links, and which is not the root it states, marks
    /// nothing: over pages the Merk holds a record that no node links,
    /// and no one looks for it.
    MadeUnlinkedUnmarked,
    /// A hand-over keeps the root that an earlier commit of its group
    /// said of a Merk whose host a later commit left out, also where
    /// the view has another root of it.
    RootOfAnEarlierCommit,
    /// A hand-over that is to name a Merk in the record of a host
    /// which no commit states does not state that node itself, with
    /// the way to it: it is refused.
    WayNotBrought,
    /// A hand-over looks for the key of a root that a commit of its
    /// group stated in the root of the pages alone: a root that the
    /// commits made, wrote, or moved the Merk to has no key there, and
    /// no way is found through its Merk.
    RootKeyOfThePagesAlone,
    /// A commit that states a Merk anew keeps nothing of it for the
    /// hand-over: the record of its host in the pages names the Merk
    /// with the tree type and at the place it had before.
    StatedAnewUnnamed,
    /// A change set that leaves a node which hosts a Merk with no link
    /// to it is taken: the commit is published, and the hand-over,
    /// which keeps such a node as a flat record, is refused for a
    /// record that would host a Merk.
    LeftHostTaken,
    /// A batch that leaves a node which hosts a Merk with no link to it
    /// is refused where it is read, whatever a commit outside wrote
    /// since: a transaction that such a commit has met is told of a
    /// host and not of the conflict.
    LeftHostBeforeAConflict,
    /// A batch that leaves a node which hosts a Merk with no link to it,
    /// and that was taken because a commit outside had met the
    /// transaction, is committed where that mark went with the rollback
    /// of another write scope: the commit is published, and no
    /// hand-over makes it into pages.
    LeftHostCommitted,
    /// A commit that states a node of a Merk and nothing of the node
    /// that hosts the Merk keeps nothing of it for the hand-over: the
    /// group reaches the root of the Merk through no entry, and is
    /// refused.
    HostLeftOutUnowed,
    /// The page store in memory has the maker write a write-back into
    /// the store itself and not into a copy of it: a write-back that
    /// fails after its pages are written leaves the numbers and the
    /// places it was given as given.
    WriteBackIntoTheStore,
    /// A hand-over that is only tried is carried out in the page store
    /// itself and not in a copy that is let go: the store holds pages
    /// of commits that the session still takes for outstanding.
    TrialIntoTheStore,
    /// A node that a move of its batch takes a Merk from, and that the
    /// batch puts with what it hosts, keeps what its cell hosts: its
    /// page names the Merk still, beside the node that hosts it now.
    OldHostKeepsItsCell,
    /// A hand-over takes the node under the key of a host for the host
    /// of a Merk that stands no more, also where another Merk was
    /// entered since under the prefix of the Merk that the host was
    /// in: it names the Merk in a node of that other Merk.
    LeftMerkHandedOver,
    /// A transaction that goes onto the pages of another epoch is not
    /// answered what those pages hold under a prefix which it asked of
    /// the pages before, also where the pages hold only what the
    /// session handed over: its commit behind a hand-over beside it
    /// fails for a prefix that was not asked.
    PagesOfAnotherEpochUnasked,
    /// A Merk whose host's node a flat record of its transaction took
    /// is committed as one that the node hosts still: no node names
    /// it, and it has no entry among the namespaces.
    TakenHostKeepsItsMerk,
    /// A hosted Merk that a commit drops while the node that hosts it
    /// stays as it is, unwritten by the transaction, is committed: the
    /// record of the node names the Merk still, with a Merk behind it
    /// or in a page that the group does not write.
    DropLeavesItsHost,
}

#[cfg(test)]
thread_local! {
    static PLANTED: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
}

/// Whether `fault` is planted in this thread.
#[cfg(test)]
pub(super) fn planted(fault: Fault) -> bool {
    PLANTED.with(|planted| planted.get() == Some(fault))
}

/// Whether `fault` is planted: never, outside a test build.
#[cfg(not(test))]
#[inline(always)]
pub(super) const fn planted(_fault: Fault) -> bool {
    false
}

/// Ends the call that asks, where `fault` is planted in this thread: how
/// a test makes a call fail in its middle.
#[cfg(test)]
pub(super) fn fail_where_planted(fault: Fault) {
    assert!(!planted(fault), "planted: {fault:?}");
}

/// Ends no call outside a test build.
#[cfg(not(test))]
#[inline(always)]
pub(super) const fn fail_where_planted(_fault: Fault) {}

/// Plants `fault` in this thread, or with `None` takes out what is
/// planted.
#[cfg(test)]
pub(super) fn plant(fault: Option<Fault>) {
    PLANTED.with(|planted| planted.set(fault));
}

#[cfg(test)]
impl Fault {
    /// Every fault that takes a rule out.
    pub(super) const ALL: [Self; 27] = [
        Self::StampIgnored,
        Self::KeepTakesWhatIsThere,
        Self::MetReadsByIdentity,
        Self::OwnWriteNotAskedByKey,
        Self::RewindKeepsStamp,
        Self::ApplicationKeepsStamp,
        Self::RewindKeepsNodes,
        Self::RewindKeepsNotes,
        Self::RewindKeepsDates,
        Self::RewindKeepsFlat,
        Self::RemovalOfNothingUndated,
        Self::KeptValueUndated,
        Self::NoChildLaid,
        Self::CommitsNotCompared,
        Self::MadeWhateverTheStamp,
        Self::MadeWhateverCameBefore,
        Self::RemovedChildLinked,
        Self::MergeForgetsItsWrites,
        Self::ChangeOfTheNewestWriteAlone,
        Self::RewindForgetsWhatChanged,
        Self::CursorShowsWhatWasRemoved,
        Self::CursorMissesWhatChanged,
        Self::CursorReadsTheNewestView,
        Self::BesideAsksThePagesAlone,
        Self::CommittedReadShowsItsWrites,
        Self::LengthUnnoted,
        Self::LengthOfThisWriteAlone,
    ];

    /// Every fault that takes out a rule of what stands under a prefix:
    /// the random histories of subtrees have to fail with each.
    pub(super) const OF_SUBTREES: [Self; 9] = [
        Self::EntryWhateverItsGeneration,
        Self::EntryLeftOut,
        Self::DropRecordLeftOut,
        Self::FoundEnterForgotten,
        Self::AsReadWhateverWasTaken,
        Self::StandingKeptOverATake,
        Self::StandingKeptOverARewind,
        Self::StandingKeptOverACommit,
        Self::StandingKeptOverAnEnter,
    ];

    /// Every fault that takes out a rule of the open of a subtree
    /// through its host.
    pub(super) const OF_HOSTS: [Self; 1] = [Self::NamespacesLeftOut];

    /// The faults that keep what stands under a prefix over a change
    /// of it: with one planted, the kept answer is not held to the one
    /// worked out afresh where it is given.
    pub(super) const OF_STANDING: [Self; 4] = [
        Self::StandingKeptOverATake,
        Self::StandingKeptOverARewind,
        Self::StandingKeptOverACommit,
        Self::StandingKeptOverAnEnter,
    ];
}
