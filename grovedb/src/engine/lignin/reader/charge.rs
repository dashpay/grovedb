//! Charge rules that the reader says again.
//!
//! A charge of GroveDB that is made inside a function which reads through
//! a storage handle cannot be asked of that function without the handle,
//! so the reader states the rule a second time, here. Each of the two
//! rules names the function it follows, and matches every kind of element
//! by name: a kind that is added fails to compile here until it has an
//! arm. The comparison of the reader with Merk's path holds the two
//! equal.
//!
//! What a read of the storage layer costs is asked of the cost model
//! itself (`grovedb_costs::cost_model`), which takes sizes and no handle.

use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions,
    merk::NodeType,
    tree::kv::KV,
    tree_type::{CostSize, SUM_ITEM_COST_SIZE},
};
use integer_encoding::VarInt;

use crate::Element;

/// The length that an element's flags take in what a read is charged.
fn flags_len(flags: &Option<Vec<u8>>) -> u32 {
    flags.as_ref().map_or(0, |flags| {
        let flags_len = flags.len() as u32;
        flags_len + flags_len.required_space() as u32
    })
}

/// The bytes that `Element::get_optional_from_storage` of version 0 says
/// a read of `element` loaded, in the place of the length of the record
/// that the storage layer read: `element` is under a key of `key_len`
/// bytes and its stored value has `value_len` bytes. `None` leaves the
/// storage layer's figure.
///
/// It follows `get_optional_from_storage_v0` of
/// `merk/src/element/get.rs`.
pub(super) fn loaded_bytes_v0(key_len: u32, value_len: u32, element: &Element) -> Option<u64> {
    let wrapper_overhead = u32::from(element.is_wrapped());
    let node_type = NodeType::NormalNode;
    Some(match element.underlying() {
        Element::Item(..)
        | Element::Reference(..)
        | Element::ReferenceWithSumItem(..)
        | Element::ItemWithBackwardsReferences(..)
        | Element::SumItemWithBackwardsReferences(..)
        | Element::ItemWithSumItemWithBackwardsReferences(..)
        | Element::BidirectionalReference(..) => {
            KV::value_byte_cost_size_for_key_and_value_lengths(key_len, value_len, node_type)
        }
        Element::SumItem(_, flags) => {
            let value_len = SUM_ITEM_COST_SIZE + flags_len(flags) + wrapper_overhead;
            KV::node_value_byte_cost_size(key_len, value_len, node_type)
        }
        Element::ItemWithSumItem(..) => KV::value_byte_cost_size_for_key_and_value_lengths(
            key_len,
            value_len + SUM_ITEM_COST_SIZE,
            node_type,
        ),
        Element::Tree(_, flags)
        | Element::SumTree(_, _, flags)
        | Element::BigSumTree(_, _, flags)
        | Element::CountTree(_, _, flags)
        | Element::CountSumTree(.., flags)
        | Element::CountBigSumTree(.., flags)
        | Element::ProvableCountTree(_, _, flags)
        | Element::ProvableCountSumTree(.., flags)
        | Element::ProvableSumTree(_, _, flags)
        | Element::ProvableBigSumTree(_, _, flags)
        | Element::ProvableCountProvableSumTree(.., flags)
        | Element::ProvableCountProvableBigSumTree(.., flags)
        | Element::CommitmentTree(_, _, flags)
        | Element::MmrTree(_, flags)
        | Element::BulkAppendTree(.., flags)
        | Element::DenseAppendOnlyFixedSizeTree(.., flags)
        | Element::ProvableSumIndexedTree(.., flags)
        | Element::ProvableBigSumIndexedTree(.., flags)
        | Element::ProvableCountIndexedTree(.., flags)
        | Element::ProvableCountProvableSumIndexedTree(_, _, _, _, flags)
        | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, _, flags)
        | Element::PrivateDocumentStore(.., flags) => {
            let tree_cost_size = element.tree_type()?.cost_size();
            let value_len = tree_cost_size + flags_len(flags) + wrapper_overhead;
            KV::layered_value_byte_cost_size_for_key_and_value_lengths(
                key_len, value_len, node_type,
            )
        }
        // A wrapper is looked through above.
        Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_) => {
            return None;
        }
    } as u64)
}

/// The bytes that `Element::get_optional_from_storage` of version 1 says
/// a read of `element` loaded, as [`loaded_bytes_v0`] says it for version
/// 0: `node_type` is that of the feature of the element's node.
///
/// It follows `get_optional_from_storage_v1` of
/// `merk/src/element/get.rs`.
pub(super) fn loaded_bytes_v1(
    key_len: u32,
    value_len: u32,
    node_type: NodeType,
    element: &Element,
) -> Option<u64> {
    let wrapper_overhead = u32::from(element.is_wrapped());
    Some(match element.underlying() {
        Element::Item(..)
        | Element::Reference(..)
        | Element::ReferenceWithSumItem(..)
        | Element::ItemWithBackwardsReferences(..)
        | Element::SumItemWithBackwardsReferences(..)
        | Element::ItemWithSumItemWithBackwardsReferences(..)
        | Element::BidirectionalReference(..) => {
            KV::value_byte_cost_size_for_key_and_value_lengths(key_len, value_len, node_type)
        }
        Element::SumItem(_, flags) => {
            let value_len = SUM_ITEM_COST_SIZE + flags_len(flags) + wrapper_overhead;
            KV::node_value_byte_cost_size(key_len, value_len, node_type)
        }
        Element::ItemWithSumItem(item_value, _, flags) => {
            let item_value_len = item_value.len() as u32;
            let value_len = item_value_len
                + item_value_len.required_space() as u32
                + SUM_ITEM_COST_SIZE
                + flags_len(flags)
                + wrapper_overhead;
            KV::node_value_byte_cost_size(key_len, value_len, node_type)
        }
        Element::Tree(_, flags)
        | Element::SumTree(_, _, flags)
        | Element::BigSumTree(_, _, flags)
        | Element::CountTree(_, _, flags)
        | Element::CountSumTree(.., flags)
        | Element::CountBigSumTree(.., flags)
        | Element::ProvableCountTree(_, _, flags)
        | Element::ProvableCountSumTree(.., flags)
        | Element::ProvableSumTree(_, _, flags)
        | Element::ProvableBigSumTree(_, _, flags)
        | Element::ProvableCountProvableSumTree(.., flags)
        | Element::ProvableCountProvableBigSumTree(.., flags)
        | Element::CommitmentTree(_, _, flags)
        | Element::MmrTree(_, flags)
        | Element::BulkAppendTree(.., flags)
        | Element::DenseAppendOnlyFixedSizeTree(.., flags)
        | Element::ProvableSumIndexedTree(.., flags)
        | Element::ProvableBigSumIndexedTree(.., flags)
        | Element::ProvableCountIndexedTree(.., flags)
        | Element::ProvableCountProvableSumIndexedTree(_, _, _, _, flags)
        | Element::ProvableCountProvableBigSumIndexedTree(_, _, _, _, flags)
        | Element::PrivateDocumentStore(.., flags) => {
            let tree_cost_size = element.tree_type()?.cost_size();
            let value_len = tree_cost_size + flags_len(flags) + wrapper_overhead;
            KV::layered_value_byte_cost_size_for_key_and_value_lengths(
                key_len, value_len, node_type,
            )
        }
        // A wrapper is looked through above.
        Element::NonCounted(_) | Element::NotSummed(_) | Element::NotCountedOrSummed(_) => {
            return None;
        }
    } as u64)
}
