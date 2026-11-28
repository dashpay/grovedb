//! The records a transaction keeps of its stop points: the boundary of a
//! subtree, in the subtree's own meta column, and the marks, in the meta
//! column of the root subtree.
//!
//! Neither is in a committed state: a finalize removes every one of them,
//! and a commit is refused while a mark stands.

use grovedb_merk::{tree::AggregateData, tree_type::TreeType, CryptoHash};

use crate::{batch::NonMerkTreeMeta, Error};

/// The key of a subtree's boundary in its meta column.
pub(crate) const BOUNDARY_KEY: &[u8] = b"\0grovedb:boundary";

/// What every key of a mark begins with, in the meta column of the root
/// subtree.
pub(crate) const MARK_PREFIX: &[u8] = b"\0grovedb:mark:";

/// One axis of an indexed tree as a write left it: its tag, the root hash
/// of its secondary and the key of that secondary's root.
pub(crate) type LeftAxis = (u8, CryptoHash, Option<Vec<u8>>);

/// What a subtree's host is to name: what the host named when the boundary
/// was given, or what the last write that stopped at the subtree left.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Left {
    pub root_key: Option<Vec<u8>>,
    pub root_hash: CryptoHash,
    pub aggregate: AggregateData,
    pub tree_type: TreeType,
    /// For an indexed tree, each axis with what its secondary was left as.
    pub axes: Vec<LeftAxis>,
    /// For a tree that keeps its data flat, its counts.
    pub counts: Option<NonMerkTreeMeta>,
}

/// The boundary of a subtree: where a write of it stops, and what its host
/// is to name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Boundary {
    /// The number of segments of the path of the subtree that a write of
    /// this one stops at.
    pub stop_depth: u32,
    /// Whether the boundary was given before a write, by a caller that
    /// keeps the mark of its stop point itself.
    pub given: bool,
    /// Whether a write stopped at this subtree since the last finalize.
    pub stopped: bool,
    /// Whether a finalize has carried the subtree into its host: the
    /// record is put so with the write that rewrites the host, and is
    /// removed once that write is applied.
    pub carried: bool,
    /// What the Merk above commits to of the element that hosts the
    /// subtree, the value hash of its node, as it was when a write first
    /// stopped at the subtree or the boundary was given. It is of the
    /// element as it is stored and of the root the element names: the
    /// same element over another subtree has another. What the write left
    /// was made from the subtree that host named, so a finalize carries it
    /// into a host that still has this, and into no other. `None` on a
    /// record that holds nothing to carry.
    pub under: Option<CryptoHash>,
    /// What the host is to name, for a subtree that a write stops at.
    pub left: Option<Left>,
}

fn corrupted(what: &str) -> Error {
    Error::CorruptedData(format!("the boundary of a subtree: {what}"))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < len {
            return Err(corrupted("it ends early"));
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_be_bytes(self.array()?))
    }

    fn i128(&mut self) -> Result<i128, Error> {
        Ok(i128::from_be_bytes(self.array()?))
    }

    fn flag(&mut self) -> Result<bool, Error> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(corrupted("a flag that is neither set nor not")),
        }
    }

    fn key(&mut self) -> Result<Option<Vec<u8>>, Error> {
        if !self.flag()? {
            return Ok(None);
        }
        let len = self.u32()? as usize;
        Ok(Some(self.take(len)?.to_vec()))
    }
}

fn put_key(bytes: &mut Vec<u8>, key: &Option<Vec<u8>>) {
    match key {
        None => bytes.push(0),
        Some(key) => {
            bytes.push(1);
            bytes.extend((key.len() as u32).to_be_bytes());
            bytes.extend(key);
        }
    }
}

fn put_tree_type(bytes: &mut Vec<u8>, tree_type: TreeType) {
    bytes.push(tree_type.discriminant());
    bytes.push(match tree_type {
        TreeType::CommitmentTree(parameter)
        | TreeType::BulkAppendTree(parameter)
        | TreeType::DenseAppendOnlyFixedSizeTree(parameter)
        | TreeType::PrivateDocumentStore(parameter) => parameter,
        _ => 0,
    });
}

fn tree_type(reader: &mut Reader<'_>) -> Result<TreeType, Error> {
    let kind = TreeType::try_from(reader.byte()?).map_err(|_| corrupted("no tree type"))?;
    let parameter = reader.byte()?;
    Ok(match kind {
        TreeType::CommitmentTree(_) => TreeType::CommitmentTree(parameter),
        TreeType::BulkAppendTree(_) => TreeType::BulkAppendTree(parameter),
        TreeType::DenseAppendOnlyFixedSizeTree(_) => {
            TreeType::DenseAppendOnlyFixedSizeTree(parameter)
        }
        TreeType::PrivateDocumentStore(_) => TreeType::PrivateDocumentStore(parameter),
        other => other,
    })
}

fn put_aggregate(bytes: &mut Vec<u8>, aggregate: &AggregateData) {
    match *aggregate {
        AggregateData::NoAggregateData => bytes.push(0),
        AggregateData::Sum(sum) => {
            bytes.push(1);
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::BigSum(sum) => {
            bytes.push(2);
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::Count(count) => {
            bytes.push(3);
            bytes.extend(count.to_be_bytes());
        }
        AggregateData::CountAndSum(count, sum) => {
            bytes.push(4);
            bytes.extend(count.to_be_bytes());
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::ProvableCount(count) => {
            bytes.push(5);
            bytes.extend(count.to_be_bytes());
        }
        AggregateData::ProvableCountAndSum(count, sum) => {
            bytes.push(6);
            bytes.extend(count.to_be_bytes());
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::ProvableSum(sum) => {
            bytes.push(7);
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::ProvableCountAndProvableSum(count, sum) => {
            bytes.push(8);
            bytes.extend(count.to_be_bytes());
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::ProvableCountAndProvableBigSum(count, sum) => {
            bytes.push(9);
            bytes.extend(count.to_be_bytes());
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::CountAndBigSum(count, sum) => {
            bytes.push(10);
            bytes.extend(count.to_be_bytes());
            bytes.extend(sum.to_be_bytes());
        }
        AggregateData::ProvableBigSum(sum) => {
            bytes.push(11);
            bytes.extend(sum.to_be_bytes());
        }
    }
}

fn aggregate(reader: &mut Reader<'_>) -> Result<AggregateData, Error> {
    Ok(match reader.byte()? {
        0 => AggregateData::NoAggregateData,
        1 => AggregateData::Sum(reader.i64()?),
        2 => AggregateData::BigSum(reader.i128()?),
        3 => AggregateData::Count(reader.u64()?),
        4 => AggregateData::CountAndSum(reader.u64()?, reader.i64()?),
        5 => AggregateData::ProvableCount(reader.u64()?),
        6 => AggregateData::ProvableCountAndSum(reader.u64()?, reader.i64()?),
        7 => AggregateData::ProvableSum(reader.i64()?),
        8 => AggregateData::ProvableCountAndProvableSum(reader.u64()?, reader.i64()?),
        9 => AggregateData::ProvableCountAndProvableBigSum(reader.u64()?, reader.i128()?),
        10 => AggregateData::CountAndBigSum(reader.u64()?, reader.i128()?),
        11 => AggregateData::ProvableBigSum(reader.i128()?),
        _ => return Err(corrupted("no aggregate")),
    })
}

fn put_counts(bytes: &mut Vec<u8>, counts: &Option<NonMerkTreeMeta>) {
    match counts {
        None => bytes.push(0),
        Some(NonMerkTreeMeta::CommitmentTree {
            total_count,
            chunk_power,
        }) => {
            bytes.push(1);
            bytes.extend(total_count.to_be_bytes());
            bytes.push(*chunk_power);
        }
        Some(NonMerkTreeMeta::MmrTree { mmr_size }) => {
            bytes.push(2);
            bytes.extend(mmr_size.to_be_bytes());
        }
        Some(NonMerkTreeMeta::BulkAppendTree {
            total_count,
            chunk_power,
        }) => {
            bytes.push(3);
            bytes.extend(total_count.to_be_bytes());
            bytes.push(*chunk_power);
        }
        Some(NonMerkTreeMeta::DenseTree { count, height }) => {
            bytes.push(4);
            bytes.extend(count.to_be_bytes());
            bytes.push(*height);
        }
        Some(NonMerkTreeMeta::PrivateDocumentStore {
            total_count,
            entry_size,
            chunk_power,
        }) => {
            bytes.push(5);
            bytes.extend(total_count.to_be_bytes());
            bytes.extend(entry_size.to_be_bytes());
            bytes.push(*chunk_power);
        }
    }
}

fn counts(reader: &mut Reader<'_>) -> Result<Option<NonMerkTreeMeta>, Error> {
    Ok(Some(match reader.byte()? {
        0 => return Ok(None),
        1 => NonMerkTreeMeta::CommitmentTree {
            total_count: reader.u64()?,
            chunk_power: reader.byte()?,
        },
        2 => NonMerkTreeMeta::MmrTree {
            mmr_size: reader.u64()?,
        },
        3 => NonMerkTreeMeta::BulkAppendTree {
            total_count: reader.u64()?,
            chunk_power: reader.byte()?,
        },
        4 => NonMerkTreeMeta::DenseTree {
            count: u16::from_be_bytes(reader.array()?),
            height: reader.byte()?,
        },
        5 => NonMerkTreeMeta::PrivateDocumentStore {
            total_count: reader.u64()?,
            entry_size: reader.u32()?,
            chunk_power: reader.byte()?,
        },
        _ => return Err(corrupted("no counts")),
    }))
}

impl Boundary {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        bytes.extend(self.stop_depth.to_be_bytes());
        bytes.push(u8::from(self.given));
        bytes.push(u8::from(self.stopped));
        bytes.push(u8::from(self.carried));
        match &self.under {
            None => bytes.push(0),
            Some(under) => {
                bytes.push(1);
                bytes.extend(under);
            }
        }
        let Some(left) = &self.left else {
            bytes.push(0);
            return bytes;
        };
        bytes.push(1);
        put_key(&mut bytes, &left.root_key);
        bytes.extend(left.root_hash);
        put_aggregate(&mut bytes, &left.aggregate);
        put_tree_type(&mut bytes, left.tree_type);
        bytes.extend((left.axes.len() as u32).to_be_bytes());
        for (tag, root_hash, root_key) in &left.axes {
            bytes.push(*tag);
            bytes.extend(root_hash);
            put_key(&mut bytes, root_key);
        }
        put_counts(&mut bytes, &left.counts);
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader(bytes);
        if reader.byte()? != 1 {
            return Err(corrupted("a form that is not known"));
        }
        let stop_depth = reader.u32()?;
        let given = reader.flag()?;
        let stopped = reader.flag()?;
        let carried = reader.flag()?;
        let under = match reader.flag()? {
            true => Some(reader.array()?),
            false => None,
        };
        let left = if reader.flag()? {
            let root_key = reader.key()?;
            let root_hash = reader.array()?;
            let aggregate = aggregate(&mut reader)?;
            let tree_type = tree_type(&mut reader)?;
            let axes = (0..reader.u32()?)
                .map(|_| Ok((reader.byte()?, reader.array()?, reader.key()?)))
                .collect::<Result<_, Error>>()?;
            Some(Left {
                root_key,
                root_hash,
                aggregate,
                tree_type,
                axes,
                counts: counts(&mut reader)?,
            })
        } else {
            None
        };
        if !reader.0.is_empty() {
            return Err(corrupted("bytes after its end"));
        }
        Ok(Boundary {
            stop_depth,
            given,
            stopped,
            carried,
            under,
            left,
        })
    }
}

/// The key of the mark on the host of the subtree at `path`: the prefix of
/// every mark, then each segment behind its length. The keys of the marks
/// at and under a path begin with the key of that path.
pub(crate) fn mark_key<S: AsRef<[u8]>>(path: &[S]) -> Vec<u8> {
    let mut key = MARK_PREFIX.to_vec();
    for segment in path {
        let segment = segment.as_ref();
        // A segment is a key, and a key is 255 bytes at the most.
        key.push(segment.len() as u8);
        key.extend(segment);
    }
    key
}

/// The path a mark's key is of.
pub(crate) fn marked_path(key: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
    let no_mark = || Error::CorruptedData("a mark of a stop point names no path".to_owned());
    let mut rest = key.strip_prefix(MARK_PREFIX).ok_or_else(no_mark)?;
    let mut path = Vec::new();
    while let Some((len, after)) = rest.split_first() {
        let len = usize::from(*len);
        if after.len() < len {
            return Err(no_mark());
        }
        let (segment, after) = after.split_at(len);
        path.push(segment.to_vec());
        rest = after;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_aggregate() -> Vec<AggregateData> {
        vec![
            AggregateData::NoAggregateData,
            AggregateData::Sum(-7),
            AggregateData::BigSum(i128::MIN),
            AggregateData::Count(u64::MAX),
            AggregateData::CountAndSum(3, i64::MIN),
            AggregateData::ProvableCount(9),
            AggregateData::ProvableCountAndSum(1, -1),
            AggregateData::ProvableSum(i64::MAX),
            AggregateData::ProvableCountAndProvableSum(2, 5),
            AggregateData::ProvableCountAndProvableBigSum(4, i128::MAX),
            AggregateData::CountAndBigSum(6, -6),
            AggregateData::ProvableBigSum(8),
        ]
    }

    #[test]
    fn a_boundary_is_read_as_it_was_written() {
        let every_tree_type = (0u8..=21).map(|kind| {
            let tree_type = TreeType::try_from(kind).expect("a tree type");
            match tree_type {
                TreeType::CommitmentTree(_) => TreeType::CommitmentTree(11),
                TreeType::BulkAppendTree(_) => TreeType::BulkAppendTree(7),
                TreeType::DenseAppendOnlyFixedSizeTree(_) => {
                    TreeType::DenseAppendOnlyFixedSizeTree(5)
                }
                TreeType::PrivateDocumentStore(_) => TreeType::PrivateDocumentStore(3),
                other => other,
            }
        });
        let every_count = [
            None,
            Some(NonMerkTreeMeta::CommitmentTree {
                total_count: 9,
                chunk_power: 11,
            }),
            Some(NonMerkTreeMeta::MmrTree { mmr_size: 4 }),
            Some(NonMerkTreeMeta::BulkAppendTree {
                total_count: u64::MAX,
                chunk_power: 2,
            }),
            Some(NonMerkTreeMeta::DenseTree {
                count: 513,
                height: 9,
            }),
            Some(NonMerkTreeMeta::PrivateDocumentStore {
                total_count: 1,
                entry_size: 70_000,
                chunk_power: 4,
            }),
        ];
        let mut read = 0;
        for tree_type in every_tree_type {
            for aggregate in every_aggregate() {
                for counts in &every_count {
                    for root_key in [None, Some(vec![]), Some(vec![9; 255])] {
                        let boundary = Boundary {
                            stop_depth: 70_000,
                            given: read % 2 == 0,
                            stopped: read % 3 == 0,
                            carried: read % 5 == 0,
                            under: (read % 7 != 0).then_some([read as u8; 32]),
                            left: Some(Left {
                                root_key: root_key.clone(),
                                root_hash: [read as u8; 32],
                                aggregate,
                                tree_type,
                                axes: vec![(0, [1; 32], None), (2, [3; 32], root_key)],
                                counts: counts.clone(),
                            }),
                        };
                        assert_eq!(Boundary::decode(&boundary.encode()).unwrap(), boundary);
                        read += 1;
                    }
                }
            }
        }
        assert_eq!(read, 22 * 12 * 6 * 3);
        let bare = Boundary {
            stop_depth: 0,
            given: true,
            stopped: false,
            carried: false,
            under: None,
            left: None,
        };
        assert_eq!(Boundary::decode(&bare.encode()).unwrap(), bare);
    }

    #[test]
    fn bytes_that_are_no_boundary_are_refused() {
        let boundary = Boundary {
            stop_depth: 2,
            given: false,
            stopped: true,
            carried: false,
            under: Some([5; 32]),
            left: Some(Left {
                root_key: Some(b"root".to_vec()),
                root_hash: [7; 32],
                aggregate: AggregateData::CountAndSum(1, 2),
                tree_type: TreeType::CountSumTree,
                axes: vec![(1, [2; 32], Some(b"row".to_vec()))],
                counts: None,
            }),
        };
        let bytes = boundary.encode();
        for len in 0..bytes.len() {
            assert!(Boundary::decode(&bytes[..len]).is_err(), "{len} bytes");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Boundary::decode(&longer).is_err());
        let mut another_form = bytes;
        another_form[0] = 2;
        assert!(Boundary::decode(&another_form).is_err());
    }

    #[test]
    fn the_key_of_a_mark_names_its_path_and_begins_the_keys_under_it() {
        let path = vec![b"a".to_vec(), vec![], vec![0xFF; 255]];
        let key = mark_key(&path);
        assert_eq!(marked_path(&key).unwrap(), path);
        assert_eq!(
            marked_path(&mark_key::<Vec<u8>>(&[])).unwrap(),
            Vec::<Vec<u8>>::new()
        );
        // A path under another begins with its key, and a sibling whose
        // segment only begins with the other's does not.
        let under = mark_key(&[b"a".to_vec(), b"b".to_vec()]);
        assert!(under.starts_with(&mark_key(&[b"a".to_vec()])));
        assert!(!mark_key(&[b"ab".to_vec()]).starts_with(&mark_key(&[b"a".to_vec()])));
        assert!(marked_path(b"no mark").is_err());
        let mut cut = mark_key(&[b"abc".to_vec()]);
        cut.pop();
        assert!(marked_path(&cut).is_err());
    }
}
