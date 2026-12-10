//! The estimates of an append to a tree that keeps its data flat, where the
//! append stops at the tree: a grove version whose writes stop at stop
//! points (`docs/lignindb/cost-model.md`, ES2 and section 16.9, item 10).
//!
//! On the grove versions that carry to the root, and under an indexed tree
//! on every one, the estimate of an append is the append's own work and the
//! replacement of the tree's element in one sum (`GroveOp::average_case_cost`
//! and `GroveOp::worst_case_cost`). Where the append stops at the tree, the
//! element is rewritten by a finalize, whose estimate has it (ES3), and the
//! read of the element before the append is the open of the tree, which is
//! charged nothing (SP2). So the estimate here is the append's own work: the
//! handle of the tree, the records it writes and reads beside the element,
//! and its hashes.
//!
//! For a bulk append tree, a dense tree, a commitment tree and a private
//! document store it is the model that the arm of that kind adds to the
//! replacement of the element, less the read of the element, and with two
//! things those models leave to the room that the replacement of the
//! element has: the prefix of the tree's handle (P1), and for a bulk append
//! tree the state root that a batch works out once more when it has
//! appended.
//!
//! An MMR has a model of its own here. The one of the arm has a leaf and an
//! internal node at their values' lengths, and the read of one node: it has
//! no bytes for the keys the nodes are put under, and no read of the peaks
//! that the root is bagged from, so it is short of an append into an empty
//! MMR. The average case here is an append that merges once into an MMR
//! whose root is bagged from two peaks, and the worst case one that merges
//! 64 times, the most a count of 64 bits allows, into one of 64 peaks.

use std::collections::{BTreeMap, BTreeSet};

use grovedb_costs::{
    storage_cost::{removal::StorageRemovedBytes, StorageCost},
    OperationCost,
};
use grovedb_merk::{
    cost_model::storage_cost_model, estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE,
    tree_type::TreeType,
};
use grovedb_storage::worst_case_costs::{get_storage_context_cost, WorstKeyLength};
use grovedb_version::{error::GroveVersionError, version::GroveVersion};
use integer_encoding::VarInt;

use crate::{
    batch::{key_info::KeyInfo, GroveOp, KeyInfoPath, NonMerkTreeMeta},
    estimated_costs::add_in_full,
    Error,
};

/// The bytes of an internal node of an MMR: a flag and a hash.
const MMR_INTERNAL_NODE_SIZE: u32 = 33;

/// The bytes of a leaf of an MMR over its value: a flag, a hash and the
/// length of the value.
const MMR_LEAF_NODE_OVERHEAD: u32 = 37;

/// The merges of a push into an MMR in the average case: half the counts
/// of leaves end in a one, a quarter in two.
const MMR_AVERAGE_MERGES: u32 = 1;

/// The peaks of an MMR in the average case. They grow with the MMR, which
/// an estimate is not told: two are taken.
const MMR_AVERAGE_PEAKS: u32 = 2;

/// The most internal nodes one push into an MMR writes, and the most peaks
/// an MMR has: one for each bit of a count of leaves.
const MMR_MOST_MERGES: u32 = 64;

/// What one push into an MMR is estimated at, beside the root, which a
/// batch asks for once when it has pushed ([`mmr_root`]): it writes its
/// leaf and `merges` internal nodes, and reads the node beside each merge.
/// A put adds the bytes of its value and of its key under the prefix of the
/// tree, with their lengths (`PER_PUT_OVERHEAD`). The node beside the first
/// merge is a leaf, taken at `longest_leaf` bytes or at the length of the
/// leaf pushed where that is longer; the others are internal nodes. It
/// hashes its leaf and each merge.
fn mmr_push(value_len: usize, merges: u32, longest_leaf: u32) -> OperationCost {
    let leaf = MMR_LEAF_NODE_OVERHEAD.saturating_add(length_of(value_len));
    let internal_put = MMR_INTERNAL_NODE_SIZE + super::PER_PUT_OVERHEAD;
    let loaded = match merges {
        0 => 0,
        merges => {
            u64::from(longest_leaf.max(leaf))
                + u64::from(MMR_INTERNAL_NODE_SIZE) * u64::from(merges - 1)
        }
    };
    OperationCost {
        seek_count: 1u32.saturating_add(merges.saturating_mul(2)),
        storage_cost: StorageCost {
            added_bytes: leaf
                .saturating_add(super::PER_PUT_OVERHEAD)
                .saturating_add(internal_put.saturating_mul(merges)),
            replaced_bytes: 0,
            removed_bytes: StorageRemovedBytes::NoStorageRemoval,
        },
        storage_loaded_bytes: loaded,
        hash_node_calls: 1u32.saturating_add(merges),
        sinsemilla_hash_calls: 0,
    }
}

/// The root of an MMR of `peaks` peaks, which a batch asks for once for a
/// tree when it has pushed: the read of each peak, and their hash into
/// one, a call for each peak but the first. A peak is an internal node,
/// but the last, which is the leaf that was pushed last where that push
/// merged nothing: `a_leaf_among_them` is its length where the estimate has
/// one of the peaks be a leaf, and nothing where it has none.
fn mmr_root(peaks: u32, a_leaf_among_them: u32) -> OperationCost {
    let internal = match a_leaf_among_them {
        0 => peaks,
        _ => peaks.saturating_sub(1),
    };
    OperationCost {
        seek_count: peaks,
        storage_loaded_bytes: u64::from(a_leaf_among_them)
            + u64::from(MMR_INTERNAL_NODE_SIZE) * u64::from(internal),
        hash_node_calls: peaks.saturating_sub(1),
        ..Default::default()
    }
}

/// A length in the 32 bits a cost counts bytes in: one that does not fit is
/// taken at the most they hold, as the sums beside it are.
fn length_of(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// The key of the tree that a keyless append is filed under `filed` for an
/// estimate, as long as the key of the tree is given to be: the key
/// itself where its bytes are that long, and a key of that length with the
/// bytes for its name otherwise.
pub(in crate::batch) fn key_of_the_appended_tree(filed: &KeyInfo) -> KeyInfo {
    let bytes = crate::batch::batch_structure::keyless_op_tree_key(filed)
        .map_or_else(|| filed.as_slice().to_vec(), <[u8]>::to_vec);
    match bytes.len() == usize::from(filed.max_length()) {
        true => KeyInfo::KnownKey(bytes),
        false => KeyInfo::MaxKeySize {
            unique_id: bytes,
            max_size: filed.max_length(),
        },
    }
}

/// The entries of the primary of an indexed tree whose rows a batch writes
/// again, by the operations of the level of the primary, on a grove
/// version whose writes stop: an entry for each operation that can change
/// what an entry counts or sums, and one for each tree that an append of
/// the level appends to. An append that the batch has taken out of its
/// level is in it by the carry of its tree. One that is still there is in
/// a level the batch carries itself, having an operation at an element
/// above it: the batch writes the new root of the tree into its element,
/// which is the entry, and the rows of the entry with it.
pub(in crate::batch) fn entries_whose_rows_are_written(
    ops: &BTreeMap<KeyInfo, GroveOp>,
) -> BTreeSet<KeyInfo> {
    ops.iter()
        .filter_map(|(key, op)| match op.appended_tree_type() {
            Some(_) => Some(key_of_the_appended_tree(key)),
            None => op.can_mutate_child_count().then(|| key.clone()),
        })
        .collect()
}

/// P1: the prefix of the handle of the tree at `tree_path`, which an append
/// opens to write its records.
fn handle_of_the_tree(tree_path: &KeyInfoPath, grove_version: &GroveVersion) -> OperationCost {
    get_storage_context_cost(storage_cost_model(grove_version), tree_path.as_vec())
}

/// What the models of the appends have for the read of the tree's element
/// before the append, with no flags on the element: its seek, and the bytes
/// of its fixed fields and of its node.
fn read_of_the_element() -> OperationCost {
    OperationCost {
        seek_count: 1,
        storage_loaded_bytes: u64::from(super::CT_ELEMENT_LOAD_BASE),
        ..Default::default()
    }
}

/// `model`, which was made for an element with no flags, less the read of
/// the element.
fn less_the_read_of_the_element(mut model: OperationCost) -> Result<OperationCost, Error> {
    let read = read_of_the_element();
    let short = || {
        Error::CorruptedCodeExecution(
            "the model of an append has less than the read of the element of its tree",
        )
    };
    model.seek_count = model
        .seek_count
        .checked_sub(read.seek_count)
        .ok_or_else(short)?;
    model.storage_loaded_bytes = model
        .storage_loaded_bytes
        .checked_sub(read.storage_loaded_bytes)
        .ok_or_else(short)?;
    Ok(model)
}

/// `model`, which was made at the longest epoch, where the model of the
/// buffer is at its most, with the share of a compaction that the smallest
/// epoch has, where that share is at its most: its hashes and its seeks.
/// The two are taken each at its own worst, as the bytes a compaction adds
/// already are.
fn with_the_compaction_of_the_smallest_epoch(mut model: OperationCost) -> OperationCost {
    let power = super::PHYSICAL_MAX_CHUNK_POWER;
    model.hash_node_calls = model.hash_node_calls.saturating_add(
        grovedb_bulk_append_tree::max_amortized_compaction_hashes()
            .saturating_sub(grovedb_bulk_append_tree::amortized_compaction_hashes(power)),
    );
    model.seek_count = model.seek_count.saturating_add(
        grovedb_bulk_append_tree::max_amortized_compaction_seeks()
            .saturating_sub(grovedb_bulk_append_tree::amortized_compaction_seeks(power)),
    );
    model
}

/// The model of the commitment tree's append that `version` selects: one
/// that stops is estimated by the model of the append as it is built from
/// grove version 4, and by no other.
fn commitment_tree_model(method: &str, version: u16) -> Result<(), Error> {
    match version {
        1 => Ok(()),
        version => Err(Error::VersionError(
            GroveVersionError::UnknownVersionMismatch {
                method: method.to_string(),
                known_versions: vec![1],
                received: version,
            },
        )),
    }
}

/// What an estimate says where the layer of a tree whose append it sizes by
/// its epoch is not declared with it.
fn undeclared(op: &str, tree_type: &str) -> Error {
    Error::PathNotFoundInCacheForEstimatedCosts(format!(
        "{op} estimation requires the tree's own layer declared with \
         TreeType::{tree_type}(chunk_power) in the estimated layer information"
    ))
}

impl GroveOp {
    /// The carry of the tree that the operation appends to into its
    /// element, as a batch makes it where the tree does not stop at itself:
    /// under an indexed tree, where the element is an entry whose rows
    /// follow it. The estimate of a batch has the append's own work beside
    /// it. `chunk_power` is the epoch, or for a dense tree the height, that
    /// the layer of the tree declares; the counts are of no weight in an
    /// estimate.
    pub(in crate::batch) fn carry_of_an_append(&self, chunk_power: Option<u8>) -> Option<GroveOp> {
        let chunk_power = chunk_power.unwrap_or(0);
        let meta = match self {
            GroveOp::MmrTreeAppend { .. } => NonMerkTreeMeta::MmrTree { mmr_size: 0 },
            GroveOp::BulkAppend { .. } => NonMerkTreeMeta::BulkAppendTree {
                total_count: 0,
                chunk_power,
            },
            GroveOp::DenseTreeInsert { .. } => NonMerkTreeMeta::DenseTree {
                count: 0,
                height: chunk_power,
            },
            GroveOp::CommitmentTreeInsert { .. } => NonMerkTreeMeta::CommitmentTree {
                total_count: 0,
                chunk_power,
            },
            GroveOp::PrivateDocumentStoreInsert { entry } => {
                NonMerkTreeMeta::PrivateDocumentStore {
                    total_count: 0,
                    entry_size: length_of(entry.len()),
                    chunk_power,
                }
            }
            _ => return None,
        };
        Some(GroveOp::ReplaceNonMerkTreeRoot {
            hash: [0u8; 32],
            meta,
        })
    }

    /// The average case of an append whose tree is carried into its
    /// element by the batch: the append's own work
    /// ([`Self::average_case_append_that_stops`]) and the read of the
    /// element before it, which is charged as a read where the tree does
    /// not stop at itself, with `host_flags` bytes of flags. The open of
    /// the Merk the element is read in is its caller's to add, and the
    /// carry is estimated in its level ([`Self::carry_of_an_append`]).
    pub(in crate::batch) fn average_case_append_that_is_carried(
        &self,
        tree_path: &KeyInfoPath,
        chunk_power: Option<u8>,
        first_of_its_tree: bool,
        host_flags: u32,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        let mut cost = self.average_case_append_that_stops(
            tree_path,
            chunk_power,
            first_of_its_tree,
            grove_version,
        )?;
        // The element is read once for a tree, with the flags the layer
        // of its Merk gives a tree.
        if first_of_its_tree {
            let mut read = read_of_the_element();
            read.storage_loaded_bytes += u64::from(host_flags);
            add_in_full(&mut cost, read)?;
        }
        Ok(cost)
    }

    /// The worst case of an append whose tree is carried into its element
    /// by the batch: [`Self::worst_case_append_that_stops`] and the read
    /// of the element, with flags as long as a value can be.
    pub(in crate::batch) fn worst_case_append_that_is_carried(
        &self,
        tree_path: &KeyInfoPath,
        first_of_its_tree: bool,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        let mut cost =
            self.worst_case_append_that_stops(tree_path, first_of_its_tree, grove_version)?;
        // The element is read once for a tree.
        if first_of_its_tree {
            let mut read = read_of_the_element();
            read.storage_loaded_bytes += u64::from(MERK_BIGGEST_VALUE_SIZE);
            add_in_full(&mut cost, read)?;
        }
        Ok(cost)
    }

    /// The tree type of the tree that the operation appends to, where it is
    /// an append to a tree that keeps its data flat. An epoch or a height
    /// that the operation does not carry is given as none.
    pub(in crate::batch) fn appended_tree_type(&self) -> Option<TreeType> {
        match self {
            GroveOp::MmrTreeAppend { .. } => Some(TreeType::MmrTree),
            GroveOp::BulkAppend { .. } => Some(TreeType::BulkAppendTree(0)),
            GroveOp::DenseTreeInsert { .. } => Some(TreeType::DenseAppendOnlyFixedSizeTree(0)),
            GroveOp::CommitmentTreeInsert { .. } => Some(TreeType::CommitmentTree(0)),
            GroveOp::PrivateDocumentStoreInsert { .. } => Some(TreeType::PrivateDocumentStore(0)),
            _ => None,
        }
    }

    /// The average case of an append that stops at its tree, which is at
    /// `tree_path`: the append's own work. `chunk_power` is the epoch, or
    /// for a dense tree the height, that the layer of the tree declares.
    ///
    /// `first_of_its_tree` says that the batch has no append to the same
    /// tree before this one. What a batch does once for a tree however
    /// many appends it has is in the estimate of the first: the handle of
    /// the tree, and for a bulk append tree the state root that is worked
    /// out when the batch has appended.
    pub(in crate::batch) fn average_case_append_that_stops(
        &self,
        tree_path: &KeyInfoPath,
        chunk_power: Option<u8>,
        first_of_its_tree: bool,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        let mut cost = self.once_for_a_tree(tree_path, first_of_its_tree, false, grove_version);
        add_in_full(
            &mut cost,
            self.average_case_records_of_an_append(chunk_power, grove_version)?,
        )?;
        Ok(cost)
    }

    /// What a batch does once for a tree that it appends to, however many
    /// appends it has: the prefix of the tree's handle, and for a bulk
    /// append tree the state root it works out when it has appended.
    fn once_for_a_tree(
        &self,
        tree_path: &KeyInfoPath,
        first_of_its_tree: bool,
        worst: bool,
        grove_version: &GroveVersion,
    ) -> OperationCost {
        if !first_of_its_tree {
            return OperationCost::default();
        }
        let mut cost = handle_of_the_tree(tree_path, grove_version);
        match self {
            GroveOp::BulkAppend { .. } => {
                cost.hash_node_calls = cost.hash_node_calls.saturating_add(1);
            }
            // The root of an MMR is asked for once, when the batch has
            // pushed. In the worst case one of its peaks is a leaf. The
            // leaf that a push reads, beside a merge or as the last peak,
            // is one: the estimate of the push has it at the longer of
            // the leaf pushed and the longest value a worst case takes a
            // node to have, and this one is taken at that value.
            GroveOp::MmrTreeAppend { .. } => {
                let root = match worst {
                    false => mmr_root(MMR_AVERAGE_PEAKS, 0),
                    true => mmr_root(
                        MMR_MOST_MERGES,
                        MMR_LEAF_NODE_OVERHEAD.saturating_add(MERK_BIGGEST_VALUE_SIZE),
                    ),
                };
                cost += root;
            }
            _ => {}
        }
        cost
    }

    /// The average case of an append beside the handle of its tree.
    fn average_case_records_of_an_append(
        &self,
        chunk_power: Option<u8>,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        match self {
            GroveOp::MmrTreeAppend { value } => {
                // Half the counts of leaves end in a one, a quarter in two:
                // one merge on the average. The peaks grow with the MMR,
                // which the estimate is not told: two are taken. The leaf
                // beside is taken to be as long as the one appended.
                Ok(mmr_push(value.len(), MMR_AVERAGE_MERGES, 0))
            }
            GroveOp::BulkAppend { value } => {
                let entry_size = length_of(value.len());
                let buffer = super::dense_buffer_model(
                    chunk_power.unwrap_or(super::PHYSICAL_MAX_CHUNK_POWER),
                );
                // The share of the compaction shrinks with the epoch: a
                // layer that declares none takes the largest.
                let (compaction_added, compaction_hashes, compaction_seeks) = match chunk_power {
                    Some(chunk_power) => (
                        grovedb_bulk_append_tree::amortized_compaction_added_bytes(
                            1u64 << chunk_power.min(16) as u32,
                        ),
                        grovedb_bulk_append_tree::amortized_compaction_hashes(chunk_power),
                        grovedb_bulk_append_tree::amortized_compaction_seeks(chunk_power),
                    ),
                    None => (
                        super::max_amortized_compaction_added_bytes(),
                        grovedb_bulk_append_tree::max_amortized_compaction_hashes(),
                        grovedb_bulk_append_tree::max_amortized_compaction_seeks(),
                    ),
                };
                let paid_entry = entry_size.saturating_add(entry_size.required_space() as u32);
                let record_put = buffer
                    .record_len
                    .saturating_add(buffer.record_len.required_space() as u32);
                Ok(OperationCost {
                    // The write of the buffer's entry and of its path
                    // record, the reads of the buffer's model, and the puts
                    // of the compaction over the epoch.
                    seek_count: 2u32
                        .saturating_add(buffer.cost.seek_count)
                        .saturating_add(compaction_seeks),
                    storage_cost: StorageCost {
                        added_bytes: entry_size
                            .saturating_add(grovedb_bulk_append_tree::VARIABLE_ENTRY_FRAMING_BYTES)
                            .saturating_add(compaction_added),
                        replaced_bytes: paid_entry
                            .saturating_add(record_put)
                            .saturating_add(entry_size),
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    storage_loaded_bytes: buffer.cost.storage_loaded_bytes,
                    // The state root of the append. The one a batch works
                    // out when it has appended is once for a tree.
                    hash_node_calls: buffer
                        .cost
                        .hash_node_calls
                        .saturating_add(compaction_hashes)
                        .saturating_add(1),
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::CommitmentTreeInsert { payload, .. } => {
                commitment_tree_model(
                    "average_case_commitment_tree_insert",
                    grove_version
                        .grovedb_versions
                        .operations
                        .average_case
                        .average_case_commitment_tree_insert,
                )?;
                let chunk_power = chunk_power
                    .ok_or_else(|| undeclared("CommitmentTreeInsert", "CommitmentTree"))?;
                less_the_read_of_the_element(super::commitment_tree_insert_op_cost(
                    length_of(payload.len()),
                    chunk_power,
                    0,
                    grovedb_bulk_append_tree::amortized_compaction_added_bytes(1u64 << chunk_power),
                ))
            }
            GroveOp::PrivateDocumentStoreInsert { entry } => {
                let chunk_power = chunk_power.ok_or_else(|| {
                    undeclared("PrivateDocumentStoreInsert", "PrivateDocumentStore")
                })?;
                less_the_read_of_the_element(super::private_document_store_insert_op_cost(
                    length_of(entry.len()),
                    chunk_power,
                    0,
                    grovedb_bulk_append_tree::amortized_compaction_added_bytes(1u64 << chunk_power),
                ))
            }
            GroveOp::DenseTreeInsert { value } => {
                less_the_read_of_the_element(super::dense_tree_insert_op_cost(
                    length_of(value.len()),
                    chunk_power.unwrap_or(super::PHYSICAL_MAX_CHUNK_POWER),
                ))
            }
            _ => Err(Error::CorruptedCodeExecution(
                "an operation that is no append to a tree that keeps its data flat stops at no \
                 such tree",
            )),
        }
    }

    /// The worst case of an append that stops at its tree, which is at
    /// `tree_path`: the append's own work, at the epoch and the height that
    /// bound every tree of its kind, since a worst case is told neither.
    /// `first_of_its_tree` is as in
    /// [`Self::average_case_append_that_stops`].
    pub(in crate::batch) fn worst_case_append_that_stops(
        &self,
        tree_path: &KeyInfoPath,
        first_of_its_tree: bool,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        let mut cost = self.once_for_a_tree(tree_path, first_of_its_tree, true, grove_version);
        add_in_full(
            &mut cost,
            self.worst_case_records_of_an_append(grove_version)?,
        )?;
        Ok(cost)
    }

    /// The worst case of an append beside the handle of its tree.
    fn worst_case_records_of_an_append(
        &self,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        match self {
            GroveOp::MmrTreeAppend { value } => {
                // The most merges and the most peaks, each by itself: no
                // count of leaves has both. The leaf that is read is the
                // one appended, or another append's, of a length the
                // estimate is not told: that one is taken at the longest
                // value a worst case takes a node to have. An MMR that
                // holds a longer one loads more than this for it.
                let leaf_beside = MMR_LEAF_NODE_OVERHEAD.saturating_add(MERK_BIGGEST_VALUE_SIZE);
                Ok(mmr_push(value.len(), MMR_MOST_MERGES, leaf_beside))
            }
            GroveOp::BulkAppend { value } => {
                const PER_PUT_KEY_AND_LENGTHS: u32 = 50;
                let value_size = length_of(value.len());
                let buffer = super::dense_buffer_model(super::PHYSICAL_MAX_CHUNK_POWER);
                // With the varint of the value's length.
                let paid_value = value_size.saturating_add(5);
                Ok(OperationCost {
                    // The writes of the slot and of the record, the reads
                    // of the buffer's model, and the puts of the compaction
                    // at the smallest epoch.
                    seek_count: 2u32
                        .saturating_add(buffer.cost.seek_count)
                        .saturating_add(grovedb_bulk_append_tree::max_amortized_compaction_seeks()),
                    storage_cost: StorageCost {
                        added_bytes: value_size
                            .saturating_add(grovedb_bulk_append_tree::VARIABLE_ENTRY_FRAMING_BYTES)
                            .saturating_add(super::max_amortized_compaction_added_bytes()),
                        replaced_bytes: paid_value
                            .saturating_add(PER_PUT_KEY_AND_LENGTHS)
                            .saturating_add(buffer.record_len)
                            .saturating_add(PER_PUT_KEY_AND_LENGTHS)
                            .saturating_add(value_size),
                        removed_bytes: StorageRemovedBytes::NoStorageRemoval,
                    },
                    storage_loaded_bytes: buffer.cost.storage_loaded_bytes,
                    // The state root of the append. The one a batch works
                    // out when it has appended is once for a tree.
                    hash_node_calls: buffer
                        .cost
                        .hash_node_calls
                        .saturating_add(grovedb_bulk_append_tree::max_amortized_compaction_hashes())
                        .saturating_add(1),
                    sinsemilla_hash_calls: 0,
                })
            }
            GroveOp::CommitmentTreeInsert { payload, .. } => {
                commitment_tree_model(
                    "worst_case_commitment_tree_insert",
                    grove_version
                        .grovedb_versions
                        .operations
                        .worst_case
                        .worst_case_commitment_tree_insert,
                )?;
                less_the_read_of_the_element(super::commitment_tree_insert_op_cost(
                    length_of(payload.len()),
                    super::PHYSICAL_MAX_CHUNK_POWER,
                    0,
                    super::max_amortized_compaction_added_bytes(),
                ))
                .map(with_the_compaction_of_the_smallest_epoch)
            }
            GroveOp::PrivateDocumentStoreInsert { entry } => {
                less_the_read_of_the_element(super::private_document_store_insert_op_cost(
                    length_of(entry.len()),
                    super::PHYSICAL_MAX_CHUNK_POWER,
                    0,
                    super::max_amortized_compaction_added_bytes(),
                ))
                .map(with_the_compaction_of_the_smallest_epoch)
            }
            GroveOp::DenseTreeInsert { value } => {
                less_the_read_of_the_element(super::dense_tree_insert_op_cost(
                    length_of(value.len()),
                    super::PHYSICAL_MAX_CHUNK_POWER,
                ))
            }
            _ => Err(Error::CorruptedCodeExecution(
                "an operation that is no append to a tree that keeps its data flat stops at no \
                 such tree",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{length_of, mmr_push, MMR_INTERNAL_NODE_SIZE};

    #[test]
    fn a_length_that_32_bits_do_not_hold_is_taken_at_their_most() {
        assert_eq!(length_of(9), 9);
        assert_eq!(length_of(u32::MAX as usize), u32::MAX);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(length_of(u32::MAX as usize + 1), u32::MAX);
    }

    /// No estimate asks for a push that merges nothing: the average case
    /// merges once and the worst case 64 times. Such a push reads no node,
    /// and each merge beyond the first reads an internal node.
    #[test]
    fn a_push_that_merges_nothing_reads_no_node() {
        let none = mmr_push(9, 0, 0);
        assert_eq!(none.storage_loaded_bytes, 0);
        assert_eq!(none.seek_count, 1);
        let (once, twice) = (mmr_push(9, 1, 0), mmr_push(9, 2, 0));
        assert!(once.storage_loaded_bytes > 0);
        assert_eq!(
            twice.storage_loaded_bytes - once.storage_loaded_bytes,
            u64::from(MMR_INTERNAL_NODE_SIZE)
        );
    }
}
