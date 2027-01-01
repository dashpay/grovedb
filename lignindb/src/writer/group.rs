//! The group of a commit: what the commit changed, as the entries of the
//! log of the new store state it (`docs/lignindb/v2-log.md`).
//!
//! **A group is kept until its commit is made into pages.** Over pages
//! in memory the writer keeps nothing in a file: a group is encoded so
//! that a commit does the work of one, and the bytes of the newest lie
//! in the session until the next commit. Over pages that are made of
//! the commits, the session also keeps the groups of the commits since
//! the last hand-over, in their order, and the hand-over reads them
//! (`Session::hand_over`). A session whose commits go to the log of a
//! store on a file appends each group there before the commit is kept
//! or published (`Session::logging_to`), and an open of that store
//! reads them from the log (`replay`). Over other pages nothing reads a
//! group but a test and whoever counts it.
//!
//! A group states:
//!
//! - the identity counter of the session;
//! - each Merk that the transaction wrote nodes of and that stands once
//!   the commit is published, by its generation, and behind it each node
//!   that the transaction holds an entry of: its whole record, what the
//!   transaction changed of it where a change entry can name that
//!   ([`Changed`]), or that it is gone;
//! - each flat record that the transaction put or removed, under the key
//!   that its row has in the flat tree;
//! - the entry of each Merk that nothing hosts, where the transaction
//!   entered the Merk, moved its root, or was the first to mark it as
//!   one that may hold a record which its tree does not reach: prefix,
//!   generation, tree type, root and that mark. The root is named by
//!   its node, and as none where its key was left with no node;
//! - the drop record of each committed Merk whose nodes the transaction
//!   took, with the root it had as it was committed, and the removal of
//!   its own entry where nothing hosted it.
//!
//! A Merk that an element hosts has no entry of its own: the whole
//! record of its host states it, with the root that the statement of
//! the Merk's generation has at the commit. The record of a host in the
//! layer names its Merks and no root, so a host is stated whole
//! wherever the transaction stated the root of a Merk it names,
//! whatever else changed of it. Where the transaction holds no entry of
//! that host, the group brings it as it is committed, with nothing of
//! it changed: the transaction wrote no key there. Nothing is stated of
//! what was entered below a dropped Merk, which is reached from the
//! drop record.
//!
//! **A commit with a move or a clear is stated in part.** A move writes
//! the entries and the flat records of what it moves under their new
//! prefixes, and a clear the flat records that stay under the new
//! generation. Neither is stated here, and the session says of such a
//! group that it leaves rows out (`Session::group_leaves_rows_out`). A
//! session whose commits go to a log refuses the commit
//! (`Unlogged::Rows`).
//!
//! **So is a commit that states the root of a hosted Merk whose host
//! names no Merk in the layer:** a host that the pages alone hold, or
//! one whose record keeps the hosts of its cell. What a cell hosts is
//! read from its page with its value, and no record here states it.
//! Over pages that are made of the commits the group states such a
//! host whole all the same: the commit brings a host that the pages
//! alone hold as its page has it, and a record that keeps the hosts of
//! its cell is stated with what the cell hosts (`Commit::whole`).
//! Where a group names such a Merk in no whole record after that, a
//! session whose commits go to a log refuses the commit
//! (`Unlogged::Host`).
//!
//! The nodes of a Merk come in the order in which the transaction first
//! wrote them, and a Merk is named again wherever the nodes of another
//! came between.
//!
//! What a node of a Merk that stands no more was written with is not
//! stated: the transaction took that Merk out itself, and nothing reads
//! what it wrote there before. Neither is a node that the transaction
//! made and removed again, which was never a node of the store, nor one
//! that it wrote as it was.
//!
//! These are as the hand-over needs them, which has the pages beside
//! the groups and makes up for each. An open of a store on a file hands
//! the groups of its log over in the same way, before its session is
//! read (`Session::recover`). Nothing else makes pages of a group: a
//! build with debug assertions reads each group behind its commit,
//! where it holds what the commits fold to against the view
//! (`Session::fold_on`), and a test reads what one names
//! (`Session::group_named`).
//!
//! - **A place is the one that the entry of the layer has.** A record,
//!   a change and a removal are stated with the place of the node's
//!   record in the pages, where the node has one, a link with the place
//!   that its child was last seen at, and the root of a Merk with the
//!   place of its record, where the commit has it from the pages or an
//!   entry of the root has one (`placed`). A place is of the pages
//!   that the commit was made over: the pages that an open finds under
//!   the groups which no write-back covers. The place of a node's own
//!   record is a hint all the same: an open lays a change, a kept
//!   value and a removal only where the record at the place is the
//!   node's, and fails by name where it is not. The place of a child
//!   and of a root is more than one where the group does not state
//!   that node and the last hand-over gave it no place: it is all that
//!   an open has of the node then, and goes into the record that is
//!   made. The maker of the pages holds the record at that place to
//!   the node where its walk of the group reads the page, and an open
//!   fails by name where the record is another's or none. It does not
//!   read the page for a place that a record which the group states
//!   again or removes named before by the same link, or as the root
//!   of the same Merk: that place is the one that the pages linked
//!   so, and one node is taken there, with the identity that the
//!   group says of it held to nothing. For a second node that the
//!   group says at that place the page is read.
//! - **No adopted entry.** The hand-over gives the maker nodes of the
//!   pages that no commit wrote, as their pages have them: those on the
//!   way to a host that no commit stated, and to a node that a commit
//!   stated with nothing over it. No group says so.
//! - **The hash of a value is always stated.** Whether it follows from
//!   the value is not said where a node is written.
//! - **The kind of a kept value is two zero bytes,** and the tree type
//!   of a hosted Merk that the pages have is zero: neither is said where
//!   a node is written.
//! - **Every column is named** in an entry and in a drop record, but for
//!   the drop record of a clear, which names the data column: which
//!   columns hold records is not kept here, and a named column may hold
//!   none.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{
            scan, write_file_start, Change, Entry as Stated, GroupWriter, LogHosting, LogLink,
            LogMerk, LogMerks, LogRecord, LogStart, LogValue, MerkEntry,
        },
        log::{LogNamespace, LogUnhosted},
        rows::{Column as RowColumn, Columns, Row},
        spine::{Heights, ValueKind, KIND_LEN},
        Error,
    },
};
use lignin_tree::layer::{
    Changed, Counter, Entry, Generation, HostedMerk, Hosts, Identity, Layers, Link, Part, Place,
    Record, Value,
};

use super::{
    fault::{planted, Fault, Said},
    session::FlatPart,
    stands::Dropped,
    WriterError,
};
use crate::txn::{Column, Subtree, Unit};

/// What the log names a Merk as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// One that an element hosts.
    Hosted,
    /// The base Merk of the store.
    Base,
    /// Another that nothing hosts, with its prefix.
    Unhosted(Subtree),
}

/// A Merk that nothing hosts, as its entry states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unhosted {
    pub(super) subtree: Subtree,
    pub(super) generation: Generation,
    /// The first byte of its tree type.
    pub(super) tree_type: u8,
    /// Its root, with the place of the root's record in the pages where
    /// the commit has it from them: a root that the group holds no
    /// entry of is found by it.
    pub(super) root: Option<(Identity, Option<Place>)>,
    /// Whether it may hold a record that its tree does not reach.
    pub(super) unreached: bool,
}

/// A node that the commit brings into its group with nothing of it
/// changed: the host of a Merk whose root the transaction stated, as it
/// is committed. The log has the root of a hosted Merk in the whole
/// record of its host.
pub(super) struct Brought {
    /// The generation of the Merk that the node is in, and what the log
    /// names that Merk as.
    pub(super) merk: Generation,
    pub(super) kind: Kind,
    /// The prefix that this Merk stands under.
    pub(super) under: Subtree,
    pub(super) identity: Identity,
    /// Its record, as one that is stated whole with its value kept.
    pub(super) record: Arc<Record>,
}

/// What says the node of a Merk's root, with the place of its record
/// in the pages where that is known ([`Commit::rooted`]).
pub(super) type Rooted<'a> = dyn Fn(&HostedMerk) -> Option<(Identity, Option<Place>)> + 'a;

/// What a commit hands over to be stated.
pub(super) struct Commit<'a> {
    /// The version that the commit publishes.
    pub(super) version: u64,
    /// The identity counter of the session.
    pub(super) counter: Counter,
    /// The nodes of the view that the commit is laid over, and the
    /// counter of identities that the pages under it cover: a node
    /// above it has no record in a page.
    pub(super) before: &'a Layers,
    pub(super) pages: Counter,
    /// The entries of the transaction.
    pub(super) own: &'a Part,
    /// The nodes it holds an entry of, each with the generation of its
    /// Merk, in the order of their first writes.
    pub(super) laid: &'a [(Generation, Identity)],
    /// The Merks that stand under the prefixes it wrote nodes under,
    /// each by its generation.
    pub(super) merks: &'a [(Generation, Kind)],
    /// The flat records it put, and with `None` removed.
    pub(super) flat: &'a FlatPart,
    /// The generation that the flat records of each unit are kept
    /// under, or `None` for a unit under whose prefix nothing stands.
    pub(super) flat_under: &'a BTreeMap<Unit, Option<Generation>>,
    /// The Merks that nothing hosts and that the transaction entered or
    /// moved the root of.
    pub(super) unhosted: &'a [Unhosted],
    /// The committed Merks whose nodes the transaction took.
    pub(super) dropped: &'a [&'a Dropped],
    /// Whether the transaction stated the root of a Merk or is the
    /// first to mark it, by the Merk's generation.
    pub(super) moved: &'a dyn Fn(Generation) -> bool,
    /// The node of the root of a Merk as the commit leaves it, for a
    /// Merk as the record of its host names it. The record names the
    /// Merks it hosts and no root. With the place of that node's record
    /// in the pages, where the commit has it from them.
    pub(super) rooted: &'a Rooted<'a>,
    /// Whether a Merk may hold a record that its tree does not reach,
    /// by the Merk's generation, as the commit leaves it. The record
    /// of a host names the Merks it hosts and no mark.
    pub(super) marked: &'a dyn Fn(Generation) -> bool,
    /// The hosts that the transaction holds no entry of and whose
    /// record the group states all the same.
    pub(super) brought: &'a [Brought],
    /// The nodes on the way to a node that the group states and that
    /// no record of the log leads to, each as it is committed and with
    /// nothing of it changed: the group states them behind the hosts
    /// that it brings. They are found from a group that was stated
    /// without them, so the commit fills them in and states its group
    /// once more ([`Txn::commit`](super::Txn::commit), the way).
    pub(super) way: &'a RefCell<Vec<Brought>>,
    /// How many places for a Merk the element of a node has whose
    /// record states this value (`Session::places_of`): `None` where
    /// the session is told nothing of it, and for a value that is the
    /// cell's.
    pub(super) places: &'a dyn Fn(&Value) -> Option<usize>,
    /// Counts a record that names a Merk under an element that is no
    /// tree (`Session::named_under_no_tree`).
    pub(super) under_no_tree: &'a dyn Fn(),
    /// Told each Merk that a whole record of the group names as one
    /// that its node hosts, by the Merk's generation: the record states
    /// the root and the mark of the Merk.
    pub(super) named: &'a dyn Fn(Generation),
    /// Told where the group states a node of a Merk that no element
    /// hosts and that is not the base Merk.
    pub(super) alone: &'a dyn Fn(),
    /// Whether the record of the node is stated whole whatever changed
    /// of it: the node hosts a Merk whose root or mark the transaction
    /// stated, and its record keeps what its cell hosts, so it names
    /// no Merk by which [`Self::moved`] could be asked.
    pub(super) whole: &'a dyn Fn(Identity) -> bool,
    /// Told each node that the group states with a record, with the
    /// generation of its Merk: the transaction's own and the brought
    /// ones, as whoever reads the group has them.
    pub(super) stays: &'a dyn Fn(Generation, Identity, &Record),
    /// Told each node that the group states as removed, with the
    /// generation of its Merk and its key.
    pub(super) gone: &'a dyn Fn(Generation, Identity, &[u8]),
    /// Told each Merk that a whole record of the group names as one
    /// that its node hosts, with that record: the record that is told
    /// last ([`Self::stays`]).
    pub(super) hosts: &'a dyn Fn(&Record, &HostedMerk),
    /// The tree type that the group states of a Merk which a whole
    /// record names, as its one byte, where the record or the cell of
    /// the node says the byte that is given with the Merk's
    /// generation: zero leaves the type unsaid. A session whose
    /// commits go to a log states the type of a Merk that the commit
    /// enters and of one that its transaction stated anew, and leaves
    /// every other unsaid: what a record said of a Merk before is no
    /// statement of this commit, and may be older than a statement
    /// anew.
    pub(super) kind: &'a dyn Fn(Generation, u8) -> u8,
    /// Told where the group is refused for a node that it would state
    /// twice.
    pub(super) twice: &'a dyn Fn(),
    /// What the cell of a node hosts in the pages under the view of
    /// the commit, as a whole record of the node states it: each Merk
    /// with the root that the commit states of it, else the one that
    /// the cell has. `None` over pages that are not made of the
    /// commits, and where the read failed, which the commit answers
    /// with.
    pub(super) cell: &'a dyn Fn(Identity, Place) -> Option<Vec<LogMerk>>,
}

/// Whether the transaction stated the root of a Merk that `record`
/// names as hosted, or is the first to mark one. The log has the root
/// and the mark of such a Merk in the whole record of its host and
/// nowhere else, so that record is stated whole then, whatever else
/// changed of it.
fn roots_moved(record: &Record, moved: &dyn Fn(Generation) -> bool) -> bool {
    match &record.hosts {
        Hosts::Cell => false,
        Hosts::These(merks) => merks.iter().any(|merk| moved(merk.generation)),
    }
}

/// Whether the group leaves the entry `record` of a node out: nothing
/// of it changed, and the transaction neither stated the root of a Merk
/// that it names as hosted nor is the first to mark one.
pub(super) fn left_out(record: &Record, moved: &dyn Fn(Generation) -> bool) -> bool {
    record.changed.is_nothing() && !roots_moved(record, moved)
}

/// The root `root` of a Merk as a group states it: with the place of
/// its record in the pages, where the commit names none and an entry
/// of the node has one. The entry of a node of which nothing changed
/// is not stated, and whoever has the group and the pages alone finds
/// such a root by its place.
fn placed(
    commit: &Commit<'_>,
    root: Option<(Identity, Option<Place>)>,
) -> Option<(Identity, Option<Place>)> {
    let (identity, hint) = root?;
    if hint.is_some() || planted(Fault::RootOfPagesUnplaced) {
        return Some((identity, root_otherwise(hint)));
    }
    let entry = (commit.own.get(identity)).or_else(|| commit.before.get(identity));
    let cell = match entry {
        Some(Entry::Record(record) | Entry::Hashes(record)) => record.cell,
        Some(Entry::Removed(_)) | None => None,
    };
    Some((identity, root_otherwise(cell)))
}

/// The place `at` of a root, or another where a test makes the commits
/// state the place of a root otherwise.
fn root_otherwise(at: Option<Place>) -> Option<Place> {
    let place = at?;
    let slot = match () {
        () if otherwise(Said::RootPlaceOfNothing) => Some(lignin_format::v2::Slot::MAX),
        () if otherwise(Said::RootPlaceOfAnother) => {
            lignin_format::v2::Slot::new(place.slot().index() + 1)
        }
        () => return at,
    };
    slot.map(|slot| Place::new(place.page(), slot)).or(at)
}

/// Whether a test makes the commits state `said` otherwise than they
/// have it: in no build that plants nothing.
fn otherwise(said: Said) -> bool {
    planted(Fault::SaidOtherwiseToTheLog(said))
}

/// `record` with one thing otherwise, where a test makes the commits
/// state that thing of a record otherwise.
#[cfg(any(test, feature = "planted"))]
fn record_otherwise(record: &Record) -> Option<Record> {
    let longer = |bytes: &[u8]| [bytes, &[0xff]].concat();
    let said = Said::ALL.into_iter().find(|said| otherwise(*said))?;
    let mut other = record.clone();
    match said {
        Said::Key => other.key = (&*longer(&record.key[..])).into(),
        Said::Place => other.cell = None,
        Said::Feature => other.feature = (&*longer(&record.feature[..])).into(),
        Said::ValueHash => other.value_hash[0] ^= 0xff,
        Said::Value => {
            let Value::Bytes(bytes) = &record.value else {
                return None;
            };
            let mut bytes = bytes.to_vec();
            *bytes.last_mut()? ^= 0xff;
            other.value = Value::Bytes(bytes.into());
        }
        Said::Link => {
            if other.left.take().is_none() {
                other.right.take()?;
            }
        }
        Said::ChildPlaceOfNothing => {
            let cell = other.cell;
            for link in [&mut other.left, &mut other.right].into_iter().flatten() {
                let page = link.hint.or(cell)?.page();
                link.hint = Some(Place::new(page, lignin_format::v2::Slot::MAX));
            }
        }
        Said::ChildPlaceOfTheSibling => match (&mut other.left, &mut other.right) {
            (Some(left), Some(right)) => std::mem::swap(&mut left.hint, &mut right.hint),
            _ => return None,
        },
        Said::ChildPlaceOfAnother => {
            let link = [&mut other.left, &mut other.right]
                .into_iter()
                .flatten()
                .next()?;
            let at = link.hint?;
            let behind = lignin_format::v2::Slot::new(at.slot().index() + 1)?;
            link.hint = Some(Place::new(at.page(), behind));
        }
        Said::ChildPlace
        | Said::ChildKey
        | Said::ChildHeights
        | Said::ChildHash
        | Said::ChildAggregate => {
            for link in [&mut other.left, &mut other.right].into_iter().flatten() {
                match said {
                    Said::ChildPlace => link.hint = None,
                    Said::ChildKey => link.key = (&*longer(&link.key[..])).into(),
                    Said::ChildHeights => link.side.heights.0 += 1,
                    Said::ChildHash => link.side.hash[0] ^= 0xff,
                    _ => link.side.aggregate = (&*longer(&link.side.aggregate[..])).into(),
                }
            }
        }
        _ => return None,
    }
    Some(other)
}

/// No record is stated otherwise in a build that plants nothing.
#[cfg(not(any(test, feature = "planted")))]
#[inline(always)]
const fn record_otherwise(_record: &Record) -> Option<Record> {
    None
}

/// The columns that hold records.
fn columns(of: &[RowColumn]) -> Columns {
    let mut columns = Columns::NONE;
    for column in of {
        columns = columns.with(*column).unwrap_or(columns);
    }
    columns
}

fn refused(error: Error) -> WriterError {
    WriterError::Group(error.to_string())
}

fn not_stated(what: &'static str) -> WriterError {
    WriterError::Group(what.to_owned())
}

/// Appends the group of `commit` to `out`, and answers how many bytes
/// it is. Where the group is refused, `out` is as it was.
pub(super) fn encode(commit: &Commit<'_>, out: &mut Vec<u8>) -> Result<usize, WriterError> {
    let version = CommitVersion::new(commit.version);
    let version = version.ok_or_else(|| not_stated("a commit with no version"))?;
    let counter = match otherwise(Said::Counter) {
        true => (commit.counter.next()).map_or(commit.counter, |(_, next)| next),
        false => commit.counter,
    };
    let mut group = GroupWriter::new(version, counter, out);
    // The Merk that was named last, and where the Merk of the node
    // before was found among those that stand.
    let (mut named, mut found) = (None, 0);
    for (generation, identity) in commit.laid {
        let Some(entry) = commit.own.get(*identity) else {
            continue;
        };
        let nothing = match entry {
            Entry::Record(record) | Entry::Hashes(record) => {
                left_out(record, commit.moved) && !(commit.whole)(*identity)
            }
            // A node that the transaction made and removed again was
            // never a node of the store.
            Entry::Removed(_) => match commit.before.get(*identity) {
                Some(Entry::Removed(_)) => true,
                Some(Entry::Record(_) | Entry::Hashes(_)) => false,
                None => commit.pages.last().is_none_or(|last| *identity > last),
            },
        };
        if nothing {
            continue;
        }
        if commit.merks.get(found).map(|(merk, _)| merk) != Some(generation) {
            match commit.merks.iter().position(|(merk, _)| merk == generation) {
                Some(at) => found = at,
                // The Merk stands no more.
                None => continue,
            }
        }
        if named != Some(*generation) {
            let merk = match &commit.merks[found].1 {
                Kind::Hosted => MerkEntry::Hosted(*generation),
                Kind::Base => MerkEntry::Base(*generation),
                Kind::Unhosted(prefix) => {
                    (commit.alone)();
                    MerkEntry::Unhosted(*generation, prefix.as_bytes())
                }
            };
            if named.is_none() || !otherwise(Said::MerkOfNodes) {
                group.merk(merk).map_err(refused)?;
            }
            named = Some(*generation);
        }
        match entry {
            Entry::Removed(gone) => {
                (commit.gone)(*generation, *identity, &gone.0);
                if !otherwise(Said::Removal) {
                    group.removed(*identity, gone.1, &gone.0).map_err(refused)?;
                }
            }
            Entry::Record(record) | Entry::Hashes(record) => {
                (commit.stays)(*generation, *identity, record);
                node(&mut group, *identity, record, commit)?;
            }
        }
    }
    let way = commit.way.borrow();
    for host in commit.brought.iter().chain(way.iter()) {
        // A node is stated once in a group. One of which the
        // transaction's own entry is stated above is brought by
        // nothing: the two would say two things of one node, and
        // whoever reads the group takes the later.
        let own = match commit.own.get(host.identity) {
            Some(Entry::Record(record) | Entry::Hashes(record)) => !left_out(record, commit.moved),
            Some(Entry::Removed(_)) => true,
            None => false,
        };
        if own
            && commit.laid.iter().any(|(_, laid)| *laid == host.identity)
            && !planted(Fault::NodeStatedTwice)
        {
            (commit.twice)();
            return Err(WriterError::Group(format!(
                "the group would state the node {:?} twice: by the entry of the transaction and \
                 by a record that the commit brought",
                host.identity
            )));
        }
        if named != Some(host.merk) {
            let merk = match &host.kind {
                Kind::Hosted => MerkEntry::Hosted(host.merk),
                Kind::Base => MerkEntry::Base(host.merk),
                Kind::Unhosted(prefix) => {
                    (commit.alone)();
                    MerkEntry::Unhosted(host.merk, prefix.as_bytes())
                }
            };
            group.merk(merk).map_err(refused)?;
            named = Some(host.merk);
        }
        (commit.stays)(host.merk, host.identity, &host.record);
        node(&mut group, host.identity, &host.record, commit)?;
    }
    let mut key = Vec::new();
    for ((unit, own_key), value) in commit.flat {
        let Some(Some(generation)) = commit.flat_under.get(unit) else {
            continue;
        };
        let row = Row::Record {
            column: match unit.column {
                Column::Data => RowColumn::Data,
                Column::Aux => RowColumn::Aux,
                Column::Roots => RowColumn::Roots,
                Column::Meta => RowColumn::Meta,
            },
            prefix: unit.subtree.as_bytes(),
            generation: *generation,
            key: own_key,
        };
        key.clear();
        row.write(&mut key)
            .map_err(|fault| refused(Error::Body(fault)))?;
        match value {
            Some(value) => group.flat_put(&key, value),
            None => group.flat_remove(&key),
        }
        .map_err(refused)?;
    }
    // The rows that name a root, as the commit has them: a debug
    // build holds what was encoded to them (`round_trip`).
    #[cfg(debug_assertions)]
    let mut rows: Vec<(bool, LogNamespace<'_>)> = Vec::new();
    for merk in commit.unhosted {
        if planted(Fault::EntryLeftOut) {
            break;
        }
        let entry = LogNamespace {
            prefix: merk.subtree.as_bytes(),
            generation: merk.generation,
            tree_type: merk.tree_type,
            columns: columns(&RowColumn::RECORDS),
            unlinked: merk.unreached,
            unhosted: Some(LogUnhosted {
                root: placed(commit, merk.root),
            }),
        };
        #[cfg(debug_assertions)]
        rows.push((false, entry));
        group
            .namespace(&row_otherwise(entry, true))
            .map_err(refused)?;
    }
    for merk in commit.dropped {
        if planted(Fault::DropRecordLeftOut) {
            break;
        }
        let record = LogNamespace {
            prefix: merk.subtree.as_bytes(),
            generation: merk.generation,
            tree_type: merk.tree_type,
            columns: match merk.cleared {
                true => columns(&[RowColumn::Data]),
                false => columns(&RowColumn::RECORDS),
            },
            unlinked: merk.unreached,
            unhosted: Some(LogUnhosted { root: merk.root }),
        };
        #[cfg(debug_assertions)]
        rows.push((true, record));
        group
            .dropped(&row_otherwise(record, !merk.cleared))
            .map_err(refused)?;
        // The entry of a Merk that nothing hosted goes with the Merk. A
        // clear leaves the namespace, whose entry is of the new Merk.
        if !merk.hosted && !merk.cleared {
            let row = Row::Namespace {
                prefix: merk.subtree.as_bytes(),
                generation: merk.generation,
            };
            key.clear();
            row.write(&mut key)
                .map_err(|fault| refused(Error::Body(fault)))?;
            group.flat_remove(&key).map_err(refused)?;
        }
    }
    let len = group.finish().map_err(refused)?;
    // Only the two loops above encode such a row, and each notes what
    // it encodes: a group with none is not read back.
    #[cfg(debug_assertions)]
    if !rows.is_empty() {
        round_trip(commit.version, &out[out.len() - len..], &rows);
    }
    Ok(len)
}

/// Holds the group `bytes` of the commit `version`, as it was encoded,
/// to the rows that name a root as the commit has them: `given` is
/// each entry of a namespace (`false`) and each drop record (`true`),
/// in their order. A debug build asks behind every group that it
/// encodes with such a row.
///
/// Such a row states the tree type, the columns and the mark of its
/// Merk. Whoever makes pages of the log reads them from the log, and
/// so does the dry run of an open on both of its sides; once the
/// commit is made, no view of the session says anything of a Merk that
/// stands no more. So this is what holds the encoder in them, and it
/// holds nothing before the encoder.
#[cfg(debug_assertions)]
fn round_trip(version: u64, bytes: &[u8], given: &[(bool, LogNamespace<'_>)]) {
    let read = |what: Error| -> ! { panic!("the group that was encoded is no group: {what}") };
    let after = version.checked_sub(1).and_then(CommitVersion::new);
    let Some(after) = after else {
        return;
    };
    let header = FileHeader::new(FileKind::Log, 1).unwrap_or_else(|what| read(what));
    let mut file = Vec::new();
    let start = LogStart { base: 0, after };
    write_file_start(&header, &start, &mut file).unwrap_or_else(|what| read(what));
    file.extend_from_slice(bytes);
    let (_, _, mut groups) = scan(&file).unwrap_or_else(|what| read(what));
    let Some((_, group)) = groups.next() else {
        panic!("the group that was encoded is not read");
    };
    let mut stated = Vec::new();
    for entry in group.entries() {
        match entry {
            Stated::Namespace(entry) => stated.push((false, entry)),
            Stated::Dropped(record) => stated.push((true, record)),
            _ => {}
        }
    }
    assert_eq!(
        stated, given,
        "the group of the commit {version} states the rows that name a root otherwise than the \
         commit has them"
    );
}

/// `row` with one thing otherwise, where a test makes the commits
/// state that thing of a row that names a root otherwise: `whole` says
/// that the row names every column that holds records.
fn row_otherwise(mut row: LogNamespace<'_>, whole: bool) -> LogNamespace<'_> {
    row.tree_type ^= u8::from(otherwise(Said::RowTreeType));
    if otherwise(Said::RowColumns) {
        row.columns = match whole {
            true => columns(&[RowColumn::Data]),
            false => columns(&RowColumn::RECORDS),
        };
    }
    row.unlinked ^= otherwise(Said::RowMark);
    row
}

/// States what the transaction changed of the node `identity`, whose
/// record it holds as `record`.
fn node(
    group: &mut GroupWriter<'_>,
    identity: Identity,
    record: &Record,
    commit: &Commit<'_>,
) -> Result<(), WriterError> {
    // What the commit is told of the record is of the record as it
    // is, also where a test makes the group state it otherwise.
    let told = record;
    let other = record_otherwise(record);
    let record = other.as_ref().unwrap_or(record);
    let changed = record.changed;
    let whole = changed.is_whole() || roots_moved(record, commit.moved) || (commit.whole)(identity);
    if changed.is_nothing() && !whole {
        return Ok(());
    }
    if !whole {
        let mut change = Change::of(identity, record.cell);
        let (left, right) = (record.left.as_ref(), record.right.as_ref());
        let named = |field: Changed| changed.has(field);
        let of = |link, field: Changed| of_side(link, named(field));
        change.left_hash = of(left, Changed::LEFT_HASH).map(|link| &link.side.hash);
        change.right_hash = of(right, Changed::RIGHT_HASH).map(|link| &link.side.hash);
        change.value_hash = named(Changed::VALUE_HASH).then_some(&record.value_hash);
        change.left_heights = of(left, Changed::LEFT_HEIGHTS).map(heights);
        change.right_heights = of(right, Changed::RIGHT_HEIGHTS).map(heights);
        change.left_aggregate = of(left, Changed::LEFT_AGGREGATE).map(|link| &*link.side.aggregate);
        change.right_aggregate =
            of(right, Changed::RIGHT_AGGREGATE).map(|link| &*link.side.aggregate);
        change.feature = named(Changed::FEATURE).then_some(&*record.feature);
        return group.change(&change).map_err(refused);
    }
    let mut hosted = [LogMerk {
        tree_type: 0,
        generation: Generation::MIN,
        root: None,
        unlinked: false,
    }; 4];
    let hosting = match &record.hosts {
        // A whole record says whole what its node hosts: the log keeps
        // a value and no hosting. Where the layer keeps none of a node
        // that has a cell, the cell says it.
        Hosts::Cell => {
            let known = record.cell.and_then(|at| (commit.cell)(identity, at));
            match known.as_deref() {
                None | Some([]) => LogHosting::Nothing,
                Some(known) if known.len() > hosted.len() => {
                    return Err(not_stated("a node that hosts more than four Merks"));
                }
                Some(known) => {
                    hosted[..known.len()].copy_from_slice(known);
                    for merk in &mut hosted[..known.len()] {
                        merk.root = placed(commit, merk.root);
                        merk.tree_type = (commit.kind)(merk.generation, merk.tree_type);
                        merk.unlinked &= !otherwise(Said::MerkMark);
                    }
                    known
                        .iter()
                        .for_each(|merk| (commit.named)(merk.generation));
                    let merks = LogMerks::new(&hosted[..known.len()]);
                    LogHosting::Merks(merks.ok_or_else(|| not_stated("a node that hosts no Merk"))?)
                }
            }
        }
        Hosts::These(merks) if merks.is_empty() => LogHosting::Nothing,
        Hosts::These(merks) => {
            if merks.len() > hosted.len() {
                return Err(not_stated("a node that hosts more than four Merks"));
            }
            for (at, merk) in merks.iter().enumerate() {
                // The record of a node names a Merk only at a place
                // that its element has. One case is let through and
                // counted: an element that is no tree, and the place
                // 0, where a subtree was entered under what is no
                // tree. The frozen form has no such record: there the
                // host says that something hangs under it and counts
                // no Merk, and the Merk stands by its entry among the
                // namespaces. A debug build fails every other place
                // that an element has not.
                match (commit.places)(&record.value) {
                    Some(0) if at == 0 => (commit.under_no_tree)(),
                    Some(places) => debug_assert!(
                        at < places,
                        "the record of the node {:?} names the Merk {:?} at the place {at}, and \
                         its element has {places}",
                        record.key.as_slice(),
                        merk.generation
                    ),
                    None => {}
                }
                let tree_type = merk.tree_type.as_ref();
                let tree_type = tree_type.and_then(|bytes| bytes.first().copied());
                hosted[at] = LogMerk {
                    tree_type: (commit.kind)(merk.generation, tree_type.unwrap_or(0)),
                    generation: merk.generation,
                    root: placed(commit, (commit.rooted)(merk)),
                    unlinked: (commit.marked)(merk.generation) && !otherwise(Said::MerkMark),
                };
                (commit.named)(merk.generation);
                (commit.hosts)(told, merk);
            }
            let merks = LogMerks::new(&hosted[..merks.len()]);
            LogHosting::Merks(merks.ok_or_else(|| not_stated("a node that hosts no Merk"))?)
        }
    };
    let value = match (changed.has(Changed::VALUE), &record.value) {
        (true, Value::Bytes(bytes)) => LogValue::whole(bytes),
        (true, Value::Cell) => return Err(not_stated("a value that was stated and is not held")),
        (false, _) => LogValue::Kept {
            len: record.value_len,
            kind: ValueKind([0; KIND_LEN]),
        },
    };
    let stated = LogRecord {
        identity,
        hint: record.cell,
        key: &record.key,
        left: stated_link(&record.left)?,
        right: stated_link(&record.right)?,
        feature: &record.feature,
        value_hash: Some(&record.value_hash),
        hosting,
        value,
    };
    group.record(&stated).map_err(refused)
}

/// A drop record as a test reads it: the generation, the prefix,
/// whether it names the data column, and its mark of a Merk that may
/// hold a record which no node links.
#[cfg(test)]
pub(super) type Drop = (u64, [u8; 32], bool, bool);

/// The drop records of the group `bytes` of the commit `version`.
#[cfg(test)]
pub(super) fn drops(bytes: &[u8], version: u64) -> Result<Vec<Drop>, String> {
    let fault = |error: Error| format!("the bytes are no group of the log: {error}");
    let after = version.checked_sub(1).and_then(CommitVersion::new);
    let start = LogStart {
        base: 0,
        after: after.ok_or("a group of no commit")?,
    };
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let mut file = Vec::new();
    write_file_start(&header, &start, &mut file).map_err(fault)?;
    file.extend_from_slice(bytes);
    let (_, _, mut groups) = scan(&file).map_err(fault)?;
    let (_, group) = groups.next().ok_or("the commit left no group")?;
    let mut drops = Vec::new();
    for entry in group.entries() {
        if let Stated::Dropped(record) = entry {
            drops.push((
                record.generation.get(),
                *record.prefix,
                record.columns.has(RowColumn::Data),
                record.unlinked,
            ));
        }
    }
    Ok(drops)
}

/// What a group names, for whoever holds the group of a commit to the
/// rules that the maker of the new store has for a group
/// (`docs/lignindb/v2-maker.md`), as far as this writer states one. No
/// API: a test reads it.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupNamed {
    /// The Merks that the whole record of a host names: the generation,
    /// whether a root is named, and the mark.
    pub hosted: Vec<(u64, bool, bool)>,
    /// The Merks that an entry of their own states: the generation and
    /// whether a root is named.
    pub rooted: Vec<(u64, bool)>,
    /// The generations of the Merks that a drop record states.
    pub dropped: Vec<u64>,
    /// How many nodes are stated whole, in part and as removed.
    pub nodes: [usize; 3],
    /// How many flat rows are put and removed.
    pub rows: [usize; 2],
}

/// Reads the group `bytes` of the commit that published `version`, and
/// holds it to what a group of the log has to keep whoever makes pages
/// of it: every node behind the name of its Merk (G5) and stated once,
/// every flat row stated once (G6), no row with a value that is not a
/// record of a subtree (G7), and each Merk named once, by one record
/// that hosts it or by one entry of its own. The order of the entries
/// and of the rows is the maker's to make of the maps it is given, and
/// the entry of the root Merk in every group (G8) is not stated here:
/// this writer states the entry of a Merk that nothing hosts where the
/// commit entered it, moved its root or marked it.
pub(super) fn named(bytes: &[u8], version: u64) -> Result<GroupNamed, String> {
    let fault = |error: Error| format!("the bytes are no group of the log: {error}");
    let after = version.checked_sub(1).and_then(CommitVersion::new);
    let start = LogStart {
        base: 0,
        after: after.ok_or("a group of no commit")?,
    };
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let mut file = Vec::new();
    write_file_start(&header, &start, &mut file).map_err(fault)?;
    file.extend_from_slice(bytes);
    let (_, _, mut groups) = scan(&file).map_err(fault)?;
    let (_, group) = groups.next().ok_or("the commit left no group")?;
    if groups.next().is_some() || groups.failure().is_some() {
        return Err(format!("more than one group: {:?}", groups.failure()));
    }
    if group.version().get() != version {
        return Err(format!(
            "the group of the version {}",
            group.version().get()
        ));
    }
    let mut out = GroupNamed::default();
    let (mut nodes, mut rows) = (BTreeSet::new(), BTreeSet::new());
    let mut in_merk = false;
    for entry in group.entries() {
        let node = match entry {
            Stated::Counter(_) => continue,
            Stated::Merk(_) => {
                in_merk = true;
                continue;
            }
            Stated::Record(record) => {
                if let LogHosting::Merks(merks) = record.hosting {
                    for merk in merks.iter() {
                        let named = (merk.generation.get(), merk.root.is_some(), merk.unlinked);
                        out.hosted.push(named);
                    }
                }
                out.nodes[0] += 1;
                record.identity
            }
            Stated::Change(change) => {
                out.nodes[1] += 1;
                change.identity
            }
            Stated::Removed { identity, .. } => {
                out.nodes[2] += 1;
                identity
            }
            Stated::FlatPut { key, .. } => {
                if !matches!(Row::of(key), Ok(Row::Record { .. })) {
                    return Err(format!(
                        "the flat row {key:02x?} has a value and is no record of a subtree"
                    ));
                }
                if !rows.insert(key) {
                    return Err(format!("the flat row {key:02x?} is stated twice"));
                }
                out.rows[0] += 1;
                continue;
            }
            Stated::FlatRemove(key) => {
                if !rows.insert(key) {
                    return Err(format!("the flat row {key:02x?} is stated twice"));
                }
                out.rows[1] += 1;
                continue;
            }
            Stated::Namespace(entry) => {
                let root = entry.unhosted.and_then(|unhosted| unhosted.root);
                out.rooted.push((entry.generation.get(), root.is_some()));
                continue;
            }
            Stated::Dropped(record) => {
                out.dropped.push(record.generation.get());
                continue;
            }
            other => {
                return Err(format!(
                    "an entry that this writer states none of: {other:?}"
                ))
            }
        };
        if !in_merk {
            return Err(format!("the node {node:?} is stated before any Merk"));
        }
        if !nodes.insert(node) {
            return Err(format!("the node {node:?} is stated twice"));
        }
    }
    let mut once = BTreeSet::new();
    let hosted = out.hosted.iter().map(|merk| merk.0);
    for generation in hosted.chain(out.rooted.iter().map(|merk| merk.0)) {
        if !once.insert(generation) {
            return Err(format!(
                "the Merk of the generation {generation} is named twice"
            ));
        }
    }
    Ok(out)
}

/// The roots that the whole records of the group `bytes` state of the
/// Merks that their nodes host, in the order of the group: of the
/// commit that published `version`. No API: a test reads it.
pub(super) fn roots(bytes: &[u8], version: u64) -> Result<Vec<Identity>, String> {
    let fault = |error: Error| format!("the bytes are no group of the log: {error}");
    let after = version.checked_sub(1).and_then(CommitVersion::new);
    let start = LogStart {
        base: 0,
        after: after.ok_or("a group of no commit")?,
    };
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let mut file = Vec::new();
    write_file_start(&header, &start, &mut file).map_err(fault)?;
    file.extend_from_slice(bytes);
    let (_, _, mut groups) = scan(&file).map_err(fault)?;
    let (_, group) = groups.next().ok_or("the commit left no group")?;
    let mut roots = Vec::new();
    for entry in group.entries() {
        if let Stated::Record(record) = entry
            && let LogHosting::Merks(merks) = record.hosting
        {
            roots.extend(merks.iter().filter_map(|merk| Some(merk.root?.0)));
        }
    }
    Ok(roots)
}

/// The link, where the transaction changed what `named` says of it.
fn of_side(link: Option<&Link>, named: bool) -> Option<&Link> {
    link.filter(|_| named)
}

/// A link as a whole record states it.
fn stated_link(link: &Option<Link>) -> Result<Option<LogLink<'_>>, WriterError> {
    let Some(link) = link else {
        return Ok(None);
    };
    // A link that names its child by the key alone is of a transaction
    // that a commit has met, which does not commit.
    let child = link.child;
    let child = child.ok_or_else(|| not_stated("a link to a key that has no node"))?;
    Ok(Some(LogLink {
        child,
        hint: link.hint,
        key: &link.key,
        hash: &link.side.hash,
        heights: heights(link),
        aggregate: &link.side.aggregate,
    }))
}

fn heights(link: &Link) -> Heights {
    Heights {
        left: link.side.heights.0,
        right: link.side.heights.1,
    }
}
