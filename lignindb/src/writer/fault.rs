//! Faults that a test plants in the writer: each takes one rule out, and
//! the test of the writer against a map by record key has to fail with
//! it. A fault is planted in the tests of this crate, and by a test of
//! another crate in a build with the feature `planted`, which is a
//! check and no API: off by default, and on in no build that ships. In
//! every other build nothing is planted and every question here is
//! answered with a constant.

/// One rule of the writer, taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Fault {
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
    /// its flat records (`fail_where_planted`).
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
    /// A hand-over passes over a record of the pages that no node
    /// links any more where the layer holds an entry of it that the
    /// group does not state: one that no commit stated, or one of
    /// which the hand-over took the statement back.
    UnlinkedAsItWasLeft,
    /// A node that a change set leaves with no link to it is asked for
    /// a host among everything that its record links, also a node that
    /// the root which the change set states reaches: the batch is
    /// refused for a host that stays in its tree.
    LeftWithWhatTheTreeKeeps,
    /// A hand-over looks for what the root does not reach in every
    /// marked Merk that stands no more, also in one that nothing of the
    /// group leads to: it states the root that the pages have of such a
    /// Merk removed, where the record that the pages keep of its host
    /// names that root.
    LeftMerkLookedThroughAsThePagesTakeIt,
    /// A hand-over does not look for what the root does not reach in
    /// a Merk that stands no more below a drop, where an entry that is
    /// reached hosts it: a record of the pages that the root which the
    /// group states of the Merk does not reach stays in its page.
    UnreachedOfAHostedMerkLeft,
    /// A commit that lets a Merk with no root go asks what the
    /// transaction and its view note of the Merk, and not the pages: a
    /// node of the pages that a change set left with no link to it,
    /// and neither put nor removed, is taken out with the Merk.
    NodeOfThePagesUnasked,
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
    /// A transaction that goes onto the pages of another epoch keeps
    /// the places that it read in the pages before, in its entries and
    /// with the roots of the Merks that it dropped: its commit states
    /// a node that was in the log then with no place, and the dry run
    /// of an open names the node.
    PlacesOfThePagesBefore,
    /// A transaction that goes onto the pages of another epoch keeps
    /// the places of the pages before in the entries that its undo
    /// lists hold: a rewind behind the crossing puts back an entry
    /// that names no place, or another than its node has.
    UndoOfThePagesBefore,
    /// The pages of an epoch are not read where the session asks them
    /// at a first use what it asked the pages before: the ask fails as
    /// a page that cannot be read fails it.
    AskOfTheFirstUseUnread,
    /// A transaction that goes onto the pages of another epoch takes a
    /// Merk that a record names for one of those pages only where it
    /// stands under the prefix of the record for the view that it
    /// goes onto: a Merk that the transaction moved itself is named
    /// with the tree type of the entry that entered it, as one that
    /// the pages do not have.
    MovedMerkByThePrefixOfItsRecord,
    /// A transaction that goes onto the pages of another epoch keeps a
    /// Merk that a move of it brought, or that a clear of it left, as
    /// the committed Merk stood when it took it: with the prefix under
    /// which the pages before had its nodes and its flat records, or
    /// with none where they had none. It reads no node of such a Merk
    /// in the pages that have them now, and its commit states the Merk
    /// with no root.
    StandingsOfThePagesBefore,
    /// A hand-over gives its pages to no open transaction: how a test
    /// has a transaction come to the new view before the session has
    /// given it the pages of that view, as one does that begins an
    /// operation between the two.
    PagesOfAHandOverGivenLate,
    /// A Merk whose host's node a flat record of its transaction took
    /// is committed as one that the node hosts still: no node names
    /// it, and it has no entry among the namespaces.
    TakenHostKeepsItsMerk,
    /// A Merk whose host's node its transaction removed with no drop
    /// of the Merk, or wrote with what the node hosts and without the
    /// Merk, is committed as one that the node hosts still: no record
    /// names it, no drop record is stated of it, and it has no entry
    /// among the namespaces.
    GoneHostKeepsItsMerk,
    /// The read of the cell of a node that a commit removes, for what
    /// the node hosted, fails.
    CellOfAGoneHostUnread,
    /// A hosted Merk that a commit drops while the node that hosts it
    /// stays as it is, unwritten by the transaction, is committed: the
    /// record of the node names the Merk still, with a Merk behind it
    /// or in a page that the group does not write.
    DropLeavesItsHost,
    /// A hand-over goes over a Merk that stands no more as over one
    /// that stands: it brings the way to a node of it that a commit
    /// stated alone, and to the node that hosts it, through Merks that
    /// left.
    LeftMerkGoneOver,
    /// A commit that states a node of a hosted Merk and writes nothing
    /// of the node that hosts it states nothing of that node: nothing
    /// in its group says where the Merk hangs.
    NoTie,
    /// A commit that lets a Merk go with no drop of it, below a Merk
    /// that a move brings under another prefix and that the move does
    /// not name, says nothing of it: the record of its host names it
    /// still, and no drop record is stated.
    LetGoBelowAMoveUnstated,
    /// The record of a host that a commit brings is looked for by the
    /// note of its key alone: where nothing is noted, the page's record
    /// is taken, also of a node that the layer holds a newer record of
    /// or has removed.
    HostByTheNoteOfItsKey,
    /// The tie brings the hosts of the Merks that a commit wrote into
    /// before the commit makes the records of its hosts: a node whose
    /// own entry is made whole there is brought as it was committed
    /// before, and the group would state it twice.
    TieBeforeTheHosts,
    /// A group that would state one node twice, by the entry of the
    /// transaction and by a record that the commit brought, is taken:
    /// the tie runs before the commit makes the records of its hosts,
    /// and the group is encoded as it comes.
    NodeStatedTwice,
    /// A commit that moves a Merk from under a node which its batch
    /// leaves as it was, or puts as one that keeps what it hosts, says
    /// nothing of what that node hosts from then on: its record names
    /// the Merk still.
    OldHostUnstated,
    /// A hand-over keeps what the commits state of a Merk whose drop
    /// record it withholds: entries that no root of its group reaches.
    UnderNothingStays,
    /// A commit that enters or clears a Merk under a node which its
    /// batch does not write says nothing of what that node hosts from
    /// then on: its record names no Merk at the place, or the one that
    /// was there.
    EnteredMerkUnstated,
    /// A whole record that keeps what its cell hosts is stated with the
    /// root that the cell has of each Merk, also where a commit stated
    /// another root of the Merk since the pages were made.
    RootOfTheCellStated,
    /// A hand-over keeps what the commits state of a Merk that stands
    /// no more under the drop record of a Merk above it, also where
    /// the root of that record reaches it through no entry of the
    /// group.
    UnreachedBelowADropStays,
    /// A hand-over leaves a node of a Merk that the group drops as its
    /// page has it, wherever the root of the drop reaches it through
    /// the pages: also one of which a commit stated what it hosts, so
    /// that the page names a Merk still which the node hosts no more.
    HostOfADroppedMerkAsItsPage,
    /// A hand-over asks the pages for a Merk that the group drops under
    /// the prefix of its drop record alone: also for one that a move of
    /// the group brought there, whose nodes the pages have under the
    /// prefix it came from.
    DroppedWhereItsRecordSays,
    /// A commit that drops a Merk leaves the record of the node that
    /// hosted it as one that keeps what its cell hosts, where its
    /// batch puts the node so: the layer names the Merk still, and a
    /// later commit that states the node from that record states the
    /// Merk as hosted again.
    DroppedMerkNamedStill,
    /// A hand-over asks what the root of a drop record reaches through
    /// the entries of the commits alone: a Merk below a dropped one,
    /// under a node which the hand-over gives with the way to it, has
    /// its entries taken as reached by nothing.
    BelowADropByTheGroupAlone,
    /// A hand-over gives the drop of a Merk whose host has no entry
    /// left in the group, under a Merk that a drop takes as the pages
    /// have it. The page of the host stays and names the dropped
    /// Merk, beside the drop.
    DropBesideTheRecordThatNamesIt,
    /// A hand-over lets the entry of a removed node leave with the
    /// entries that the root of a drop does not reach, also where an
    /// entry that is reached hosts the Merk of that node: the pages
    /// keep the record of the removed node beside the new root.
    RemovedBelowADropLeaves,
    /// A hand-over leaves a flat row as a commit stated it, under the
    /// prefix that a move brought its Merk from, where a second move
    /// brought the Merk back under the prefix that the pages have it
    /// under.
    RowsOfAMoveBackLeft,
    /// A hand-over looks for such rows only where the commits touched
    /// a prefix under which nothing stands: a row stays under the
    /// prefix that a move brought its Merk from, where another Merk
    /// was entered under that prefix since.
    RowsLeftWhereAnotherMerkStands,
    /// A commit is taken that leaves a Merk which no element hosts
    /// under another prefix than the pages have it under: one that a
    /// move carries, or one that a move brought and whose host a flat
    /// record takes. No hand-over states it.
    MerkWithNoHostMoved,
    /// A commit is taken that drops or clears a tree above a Merk
    /// which no element hosts, while the pages name that Merk under
    /// the node that hosted it: the drop of the tree would take the
    /// Merk there.
    TreeAboveAMerkWithNoHostTaken,
    /// A commit is taken that writes a node into a Merk which no
    /// element hosts, behind the hand-over of that Merk, and states
    /// nothing of its entry: the hand-over finds no root for the node.
    NodeBehindTheHandOverOfAMerkWithNoHost,
    /// A hand-over looks for the way to a node of a Merk that the group
    /// drops from the root of the pages alone: where a commit made
    /// another node the root, over that one, a node under it is taken
    /// for one that the root does not reach, and its record is stated
    /// removed under a record that links it.
    WayFromTheRootOfThePagesAlone,
    /// A commit that is refused and keeps its transaction leaves a
    /// Merk of the transaction's own as one that no element hosts,
    /// where a flat record of the transaction took the node of its
    /// host: the commit made it so before the refusal.
    LetGoKeptOverARefusal,
    /// A put of a node of the pages that keeps what its cell hosts
    /// states the one Merk whose root its batch moves, or that its
    /// batch enters, as all that the node hosts, also where the cell
    /// hosts more: every other Merk of the cell is named no more.
    PutNamesOneMerkOverItsCell,
    /// A commit looks for the root of a Merk that a record names under
    /// the prefix of the record alone: a Merk that a move brought
    /// under another prefix since is stated with no root.
    RootByThePrefixOfTheRecord,
    /// A host of which the transaction holds an entry that keeps what
    /// its cell hosts is stated by what changed of it alone, also
    /// where the transaction stated the root of a Merk that the cell
    /// hosts: the group names the Merk in no record.
    HostOfItsCellInPart,
    /// A session whose commits go to a log takes every commit, and
    /// appends the group of one that it would refuse
    /// (`WriterError::Unlogged`): how a test puts such a group into a
    /// log, for the open that has to refuse it.
    UnloggedToTheLog,
    /// A commit that leaves a record which no node links is not asked
    /// whether it does, and its group is appended. An open does not
    /// tell that group from a whole one: the dry run of the open has
    /// to name it.
    UnlinkedToTheLog,
    /// A host of which the transaction holds an entry that keeps what
    /// its cell hosts is stated by what changed of it alone
    /// ([`Self::HostOfItsCellInPart`]), and the commit is not refused
    /// for it: the root of the Merk under that host is in no record of
    /// the log. An open does not tell that group from a whole one: the
    /// dry run of the open has to name it.
    HostInPartToTheLog,
    /// A commit that states a node which no record of the log leads
    /// to is not asked whether it does and brings no way to it, and
    /// its group is appended: how a test puts such a group into a
    /// log, for the open that has to refuse it and the dry run that
    /// has to name it.
    NoWayToTheLog,
    /// A commit brings no record on the way to a node that it states
    /// and that no record of the log leads to: it is refused for that
    /// node, as a commit is whose node is under no key of its tree.
    WayNotBroughtToTheLog,
    /// A commit whose batch is none that a Merk stages, one that
    /// removes a node which a record names still or that states a
    /// second node as the host of a Merk, is not asked whether it is
    /// one, and its group is appended: how a test puts such a group
    /// into a log, for the hand-over and the open that make no pages
    /// of it.
    UnstagedToTheLog,
    /// A commit to a log says of the tree type of a Merk what the
    /// record of its host names it with, or what the page of the host
    /// has: nothing of a statement anew of its transaction, and the
    /// type that the Merk was entered with behind a statement anew of
    /// an earlier commit. An open gives such a Merk the type it had
    /// before: the dry run of the open has to name the commit.
    AnewUnsaidToTheLog,
    /// A commit to a log states one thing of its group otherwise than
    /// it has it ([`Said`]): the log says another thing than the views
    /// of the session, and the dry run of an open has to name the
    /// commit.
    SaidOtherwiseToTheLog(Said),
    /// The dry run of an open leaves out what the drop records take
    /// for the hand-over, as if every node that its walk comes to stood:
    /// a node that lies under a drop for the open alone has to be held
    /// as any other.
    UnderADropForTheOpenAlone,
    /// The dry run of an open leaves the drop records out of what the
    /// open would make, and what they take with them: a drop record
    /// that one of the two alone states has to be named.
    DropLeftOutOfTheOpen,
    /// The dry run of an open takes no Merk for one that the drop
    /// records of the hand-over take, and keeps the nodes that they
    /// take: a node that the hand-over has nothing of and that a drop
    /// takes for the open has to be named, since no drop record of the
    /// hand-over takes its Merk.
    NoMerkUnderADropForTheViews,
}

/// One thing that the group of a commit states, which a test makes
/// the commit state otherwise ([`Fault::SaidOtherwiseToTheLog`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Said {
    /// The identity counter behind the commit: one further.
    Counter,
    /// The Merk of the nodes that are stated behind the first Merk of
    /// the group: they are stated under the Merk that was named first.
    MerkOfNodes,
    /// A node that is gone: its removal is not stated.
    Removal,
    /// The key of a record: one byte longer.
    Key,
    /// The place of a node's record in the pages: none.
    Place,
    /// A link of a record: the record is stated without one.
    Link,
    /// The place of a link's child in the pages: none.
    ChildPlace,
    /// The place of a link's child in the pages: the last slot of the
    /// page, which holds nothing.
    ChildPlaceOfNothing,
    /// The places of the children of a record that links two: each
    /// has the place of the other.
    ChildPlaceOfTheSibling,
    /// The place of the child of a record's first link in the pages:
    /// the slot behind the child's own on its page, where a page that
    /// holds more records has the record of another node.
    ChildPlaceOfAnother,
    /// The place of a root in the pages, as the record that hosts its
    /// Merk or a row names it: the last slot of the page, which holds
    /// nothing.
    RootPlaceOfNothing,
    /// The place of a root in the pages: the slot behind the root's
    /// own on its page.
    RootPlaceOfAnother,
    /// The key of a link's child, of which a page keeps the length:
    /// one byte longer.
    ChildKey,
    /// The heights under a link's child: the left one higher.
    ChildHeights,
    /// The hash of a link's child: another.
    ChildHash,
    /// The aggregate under a link's child: one byte longer.
    ChildAggregate,
    /// The feature of a record: one byte longer.
    Feature,
    /// The hash of a record's value: another.
    ValueHash,
    /// The value of a record: another last byte.
    Value,
    /// The mark of a Merk that a record names as hosted, which says
    /// that the Merk may hold a record that no node links: none.
    MerkMark,
    /// The tree type in the row of a Merk that no element hosts, and
    /// in a drop record: another.
    RowTreeType,
    /// The columns in such a row: others.
    RowColumns,
    /// The mark in such a row: the other.
    RowMark,
}

impl Said {
    /// Every thing that a test makes a commit state otherwise.
    #[cfg(any(test, feature = "planted"))]
    pub const ALL: [Self; 23] = [
        Self::Counter,
        Self::MerkOfNodes,
        Self::Removal,
        Self::Key,
        Self::Place,
        Self::Link,
        Self::ChildPlace,
        Self::ChildPlaceOfNothing,
        Self::ChildPlaceOfTheSibling,
        Self::ChildPlaceOfAnother,
        Self::RootPlaceOfNothing,
        Self::RootPlaceOfAnother,
        Self::ChildKey,
        Self::ChildHeights,
        Self::ChildHash,
        Self::ChildAggregate,
        Self::Feature,
        Self::ValueHash,
        Self::Value,
        Self::MerkMark,
        Self::RowTreeType,
        Self::RowColumns,
        Self::RowMark,
    ];
}

#[cfg(any(test, feature = "planted"))]
thread_local! {
    static PLANTED: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
    static MET: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether `fault` is planted in this thread.
#[cfg(any(test, feature = "planted"))]
pub(super) fn planted(fault: Fault) -> bool {
    let planted = PLANTED.with(|planted| planted.get() == Some(fault));
    if planted {
        MET.with(|met| met.set(met.get() + 1));
    }
    planted
}

/// How often the writer asked on this thread whether a fault is planted
/// and was answered that it is, since a fault was last planted or taken
/// out ([`plant`]). It is the most the fault can have done: a place of
/// the writer can ask and then go on as its rule says. Zero says that
/// nothing on this thread came to a place of the fault.
#[cfg(any(test, feature = "planted"))]
#[cfg_attr(not(feature = "planted"), allow(dead_code))]
pub fn met() -> u64 {
    MET.with(std::cell::Cell::get)
}

/// The fault that is planted on this thread, for a probe that prints.
#[cfg(debug_assertions)]
pub(super) fn planted_now() -> Option<Fault> {
    #[cfg(any(test, feature = "planted"))]
    return PLANTED.with(std::cell::Cell::get);
    #[cfg(not(any(test, feature = "planted")))]
    None
}

/// Whether `fault` is planted: never, in a build that plants none.
#[cfg(not(any(test, feature = "planted")))]
#[inline(always)]
pub(super) const fn planted(_fault: Fault) -> bool {
    false
}

/// Ends the call that asks, where `fault` is planted in this thread: how
/// a test makes a call fail in its middle.
#[cfg(any(test, feature = "planted"))]
pub(super) fn fail_where_planted(fault: Fault) {
    assert!(!planted(fault), "planted: {fault:?}");
}

/// Ends no call in a build that plants none.
#[cfg(not(any(test, feature = "planted")))]
#[inline(always)]
pub(super) const fn fail_where_planted(_fault: Fault) {}

/// Plants `fault` in this thread, or with `None` takes out what is
/// planted. One fault is planted at a time, and a thread plants for
/// itself alone: the writer asks on the thread that calls it.
#[cfg(any(test, feature = "planted"))]
pub fn plant(fault: Option<Fault>) {
    PLANTED.with(|planted| planted.set(fault));
    MET.with(|met| met.set(0));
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
