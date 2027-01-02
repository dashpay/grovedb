//! Pages that were built from a grove, held to that grove and counted.

use std::collections::{BTreeMap, HashMap};

use grovedb::{engine::lignin::hosted_by_element, GroveDb, RocksDbEngine, Transaction};
use grovedb_merk::tree::{
    hash::{kv_digest_to_kv_hash, value_hash},
    kv::ValueDefinedCostType,
    TreeNode, NULL_HASH,
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, Storage, StorageContext};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    check_row,
    rows::{NamespaceEntry, Row},
    spine::{HostedMerk, Hosting},
    PageKind,
};
use lignin_store::v2::{PageNumber, Pages};
use lignin_tree::maker::{
    check::{top, CheckError, Seen, Walk},
    Placed,
};

use super::feed::{Fed, ROOT};

type NoCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

/// How many records lie on a way of each number of pages.
pub type Ways = BTreeMap<u32, u64>;

/// The mean of the pages on a way, and the most.
pub fn mean_and_most(ways: &Ways) -> (f64, u32) {
    let (sum, count) = (ways.iter()).fold((0u64, 0u64), |(sum, count), (pages, records)| {
        (sum + u64::from(*pages) * records, count + records)
    });
    let most = ways.keys().next_back().copied().unwrap_or(0);
    (sum as f64 / count.max(1) as f64, most)
}

/// What the pages of a store were measured to be.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Measured {
    /// The pages that the walk reached, by kind.
    pub pages: BTreeMap<String, u64>,
    /// The records of the spine.
    pub records: u64,
    /// The bytes they take with their slots.
    pub spine_bytes: u64,
    /// The values outside their records.
    pub outside: u64,
    /// The rows of the flat tree.
    pub rows: u64,
    /// The pages of the table that nothing names.
    pub lost: u64,
    /// Those pages, each by its number and its kind: a page that is not
    /// read, or whose first byte is the code of no kind, has none.
    pub lost_pages: Vec<(u64, Option<PageKind>)>,
    /// The entries of value pages that no record names.
    pub unnamed_values: u64,
    /// The Merks that the records of elements name as hosted with the
    /// tree type that the element gives the Merk at that place
    /// (`grovedb::engine::lignin::hosted_by_element`).
    pub tree_types_held: u64,
    /// The key of the first record that names a Merk it hosts with
    /// another tree type than its element gives the Merk at that place,
    /// where there is one. The measure does not fail for it: its caller
    /// says what it is held to.
    pub other_tree_type: Option<Vec<u8>>,
    /// The spine pages on the way to each record whose element hosts
    /// nothing: what a get of it passes.
    pub ways_of_gets: Ways,
    /// The same for every record.
    pub ways_of_all: Ways,
    /// The pages of the top of the spine, by level, for three levels.
    pub top: [u64; 3],
    /// The records that were held to Merk's own record of their node,
    /// byte for byte.
    pub held_to_the_source: u64,
    /// Whether the root hash that Merk makes of the root's record was
    /// held to the grove's.
    pub root_hash_held: bool,
}

/// Why pages are not the grove they were built from.
#[derive(Debug)]
pub enum Mismatch {
    /// The pages are not ones a reader may rely on.
    Check(CheckError),
    /// The source did not read.
    Source(String),
    /// A record of the pages is not the record the source holds.
    Record {
        /// The record's key.
        key: Vec<u8>,
        /// What differs.
        what: &'static str,
    },
    /// The pages hold another number of nodes than the feed gave.
    Nodes {
        /// The records of the pages.
        pages: u64,
        /// The nodes the feed counted.
        fed: u64,
    },
    /// The root hash that Merk makes of the root's record is not the
    /// grove's.
    RootHash,
    /// A row of the flat tree is no row of the format, or the root Merk's
    /// entry does not name its root.
    Row(Vec<u8>),
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        match self {
            Self::Check(error) => write!(f, "{error}"),
            Self::Source(what) => write!(f, "the source: {what}"),
            Self::Record { key, what } => {
                write!(
                    f,
                    "the record under the key {}: {what} is not the source's",
                    hex(key)
                )
            }
            Self::Nodes { pages, fed } => {
                write!(
                    f,
                    "the pages hold {pages} records and the feed gave {fed} nodes"
                )
            }
            Self::RootHash => {
                f.write_str("the root hash made of the root's record is not the grove's")
            }
            Self::Row(key) => write!(
                f,
                "the row {} of the flat tree is not what it has to be",
                hex(key)
            ),
        }
    }
}

impl std::error::Error for Mismatch {}

impl From<CheckError> for Mismatch {
    fn from(error: CheckError) -> Self {
        Self::Check(error)
    }
}

/// Merk's record of the node that `seen` is the record of, made again
/// from the pages alone: the links with the children's keys, the
/// feature, the kv hash, the value hash and the value.
pub fn merk_record(seen: &Seen<'_>) -> Vec<u8> {
    let node = &seen.node;
    let mut merk = Vec::with_capacity(256 + seen.value.len());
    for (side, link) in [node.left, node.right].into_iter().enumerate() {
        let Some(link) = link else {
            merk.push(0);
            continue;
        };
        merk.extend_from_slice(&[1, link.key_len]);
        merk.extend_from_slice(seen.child_keys[side]);
        merk.extend_from_slice(link.hash);
        merk.extend_from_slice(&[link.heights.left, link.heights.right]);
        merk.extend_from_slice(link.aggregate);
    }
    merk.extend_from_slice(node.feature);
    let value_hash = match node.value_hash {
        Some(kept) => *kept,
        None => value_hash(seen.value).unwrap(),
    };
    merk.extend_from_slice(&kv_digest_to_kv_hash(node.key, &value_hash).unwrap());
    merk.extend_from_slice(&value_hash);
    merk.extend_from_slice(seen.value);
    merk
}

/// A Merk of the source: the node that hosts it and its position there,
/// the prefix of its records, and the path of the element that hosts it.
type Named = (Option<(u64, usize)>, [u8; 32], Vec<Vec<u8>>);

/// The Merks that hosts named, each by its host and its position there:
/// the prefix of its records and the path of the element that hosts it.
type Waiting = HashMap<(u64, usize), ([u8; 32], Vec<Vec<u8>>)>;

/// The grove that pages were built from, asked for the record of each
/// node the walk passes.
struct Source<'a> {
    db: &'a GroveDb<RocksDbEngine>,
    transaction: Transaction<'a, RocksDbEngine>,
    /// The Merks that hosts named and the walk has not come to.
    named: Waiting,
    /// The Merk the walk is in.
    current: Named,
}

impl Source<'_> {
    /// Holds `made`, Merk's record as the pages give it, to the record
    /// the source keeps of the same node, and notes the Merks that the
    /// node's element hosts.
    fn holds(&mut self, seen: &Seen<'_>, made: &[u8]) -> Result<(), Mismatch> {
        let differs = |what| Mismatch::Record {
            key: seen.node.key.to_vec(),
            what,
        };
        let host = seen.host.map(|(host, position)| (host.get(), position));
        if self.current.0 != host {
            let (prefix, path) = (host.and_then(|host| self.named.remove(&host)))
                .ok_or_else(|| differs("the Merk it lies in"))?;
            self.current = (host, prefix, path);
        }
        let (_, prefix, path) = &mut self.current;
        let storage = self.db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(*prefix, None, &self.transaction)
            .unwrap();
        let record = (context.get(seen.node.key).unwrap())
            .map_err(|error| Mismatch::Source(error.to_string()))?
            .ok_or_else(|| differs("the node"))?;
        if record != made {
            return Err(differs("Merk's record"));
        }
        if let Hosting::Merks(merks) = &seen.node.hosting {
            path.push(seen.node.key.to_vec());
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let hosted = hosted_by_element(seen.value, own)
                .map_err(|error| Mismatch::Source(error.to_string()));
            let below = path.clone();
            path.pop();
            let hosted = hosted?;
            if hosted.len() != merks.len() {
                return Err(differs("the count of the subtrees it hosts"));
            }
            for (position, hosted) in hosted.into_iter().enumerate() {
                (self.named).insert(
                    (seen.node.identity.get(), position),
                    (hosted.prefix, below.clone()),
                );
            }
        }
        Ok(())
    }
}

/// Walks the pages that `fed` names, holds them to what a reader relies
/// on and counts them. With `db`, the grove they were built from, every
/// record is held to Merk's own record of its node, byte for byte, and
/// the root hash that Merk makes of the root's record to the grove's.
pub fn measure<P: Pages>(
    pages: &P,
    fed: &Fed,
    db: Option<(&GroveDb<RocksDbEngine>, &GroveVersion)>,
) -> Result<Measured, Mismatch> {
    measure_at(pages, fed.root, fed.flat_root, Some(fed.counts.nodes), db)
}

/// How many of `merks`, the Merks that the record of an element names
/// as hosted, have the tree type that the element with the bytes
/// `value` gives the Merk at their place, and whether one of them has
/// another. The order of the Merks that an element hosts is the
/// element's, whatever the prefix of its own subtree; bytes that are no
/// element, and a place that the element has no Merk at, are held to
/// nothing.
fn tree_types_of(merks: impl Iterator<Item = HostedMerk>, value: &[u8]) -> (u64, bool) {
    let Ok(hosted) = hosted_by_element(value, [0; 32]) else {
        return (0, false);
    };
    let (mut held, mut other) = (0, false);
    for (merk, hosted) in merks.zip(&hosted) {
        match merk.tree_type == hosted.tree_type.discriminant() {
            true => held += 1,
            false => other = true,
        }
    }
    (held, other)
}

/// As [`measure`], of pages that no feed of this process built: `base`
/// is where the root of the root Merk lies, as the entry of the root
/// Merk among the namespaces says
/// ([`run::base_of`](super::run::base_of)), and `flat_root` the root of
/// the flat tree. `nodes` is how many nodes the pages have to hold,
/// where their reader knows it: a walk of the grove counts them
/// ([`walk_only`](super::feed::walk_only)).
pub fn measure_at<P: Pages>(
    pages: &P,
    base: Placed,
    flat_root: Option<PageNumber>,
    nodes: Option<u64>,
    db: Option<(&GroveDb<RocksDbEngine>, &GroveVersion)>,
) -> Result<Measured, Mismatch> {
    let mut measured = Measured::default();
    let mut walk = Walk::new(pages);
    let mut source = db.map(|(db, _)| Source {
        db,
        transaction: db.start_transaction(),
        named: HashMap::new(),
        current: (None, ROOT, Vec::new()),
    });
    let mut mismatch = None;
    let mut root_record: Option<(Vec<u8>, Vec<u8>)> = None;
    if let Some(root) = base.root {
        walk.merk(root, base.own_value_pages, &mut |seen| {
            measured.records += 1;
            *measured.ways_of_all.entry(seen.pages).or_default() += 1;
            if seen.node.hosting == Hosting::Nothing {
                *measured.ways_of_gets.entry(seen.pages).or_default() += 1;
            }
            if let Hosting::Merks(merks) = &seen.node.hosting {
                let (held, other) = tree_types_of(merks.iter(), seen.value);
                measured.tree_types_held += held;
                if other && measured.other_tree_type.is_none() {
                    measured.other_tree_type = Some(seen.node.key.to_vec());
                }
            }
            let Some(source) = &mut source else {
                return;
            };
            if mismatch.is_some() {
                return;
            }
            let made = merk_record(seen);
            match source.holds(seen, &made) {
                Ok(()) => measured.held_to_the_source += 1,
                Err(found) => mismatch = Some(found),
            }
            if seen.place == root {
                root_record = Some((seen.node.key.to_vec(), made));
            }
        })?;
    }
    if let Some(mismatch) = mismatch {
        return Err(mismatch);
    }
    if let Some(flat_root) = flat_root {
        let mut bad = None;
        walk.flat(flat_root, &mut |key, value| {
            measured.rows += 1;
            if bad.is_some() {
                return;
            }
            if check_row(key, value).is_err() {
                bad = Some(key.to_vec());
            }
            // The root Merk's entry names the root that the feed stated.
            if let Ok(Row::Namespace { prefix, .. }) = Row::of(key)
                && *prefix == ROOT
            {
                let stated = NamespaceEntry::read(value)
                    .ok()
                    .and_then(|entry| entry.unhosted);
                if stated.map(|merk| merk.root) != Some(base.root) {
                    bad = Some(key.to_vec());
                }
            }
        })?;
        if let Some(key) = bad {
            return Err(Mismatch::Row(key));
        }
    }
    let census = walk.census();
    measured.spine_bytes = census.spine_bytes;
    measured.outside = census.outside;
    let lost = walk.lost(pages.numbers());
    measured.lost = lost.len() as u64;
    measured.lost_pages = (lost.into_iter())
        .map(|page| {
            let kind = (pages.page(page).ok()).and_then(|image| PageKind::from_code(image[0]).ok());
            (u64::from(page.get()), kind)
        })
        .collect();
    measured.unnamed_values = walk.unnamed_values() as u64;
    for kind in walk.reached().values() {
        *measured.pages.entry(kind.to_string()).or_default() += 1;
    }
    if let Some(root) = base.root {
        for (_, level) in top(pages, root, 3)? {
            measured.top[usize::from(level) - 1] += 1;
        }
    }
    if let Some(nodes) = nodes
        && measured.records != nodes
    {
        return Err(Mismatch::Nodes {
            pages: measured.records,
            fed: nodes,
        });
    }
    if let Some((db, version)) = db {
        let failed = |error: &dyn std::fmt::Display| Mismatch::Source(error.to_string());
        // A root Merk with no node has the hash of no tree.
        let made = match root_record {
            Some((key, record)) => {
                let tree = TreeNode::decode_raw(&record, key, None::<NoCost>, version);
                tree.map_err(|error| failed(&error))?.hash().unwrap()
            }
            None => NULL_HASH,
        };
        let grove = (db.root_hash(None, version).unwrap()).map_err(|error| failed(&error))?;
        if made != grove {
            return Err(Mismatch::RootHash);
        }
        measured.root_hash_held = true;
    }
    Ok(measured)
}

#[cfg(test)]
mod tests {
    use grovedb::Element;
    use grovedb_merk::tree_type::TreeType;
    use lignin_format::v2::Generation;

    use super::*;

    /// The record of an element names each Merk that the element hosts
    /// with the tree type that the element gives it: a Merk of a sum
    /// tree that a record names as the Merk of a plain tree is found,
    /// and bytes that are no tree are held to nothing.
    #[test]
    fn a_hosted_merk_is_held_to_the_tree_type_of_its_element() {
        let version = GroveVersion::latest();
        let named = |tree_type: TreeType| HostedMerk {
            tree_type: tree_type.discriminant(),
            generation: Generation::MIN,
            root: None,
            unlinked: false,
            own_value_pages: false,
        };
        let sum_tree = Element::empty_sum_tree()
            .serialize(version)
            .expect("an element");
        let as_it_is = [named(TreeType::SumTree)];
        assert_eq!(tree_types_of(as_it_is.into_iter(), &sum_tree), (1, false));
        let as_a_plain_tree = [named(TreeType::NormalTree)];
        assert_eq!(
            tree_types_of(as_a_plain_tree.into_iter(), &sum_tree),
            (0, true)
        );
        let item = Element::new_item(vec![1])
            .serialize(version)
            .expect("an element");
        assert_eq!(tree_types_of(as_it_is.into_iter(), &item), (0, false));
        assert_eq!(tree_types_of(as_it_is.into_iter(), &[0xff; 3]), (0, false));
    }
}
