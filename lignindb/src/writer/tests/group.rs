//! What shows the group of a commit right (`crate::writer::group`): it
//! is decoded, applied to the view before the commit, and the result is
//! held against the view that the commit published, for everything a
//! group states: the identity counter, each node with its links, its
//! hashes, its value and what it hosts, the Merk that each node is of,
//! the flat records, the entry of each Merk that nothing hosts, and the
//! drop record of each committed Merk that was taken out.
//!
//! A node that the group says nothing of has to be in the published view
//! as it was before, so a field that a group leaves out is found as
//! surely as one that it states wrongly. The same holds of the
//! subtrees: a Merk that nothing hosts and that stands otherwise than
//! before has an entry, and a name of a committed Merk that the view
//! has left has a drop record.
//!
//! The root of a Merk that a node hosts is the statement of the Merk's
//! generation in each view, so a host whose Merk's root moved has to be
//! in the group, whole, also where the transaction wrote no key of it.
//! A record whose Merk stands no more under the prefix it names holds
//! nothing of that Merk's root, and neither does a record hold the root
//! of a Merk for which no root was stated: that Merk has the root that
//! the pages have, which no view names.
//!
//! A commit with a move or a clear states no row of the move or the
//! clear, and its group says so (`Session::group_leaves_rows_out`): its
//! nodes and its flat records are held all the same, its entries and
//! drop records are not, and the caller counts it.

use std::collections::{BTreeMap, BTreeSet};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{
            scan, write_file_start, Change, Entry as Stated, LogHosting, LogLink, LogNamespace,
            LogRecord, LogStart, LogValue,
        },
        rows::{Column as RowColumn, Row},
    },
};
use lignin_tree::layer::{Counter, Entry, Generation, Hosts, Identity, Link, Record, Value};

use std::{ops::Bound, sync::Arc};

use crate::{
    txn::{Column, Subtree},
    writer::{
        session::flat_key,
        stands::{Name, Standing},
        Session, View,
    },
};

/// How a group was held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// In everything it states.
    Whole,
    /// In its nodes and its flat records: it leaves the rows of a move
    /// or of a clear out.
    InPart,
}

/// The Merk that stands under `prefix` for a reader of `view`: what a
/// commit left there, else what the pages hold, unless its name or a
/// name above it was left.
fn stood_in(view: &View, session: &Session, prefix: &[u8; 32]) -> Option<Arc<Standing>> {
    let merk = match view.subtrees.stands.get(prefix) {
        Some(left) => left.clone(),
        None => session.cached(Subtree::new(*prefix), view.epoch).flatten(),
    }?;
    let left = |name: &Name| view.subtrees.gone.get(&name.bytes()).is_some();
    (!left(&merk.name) && !merk.above.iter().any(left)).then_some(merk)
}

/// The key of the root of the Merk `merk` in `view`.
fn root_in(view: &View, merk: &Standing) -> Option<Vec<u8>> {
    let stated = (view.subtrees.roots).get(&merk.generation.get().to_be_bytes());
    let root = match stated {
        Some(stated) => stated.as_ref(),
        None => merk.root.as_ref(),
    };
    root.map(|key| key.to_vec())
}

/// Holds the root that an entry or a drop record names to the root
/// that `view` has for the Merk `merk`: the node under the key of the
/// root, or none where the view notes that key as one with no node.
fn root_held(
    view: &View,
    merk: &Standing,
    stated: &LogNamespace<'_>,
    page: &dyn Fn(Identity) -> Option<Record>,
) -> Result<(), String> {
    let named = stated
        .unhosted
        .and_then(|merk| merk.root)
        .map(|(root, _)| root);
    match (root_in(view, merk), named) {
        (None, None) => Ok(()),
        // A key that was left with no node names no root.
        (Some(key), None) if view.nodes.noted(merk.generation, &key) == Some(None) => Ok(()),
        (Some(key), Some(root)) => match in_view(view, root, page)? {
            Some(node) if node.key == key => Ok(()),
            node => Err(format!(
                "the root {root:?} is {node:?}, and the key of the root is {key:?}"
            )),
        },
        (key, named) => Err(format!(
            "the root is named as {named:?}, and its key is {key:?}"
        )),
    }
}

/// Holds the entries of namespaces and the drop records of a group to
/// the views before and after its commit.
fn subtrees_held(
    session: &Session,
    before: &View,
    after: &View,
    entries: &[LogNamespace<'_>],
    dropped: &[LogNamespace<'_>],
    removed: &[([u8; 32], Generation)],
    page: &dyn Fn(Identity) -> Option<Record>,
) -> Result<(), String> {
    let byte = |merk: &Standing| merk.tree_type.first().copied().unwrap_or(0);
    let marked = |view: &View, merk: &Standing| {
        let marks = &view.subtrees.unreached;
        marks.get(&merk.generation.get().to_be_bytes()).is_some()
    };
    // Each entry is of the Merk that stands under its prefix, which
    // nothing hosts.
    for entry in entries {
        let of = format!(
            "the entry of {:?} under {:02x?}",
            entry.generation,
            &entry.prefix[..4]
        );
        let now = stood_in(after, session, entry.prefix).ok_or(format!("{of}: nothing stands"))?;
        let same = now.generation == entry.generation
            && now.host.is_none()
            && entry.unhosted.is_some()
            && byte(&now) == entry.tree_type
            && marked(after, &now) == entry.unlinked;
        if !same {
            return Err(format!("{of}: the view has {now:?}, the group {entry:?}"));
        }
        root_held(after, &now, entry, page).map_err(|error| format!("{of}: {error}"))?;
    }
    // Each Merk that nothing hosts and that stands otherwise than
    // before, or has another root, has an entry.
    for (prefix, now) in after.subtrees.stands.range(Bound::Unbounded, false) {
        let Ok(prefix) = <&[u8; 32]>::try_from(prefix) else {
            return Err(format!("a prefix of {} bytes", prefix.len()));
        };
        let Some(now) = now.as_ref().filter(|now| now.host.is_none()) else {
            continue;
        };
        if stood_in(after, session, prefix).is_none_or(|stands| stands.generation != now.generation)
        {
            continue;
        }
        let was = stood_in(before, session, prefix);
        let as_before = was.is_some_and(|was| {
            was.generation == now.generation && root_in(before, &was) == root_in(after, now)
        });
        let stated =
            |entry: &LogNamespace<'_>| entry.prefix == prefix && entry.generation == now.generation;
        if !as_before && !entries.iter().any(stated) {
            return Err(format!(
                "the Merk {:?} under {:02x?} is hosted by nothing, stands otherwise than before, \
                 and has no entry",
                now.generation,
                &prefix[..4]
            ));
        }
    }
    // Each drop record is of the Merk that stood under its prefix
    // before, whose name the view has left since.
    let mut taken: Vec<Name> = Vec::new();
    for record in dropped {
        let of = format!(
            "the drop record of {:?} under {:02x?}",
            record.generation,
            &record.prefix[..4]
        );
        let was = stood_in(before, session, record.prefix).ok_or(format!("{of}: nothing stood"))?;
        let left = |view: &View| view.subtrees.gone.get(&was.name.bytes()).is_some();
        let same = was.generation == record.generation
            && record.unhosted.is_some()
            && byte(&was) == record.tree_type
            && marked(before, &was) == record.unlinked
            && left(after)
            && !left(before);
        if !same {
            return Err(format!(
                "{of}: the view before has {was:?}, the group {record:?}"
            ));
        }
        root_held(before, &was, record, page).map_err(|error| format!("{of}: {error}"))?;
        // The entry of a Merk that nothing hosted goes with it.
        let entry_goes = removed.contains(&(*record.prefix, record.generation));
        if entry_goes != was.host.is_none() {
            return Err(format!(
                "{of}: its entry is removed: {entry_goes}, of {was:?}"
            ));
        }
        taken.push(was.name);
    }
    if removed.len() > dropped.len() {
        return Err(format!(
            "entries are removed of Merks with no drop record: {removed:?}"
        ));
    }
    // Each name of a committed Merk that the view has left since has a
    // drop record. A Merk that its own transaction made and took out
    // again was never committed.
    let mut committed: Vec<Name> = Vec::new();
    for (_, was) in before.subtrees.stands.range(Bound::Unbounded, false) {
        committed.extend(was.as_ref().map(|was| was.name));
    }
    for (name, ()) in after.subtrees.gone.range(Bound::Unbounded, false) {
        if before.subtrees.gone.get(name).is_some() {
            continue;
        }
        let of_pages = name.first() == Name::Pages(0).bytes().first();
        let known = committed.iter().find(|known| known.bytes() == *name);
        if (of_pages || known.is_some()) && !taken.iter().any(|taken| taken.bytes() == *name) {
            return Err(format!(
                "the view left the name {name:02x?}, and no drop record states it"
            ));
        }
    }
    Ok(())
}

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

/// The node that `record` states, with the root and the mark of each
/// Merk it hosts as `view` has them: the record names a Merk by its
/// generation, the root is the statement of that generation, by the
/// node that the view notes under its key or kept of the pages, and
/// the mark is the word of that generation.
fn node_of(view: &View, record: &Record) -> Result<Node, String> {
    let hosts = match &record.hosts {
        Hosts::Cell => Vec::new(),
        Hosts::These(hosted) => (hosted.iter())
            .map(|merk| {
                let tree_type = merk.tree_type.as_ref();
                let bytes = merk.generation.get().to_be_bytes();
                let root = match view.subtrees.roots.get(&bytes) {
                    Some(Some(key)) => match view.nodes.noted(merk.generation, key) {
                        Some(noted) => noted,
                        None => (view.subtrees.page_roots.get(&bytes))
                            .filter(|(kept, ..)| kept == key)
                            .map(|(_, identity, _)| *identity),
                    },
                    Some(None) | None => None,
                };
                (
                    tree_type
                        .and_then(|bytes| bytes.first().copied())
                        .unwrap_or(0),
                    merk.generation,
                    root,
                    view.subtrees.unreached.get(&bytes).is_some(),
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

/// The Merks that the record of the node `identity` in `view` names
/// and whose root is not held through it. A Merk that does not stand
/// under the prefix it is named by was dropped, made again or moved
/// from under it: such a record names its Merk no more, whoever left
/// it so. And a Merk for which the view has no statement of a root has
/// the root that the pages have, which no view names.
fn with_no_root_held(view: &View, session: &Session, identity: Identity) -> Vec<Generation> {
    let Some(Entry::Record(record) | Entry::Hashes(record)) = view.nodes.get(identity) else {
        return Vec::new();
    };
    let Hosts::These(hosted) = &record.hosts else {
        return Vec::new();
    };
    let gone = |merk: &&lignin_tree::layer::HostedMerk| {
        let bytes = merk.generation.get().to_be_bytes();
        view.subtrees.roots.get(&bytes).is_none()
            || stood_in(view, session, &merk.subtree)
                .is_none_or(|stood| stood.generation != merk.generation)
    };
    (hosted.iter().filter(gone))
        .map(|merk| merk.generation)
        .collect()
}

/// The node with no root said of the Merks `gone`.
fn without_roots_of(node: Option<Node>, gone: &[Generation]) -> Option<Node> {
    let mut node = node?;
    for hosted in &mut node.hosts {
        if gone.contains(&hosted.1) {
            hosted.2 = None;
        }
    }
    Some(node)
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
        Some(Entry::Record(record) | Entry::Hashes(record)) => node_of(view, record).map(Some),
        Some(Entry::Removed(_)) => Ok(None),
        None => (page(identity).as_ref())
            .map(|record| node_of(view, record))
            .transpose(),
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

/// Holds the group of the newest commit of `session`, which made the
/// view `after` of the view `before`: decoded and applied to `before`,
/// it gives `after`. `page` reads the record of a node from the pages
/// under the layer.
pub(super) fn holds(
    session: &Session,
    before: &View,
    after: &View,
    page: &dyn Fn(Identity) -> Option<Record>,
) -> Result<Held, String> {
    let bytes = session.group();
    let counter: Counter = session.source.given();
    let fault = |error| format!("the group is no group of the log: {error}");
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let start = LogStart {
        base: 0,
        after: CommitVersion::new(before.version).ok_or("no version")?,
    };
    let mut file = Vec::new();
    write_file_start(&header, &start, &mut file).map_err(fault)?;
    file.extend_from_slice(&bytes);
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
    let (mut entries, mut dropped, mut removed) = (Vec::new(), Vec::new(), Vec::new());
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
                // The row of a namespace's entry goes with a dropped
                // Merk that nothing hosted.
                if let Ok(Row::Namespace { prefix, generation }) = Row::of(key) {
                    removed.push((*prefix, generation));
                    continue;
                }
                if flat.insert(key.to_vec(), None).is_some() {
                    return Err(format!("the flat row {key:?} is stated twice"));
                }
                continue;
            }
            Stated::Namespace(entry) => {
                entries.push(entry);
                continue;
            }
            Stated::Dropped(record) => {
                dropped.push(record);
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
        let gone = with_no_root_held(after, session, identity);
        let (wanted, now) = (
            without_roots_of(wanted, &gone),
            without_roots_of(now, &gone),
        );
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
    // And none that the view before had is gone from the published
    // view with no removal stated.
    for (key, _) in before.flat.range(std::ops::Bound::Unbounded, false) {
        if after.flat.get(key).is_none() && !written.contains(key) {
            return Err(format!(
                "the flat record {key:?} is no more in the published view, and the group does \
                 not state it"
            ));
        }
    }
    if session.group_leaves_rows_out() {
        return Ok(Held::InPart);
    }
    subtrees_held(session, before, after, &entries, &dropped, &removed, page)?;
    Ok(Held::Whole)
}
