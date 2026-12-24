//! What is checked of a batch before anything is changed.

use std::collections::{HashMap, HashSet};

use lignin_format::value_log::MAX_VALUE_LEN;

use lignin_tree::hash::Stale;

use super::{
    error::{BatchError, WholeFault},
    key::{Column, Subtree, Unit},
    load::{is_load, load_order},
    write::{
        Batch, Entering, Hosted, MerkWrite, NodePut, RecordWrite, RootPut, SubtreeWrite, ValuePut,
    },
};

/// The longest key of a Merk node: a cell has one byte for its length
/// (`tree-layout.md` C1).
const MAX_NODE_KEY: usize = u8::MAX as usize;

/// The most Merks a node hosts: a pointer is named by one byte.
const MAX_HOSTED: usize = u8::MAX as usize;

/// The longest tree type the subtree directory keeps.
const MAX_TREE_TYPE: usize = u8::MAX as usize;

/// Checks what can be checked of `batch` without reading a page: that it
/// writes each record key once, names each Merk once, sets no root without
/// a node and none that it deletes, writes no flat record among the nodes of
/// a Merk, holds no key or value that is too long, enters no subtree
/// twice, by either kind of enter, drops or clears none twice, and states
/// none anew twice or beside its enter, its drop or its clear. A change set
/// that says it is the whole Merk and has a node is one the bulk loader
/// can lay out ([`whole`], [`load_order`]).
///
/// Of what it states of a subtree if the subtree is entered
/// ([`if_entered`]): that it states nothing else of a subtree that it
/// drops if it is entered and writes nothing under it, and that it puts
/// nothing under a subtree that it removes under if it is entered.
///
/// Of its moves: that no prefix is named twice as one a subtree is taken
/// from, and none twice as one a subtree is brought to; that the batch
/// puts the node each move states as the host, and names the new prefix
/// among the Merks that node hosts at the stated position or not at all
/// (which of the two is asked where the batch is applied, of the cell
/// that hosts the subtree before); and that nothing else is stated of a
/// prefix a move
/// names, but the drop of a subtree that is entered where one is moved to
/// and that no move takes away. A subtree that is stated anew under such
/// a prefix is refused as that ([`BatchError::ConvertMoved`]).
///
/// `laid_out` says that the batch was given the tree types that keep
/// flat records ([`Scope::apply_by_kind`](crate::txn::Scope::apply_by_kind))
/// and is laid out on the transaction's pages. A flat record in the data
/// column of a subtree that the batch holds a change set of is not
/// refused here then: the pages say it. Every other batch is refused it
/// here, where this rule stands among the others.
///
/// That each record key is written once is held by the order of the
/// keys where they are in order ([`once_by_order`]), and by a set of
/// them otherwise. The refusal is the same either way: a batch that
/// writes a key twice does not have its keys in order, and is held to
/// the set.
pub(crate) fn check(batch: &Batch<'_>, laid_out: bool) -> Result<(), BatchError> {
    check_with(batch, laid_out, once_by_order(batch))
}

/// [`check`] with every key held to the set, whatever their order.
#[cfg(test)]
pub(crate) fn check_by_set(batch: &Batch<'_>, laid_out: bool) -> Result<(), BatchError> {
    check_with(batch, laid_out, false)
}

/// Whether the order of the keys of `batch` alone says that each record
/// key is written once: `true` only where it is so. A batch that a
/// staged batch hands over has its keys so (`crate::batch::Resolved`);
/// `false` says nothing of the batch, whose keys are then held to a set.
///
/// It is so where all of these hold:
///
/// - The change sets are of different Merks, in the order of their
///   subtrees.
/// - In each, the keys of the nodes it puts are in order, each greater
///   than the one before, and so are the keys it removes; and no key is
///   among both.
/// - The puts and removals of records, in the order they are given, are
///   in the order of their columns (meta, aux, roots, data), in a column
///   of their subtrees, and in a subtree of their keys, each greater
///   than the one before. A removal of a range writes no key.
/// - No such record is in the data column of a subtree that the batch
///   holds a change set of: its key is one of the keyspace of that
///   Merk's nodes.
pub(crate) fn once_by_order(batch: &Batch<'_>) -> bool {
    fn ascending<T: Ord>(mut all: impl Iterator<Item = T>) -> bool {
        let Some(mut last) = all.next() else {
            return true;
        };
        for next in all {
            if next <= last {
                return false;
            }
            last = next;
        }
        true
    }
    if !ascending(batch.merks.iter().map(|merk| merk.subtree)) {
        return false;
    }
    for merk in batch.merks {
        let put = || merk.nodes.iter().map(|node| node.key);
        let removed = || merk.removed.iter().copied();
        if !ascending(put()) || !ascending(removed()) {
            return false;
        }
        // Both are in order: a key of both is met where the two are
        // walked together.
        let (mut put, mut removed) = (put().peekable(), removed().peekable());
        while let (Some(one), Some(other)) = (put.peek(), removed.peek()) {
            match one.cmp(other) {
                std::cmp::Ordering::Less => drop(put.next()),
                std::cmp::Ordering::Greater => drop(removed.next()),
                std::cmp::Ordering::Equal => return false,
            }
        }
    }
    let place = |column: Column| match column {
        Column::Meta => 0u8,
        Column::Aux => 1,
        Column::Roots => 2,
        Column::Data => 3,
    };
    let among_nodes = |unit: Unit| {
        let of = |merk: &MerkWrite<'_>| merk.subtree.cmp(&unit.subtree);
        unit.column == Column::Data && batch.merks.binary_search_by(of).is_ok()
    };
    let mut last = None;
    for record in batch.records {
        let (unit, key) = match *record {
            RecordWrite::Put { unit, key, .. } | RecordWrite::Delete { unit, key } => (unit, key),
            RecordWrite::DeleteRange { .. } => continue,
        };
        let at = (place(unit.column), unit.subtree, key);
        if among_nodes(unit) || last.is_some_and(|last| last >= at) {
            return false;
        }
        last = Some(at);
    }
    true
}

/// [`check`], where `in_order` says that the order of the keys holds
/// each of them to be written once ([`once_by_order`]).
fn check_with(batch: &Batch<'_>, laid_out: bool, in_order: bool) -> Result<(), BatchError> {
    let written = match in_order {
        true => 0,
        false => {
            (batch.merks.iter())
                .map(|merk| merk.nodes.len() + merk.removed.len())
                .sum::<usize>()
                + batch.records.len()
        }
    };
    let mut keys: HashSet<(Unit, &[u8])> = HashSet::with_capacity(written);
    // A key is held to the set where the order of the keys does not
    // hold it.
    let mut once = |unit: Unit, key| match in_order {
        true => Ok(()),
        false => once(&mut keys, unit, key),
    };
    let mut merks = HashSet::new();
    let (mut entered, mut left) = (HashSet::new(), HashSet::new());
    let (mut stated, mut removing) = (HashSet::new(), HashSet::new());
    let mut guarded = HashSet::new();
    let (mut sources, mut targets) = (HashSet::new(), HashSet::new());
    for moving in batch.moves() {
        let twice = |subtree| Err(BatchError::SubtreeTwice { subtree });
        if let Some(subtree) = moving.sources().find(|from| !sources.insert(*from)) {
            return twice(subtree);
        }
        if let Some(subtree) = moving.targets().find(|to| !targets.insert(*to)) {
            return twice(subtree);
        }
    }
    let named = |subtree: &Subtree| sources.contains(subtree) || targets.contains(subtree);
    let moved = |subtree: Subtree| Err(BatchError::Moved { subtree });
    // The Merk that holds the host of a move is found by its subtree, and
    // the host among its nodes by its key: the first of each, as a look
    // through them in their order finds it. Both are made where the
    // batch has a move.
    let mut merk_of: Option<HashMap<Subtree, &MerkWrite<'_>>> = None;
    let mut nodes_of: HashMap<Subtree, HashMap<&[u8], &NodePut<'_>>> = HashMap::new();
    for moving in batch.moves() {
        let host = moving.host;
        if host.key.len() > MAX_NODE_KEY {
            return Err(BatchError::KeyTooLong {
                subtree: host.subtree,
                len: host.key.len(),
            });
        }
        let merk_of = merk_of.get_or_insert_with(|| {
            let mut first = HashMap::with_capacity(batch.merks.len());
            for merk in batch.merks {
                first.entry(merk.subtree).or_insert(merk);
            }
            first
        });
        let node = merk_of.get(&host.subtree).and_then(|merk| {
            let nodes = nodes_of.entry(host.subtree).or_insert_with(|| {
                let mut first = HashMap::with_capacity(merk.nodes.len());
                for node in merk.nodes {
                    first.entry(node.key).or_insert(node);
                }
                first
            });
            nodes.get(host.key).copied()
        });
        let at = usize::from(host.position);
        let elsewhere = |hosted: &[Subtree]| {
            let mut named = hosted.iter().enumerate();
            named.any(|(position, hosted)| *hosted == moving.to && position != at)
        };
        if !node
            .is_some_and(|node| !matches!(node.hosted, Hosted::Set(hosted) if elsewhere(hosted)))
        {
            let subtree = moving.from;
            return Err(BatchError::MoveHost { subtree });
        }
        if named(&host.subtree) {
            return moved(host.subtree);
        }
    }
    for write in batch.subtrees {
        if write.moving().is_some() {
            continue;
        }
        let subtree = write.subtree();
        // A drop makes room where a subtree is moved to.
        let drops = write.leaves() && !matches!(write, SubtreeWrite::Clear { .. });
        let makes_room = drops && !sources.contains(&subtree);
        if named(&subtree) && !makes_room {
            return match write {
                SubtreeWrite::Convert { .. } => Err(BatchError::ConvertMoved { subtree }),
                _ => moved(subtree),
            };
        }
        let enter = write.entering();
        let once = match (enter, write) {
            (Some(_), _) => entered.insert(subtree),
            (None, SubtreeWrite::Convert { .. }) => stated.insert(subtree),
            (None, SubtreeWrite::RemoveIfEntered { .. }) => removing.insert(subtree),
            (None, SubtreeWrite::NotUnder { .. }) => guarded.insert(subtree),
            (None, _) => left.insert(subtree),
        };
        if !once {
            return Err(BatchError::SubtreeTwice { subtree });
        }
        if let SubtreeWrite::Convert { tree_type, .. } = write
            && tree_type.len() > MAX_TREE_TYPE
        {
            let len = tree_type.len();
            return Err(BatchError::TreeTypeTooLong { subtree, len });
        }
        if let Some(Entering {
            tree_type, host, ..
        }) = enter
        {
            if tree_type.len() > MAX_TREE_TYPE {
                let len = tree_type.len();
                return Err(BatchError::TreeTypeTooLong { subtree, len });
            }
            if let Some(host) = host.filter(|host| host.key.len() > MAX_NODE_KEY) {
                return Err(BatchError::KeyTooLong {
                    subtree: host.subtree,
                    len: host.key.len(),
                });
            }
        }
    }
    // A subtree that is stated anew stays as it is otherwise. Of several
    // that the batch also enters, drops or clears, the one whose
    // statement anew comes first in the batch is named.
    let beside = |write: &&SubtreeWrite<'_>| {
        let subtree = write.subtree();
        matches!(write, SubtreeWrite::Convert { .. })
            && (entered.contains(&subtree) || left.contains(&subtree))
    };
    if !stated.is_empty()
        && let Some(write) = batch.subtrees.iter().find(beside)
    {
        let subtree = write.subtree();
        return Err(BatchError::SubtreeTwice { subtree });
    }
    let value_len = |len: usize| match len > MAX_VALUE_LEN {
        true => Err(BatchError::ValueTooLong { len }),
        false => Ok(()),
    };
    for merk in batch.merks {
        let subtree = merk.subtree;
        if !merks.insert(subtree) {
            return Err(BatchError::MerkTwice { subtree });
        }
        if named(&subtree) {
            return moved(subtree);
        }
        let unit = Unit::data(subtree);
        let key_len = |key: &[u8]| match key.len() > MAX_NODE_KEY {
            true => Err(BatchError::KeyTooLong {
                subtree,
                len: key.len(),
            }),
            false => Ok(()),
        };
        for node in merk.nodes {
            key_len(node.key)?;
            for link in [&node.left, &node.right].into_iter().flatten() {
                key_len(link.key)?;
            }
            if matches!(node.hosted, Hosted::Set(hosted) if hosted.len() > MAX_HOSTED) {
                return Err(BatchError::TooManyHosted { subtree });
            }
            if let ValuePut::Value(value) = node.value {
                value_len(value.len())?;
            }
            once(unit, node.key)?;
        }
        for key in merk.removed {
            key_len(key)?;
            once(unit, key)?;
        }
        if let RootPut::Set(root) = merk.root {
            if merk.nodes.is_empty() && merk.removed.is_empty() {
                return Err(BatchError::RootAlone { subtree });
            }
            if let Some(root) = root {
                key_len(root)?;
                // The root is a node the change set leaves in the Merk.
                if merk.removed.contains(&root) {
                    return Err(BatchError::NoRoot { subtree });
                }
            }
        }
    }
    if batch.merks.iter().any(is_load) {
        for merk in batch.merks.iter().filter(|merk| is_load(merk)) {
            whole(merk)?;
        }
        load_order(batch)?;
    }
    if_entered(batch, &entered, &removing)?;
    for record in batch.records {
        let unit = record.unit();
        if unit.column == Column::Data && merks.contains(&unit.subtree) && !laid_out {
            return Err(BatchError::NotFlat { unit });
        }
        if named(&unit.subtree) {
            return moved(unit.subtree);
        }
        match *record {
            RecordWrite::Put { unit, key, value } => {
                value_len(value.len())?;
                once(unit, key)?;
            }
            RecordWrite::Delete { unit, key } => once(unit, key)?,
            RecordWrite::DeleteRange { .. } => {}
        }
    }
    Ok(())
}

/// Checks what `batch` states of a subtree if the subtree is entered.
///
/// A subtree that it drops if it is entered
/// ([`SubtreeWrite::DropIfEntered`]) is not among `entered`, the
/// subtrees it enters, and the batch holds no change set and no record
/// of it. Under a subtree of
/// `removing`, those it removes under if they are entered
/// ([`SubtreeWrite::RemoveIfEntered`]), it puts no node and no record
/// and states no root key, and no change set of the batch is a whole
/// Merk then.
fn if_entered(
    batch: &Batch<'_>,
    entered: &HashSet<Subtree>,
    removing: &HashSet<Subtree>,
) -> Result<(), BatchError> {
    let refused = |subtree| Err(BatchError::IfEntered { subtree });
    // The subtrees that the batch holds a change set or a record of,
    // gathered where it states such a drop.
    let mut written: Option<HashSet<Subtree>> = None;
    for write in batch.subtrees {
        let SubtreeWrite::DropIfEntered { subtree, .. } = write else {
            continue;
        };
        let written = written.get_or_insert_with(|| {
            (batch.merks.iter().map(|merk| merk.subtree))
                .chain(batch.records.iter().map(|record| record.unit().subtree))
                .collect()
        });
        if entered.contains(subtree) || written.contains(subtree) {
            return refused(*subtree);
        }
    }
    if removing.is_empty() {
        return Ok(());
    }
    // A load beside them is refused, and of several subtrees that the
    // batch removes under, the one that it states first is named.
    if batch.merks.iter().any(is_load)
        && let Some(first) = batch.removing_if_entered().next()
    {
        return refused(first);
    }
    for merk in batch.merks {
        let puts = !merk.nodes.is_empty() || matches!(merk.root, RootPut::Set(Some(_)));
        if puts && removing.contains(&merk.subtree) {
            return refused(merk.subtree);
        }
    }
    for record in batch.records {
        let subtree = record.unit().subtree;
        if matches!(record, RecordWrite::Put { .. }) && removing.contains(&subtree) {
            return refused(subtree);
        }
    }
    Ok(())
}

/// Checks that the load `merk` is one tree handed over a child before its
/// parent, with every value stated and every hash made, and that its root
/// is the root of that tree ([`MerkWrite::whole`]).
fn whole(merk: &MerkWrite<'_>) -> Result<(), BatchError> {
    let subtree = merk.subtree;
    let refused = |fault| Err(BatchError::NotWhole { subtree, fault });
    if !merk.removed.is_empty() {
        return refused(WholeFault::Removes);
    }
    let RootPut::Set(Some(root)) = merk.root else {
        return refused(WholeFault::NoRoot);
    };
    // The nodes that no node names as its child yet: a link takes its
    // child out, so a child stands before its parent and has one parent.
    let mut free: HashSet<&[u8]> = HashSet::with_capacity(merk.nodes.len());
    for node in merk.nodes {
        if node.value == ValuePut::Keep {
            return refused(WholeFault::KeepsValue);
        }
        if node.stale != Stale::NONE {
            return refused(WholeFault::StaleHash);
        }
        for link in [&node.left, &node.right].into_iter().flatten() {
            if !free.remove(link.key) {
                return refused(WholeFault::ChildLater);
            }
        }
        free.insert(node.key);
    }
    match (free.contains(root), free.len()) {
        (false, _) => refused(WholeFault::NoRoot),
        (true, 1) => Ok(()),
        (true, _) => refused(WholeFault::NotBelowRoot),
    }
}

/// Adds the record key `key` of `unit` to `keys`, which holds the keys the
/// batch has written before it.
fn once<'a>(
    keys: &mut HashSet<(Unit, &'a [u8])>,
    unit: Unit,
    key: &'a [u8],
) -> Result<(), BatchError> {
    match keys.insert((unit, key)) {
        true => Ok(()),
        false => Err(BatchError::KeyTwice { unit }),
    }
}
