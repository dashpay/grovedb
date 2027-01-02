//! The open of a Merk by its path, as the grove version carries a write:
//! one function for each way.

mod v0;
mod v1;

use grovedb_costs::{CostResult, CostsExt};
use grovedb_merk::{cost_model::Carrier, Merk};
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use super::OpenMerkErrorsCompat;
use crate::{propagation, Engine, Error, Transaction};

pub(crate) fn open_merk<'a, 'db: 'a, 'b, B, C: OpenMerkErrorsCompat, E: Engine>(
    db: &'db E,
    path: SubtreePath<'b, B>,
    tx: &'a Transaction<'db, E>,
    batch: Option<&'a E::Batch>,
    grove_version: &GroveVersion,
) -> CostResult<Merk<E::Subtree<'a>>, Error>
where
    B: AsRef<[u8]> + 'b,
{
    #[cfg(test)]
    let at = path.to_vec();
    let opened = match propagation::rules(grove_version).map(|rules| rules.carrier()) {
        Ok(Carrier::Write) => v0::open_merk_v0::<_, C, E>(db, path, tx, batch, grove_version),
        Ok(Carrier::Finalize) => v1::open_merk_v1::<_, C, E>(db, path, tx, batch, grove_version),
        Err(error) => Err(error).wrap_with_cost(Default::default()),
    };
    #[cfg(test)]
    propagation::observed::opened(at, &opened.cost);
    opened
}
