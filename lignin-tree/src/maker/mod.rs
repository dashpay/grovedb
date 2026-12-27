//! The maker: what lays out the pages of the new store.
//!
//! The pages of the new store are whole images of 4 KiB that a reader uses
//! as it read them (`docs/lignindb/v2-format.md`). Which record lies in
//! which page is decided here, and nowhere else:
//!
//! - [`Bulk`] builds the pages of Merks whose every node is at hand
//!   before the first page is written: a load, a migration, a restore.
//! - [`FlatBulk`] builds a flat tree from all its rows.
//! - [`lay_out`] makes of the pages of an epoch and the changes of a
//!   group of commits ([`group::Group`]) the pages of the next epoch:
//!   each page that changes, once.
//! - [`lay_out_relaying`] does the same and goes on with a relayout: a
//!   [`Pass`] from the top of the spine that puts the records into new
//!   pages level by level, a number of pages with each group.
//! - [`check`] walks the pages of one state of the table and holds them
//!   to what a reader relies on, and names the pages of the top of the
//!   spine.
//!
//! Nothing here knows a file, a rule of Merk's hashes or a cost. A hash
//! is 32 bytes that were given, and the pages go to the page store
//! through the traits that the store has for it ([`lignin_store::v2`]).

mod bulk;
pub mod check;
mod error;
mod flat;
pub mod forest;
pub mod group;
mod held;
mod make;
pub mod mem;
mod pack;
mod values;

#[cfg(test)]
mod tests;

pub use bulk::{
    Built, Bulk, BulkParams, BulkReport, HostedIn, HostingIn, LinkIn, MerkId, MerkIn, NodeIn,
    Placed,
};
pub use error::{GroupFault, MakeError, ShapeError};
pub use flat::{FlatBulk, FlatCounts};
pub use make::{lay_out, lay_out_relaying, Layout, Made, MakeReport, Pass, RootMade, Written};
pub use values::ValueCounts;
