//! The commits that an open read from the log, as the entries of a
//! layer over the pages that the open found.
//!
//! A group states a node by its whole record, by what a commit changed
//! of it, or as gone, each with the place of the node's record in the
//! pages where it has one (`group`). Here each becomes what a commit
//! lays into the layer: a whole record as it is stated; a change over
//! the newest entry of the node that an older group left, and over the
//! record of its page where none did, which is read by the place that
//! the change names; a removal with the key and the place it names. A
//! value that a record keeps is the one of the older entry, or the
//! cell's.
//!
//! What a record hosts is as the group states it: each Merk by its
//! generation, with the tree type where the group names one. The
//! prefix that a Merk stands under is in no group, and the root of a
//! Merk is read from the groups by whoever reads them for the maker
//! (`lignin_tree::layer::Stated::read`). So the entries are for the
//! hand-over, which goes by identity and generation, and for no reader
//! that finds a Merk by its prefix: a session hands them over before it
//! is read ([`Session::recover`](super::Session::recover)).
//!
//! # A group that is not taken
//!
//! Whoever opens a store has its log and its pages, and nothing of the
//! session that wrote them. So a session whose commits go to a log
//! refuses a commit whose group does not say all of it in the form
//! that the pages of a store keep
//! ([`Unlogged`](super::Unlogged)), and no such group comes into a
//! log. Should one be met all the same, the replay refuses it by name,
//! and nothing is laid:
//!
//! - a group that states a node of a Merk which no element hosts and
//!   which is not the base Merk, the entry of one with a root, or the
//!   removal of such an entry. The entry of a namespace that no
//!   element hosts, with no root, is taken, with the flat records
//!   under it;
//! - a group with the drop record of a clear, which names the data
//!   column alone: the flat records that stay are not stated;
//! - a group whose record names a Merk under an element that is no
//!   tree;
//! - a group that brings a Merk from under one node under another
//!   which has another key or lies in another Merk: a move, whose rows
//!   are not stated. What a node hosted before is what an older group
//!   of the log states of it, and what its cell hosts otherwise.
//!
//! A group that states the root of a Merk where no record of its host
//! can name it is refused where the groups are sealed over the pages,
//! and one that names a Merk of which nothing says a host where they
//! are folded ([`Session::hand_over`](super::Session::hand_over)).
//!
//! Two groups in part are none that the replay tells from a whole
//! group. One states a host by its change alone where the root of a
//! Merk under it moved: the page of the host names the root before,
//! and the open fails where its pages are laid out, since the group
//! removed that root or since it reaches the stated nodes no more.
//! That holds in the shapes that the tests make, and is a reading of
//! the lay-out and no proof.
//! The other is of a commit that left a record which no node links,
//! and does not state that record: **an open takes it for a whole
//! group**, and the record is in no Merk and in no flat row
//! afterwards. The commit appends neither. A build with debug
//! assertions tries each commit that is not handed over as an open
//! would take it, and holds the open to what the hand-over makes
//! ([`DiskPages::would_recover`](super::DiskPages::would_recover)).

use std::{collections::HashMap, sync::Arc};

use lignin_format::{
    ids::CommitVersion,
    v2::{
        file::{FileHeader, FileKind},
        log::{
            scan, write_file_start, Change, Entry as Logged, LogHosting, LogLink, LogRecord,
            LogStart, LogValue, MerkEntry,
        },
        rows::{Column as RowColumn, Columns, Row},
    },
};
use lignin_tree::layer::{
    Brought, Changed, Counter, Entry, Generation, Handle, HostedMerk, Hosts, Identity, Key, Link,
    Part, Record, Side, Small, Spare, Value,
};

use super::Base;
use crate::txn::Subtree;

/// What a replay is told of the store beside its pages.
pub(super) struct Beside<'a> {
    /// The prefix of the base Merk, where the session has one: the one
    /// Merk that no element hosts and that a group may name.
    pub(super) base: Option<Subtree>,
    /// How many places for a Merk the element of a node has whose
    /// record states this value, or `None` where nothing says it
    /// (`Session::places_of`).
    pub(super) places: &'a dyn Fn(&Value) -> Option<usize>,
}

/// What an entry of a group says that its node hosts: a whole record,
/// or a removal, which hosts nothing.
struct Hosting {
    node: Identity,
    place: Option<lignin_tree::layer::Place>,
    merk: Generation,
    key: Vec<u8>,
    now: Vec<Generation>,
}

/// The group of the commit `version` is none that the replay takes.
fn not_taken(version: u64, why: &str) -> String {
    format!("the group of the commit {version} is none that a store on a file takes: {why}")
}

/// Refuses a move among `hosting`, the entries of one group: a Merk
/// that a whole record names and that its node did not host, where
/// another node of the group hosted it and names it no more, under
/// another key or in another Merk. `hosted_by` is what the older
/// groups state, and is brought up to this group.
fn no_move<B: Base + ?Sized>(
    pages: &B,
    version: u64,
    hosting: Vec<Hosting>,
    hosted_by: &mut HashMap<Identity, Vec<Generation>>,
    read: &mut u64,
) -> Result<(), String> {
    let mut asked: HashMap<Identity, Vec<Generation>> = HashMap::new();
    let mut before = |entry: &Hosting, read: &mut u64| -> Result<Vec<Generation>, String> {
        if let Some(known) = hosted_by
            .get(&entry.node)
            .or_else(|| asked.get(&entry.node))
        {
            return Ok(known.clone());
        }
        let cell = match entry.place {
            Some(place) => {
                *read += 1;
                pages.hosts_at(Handle {
                    identity: entry.node,
                    place: Some(place),
                })?
            }
            None => None,
        };
        let cell = cell.unwrap_or_default();
        asked.insert(entry.node, cell.clone());
        Ok(cell)
    };
    for taker in hosting.iter().filter(|entry| !entry.now.is_empty()) {
        let had = before(taker, read)?;
        for merk in taker.now.iter().filter(|merk| !had.contains(merk)) {
            for other in &hosting {
                let same_place = other.merk == taker.merk && other.key == taker.key;
                if other.node == taker.node || same_place || other.now.contains(merk) {
                    continue;
                }
                if before(other, read)?.contains(merk) {
                    return Err(not_taken(
                        version,
                        &format!(
                            "it brings the Merk {merk:?} from under the node {} under the node \
                             {}, and states no row of that move",
                            other.node, taker.node
                        ),
                    ));
                }
            }
        }
    }
    for entry in hosting {
        hosted_by.insert(entry.node, entry.now);
    }
    Ok(())
}

/// What the groups of an open say, as a part of the layer.
#[derive(Debug)]
pub(super) struct Replayed {
    pub(super) part: Part,
    /// The version of the last group.
    pub(super) last: u64,
    /// The identity counter of the last group.
    pub(super) counter: Counter,
    /// How many groups there were.
    pub(super) groups: u64,
    /// How many records of the pages were read: one for each change of
    /// a node that no older group states, one for each record that
    /// keeps the value of its cell, one for each removal that names a
    /// place, and one for each node that was asked what it hosted
    /// before its group.
    pub(super) read: u64,
}

fn link(stated: &LogLink<'_>) -> Link {
    Link {
        child: Some(stated.child),
        hint: stated.hint,
        key: Key::new(stated.key),
        side: Side {
            hash: *stated.hash,
            heights: (stated.heights.left, stated.heights.right),
            aggregate: Small::new(stated.aggregate),
        },
    }
}

/// The record that `stated` is, with the value `value`.
fn whole<B: Base + ?Sized>(
    pages: &B,
    stated: &LogRecord<'_>,
    value: Value,
) -> Result<Record, String> {
    let identity = stated.identity;
    let value_hash = stated.value_hash.copied();
    let value_hash = value_hash
        .ok_or_else(|| format!("the record of the node {identity} states no hash of its value"))?;
    let kv_hash = pages.kv_hash(stated.key, &value_hash);
    let kv_hash = kv_hash.ok_or("the pages make no hash of a key with the hash of its value")?;
    let hosts = match stated.hosting {
        LogHosting::Nothing => Vec::new(),
        LogHosting::Under => {
            return Err(format!(
                "the record of the node {identity} says that something hangs under an element \
                 that is no tree"
            ));
        }
        // A tree type of zero is the one that the pages have of the
        // Merk, where they have it.
        LogHosting::Merks(merks) => (merks.iter())
            .map(|merk| HostedMerk {
                subtree: [0; 32],
                generation: merk.generation,
                tree_type: (merk.tree_type != 0).then(|| Small::new(&[merk.tree_type])),
            })
            .collect(),
    };
    let changed = match value {
        Value::Bytes(_) => Changed::VALUE,
        Value::Cell => Changed::WHOLE,
    };
    Ok(Record {
        key: Key::new(stated.key),
        feature: Small::new(stated.feature),
        value_hash,
        kv_hash,
        left: stated.left.as_ref().map(link),
        right: stated.right.as_ref().map(link),
        value,
        value_len: stated.value.len(),
        cell: stated.hint,
        brought: Brought::default(),
        hosts: Hosts::these(hosts),
        changed,
        // The record of the page is not read for a whole record: what
        // Merk's record of the node is long may be another.
        other_length: stated.hint.is_some(),
        spare: Spare::default(),
    })
}

/// `record` with what `change` states of its node, and what that is of
/// the fields of a record.
fn changed<B: Base + ?Sized>(
    pages: &B,
    mut record: Record,
    change: &Change<'_>,
) -> Result<(Record, Changed), String> {
    let identity = change.identity;
    let mut fields = Changed::NOTHING;
    let no_child = || format!("a change of the node {identity} names a child that it has not");
    let sides = [
        (
            &mut record.left,
            change.left_hash,
            change.left_heights,
            change.left_aggregate,
        ),
        (
            &mut record.right,
            change.right_hash,
            change.right_heights,
            change.right_aggregate,
        ),
    ];
    let named = [
        (
            Changed::LEFT_HASH,
            Changed::LEFT_HEIGHTS,
            Changed::LEFT_AGGREGATE,
        ),
        (
            Changed::RIGHT_HASH,
            Changed::RIGHT_HEIGHTS,
            Changed::RIGHT_AGGREGATE,
        ),
    ];
    for ((side, hash, heights, aggregate), (of_hash, of_heights, of_aggregate)) in
        sides.into_iter().zip(named)
    {
        if hash.is_none() && heights.is_none() && aggregate.is_none() {
            continue;
        }
        let side = &mut side.as_mut().ok_or_else(no_child)?.side;
        if let Some(hash) = hash {
            side.hash = *hash;
            fields = fields.with(of_hash);
        }
        if let Some(heights) = heights {
            side.heights = (heights.left, heights.right);
            fields = fields.with(of_heights);
        }
        if let Some(aggregate) = aggregate {
            side.aggregate = Small::new(aggregate);
            fields = fields.with(of_aggregate);
        }
    }
    if let Some(hash) = change.value_hash {
        record.value_hash = *hash;
        let kv_hash = pages.kv_hash(&record.key, hash);
        record.kv_hash =
            kv_hash.ok_or("the pages make no hash of a key with the hash of its value")?;
        fields = fields.with(Changed::VALUE_HASH);
    }
    if let Some(feature) = change.feature {
        record.feature = Small::new(feature);
        fields = fields.with(Changed::FEATURE);
    }
    record.changed = record.changed.with(fields);
    record.other_length |= fields.bears_on_length();
    Ok((record, fields))
}

/// The record `record`, with the tree type of each Merk that it names
/// as the log stated it last: a record says the tree type of a Merk
/// or leaves it unsaid, and one that leaves it unsaid says nothing of
/// it. So a type that an older record of the log stated stands, also
/// where a later record names the Merk again: a commit states the type
/// of a Merk that it enters or that its transaction stated anew, and
/// every record behind that leaves it unsaid. Of a Merk whose type no
/// record of the log stated, the pages say it. The types that the
/// record states are noted in `kinds`.
fn typed(mut record: Record, kinds: &mut HashMap<Generation, Small>) -> Record {
    let Hosts::These(named) = &record.hosts else {
        return record;
    };
    let mut named: Vec<HostedMerk> = named.to_vec();
    let mut kept = false;
    for merk in &mut named {
        match &merk.tree_type {
            Some(kind) => {
                kinds.insert(merk.generation, kind.clone());
            }
            None => {
                if let Some(kind) = kinds.get(&merk.generation) {
                    merk.tree_type = Some(kind.clone());
                    kept = true;
                }
            }
        }
    }
    if kept {
        record.hosts = Hosts::these(named);
    }
    record
}

/// The record of the node `identity` that the pages have at `place`,
/// or `None` where the record there is of another node or there is
/// none: a place that a group names is a hint, and nothing is laid
/// over what lies there unless it is the node's. Each look is counted.
fn there<B: Base + ?Sized>(
    pages: &B,
    identity: Identity,
    place: lignin_tree::layer::Place,
    read: &mut u64,
) -> Result<Option<Record>, String> {
    *read += 1;
    pages.at(Handle {
        identity,
        place: Some(place),
    })
}

/// The groups `groups` of the commits above the commit `covered`, one
/// behind the other, as a part of the layer over `pages`.
pub(super) fn replay<B: Base + ?Sized>(
    pages: &B,
    covered: u64,
    groups: &[u8],
    beside: &Beside<'_>,
) -> Result<Replayed, String> {
    let fault = |error: lignin_format::v2::Error| format!("the groups of the log: {error}");
    let after =
        CommitVersion::new(covered).ok_or("the pages cover no commit that has a version")?;
    let header = FileHeader::new(FileKind::Log, 1).map_err(fault)?;
    let mut file = Vec::with_capacity(groups.len() + 64);
    write_file_start(&header, &LogStart { base: 0, after }, &mut file).map_err(fault)?;
    file.extend_from_slice(groups);
    let (_, _, mut scanned) = scan(&file).map_err(fault)?;
    let mut replayed = Replayed {
        part: Part::default(),
        last: covered,
        counter: Counter::NONE,
        groups: 0,
        read: 0,
    };
    // What each node hosts by the newest group that states it whole or
    // removes it.
    let mut hosted_by: HashMap<Identity, Vec<Generation>> = HashMap::new();
    // The tree type that the log stated of a Merk last, by the Merk's
    // generation.
    let mut kinds: HashMap<Generation, Small> = HashMap::new();
    let data_alone = Columns::NONE.with(RowColumn::Data);
    for (_, group) in scanned.by_ref() {
        replayed.last = group.version().get();
        replayed.counter = group.counter();
        replayed.groups += 1;
        let version = replayed.last;
        let not_taken = |why: &str| not_taken(version, why);
        let unhosted = "it states a node, a root or the drop of a Merk that no element hosts";
        let under_no_tree = |record: &Record| {
            let hosts = match &record.hosts {
                Hosts::These(merks) => !merks.is_empty(),
                Hosts::Cell => false,
            };
            hosts && (beside.places)(&record.value) == Some(0)
        };
        let no_tree = "a record of it names a Merk under an element that is no tree";
        let mut hosting: Vec<Hosting> = Vec::new();
        let mut merk: Option<Generation> = None;
        // The record whose value is still to come, with the Merk it is
        // of, and how many bytes of a row's value are still to come.
        let mut coming: Option<(Generation, Identity, Record, Vec<u8>)> = None;
        let mut of_a_row: u32 = 0;
        let lay = |part: &mut Part, merk: Generation, identity: Identity, record: Record| {
            part.note(merk, &record.key, Some(identity));
            part.put(identity, Entry::Record(Arc::new(record)));
        };
        for entry in group.entries() {
            let no_merk = || "an entry of a node comes before the Merk it is of".to_owned();
            if !matches!(entry, Logged::ValueBytes(_)) && (coming.is_some() || of_a_row > 0) {
                return Err("a value of the log ends before its length".to_owned());
            }
            match entry {
                Logged::Counter(_) | Logged::Adopted(_) => {}
                Logged::Merk(MerkEntry::Unhosted(..)) => return Err(not_taken(unhosted)),
                Logged::Merk(named) => merk = Some(named.generation()),
                Logged::Record(stated) => {
                    let merk = merk.ok_or_else(no_merk)?;
                    let identity = stated.identity;
                    if let LogHosting::Merks(merks) = stated.hosting {
                        hosting.push(Hosting {
                            node: identity,
                            place: stated.hint,
                            merk,
                            key: stated.key.to_vec(),
                            now: merks.iter().map(|merk| merk.generation).collect(),
                        });
                    } else {
                        hosting.push(Hosting {
                            node: identity,
                            place: stated.hint,
                            merk,
                            key: stated.key.to_vec(),
                            now: Vec::new(),
                        });
                    }
                    let (value, rest) = match stated.value {
                        LogValue::Stated { len, here } if here.len() == len as usize => {
                            (Value::Bytes(Arc::from(here)), None)
                        }
                        LogValue::Stated { here, .. } => {
                            (Value::Bytes(Arc::from(&[][..])), Some(here.to_vec()))
                        }
                        // The value of the older entry, where an older
                        // group states one, and the cell's otherwise.
                        LogValue::Kept { .. } => match replayed.part.get(identity) {
                            Some(Entry::Record(older) | Entry::Hashes(older)) => {
                                (older.value.clone(), None)
                            }
                            Some(Entry::Removed(_)) => {
                                return Err(format!(
                                    "the record of the node {identity} keeps the value of a node \
                                     that an older group removed"
                                ));
                            }
                            None => (Value::Cell, None),
                        },
                    };
                    // A value that is kept is the one of the record
                    // at the place that is named, where that record is
                    // the node's.
                    if matches!(value, Value::Cell) {
                        let place = stated.hint.ok_or_else(|| {
                            format!(
                                "the record of the node {identity} keeps a value, and names no \
                                 place of a record that has one"
                            )
                        })?;
                        there(pages, identity, place, &mut replayed.read)?.ok_or_else(|| {
                            format!(
                                "the pages hold no node {identity} at the place that its record \
                                 names for the value it keeps"
                            )
                        })?;
                    }
                    let record = typed(whole(pages, &stated, value)?, &mut kinds);
                    match rest {
                        Some(so_far) => coming = Some((merk, identity, record, so_far)),
                        None if under_no_tree(&record) => return Err(not_taken(no_tree)),
                        None => lay(&mut replayed.part, merk, identity, record),
                    }
                }
                Logged::Change(change) => {
                    merk.ok_or_else(no_merk)?;
                    let identity = change.identity;
                    let (older, hashes) = match replayed.part.get(identity) {
                        Some(Entry::Record(older)) => (Record::clone(older), false),
                        Some(Entry::Hashes(older)) => (Record::clone(older), true),
                        Some(Entry::Removed(_)) => {
                            return Err(format!(
                                "a change of the node {identity}, which an older group removed"
                            ));
                        }
                        None => {
                            let place = change.hint.ok_or_else(|| {
                                format!(
                                    "a change of the node {identity}, which no older group \
                                     states, names no place"
                                )
                            })?;
                            let read = there(pages, identity, place, &mut replayed.read)?;
                            let read = read.ok_or_else(|| {
                                format!(
                                    "the pages hold no node {identity} at the place that its \
                                     change names"
                                )
                            })?;
                            (read, true)
                        }
                    };
                    let (record, fields) = changed(pages, older, &change)?;
                    let entry = match hashes && fields.is_hashes_alone() {
                        true => Entry::Hashes(Arc::new(record)),
                        false => Entry::Record(Arc::new(record)),
                    };
                    replayed.part.put(identity, entry);
                }
                Logged::Removed {
                    identity,
                    hint,
                    key,
                } => {
                    let merk = merk.ok_or_else(no_merk)?;
                    hosting.push(Hosting {
                        node: identity,
                        place: hint,
                        merk,
                        key: key.to_vec(),
                        now: Vec::new(),
                    });
                    // The record that goes is the one at the place that
                    // is named, where that record is the node's.
                    if let Some(place) = hint {
                        there(pages, identity, place, &mut replayed.read)?.ok_or_else(|| {
                            format!(
                                "the pages hold no node {identity} at the place that its removal \
                                 names"
                            )
                        })?;
                    }
                    replayed.part.note(merk, key, None);
                    let gone = Entry::Removed(Arc::new((Key::new(key), hint)));
                    replayed.part.put(identity, gone);
                }
                Logged::ValueBytes(bytes) => match coming.take() {
                    Some((merk, identity, mut record, mut so_far)) => {
                        so_far.extend_from_slice(bytes);
                        match so_far.len().cmp(&(record.value_len as usize)) {
                            std::cmp::Ordering::Less => {
                                coming = Some((merk, identity, record, so_far));
                            }
                            std::cmp::Ordering::Equal => {
                                record.value = Value::Bytes(Arc::from(so_far));
                                if under_no_tree(&record) {
                                    return Err(not_taken(no_tree));
                                }
                                lay(&mut replayed.part, merk, identity, record);
                            }
                            std::cmp::Ordering::Greater => {
                                return Err("a value of the log goes on behind its length".into());
                            }
                        }
                    }
                    None => {
                        let here = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                        of_a_row = of_a_row
                            .checked_sub(here)
                            .ok_or("bytes of a value that no entry of the log began")?;
                    }
                },
                Logged::FlatPut { value, .. } => of_a_row = value.missing(),
                Logged::FlatRemove(key) => {
                    if matches!(Row::of(key), Ok(Row::Namespace { .. })) {
                        return Err(not_taken(unhosted));
                    }
                }
                Logged::Namespace(entry) => {
                    let based = beside
                        .base
                        .is_some_and(|base| base.as_bytes() == entry.prefix);
                    let rooted = entry
                        .unhosted
                        .is_some_and(|unhosted| unhosted.root.is_some());
                    if !based && rooted {
                        return Err(not_taken(unhosted));
                    }
                }
                Logged::Dropped(record) => {
                    if Some(record.columns) == data_alone {
                        return Err(not_taken(
                            "it clears a subtree, and states no flat record that stays",
                        ));
                    }
                }
            }
        }
        if coming.is_some() || of_a_row > 0 {
            return Err("a value of the log ends before its length".to_owned());
        }
        no_move(pages, version, hosting, &mut hosted_by, &mut replayed.read)?;
    }
    if let Some(failure) = scanned.failure() {
        return Err(format!("the groups of the log end badly: {failure:?}"));
    }
    Ok(replayed)
}
