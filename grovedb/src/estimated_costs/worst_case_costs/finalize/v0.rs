//! `worst_case_finalize` **v0** (`GROVE_V6`), the first. See the module
//! docs in [`super`][`mod@super`].
//!
//! For every Merk that hosts a marked element: its open, what the finalize
//! does inside it (`add_worst_case_merk_finalize`), and for each marked
//! element the hashes of its new value. The bytes of a node and the hash of
//! a carried element are those of an element as long as the caller says one
//! can be.

use std::collections::HashMap;

use grovedb_costs::{CostResult, CostsExt, OperationCost};
use grovedb_merk::{
    estimated_costs::worst_case_costs::{add_worst_case_merk_finalize, WorstCaseLayerInformation},
    tree_type::TreeType,
    HASH_LENGTH_U32,
};
use grovedb_storage::worst_case_costs::WorstKeyLength;
use grovedb_version::version::GroveVersion;
use integer_encoding::VarInt;

use crate::{
    batch::KeyInfoPath,
    estimated_costs::{
        add_in_full, hash_blocks, hash_calls, marked_count, marked_hosts, missing_layer,
        MOST_BYTES_OF_A_COST_OVER_ITS_ELEMENT,
    },
    Error, GroveDb,
};

/// The hash calls of the value a finalize gives a marked element of at most
/// `biggest_element` bytes: the hash of the element with its length;
/// its combination with the roots below it, which for an indexed tree is
/// two hashes, and for one of several axes two more for the digest of their
/// roots; and the hash of the key with it.
fn marked_element_hashes(key_len: u32, biggest_element: u32) -> Result<u32, Error> {
    let overflow = || Error::Overflow("overflow for the hash calls of a marked element");
    let hashed = biggest_element
        .checked_add(biggest_element.required_space() as u32)
        .ok_or_else(overflow)?;
    let hashed_with_key = key_len.required_space() as u32 + key_len + HASH_LENGTH_U32;
    hash_blocks(hashed)
        .checked_add(2 + 2 + hash_blocks(hashed_with_key))
        .ok_or_else(overflow)
}

impl GroveDb {
    /// `worst_case_finalize` v0: see the module documentation.
    pub(super) fn worst_case_finalize_v0(
        stop_points: &[KeyInfoPath],
        paths: &HashMap<KeyInfoPath, WorstCaseLayerInformation>,
        biggest_element: u32,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        // The estimate in full, or a refusal with nothing added.
        match Self::worst_case_finalize_cost(stop_points, paths, biggest_element, grove_version) {
            Ok(cost) => Ok(()).wrap_with_cost(cost),
            Err(error) => Err(error).wrap_with_cost(OperationCost::default()),
        }
    }

    fn worst_case_finalize_cost(
        stop_points: &[KeyInfoPath],
        paths: &HashMap<KeyInfoPath, WorstCaseLayerInformation>,
        biggest_element: u32,
        grove_version: &GroveVersion,
    ) -> Result<OperationCost, Error> {
        // A finalize that finds no mark does nothing, whatever its caller
        // says an element can be: the bound is not looked at.
        let hosts = marked_hosts(stop_points);
        if hosts.is_empty() {
            return Ok(OperationCost::default());
        }
        // The value of a node as its cost counts it is longer than the
        // element by what a cost counts over an element's bytes.
        let biggest_value = biggest_element
            .checked_add(MOST_BYTES_OF_A_COST_OVER_ITS_ELEMENT)
            .ok_or(Error::Overflow(
                "overflow for the longest value of a finalize",
            ))?;
        let mut cost = OperationCost::default();
        for (host_path, keys) in hosts {
            let layer = paths
                .get(&host_path)
                .ok_or_else(|| missing_layer("worst case finalize", &host_path))?;
            let marked = marked_count(keys.len())?;
            // The root Merk is opened by its root key record: the open has
            // its seek and its bytes.
            let mut host = OperationCost::default();
            Self::add_worst_case_get_merk_at_path_engine_free(
                &mut host,
                &host_path,
                TreeType::NormalTree,
                grove_version,
            )?;
            add_worst_case_merk_finalize(&mut host, layer, marked, biggest_value, grove_version)
                .map_err(Error::MerkError)?;
            for key in &keys {
                add_in_full(
                    &mut host,
                    hash_calls(marked_element_hashes(
                        u32::from(key.max_length()),
                        biggest_element,
                    )?),
                )?;
            }
            // The root Merk puts its root key record again whenever the
            // node at its root is written as a node on the way to another,
            // whether or not its key changed: a seek, and no bytes. A Merk
            // of one node has no node below its root.
            let below_the_root = match layer {
                WorstCaseLayerInformation::MaxElementsNumber(elements) => *elements > 1,
                WorstCaseLayerInformation::NumberOfLevels(levels) => *levels > 1,
            };
            if host_path.is_empty() && below_the_root {
                add_in_full(
                    &mut host,
                    OperationCost {
                        seek_count: 1,
                        ..Default::default()
                    },
                )?;
            }
            add_in_full(&mut cost, host)?;
        }
        Ok(cost)
    }
}
