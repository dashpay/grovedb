//! What shows the group of a commit right (`crate::writer::group`): it
//! is decoded, applied to the view before the commit, and the result is
//! held against the view that the commit published, for everything a
//! group states: the identity counter, each node with its links, its
//! hashes, its value and what it hosts, the Merk that each node is of,
//! and the flat records.
//!
//! A node that the group says nothing of has to be in the published view
//! as it was before, so a field that a group leaves out is found as
//! surely as one that it states wrongly.

use std::collections::{BTreeMap, BTreeSet};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{
            scan, write_file_start, Change, Entry as Stated, LogHosting, LogLink, LogRecord,
            LogStart, LogValue,
        },
        rows::{Column as RowColumn, Row},
    },
};
use lignin_tree::layer::{
    Counter, Entry, Generation, HostedRoot, Hosts, Identity, Link, Record, Value,
};

use crate::{
    txn::Column,
    writer::{session::flat_key, View},
};

/// A link, as a group and a view both say it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Side {
    child: Identity,
    key: Vec<u8>,
    hash: [u8; 32],
    heights: (u8, u8),
    aggregate: Vec<u8>,
}

/// A node, as a group and a view both say it: what its record states,
/// and nothing of where its cell is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    key: Vec<u8>,
    feature: Vec<u8>,
    value_hash: [u8; 32],
    left: Option<Side>,
    right: Option<Side>,
    /// The bytes of the value, or `None` for the value that the node's
    /// cell has.
    value: Option<Vec<u8>>,
    value_len: u32,
    /// The Merks it hosts, by position: the byte of the tree type, the
    /// generation, the root, and whether a record may be unreached.
    hosts: Vec<(u8, Generation, Option<Identity>, bool)>,
}

fn side_of(link: &Link) -> Result<Side, String> {
    Ok(Side {
        child: (link.child).ok_or("a committed link names its child by the key alone")?,
        key: link.key.to_vec(),
        hash: link.side.hash,
        heights: link.side.heights,
        aggregate: link.side.aggregate.to_vec(),
    })
}

fn node_of(record: &Record) -> Result<Node, String> {
    let hosts = match &record.hosts {
        Hosts::Cell => Vec::new(),
        Hosts::These(hosted) => (hosted.iter())
            .map(|merk| {
                let tree_type = merk.tree_type.as_ref();
                let root = match &merk.root {
                    HostedRoot::Node(root) => Some(root.identity),
                    HostedRoot::Empty | HostedRoot::Pages => None,
                };
                (
                    tree_type
                        .and_then(|bytes| bytes.first().copied())
                        .unwrap_or(0),
                    merk.generation,
                    root,
                    merk.unreached,
                )
            })
            .collect(),
    };
    Ok(Node {
        key: record.key.to_vec(),
        feature: record.feature.to_vec(),
        value_hash: record.value_hash,
        left: record.left.as_ref().map(side_of).transpose()?,
        right: record.right.as_ref().map(side_of).transpose()?,
        value: match &record.value {
            Value::Cell => None,
            Value::Bytes(bytes) => Some(bytes.to_vec()),
        },
        value_len: record.value_len,
        hosts,
    })
}

fn side_stated(link: &LogLink<'_>) -> Side {
    Side {
        child: link.child,
        key: link.key.to_vec(),
        hash: *link.hash,
        heights: (link.heights.left, link.heights.right),
        aggregate: link.aggregate.to_vec(),
    }
}

/// What a group states of one node.
enum Of<'a> {
    Whole(LogRecord<'a>),
    Change(Change<'a>),
    Removed(&'a [u8]),
}

/// The node `identity` as `view` has it over the pages: `None` where
/// neither has a node.
fn in_view(
    view: &View,
    identity: Identity,
    page: &dyn Fn(Identity) -> Option<Record>,
) -> Result<Option<Node>, String> {
    match view.nodes.get(identity) {
        Some(Entry::Record(record) | Entry::Hashes(record)) => node_of(record).map(Some),
        Some(Entry::Removed(_)) => Ok(None),
        None => page(identity).as_ref().map(node_of).transpose(),
    }
}

/// The node as `was` with what the group states of it.
fn applied(was: Option<Node>, stated: Option<&Of<'_>>) -> Result<Option<Node>, String> {
    let Some(stated) = stated else {
        return Ok(was);
    };
    match stated {
        Of::Removed(key) => match was {
            Some(was) if was.key == *key => Ok(None),
            was => Err(format!("a node is removed under {key:?} that was {was:?}")),
        },
        Of::Whole(record) => {
            let value = match record.value {
                LogValue::Stated { len, here } if here.len() as u64 == u64::from(len) => {
                    Some(here.to_vec())
                }
                LogValue::Stated { .. } => return Err("a value that goes on".to_owned()),
                LogValue::Kept { len, .. } => match &was {
                    Some(was) if was.value_len == len => was.value.clone(),
                    was => return Err(format!("a value of {len} bytes is kept of {was:?}")),
                },
            };
            let hosts = match record.hosting {
                LogHosting::Nothing => Vec::new(),
                LogHosting::Under => return Err("a node that something hangs under".to_owned()),
                LogHosting::Merks(merks) => (merks.iter())
                    .map(|merk| {
                        let root = merk.root.map(|(root, _)| root);
                        (merk.tree_type, merk.generation, root, merk.unlinked)
                    })
                    .collect(),
            };
            Ok(Some(Node {
                key: record.key.to_vec(),
                feature: record.feature.to_vec(),
                value_hash: *(record.value_hash).ok_or("a record with no hash of its value")?,
                left: record.left.as_ref().map(side_stated),
                right: record.right.as_ref().map(side_stated),
                value,
                value_len: record.value.len(),
                hosts,
            }))
        }
        Of::Change(change) => {
            let mut node = was.ok_or("a change of a node that was not there")?;
            let no_link = || "a change names a link that the node has not".to_owned();
            if let Some(hash) = change.left_hash {
                node.left.as_mut().ok_or_else(no_link)?.hash = *hash;
            }
            if let Some(hash) = change.right_hash {
                node.right.as_mut().ok_or_else(no_link)?.hash = *hash;
            }
            if let Some(hash) = change.value_hash {
                node.value_hash = *hash;
            }
            if let Some(heights) = change.left_heights {
                node.left.as_mut().ok_or_else(no_link)?.heights = (heights.left, heights.right);
            }
            if let Some(heights) = change.right_heights {
                node.right.as_mut().ok_or_else(no_link)?.heights = (heights.left, heights.right);
            }
            if let Some(aggregate) = change.left_aggregate {
                node.left.as_mut().ok_or_else(no_link)?.aggregate = aggregate.to_vec();
            }
            if let Some(aggregate) = change.right_aggregate {
                node.right.as_mut().ok_or_else(no_link)?.aggregate = aggregate.to_vec();
            }
            if let Some(feature) = change.feature {
                node.feature = feature.to_vec();
            }
            Ok(Some(node))
        }
    }
}

/// Holds the group `bytes` of the commit that made the view `after` of
/// the view `before`: decoded and applied to `before`, it gives `after`.
/// `counter` is the identity counter of the session, and `page` reads
/// the record of a node from the pages under the layer.
pub(super) fn holds(
    before: &View,
    after: &View,
    bytes: &[u8],
    counter: Counter,
    page: &dyn Fn(Identity) -> Option<Record>,
) -> Result<(), String> {
    let fault = |error| format!("the group is no group of the log: {error}");
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let start = LogStart {
        base: 0,
        after: CommitVersion::new(before.version).ok_or("no version")?,
    };
    let mut file = Vec::new();
    write_file_start(&header, &start, &mut file).map_err(fault)?;
    file.extend_from_slice(bytes);
    let (_, _, mut groups) = scan(&file).map_err(fault)?;
    let (_, group) = groups.next().ok_or("the commit left no group")?;
    if groups.next().is_some() || groups.failure().is_some() {
        return Err(format!("more than one group: {:?}", groups.failure()));
    }
    if group.version().get() != after.version {
        return Err(format!(
            "the group of the version {}",
            group.version().get()
        ));
    }
    if group.counter() != counter {
        return Err(format!(
            "the group counts {:?}, not {counter:?}",
            group.counter()
        ));
    }
    let mut nodes: BTreeMap<Identity, (Generation, Of<'_>)> = BTreeMap::new();
    let mut flat: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
    let mut merk = None;
    for entry in group.entries() {
        let of = match entry {
            Stated::Counter(_) => continue,
            Stated::Merk(named) => {
                merk = Some(named.generation());
                continue;
            }
            Stated::Record(record) => (record.identity, Of::Whole(record)),
            Stated::Change(change) => (change.identity, Of::Change(change)),
            Stated::Removed { identity, key, .. } => (identity, Of::Removed(key)),
            Stated::FlatPut { key, value } => {
                let LogValue::Stated { len, here } = value else {
                    return Err("a flat record with a kept value".to_owned());
                };
                if here.len() as u64 != u64::from(len) {
                    return Err("a flat value that goes on".to_owned());
                }
                if flat.insert(key.to_vec(), Some(here.to_vec())).is_some() {
                    return Err(format!("the flat row {key:?} is stated twice"));
                }
                continue;
            }
            Stated::FlatRemove(key) => {
                if flat.insert(key.to_vec(), None).is_some() {
                    return Err(format!("the flat row {key:?} is stated twice"));
                }
                continue;
            }
            other => {
                return Err(format!(
                    "an entry that this writer states none of: {other:?}"
                ))
            }
        };
        let merk = merk.ok_or("a node before any Merk")?;
        let identity = of.0;
        if nodes.insert(identity, (merk, of.1)).is_some() {
            return Err(format!("the node {identity:?} is stated twice"));
        }
        if counter.last().is_none_or(|last| identity > last) {
            return Err(format!(
                "the node {identity:?} is above the counter {counter:?}"
            ));
        }
    }
    // Every node that the newest group of the published view holds, and
    // every node that the group states.
    let mut asked: BTreeSet<Identity> = nodes.keys().copied().collect();
    if let Some(newest) = after.nodes.groups().first() {
        newest.each(&mut |identity| {
            asked.insert(identity);
        });
    }
    for identity in asked {
        let stated = nodes.get(&identity);
        let was = in_view(before, identity, page)?;
        let wanted = applied(was, stated.map(|(_, of)| of))
            .map_err(|error| format!("the node {identity:?}: {error}"))?;
        let now = in_view(after, identity, page)?;
        if wanted != now {
            return Err(format!(
                "the node {identity:?}: the view before with the group has {wanted:?}, and the \
                 published view has {now:?}"
            ));
        }
        // The Merk that the node is stated under is the one whose
        // changed nodes the view notes its key among.
        let Some((merk, of)) = stated else {
            continue;
        };
        let key = match of {
            Of::Removed(key) => key.to_vec(),
            Of::Whole(_) | Of::Change(_) => match &now {
                Some(now) => now.key.clone(),
                None => continue,
            },
        };
        let noted = after.nodes.noted(*merk, &key);
        let fits = match of {
            Of::Removed(_) => noted != Some(Some(identity)),
            Of::Whole(_) | Of::Change(_) => noted.is_none_or(|noted| noted == Some(identity)),
        };
        if !fits {
            return Err(format!(
                "the node {identity:?} is stated under {merk:?}, where the view notes {noted:?} \
                 under its key"
            ));
        }
    }
    // The flat records: each that is stated is in the published view as
    // stated, and each that the published view has otherwise than the
    // view before is stated.
    let mut written: BTreeSet<Vec<u8>> = BTreeSet::new();
    for (key, value) in &flat {
        let row = Row::of(key).map_err(|fault| format!("the flat row {key:?}: {fault:?}"))?;
        let Row::Record {
            column,
            generation,
            key: own,
            ..
        } = row
        else {
            return Err(format!("the flat row {key:?} is no record"));
        };
        let column = match column {
            RowColumn::Data => Column::Data,
            RowColumn::Aux => Column::Aux,
            RowColumn::Roots => Column::Roots,
            RowColumn::Meta => Column::Meta,
            other => return Err(format!("a flat record of the column {other:?}")),
        };
        let held = flat_key(column, generation, own);
        let now = after.flat.get(&held).map(|now| now.as_deref());
        if now != Some(value.as_deref()) {
            return Err(format!(
                "the flat record {key:?} is stated as {value:?}, and the published view has \
                 {now:?}"
            ));
        }
        written.insert(held);
    }
    let all = after.flat.range(std::ops::Bound::Unbounded, false);
    for (key, now) in all {
        let was = before.flat.get(key);
        if was.map(|was| was.as_deref()) != Some(now.as_deref()) && !written.contains(key) {
            return Err(format!(
                "the flat record {key:?} is {now:?} in the published view, was {was:?}, and the \
                 group does not state it"
            ));
        }
    }
    Ok(())
}
