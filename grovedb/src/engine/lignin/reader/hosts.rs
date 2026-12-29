//! The names of a grove for a walk over the hosts of a view
//! (`grovedb_merk::store::lignin::reader::hosts`): the subtrees that an
//! element hosts, which this engine alone names ([`hosted_by_element`]).

use grovedb_merk::{
    store::lignin::reader::{Names, Stop},
    Error as MerkError,
};

use super::super::hosted_by_element;

/// The names of a grove on this engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct GroveNames;

impl Names for GroveNames {
    fn hosted(&mut self, value: &[u8], own: [u8; 32]) -> Result<Vec<[u8; 32]>, Stop> {
        let hosted = hosted_by_element(value, own).map_err(|error| {
            Stop::Failed(MerkError::CorruptedData(format!(
                "the subtrees of an element: {error}"
            )))
        })?;
        Ok(hosted.into_iter().map(|subtree| subtree.prefix).collect())
    }
}
