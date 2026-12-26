//! The group of a commit: what the commit changed, as the entries of the
//! log of the new store state it (`docs/lignindb/v2-log.md`).
//!
//! **No group is kept.** This writer keeps nothing: a group is encoded so
//! that a commit does the work of one, and the bytes of the newest lie in
//! the session until the next commit. Nothing reads them but a test and
//! whoever counts them.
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
//! A Merk that an element hosts has no entry of its own: the record of
//! its host states it. Nothing is stated of what was entered below a
//! dropped Merk, which is reached from the drop record.
//!
//! **A commit with a move or a clear is stated in part.** A move writes
//! the entries and the flat records of what it moves under their new
//! prefixes, and a clear the flat records that stay under the new
//! generation. Neither is stated here, and the session says of such a
//! group that it leaves rows out (`Session::group_leaves_rows_out`).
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
//! These are not as a store that is opened from its log needs them,
//! since the pages under this writer are not that store's:
//!
//! - **No hint.** A hint is a place in a page of the new store, and the
//!   cells here are in pages of another layout.
//! - **No adopted entry.** This writer only reads today's pages and
//!   never adopts a page.
//! - **The hash of a value is always stated.** Whether it follows from
//!   the value is not said where a node is written.
//! - **The kind of a kept value is two zero bytes,** and the tree type
//!   of a hosted Merk that the pages have is zero: neither is said where
//!   a node is written.
//! - **Every column is named** in an entry and in a drop record, but for
//!   the drop record of a clear, which names the data column: which
//!   columns hold records is not kept here, and a named column may hold
//!   none.

use std::{collections::BTreeMap, sync::Arc};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        log::{
            Change, GroupWriter, LogHosting, LogLink, LogMerk, LogMerks, LogRecord, LogValue,
            MerkEntry,
        },
        log::{LogNamespace, LogUnhosted},
        rows::{Column as RowColumn, Columns, Row},
        spine::{Heights, ValueKind, KIND_LEN},
        Error,
    },
};
use lignin_tree::layer::{
    page_of, Changed, Counter, Entry, Generation, HostedRoot, Hosts, Identity, Layers, Link, Part,
    Record, Value,
};

use super::{
    fault::{planted, Fault},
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
    pub(super) root: Option<Identity>,
    /// Whether it may hold a record that its tree does not reach.
    pub(super) unreached: bool,
}

/// What a commit hands over to be stated.
pub(super) struct Commit<'a> {
    /// The version that the commit publishes.
    pub(super) version: u64,
    /// The identity counter of the session.
    pub(super) counter: Counter,
    /// The nodes of the view that the commit is laid over, and the
    /// first page number that no cell under the layer has.
    pub(super) before: &'a Layers,
    pub(super) pages: u32,
    /// The entries of the transaction.
    pub(super) own: &'a Part,
    /// The nodes it holds an entry of, each with the generation of its
    /// Merk, in the order of their first writes.
    pub(super) laid: &'a [(Generation, Identity)],
    /// The Merks that stand under the prefixes it wrote nodes under,
    /// each by its generation.
    pub(super) merks: &'a [(Generation, Kind)],
    /// The flat records it put, and with `None` removed.
    pub(super) flat: &'a BTreeMap<(Unit, Box<[u8]>), Option<Arc<[u8]>>>,
    /// The generation that the flat records of each unit are kept
    /// under, or `None` for a unit under whose prefix nothing stands.
    pub(super) flat_under: &'a BTreeMap<Unit, Option<Generation>>,
    /// The Merks that nothing hosts and that the transaction entered or
    /// moved the root of.
    pub(super) unhosted: &'a [Unhosted],
    /// The committed Merks whose nodes the transaction took.
    pub(super) dropped: &'a [&'a Dropped],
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
    let mut group = GroupWriter::new(version, commit.counter, out);
    // The Merk that was named last, and where the Merk of the node
    // before was found among those that stand.
    let (mut named, mut found) = (None, 0);
    for (generation, identity) in commit.laid {
        let Some(entry) = commit.own.get(*identity) else {
            continue;
        };
        let nothing = match entry {
            Entry::Record(record) | Entry::Hashes(record) => record.changed.is_nothing(),
            // A node that the transaction made and removed again was
            // never a node of the store.
            Entry::Removed(_) => match commit.before.get(*identity) {
                Some(Entry::Removed(_)) => true,
                Some(Entry::Record(_) | Entry::Hashes(_)) => false,
                None => page_of(*identity) >= commit.pages,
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
                Kind::Unhosted(prefix) => MerkEntry::Unhosted(*generation, prefix.as_bytes()),
            };
            group.merk(merk).map_err(refused)?;
            named = Some(*generation);
        }
        match entry {
            Entry::Removed(gone) => group.removed(*identity, None, &gone.0).map_err(refused)?,
            Entry::Record(record) | Entry::Hashes(record) => node(&mut group, *identity, record)?,
        }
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
                root: merk.root.map(|root| (root, None)),
            }),
        };
        group.namespace(&entry).map_err(refused)?;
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
            unhosted: Some(LogUnhosted {
                root: merk.root.map(|root| (root, None)),
            }),
        };
        group.dropped(&record).map_err(refused)?;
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
    group.finish().map_err(refused)
}

/// States what the transaction changed of the node `identity`, whose
/// record it holds as `record`.
fn node(
    group: &mut GroupWriter<'_>,
    identity: Identity,
    record: &Record,
) -> Result<(), WriterError> {
    let changed = record.changed;
    if changed.is_nothing() {
        return Ok(());
    }
    if !changed.is_whole() {
        let mut change = Change::of(identity, None);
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
        Hosts::Cell => LogHosting::Nothing,
        Hosts::These(merks) if merks.is_empty() => LogHosting::Nothing,
        Hosts::These(merks) => {
            if merks.len() > hosted.len() {
                return Err(not_stated("a node that hosts more than four Merks"));
            }
            for (at, merk) in merks.iter().enumerate() {
                let tree_type = merk.tree_type.as_ref();
                hosted[at] = LogMerk {
                    tree_type: tree_type
                        .and_then(|bytes| bytes.first().copied())
                        .unwrap_or(0),
                    generation: merk.generation,
                    root: match &merk.root {
                        HostedRoot::Node(root) => Some((root.identity, None)),
                        HostedRoot::Empty | HostedRoot::Pages => None,
                    },
                    unlinked: merk.unreached,
                };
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
        hint: None,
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
        hint: None,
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
