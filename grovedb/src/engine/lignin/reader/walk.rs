//! The upper half of the reader for a grove: the way down to a Merk, the
//! open of it, and the read of one element.
//!
//! Everything here is said in the terms of the seam
//! (`grovedb_merk::store::lignin::reader::Lower`): a Merk and a node are
//! names that the lower half gave, and a record shows a key, lengths, a
//! feature and its children. What a read is charged is worked out here,
//! from those lengths, by the rules of the functions that Merk's path
//! goes through. A function here that follows one of them names it.

use grovedb_costs::{CostsExt, OperationCost};
use grovedb_merk::{
    cost_model::HANDLE_COST_MODEL as MODEL,
    element::tree_type::ElementTreeTypeExtensions,
    error::MerkErrorLazyExt,
    store::lignin::reader::{Lower, Record, Rule, Stop},
    Error as MerkError, MerkType, TreeType,
};
use grovedb_version::version::GroveVersion;
use grovedb_visualize::DebugByteVectors;

use super::charge;
use crate::{Element, Error};

/// A grove version one of whose functions on the way of the read is
/// another than the reader says.
pub(super) const VERSION: Rule = Rule("a grove version whose read the reader does not say");
/// A tree that keeps its data as flat records and in no Merk.
pub(super) const FLAT_RECORDS: Rule = Rule("a tree that keeps flat records");
/// A read below the seam failed. What Merk's path answers then, and what
/// it charges, is Merk's to say.
pub(super) const FAILED: Rule = Rule("a read that failed below the seam");

/// The longest segment of a path (`crate::util::validate_path_segment_lengths`).
const MAX_SEGMENT_LEN: usize = 255;

/// Why a read of the upper half ended with no answer of its own.
pub(super) enum Halt {
    /// The read is passed on to Merk's path.
    Passed(Rule),
    /// The read ends with this error, as it does through Merk.
    Failed(Error),
}

impl From<Error> for Halt {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl From<Stop> for Halt {
    /// A lower half that failed says nothing of what Merk's path answers:
    /// the read is passed on, and Merk's path makes it.
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Passed(rule) => Self::Passed(rule),
            Stop::Failed(_) => Self::Passed(FAILED),
        }
    }
}

pub(super) type Walked<T> = Result<T, Halt>;

/// Which caller of `open_merk` an open is made for, by which the error
/// of a host that is not read is worded (`OpenMerkErrorsCompat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenFor {
    /// `GroveDb::open_transactional_merk_at_path`.
    AtPath,
    /// `compat::merk_optional_tx`.
    OptionalTx,
}

/// A Merk that the walk has come to, from which a Merk below it is gone
/// down to without the way from the base.
pub(super) struct Near<L: Lower> {
    /// The Merk.
    pub(super) merk: L::Merk,
    /// How many segments its path has: it is the Merk at the first
    /// `depth` segments of every path that is gone down to from it.
    pub(super) depth: usize,
}

impl<L: Lower> Clone for Near<L> {
    fn clone(&self) -> Self {
        Self {
            merk: self.merk.clone(),
            depth: self.depth,
        }
    }
}

/// What a lower half could not say of a record it gave: passed on, as a
/// read that failed.
pub(super) fn said<T>(of_the_record: Result<T, MerkError>) -> Walked<T> {
    of_the_record.map_err(|_| Halt::Passed(FAILED))
}

fn undecoded(error: impl std::fmt::Display) -> MerkError {
    MerkError::CorruptedData(format!("unable to deserialize element: {error}"))
}

pub(super) fn lens<S: AsRef<[u8]>>(path: &[S]) -> impl Iterator<Item = usize> + '_ {
    path.iter().map(|segment| segment.as_ref().len())
}

/// A Merk as an open of it leaves it.
pub(super) struct OpenMerk<L: Lower> {
    /// The Merk.
    pub(super) merk: L::Merk,
    /// The node that Merk holds as the root of its tree after the open:
    /// the one under the key that the element of the host names, or that
    /// the root-key record names for the Merk that no element hosts.
    /// `None` for a Merk that is opened with no node.
    pub(super) root: Option<L::Record>,
    /// Whether Merk opens it as a layered Merk, and not as the base Merk.
    pub(super) layered: bool,
    /// The type of tree that Merk opens it as: that of the element which
    /// hosts it, and a plain tree for the Merk that no element hosts.
    pub(super) tree_type: TreeType,
}

impl<L: Lower> Clone for OpenMerk<L> {
    fn clone(&self) -> Self {
        Self {
            merk: self.merk.clone(),
            root: self.root.clone(),
            layered: self.layered,
            tree_type: self.tree_type,
        }
    }
}

/// One read of the upper half, on a lower half that was made for it.
pub(super) struct Walk<'v, L: Lower> {
    pub(super) lower: L,
    pub(super) grove_version: &'v GroveVersion,
}

impl<'v, L: Lower> Walk<'v, L> {
    pub(super) fn new(lower: L, grove_version: &'v GroveVersion) -> Self {
        Self {
            lower,
            grove_version,
        }
    }

    /// Passes a point read on that a function of another version than the
    /// reader says would make: the open of a Merk by its path
    /// (`open_merk_v0`) and the functions of `Element` under it.
    pub(super) fn point_read_is_said(&self) -> Walked<()> {
        let element = &self.grove_version.grovedb_versions.element;
        let carries_at_the_write = matches!(
            crate::propagation::rules(self.grove_version).map(|rules| rules.carrier()),
            Ok(grovedb_merk::cost_model::Carrier::Write)
        );
        let said = carries_at_the_write
            && element.get == 0
            && element.get_optional == 0
            && element.get_from_storage == 0
            && element.get_optional_from_storage <= 1;
        match said {
            true => Ok(()),
            false => Err(Halt::Passed(VERSION)),
        }
    }

    /// The element in `record`, a record of `merk`, or the error of an
    /// element that does not decode.
    pub(super) fn element(
        &mut self,
        merk: &L::Merk,
        record: &L::Record,
    ) -> Walked<Result<Element, MerkError>> {
        let value = self.lower.value(merk, record)?;
        Ok(Element::deserialize(value, self.grove_version).map_err(undecoded))
    }

    /// The Merk at `path`, with nothing charged, or `None` where no
    /// element hosts a Merk there.
    ///
    /// Merk's path finds the Merk by the name of its path and reads no
    /// element on the way. A lower half that names a Merk so is asked for
    /// it. One that names a Merk from its host goes down through the
    /// element under each segment: from `near`, a Merk on the path that
    /// the walk has come to already, or from the base.
    pub(super) fn way_down<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        near: Option<&Near<L>>,
    ) -> Walked<Option<L::Merk>> {
        if path.is_empty() {
            return Ok(Some(self.lower.base()?));
        }
        if let Some(merk) = self.lower.at(path)? {
            return Ok(Some(merk));
        }
        let (mut merk, from) = match near {
            Some(near) if near.depth <= path.len() => (near.merk.clone(), near.depth),
            _ => (self.lower.base()?, 0),
        };
        for depth in from..path.len() {
            let key = path[depth].as_ref();
            let found = self.lower.find(&merk, &path[..depth], key)?;
            let element = match &found {
                // An element on the way that does not decode is one that
                // Merk's path does not read.
                Some(record) => Some(said(self.element(&merk, record)?)?),
                None => None,
            };
            let hosts = element.as_ref().and_then(Element::root_key_and_tree_type);
            let (Some(record), Some((_, tree_type))) = (found, hosts) else {
                self.lower.none_at(path)?;
                return Ok(None);
            };
            if tree_type.uses_non_merk_data_storage() {
                return Err(Halt::Passed(FLAT_RECORDS));
            }
            merk = self.lower.hosted(&record, 0, &path[..=depth])?;
        }
        Ok(Some(merk))
    }

    /// The node under `key` of `merk`, the Merk at `path`, as one read of
    /// it through a handle finds it, with the length of Merk's record of
    /// it, which the read is charged by. The caller charges the read.
    ///
    /// It follows `LigninNodeStore::read`, which charges the length of
    /// the record of the node it found, and a miss as a read of nothing.
    fn node<S: AsRef<[u8]>>(
        &mut self,
        merk: &L::Merk,
        path: &[S],
        key: &[u8],
    ) -> Walked<Option<(L::Record, usize)>> {
        let Some(record) = self.lower.find(merk, path, key)? else {
            return Ok(None);
        };
        let len = said(record.record_len())?;
        Ok(Some((record, len)))
    }

    /// `open_merk_v0` for the Merk that no element hosts:
    /// `Merk::open_base`, which reads the root-key record and the node it
    /// names.
    fn open_base(&mut self, cost: &mut OperationCost) -> Walked<OpenMerk<L>> {
        let merk = self.lower.base()?;
        let root_key = self.lower.base_root_key()?;
        *cost += MODEL.read(root_key.as_ref().map(Vec::len));
        let root = match &root_key {
            None => None,
            Some(root_key) => {
                let found = self.node::<&[u8]>(&merk, &[], root_key)?;
                *cost += MODEL.read(found.as_ref().map(|(_, len)| *len));
                found.map(|(record, _)| record)
            }
        };
        Ok(OpenMerk {
            merk,
            root,
            layered: false,
            tree_type: TreeType::NormalTree,
        })
    }

    /// The read of the element under `key` of `merk`, the Merk at `path`,
    /// that hosts the Merk which is opened: `Element::get_from_storage`,
    /// with what it charges. `merk` is `None` where no element hosts a
    /// Merk at `path`, which reads as a Merk with no node.
    ///
    /// It follows `get_from_storage` and `get_optional_from_storage_v0`
    /// and `_v1` of `merk/src/element/get.rs`.
    fn host<S: AsRef<[u8]>>(
        &mut self,
        merk: Option<&L::Merk>,
        path: &[S],
        key: &[u8],
        cost: &mut OperationCost,
    ) -> Walked<Result<(L::Record, Element), MerkError>> {
        let found = match merk {
            Some(merk) => self.node(merk, path, key)?.map(|found| (merk, found)),
            None => None,
        };
        let Some((merk, (record, len))) = found else {
            *cost += MODEL.read(None);
            return Ok(Err(MerkError::PathKeyNotFound(format!(
                "key not found in Merk for get from storage: {}",
                hex::encode(key)
            ))));
        };
        let node_type = said(record.feature())?.node_type();
        let mut charged = MODEL.read(Some(len));
        let element = match self.element(merk, &record)? {
            Ok(element) => element,
            Err(error) => {
                *cost += charged;
                return Ok(Err(error));
            }
        };
        let (key_len, value_len) = (key.len() as u32, record.value_len());
        let versions = &self.grove_version.grovedb_versions.element;
        let loaded = match versions.get_optional_from_storage {
            0 => charge::loaded_bytes_v0(key_len, value_len, &element),
            _ => charge::loaded_bytes_v1(key_len, value_len, node_type, &element),
        };
        if let Some(loaded) = loaded {
            charged.storage_loaded_bytes = loaded;
        }
        *cost += charged;
        Ok(Ok((record, element)))
    }

    /// The open of the Merk at `path` for a read, with what it is
    /// charged: `open_merk_v0`, as `GroveDb::open_transactional_merk_at_path`
    /// calls it.
    pub(super) fn open<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        cost: &mut OperationCost,
    ) -> Walked<OpenMerk<L>> {
        self.open_for(path, OpenFor::AtPath, None, cost)
    }

    /// The open of the Merk at `path` for a read, with what it is
    /// charged: `open_merk_v0`, as the caller `of` calls it. The way down
    /// to the host of the Merk begins at `near` where one is given.
    pub(super) fn open_for<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        of: OpenFor,
        near: Option<&Near<L>>,
        cost: &mut OperationCost,
    ) -> Walked<OpenMerk<L>> {
        if lens(path).any(|len| len > MAX_SEGMENT_LEN) {
            return Err(Halt::Failed(Error::InvalidInput(
                "path segment length must be at most 255 bytes",
            )));
        }
        *cost += MODEL.open_by_path(lens(path));
        let Some((key, above)) = path.split_last() else {
            return self.open_base(cost);
        };
        let key = key.as_ref();
        *cost += MODEL.open_by_path(lens(above));
        let host_merk = self.way_down(above, near)?;
        let (record, element) = match self.host(host_merk.as_ref(), above, key, cost)? {
            Ok(host) => host,
            Err(error) => {
                let above = above.iter().map(|segment| segment.as_ref().to_vec());
                return Err(Halt::Failed(match of {
                    OpenFor::AtPath => Error::InvalidParentLayerPath(format!(
                        "could not get key {} for parent {:?} of subtree: {}",
                        hex::encode(key),
                        DebugByteVectors(above.collect()),
                        Error::from(error)
                    )),
                    OpenFor::OptionalTx => Error::PathParentLayerNotFound(format!(
                        "could not get key for parent of subtree optional on tx: {}",
                        Error::from(error)
                    )),
                }));
            }
        };
        let Some((root_key, tree_type)) = element.root_key_and_tree_type() else {
            return Err(Halt::Failed(Error::CorruptedPath(
                "cannot open a subtree as parent exists but is not a tree".to_string(),
            )));
        };
        if tree_type.uses_non_merk_data_storage() {
            return Err(Halt::Passed(FLAT_RECORDS));
        }
        let merk = match self.lower.at(path)? {
            Some(merk) => merk,
            None => self.lower.hosted(&record, 0, path)?,
        };
        // `Merk::open_layered_with_root_key`: the node under the key that
        // the element names, and a Merk with no node where there is none.
        let root = match root_key {
            None => None,
            Some(root_key) => {
                let found = self.node(&merk, path, root_key)?;
                *cost += MODEL.read(found.as_ref().map(|(_, len)| *len));
                found.map(|(record, _)| record)
            }
        };
        Ok(OpenMerk {
            merk,
            root,
            layered: true,
            tree_type,
        })
    }

    /// `Element::get_optional` on the Merk `at`, the Merk at `path`, that
    /// was just opened: the root answers for its own key and for a side
    /// it has no child on where the cache is allowed, and any other key
    /// is one read.
    ///
    /// It follows `Merk::get` (`get_node_fn`, `get_node_direct_fn`) of
    /// `merk/src/merk/get.rs`.
    pub(super) fn element_under<S: AsRef<[u8]>>(
        &mut self,
        at: &OpenMerk<L>,
        path: &[S],
        key: &[u8],
        allow_cache: bool,
        cost: &mut OperationCost,
    ) -> Walked<Result<Option<Element>, MerkError>> {
        let held = match (&at.root, allow_cache) {
            (None, true) => return Ok(Ok(None)),
            (Some(root), true) if key == root.key() => Some(root.clone()),
            (Some(root), true) if !root.has_child(key < root.key()) => return Ok(Ok(None)),
            _ => None,
        };
        let record = match held {
            Some(root) => root,
            None => {
                let found = self.node(&at.merk, path, key)?;
                // The value is read with the node, before the read is
                // charged.
                let element = match &found {
                    Some((record, _)) => Some(self.element(&at.merk, record)?),
                    None => None,
                };
                *cost += MODEL.read(found.as_ref().map(|(_, len)| *len));
                return Ok(element.transpose());
            }
        };
        Ok(self.element(&at.merk, &record)?.map(Some))
    }

    /// `GroveDb::get_raw_on_transaction_caching_optional`: the element
    /// under `key` of the Merk at `path`, as it is stored. `shown` is the
    /// path as an error names it.
    pub(super) fn get<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        shown: &dyn std::fmt::Display,
        key: &[u8],
        allow_cache: bool,
        cost: &mut OperationCost,
    ) -> Walked<Element> {
        let at = self.open_to_get(path, cost)?;
        let found = self.get_in(&at, path, shown, key, allow_cache, cost)?;
        found.map_err(Halt::Failed)
    }

    /// The open that `GroveDb::get_raw_on_transaction_caching_optional`
    /// makes of the Merk at `path`, with what it is charged and with the
    /// error that function gives for a host that is not read.
    pub(super) fn open_to_get<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        cost: &mut OperationCost,
    ) -> Walked<OpenMerk<L>> {
        self.point_read_is_said()?;
        match self.open(path, cost) {
            Err(Halt::Failed(Error::InvalidParentLayerPath(text))) => {
                Err(Halt::Failed(Error::PathParentLayerNotFound(text)))
            }
            opened => opened,
        }
    }

    /// `Element::get` on the Merk `at`, the Merk at `path`, that was just
    /// opened, with the context that its caller gives the error of a key
    /// that holds no element: the path, as `shown` names it.
    pub(super) fn get_in<S: AsRef<[u8]>>(
        &mut self,
        at: &OpenMerk<L>,
        path: &[S],
        shown: &dyn std::fmt::Display,
        key: &[u8],
        allow_cache: bool,
        cost: &mut OperationCost,
    ) -> Walked<Result<Element, Error>> {
        let found = self.element_under(at, path, key, allow_cache, cost)?;
        let found = found.and_then(|element| {
            element.ok_or_else(|| {
                let key_single_byte = match key {
                    [byte] => format!("({byte} in decimal) "),
                    _ => String::new(),
                };
                let root_key = at.root.as_ref().map(|root| hex::encode(root.key()));
                MerkError::PathKeyNotFound(format!(
                    "get: key 0x{} {}not found in Merk that has a root key [{}] and is of type {}",
                    hex::encode(key),
                    key_single_byte,
                    root_key.unwrap_or("None".to_string()),
                    match at.layered {
                        true => MerkType::LayeredMerk,
                        false => MerkType::BaseMerk,
                    },
                ))
            })
        });
        let found = found
            .wrap_with_cost(OperationCost::default())
            .add_context_with(|| format!("path is {shown}"));
        Ok(found.value.map_err(Error::from))
    }

    /// `Element::get_optional` on the Merk `at`, the Merk at `path`, that
    /// was just opened, with the path added to its error as `shown` names
    /// it.
    pub(super) fn get_optional_in<S: AsRef<[u8]>>(
        &mut self,
        at: &OpenMerk<L>,
        path: &[S],
        shown: &dyn std::fmt::Display,
        key: &[u8],
        allow_cache: bool,
        cost: &mut OperationCost,
    ) -> Walked<Result<Option<Element>, Error>> {
        let found = self.element_under(at, path, key, allow_cache, cost)?;
        let found = found
            .wrap_with_cost(OperationCost::default())
            .add_context_with(|| format!("path is {shown}"));
        Ok(found.value.map_err(Error::from))
    }

    /// `GroveDb::get_raw_optional_on_transaction_caching_optional`: the
    /// element under `key` of the Merk at `path`, as it is stored, or
    /// `None` where there is none or the path leads to no Merk.
    pub(super) fn get_optional<S: AsRef<[u8]>>(
        &mut self,
        path: &[S],
        key: &[u8],
        allow_cache: bool,
        cost: &mut OperationCost,
    ) -> Walked<Option<Element>> {
        self.point_read_is_said()?;
        let at = match self.open(path, cost) {
            Err(Halt::Failed(
                Error::InvalidParentLayerPath(_) | Error::PathParentLayerNotFound(_),
            )) => return Ok(None),
            opened => opened?,
        };
        let found = self.element_under(&at, path, key, allow_cache, cost)?;
        found.map_err(|error| Halt::Failed(error.into()))
    }
}
