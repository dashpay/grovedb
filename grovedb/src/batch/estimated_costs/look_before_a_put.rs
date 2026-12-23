//! The look by which a batch sees whether the key of a put is taken, where
//! the batch is told that no put overrides an element.
//!
//! `BatchApplyOptions::validate_insertion_does_not_override` makes the apply
//! read whether an element is under the key before every operation that
//! puts one (`batch/mod.rs`, `is_insert_if_not_exists ||
//! batch_apply_options.validate_insertion_does_not_override`): one seek,
//! and the bytes of what is there. An insert that looks first by its own
//! kind (`GroveOp::InsertIfNotExists`) is estimated with that look on every
//! grove version, in `GroveOp::average_case_cost` and `worst_case_cost`.
//! The look that the option adds to the other kinds is estimated by who
//! carries a write:
//!
//! * **v0**: grove versions 1 to 5, whose writes carry to the root of the
//!   grove. No look. Their estimate of a batch has every level above the
//!   Merk it writes, and they keep the estimates they were admitted with.
//! * **v1**: grove version 6, whose writes stop. The look of each such
//!   operation: a batch is estimated at its own level alone there, with
//!   nothing above it that a read could be counted in, and without the
//!   look the estimate of a put into a Merk of one element or none is a
//!   seek under what the batch is charged.

use grovedb_costs::OperationCost;
use grovedb_merk::{
    cost_model::Carrier, estimated_costs::worst_case_costs::MERK_BIGGEST_VALUE_SIZE,
};
use grovedb_storage::worst_case_costs::WorstKeyLength;
use grovedb_version::version::GroveVersion;

use crate::{
    batch::{key_info::KeyInfo, BatchApplyOptions, GroveOp},
    Element, Error,
};

/// The element of an operation that the option of the batch gives a look
/// to: every kind the apply looks for in the arm of its puts, but for the
/// insert that looks first by its own kind, whose estimate has the look
/// already.
fn put_that_the_option_looks_for(op: &GroveOp) -> Option<&Element> {
    match op {
        GroveOp::InsertWithKnownToNotAlreadyExist { element }
        | GroveOp::InsertOrReplace { element }
        | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
        | GroveOp::Replace { element }
        | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
        | GroveOp::Patch { element, .. }
        | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => Some(element),
        _ => None,
    }
}

/// A look: one seek, and `loaded` bytes.
fn look(key: &KeyInfo, loaded: u64) -> OperationCost {
    OperationCost {
        seek_count: 1,
        storage_loaded_bytes: (key.max_length() as u64).saturating_add(loaded),
        ..Default::default()
    }
}

/// The average case of the look that the option of the batch adds to `op`:
/// dispatch by who carries a write (see the module documentation).
pub(super) fn average_case_look_by_the_option(
    op: &GroveOp,
    key: &KeyInfo,
    options: &BatchApplyOptions,
    carrier: Carrier,
    grove_version: &GroveVersion,
) -> Result<OperationCost, Error> {
    match carrier {
        Carrier::Write => Ok(OperationCost::default()),
        Carrier::Finalize => average_case_look_by_the_option_v1(op, key, options, grove_version),
    }
}

/// The look as the average case of an insert that looks first has it: the
/// seek, and the bytes of an element like the one that is put.
fn average_case_look_by_the_option_v1(
    op: &GroveOp,
    key: &KeyInfo,
    options: &BatchApplyOptions,
    grove_version: &GroveVersion,
) -> Result<OperationCost, Error> {
    if !options.validate_insertion_does_not_override {
        return Ok(OperationCost::default());
    }
    let Some(element) = put_that_the_option_looks_for(op) else {
        return Ok(OperationCost::default());
    };
    let size = element
        .serialized_size(grove_version)
        .map_err(|e| Error::InternalError(format!("unable to estimate element size: {e}")))?;
    Ok(look(key, size as u64))
}

/// The worst case of the look that the option of the batch adds to `op`:
/// dispatch by who carries a write (see the module documentation).
pub(super) fn worst_case_look_by_the_option(
    op: &GroveOp,
    key: &KeyInfo,
    options: &BatchApplyOptions,
    carrier: Carrier,
) -> OperationCost {
    match carrier {
        Carrier::Write => OperationCost::default(),
        Carrier::Finalize => worst_case_look_by_the_option_v1(op, key, options),
    }
}

/// The look as the worst case of an insert that looks first has it: the
/// seek, and the bytes of the biggest value, since what is under the key
/// can be longer than what is put.
fn worst_case_look_by_the_option_v1(
    op: &GroveOp,
    key: &KeyInfo,
    options: &BatchApplyOptions,
) -> OperationCost {
    if !options.validate_insertion_does_not_override || put_that_the_option_looks_for(op).is_none()
    {
        return OperationCost::default();
    }
    look(key, u64::from(MERK_BIGGEST_VALUE_SIZE))
}
