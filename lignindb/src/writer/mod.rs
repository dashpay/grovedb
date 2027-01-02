//! A writer that keeps what it writes by the identity of each node, in a
//! layer over pages that it only reads. It lays out no page itself.
//!
//! **Over pages in memory nothing that is written through it is
//! kept.** Its commits are in memory and are gone when its [`Session`]
//! ends: no store is opened from them. Where its caller hands them
//! over ([`Session::hand_over`]), a maker of pages makes them into
//! pages of a page store, which the session reads from then on: a
//! store in memory ([`MemPages`]), or a store on a file
//! ([`DiskPages`]). **Over a store on a file what is written is
//! kept**: the group of each commit is appended to the log of the
//! store before the commit is kept or published
//! ([`Session::logging_to`]), and a store that is opened with groups
//! in its log makes them pages before its session is read
//! ([`Session::recover`]). The writer stands beside the write
//! transaction of [`crate::txn`], which is the engine's, and is
//! reached by tests and by the bench alone.
//!
//! A [`Session`] reads the pages of one epoch ([`Base`]), which do not
//! change while a view is read over them; a hand-over makes the next
//! epoch. A node is named by its identity (`lignin_tree::layer`), and
//! the place of its record is a hint. A [`Txn`] keeps its writes in a
//! part of the layer that it alone reads, and its commit publishes a
//! [`View`] that holds them as one group.
//!
//! A read that asks its view twice, as the read of a record of the data
//! column does, which is a flat record or else a node, answers the state
//! that its call began with: a commit between the two asks has it ask
//! again, and a hand-over between them moves no transaction off the
//! pages that it reads.
//!
//! **A page that cannot be read.** A transaction that goes onto the
//! pages of a hand-over has the session ask those pages again, at the
//! first use, what it had asked the pages before. On RocksDB a page
//! that cannot be read fails the reads that need it; here, where it
//! fails such an ask, it ends the session's answers until the store is
//! opened again: every operation of a transaction that reads or
//! writes through the pages is refused from there on, and each
//! refusal has the words of that first failure, with the epoch and
//! the prefix that were asked and what the pages said of the read.
//!
//! # What it does not take yet
//!
//! **A Merk that no element hosts** and that is not the base Merk: a
//! flat record took the node of its host. It stands by its entry among
//! the namespaces, under the prefix that the pages have it under, and
//! no node names it. The writer reads such a Merk and drops it by its
//! prefix. Until the pages keep its entry:
//!
//! - A commit that no hand-over could state of it is refused at the
//!   commit by its name, as a [`WriterError::Group`]: nothing of the
//!   commit is published, the transaction is emptied as after a
//!   conflict, and the session counts it
//!   ([`Session::refused_with_no_host`]). There are three. A move that
//!   leaves the Merk under another prefix: one that carries it, and a
//!   flat record that takes its host where a move brought the Merk
//!   since the pages. A drop or a clear of a tree above the Merk while
//!   the pages name it under the node that hosted it, which is until
//!   the commit that let it go is handed over. A node written into the
//!   Merk behind its hand-over.
//!
//!   Each of the three depends on when a hand-over ran: of the same
//!   commits one is taken where a hand-over ran between them, and
//!   refused where none did. Two stores that are given the same
//!   commits and hand over at other moments answer differently there,
//!   which a store whose answers others repeat may not do. They are
//!   taken here because this writer is reached by tests and by the
//!   bench alone, and none of the three may stay where it is the
//!   engine's.
//! - Behind a commit that drops or clears a tree above it the views
//!   have the Merk standing no more, and the pages keep its entry.
//! - A group that states a node with nothing over it in the Merk, and
//!   in which the flat record takes its host, makes its hand-over fail.
//!
//! **A Merk whose host is removed with no drop**, or put with what it
//! hosts and without the Merk, leaves with that commit where it holds
//! nothing. One that holds a node or a flat record stands on by an
//! entry of its own, as a Merk that no element hosts, and is counted
//! ([`Session::unnamed_holding`]). Where the group of the removal states
//! a node with nothing over it in a Merk below it, its hand-over fails.
//!
//! # Over a store on a file
//!
//! **What its log does not take yet.** A group of the log states a
//! hosted Merk through the whole record of the node that hosts it, and
//! names no prefix of it. A commit whose group would say less than the
//! commit did is refused before anything is appended to the log, kept
//! or published, by the name of the reason
//! ([`WriterError::Unlogged`], [`Unlogged`]) and counted under it
//! ([`Counts::unlogged`]). The transaction is empty afterwards and
//! takes the next writes. A session over pages in memory takes the
//! same commit. The reasons:
//!
//! - **A move or a clear of a subtree** ([`Unlogged::Rows`]).
//! - **The root or the mark of a hosted Merk that no whole record of
//!   the group names** ([`Unlogged::Host`]).
//! - **A record that no node links** ([`Unlogged::Unlinked`]). The
//!   commit makes a node that no stated record links, takes a link
//!   away from a child that is neither removed nor linked by another
//!   stated record nor the root, or states a root where the root
//!   before is neither linked nor removed. It is asked of what the
//!   commit states, by keys, of a Merk that the transaction marked and
//!   does not drop. A record that the commit does not state links no
//!   node that the commit makes: a link names a node by its identity,
//!   so a node that is made under the key of one that is removed is
//!   left where the record over it is not stated again. The answer is
//!   sound because no commit before left such a record in a store on
//!   a file: this rule refused each. A writer that takes such a commit
//!   has to ask otherwise.
//! - **A Merk under an element that is no tree**
//!   ([`Unlogged::UnderNoTree`]).
//! - **A node, a root, a mark or the drop of a Merk that no element
//!   hosts** and that is not the base Merk ([`Unlogged::Unhosted`]).
//!   The entry of such a namespace with no root is taken, and so are
//!   the flat records under it.
//! - **A node that no record of the log leads to, and that its tree
//!   does not hold under its key** ([`Unlogged::NoWay`]). An open has
//!   the log and the pages, and reaches a node from the root of its
//!   Merk through the records of the log. A record that the log
//!   states by a change of its hashes alone names no child there: an
//!   open lays the change over the record that an earlier group of
//!   the log states of the node, or over the record of its page where
//!   none does, and goes on through the children that this record
//!   links. A commit may state a node
//!   that is not the root of its Merk and that no record links which
//!   the log holds since the pages under the session were made: one
//!   that states a node of a hosted Merk and writes nothing of the
//!   element that hosts it brings the record of the host into its
//!   group, and a write that changes no hash above it states its node
//!   alone. Such a commit brings the way: the record over the node,
//!   as it is committed and with nothing of it changed, and the
//!   record over that, up to a node that a record of the log links or
//!   to the root of the Merk. It finds them by a walk of the tree
//!   from its root to the key of the node, and is refused where that
//!   walk does not come to the node. The session keeps what the
//!   records of the log link ([`Session::hand_over`] lets it go where
//!   it makes pages), and a link that a later record took back stays
//!   with it: no change set of a Merk and no brought host uses one.
//!
//! **What an open makes.** A store that is opened with groups in its
//! log makes them pages by one write-back before its session is read
//! or written ([`Session::recover`], [`DiskPages::recover`]). An open
//! that cannot finish fails by name ([`WriterError::Recover`]) and
//! loses nothing: the groups are in the log still, the pages are as
//! the open found them, and the next open makes the same recovery. A
//! page that a group names and that cannot be read fails the open, and
//! not a read behind it. A checkpoint that is opened with groups in
//! its log writes into files of its own alone.
//!
//! **The tree type of a hosted Merk in the log.** The log says the
//! tree type of a Merk in the whole record of its host, by one byte,
//! and zero says nothing of it: the Merk then has the type that an
//! older record of the log stated of it last, or else the one that
//! the pages have. A commit to a log states the type of a Merk that it
//! enters and of one that its transaction stated anew, and of no
//! other: the record of a host may name a Merk with the type that it
//! was entered with, which a statement anew leaves as it is, and the
//! pages may have a type that the log has stated anew since. For a
//! Merk that was stated anew the record of the host is whole in the
//! group with the new type, and the commit brings the host where the
//! transaction did not write it. So an open gives a subtree the tree
//! type that it was stated with last.
//!
//! **A limit of the log that stays: a Merk that has another tree type
//! cannot be stated anew as a tree of the type whose byte is zero.**
//! That byte says nothing in a record of the log, and the format of
//! the log is fixed. The commit is refused before anything is
//! appended ([`WriterError::TreeType`]), and its transaction is as it
//! was. GroveDB makes no such statement: the one conversion that it
//! has goes to tree types of other bytes.
//!
//! **What an open refuses, and what it does not tell.** The replay of
//! the groups refuses by name, laying nothing: a group that clears a
//! subtree; one that moves a Merk; one that states a node, a rooted
//! entry or the removed entry of a Merk that no element hosts; one
//! that names a Merk under an element which has no place for one. A
//! group that states a node which no record of the log leads to from
//! the root of its Merk is refused where its pages are laid out, and
//! so is one whose record names a child, or the root of a Merk that
//! it hosts, at a place of the pages that is not the node's: where
//! the group does not state the node and the last hand-over gave it
//! no place, that place is all that an open has. The maker of the
//! pages reads the record at the place, and takes the place where
//! that record is the node's, by the identity in it. One node is
//! taken at a place unread: where a record that the group states
//! again or removes named the place before by the same link, with the
//! length of the key, the heights and the hash, or as the root of the
//! same Merk. The pages have there the node that they linked so, and
//! the identity that the group says of it is held to nothing; for a
//! second node that the group says at that place the record is read.
//! Every other place fails the open by name. A
//! group that states a host by its change alone, where the root of a
//! Merk under it moved, is refused where its pages are laid out, in
//! the shapes that the tests make: the page of the host names the root
//! before, which the group removed or which reaches the stated nodes
//! no more. That no shape of a tree passes is a reading of the lay-out
//! and no proof; a planted fault holds those shapes to it. **One group
//! in part passes
//! an open, in every build: a group whose commit left a record that
//! no node links, and which does not state that record.** The open
//! takes it for a whole group, and the record is in no Merk and in no
//! flat row afterwards. The commit appends no such group. A caller
//! may have each commit tried as an open would take it
//! ([`DiskPages::would_recover`]), as the engine does in a build with
//! debug assertions: the open is held to what the views of the session
//! make of the same commits ([`Session::would_hand_over`]), and the
//! commit that left the log otherwise answers with the difference.
//!
//! **What a hand-over makes of a log.** A session whose commits go to
//! the log of a store hands over as an open of that store would: a
//! session as an open makes it takes the groups since the last
//! hand-over, lays them over the pages and makes pages of them
//! ([`Session::hand_over_as_opened`], [`DiskPages::hand_over`]).
//! Nothing that the views of the live session hold beside the groups
//! goes into the pages. So a store that is cut off before a hand-over
//! opens with the pages that the hand-over would have made, under a
//! tree that a commit of the group deleted too. A session over pages
//! in memory hands over from its views ([`Session::hand_over`]).
//!
//! **Under a drop the dry run holds the open to nothing.** What a
//! commit stated of a Merk that lies below one which a later commit
//! of the same log drops is written by an open, and by the hand-over
//! of a log: they lay every record of the log. The views of a session
//! let go of it where their walk from the dropped root does not come
//! to it through the entries of the group; so they withhold the drop
//! record of a tree that was deleted below, which an open keeps. No
//! reader comes below a drop, and the drop takes either. The dry run
//! leaves out a node that a drop record takes for both, each by its
//! own walk; a node that a drop record takes for one of them and that
//! the other has nothing of, neither an entry nor a record in the
//! pages; and a drop record that one of them alone states where the
//! other comes to its Merk from a drop record of its own. It counts
//! what it left out ([`DiskPages::spared_under_a_drop`]). Everything
//! else that a group gives the maker is held to the views, field by
//! field ([`DiskPages::would_recover`] says what is compared with
//! what, and the two fields of a drop record that nothing holds).
//!
//! **What no Merk stages.** The reasons above are what a store that
//! is opened could not tell. Whether the change sets of a commit are
//! such as a Merk stages is asked by the maker of the pages, at the
//! hand-over and at an open. Two batches that are not are refused by
//! a commit whose group goes to a log, before the group is appended
//! and with nothing kept or published ([`WriterError::Group`]): one
//! that removes a node and leaves a link to it, in a record that the
//! commit does not state or in one that it states with that link; and
//! one that puts a second node as the host of a Merk. The first is
//! asked by a walk from the root of the Merk to the key of each node
//! that the commit removes, as the commit leaves the tree: a record
//! on that way which links the node names it still. The second is
//! asked of each Merk that a whole record of the group names: the
//! node that the transaction, or else its view, has as the host of
//! the Merk is the one under the key of that record, in the Merk
//! that the record is stated in. Each is counted
//! ([`Counts::removed_and_named`], [`Counts::second_hosts`]). A batch
//! that makes a node again under the key of the removed node, with
//! the record over it not stated, is refused as leaving a record that
//! no node links. A session over pages in memory takes each of them,
//! and no pages are made of its group: the hand-over fails by the
//! name that the maker gives. No change set of a Merk is so: the
//! record over a node that goes lets go of it, and its hashes change.
//!
//! **Behind a hand-over that failed for its group a session whose
//! commits go to a log takes no commit** ([`WriterError::Stopped`],
//! [`Session::stopped`]): a transaction that wrote something is
//! refused its commit by that name, before a conflict is looked for,
//! with nothing appended, kept or published, since an open would not
//! come to it. One that wrote nothing commits nothing, as before, and
//! one that cannot be committed as it stands (a scope of it open, a
//! mark left, or poisoned) answers that first. A hand-over that the
//! store did not carry out, and one that was only tried, stop nothing.
//!
//! **A subtree that is asked for by its prefix alone.** The pages of a
//! store on a file name a hosted Merk by its generation, in the record
//! of its host, and by no prefix. A session over a store that was
//! opened finds such a Merk through the element that a caller with the
//! path tells it ([`Txn::tell_host`]). **A caller that has the prefix
//! and no path is answered that nothing is entered there, also where
//! the pages hold a Merk**, and the answer is kept for the pages of
//! that epoch: a host that is told afterwards is not taken for it. The
//! ask cannot be refused, since nothing entered is an answer that its
//! callers need: GroveDB's engine asks what is entered under a prefix
//! where it plans a batch, where it applies one and where it enters
//! the subtrees that a write group owes; a change set states a subtree
//! as a whole by its prefix; and a cursor asks at its first step
//! whether flat records are kept under its prefix. Where a host
//! is told behind such an answer and its record names a Merk there,
//! the answer was wrong: from then on the session refuses each ask of
//! the prefix over those pages by a name of its own
//! ([`WriterError::PrefixAlone`]) and counts it
//! ([`Counts::prefix_alone`]). A transaction keeps what it was
//! answered: one that is told a host of the prefix asks the session
//! again, and one that is never told goes on with the answer that it
//! has. A caller that never tells a host, as
//! one does that serves a part of a subtree by its prefix, reads an
//! empty subtree where the pages hold one. This holds until the pages
//! name a hosted Merk by its prefix.

mod after;
mod base;
mod disk;
mod error;
mod fault;
mod fold;
mod group;
mod loose;
mod lower;
mod mem;
mod namespaces;
mod over;
mod read;
mod replay;
mod session;
mod set;
mod stands;
#[cfg(all(test, not(loom)))]
mod tests;
mod txn;

pub use base::Base;
pub use disk::{Begun, DiskPages};
pub use error::{Unlogged, WriterError};
#[cfg(feature = "planted")]
#[doc(hidden)]
pub use fault::{met, plant, Fault, Said};
pub use group::GroupNamed;
/// How the page store under [`DiskPages`] is opened
/// ([`DiskPages::make_as`], [`DiskPages::open_as`]).
pub use lignin_store::v2::Options as StoreOptions;
pub use lower::{Child, Hosted, Lower, LowerError, Made, Node};
pub use mem::MemPages;
pub use namespaces::Namespaces;
pub use over::{Epoch, Hosts, Over, TreeTypes};
pub use read::{Flat, Pages, Read};
pub use session::{Asker, Counts, Holds, LogSink, NotMade, Recovered, Session, Under, View};
pub use stands::{Entered, Name, PagesEntry, PagesHosted, PagesMerk};
pub use txn::{Applied, Committed, Kept, RootSaid, Scope, Staged, Txn};
