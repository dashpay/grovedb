//! What the writer reads of the pages under its layer.

use lignin_tree::layer::{Generation, Handle, Hash, Identity, Record};

use super::stands::{PagesEntry, PagesHosted};
use crate::txn::{HostName, Subtree, Unit};

/// The pages under a layer, as one epoch has them. Each answer is of
/// that epoch, whatever the layer holds.
///
/// A node is answered as its whole record, with its value named as the
/// cell's and not read, each link with the child's identity, key and
/// place, and its own place. A read by key answers the node's identity
/// with it: the record of a page holds it, and a place says nothing of
/// which node lies there.
pub trait Base: Sync {
    /// Which epoch of the pages this is: how many hand-overs made it.
    /// Pages that never change are the epoch 0, which the trait
    /// provides.
    fn epoch(&self) -> u64 {
        0
    }

    /// The node under `key` in the Merk of `subtree`.
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<(Identity, Record)>, String>;

    /// The node under `key` in the Merk of `subtree`, whose cell is at
    /// `at`.
    fn node(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Option<Record>, String>;

    /// The value of the node under `key` in the Merk of `subtree`, whose
    /// cell is at `at`.
    fn value(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Vec<u8>, String>;

    /// The node `at.identity`, where its record lies at the place that
    /// `at` names: what the groups of a log name a node by, which say
    /// neither its Merk nor its key. Pages that find no node by its
    /// place alone answer that they do not, which is what the trait
    /// provides.
    fn at(&self, _at: Handle) -> Result<Option<Record>, String> {
        Err("these pages find no node by its place alone".to_owned())
    }

    /// The Merks that the node `at.identity` hosts, by their
    /// generations, where its record lies at the place that `at`
    /// names: `None` where the record there is of another node, where
    /// there is none, and from pages that find no node by its place
    /// alone, which is what the trait provides.
    fn hosts_at(&self, _at: Handle) -> Result<Option<Vec<Generation>>, String> {
        Ok(None)
    }

    /// The hash of `key` with the hash `value_hash` of its value, which
    /// no page and no group of the log keeps: `None` for pages that make
    /// none, which is what the trait provides.
    fn kv_hash(&self, _key: &[u8], _value_hash: &Hash) -> Option<Hash> {
        None
    }

    /// The flat record under `key` in `unit`.
    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String>;

    /// The bytes of the flat record of the data column that stands for
    /// the node of `record`, whose value is `value`, where no node of
    /// its Merk links it and the pages keep such a node so. Pages that
    /// keep a node as a record of its Merk whatever links it make none,
    /// which is what the trait provides.
    fn unlinked(&self, _record: &Record, _value: &[u8]) -> Result<Vec<u8>, String> {
        Err("these pages keep no node as a flat record".to_owned())
    }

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
        at: Option<Handle>,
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
    fn hosts_any(&self, _host: &HostName, _at: Option<Handle>) -> Result<bool, String> {
        Ok(true)
    }

    /// What the record of `host` says of the subtree under `subtree`,
    /// which the element of the host has beside the subtree `own` of
    /// its own path, at a place that the element says: pages that read
    /// the element answer with that place, where the element hosts such
    /// a subtree, and with what the record names there. The place is of
    /// the record as these pages hold it: an element that is written
    /// again can host its subtrees in another order. `None` from pages
    /// that read no element, which is what the trait provides: the
    /// caller then asks [`Self::hosts_any`].
    fn hosted_beside(
        &self,
        _subtree: Subtree,
        _host: &HostName,
        _at: Option<Handle>,
        _own: Subtree,
    ) -> Result<Option<(Option<u8>, PagesHosted)>, String> {
        Ok(None)
    }

    /// Takes the word that `host` hosts the subtree under `subtree`:
    /// the session says it of a Merk that a hand-over wrote into these
    /// pages. Pages that find a subtree by its prefix need none, which
    /// is what the trait provides.
    fn told(&self, _subtree: Subtree, _host: &HostName) {}

    /// Every subtree that the pages have entered below the Merk of
    /// `subtree`, at any depth, each with what they hold of it: what a
    /// move of that Merk has to name, or to find with no node
    /// (`transactions.md` MV2). None where nothing is entered under
    /// `subtree`.
    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String>;
}
