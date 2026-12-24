//! What the store charges (MERK-03): every charge of the LigninDB path is
//! the one RocksDB makes for the same event, and comes from the cost model.
//!
//! - A Merk on the store and a Merk on RocksDB are opened, written, read
//!   and proved with the same calls, on every grove version, and every
//!   call costs the same on both.
//! - Each operation of the seam is made on a handle of each engine, with
//!   the writes Merk's own operations never issue among them, and is
//!   charged the same.
//! - The costs the store reports add up to what the cost model handed out
//!   (`cost-model.md` 14.2).

use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
    fmt,
};

use ed::Encode;
use grovedb_costs::{
    cost_model::ledger,
    storage_cost::{
        key_value_cost::KeyValueStorageCost,
        removal::{
            use_basic_sectioned_removal_addition_version, StorageRemovalPerEpochByIdentifier,
            StorageRemovedBytes,
        },
        transition::ElementFlagsUpdate,
        StorageCost,
    },
    CostResult,
};
use grovedb_query::QueryItem;
use grovedb_storage::{rocksdb_storage::RocksDbStorage, Error as StorageError};
use grovedb_version::version::GROVE_VERSIONS;

use super::*;
use crate::{
    cost_model::HANDLE_COST_MODEL,
    proofs::{query::count_offset::ProverCountOffsetResult, Query},
    store::NodeWriteCost,
    tree::kv::KV,
    tree::tree_feature_type::NodeType,
};

type Tx<'db> = <RocksDbStorage as Storage<'db>>::Transaction;

type CostFn = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

const SPECIALIZED: u32 = 20;
const LAYERED: u32 = 30;

/// The cost a value defines, by its first byte. It stands in for the
/// elements of GroveDB, which Merk does not know: `S` for a value whose
/// cost is fixed, as a sum item's is, and `T` for one that is charged as a
/// tree.
fn value_defined_cost(value: &[u8], _: &GroveVersion) -> Option<ValueDefinedCostType> {
    match value.first() {
        Some(b'S') => Some(ValueDefinedCostType::SpecializedValueDefinedCost(
            SPECIALIZED,
        )),
        Some(b'T') => Some(ValueDefinedCostType::LayeredValueDefinedCost(LAYERED)),
        _ => None,
    }
}

const VALUE_DEFINED_COST: Option<CostFn> = Some(value_defined_cost);

/// What a node of a tree of `node_type` costs as it is stored, from its key
/// and its value: what a client gives Merk to bill a node against.
fn stored_cost(key: &[u8], value: &[u8], node_type: NodeType) -> Result<u32, Error> {
    let key_len = key.len() as u32;
    Ok(match value.first() {
        Some(b'S') => KV::node_value_byte_cost_size(key_len, SPECIALIZED, node_type),
        Some(b'T') => {
            KV::layered_value_byte_cost_size_for_key_and_value_lengths(key_len, LAYERED, node_type)
        }
        _ => KV::node_value_byte_cost_size(key_len, value.len() as u32, node_type),
    })
}

/// The flags of a value that carries any: `F`, then the epoch it was
/// written in.
fn epoch(value: &[u8]) -> Option<u8> {
    match value {
        [b'F', epoch, ..] => Some(*epoch),
        _ => None,
    }
}

/// The flags callback of a client: a value that replaces one with flags
/// keeps the epoch of the value it replaces.
fn keep_the_epoch(
    old: &[u8],
    new: &mut [u8],
) -> Result<(ElementFlagsUpdate, Option<ValueDefinedCostType>), Error> {
    match (epoch(old), epoch(new)) {
        (Some(old), Some(new_epoch)) if old != new_epoch => {
            new[1] = old;
            Ok((ElementFlagsUpdate::Changed, None))
        }
        _ => Ok((ElementFlagsUpdate::Unchanged, None)),
    }
}

/// The removal callback of a client: the bytes a value with flags frees
/// are removed by the owner and epoch its flags name.
fn section_by_epoch(
    old: &[u8],
    key_bytes: u32,
    value_bytes: u32,
) -> Result<(StorageRemovedBytes, StorageRemovedBytes), Error> {
    Ok(match epoch(old) {
        Some(epoch) => (sectioned(epoch, key_bytes), sectioned(epoch, value_bytes)),
        None => (
            StorageRemovedBytes::BasicStorageRemoval(key_bytes),
            StorageRemovedBytes::BasicStorageRemoval(value_bytes),
        ),
    })
}

fn sectioned(epoch: u8, bytes: u32) -> StorageRemovedBytes {
    let mut by_owner = StorageRemovalPerEpochByIdentifier::default();
    by_owner
        .entry([epoch % 3; 32])
        .or_default()
        .insert(u16::from(epoch), bytes);
    StorageRemovedBytes::SectionedStorageRemoval(by_owner)
}

/// What a call ended in, in a form two engines can be compared by.
#[derive(Clone, Debug, PartialEq)]
enum Ended {
    Done,
    Held(bool),
    Found(Option<Vec<u8>>),
    /// A commit whose change set refused this many puts as it was filled.
    Committed {
        refused: usize,
    },
    Failed(&'static str),
}

fn failed(error: Error) -> Ended {
    Ended::Failed(match error {
        Error::StorageError(StorageError::CostError(_)) | Error::CostsError(_) => "cost",
        Error::StorageError(_) => "storage",
        Error::KeyNotFoundError(_) => "key not found",
        Error::EdError(_) => "encoding",
        _ => "other",
    })
}

fn outcome<T>(result: Result<T, Error>, found: impl FnOnce(T) -> Ended) -> Ended {
    result.map_or_else(failed, found)
}

fn done(result: CostResult<(), Error>) -> (OperationCost, Ended) {
    (result.cost, outcome(result.value, |()| Ended::Done))
}

fn record(result: CostResult<Option<Vec<u8>>, Error>) -> (OperationCost, Ended) {
    (result.cost, outcome(result.value, Ended::Found))
}

/// What a key of the comparison holds: the kind of its value.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Plain,
    Flagged,
    Specialized,
    Layered,
}

fn value_of(kind: Kind, n: u64) -> Vec<u8> {
    let payload = value(n, true);
    let mut value = match kind {
        Kind::Plain => vec![b'P'],
        Kind::Flagged => vec![b'F', (n % 5) as u8],
        Kind::Specialized => vec![b'S'],
        Kind::Layered => vec![b'T'],
    };
    value.extend(payload);
    value
}

/// The places of the comparison: the keys a Merk of it may hold.
const PLACES: u64 = 120;

/// The key of place `k`. Its first byte tells the places apart and orders
/// them, and up to three more give keys of four lengths. Place 0 has the
/// empty key.
fn place(k: u64) -> Vec<u8> {
    if k == 0 {
        return Vec::new();
    }
    let mut key = vec![k as u8];
    key.resize(1 + (k % 4) as usize, 0xA5);
    key
}

fn put_of(tree_type: TreeType, kind: Kind, n: u64) -> Op {
    let (value, feature) = (value_of(kind, n), feature(tree_type, n));
    let (hash, other_hash) = ([n as u8; 32], [!(n as u8); 32]);
    match (kind, n % 9, n % 4) {
        (Kind::Plain, 0, _) => Op::PutCombinedReference(value, hash, feature),
        // The value has no flags, so no callback rewrites it and the hash
        // that is provided stands.
        (Kind::Plain, 1, _) => {
            let end_hash = n.is_multiple_of(2).then_some(other_hash);
            Op::PutWithProvidedValueHash(value, hash, end_hash, feature)
        }
        (Kind::Plain | Kind::Flagged, ..) => Op::Put(value, feature),
        (Kind::Specialized, ..) => Op::PutWithSpecializedCost(value, SPECIALIZED, feature),
        (Kind::Layered, _, 0) => Op::PutLayeredReference(value, LAYERED, hash, feature),
        (Kind::Layered, _, 1) => Op::ReplaceLayeredReference(value, LAYERED, hash, feature),
        (Kind::Layered, _, 2) => {
            Op::PutLayeredCountIndexedReference(value, LAYERED, hash, other_hash, feature)
        }
        (Kind::Layered, ..) => {
            Op::ReplaceLayeredCountIndexedReference(value, LAYERED, hash, other_hash, feature)
        }
    }
}

/// Every operation of a Merk batch, by name.
const OPS: [&str; 14] = [
    "Put",
    "PutWithSpecializedCost",
    "PutCombinedReference",
    "PutWithProvidedValueHash",
    "PutLayeredReference",
    "ReplaceLayeredReference",
    "PutLayeredCountIndexedReference",
    "ReplaceLayeredCountIndexedReference",
    "Delete",
    "DeleteMaybeSpecialized",
    "DeleteLayered",
    "DeleteLayeredMaybeSpecialized",
    "PutMoved",
    "DeleteMoved",
];

fn name_of(op: &Op) -> &'static str {
    match op {
        Op::Put(..) => "Put",
        Op::PutWithSpecializedCost(..) => "PutWithSpecializedCost",
        Op::PutCombinedReference(..) => "PutCombinedReference",
        Op::PutWithProvidedValueHash(..) => "PutWithProvidedValueHash",
        Op::PutLayeredReference(..) => "PutLayeredReference",
        Op::ReplaceLayeredReference(..) => "ReplaceLayeredReference",
        Op::PutLayeredCountIndexedReference(..) => "PutLayeredCountIndexedReference",
        Op::ReplaceLayeredCountIndexedReference(..) => "ReplaceLayeredCountIndexedReference",
        Op::Delete => "Delete",
        Op::DeleteMaybeSpecialized => "DeleteMaybeSpecialized",
        Op::DeleteLayered => "DeleteLayered",
        Op::DeleteLayeredMaybeSpecialized => "DeleteLayeredMaybeSpecialized",
        Op::PutMoved(..) => "PutMoved",
        Op::DeleteMoved => "DeleteMoved",
    }
}

/// An element a batch moves to another key, as GroveDB renames a key.
#[derive(Clone, Debug)]
struct Move {
    from: Vec<u8>,
    to: Vec<u8>,
    feature: TreeFeatureType,
    /// The feature of the element at `to`, where that one moves to `from`
    /// in the same batch.
    swapped_with: Option<TreeFeatureType>,
}

/// What the comparison met, so that what it is said to cover is counted
/// and not assumed.
#[derive(Default)]
struct Seen {
    /// The kinds of read that were charged a seek.
    charged: Charged,
    /// The operations that were issued, by name.
    ops: BTreeSet<&'static str>,
    moved_to_a_longer_key: usize,
    moved_to_a_shorter_key: usize,
    traded_places: usize,
    /// The elements with flags that moved to a key of another length, one
    /// of two that traded places among them. GroveDB refuses such a move,
    /// and Merk bills it.
    flagged_to_a_longer_key: usize,
    flagged_to_a_shorter_key: usize,
    /// The reads of an element that moves that were the first read of a
    /// Merk just opened and were charged a seek.
    observed_cold: usize,
    /// The walks of every link of a Merk just opened.
    walked_cold: usize,
}

fn delete_of(kind: Kind, n: u64) -> Op {
    match (kind, n % 2) {
        (Kind::Plain | Kind::Flagged, _) => Op::Delete,
        (Kind::Specialized, _) => Op::DeleteMaybeSpecialized,
        (Kind::Layered, 0) => Op::DeleteLayered,
        (Kind::Layered, _) => Op::DeleteLayeredMaybeSpecialized,
    }
}

/// One batch over a small key space: new keys, values of another kind put
/// over what a key holds, values put again as they are, and removals. In
/// every other batch an element the batch does not write moves to a place
/// the batch does not write: to one that is free, or to one whose element
/// moves back in its stead.
fn mixed_batch(
    random: &mut Random,
    tree_type: TreeType,
    model: &mut BTreeMap<u64, (Kind, u64)>,
    seen: &mut Seen,
) -> (BTreeMap<Vec<u8>, Op>, Option<Move>) {
    let mut batch = BTreeMap::new();
    for _ in 0..1 + random.below(16) {
        let k = random.below(PLACES);
        let op = match (model.get(&k).copied(), random.below(10)) {
            (Some((kind, n)), 0..=2) => {
                model.remove(&k);
                delete_of(kind, n)
            }
            (Some((kind, n)), 3) => put_of(tree_type, kind, n),
            _ => {
                let kind = match random.below(8) {
                    0 | 1 => Kind::Flagged,
                    2 => Kind::Specialized,
                    3 => Kind::Layered,
                    _ => Kind::Plain,
                };
                let n = random.below(1 << 40);
                model.insert(k, (kind, n));
                put_of(tree_type, kind, n)
            }
        };
        batch.insert(k, op);
    }

    let held: Vec<u64> = (model.keys().copied())
        .filter(|k| !batch.contains_key(k))
        .collect();
    let mut moved = None;
    if !held.is_empty() && random.below(2) == 0 {
        let from = held[random.below(held.len() as u64) as usize];
        let to = random.below(PLACES);
        if to != from && !batch.contains_key(&to) {
            let (kind, n) = model.remove(&from).expect("the place is held");
            let other = model.insert(to, (kind, n));
            if let Some(other) = other {
                model.insert(from, other);
            }
            let grows = place(to).len().cmp(&place(from).len());
            match (other.is_some(), grows) {
                (true, _) => seen.traded_places += 1,
                (false, Ordering::Greater) => seen.moved_to_a_longer_key += 1,
                (false, Ordering::Less) => seen.moved_to_a_shorter_key += 1,
                (false, Ordering::Equal) => {}
            }
            let back = other.map(|(kind, _)| (kind, grows.reverse()));
            for moved in [Some((kind, grows)), back].into_iter().flatten() {
                match moved {
                    (Kind::Flagged, Ordering::Greater) => seen.flagged_to_a_longer_key += 1,
                    (Kind::Flagged, Ordering::Less) => seen.flagged_to_a_shorter_key += 1,
                    _ => {}
                }
            }
            moved = Some(Move {
                from: place(from),
                to: place(to),
                feature: feature(tree_type, n),
                swapped_with: other.map(|(_, n)| feature(tree_type, n)),
            });
        }
    }
    let batch = (batch.into_iter()).map(|(k, op)| (place(k), op)).collect();
    (batch, moved)
}

/// A batch as a client writes it. An element that moves is read first, as
/// GroveDB reads it: its value and value hash at the key it leaves, and
/// whether the key it moves to is taken. Those reads keep the nodes they
/// fetch, and the batch is applied to the Merk they left. The operations
/// of the batch are named in `issued`.
fn write_as_a_client<'db, S: NodeStore<'db>>(
    merk: &mut Merk<S>,
    ops: &BTreeMap<Vec<u8>, Op>,
    moved: &Option<Move>,
    aux: &[(Vec<u8>, Op, Option<KeyValueStorageCost>)],
    issued: &mut BTreeSet<&'static str>,
    grove_version: &GroveVersion,
) -> Vec<(OperationCost, String)> {
    let cost_fn = VALUE_DEFINED_COST.as_ref();
    let mut calls = Vec::new();
    let mut batch = ops.clone();
    if let Some(moved) = moved {
        let mut move_element = |from: &[u8], to: &[u8], feature: TreeFeatureType| {
            let observed = merk.observe_value_and_value_hash(from, cost_fn, grove_version);
            let (value, value_hash) = (observed.value.as_ref().ok().cloned().flatten())
                .expect("the element that moves is held");
            calls.push(told(observed));
            let put = Op::PutMoved(value, value_hash, from.len() as u32, feature);
            batch.insert(to.to_vec(), put);
        };
        move_element(&moved.from, &moved.to, moved.feature);
        match moved.swapped_with {
            Some(feature) => move_element(&moved.to, &moved.from, feature),
            None => {
                let mut taken = None;
                let held = merk.observe_old_value(
                    &moved.to,
                    cost_fn,
                    &mut |_, value: &[u8]| taken = Some(value.to_vec()),
                    grove_version,
                );
                calls.push(told(held.map_ok(|held| (held, taken))));
                batch.insert(moved.from.clone(), Op::DeleteMoved);
            }
        }
    }
    let batch: Vec<_> = batch.into_iter().collect();
    issued.extend(batch.iter().map(|(_, op)| name_of(op)));
    let (cost, ended) = apply_as_a_client(merk, &batch, aux, grove_version);
    calls.push((cost, format!("{ended:?}")));
    calls
}

fn apply_as_a_client<'db, S: NodeStore<'db>>(
    merk: &mut Merk<S>,
    batch: &[(Vec<u8>, Op)],
    aux: &[(Vec<u8>, Op, Option<KeyValueStorageCost>)],
    grove_version: &GroveVersion,
) -> (OperationCost, Ended) {
    let node_type = merk.tree_type.inner_node_type();
    done(merk.apply_with_costs_just_in_time_value_update(
        batch,
        aux,
        None,
        &|key, value| stored_cost(key, value, node_type),
        VALUE_DEFINED_COST.as_ref(),
        &|_old, _new| Ok(None),
        &mut |_cost, old, new| keep_the_epoch(old, new),
        &mut |old, key_bytes, value_bytes| section_by_epoch(old, key_bytes, value_bytes),
        grove_version,
    ))
}

/// How the Merk of a comparison is opened.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Opened {
    /// With its root key in a record of its own.
    Base,
    /// With its root key given, as under a parent element.
    Layered,
    /// With its root key in a record of its own that it gives a cost for.
    Standalone,
}

fn open_as<'db, S: NodeStore<'db>>(
    store: S,
    opened: Opened,
    root: &Option<Vec<u8>>,
    tree_type: TreeType,
    grove_version: &GroveVersion,
) -> (OperationCost, Merk<S>) {
    let merk = match opened {
        Opened::Base => Merk::open_base(store, tree_type, VALUE_DEFINED_COST, grove_version),
        Opened::Layered => Merk::open_layered_with_root_key(
            store,
            root.clone(),
            tree_type,
            VALUE_DEFINED_COST,
            grove_version,
        ),
        Opened::Standalone => {
            Merk::open_standalone(store, tree_type, VALUE_DEFINED_COST, grove_version)
        }
    };
    (merk.cost, merk.value.expect("the Merk opens"))
}

/// The meta record a round of the comparison writes, reads or removes, with
/// what that cost.
fn meta_as_a_client<'db, S: NodeStore<'db>>(
    merk: &mut Merk<S>,
    round: usize,
) -> (OperationCost, String) {
    let key = b"meta".to_vec();
    match round % 4 {
        0 => {
            let put = merk.put_meta(key, vec![round as u8; round % 23]);
            (put.cost, format!("{:?}", put.value.is_ok()))
        }
        3 => {
            let deleted = merk.delete_meta(&key);
            (deleted.cost, format!("{:?}", deleted.value.is_ok()))
        }
        _ => {
            let read = merk.get_meta(key);
            (read.cost, format!("{:?}", read.value))
        }
    }
}

/// What a read gave, with what it cost.
fn told<T: fmt::Debug>(read: CostResult<T, Error>) -> (OperationCost, String) {
    (read.cost, format!("{:?}", read.value))
}

/// The range between two keys, in whichever order they come.
fn between(a: &[u8], b: &[u8]) -> QueryItem {
    QueryItem::RangeInclusive(a.min(b).to_vec()..=a.max(b).to_vec())
}

/// How many reads [`read_as_a_client`] makes of the tree, and then of each
/// key.
const TREE_READS: usize = 18;
const KEY_READS: usize = 9;

/// Which kinds of read were charged a seek.
type Charged = [bool; TREE_READS + KEY_READS];

/// Marks in `charged` the kinds of `reads` that were charged a seek.
fn mark_charged(charged: &mut Charged, reads: &[(OperationCost, String)]) {
    for (n, (cost, _)) in reads.iter().enumerate() {
        let kind = match n.checked_sub(TREE_READS) {
            None => n,
            Some(of_a_key) => TREE_READS + of_a_key % KEY_READS,
        };
        charged[kind] |= cost.seek_count > 0;
    }
}

/// Every read of a Merk the comparison makes, each with what it cost. Of
/// the tree: an aux record, a proof, the aggregates of a range with their
/// proofs, which a tree type that keeps none of the kind refuses, the
/// query of a trunk, the proofs of a page that is skipped to by count, the
/// two reads of a key that keep the nodes they fetch, and the root hash.
/// Then, of each of the four `keys`, the reads by key and the query of a
/// branch.
///
/// A read that walks the tree is charged the fetches of the nodes no read
/// before it loaded. So the reads of the tree are made in another order
/// with every `turn`, and each of them is the first read of a Merk in one
/// turn of eighteen.
fn read_as_a_client<'db, S: NodeStore<'db>>(
    merk: &Merk<S>,
    keys: &[Vec<u8>; 4],
    turn: usize,
    grove_version: &GroveVersion,
) -> Vec<(OperationCost, String)> {
    let [a, b, c, d] = keys;
    let mut query = Query::new();
    query.insert_item(between(a, d));
    let page =
        |proved: ProverCountOffsetResult| (proved.ops, proved.returned, proved.offset_remaining);
    let of_the_tree: [&dyn Fn() -> (OperationCost, String); TREE_READS] = [
        &|| told(merk.get_aux(b"aux")),
        &|| {
            let proved = merk.prove(query.clone(), Some(7), grove_version);
            told(proved.map_ok(|proved| proved.proof))
        },
        &|| told(merk.count_aggregate_on_range(&between(a, b), grove_version)),
        &|| told(merk.sum_aggregate_on_range(&between(b, c), grove_version)),
        &|| told(merk.count_and_sum_aggregate_on_range(&between(c, d), grove_version)),
        &|| told(merk.big_sum_aggregate_on_range(&between(a, c), grove_version)),
        &|| told(merk.count_and_big_sum_aggregate_on_range(&between(b, d), grove_version)),
        &|| told(merk.prove_aggregate_count_on_range(&between(c, d), grove_version)),
        &|| told(merk.prove_aggregate_sum_on_range(&between(a, b), grove_version)),
        &|| told(merk.prove_aggregate_count_and_sum_on_range(&between(b, c), grove_version)),
        &|| told(merk.prove_aggregate_big_sum_on_range(&between(b, d), grove_version)),
        &|| told(merk.prove_aggregate_count_and_big_sum_on_range(&between(a, c), grove_version)),
        &|| told(merk.trunk_query(3, None, grove_version)),
        &|| {
            let range = between(a, d);
            let proved = merk.prove_count_offset_on_range(&range, 1, Some(3), true, grove_version);
            told(proved.map_ok(page))
        },
        &|| {
            let range = between(b, c);
            let proved =
                merk.prove_local_count_offset_on_range(&range, 1, Some(2), false, grove_version);
            told(proved.map_ok(page))
        },
        &|| {
            let mut value = None;
            let mut observer = |_: &[u8], observed: &[u8]| value = Some(observed.to_vec());
            let cost_fn = VALUE_DEFINED_COST.as_ref();
            let held = merk.observe_old_value(b, cost_fn, &mut observer, grove_version);
            told(held.map_ok(|held| (held, value)))
        },
        &|| {
            let cost_fn = VALUE_DEFINED_COST.as_ref();
            told(merk.observe_value_and_value_hash(c, cost_fn, grove_version))
        },
        &|| {
            let hash = merk.root_hash();
            (hash.cost, format!("{:?}", hash.value))
        },
    ];
    let mut reads: Vec<_> = (0..TREE_READS)
        .map(|n| (n + turn) % TREE_READS)
        .map(|kind| (kind, of_the_tree[kind]()))
        .collect();
    reads.sort_by_key(|(kind, _)| *kind);
    let mut reads: Vec<_> = reads.into_iter().map(|(_, read)| read).collect();

    let cost_fn = VALUE_DEFINED_COST;
    for (n, key) in keys.iter().enumerate() {
        let cached = n.is_multiple_of(2);
        let of_the_key: [_; KEY_READS] = [
            told(merk.get(key, cached, cost_fn, grove_version)),
            told(merk.exists(key, cost_fn, grove_version)),
            told(merk.exists_by_traversing_tree(key, cost_fn, grove_version)),
            told(merk.get_feature_type(key, !cached, cost_fn, grove_version)),
            told(merk.get_hash(key, cached, cost_fn, grove_version)),
            told(merk.get_value_hash(key, !cached, cost_fn, grove_version)),
            told(merk.get_kv_hash(key, cached, cost_fn, grove_version)),
            told(merk.get_value_and_value_hash(key, !cached, cost_fn, grove_version)),
            told(merk.branch_query(key, 2, grove_version)),
        ];
        reads.extend(of_the_key);
    }
    reads
}

/// The keys every link of a Merk leads to, read twice, each walk with what
/// it cost: the first fetches every node the Merk has not loaded, and the
/// second finds them loaded.
fn walk_as_a_client<'db, S: NodeStore<'db>>(
    merk: &Merk<S>,
    grove_version: &GroveVersion,
) -> [(OperationCost, Result<BTreeSet<Vec<u8>>, String>); 2] {
    [(); 2].map(|()| {
        let walked = merk.linked_keys(VALUE_DEFINED_COST.as_ref(), grove_version);
        (walked.cost, walked.value.map_err(|error| error.to_string()))
    })
}

/// The same Merk on RocksDB and on LigninDB, written by the same batches:
/// every call costs the same on both.
fn a_merk_costs_the_same(
    grove_version: &GroveVersion,
    tree_type: TreeType,
    opened: Opened,
    immediate: bool,
    seed: u64,
    rounds: usize,
    seen: &mut Seen,
) {
    let at = |round: usize, what: &str| {
        format!(
            "{what}: grove version {}, {tree_type:?}, {opened:?}, immediate {immediate}, seed \
             {seed}, round {round}",
            grove_version.protocol_version
        )
    };
    let _arithmetic = use_basic_sectioned_removal_addition_version(
        grove_version
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
    );
    let prefix = [7; 32];
    let subtree = LigninSubtree::alone(prefix);
    let rocks = TempStorage::new();
    let lignin = Lignin::with_stated_value_hashes();
    let path = lignin.path();
    let mut random = Random(seed);
    let mut model = BTreeMap::new();
    let mut root: Option<Vec<u8>> = None;
    let aux_of = |round: usize| -> Vec<(Vec<u8>, Op, Option<KeyValueStorageCost>)> {
        let put = Op::Put(vec![round as u8; round % 9], TreeFeatureType::BasicMerkNode);
        match round % 4 {
            0 => vec![(b"aux".to_vec(), put, None)],
            1 => vec![(b"aux".to_vec(), Op::Delete, None)],
            _ => Vec::new(),
        }
    };

    if immediate {
        let rocks_tx = rocks.start_transaction();
        let context = rocks
            .get_immediate_storage_context_by_subtree_prefix(prefix, &rocks_tx)
            .unwrap();
        let transaction = path.begin();
        let writer = LigninWriter::new(transaction.scope().unwrap());
        let store = LigninNodeStore::immediate(&writer, subtree.clone());
        let (expected, mut on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
        let (cost, mut on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
        assert_eq!(cost, expected, "{}", at(0, "the open"));
        for round in 1..=rounds {
            let (batch, moved) = mixed_batch(&mut random, tree_type, &mut model, seen);
            let aux = aux_of(round);
            let expected = write_as_a_client(
                &mut on_rocks,
                &batch,
                &moved,
                &aux,
                &mut seen.ops,
                grove_version,
            );
            let found = write_as_a_client(
                &mut on_lignin,
                &batch,
                &moved,
                &aux,
                &mut seen.ops,
                grove_version,
            );
            assert_eq!(found, expected, "{}", at(round, "the batch"));
            assert_eq!(
                meta_as_a_client(&mut on_lignin, round),
                meta_as_a_client(&mut on_rocks, round),
                "{}",
                at(round, "the meta record")
            );
            let keys = [(); 4].map(|()| place(random.below(PLACES)));
            assert_eq!(
                read_as_a_client(&on_lignin, &keys, round, grove_version),
                read_as_a_client(&on_rocks, &keys, round, grove_version),
                "{}",
                at(round, "the reads")
            );
            let walked = walk_as_a_client(&on_lignin, grove_version);
            assert_eq!(
                walked,
                walk_as_a_client(&on_rocks, grove_version),
                "{}",
                at(round, "the walks of every link")
            );
            assert_eq!(walked[0].1, Ok(held(&model)), "{}", at(round, "the keys"));
        }
        return;
    }

    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut rocks_tx = rocks.start_transaction();
    for round in 1..=rounds {
        let (batch, moved) = mixed_batch(&mut random, tree_type, &mut model, seen);
        let aux = aux_of(round);

        // The Merk is opened, written and committed into a batch.
        let storage_batch = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(
                prefix,
                Some(&storage_batch),
                &rocks_tx,
            )
            .unwrap();
        let staged = LigninBatch::new();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
        let (expected, mut on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
        let (cost, mut on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
        assert_eq!(cost, expected, "{}", at(round, "the open"));
        let expected = write_as_a_client(
            &mut on_rocks,
            &batch,
            &moved,
            &aux,
            &mut seen.ops,
            grove_version,
        );
        let found = write_as_a_client(
            &mut on_lignin,
            &batch,
            &moved,
            &aux,
            &mut seen.ops,
            grove_version,
        );
        assert_eq!(found, expected, "{}", at(round, "the batch"));
        if moved.is_some() && found[0].0.seek_count > 0 {
            seen.observed_cold += 1;
        }
        assert_eq!(
            meta_as_a_client(&mut on_lignin, round),
            meta_as_a_client(&mut on_rocks, round),
            "{}",
            at(round, "the meta record")
        );
        root = on_rocks.root_key();
        assert_eq!(on_lignin.root_key(), root, "{}", at(round, "the root key"));
        drop((on_rocks, on_lignin));

        // The batch is applied.
        let expected = rocks.commit_multi_context_batch(storage_batch, Some(&rocks_tx));
        let found = staged.apply(&writer);
        assert_eq!(
            found.value.is_ok(),
            expected.value.is_ok(),
            "{}",
            at(round, "the applied batch")
        );
        assert_eq!(
            found.cost,
            expected.cost,
            "{}",
            at(round, "the cost of the applied batch")
        );

        // Every third round is committed, so that reads and writes meet
        // nodes of the committed state and nodes of the transaction.
        if round.is_multiple_of(3) {
            rocks.commit_transaction(rocks_tx).unwrap().unwrap();
            rocks_tx = rocks.start_transaction();
            writer.into_scope().merge();
            assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
            transaction = path.begin();
            writer = LigninWriter::new(transaction.scope().unwrap());
        }

        // A Merk that was opened for the read fetches what it reads.
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, &rocks_tx)
            .unwrap();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), None);
        let (expected, mut on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
        let (cost, mut on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
        assert_eq!(cost, expected, "{}", at(round, "the open for a read"));
        assert_eq!(
            meta_as_a_client(&mut on_lignin, 1),
            meta_as_a_client(&mut on_rocks, 1),
            "{}",
            at(round, "the meta record that is read")
        );
        let keys = [(); 4].map(|()| place(random.below(PLACES)));
        let found = read_as_a_client(&on_lignin, &keys, round, grove_version);
        assert_eq!(
            found,
            read_as_a_client(&on_rocks, &keys, round, grove_version),
            "{}",
            at(round, "the reads")
        );
        mark_charged(&mut seen.charged, &found);
        drop((on_rocks, on_lignin));

        // A Merk that was opened for a walk of every link has loaded its
        // root and fetches every other node once.
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, &rocks_tx)
            .unwrap();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), None);
        let (_, on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
        let (_, on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
        let walked = walk_as_a_client(&on_lignin, grove_version);
        assert_eq!(
            walked,
            walk_as_a_client(&on_rocks, grove_version),
            "{}",
            at(round, "the walks of every link")
        );
        let [(cold, keys), (warm, _)] = walked;
        assert_eq!(keys, Ok(held(&model)), "{}", at(round, "the keys"));
        assert_eq!(
            (cold.seek_count as usize, warm.seek_count),
            (model.len().saturating_sub(1), 0),
            "{}",
            at(round, "the fetches of the walks")
        );
        seen.walked_cold += usize::from(cold.seek_count > 0);
    }
}

/// The keys of the places a model of the comparison holds.
fn held(model: &BTreeMap<u64, (Kind, u64)>) -> BTreeSet<Vec<u8>> {
    model.keys().map(|k| place(*k)).collect()
}

#[test]
fn a_merk_on_lignindb_costs_what_it_costs_on_rocksdb_on_every_grove_version() {
    let mut seen = Seen::default();
    for (v, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        for (n, tree_type) in TREE_TYPES.into_iter().enumerate() {
            let seed = 0x5851_F42D + (v * 16 + n) as u64;
            // Every tree type is written in each way on every grove
            // version, in turn as a base Merk, a layered one and one that
            // stands alone.
            let opened = match (v + n) % 3 {
                0 => Opened::Base,
                1 => Opened::Layered,
                _ => Opened::Standalone,
            };
            // On deferred handles each read of the tree is the first read
            // of a Merk in one round.
            for (immediate, rounds) in [(false, TREE_READS), (true, 12)] {
                a_merk_costs_the_same(
                    grove_version,
                    tree_type,
                    opened,
                    immediate,
                    seed,
                    rounds,
                    &mut seen,
                );
            }
        }
    }
    // Each kind of read was charged a fetch of its own in some round, but
    // for the root hash, which reads nothing.
    let mut expected = [true; TREE_READS + KEY_READS];
    expected[TREE_READS - 1] = false;
    assert_eq!(seen.charged, expected);
    // Every operation of a batch was issued, an element moved to a longer
    // key, to a shorter one and into the place of another, an element with
    // flags among those of each direction, and the reads that keep their
    // nodes and the walk of every link met a Merk that had loaded nothing
    // but its root.
    assert_eq!(seen.ops, BTreeSet::from(OPS));
    let met = [
        seen.moved_to_a_longer_key,
        seen.moved_to_a_shorter_key,
        seen.traded_places,
        seen.flagged_to_a_longer_key,
        seen.flagged_to_a_shorter_key,
        seen.observed_cold,
        seen.walked_cold,
    ];
    assert!(met.iter().all(|met| *met >= 50), "{met:?}");
}

fn at(n: u8) -> Prefix {
    [n; 32]
}

/// A node with no child, so that a Merk of it alone is a whole tree.
#[derive(Clone, Debug)]
struct Lone {
    key: Vec<u8>,
    value: Vec<u8>,
    feature: TreeFeatureType,
}

impl Lone {
    fn node(&self) -> TreeNode {
        TreeNode::new(self.key.clone(), self.value.clone(), None, self.feature).unwrap()
    }
}

fn lone(key: &[u8], value_len: usize, feature: TreeFeatureType) -> Lone {
    Lone {
        key: key.to_vec(),
        value: vec![key.len() as u8; value_len],
        feature,
    }
}

fn plain(key: &[u8], value_len: usize) -> Lone {
    lone(key, value_len, TreeFeatureType::BasicMerkNode)
}

/// The bytes a writer says a write frees.
#[derive(Clone, Copy, Debug)]
enum Freed {
    Nothing,
    Plain(u32),
    Sectioned(u8, u32),
}

impl Freed {
    fn bytes(self) -> StorageRemovedBytes {
        match self {
            Freed::Nothing => StorageRemovedBytes::NoStorageRemoval,
            Freed::Plain(bytes) => StorageRemovedBytes::BasicStorageRemoval(bytes),
            Freed::Sectioned(epoch, bytes) => sectioned(epoch, bytes),
        }
    }
}

/// The cost a writer gives with the put of a node.
#[derive(Clone, Copy, Debug)]
enum Bill {
    /// None: a write Merk does not charge, as chunk restore makes.
    Unbilled,
    /// A new node, whose value's cost is checked against the record.
    New,
    /// An update that replaces as many bytes as it writes, checked.
    Replaced,
    /// A cost that is taken as given: added, replaced and freed bytes.
    Given(u32, u32, Freed),
    /// A checked cost that does not match the record.
    Mismatched,
    /// A put that was paid for before.
    Prepaid,
    /// A cost that is marked as paid for before and says that its value
    /// added and replaced bytes all the same.
    PrepaidGiven(u32, u32),
}

/// What a put of `node` is to pay for its value: what the storage layer
/// charges a put of its record that comes with no cost, less the stored
/// key (`cost-model.md` K1, K2).
fn paid_value_len(node: &TreeNode) -> u32 {
    let stored_key_len = HANDLE_COST_MODEL.stored_key_len(node.key().len());
    let sizes = (
        node.feature_type()
            .tree_feature_specialized_type_and_length(),
        node.child_ref_and_sum_size(true),
        node.child_ref_and_sum_size(false),
    );
    let mut unbilled = OperationCost::default();
    unbilled
        .add_key_value_storage_costs(
            stored_key_len as u32,
            node.encoding_length() as u32,
            Some(sizes),
            None,
        )
        .expect("a put with no cost of the writer's");
    let new_key = KeyValueStorageCost {
        new_node: true,
        ..Default::default()
    };
    let key_cost = (HANDLE_COST_MODEL.complete_new_key_cost(Some(new_key), stored_key_len))
        .expect("a cost stays a cost")
        .key_storage_cost
        .added_bytes;
    unbilled.storage_cost.added_bytes - key_cost
}

fn billed(node: &TreeNode, bill: Bill) -> Option<NodeWriteCost> {
    let value = |added_bytes, replaced_bytes, freed: Freed| StorageCost {
        added_bytes,
        replaced_bytes,
        removed_bytes: freed.bytes(),
    };
    let paid = paid_value_len(node);
    let storage_cost = match bill {
        Bill::Unbilled => return None,
        Bill::New | Bill::Mismatched => KeyValueStorageCost {
            value_storage_cost: value(
                paid + u32::from(matches!(bill, Bill::Mismatched)),
                0,
                Freed::Nothing,
            ),
            new_node: true,
            needs_value_verification: true,
            ..Default::default()
        },
        Bill::Replaced => KeyValueStorageCost {
            value_storage_cost: value(0, paid, Freed::Nothing),
            needs_value_verification: true,
            ..Default::default()
        },
        Bill::Given(added, replaced, freed) => KeyValueStorageCost {
            value_storage_cost: value(added, replaced, freed),
            ..Default::default()
        },
        Bill::Prepaid => KeyValueStorageCost::prepaid(),
        Bill::PrepaidGiven(added, replaced) => KeyValueStorageCost {
            value_storage_cost: value(added, replaced, Freed::Nothing),
            ..KeyValueStorageCost::prepaid()
        },
    };
    Some(NodeWriteCost {
        feature: node
            .feature_type()
            .tree_feature_specialized_type_and_length(),
        left_child: node.child_ref_and_sum_size(true),
        right_child: node.child_ref_and_sum_size(false),
        storage_cost,
    })
}

/// The cost a writer gives with a removal, or with a record that is no
/// node: bytes freed from the key and from the value.
fn freeing(key: Freed, value: Freed) -> Option<KeyValueStorageCost> {
    let freed = |freed: Freed| StorageCost {
        removed_bytes: freed.bytes(),
        ..Default::default()
    };
    Some(KeyValueStorageCost {
        key_storage_cost: freed(key),
        value_storage_cost: freed(value),
        ..Default::default()
    })
}

/// One change of a change set.
#[derive(Clone, Debug)]
enum Change {
    Put(Lone, NodeChange, Bill),
    Delete(Vec<u8>, Option<KeyValueStorageCost>),
    Root(Option<Vec<u8>>),
    PutRootKey(Vec<u8>, Option<KeyValueStorageCost>),
    DeleteRootKey(Option<KeyValueStorageCost>),
    PutAux(Vec<u8>, Vec<u8>, Option<KeyValueStorageCost>),
    DeleteAux(Vec<u8>, Option<KeyValueStorageCost>),
}

impl Change {
    fn make<C: NodeChangeSet>(self, change_set: &mut C) -> Result<(), Error> {
        match self {
            Change::Put(lone, change, bill) => {
                let node = lone.node();
                let prepared = change_set.prepare_node(&node, change);
                return change_set.put_node(&lone.key, prepared, billed(&node, bill));
            }
            Change::PutRootKey(key, cost) => return change_set.put_root_key(&key, cost),
            Change::PutAux(key, value, cost) => {
                return change_set.put_aux_record(&key, &value, cost)
            }
            Change::Delete(key, cost) => change_set.delete_node(&key, cost),
            Change::Root(key) => change_set.state_root(key.as_deref()),
            Change::DeleteRootKey(cost) => change_set.delete_root_key(cost),
            Change::DeleteAux(key, cost) => change_set.delete_aux_record(&key, cost),
        }
        Ok(())
    }
}

/// One operation of the seam.
#[derive(Clone, Debug)]
enum Step {
    Get(Vec<u8>),
    GetForRead(Vec<u8>),
    Has(Vec<u8>),
    Fetch(Vec<u8>),
    RootKey,
    Aux(Vec<u8>),
    Meta(Vec<u8>),
    SetRootKey(Option<Vec<u8>>),
    PutMeta(Vec<u8>, Vec<u8>),
    DeleteMeta(Vec<u8>),
    WriteNode(Lone, NodeChange),
    Commit(Vec<Change>),
}

type Script = Vec<(Prefix, Step)>;

/// What each step of a script cost and ended in.
type Played = Vec<(OperationCost, Ended)>;

fn run_step<'db, S: NodeStore<'db>>(store: &S, step: &Step) -> (OperationCost, Ended) {
    match step {
        Step::Get(key) => {
            let read = store.get_node(key, NO_VALUE_DEFINED_COST, version());
            let found = |node: Option<TreeNode>| Ended::Found(node.map(|node| node.encode()));
            (read.cost, outcome(read.value, found))
        }
        Step::GetForRead(key) => {
            let read = store.get_node_for_read(key);
            let found = |node: Option<crate::tree::TreeNodeInner>| {
                Ended::Found(node.map(|node| node.encode().expect("a stored node is encoded")))
            };
            (read.cost, outcome(read.value, found))
        }
        Step::Has(key) => {
            let read = store.has_node(key);
            (read.cost, outcome(read.value, Ended::Held))
        }
        Step::Fetch(key) => {
            let link = Link::Reference {
                hash: [0; 32],
                child_heights: (0, 0),
                key: key.clone(),
                aggregate_data: AggregateData::NoAggregateData,
            };
            let read = store.fetch_node(&link, NO_VALUE_DEFINED_COST.as_ref(), version());
            let found = |node: TreeNode| Ended::Found(Some(node.encode()));
            (read.cost, outcome(read.value, found))
        }
        Step::RootKey => record(store.root_key()),
        Step::Aux(key) => record(store.get_aux_record(key)),
        Step::Meta(key) => record(store.get_meta_record(key)),
        Step::SetRootKey(key) => done(store.set_root_key(key.as_deref())),
        Step::PutMeta(key, value) => done(store.put_meta_record(key, value)),
        Step::DeleteMeta(key) => done(store.delete_meta_record(key)),
        Step::WriteNode(node, change) => done(store.write_node(&node.node(), *change)),
        Step::Commit(changes) => {
            let mut change_set = store.change_set();
            let mut refused = 0;
            for change in changes {
                refused += usize::from(change.clone().make(&mut change_set).is_err());
            }
            let committed = store.commit(change_set);
            let ended = outcome(committed.value, |()| Ended::Committed { refused });
            (committed.cost, ended)
        }
    }
}

/// Runs `script`, each step on the handle `open` gives for its subtree. A
/// subtree has one handle for the whole script.
fn run_script<'db, S: NodeStore<'db>>(open: impl Fn(Prefix) -> S, script: &Script) -> Played {
    let mut handles: HashMap<Prefix, S> = HashMap::new();
    let steps = script.iter().map(|(prefix, step)| {
        let store = handles.entry(*prefix).or_insert_with(|| open(*prefix));
        run_step(store, step)
    });
    steps.collect()
}

/// What a played act is compared by: each of its steps, and then the
/// application of its batch if it staged into one.
type Act = (Played, Option<(OperationCost, Ended)>);

fn deferred_on_rocks(rocks: &TempStorage, transaction: &Tx<'_>, script: &Script) -> Act {
    let batch = StorageBatch::new();
    let open = |prefix| {
        rocks
            .get_transactional_storage_context_by_subtree_prefix(prefix, Some(&batch), transaction)
            .unwrap()
    };
    let steps = run_script(open, script);
    let applied = rocks.commit_multi_context_batch(batch, Some(transaction));
    let ended = outcome(applied.value.map_err(Error::StorageError), |()| Ended::Done);
    (steps, Some((applied.cost, ended)))
}

/// Plays `script` on LigninDB. The handles of `open` make every step but
/// a read of a root-key record, which a handle of `reader` makes that is
/// opened for that read alone: where a handle read a root-key record that
/// does not name the root of its Merk, no node of that Merk is written
/// through it, or with the batch it stages into ([Opening a Merk] in
/// `node-store.md`), and these histories keep the record as any other,
/// whatever the root of its Merk is.
fn run_script_on_lignin<'db>(
    open: impl Fn(Prefix) -> LigninNodeStore<'db>,
    reader: impl Fn(Prefix) -> LigninNodeStore<'db>,
    script: &Script,
) -> Played {
    let mut handles: HashMap<Prefix, LigninNodeStore<'db>> = HashMap::new();
    let steps = script.iter().map(|(prefix, step)| {
        if matches!(step, Step::RootKey) {
            return run_step(&reader(*prefix), step);
        }
        let store = handles.entry(*prefix).or_insert_with(|| open(*prefix));
        run_step(store, step)
    });
    steps.collect()
}

fn deferred_on_lignin(writer: &LigninWriter<'_, '_>, script: &Script) -> Act {
    let staged = LigninBatch::new();
    let open =
        |prefix| LigninNodeStore::deferred(writer, LigninSubtree::alone(prefix), Some(&staged));
    let reader = |prefix| LigninNodeStore::deferred(writer, LigninSubtree::alone(prefix), None);
    let steps = run_script_on_lignin(open, reader, script);
    let applied = staged.apply(writer);
    let ended = outcome(applied.value, |_| Ended::Done);
    (steps, Some((applied.cost, ended)))
}

fn unstaged_on_rocks(rocks: &TempStorage, transaction: &Tx<'_>, script: &Script) -> Played {
    let open = |prefix| {
        rocks
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, transaction)
            .unwrap()
    };
    run_script(open, script)
}

fn unstaged_on_lignin(writer: &LigninWriter<'_, '_>, script: &Script) -> Played {
    let open = |prefix| LigninNodeStore::deferred(writer, LigninSubtree::alone(prefix), None);
    run_script(open, script)
}

fn immediate_on_rocks(rocks: &TempStorage, transaction: &Tx<'_>, script: &Script) -> Played {
    let open = |prefix| {
        rocks
            .get_immediate_storage_context_by_subtree_prefix(prefix, transaction)
            .unwrap()
    };
    run_script(open, script)
}

fn immediate_on_lignin(writer: &LigninWriter<'_, '_>, script: &Script) -> Played {
    let open = |prefix| LigninNodeStore::immediate(writer, LigninSubtree::alone(prefix));
    run_script_on_lignin(open, open, script)
}

/// One part of a history that is played on each engine.
#[derive(Clone, Debug)]
enum Part {
    /// A script on deferred handles that stage into one batch, which is
    /// then applied.
    Deferred(Script),
    /// A script on deferred handles that were opened with no batch.
    Unstaged(Script),
    /// A script on immediate handles.
    Immediate(Script),
    /// A script whose batch the transaction does not take: on RocksDB it
    /// is applied to a transaction that only reads, and on LigninDB it
    /// names a subtree that was never entered.
    NotTaken(Script),
    /// The transaction is committed and the next one begins.
    Commit,
}

fn play_on_rocks(history: &[Part]) -> Vec<Act> {
    let rocks = TempStorage::new();
    let mut transaction = rocks.start_transaction();
    let mut acts = Vec::new();
    for part in history {
        acts.push(match part {
            Part::Deferred(script) => deferred_on_rocks(&rocks, &transaction, script),
            Part::Unstaged(script) => (unstaged_on_rocks(&rocks, &transaction, script), None),
            Part::Immediate(script) => (immediate_on_rocks(&rocks, &transaction, script), None),
            Part::NotTaken(script) => {
                deferred_on_rocks(&rocks, &rocks.start_snapshot_read_transaction(), script)
            }
            Part::Commit => {
                rocks.commit_transaction(transaction).unwrap().unwrap();
                transaction = rocks.start_transaction();
                continue;
            }
        });
    }
    acts
}

/// Plays `history` on LigninDB. `after` is given each act as it ends.
fn play_on_lignin(history: &[Part], mut after: impl FnMut(&Part, &Act)) -> Vec<Act> {
    let lignin = Lignin::new();
    let path = lignin.path();
    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut acts = Vec::new();
    for part in history {
        let act = match part {
            Part::Deferred(script) | Part::NotTaken(script) => deferred_on_lignin(&writer, script),
            Part::Unstaged(script) => (unstaged_on_lignin(&writer, script), None),
            Part::Immediate(script) => (immediate_on_lignin(&writer, script), None),
            Part::Commit => {
                writer.into_scope().merge();
                assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
                transaction = path.begin();
                writer = LigninWriter::new(transaction.scope().unwrap());
                continue;
            }
        };
        after(part, &act);
        acts.push(act);
    }
    acts
}

fn step(n: u8, step: Step) -> (Prefix, Step) {
    (at(n), step)
}

/// A commit of the Merk under `n` that is the lone node `node`.
fn put_lone(n: u8, node: &Lone, change: NodeChange, bill: Bill) -> (Prefix, Step) {
    let changes = vec![
        Change::Put(node.clone(), change, bill),
        Change::Root(Some(node.key.clone())),
    ];
    step(n, Step::Commit(changes))
}

/// A commit that removes the lone node of the Merk under `n`.
fn delete_lone(n: u8, node: &Lone, cost: Option<KeyValueStorageCost>) -> (Prefix, Step) {
    let changes = vec![Change::Delete(node.key.clone(), cost), Change::Root(None)];
    step(n, Step::Commit(changes))
}

/// Every read of the seam for `key` in the subtree `n`.
fn every_read(n: u8, key: &[u8]) -> Script {
    let key = key.to_vec();
    vec![
        step(n, Step::Get(key.clone())),
        step(n, Step::GetForRead(key.clone())),
        step(n, Step::Has(key.clone())),
        step(n, Step::Fetch(key.clone())),
        step(n, Step::RootKey),
        step(n, Step::Aux(key.clone())),
        step(n, Step::Meta(key)),
    ]
}

/// A history that makes every operation of the seam, with every kind of
/// cost a writer gives and with none, on records the committed state
/// holds, on records the transaction wrote, and on keys that hold none.
fn history() -> Vec<Part> {
    use TreeFeatureType::*;

    let a = plain(b"a", 40);
    let a_longer = plain(b"a", 900);
    let b = lone(b"bb", 3, SummedMerkNode(-70_000));
    let c = lone(b"", 300, CountedSummedMerkNode(1, 5));
    let d = plain(b"dddd", 0);
    let e = lone(
        &[9; 200],
        70,
        ProvableCountedAndProvableBigSummedMerkNode(1, -9),
    );
    let f = plain(b"f", 12);
    let g = plain(b"g", 77);
    let h = plain(b"h", 5);
    let n = plain(b"n", 64);
    let late = plain(b"late", 9);
    let z = plain(b"z", 6);
    let (k, m) = (b"k".to_vec(), b"m".to_vec());
    let key_freed = Freed::Plain(34);
    let root_cost = |old, new: &[u8]| {
        Some(KeyValueStorageCost::for_updated_root_cost(
            old,
            new.len() as u32,
        ))
    };

    // Nothing is stored yet: every read finds nothing, and the writes of
    // the batch are not read before it is applied.
    let mut first = every_read(10, &a.key);
    first.extend([
        put_lone(10, &a, NodeChange::ValueWritten, Bill::New),
        put_lone(11, &b, NodeChange::ValueWritten, Bill::New),
        put_lone(12, &c, NodeChange::ValueWritten, Bill::Unbilled),
        step(
            13,
            Step::Commit(vec![
                Change::Put(
                    d.clone(),
                    NodeChange::ValueWritten,
                    Bill::Given(40, 0, Freed::Nothing),
                ),
                Change::Root(Some(d.key.clone())),
                Change::PutRootKey(d.key.clone(), None),
                Change::PutAux(k.clone(), vec![1; 9], None),
            ]),
        ),
        step(
            14,
            Step::Commit(vec![
                Change::Put(e.clone(), NodeChange::ValueWritten, Bill::Prepaid),
                Change::Root(Some(e.key.clone())),
                Change::PutRootKey(e.key.clone(), root_cost(None, &e.key)),
                Change::PutAux(
                    k.clone(),
                    vec![2; 300],
                    freeing(Freed::Nothing, Freed::Nothing),
                ),
            ]),
        ),
        put_lone(
            15,
            &f,
            NodeChange::ValueWritten,
            Bill::Given(0, 0, Freed::Nothing),
        ),
        step(15, Step::SetRootKey(Some(f.key.clone()))),
        step(15, Step::PutMeta(m.clone(), vec![3; 9])),
        put_lone(16, &g, NodeChange::ValueWritten, Bill::New),
        put_lone(17, &h, NodeChange::ValueWritten, Bill::New),
        put_lone(23, &late, NodeChange::ValueWritten, Bill::New),
        put_lone(24, &z, NodeChange::ValueWritten, Bill::New),
        put_lone(25, &plain(b"a", 6), NodeChange::ValueWritten, Bill::New),
        step(10, Step::Has(a.key.clone())),
    ]);

    // The committed records are read, and the transaction rewrites some
    // of them and creates others. One outcome stands for a record that a
    // batch writes twice.
    let mut second: Script = [10, 11, 12, 13, 14, 15]
        .into_iter()
        .zip([&a.key, &b.key, &c.key, &d.key, &e.key, &f.key])
        .flat_map(|(n, key)| every_read(n, key))
        .collect();
    second.extend(every_read(13, &k));
    second.extend(every_read(15, &m));
    second.extend([
        put_lone(10, &a_longer, NodeChange::ValueWritten, Bill::Replaced),
        put_lone(20, &n, NodeChange::ValueWritten, Bill::New),
        put_lone(
            12,
            &c,
            NodeChange::HashOnly,
            Bill::Given(0, 77, Freed::Sectioned(4, 9)),
        ),
        put_lone(
            11,
            &b,
            NodeChange::StructureChanged,
            Bill::Given(3, 2, Freed::Plain(60)),
        ),
        step(
            15,
            Step::WriteNode(plain(b"f", 500), NodeChange::ValueWritten),
        ),
        step(13, Step::SetRootKey(Some(vec![7; 90]))),
        step(
            13,
            Step::Commit(vec![Change::PutAux(k.clone(), vec![1; 150], None)]),
        ),
        step(15, Step::PutMeta(m.clone(), vec![3; 200])),
        step(15, Step::PutMeta(b"twice".to_vec(), vec![1; 4])),
        step(15, Step::PutMeta(b"twice".to_vec(), vec![2; 44])),
        step(15, Step::DeleteMeta(b"put after".to_vec())),
        step(15, Step::PutMeta(b"put after".to_vec(), vec![5; 5])),
        step(15, Step::PutMeta(b"put before".to_vec(), vec![6; 6])),
        step(15, Step::DeleteMeta(b"put before".to_vec())),
        step(15, Step::DeleteMeta(b"never there".to_vec())),
    ]);
    // Of two removals of a record in one batch the first stands, and its
    // cost is the one charged: given in one change set, and in two.
    let costed = freeing(key_freed, Freed::Plain(9));
    second.extend([
        step(
            13,
            Step::Commit(vec![
                Change::DeleteAux(b"costed first".to_vec(), costed.clone()),
                Change::DeleteAux(b"costed first".to_vec(), None),
            ]),
        ),
        step(
            13,
            Step::Commit(vec![Change::DeleteAux(b"costed last".to_vec(), None)]),
        ),
        step(
            13,
            Step::Commit(vec![Change::DeleteAux(b"costed last".to_vec(), costed)]),
        ),
    ]);

    // Removals, with the writer's cost and with none. One with none is
    // charged from the committed record, whatever the transaction wrote.
    let third = vec![
        step(10, Step::Get(a.key.clone())),
        delete_lone(10, &a, None),
        delete_lone(20, &n, None),
        delete_lone(16, &g, None),
        delete_lone(15, &f, None),
        delete_lone(17, &h, freeing(key_freed, Freed::Plain(80))),
        delete_lone(
            11,
            &b,
            freeing(Freed::Sectioned(2, 34), Freed::Sectioned(3, 70)),
        ),
        delete_lone(12, &c, freeing(key_freed, Freed::Sectioned(1, 400))),
        step(
            13,
            Step::Commit(vec![
                Change::DeleteRootKey(None),
                Change::DeleteAux(k.clone(), None),
                Change::DeleteAux(b"never there".to_vec(), None),
            ]),
        ),
        step(
            14,
            Step::Commit(vec![
                Change::DeleteRootKey(freeing(key_freed, Freed::Plain(200))),
                Change::DeleteAux(
                    k.clone(),
                    freeing(Freed::Sectioned(1, 33), Freed::Plain(300)),
                ),
            ]),
        ),
        step(15, Step::SetRootKey(None)),
        step(15, Step::DeleteMeta(m.clone())),
    ];

    // A batch is charged by subtree and then by key. The removal in the
    // first subtree frees plain bytes and the one in the second frees
    // bytes of the owner that the first way of adding removals up drops
    // when they join plain ones, so the sum says which came first. Their
    // keys are in the other order.
    let ordered = vec![
        delete_lone(
            25,
            &plain(b"a", 6),
            freeing(Freed::Sectioned(3, 34), Freed::Sectioned(0, 60)),
        ),
        delete_lone(24, &z, freeing(key_freed, Freed::Plain(50))),
    ];

    // A put whose cost does not match its record refuses the batch. What
    // came before it in the order of a batch stays charged, and what
    // comes after it is not reached: the removal after it would load a
    // committed record.
    let refused = vec![
        step(22, Step::PutMeta(b"before".to_vec(), vec![1; 30])),
        step(22, Step::Commit(vec![Change::DeleteAux(k.clone(), None)])),
        delete_lone(23, &late, None),
        put_lone(21, &plain(b"early", 9), NodeChange::ValueWritten, Bill::New),
        put_lone(
            22,
            &plain(b"q", 50),
            NodeChange::ValueWritten,
            Bill::Mismatched,
        ),
    ];
    let after_the_refusal = vec![
        step(21, Step::Has(b"early".to_vec())),
        step(23, Step::Has(late.key.clone())),
        step(22, Step::Meta(b"before".to_vec())),
    ];

    // A batch the transaction does not take is charged its seeks and what
    // it loaded, and no storage cost.
    let not_taken = vec![
        put_lone(250, &plain(b"s", 20), NodeChange::ValueWritten, Bill::New),
        step(250, Step::PutMeta(m.clone(), vec![3; 9])),
        step(250, Step::DeleteMeta(b"gone".to_vec())),
    ];

    // A handle with no batch refuses every write and reads as any other.
    let mut unstaged = every_read(14, &e.key);
    unstaged.extend([
        put_lone(14, &e, NodeChange::ValueWritten, Bill::New),
        step(14, Step::WriteNode(e.clone(), NodeChange::HashOnly)),
        step(14, Step::SetRootKey(Some(k.clone()))),
        step(14, Step::PutMeta(m.clone(), vec![1])),
        step(14, Step::DeleteMeta(m.clone())),
    ]);

    // An immediate handle reads for nothing, writes at once, and charges
    // a commit as its change set was filled.
    let p = plain(b"p", 30);
    let p_longer = plain(b"p", 3_000);
    let mut immediate = every_read(30, &p.key);
    immediate.extend([step(
        30,
        Step::Commit(vec![
            Change::Put(p.clone(), NodeChange::ValueWritten, Bill::New),
            Change::Root(Some(p.key.clone())),
            Change::PutRootKey(p.key.clone(), None),
            Change::PutAux(k.clone(), vec![8; 8], None),
            Change::PutAux(b"billed".to_vec(), vec![8; 8], root_cost(Some(3), &k)),
        ]),
    )]);
    immediate.extend(every_read(30, &p.key));
    immediate.extend([
        put_lone(30, &p_longer, NodeChange::ValueWritten, Bill::Replaced),
        put_lone(30, &p_longer, NodeChange::HashOnly, Bill::Mismatched),
        put_lone(30, &p_longer, NodeChange::HashOnly, Bill::Unbilled),
        put_lone(30, &p_longer, NodeChange::HashOnly, Bill::Prepaid),
        step(30, Step::WriteNode(p.clone(), NodeChange::ValueWritten)),
        step(30, Step::SetRootKey(Some(vec![1; 40]))),
        step(30, Step::PutMeta(m.clone(), vec![4; 40])),
        step(30, Step::Meta(m.clone())),
        step(30, Step::DeleteMeta(m.clone())),
        step(30, Step::SetRootKey(None)),
        step(
            30,
            Step::Commit(vec![
                Change::Delete(p.key.clone(), None),
                Change::Root(None),
                Change::DeleteRootKey(None),
                Change::DeleteAux(k.clone(), None),
                Change::DeleteAux(
                    b"billed".to_vec(),
                    freeing(key_freed, Freed::Sectioned(7, 8)),
                ),
            ]),
        ),
        // Of two writes of a record in one change set of an immediate
        // handle the later stands, and each is charged as it is given: a
        // removal and then a put, and two removals with different costs.
        step(
            30,
            Step::Commit(vec![
                Change::PutAux(b"put last".to_vec(), vec![1; 12], None),
                Change::PutAux(b"gone twice".to_vec(), vec![2; 12], None),
            ]),
        ),
        step(
            30,
            Step::Commit(vec![
                Change::DeleteAux(b"put last".to_vec(), freeing(key_freed, Freed::Plain(12))),
                Change::PutAux(b"put last".to_vec(), vec![3; 30], None),
                Change::DeleteAux(b"gone twice".to_vec(), freeing(key_freed, Freed::Plain(12))),
                Change::DeleteAux(b"gone twice".to_vec(), None),
            ]),
        ),
        step(30, Step::Aux(b"put last".to_vec())),
        step(30, Step::Aux(b"gone twice".to_vec())),
        // Two commits whose removals add up otherwise by `+` than by `+=`
        // under the first arithmetic: a section of the owner that plain
        // bytes are counted to, then plain bytes.
        put_lone(31, &p, NodeChange::ValueWritten, Bill::New),
        delete_lone(31, &p, freeing(Freed::Nothing, Freed::Sectioned(0, 60))),
        put_lone(31, &p, NodeChange::ValueWritten, Bill::New),
        delete_lone(31, &p, freeing(key_freed, Freed::Plain(100))),
    ]);
    immediate.extend(every_read(30, &p.key));

    let mut last = every_read(10, &a.key);
    last.extend(every_read(20, &n.key));
    last.extend(every_read(13, &k));

    vec![
        Part::Deferred(first),
        Part::Commit,
        Part::Deferred(second),
        Part::Deferred(third),
        Part::Deferred(ordered),
        Part::Deferred(refused),
        Part::Unstaged(after_the_refusal),
        Part::NotTaken(not_taken),
        Part::Unstaged(unstaged),
        Part::Commit,
        Part::Immediate(immediate),
        Part::Unstaged(last),
    ]
}

#[test]
fn every_operation_of_the_store_costs_what_it_costs_on_rocksdb() {
    let history = history();
    let parts: Vec<&Part> = (history.iter())
        .filter(|part| !matches!(part, Part::Commit))
        .collect();
    // The two ways a plain removal and a sectioned one add up: the order
    // in which a batch is charged shows in the first.
    for arithmetic in [0, 1] {
        let _arithmetic = use_basic_sectioned_removal_addition_version(arithmetic);
        let expected = play_on_rocks(&history);
        let found = play_on_lignin(&history, |_, _| ());
        assert_eq!((found.len(), expected.len()), (parts.len(), parts.len()));
        for (n, ((found, expected), part)) in found.iter().zip(&expected).zip(&parts).enumerate() {
            let script = match part {
                Part::Deferred(script)
                | Part::Unstaged(script)
                | Part::Immediate(script)
                | Part::NotTaken(script) => script,
                Part::Commit => unreachable!("a commit is no act"),
            };
            assert_eq!(
                (found.0.len(), expected.0.len()),
                (script.len(), script.len())
            );
            for (((found, expected), step), s) in
                found.0.iter().zip(&expected.0).zip(script).zip(0..)
            {
                assert_eq!(
                    found, expected,
                    "arithmetic {arithmetic}, part {n}, step {s}: {step:?}"
                );
            }
            assert_eq!(
                found.1, expected.1,
                "arithmetic {arithmetic}, the batch of part {n}"
            );
        }

        // The history is not one of calls that all fail or all cost
        // nothing.
        let applied = |n: usize| found[n].1.clone().expect("a batch was applied");
        let first = applied(0).0;
        assert_eq!(applied(0).1, Ended::Done);
        assert!(
            first.seek_count > 12 && first.storage_cost.added_bytes > 1_000,
            "{first:?}"
        );
        let removals = applied(2).0;
        assert_eq!(applied(2).1, Ended::Done);
        assert!(removals.storage_loaded_bytes > 100, "{removals:?}");
        assert!(
            removals.storage_cost.removed_bytes.has_removal(),
            "{removals:?}"
        );
        // The two removals of the ordered batch add up to another sum in
        // the other order, under the first arithmetic.
        let (ordered, ended) = applied(3);
        assert_eq!(ended, Ended::Done);
        let mut in_the_other_order = sectioned(3, 34) + sectioned(0, 60);
        in_the_other_order += Freed::Plain(84).bytes();
        assert_eq!(
            ordered.storage_cost.removed_bytes == in_the_other_order,
            arithmetic == 1,
            "{ordered:?}"
        );
        let refused = applied(4);
        assert_eq!(refused.1, Ended::Failed("cost"));
        assert_eq!(refused.0.seek_count, 5, "{refused:?}");
        assert_eq!(refused.0.storage_loaded_bytes, 0, "{refused:?}");
        assert_eq!(refused.0.storage_cost, StorageCost::default());
        let not_taken = applied(6);
        assert_eq!(not_taken.1, Ended::Failed("storage"));
        assert!(not_taken.0.seek_count >= 4, "{not_taken:?}");
        assert_eq!(not_taken.0.storage_cost, StorageCost::default());
    }
}

/// Plays `operations` on deferred handles of RocksDB that stage into one
/// batch, which is then applied. Each script is an operation of its own:
/// the batch is told of the boundary between two of them, or, with
/// `merged`, each after the first is staged into a batch of its own that
/// is merged into the first as a later operation.
fn in_operations_on_rocks(
    rocks: &TempStorage,
    transaction: &Tx<'_>,
    operations: &[Script],
    merged: bool,
) -> Act {
    let batch = StorageBatch::new();
    let mut steps = Vec::new();
    for (n, script) in operations.iter().enumerate() {
        let apart = merged && n > 0;
        let other = StorageBatch::new();
        if !apart && n > 0 {
            batch.next_operation();
        }
        let into = if apart { &other } else { &batch };
        let open = |prefix| {
            rocks
                .get_transactional_storage_context_by_subtree_prefix(
                    prefix,
                    Some(into),
                    transaction,
                )
                .unwrap()
        };
        steps.extend(run_script(open, script));
        if apart {
            batch.merge_overwriting(other);
        }
    }
    let applied = rocks.commit_multi_context_batch(batch, Some(transaction));
    let ended = outcome(applied.value.map_err(Error::StorageError), |()| Ended::Done);
    (steps, Some((applied.cost, ended)))
}

/// [`in_operations_on_rocks`] on LigninDB.
fn in_operations_on_lignin(
    writer: &LigninWriter<'_, '_>,
    operations: &[Script],
    merged: bool,
) -> Act {
    let batch = LigninBatch::new();
    let mut steps = Vec::new();
    for (n, script) in operations.iter().enumerate() {
        let apart = merged && n > 0;
        let other = LigninBatch::new();
        if !apart && n > 0 {
            batch.next_operation();
        }
        let into = if apart { &other } else { &batch };
        let open =
            |prefix| LigninNodeStore::deferred(writer, LigninSubtree::alone(prefix), Some(into));
        let reader = |prefix| LigninNodeStore::deferred(writer, LigninSubtree::alone(prefix), None);
        steps.extend(run_script_on_lignin(open, reader, script));
        if apart {
            batch.merge_overwriting(other);
        }
    }
    let applied = batch.apply(writer);
    let ended = outcome(applied.value, |_| Ended::Done);
    (steps, Some((applied.cost, ended)))
}

/// What the application of the batch of `act` cost and ended in.
fn applied_of(act: &Act) -> (OperationCost, Ended) {
    act.1.clone().expect("the act applied a batch")
}

/// The rule of `cost-model.md` CH2 by what is charged: a batch is charged
/// for the call that stands for each key, and a cost that came with a
/// call which does not stand is neither added nor checked. Each case is
/// a batch of calls on one key and a batch of the call that stands alone,
/// on a key of the same length in another subtree: the two are charged
/// the same, on each engine, and the engines charge alike.
#[test]
fn a_batch_is_charged_for_the_call_that_stands_for_each_key() {
    let aux = |n: u8, value_len: usize, cost| {
        let put = Change::PutAux(b"k".to_vec(), vec![n; value_len], cost);
        step(n, Step::Commit(vec![put]))
    };
    let no_aux = |n: u8, cost| {
        step(
            n,
            Step::Commit(vec![Change::DeleteAux(b"k".to_vec(), cost)]),
        )
    };
    // A cost of an aux record that does not match it: the record is
    // checked against what the cost says was added and replaced (K3).
    let mismatched = |value_len: u32| {
        Some(KeyValueStorageCost {
            value_storage_cost: StorageCost {
                added_bytes: value_len + 9,
                ..Default::default()
            },
            needs_value_verification: true,
            ..Default::default()
        })
    };
    let freed_a = freeing(Freed::Plain(34), Freed::Plain(9));
    let freed_b = freeing(Freed::Sectioned(2, 34), Freed::Plain(70));
    let q = plain(b"q", 50);
    let q_again = plain(b"q", 70);

    // Each case: the operations of the batch, and the call that stands,
    // in a batch of its own.
    struct Case {
        name: &'static str,
        operations: Vec<Script>,
        stands: Script,
    }
    let case = |name, operations: Vec<Script>, stands: (Prefix, Step)| Case {
        name,
        operations,
        stands: vec![stands],
    };
    let cases = |m: u8| {
        // `m` and `m + 1` hold the batch of calls, `m + 100` and
        // `m + 101` the call that stands.
        let s = m + 100;
        vec![
            case(
                "a mismatched put of a node, and a put after it in the same operation",
                vec![vec![
                    put_lone(m, &q, NodeChange::ValueWritten, Bill::Mismatched),
                    put_lone(m, &q_again, NodeChange::ValueWritten, Bill::New),
                ]],
                put_lone(s, &q_again, NodeChange::ValueWritten, Bill::New),
            ),
            case(
                "a mismatched put of a record, and a put after it in the same operation",
                vec![vec![aux(m, 30, mismatched(30)), aux(m, 44, None)]],
                aux(s, 44, None),
            ),
            case(
                "a put, and a removal after it in the same operation",
                vec![vec![aux(m + 1, 30, None), no_aux(m + 1, freed_a.clone())]],
                aux(s + 1, 30, None),
            ),
            case(
                "a removal, and a put after it in the same operation",
                vec![vec![no_aux(m + 2, freed_a.clone()), aux(m + 2, 30, None)]],
                aux(s + 2, 30, None),
            ),
            case(
                "a mismatched put, and a removal in a later operation",
                vec![
                    vec![aux(m + 3, 30, mismatched(30))],
                    vec![no_aux(m + 3, freed_a.clone())],
                ],
                no_aux(s + 3, freed_a.clone()),
            ),
            case(
                "a put, and a removal with no cost in a later operation",
                vec![vec![aux(m + 4, 30, None)], vec![no_aux(m + 4, None)]],
                no_aux(s + 4, None),
            ),
            case(
                "a removal, and a put in a later operation",
                vec![
                    vec![no_aux(m + 5, freed_a.clone())],
                    vec![aux(m + 5, 30, None)],
                ],
                aux(s + 5, 30, None),
            ),
            case(
                "a removal, and a removal with another cost in a later operation",
                vec![
                    vec![no_aux(m + 6, freed_a.clone())],
                    vec![no_aux(m + 6, freed_b.clone())],
                ],
                no_aux(s + 6, freed_b.clone()),
            ),
            case(
                "a put, and a mismatched put in a later operation, and a put after that",
                vec![
                    vec![aux(m + 7, 30, None)],
                    vec![aux(m + 7, 31, mismatched(31)), aux(m + 7, 32, None)],
                ],
                aux(s + 7, 32, None),
            ),
        ]
    };
    for arithmetic in [0, 1] {
        let _arithmetic = use_basic_sectioned_removal_addition_version(arithmetic);
        for merged in [false, true] {
            let rocks = TempStorage::new();
            let transaction = rocks.start_transaction();
            let lignin = Lignin::new();
            let begun = lignin.path().begin();
            let writer = LigninWriter::new(begun.scope().unwrap());
            // Each case has ten subtrees of its own for its calls, and
            // ten for the call that stands.
            for (index, m) in (0..cases(0).len()).zip((0u8..).step_by(10)) {
                let case = &cases(m)[index];
                let told = format!("{}, merged {merged}, arithmetic {arithmetic}", case.name);
                let on_rocks =
                    in_operations_on_rocks(&rocks, &transaction, &case.operations, merged);
                let on_lignin = in_operations_on_lignin(&writer, &case.operations, merged);
                assert_eq!(on_lignin, on_rocks, "{told}");
                assert_eq!(applied_of(&on_rocks).1, Ended::Done, "{told}");
                let alone = [case.stands.clone()];
                let stands_on_rocks = in_operations_on_rocks(&rocks, &transaction, &alone, false);
                let stands_on_lignin = in_operations_on_lignin(&writer, &alone, false);
                assert_eq!(stands_on_lignin, stands_on_rocks, "{told}");
                assert_eq!(
                    applied_of(&on_rocks),
                    applied_of(&stands_on_rocks),
                    "{told}"
                );
                assert_ne!(applied_of(&on_rocks).0, OperationCost::default(), "{told}");
            }
            writer.into_scope().merge();
            assert!(matches!(lignin.commit(&begun), Outcome::Committed(_)));
        }
    }
    // The case that tells a cost that is not checked from one that is: the
    // mismatched put alone refuses its batch, on each engine.
    let rocks = TempStorage::new();
    let transaction = rocks.start_transaction();
    let lignin = Lignin::new();
    let begun = lignin.path().begin();
    let writer = LigninWriter::new(begun.scope().unwrap());
    let alone = [vec![aux(1, 30, mismatched(30))]];
    let on_rocks = in_operations_on_rocks(&rocks, &transaction, &alone, false);
    assert_eq!(in_operations_on_lignin(&writer, &alone, false), on_rocks);
    assert_eq!(
        applied_of(&on_rocks),
        (OperationCost::with_seek_count(1), Ended::Failed("cost"))
    );
}

/// `cost-model.md` CH3, a prepaid put: its seek is not charged, and the
/// bytes its cost names are, on each engine.
#[test]
fn a_prepaid_put_of_a_batch_is_charged_no_seek_and_the_bytes_its_cost_names() {
    let rocks = TempStorage::new();
    let transaction = rocks.start_transaction();
    let lignin = Lignin::new();
    let begun = lignin.path().begin();
    let writer = LigninWriter::new(begun.scope().unwrap());
    let node = plain(b"p", 30);
    let stored = |replaced_bytes| OperationCost {
        storage_cost: StorageCost {
            replaced_bytes,
            ..Default::default()
        },
        ..Default::default()
    };
    for (n, bill, expected) in [
        (1, Bill::Prepaid, stored(0)),
        (2, Bill::PrepaidGiven(0, 9), stored(9)),
    ] {
        let batch = [vec![put_lone(n, &node, NodeChange::ValueWritten, bill)]];
        let on_rocks = in_operations_on_rocks(&rocks, &transaction, &batch, false);
        assert_eq!(in_operations_on_lignin(&writer, &batch, false), on_rocks);
        assert_eq!(applied_of(&on_rocks), (expected, Ended::Done), "{bill:?}");
    }
}

/// `cost-model.md` CH3 and `transactions.md` RD10: a removal that came
/// with no cost is charged from the record that the committed state holds
/// when its batch is settled, not when the removal was staged. Another
/// transaction commits a longer record between the two.
#[test]
fn a_removal_with_no_cost_is_charged_from_what_is_committed_when_its_batch_is_settled() {
    use integer_encoding::VarInt;

    let short = plain(b"a", 40);
    let long = plain(b"a", 900);
    let first = vec![put_lone(10, &short, NodeChange::ValueWritten, Bill::New)];
    let rewrite = vec![put_lone(
        10,
        &long,
        NodeChange::ValueWritten,
        Bill::Replaced,
    )];
    let removal = delete_lone(10, &short, None);

    let rocks = TempStorage::new();
    let setup = rocks.start_transaction();
    deferred_on_rocks(&rocks, &setup, &first);
    rocks.commit_transaction(setup).unwrap().unwrap();
    let transaction = rocks.start_transaction();
    let batch = StorageBatch::new();
    let staged_on_rocks = {
        let handle = rocks
            .get_transactional_storage_context_by_subtree_prefix(at(10), Some(&batch), &transaction)
            .unwrap();
        run_step(&handle, &removal.1)
    };
    let beside = rocks.start_transaction();
    deferred_on_rocks(&rocks, &beside, &rewrite);
    rocks.commit_transaction(beside).unwrap().unwrap();
    let applied = rocks.commit_multi_context_batch(batch, Some(&transaction));
    let on_rocks = (
        applied.cost,
        applied.value.map_err(|error| error.to_string()),
    );

    let lignin = Lignin::new();
    let path = lignin.path();
    let commit = |script: &Script| {
        let begun = path.begin();
        let writer = LigninWriter::new(begun.scope().unwrap());
        assert_eq!(
            applied_of(&deferred_on_lignin(&writer, script)).1,
            Ended::Done
        );
        writer.into_scope().merge();
        assert!(matches!(lignin.commit(&begun), Outcome::Committed(_)));
    };
    commit(&first);
    let begun = path.begin();
    let writer = LigninWriter::new(begun.scope().unwrap());
    let batch = LigninBatch::new();
    let staged_on_lignin = {
        let subtree = LigninSubtree::alone(at(10));
        let handle = LigninNodeStore::deferred(&writer, subtree, Some(&batch));
        run_step(&handle, &removal.1)
    };
    commit(&rewrite);
    let applied = batch.apply(&writer);
    let on_lignin = (
        applied.cost,
        applied.value.map(|_| ()).map_err(|error| error.to_string()),
    );

    assert_eq!(staged_on_lignin, staged_on_rocks);
    assert_eq!(
        staged_on_rocks,
        (OperationCost::default(), Ended::Committed { refused: 0 })
    );
    assert_eq!(on_lignin, on_rocks);
    // Two seeks, the record that was committed in between loaded, and the
    // stored key and that record removed, each with its varint (D2).
    let committed = long.node().encode().len();
    assert!(committed > short.node().encode().len() + 800);
    let removed = 33 + committed + 1 + committed.required_space();
    let expected = OperationCost {
        seek_count: 2,
        storage_loaded_bytes: committed as u64,
        storage_cost: StorageCost {
            removed_bytes: StorageRemovedBytes::BasicStorageRemoval(removed as u32),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(on_rocks, (expected, Ok(())));
}

/// `cost-model.md` CH5 and CH6: batches that are settled apart, for one
/// application. Each settle charges what its batch owes at once and keeps
/// the storage cost back; the application charges what was kept back of
/// both, added in the order of the settles, if the transaction takes the
/// writes, and nothing if it does not.
#[test]
fn batches_that_are_settled_apart_are_charged_at_each_settle_and_when_they_are_taken() {
    let aux = |n: u8, key: &[u8], cost| {
        let put = Change::PutAux(key.to_vec(), vec![n; 30], cost);
        step(n, Step::Commit(vec![put]))
    };
    let no_aux = |n: u8, key: &[u8], cost| {
        step(n, Step::Commit(vec![Change::DeleteAux(key.to_vec(), cost)]))
    };
    for arithmetic in [0, 1] {
        let _arithmetic = use_basic_sectioned_removal_addition_version(arithmetic);
        for taken in [true, false] {
            // A batch that names a subtree which was never entered is not
            // taken on LigninDB, and none is by a transaction of RocksDB
            // that only reads.
            let (a, b) = if taken { (1, 2) } else { (250, 251) };
            // The first batch frees plain bytes, and the second bytes of
            // the owner that the first arithmetic drops where they join
            // plain ones: what the application charges says in which
            // order the two were added.
            let first = vec![
                aux(a, b"put", None),
                no_aux(a, b"gone", freeing(Freed::Plain(34), Freed::Plain(9))),
            ];
            let second = vec![
                no_aux(b, b"gone", freeing(Freed::Sectioned(0, 60), Freed::Nothing)),
                no_aux(b, b"never there", None),
            ];

            let rocks = TempStorage::new();
            let transaction = match taken {
                true => rocks.start_transaction(),
                false => rocks.start_snapshot_read_transaction(),
            };
            let staged = |script: &Script| {
                let batch = StorageBatch::new();
                let open = |prefix| {
                    rocks
                        .get_transactional_storage_context_by_subtree_prefix(
                            prefix,
                            Some(&batch),
                            &transaction,
                        )
                        .unwrap()
                };
                run_script(open, script);
                batch
            };
            let built = rocks.build_write_batch(staged(&first));
            let (mut write_batch, kept_back_first) = built.value.expect("the first is settled");
            let continued = rocks.continue_write_batch(&mut write_batch, staged(&second));
            let kept_back_second = continued.value.expect("the second is settled");
            let mut pending = kept_back_first.clone();
            pending += kept_back_second.clone();
            let written =
                rocks.commit_db_write_batch(write_batch, pending.clone(), Some(&transaction));
            let on_rocks = (
                [built.cost, continued.cost],
                [kept_back_first, kept_back_second.clone()],
                written.cost,
                written.value.is_ok(),
            );

            // Batches that were settled apart are applied through the
            // transaction, which makes one scope for all of them.
            let lignin = Lignin::new();
            let begun = lignin.path().begin();
            let staged = |script: &Script| {
                let batch = LigninBatch::new();
                let open = |prefix| {
                    LigninNodeStore::deferred(&begun, LigninSubtree::alone(prefix), Some(&batch))
                };
                let reader =
                    |prefix| LigninNodeStore::deferred(&begun, LigninSubtree::alone(prefix), None);
                run_script_on_lignin(open, reader, script);
                batch
            };
            let one = staged(&first).settle(&begun);
            let settled_one = one.value.expect("the first is settled");
            let two = staged(&second).settle(&begun);
            let settled_two = two.value.expect("the second is settled");
            let kept_back = [
                settled_one.pending_cost().clone(),
                settled_two.pending_cost().clone(),
            ];
            let applied = LigninSettled::apply(vec![settled_one, settled_two], &begun, &[]);
            let on_lignin = (
                [one.cost, two.cost],
                kept_back,
                applied.cost,
                applied.value.is_ok(),
            );

            let told = format!("arithmetic {arithmetic}, taken {taken}");
            assert_eq!(on_lignin, on_rocks, "{told}");
            let ([at_once_first, at_once_second], _, at_the_application, was_taken) = on_rocks;
            assert_eq!(was_taken, taken, "{told}");
            // At once: a seek for each put and each removal with a cost,
            // two for the removal with none, and no storage cost.
            assert_eq!(at_once_first, OperationCost::with_seek_count(2), "{told}");
            assert_eq!(at_once_second, OperationCost::with_seek_count(3), "{told}");
            match taken {
                true => assert_eq!(at_the_application, pending, "{told}"),
                false => assert_eq!(at_the_application, OperationCost::default(), "{told}"),
            }
            // Added in the other order, the two are another sum under the
            // first arithmetic.
            let mut in_the_other_order = kept_back_second;
            in_the_other_order += on_rocks.1[0].clone();
            assert_eq!(pending == in_the_other_order, arithmetic == 1, "{told}");
            assert!(pending.storage_cost.added_bytes > 60, "{pending:?}");
        }
    }
}

/// `cost-model.md` CH8: the charge of a call goes where its outcome goes.
/// What is taken out of a batch is charged in the batch that took it,
/// once, and not in the batch it was staged into; taken back in by a
/// merge it is charged once again; and settled and then applied it is
/// charged what the one step charges. On LigninDB a put under a subtree
/// that a later operation of the batch drops is gone with its cost: it
/// is neither charged nor checked, and its subtree is written into no
/// more.
#[test]
fn a_charge_goes_where_its_outcome_goes_and_is_gone_with_it() {
    let aux = |n: u8, key: &[u8], cost| {
        let put = Change::PutAux(key.to_vec(), vec![n; 30], cost);
        step(n, Step::Commit(vec![put]))
    };
    let no_aux = |n: u8, key: &[u8], cost| {
        step(n, Step::Commit(vec![Change::DeleteAux(key.to_vec(), cost)]))
    };
    // A cost that does not match its record (K3).
    let mismatched = Some(KeyValueStorageCost {
        value_storage_cost: StorageCost {
            added_bytes: 39,
            ..Default::default()
        },
        needs_value_verification: true,
        ..Default::default()
    });
    let q = plain(b"q", 50);
    // A put of a node whose cost frees bytes of an owner, a put of a
    // record, a removal that frees plain bytes and one with no cost: the
    // order in which they are added shows in the removed bytes under the
    // first arithmetic.
    let calls = |n: u8| -> Script {
        let freed = Freed::Sectioned(3, 20);
        vec![
            put_lone(n, &q, NodeChange::ValueWritten, Bill::Given(0, 60, freed)),
            aux(n, b"put", None),
            no_aux(n, b"gone", freeing(Freed::Plain(34), Freed::Plain(9))),
            no_aux(n, b"never there", None),
        ]
    };
    for arithmetic in [0, 1] {
        let _arithmetic = use_basic_sectioned_removal_addition_version(arithmetic);
        let rocks = TempStorage::new();
        let transaction = rocks.start_transaction();
        let lignin = Lignin::new();
        let begun = lignin.path().begin();
        let writer = LigninWriter::new(begun.scope().unwrap());
        let on_rocks = |batch: StorageBatch| {
            let applied = rocks.commit_multi_context_batch(batch, Some(&transaction));
            let ended = outcome(applied.value.map_err(Error::StorageError), |()| Ended::Done);
            (applied.cost, ended)
        };
        let on_lignin = |batch: &LigninBatch| {
            let applied = batch.apply(&writer);
            (applied.cost, outcome(applied.value, |_| Ended::Done))
        };
        let stage_on_rocks = |batch: &StorageBatch, script: &Script| {
            let open = |prefix| {
                rocks
                    .get_transactional_storage_context_by_subtree_prefix(
                        prefix,
                        Some(batch),
                        &transaction,
                    )
                    .unwrap()
            };
            run_script(open, script);
        };
        let stage_on_lignin = |batch: &LigninBatch, script: &Script| {
            let open = |prefix| {
                LigninNodeStore::deferred(&writer, LigninSubtree::alone(prefix), Some(batch))
            };
            let reader =
                |prefix| LigninNodeStore::deferred(&writer, LigninSubtree::alone(prefix), None);
            run_script_on_lignin(open, reader, script);
        };
        let nothing = (OperationCost::default(), Ended::Done);

        // The calls in a batch of their own, in other subtrees.
        let alone = [calls(100)];
        let stands = applied_of(&in_operations_on_rocks(&rocks, &transaction, &alone, false));
        let alone = [calls(101)];
        let told = format!("arithmetic {arithmetic}");
        assert_eq!(
            applied_of(&in_operations_on_lignin(&writer, &alone, false)),
            stands,
            "{told}"
        );
        assert_eq!(stands.1, Ended::Done, "{told}");
        assert!(stands.0.storage_cost.added_bytes > 0, "{stands:?}");
        assert_ne!(
            stands.0.storage_cost.removed_bytes,
            StorageRemovedBytes::NoStorageRemoval,
            "{stands:?}"
        );

        // Taken out of the batch they were staged into.
        let staged = StorageBatch::new();
        stage_on_rocks(&staged, &calls(1));
        let taken = staged.take_pending();
        assert_eq!(on_rocks(staged), nothing, "{told}");
        assert_eq!(on_rocks(taken), stands, "{told}");
        let staged = LigninBatch::new();
        stage_on_lignin(&staged, &calls(2));
        let taken = staged.take_pending();
        assert_eq!(on_lignin(&staged), nothing, "{told}");
        assert_eq!(on_lignin(&taken), stands, "{told}");
        assert_eq!(on_lignin(&taken), nothing, "{told}");

        // Taken out, and taken in again by a batch that is merged with
        // what was taken.
        let staged = StorageBatch::new();
        stage_on_rocks(&staged, &calls(3));
        let into = StorageBatch::new();
        into.merge_overwriting(staged.take_pending());
        assert_eq!(on_rocks(staged), nothing, "{told}");
        assert_eq!(on_rocks(into), stands, "{told}");
        let staged = LigninBatch::new();
        stage_on_lignin(&staged, &calls(4));
        let into = LigninBatch::new();
        into.merge_overwriting(staged.take_pending());
        assert_eq!(on_lignin(&staged), nothing, "{told}");
        assert_eq!(on_lignin(&into), stands, "{told}");

        // Settled, and then applied: what is charged at once and what is
        // held back are together what the one step charges, and the
        // application adds what was held back and nothing else.
        let staged = LigninBatch::new();
        stage_on_lignin(&staged, &calls(5));
        let settled = staged.take_pending().settle(&writer);
        let part = settled.value.expect("the batch is settled");
        let held_back = part.pending_cost().clone();
        let applied = LigninSettled::apply(vec![part], &writer, &[]);
        assert!(applied.value.is_ok(), "{told}");
        assert_eq!(applied.cost, held_back, "{told}");
        let mut both = settled.cost;
        both += held_back;
        assert_eq!(both, stands.0, "{told}");

        // A subtree that a later operation drops: the mismatched put and
        // the node under it are gone with their costs, and the batch is
        // charged for the record beside them alone.
        let staged = LigninBatch::new();
        let under = vec![
            aux(6, b"k", mismatched.clone()),
            put_lone(6, &q, NodeChange::ValueWritten, Bill::Mismatched),
            aux(7, b"k", None),
        ];
        stage_on_lignin(&staged, &under);
        staged.next_operation();
        staged.drop_subtree(&LigninSubtree::alone(at(6)));
        let settled = staged.settle(&writer);
        let part = settled.value.expect("a cost that is gone is not checked");
        let written: Vec<Prefix> = part.written().map(|subtree| subtree.prefix).collect();
        assert_eq!(written, [at(7)], "{told}");
        let mut both = settled.cost;
        both += part.pending_cost().clone();
        let beside = [vec![aux(107, b"k", None)]];
        let beside = applied_of(&in_operations_on_lignin(&writer, &beside, false));
        assert_eq!((both, Ended::Done), beside, "{told}");

        // The same puts with no drop after them refuse their batch.
        let refused = LigninBatch::new();
        stage_on_lignin(&refused, &under[..2].to_vec());
        let (cost, ended) = on_lignin(&refused);
        assert_eq!(ended, Ended::Failed("cost"), "{told}");
        assert_eq!(cost, OperationCost::with_seek_count(1), "{told}");
    }
}

/// The costs of an act, in the order they were reported.
fn costs_of(act: &Act) -> impl Iterator<Item = OperationCost> + '_ {
    let (steps, applied) = act;
    steps.iter().chain(applied).map(|(cost, _)| cost.clone())
}

/// What an act cost, added up as the ledger adds: each cost to the sum
/// before it, in order.
fn sum_of(act: &Act) -> OperationCost {
    let mut sum = OperationCost::default();
    for cost in costs_of(act) {
        sum += cost;
    }
    sum
}

#[test]
fn the_store_reports_what_the_model_hands_out_and_nothing_else() {
    // Every cost the store reports for the history is added up, part by
    // part, and compared with what the cost model handed out meanwhile. A
    // charge worked out beside the model is in the first sum only, and a
    // charge of the model that the store dropped in the second only. The
    // test asks the model for no charge itself.
    let history = history();
    for arithmetic in [0, 1] {
        let _arithmetic = use_basic_sectioned_removal_addition_version(arithmetic);
        let mut total = OperationCost::default();
        let mut ordered = 0;
        ledger::take();
        play_on_lignin(&history, |part, act| {
            let reported = sum_of(act);
            assert_eq!(
                reported,
                ledger::take(),
                "arithmetic {arithmetic}, {part:?}"
            );
            // The order of the sum is part of it: under the first
            // arithmetic some act adds up to another sum by `+`.
            let by_plus = costs_of(act).fold(OperationCost::default(), |sum, cost| sum + cost);
            ordered += usize::from(by_plus != reported);
            total += reported;
        });
        assert_eq!(ordered > 0, arithmetic == 0);
        assert!(total.seek_count > 120, "{total:?}");
        assert!(total.storage_loaded_bytes > 2_000, "{total:?}");
        assert!(total.storage_cost.added_bytes > 1_500, "{total:?}");
        assert!(total.storage_cost.replaced_bytes > 100, "{total:?}");
        assert!(total.storage_cost.removed_bytes.has_removal(), "{total:?}");
    }
}

fn seek_and_load(loaded: usize) -> OperationCost {
    OperationCost {
        seek_count: 1,
        storage_loaded_bytes: loaded as u64,
        ..Default::default()
    }
}

#[test]
fn a_fetch_is_one_seek_and_the_record_length_however_it_is_served() {
    let lignin = Lignin::new();
    let path = lignin.path();
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().unwrap());
    let mut root = None;
    let nodes: Vec<_> = (1..=31).map(|n| basic(n, &[n as u8; 300])).collect();
    commit(&writer, &ROOT, &mut root, &nodes);
    let root = root.expect("the Merk has a root");
    let engine_reads = || {
        let (keyed, followed) = reads(&transaction);
        keyed + followed
    };

    // The root has two children. Its cell holds the length of their keys
    // and not the keys, so the store reads three cells to build the node,
    // and charges the one fetch Merk made: a seek and the record length.
    let store = LigninNodeStore::deferred(&writer, ROOT, None);
    let before = engine_reads();
    let read = store.get_node(&root, NO_VALUE_DEFINED_COST, version());
    let node = read.value.unwrap().expect("the root is stored");
    assert_eq!(engine_reads() - before, 3);
    let record_len = node.encode().len();
    assert!(node.link(true).is_some() && node.link(false).is_some());
    assert_eq!(read.cost, seek_and_load(record_len));

    // The same for a read that only looks at the node, which reads one
    // cell, and for a read of the fields.
    let before = engine_reads();
    let held = store.has_node(&root);
    assert!(held.value.unwrap());
    assert_eq!(engine_reads() - before, 1);
    assert_eq!(held.cost, read.cost);
    assert_eq!(store.get_node_for_read(&root).cost, read.cost);

    // A child is fetched through its parent's link, where the parent's
    // read saw it, and costs what a lookup of its key costs.
    let link = node.link(true).expect("a left child");
    let fetched = store.fetch_node(link, NO_VALUE_DEFINED_COST.as_ref(), version());
    let child = fetched.value.expect("the child is stored");
    assert_eq!(fetched.cost, seek_and_load(child.encode().len()));
    let by_key = LigninNodeStore::deferred(&writer, ROOT, None);
    let looked_up = by_key.get_node(link.key(), NO_VALUE_DEFINED_COST, version());
    assert_eq!(looked_up.cost, fetched.cost);

    // A node that has to be read again, because its location went stale
    // between the read of its cell and of a child's, is one fetch still.
    let unsteady = Unsteady::over(&writer).stale(1);
    let store = LigninNodeStore::new(&unsteady, ROOT, Mode::Deferred(None));
    let before = engine_reads();
    let again = store.get_node(&root, NO_VALUE_DEFINED_COST, version());
    assert_eq!(
        again.value.unwrap().expect("the root").encode(),
        node.encode()
    );
    assert!(engine_reads() - before > 3);
    assert_eq!(again.cost, read.cost);

    // A read that fails is charged as a lookup that found nothing.
    let unsteady = Unsteady::over(&writer).missing(1);
    let store = LigninNodeStore::new(&unsteady, ROOT, Mode::Deferred(None));
    let given_up = store.get_node(&root, NO_VALUE_DEFINED_COST, version());
    assert!(matches!(given_up.value, Err(Error::StorageError(_))));
    assert_eq!(given_up.cost, seek_and_load(0));

    // An immediate handle is charged nothing for the same reads.
    let store = LigninNodeStore::immediate(&writer, ROOT);
    let read = store.get_node(&root, NO_VALUE_DEFINED_COST, version());
    assert!(read.value.unwrap().is_some());
    assert_eq!(read.cost, OperationCost::default());
}

#[test]
fn a_delete_with_no_cost_is_charged_from_the_committed_record() {
    use integer_encoding::VarInt;

    let committed = plain(b"a", 40);
    let rewritten = plain(b"a", 900);
    let created = plain(b"n", 64);
    let history = vec![
        Part::Deferred(vec![put_lone(
            10,
            &committed,
            NodeChange::ValueWritten,
            Bill::New,
        )]),
        Part::Commit,
        Part::Deferred(vec![
            put_lone(10, &rewritten, NodeChange::ValueWritten, Bill::Replaced),
            put_lone(20, &created, NodeChange::ValueWritten, Bill::New),
        ]),
        Part::Deferred(vec![delete_lone(10, &rewritten, None)]),
        Part::Deferred(vec![delete_lone(20, &created, None)]),
        Part::Unstaged(vec![
            step(10, Step::Has(committed.key.clone())),
            step(20, Step::Has(created.key.clone())),
        ]),
    ];
    let found = play_on_lignin(&history, |_, _| ());
    assert_eq!(found, play_on_rocks(&history));

    // Two seeks, the committed record loaded, and the stored key and that
    // record removed, each with its varint (`cost-model.md` D2).
    let removal = |record_len: usize| {
        let stored_key_len = 32 + 1;
        let removed = stored_key_len + record_len + 1 + record_len.required_space();
        (
            OperationCost {
                seek_count: 2,
                storage_loaded_bytes: record_len as u64,
                storage_cost: StorageCost {
                    removed_bytes: StorageRemovedBytes::BasicStorageRemoval(removed as u32),
                    ..Default::default()
                },
                ..Default::default()
            },
            Ended::Done,
        )
    };
    // The transaction holds the node with a value of 900 bytes when it
    // removes it. The committed state holds it with one of 40.
    let committed_len = committed.node().encode().len();
    assert!(rewritten.node().encode().len() > committed_len + 800);
    assert_eq!(found[2].1, Some(removal(committed_len)));
    // A node the transaction created is not in the committed state: an
    // empty record is removed.
    assert_eq!(found[3].1, Some(removal(0)));
    let gone = (seek_and_load(0), Ended::Held(false));
    assert_eq!(found[4].0, vec![gone.clone(), gone]);
}

#[test]
fn the_nodes_of_a_merk_removed_with_no_cost_are_charged_as_committed() {
    // A tree whose links carry aggregates, so that the record length of a
    // node depends on its children.
    let tree_type = TreeType::CountSumTree;
    let prefix = at(7);
    let subtree = LigninSubtree::alone(prefix);
    let rocks = TempStorage::new();
    let lignin = Lignin::with_stated_value_hashes();
    let path = lignin.path();
    let mut random = Random(99);
    let mut model = BTreeMap::new();
    let mut root = None;
    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut rocks_tx = rocks.start_transaction();
    let mut committed_lens = HashMap::new();

    for round in 0..6 {
        let batch = random_batch(&mut random, tree_type, &mut model, true);
        let storage_batch = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(
                prefix,
                Some(&storage_batch),
                &rocks_tx,
            )
            .unwrap();
        let staged = LigninBatch::new();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
        let (_, mut on_rocks) = open_as(context, Opened::Layered, &root, tree_type, version());
        let (_, mut on_lignin) = open_as(store, Opened::Layered, &root, tree_type, version());
        assert_eq!(apply(&mut on_lignin, &batch), apply(&mut on_rocks, &batch));
        root = on_rocks.root_key();
        drop((on_rocks, on_lignin));
        rocks
            .commit_multi_context_batch(storage_batch, Some(&rocks_tx))
            .unwrap()
            .unwrap();
        staged.apply(&writer).unwrap().unwrap();

        // The first three batches are committed. The others stay in the
        // transaction, which then holds nodes the committed state does
        // not have, and nodes with other children than it has.
        if round == 2 {
            rocks.commit_transaction(rocks_tx).unwrap().unwrap();
            rocks_tx = rocks.start_transaction();
            writer.into_scope().merge();
            assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
            transaction = path.begin();
            writer = LigninWriter::new(transaction.scope().unwrap());
            let reader = LigninNodeStore::deferred(&writer, subtree.clone(), None);
            for (key, record) in records(&reader, root.clone()) {
                committed_lens.insert(key, record.len());
            }
        }
    }

    // Every node the transaction holds is removed by its key with no
    // cost, as `Merk::clear` and the removal of a whole subtree do.
    let reader = LigninNodeStore::deferred(&writer, subtree.clone(), None);
    let held = records(&reader, root);
    let mut removals: Vec<Change> = (held.iter())
        .map(|(key, _)| Change::Delete(key.clone(), None))
        .collect();
    removals.push(Change::Root(None));
    let script = vec![(prefix, Step::Commit(removals))];
    let expected = deferred_on_rocks(&rocks, &rocks_tx, &script);
    let found = deferred_on_lignin(&writer, &script);
    assert_eq!(found, expected);

    // What was loaded is the committed record of each node that has one,
    // and not the record the transaction holds.
    let (cost, ended) = found.1.expect("the batch was applied");
    assert_eq!(ended, Ended::Done);
    let committed: usize = (held.iter())
        .filter_map(|(key, _)| committed_lens.get(key))
        .sum();
    let in_the_transaction: usize = held.iter().map(|(_, record)| record.len()).sum();
    assert_eq!(cost.seek_count as usize, 2 * held.len());
    assert_eq!(cost.storage_loaded_bytes as usize, committed);
    assert_ne!(committed, in_the_transaction);
    let created = (held.iter())
        .filter(|(key, _)| !committed_lens.contains_key(key))
        .count();
    assert!(
        created > 3 && created < held.len(),
        "{created} of {}",
        held.len()
    );
}

/// `FlatStore::clear` on a handle whose Merk has nodes removes them as
/// the records they are on RocksDB: the walk and the batch that it stages
/// into cost what they cost there, and the Merk is left with no node.
#[test]
fn a_merk_cleared_as_the_records_of_its_keyspace_costs_what_it_costs_on_rocksdb() {
    use grovedb_storage::FlatStore;

    let tree_type = TreeType::CountSumTree;
    let prefix = at(9);
    let subtree = LigninSubtree::alone(prefix);
    let rocks = TempStorage::new();
    let lignin = Lignin::with_stated_value_hashes();
    let path = lignin.path();
    let mut random = Random(41);
    let mut model = BTreeMap::new();
    let mut root = None;
    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut rocks_tx = rocks.start_transaction();

    for round in 0..6 {
        let batch = random_batch(&mut random, tree_type, &mut model, true);
        let storage_batch = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(
                prefix,
                Some(&storage_batch),
                &rocks_tx,
            )
            .unwrap();
        let staged = LigninBatch::new();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
        let (_, mut on_rocks) = open_as(context, Opened::Layered, &root, tree_type, version());
        let (_, mut on_lignin) = open_as(store, Opened::Layered, &root, tree_type, version());
        assert_eq!(apply(&mut on_lignin, &batch), apply(&mut on_rocks, &batch));
        root = on_rocks.root_key();
        drop((on_rocks, on_lignin));
        rocks
            .commit_multi_context_batch(storage_batch, Some(&rocks_tx))
            .unwrap()
            .unwrap();
        staged.apply(&writer).unwrap().unwrap();
        // The first three batches are committed, and the others stay in
        // the transaction: the walk shows the transaction's nodes, and a
        // removal is charged from the committed record.
        if round == 2 {
            rocks.commit_transaction(rocks_tx).unwrap().unwrap();
            rocks_tx = rocks.start_transaction();
            writer.into_scope().merge();
            assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
            transaction = path.begin();
            writer = LigninWriter::new(transaction.scope().unwrap());
        }
    }
    let held = records(
        &LigninNodeStore::deferred(&writer, subtree.clone(), None),
        root,
    );
    assert!(held.len() > 8, "{} nodes", held.len());

    // Twice: a Merk with nodes, and then the keyspace it leaves, which
    // has no record of either kind.
    for nodes in [held.len(), 0] {
        let storage_batch = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(
                prefix,
                Some(&storage_batch),
                &rocks_tx,
            )
            .unwrap();
        let staged = LigninBatch::new();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
        let on_rocks = FlatStore::clear(&context);
        let on_lignin = FlatStore::clear(&store);
        assert_eq!(on_lignin.cost, on_rocks.cost, "the walk of {nodes} nodes");
        // A seek to the first record, and a step from each.
        assert_eq!(on_lignin.cost.seek_count as usize, 1 + nodes);
        on_rocks.unwrap().expect("a clear on RocksDB");
        on_lignin.unwrap().expect("a clear on LigninDB");
        assert_eq!(staged.is_empty(), nodes == 0);
        drop((context, store));
        let on_rocks = rocks.commit_multi_context_batch(storage_batch, Some(&rocks_tx));
        let on_lignin = staged.apply(&writer);
        assert_eq!(
            on_lignin.cost, on_rocks.cost,
            "the batch of {nodes} removals"
        );
        on_rocks.unwrap().expect("the batch on RocksDB");
        on_lignin.unwrap().expect("the batch on LigninDB");

        let reader = LigninNodeStore::deferred(&writer, subtree.clone(), None);
        let entry = reader.entry().expect("the directory").expect("an entry");
        assert_eq!(entry.root_key, None);
        assert!(records(&reader, None).is_empty());
    }

    // A handle that does not stage removes no node so: it says that it
    // does not, and the Merk stays as it is.
    let staged = LigninBatch::new();
    let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
    let mut merk = open_as(store, Opened::Layered, &None, tree_type, version()).1;
    let batch = random_batch(&mut random, tree_type, &mut BTreeMap::new(), true);
    apply(&mut merk, &batch);
    let root = merk.root_key();
    drop(merk);
    staged.apply(&writer).unwrap().unwrap();
    assert!(root.is_some());
    for store in [
        LigninNodeStore::immediate(&writer, subtree.clone()),
        LigninNodeStore::deferred(&writer, subtree.clone(), None),
    ] {
        let refused = FlatStore::clear(&store);
        assert_eq!(refused.cost, OperationCost::default());
        let refused = refused.unwrap().expect_err("a handle that does not stage");
        assert!(
            matches!(refused, StorageError::NotSupported(_)),
            "{refused}"
        );
        let entry = store.entry().expect("the directory").expect("an entry");
        assert_eq!(entry.root_key, root);
    }
}

#[test]
fn a_removal_of_a_key_that_is_no_node_is_charged_and_changes_nothing() {
    // The repair of an indexed tree's ranking removes a row that no node of
    // the ranking's Merk links, with a cost it worked out itself, in a
    // change set that states no root (GroveDB #1063). Such a row is a
    // record under the Merk's prefix, on both engines, where a put stood
    // over a later delete of its key inside one operation (GM0). The
    // removal is first made where the key holds nothing, and then where it
    // holds such a record.
    let a = plain(b"a", 40);
    let row = plain(b"orphan", 40);
    let orphan = row.key.clone();
    let cost = freeing(Freed::Plain(39), Freed::Plain(120));
    let removal = |cost| {
        vec![step(
            10,
            Step::Commit(vec![Change::Delete(orphan.clone(), cost)]),
        )]
    };
    let mut the_tree = every_read(10, &a.key);
    the_tree.push(step(10, Step::Has(orphan.clone())));
    let charged = |seek_count, removed| OperationCost {
        seek_count,
        storage_cost: StorageCost {
            removed_bytes: StorageRemovedBytes::BasicStorageRemoval(removed),
            ..Default::default()
        },
        ..Default::default()
    };

    let rocks = TempStorage::new();
    let lignin = Lignin::new();
    let path = lignin.path();
    let first = vec![put_lone(10, &a, NodeChange::ValueWritten, Bill::New)];
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().unwrap());
    let rocks_tx = rocks.start_transaction();
    assert_eq!(
        deferred_on_lignin(&writer, &first),
        deferred_on_rocks(&rocks, &rocks_tx, &first)
    );
    writer.into_scope().merge();
    assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
    rocks.commit_transaction(rocks_tx).unwrap().unwrap();
    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut rocks_tx = rocks.start_transaction();

    // With the cost the repair gives, the removal is charged as any removal
    // with a cost is: one seek and the bytes the writer says it frees. It
    // is one write of the key in the transaction, and the tree is read as
    // before.
    let writes = transaction.stats().writes;
    let found = deferred_on_lignin(&writer, &removal(cost.clone()));
    assert_eq!(
        found,
        deferred_on_rocks(&rocks, &rocks_tx, &removal(cost.clone()))
    );
    assert_eq!(found.1, Some((charged(1, 159), Ended::Done)));
    assert_eq!(transaction.stats().writes - writes, 1);
    let read = unstaged_on_lignin(&writer, &the_tree);
    assert_eq!(read, unstaged_on_rocks(&rocks, &rocks_tx, &the_tree));
    assert_eq!(read.last(), Some(&(seek_and_load(0), Ended::Held(false))));

    // Both engines are charged the same when they hold a record under the
    // key that no node links, which is what the repair removes: a removal
    // with a cost measures nothing. The record is a node that a change set
    // puts and that the root, which the change set leaves as it is, does
    // not reach.
    let left_behind = vec![step(
        10,
        Step::Commit(vec![Change::Put(
            row.clone(),
            NodeChange::ValueWritten,
            Bill::New,
        )]),
    )];
    let record_len = row.node().encode().len() as u32;
    let held = vec![step(10, Step::Has(orphan.clone()))];
    let is_held = |held: bool| {
        let loaded = if held { record_len as usize } else { 0 };
        vec![(seek_and_load(loaded), Ended::Held(held))]
    };
    for with_cost in [true, false] {
        let planted = deferred_on_lignin(&writer, &left_behind);
        assert_eq!(
            planted,
            deferred_on_rocks(&rocks, &rocks_tx, &left_behind),
            "the put of a node that the root does not reach"
        );
        // The transaction that wrote it reads it, and so does the next.
        assert_eq!(unstaged_on_lignin(&writer, &held), is_held(true));
        assert_eq!(unstaged_on_rocks(&rocks, &rocks_tx, &held), is_held(true));
        writer.into_scope().merge();
        assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
        rocks.commit_transaction(rocks_tx).unwrap().unwrap();
        transaction = path.begin();
        writer = LigninWriter::new(transaction.scope().unwrap());
        rocks_tx = rocks.start_transaction();
        assert_eq!(unstaged_on_lignin(&writer, &held), is_held(true));
        assert_eq!(unstaged_on_rocks(&rocks, &rocks_tx, &held), is_held(true));

        let removal = removal(match with_cost {
            true => cost.clone(),
            false => None,
        });
        let removed = deferred_on_lignin(&writer, &removal);
        assert_eq!(removed, deferred_on_rocks(&rocks, &rocks_tx, &removal));
        let charge = match with_cost {
            // What it was charged where the key held nothing.
            true => charged(1, 159),
            // Removed with no cost, the record is measured where it is
            // committed: a second seek, its bytes loaded, and the stored
            // key and the record removed, each with the byte of its
            // length.
            false => OperationCost {
                storage_loaded_bytes: u64::from(record_len),
                ..charged(2, 38 + record_len + 1 + 1)
            },
        };
        assert_eq!(removed.1, Some((charge, Ended::Done)));
        assert_eq!(unstaged_on_lignin(&writer, &held), is_held(false));
        assert_eq!(unstaged_on_rocks(&rocks, &rocks_tx, &held), is_held(false));
        let read = unstaged_on_lignin(&writer, &the_tree);
        assert_eq!(read, unstaged_on_rocks(&rocks, &rocks_tx, &the_tree));
        writer.into_scope().merge();
        assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
        rocks.commit_transaction(rocks_tx).unwrap().unwrap();
        transaction = path.begin();
        writer = LigninWriter::new(transaction.scope().unwrap());
        rocks_tx = rocks.start_transaction();
    }

    // With no cost and no such record, it is charged as the removal of a
    // key the committed state lacks: two seeks, nothing loaded, and the
    // stored key and an empty record removed, each with the byte of its
    // length.
    let found = deferred_on_lignin(&writer, &removal(None));
    assert_eq!(found, deferred_on_rocks(&rocks, &rocks_tx, &removal(None)));
    assert_eq!(found.1, Some((charged(2, 38 + 1 + 1), Ended::Done)));

    // An immediate handle charges the seek, and the bytes of a cost.
    let both: Script = [removal(cost), removal(None)].concat();
    let found = immediate_on_lignin(&writer, &both);
    assert_eq!(found, immediate_on_rocks(&rocks, &rocks_tx, &both));
    let taken = Ended::Committed { refused: 0 };
    let none_removed = OperationCost::with_seek_count(1);
    assert_eq!(
        found,
        [(charged(1, 159), taken.clone()), (none_removed, taken)]
    );

    // What the transaction commits is the tree it had.
    assert_eq!(
        unstaged_on_lignin(&writer, &the_tree),
        unstaged_on_rocks(&rocks, &rocks_tx, &the_tree)
    );
    writer.into_scope().merge();
    assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
    assert_eq!(lignin.root_in_directory(at(10)), Some(a.key));
}

#[test]
fn a_node_that_has_no_record_length_is_not_written() {
    use integer_encoding::VarInt;

    let lignin = Lignin::new();
    let path = lignin.path();
    let transaction = path.begin();
    let writer = LigninWriter::new(transaction.scope().unwrap());
    // A link to a child whose key is longer than a link can say has no
    // encoding, so the node has no record to measure.
    let unencodable = Link::Reference {
        hash: [3; 32],
        child_heights: (1, 0),
        key: vec![1; 256],
        aggregate_data: AggregateData::NoAggregateData,
    };
    let overlong = TreeNode::from_fields(
        be(2),
        b"value".to_vec(),
        [7; 32],
        Some(unencodable),
        None,
        TreeFeatureType::BasicMerkNode,
    )
    .unwrap();
    // A link to a child that is modified and not committed has no encoding
    // either, and no hash. Its node has the record length of the node once
    // the hash is made, and is written with the hash left to the engine,
    // in a change set that writes the child as well
    // (`store::lignin::hash`). By itself it is refused too: by
    // `write_node`, and by the commit of the change set that took it.
    let leaf = |n: u64| {
        TreeNode::new(
            be(n),
            b"value".to_vec(),
            None,
            TreeFeatureType::BasicMerkNode,
        )
        .unwrap()
    };
    let uncommitted = leaf(2).attach(true, Some(leaf(1))).unwrap();
    assert!(uncommitted.link(true).is_some_and(Link::is_modified));
    // M2 of a put of that node: a seek, and the stored key and the record
    // added, each with its varint. The record is the one the node has once
    // its child is hashed.
    let hashed = Link::Reference {
        hash: [3; 32],
        child_heights: (0, 0),
        key: be(1),
        aggregate_data: AggregateData::NoAggregateData,
    };
    let hashed = TreeNode::from_fields(
        be(2),
        b"value".to_vec(),
        [7; 32],
        Some(hashed),
        None,
        TreeFeatureType::BasicMerkNode,
    )
    .unwrap();
    let record_len = crate::cost_model::node_record_len(HANDLE_COST_MODEL, &hashed).unwrap();
    let stored_key_len = HANDLE_COST_MODEL.stored_key_len(uncommitted.key().len());
    let added =
        stored_key_len + stored_key_len.required_space() + record_len + record_len.required_space();
    let put_charge = OperationCost {
        seek_count: 1,
        storage_cost: StorageCost {
            added_bytes: added as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let nothing = OperationCost::default();

    let staged = LigninBatch::new();
    for (store, immediate) in [
        (
            LigninNodeStore::deferred(&writer, ROOT, Some(&staged)),
            false,
        ),
        (LigninNodeStore::immediate(&writer, ROOT), true),
    ] {
        let written = store.write_node(&overlong, NodeChange::ValueWritten);
        assert_eq!(written.cost, OperationCost::default());
        assert!(matches!(written.value, Err(Error::EdError(_))));
        let written = store.write_node(&uncommitted, NodeChange::ValueWritten);
        assert_eq!(written.cost, OperationCost::default());
        assert!(matches!(written.value, Err(Error::StorageError(_))));

        let mut change_set = store.change_set();
        let prepared = change_set.prepare_node(&overlong, NodeChange::ValueWritten);
        let put = change_set.put_node(overlong.key(), prepared, None);
        assert!(matches!(put, Err(Error::EdError(_))));
        let committed = store.commit(change_set);
        assert_eq!(committed.cost, OperationCost::default());
        committed.value.expect("a change set with nothing in it");

        let mut change_set = store.change_set();
        let prepared = change_set.prepare_node(&uncommitted, NodeChange::ValueWritten);
        let put = change_set.put_node(uncommitted.key(), prepared, None);
        put.expect("a node whose child is modified is taken");
        let committed = store.commit(change_set);
        assert!(matches!(committed.value, Err(Error::StorageError(_))));
        // The put was charged as it joined the change set of an immediate
        // handle. A deferred one is charged when its batch is applied.
        let charged = if immediate { &put_charge } else { &nothing };
        assert_eq!(&committed.cost, charged);
    }
    assert!(staged.is_empty());
    assert_eq!(transaction.stats().writes, 0);
}

/// What a conversion to a 128-bit sum ended in: the tree type, the root
/// hash and the root key it left, or the refusal.
type Converted = Result<(TreeType, [u8; 32], Option<Vec<u8>>), Ended>;

/// Converts `merk` as a client whose values decide nothing of what a node
/// contributes, and returns the Merk if it was converted.
fn convert_as_a_client<'db, S: NodeStore<'db>>(
    merk: Merk<S>,
    grove_version: &GroveVersion,
) -> (OperationCost, Option<Merk<S>>, Converted) {
    let node_type = merk.tree_type.inner_node_type();
    let converted = merk.convert_to_big_sum_tree(
        &|_key, _value, _widened| Ok(()),
        &|key, value| stored_cost(key, value, node_type),
        VALUE_DEFINED_COST.as_ref(),
        grove_version,
    );
    match converted.value {
        Ok(merk) => {
            let left = (merk.tree_type, merk.root_hash().unwrap(), merk.root_key());
            (converted.cost, Some(merk), Ok(left))
        }
        Err(error) => (converted.cost, None, Err(failed(error))),
    }
}

/// The same Merk on RocksDB and on LigninDB is converted to the tree type
/// with a 128-bit sum (GroveDB #1063): every node is written again with a
/// wider feature and wider aggregates in its links, and no value changes.
/// The conversion, the batch it stages and what is read afterwards cost
/// the same on both, and LigninDB writes no value. `nodes_of` is the tree
/// type whose features the nodes of the Merk carry.
fn a_conversion_costs_the_same(
    grove_version: &GroveVersion,
    (tree_type, nodes_of): (TreeType, TreeType),
    immediate: bool,
    seed: u64,
) -> bool {
    let at = |what: &str| {
        format!(
            "{what}: grove version {}, {tree_type:?}, immediate {immediate}, seed {seed}",
            grove_version.protocol_version
        )
    };
    let _arithmetic = use_basic_sectioned_removal_addition_version(
        grove_version
            .grovedb_versions
            .storage_costs
            .add_basic_storage_removal_to_sectioned_storage_removal,
    );
    let prefix = [7; 32];
    let subtree = LigninSubtree::alone(prefix);
    let opened = Opened::Layered;
    let rocks = TempStorage::new();
    let lignin = Lignin::with_stated_value_hashes();
    let path = lignin.path();
    let mut random = Random(seed);
    let mut model = BTreeMap::new();
    let mut seen = Seen::default();
    let keys = [3, 40, 77, 110].map(place);
    let turn = seed as usize;

    if immediate {
        let rocks_tx = rocks.start_transaction();
        let context = rocks
            .get_immediate_storage_context_by_subtree_prefix(prefix, &rocks_tx)
            .unwrap();
        let transaction = path.begin();
        let writer = LigninWriter::new(transaction.scope().unwrap());
        let store = LigninNodeStore::immediate(&writer, subtree);
        let (_, mut on_rocks) = open_as(context, opened, &None, tree_type, grove_version);
        let (_, mut on_lignin) = open_as(store, opened, &None, tree_type, grove_version);
        for _ in 0..3 {
            let (batch, moved) = mixed_batch(&mut random, nodes_of, &mut model, &mut seen);
            let expected = write_as_a_client(
                &mut on_rocks,
                &batch,
                &moved,
                &[],
                &mut seen.ops,
                grove_version,
            );
            let found = write_as_a_client(
                &mut on_lignin,
                &batch,
                &moved,
                &[],
                &mut seen.ops,
                grove_version,
            );
            assert_eq!(found, expected, "{}", at("a batch before the conversion"));
            assert_eq!(
                found.last().map(|(_, ended)| ended.as_str()),
                Some("Done"),
                "{}",
                at("a batch before the conversion")
            );
        }
        assert!(
            on_rocks.root_key().is_some(),
            "{}",
            at("the tree to convert")
        );
        let (expected_cost, on_rocks, expected) = convert_as_a_client(on_rocks, grove_version);
        let (cost, on_lignin, found) = convert_as_a_client(on_lignin, grove_version);
        assert_eq!(found, expected, "{}", at("the conversion"));
        assert_eq!(cost, expected_cost, "{}", at("the cost of the conversion"));
        let (Some(on_rocks), Some(on_lignin)) = (on_rocks, on_lignin) else {
            return false;
        };
        // The conversion stated the Merk anew in the subtree directory
        // (`NodeStore::state_tree_type`), at once on a handle that writes
        // at once.
        let wide = on_lignin.tree_type;
        let entry = on_lignin.storage.entry().unwrap();
        let entry = entry.expect("the Merk is entered");
        assert_eq!(
            entry.tree_type().unwrap(),
            wide,
            "{}",
            at("the tree type in the directory")
        );
        assert_eq!(
            read_as_a_client(&on_lignin, &keys, turn, grove_version),
            read_as_a_client(&on_rocks, &keys, turn, grove_version),
            "{}",
            at("the reads of the converted tree")
        );
        let root = on_rocks.root_key();
        assert_same_records(
            &records(&on_lignin.storage, root.clone()),
            &records(&on_rocks.storage, root),
            &at("the converted tree"),
        );
        return true;
    }

    let mut root: Option<Vec<u8>> = None;
    let mut transaction = path.begin();
    let mut writer = LigninWriter::new(transaction.scope().unwrap());
    let mut rocks_tx = rocks.start_transaction();
    // The first two batches are committed and the third is not, so the
    // conversion meets nodes of the committed state and nodes that the
    // transaction wrote.
    for round in 0..3 {
        let (batch, moved) = mixed_batch(&mut random, nodes_of, &mut model, &mut seen);
        let storage_batch = StorageBatch::new();
        let context = rocks
            .get_transactional_storage_context_by_subtree_prefix(
                prefix,
                Some(&storage_batch),
                &rocks_tx,
            )
            .unwrap();
        let staged = LigninBatch::new();
        let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
        let (_, mut on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
        let (_, mut on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
        let expected = write_as_a_client(
            &mut on_rocks,
            &batch,
            &moved,
            &[],
            &mut seen.ops,
            grove_version,
        );
        let found = write_as_a_client(
            &mut on_lignin,
            &batch,
            &moved,
            &[],
            &mut seen.ops,
            grove_version,
        );
        assert_eq!(found, expected, "{}", at("a batch before the conversion"));
        assert_eq!(
            found.last().map(|(_, ended)| ended.as_str()),
            Some("Done"),
            "{}",
            at("a batch before the conversion")
        );
        root = on_rocks.root_key();
        drop((on_rocks, on_lignin));
        let expected = rocks.commit_multi_context_batch(storage_batch, Some(&rocks_tx));
        let found = staged.apply(&writer);
        assert_eq!(found.cost, expected.cost, "{}", at("a batch applied"));
        (expected.value).expect("the batch is applied on RocksDB");
        found.value.expect("the batch is applied");
        if round == 1 {
            rocks.commit_transaction(rocks_tx).unwrap().unwrap();
            rocks_tx = rocks.start_transaction();
            writer.into_scope().merge();
            assert!(matches!(lignin.commit(&transaction), Outcome::Committed(_)));
            transaction = path.begin();
            writer = LigninWriter::new(transaction.scope().unwrap());
        }
    }

    let storage_batch = StorageBatch::new();
    let context = rocks
        .get_transactional_storage_context_by_subtree_prefix(
            prefix,
            Some(&storage_batch),
            &rocks_tx,
        )
        .unwrap();
    let staged = LigninBatch::new();
    let store = LigninNodeStore::deferred(&writer, subtree.clone(), Some(&staged));
    let (_, on_rocks) = open_as(context, opened, &root, tree_type, grove_version);
    let (_, on_lignin) = open_as(store, opened, &root, tree_type, grove_version);
    let (expected_cost, on_rocks, expected) = convert_as_a_client(on_rocks, grove_version);
    let (cost, on_lignin, found) = convert_as_a_client(on_lignin, grove_version);
    assert_eq!(found, expected, "{}", at("the conversion"));
    assert_eq!(cost, expected_cost, "{}", at("the cost of the conversion"));
    // The conversion staged, in the batch that writes the nodes of the
    // wide tree, the statement of the Merk anew in the subtree directory
    // (`NodeStore::state_tree_type`). That is no write of a record: the
    // batch is charged what it is charged on RocksDB.
    drop((on_rocks, on_lignin));
    let expected = rocks.commit_multi_context_batch(storage_batch, Some(&rocks_tx));
    let read_before = reads(&transaction);
    let applied = staged.apply(&writer);
    let read_after = reads(&transaction);
    assert_eq!(
        applied.cost,
        expected.cost,
        "{}",
        at("the batch of the conversion")
    );
    (expected.value).expect("the batch of the conversion is applied on RocksDB");
    let applied = applied
        .value
        .expect("the batch of the conversion is applied");
    let Ok((wide, _, root)) = found else {
        return false;
    };

    // Every node was written, as on RocksDB, and no value was: the store
    // held the bytes of each.
    let context = rocks
        .get_transactional_storage_context_by_subtree_prefix(prefix, None, &rocks_tx)
        .unwrap();
    let store = LigninNodeStore::deferred(&writer, subtree.clone(), None);
    let stored = records(&context, root.clone());
    assert_same_records(
        &records(&store, root.clone()),
        &stored,
        &at("the converted tree"),
    );
    // The directory names the wide tree, with the root the Merk has.
    let entry = store.entry().unwrap().expect("the Merk is entered");
    assert_eq!(
        (entry.tree_type().unwrap(), entry.root_key),
        (wide, root.clone()),
        "{}",
        at("the entry of the converted tree")
    );
    let nodes = stored.len();
    assert_eq!(
        (applied.values_written, applied.values_kept),
        (0, nodes),
        "{}",
        at("the values of the converted tree")
    );
    // What keeping them took: one read of each node, where the conversion
    // had seen it, with the bytes of its value. No key was looked up, and
    // none of it is in the cost.
    assert_eq!(
        (read_after.0 - read_before.0, read_after.1 - read_before.1),
        (0, nodes as u64),
        "{}",
        at("the reads that kept the values")
    );
    // The batch was one put for each node, and each grew by 8 bytes for
    // the wider feature of its own and by 8 for the wider aggregate in its
    // parent's link, and by one more where the length of its cost takes
    // another byte to say.
    let growth = expected.cost.storage_cost.added_bytes as usize;
    assert_eq!(expected.cost.seek_count as usize, nodes);
    assert!(
        nodes > 0 && (16 * nodes..=17 * nodes).contains(&growth),
        "{growth} bytes added to {nodes} nodes"
    );
    let (expected, on_rocks) = open_as(context, opened, &root, wide, grove_version);
    let (cost, on_lignin) = open_as(store, opened, &root, wide, grove_version);
    assert_eq!(cost, expected, "{}", at("the open of the converted tree"));
    assert_eq!(
        read_as_a_client(&on_lignin, &keys, turn, grove_version),
        read_as_a_client(&on_rocks, &keys, turn, grove_version),
        "{}",
        at("the reads of the converted tree")
    );
    true
}

#[test]
fn a_conversion_to_a_big_sum_tree_costs_what_it_costs_on_rocksdb() {
    // The primary of an indexed tree is a Merk with the nodes of the tree
    // it mirrors. The rows of its rankings are nodes of other Merks, which
    // GroveDB removes and puts under wider keys.
    let indexed = [
        (TreeType::ProvableSumIndexedTree, TreeType::ProvableSumTree),
        (
            TreeType::ProvableCountProvableSumIndexedTree,
            TreeType::ProvableCountProvableSumTree,
        ),
    ];
    let tree_types: Vec<_> = (TREE_TYPES.into_iter())
        .map(|tree_type| (tree_type, tree_type))
        .chain(indexed)
        .collect();
    let mut converted = Vec::new();
    for (v, grove_version) in GROVE_VERSIONS.iter().enumerate() {
        for (n, tree_type) in tree_types.iter().enumerate() {
            let seed = 0x2545_F491 + (v * 16 + n) as u64;
            for immediate in [false, true] {
                if a_conversion_costs_the_same(grove_version, *tree_type, immediate, seed) {
                    converted.push((v + 1, tree_type.0, immediate));
                }
            }
        }
    }
    // The grove version that has the conversion converts each of the seven
    // tree types that keep a 64-bit sum, in both ways of writing. Every
    // other conversion is refused, on both engines alike.
    let narrow = [
        TreeType::SumTree,
        TreeType::CountSumTree,
        TreeType::ProvableCountSumTree,
        TreeType::ProvableSumTree,
        TreeType::ProvableCountProvableSumTree,
        TreeType::ProvableSumIndexedTree,
        TreeType::ProvableCountProvableSumIndexedTree,
    ];
    let expected: Vec<_> = (narrow.into_iter())
        .flat_map(|tree_type| [(5, tree_type, false), (5, tree_type, true)])
        .collect();
    assert_eq!(converted, expected);
}
