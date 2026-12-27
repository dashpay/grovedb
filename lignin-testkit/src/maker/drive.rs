//! The driver's forest: the writes of a workload put into a forest in
//! memory, which gives each group of them to the maker of one group.
//!
//! [`Driver`] stands where GroveDB and its writer stand. It takes the
//! direct writes of a workload ([`Op`]), finds the Merk under a path by
//! the keys of the nodes that host, and puts or removes the node:
//! [`lignin_tree::maker::forest::Forest`] keeps the trees in Merk's
//! shape and notes what changed. It makes no hash and counts no cost.
//!
//! It carries inserts and deletes at a path and a key, which is what the
//! run that ages the reference workload is made of. An element that
//! hosts is given its Merks when it is first written, each with no node.

use std::collections::HashMap;

use grovedb::{engine::lignin::hosted_by_element, Element};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::spine::{ValueKind, INLINE_VALUE_MAX};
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
}

/// A forest that takes the writes of a workload.
#[derive(Debug)]
pub struct Driver<'v> {
    forest: Forest,
    merks: HashMap<Path, MerkId>,
    grove_version: &'v GroveVersion,
    driven: Driven,
}

impl<'v> Driver<'v> {
    /// A driver over `forest`, whose elements are of `grove_version`.
    pub fn new(forest: Forest, grove_version: &'v GroveVersion) -> Self {
        Self {
            forest,
            merks: HashMap::new(),
            grove_version,
            driven: Driven::default(),
        }
    }

    /// The forest.
    pub fn forest(&self) -> &Forest {
        &self.forest
    }

    /// The forest, to take a group from and to give what was made of it.
    pub fn forest_mut(&mut self) -> &mut Forest {
        &mut self.forest
    }

    /// What the driver took so far.
    pub fn driven(&self) -> Driven {
        self.driven
    }

    /// The Merk under `path`: from the root Merk, each segment the key of
    /// a node, and the first Merk that the node hosts.
    fn merk(&mut self, path: &Path) -> Result<MerkId, DriveError> {
        if let Some(&merk) = self.merks.get(path) {
            return Ok(merk);
        }
        let mut merk = self.forest.base();
        for segment in path {
            let hosted =
                (self.forest.find(merk, segment)).and_then(|node| self.forest.hosted(node, 0));
            merk = hosted.ok_or_else(|| DriveError::NoMerk(path.clone()))?;
        }
        self.merks.insert(path.clone(), merk);
        Ok(merk)
    }

    /// Takes one operation of a workload: an insert or a delete at a
    /// path and a key. A commit changes nothing here.
    pub fn apply(&mut self, op: &Op) -> Result<(), DriveError> {
        match op {
            Op::Write(Write::Insert { path, key, element }) => self.insert(path, key, element),
            Op::Write(Write::Delete { path, key }) => self.delete(path, key),
            Op::Commit => Ok(()),
            other => {
                let what: String = format!("{other:?}").chars().take(80).collect();
                Err(DriveError::NotCarried(what))
            }
        }
    }

    fn insert(&mut self, path: &Path, key: &[u8], element: &Element) -> Result<(), DriveError> {
        let merk = self.merk(path)?;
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
        let was = self.forest.find(merk, key).is_some();
        let node = self.forest.put(merk, key, &value, kind, keeps);
        match was {
            true => self.driven.replaced += 1,
            false => {
                self.driven.came += 1;
                let hosts = hosted_by_element(&value, [0; 32])
                    .map_err(|error| DriveError::Element(error.to_string()))?;
                for hosted in hosts {
                    self.forest.host(node, hosted.tree_type.discriminant());
                    self.driven.hosted += 1;
                }
            }
        }
        Ok(())
    }

    fn delete(&mut self, path: &Path, key: &[u8]) -> Result<(), DriveError> {
        let merk = self.merk(path)?;
        let hosts =
            (self.forest.find(merk, key)).is_some_and(|node| self.forest.hosted(node, 0).is_some());
        if !self.forest.remove(merk, key) {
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
