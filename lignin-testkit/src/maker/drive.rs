//! The writes of a workload put into a forest in memory, which gives
//! each group of them to the maker of one group.
//!
//! [`Driver`] stands where GroveDB and its writer stand. It takes the
//! direct writes of a workload ([`Op`]), finds the Merk under a path by
//! the keys of the nodes that host, and puts or removes the node in a
//! [`Forest`], which keeps the trees in Merk's shape and notes what
//! changed. It makes no hash and counts no cost.
//!
//! It carries inserts and deletes at a path and a key, which is what the
//! run that ages the reference workload is made of. An element that
//! hosts is given its Merks when it is first written, each with no node.
//! When a write gives a Merk another root, the element that hosts the
//! Merk is written again with the key of that root, as GroveDB writes
//! it: so the values are GroveDB's, byte for byte.

use std::collections::HashMap;

use grovedb::{engine::lignin::hosted_by_element, Element};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{
    spine::{ValueKind, INLINE_VALUE_MAX},
    NodePlace,
};
use lignin_tree::maker::forest::{Forest, MerkId};

use crate::workload::op::{Op, Path, Write};

/// Why the driver did not take an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveError {
    /// No Merk is under the path: a key of it names no node, or a node
    /// that hosts nothing.
    NoMerk(Path),
    /// A delete names a key that has no node.
    NoNode(Path, Vec<u8>),
    /// The operation is none that the driver carries.
    NotCarried(String),
    /// The element under this key hosts a Merk whose root changed, and
    /// its bytes could not be read.
    NoValue(Vec<u8>),
    /// The element is none that GroveDB writes.
    Element(String),
}

impl std::fmt::Display for DriveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex =
            |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() };
        let shown = |path: &Path| -> String {
            let segments: Vec<String> = path.iter().map(|segment| hex(segment)).collect();
            format!("/{}", segments.join("/"))
        };
        match self {
            Self::NoMerk(path) => write!(f, "no Merk under the path {}", shown(path)),
            Self::NoNode(path, key) => {
                write!(f, "no node under the key {} at {}", hex(key), shown(path))
            }
            Self::NotCarried(what) => write!(f, "an operation the driver does not carry: {what}"),
            Self::NoValue(key) => write!(f, "the element under the key {} is not read", hex(key)),
            Self::Element(why) => write!(f, "no element: {why}"),
        }
    }
}

impl std::error::Error for DriveError {}

/// What a driver took.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Driven {
    /// The nodes that came.
    pub came: u64,
    /// The nodes that got another value.
    pub replaced: u64,
    /// The nodes that went, those that went with their hosts not counted.
    pub went: u64,
    /// The Merks that elements were given to host.
    pub hosted: u64,
    /// The elements that were written again with the key of another root
    /// of the Merk they host.
    pub named: u64,
}

/// Reads the value of the record at a place of the newest epoch, for the
/// element of a host that no write of the group has stated.
pub type ReadValue<'a> = dyn FnMut(NodePlace) -> Option<Vec<u8>> + 'a;

/// What puts the writes of a workload into one forest.
#[derive(Debug)]
pub struct Driver<'v> {
    /// The Merk under each path that a write named, in the forest that
    /// the driver was given so far.
    merks: HashMap<Path, MerkId>,
    grove_version: &'v GroveVersion,
    driven: Driven,
}

impl<'v> Driver<'v> {
    /// A driver whose elements are of `grove_version`. It is given the
    /// same forest at every call.
    pub fn new(grove_version: &'v GroveVersion) -> Self {
        Self {
            merks: HashMap::new(),
            grove_version,
            driven: Driven::default(),
        }
    }

    /// What the driver took so far.
    pub fn driven(&self) -> Driven {
        self.driven
    }

    /// The Merk under `path`: from the root Merk, each segment the key of
    /// a node, and the first Merk that the node hosts.
    fn merk(&mut self, forest: &Forest, path: &Path) -> Result<MerkId, DriveError> {
        if let Some(&merk) = self.merks.get(path) {
            return Ok(merk);
        }
        let mut merk = forest.base();
        for segment in path {
            let hosted = (forest.find(merk, segment)).and_then(|node| forest.hosted(node, 0));
            merk = hosted.ok_or_else(|| DriveError::NoMerk(path.clone()))?;
        }
        self.merks.insert(path.clone(), merk);
        Ok(merk)
    }

    /// Puts one operation of a workload into `forest`: an insert or a
    /// delete at a path and a key. A commit changes nothing here. `read`
    /// reads the value of a record of the newest epoch.
    pub fn apply(
        &mut self,
        forest: &mut Forest,
        op: &Op,
        read: &mut ReadValue<'_>,
    ) -> Result<(), DriveError> {
        let root_of =
            |forest: &Forest, merk| forest.root(merk).map(|root| forest.key(root).to_vec());
        let (merk, before) = match op {
            Op::Write(Write::Insert { path, key, element }) => {
                let merk = self.merk(forest, path)?;
                let before = root_of(forest, merk);
                self.insert(forest, merk, key, element)?;
                (merk, before)
            }
            Op::Write(Write::Delete { path, key }) => {
                let merk = self.merk(forest, path)?;
                let before = root_of(forest, merk);
                self.delete(forest, merk, path, key)?;
                (merk, before)
            }
            Op::Commit => return Ok(()),
            other => {
                let what: String = format!("{other:?}").chars().take(80).collect();
                return Err(DriveError::NotCarried(what));
            }
        };
        let root = root_of(forest, merk);
        match root == before {
            true => Ok(()),
            false => self.name_root(forest, merk, root, read),
        }
    }

    /// Writes the element that hosts `merk` again with the key `root` of
    /// the Merk's root. The root Merk has no such element.
    fn name_root(
        &mut self,
        forest: &mut Forest,
        merk: MerkId,
        root: Option<Vec<u8>>,
        read: &mut ReadValue<'_>,
    ) -> Result<(), DriveError> {
        let Some(host) = forest.host_of(merk) else {
            return Ok(());
        };
        let key = forest.key(host).to_vec();
        let bytes = match forest.stated(host) {
            Some(bytes) => bytes.to_vec(),
            None => (forest.place(host))
                .and_then(read)
                .ok_or_else(|| DriveError::NoValue(key.clone()))?,
        };
        let element = Element::deserialize(&bytes, self.grove_version)
            .map_err(|error| DriveError::Element(error.to_string()))?;
        let named = match element {
            Element::Tree(_, flags) => Element::Tree(root, flags),
            other => {
                let what: String = format!("the root of {other:?}").chars().take(80).collect();
                return Err(DriveError::NotCarried(what));
            }
        };
        let value = (named.serialize(self.grove_version))
            .map_err(|error| DriveError::Element(error.to_string()))?;
        let kind = ValueKind([
            value.first().copied().unwrap_or(0),
            value.get(1).copied().unwrap_or(0),
        ]);
        forest.put(forest.merk_of(host), &key, &value, kind, true);
        self.driven.named += 1;
        Ok(())
    }

    fn insert(
        &mut self,
        forest: &mut Forest,
        merk: MerkId,
        key: &[u8],
        element: &Element,
    ) -> Result<(), DriveError> {
        let value = (element.serialize(self.grove_version))
            .map_err(|error| DriveError::Element(error.to_string()))?;
        let kind = ValueKind([
            value.first().copied().unwrap_or(0),
            value.get(1).copied().unwrap_or(0),
        ]);
        // A record goes without the hash of its value only where a reader
        // makes that hash from the value and the value lies in the record.
        let made = matches!(
            element.underlying(),
            Element::Item(..) | Element::SumItem(..) | Element::ItemWithSumItem(..)
        );
        let keeps = !(made && value.len() <= INLINE_VALUE_MAX);
        let was = forest.find(merk, key).is_some();
        let node = forest.put(merk, key, &value, kind, keeps);
        match was {
            true => self.driven.replaced += 1,
            false => {
                self.driven.came += 1;
                let hosts = hosted_by_element(&value, [0; 32])
                    .map_err(|error| DriveError::Element(error.to_string()))?;
                for hosted in hosts {
                    forest.host(node, hosted.tree_type.discriminant());
                    self.driven.hosted += 1;
                }
            }
        }
        Ok(())
    }

    fn delete(
        &mut self,
        forest: &mut Forest,
        merk: MerkId,
        path: &Path,
        key: &[u8],
    ) -> Result<(), DriveError> {
        let hosts = (forest.find(merk, key)).is_some_and(|node| forest.hosted(node, 0).is_some());
        if !forest.remove(merk, key) {
            return Err(DriveError::NoNode(path.clone(), key.to_vec()));
        }
        // What the node hosted went with it: no path through it leads
        // anywhere now.
        if hosts {
            self.merks.clear();
        }
        self.driven.went += 1;
        Ok(())
    }
}
