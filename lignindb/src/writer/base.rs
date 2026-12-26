//! What the writer reads of the pages under its layer.

use lignin_tree::{layer::Record, node::NodeHandle};

use super::stands::{PagesEntry, PagesHosted};
use crate::txn::{HostName, Subtree, Unit};

/// The pages under a layer, at the one version they have while the
/// session lives. Each answer is of that version, whatever the layer
/// holds.
///
/// A node is answered as its whole record, with its value named as the
/// cell's and not read, each link with the child's identity, key and
/// place, and its own cell.
pub trait Base: Sync {
    /// The node under `key` in the Merk of `subtree`.
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Record>, String>;

    /// The node under `key` in the Merk of `subtree`, whose cell is at
    /// `at`.
    fn node(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Option<Record>, String>;

    /// The value of the node under `key` in the Merk of `subtree`, whose
    /// cell is at `at`.
    fn value(&self, subtree: Subtree, key: &[u8], at: NodeHandle) -> Result<Vec<u8>, String>;

    /// The flat record under `key` in `unit`.
    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String>;

    /// The keys of the flat records of `unit` at or after `start` and
    /// before `end`, or to the end of the unit with no `end`, in their
    /// order: what the removal of a range of records removes.
    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String>;

    /// What the pages hold of the subtree that is entered under
    /// `subtree`, or `None` where none is entered there: an entry that a
    /// drop of the pages' own left behind is none.
    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String>;

    /// What the record of `host` says of the subtree under `subtree`,
    /// which hangs at the host's position: the node under the host's
    /// key is found through `at` where that is the handle of its cell,
    /// and by its key otherwise.
    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<NodeHandle>,
    ) -> Result<PagesHosted, String>;

    /// Whether the cell of the node under the key of `host` names the
    /// root of a Merk at the position of `host` or at a later one:
    /// `false` where it names none there, and where the pages have no
    /// node under the key. A host that is told with no position has
    /// the first, so every position is looked at; a subtree beside the
    /// first of its element is asked for from the second on. The node
    /// is found as [`Self::hosted`] finds it. An answer of `true` for
    /// a cell that names none costs a look in the directory and
    /// changes no answer, which is what the trait provides.
    fn hosts_any(&self, _host: &HostName, _at: Option<NodeHandle>) -> Result<bool, String> {
        Ok(true)
    }

    /// Every subtree that the pages have entered below the Merk of
    /// `subtree`, at any depth, each with what they hold of it: what a
    /// move of that Merk has to name, or to find with no node
    /// (`transactions.md` MV2). None where nothing is entered under
    /// `subtree`.
    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String>;
}
