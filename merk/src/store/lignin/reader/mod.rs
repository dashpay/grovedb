//! The reader: reads of a grove that build no node of Merk.
//!
//! A read of GroveDB on LigninDB that goes through Merk opens a Merk for
//! every tree on its way, builds a node for every record it reads, and
//! finds each subtree by the prefix of its path. The reader answers the
//! same reads, with the same bytes and the same `OperationCost`, from the
//! records as the store keeps them.
//!
//! It has two halves and a seam between them ([`seam`]):
//!
//! - **The upper half** knows what a read answers and what it is charged.
//!   Its part for one Merk is in this module, and its part for a grove in
//!   `grovedb::engine::lignin`. It is written against [`Lower`] and names
//!   nothing of a store.
//! - **The lower half** knows where a record is. There is one for each
//!   kind of view of today's store: [`Pages`], for a snapshot, whose
//!   operation pins the pages it reads, and [`Keyed`], for a write
//!   transaction and a write scope, which read a node by its key.
//!
//! A read that a half does not answer as Merk's path does is passed on
//! ([`Stop::Passed`]) and made through Merk.

mod aggregate;
pub mod hosts;
mod keyed;
mod pages;
pub mod prove;
pub mod seam;
mod spine;
pub mod walked;

pub use super::{
    access::Seek,
    place::{Line, Place},
};
pub use aggregate::{prove_aggregate, Over, NO_PROOF};
pub use keyed::{Keyed, SECONDARY};
pub use pages::{
    cells_that_name_no_root_over_one, Pages, FLAT_RECORDS, NOT_HOSTED, NO_BASE, UNLINKED,
};
pub use prove::{prove, root_hash, Paid, Proof, GONE};
pub use seam::{
    Answer, Hangs, HashOf, Hosts, Hung, Lower, Named, Names, Record, Row, Rule, Scan, Span, Stop,
    Visit,
};
pub use spine::{Spine, SpineBase, SpineKeys, SpineMerk, SpineNode};

// The walks of proofs take the bound from here: they are of the upper
// half, which names nothing of a store.
use lignin_format::v2::spine::DEEPEST;

/// The read of a walk that came deeper than a Merk is
/// (`lignin_format::v2::spine::DEEPEST`): its links lead in a round. The
/// read fails, and the upper half passes it on.
fn too_deep() -> Stop {
    Stop::Failed(super::refused(
        "the links of a Merk lead deeper than a Merk is",
    ))
}
