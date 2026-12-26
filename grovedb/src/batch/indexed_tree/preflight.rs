//! Preflight guard run by the `apply_batch*` entry points before any merk
//! is touched.
//!
//! Creating an indexed primary and populating it in the same batch is
//! supported; what a batch may not do is OVERWRITE an existing element
//! with an indexed tree while also writing under it — the post-apply
//! cleanup of the old element's storage namespaces would clear the new
//! writes at the same derived prefixes.

use std::collections::HashMap;

use grovedb_costs::{cost_return_on_error, CostResult, CostsExt, OperationCost};
use grovedb_version::version::GroveVersion;

use crate::{
    batch::{GroveOp, KeyInfo, QualifiedGroveDbOp},
    Element, Error, GroveDb, Transaction,
};

struct PathTrieNode<'a> {
    children: HashMap<&'a [u8], usize>,
    is_terminal: bool,
    has_descendant: bool,
}

/// The qualified path (`op.path + op.key`) of every indexed-tree primary
/// this batch creates or overwrites, via any insert-style op carrying an
/// indexed element.
///
/// All three indexed variants, not just PCIT: the limitation is the same for
/// each — the bubble-up has to read the indexed element from the parent merk
/// to learn its secondary root keys (and, for PCPSIT, its axes), and a
/// freshly-inserted element has not been flushed there yet. Before this
/// covered PSIT/PCPSIT the batch failed later and less clearly, with a
/// PathKeyNotFound from the secondary opener.
fn freshly_created_indexed_paths(ops: &[QualifiedGroveDbOp]) -> Vec<Vec<&[u8]>> {
    let mut fresh_cidx_paths: Vec<Vec<&[u8]>> = Vec::new();
    for op in ops {
        let elem = match &op.op {
            GroveOp::InsertOrReplace { element }
            | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::InsertWithKnownToNotAlreadyExist { element }
            | GroveOp::InsertIfNotExists { element, .. }
            | GroveOp::Replace { element }
            | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
            | GroveOp::Patch { element, .. }
            | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => element,
            _ => continue,
        };
        if matches!(
            elem.underlying(),
            Element::ProvableCountIndexedTree(..)
                | Element::ProvableSumIndexedTree(..)
                | Element::ProvableBigSumIndexedTree(..)
                | Element::ProvableCountProvableSumIndexedTree(..)
                | Element::ProvableCountProvableBigSumIndexedTree(..)
        ) && let Some(key) = &op.key
        {
            let mut cidx_path = Vec::with_capacity(op.path.0.len() + 1);
            cidx_path.extend(op.path.0.iter().map(KeyInfo::as_slice));
            cidx_path.push(key.as_slice());
            fresh_cidx_paths.push(cidx_path);
        }
    }
    fresh_cidx_paths
}

fn indexed_paths_with_descendants(
    fresh_cidx_paths: &[Vec<&[u8]>],
    ops: &[QualifiedGroveDbOp],
) -> Vec<bool> {
    let mut nodes = vec![PathTrieNode {
        children: HashMap::new(),
        is_terminal: false,
        has_descendant: false,
    }];
    let mut terminal_nodes = Vec::with_capacity(fresh_cidx_paths.len());
    let mut remaining = 0usize;
    for cidx_path in fresh_cidx_paths {
        let mut node = 0;
        for &segment in cidx_path {
            node = if let Some(&next) = nodes[node].children.get(segment) {
                next
            } else {
                let next = nodes.len();
                nodes.push(PathTrieNode {
                    children: HashMap::new(),
                    is_terminal: false,
                    has_descendant: false,
                });
                nodes[node].children.insert(segment, next);
                next
            };
        }
        if !nodes[node].is_terminal {
            nodes[node].is_terminal = true;
            remaining += 1;
        }
        terminal_nodes.push(node);
    }

    for op in ops {
        if remaining == 0 {
            break;
        }
        // Keyed ops target `op.path + op.key`, so every prefix of `op.path` is a
        // strict ancestor; keyless ops target `op.path`, so only strict prefixes
        // of `op.path` qualify.
        let longest = if op.key.is_some() {
            op.path.0.len()
        } else {
            op.path.0.len().saturating_sub(1)
        };
        let mut node = 0;
        for key_info in &op.path.0[..longest] {
            let Some(&next) = nodes[node].children.get(key_info.as_slice()) else {
                break;
            };
            node = next;
            if nodes[node].is_terminal && !nodes[node].has_descendant {
                nodes[node].has_descendant = true;
                remaining -= 1;
            }
        }
    }

    terminal_nodes
        .into_iter()
        .map(|node| nodes[node].has_descendant)
        .collect()
}

/// Preflight check: reject any batch that both **overwrites an
/// existing element with an indexed tree** AND contains other ops
/// targeting paths inside that indexed tree in the same batch.
///
/// Genuine CREATION plus population in one batch is supported: the
/// level executor opens the fresh primary and its per-axis secondaries
/// from the in-batch element, and the bubble-up emits
/// `InsertAggregateIndexedTreeRootKeys` to write the element with its
/// computed root state. What stays rejected is the OVERWRITE variant —
/// replacing an element that already exists on disk while writing under
/// it — because the post-apply cleanup of the old element's storage
/// namespaces runs after the new writes land on the same derived
/// prefixes, and would silently clear them.
///
/// Existence is checked against the transaction state (one read per
/// indexed-creation-with-descendants path, so batches without the
/// pattern pay nothing), treating a missing parent path as absent — a
/// parent created in this same batch means the element cannot exist on
/// disk either.
pub(crate) fn reject_indexed_overwrite_with_descendants(
    db: &GroveDb,
    ops: &[QualifiedGroveDbOp],
    transaction: &Transaction,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    let mut cost = OperationCost::default();
    let fresh_cidx_paths = freshly_created_indexed_paths(ops);
    if fresh_cidx_paths.is_empty() {
        return Ok(()).wrap_with_cost(cost);
    }
    let has_descendant = indexed_paths_with_descendants(&fresh_cidx_paths, ops);
    for (cidx_path, has_descendant_write) in fresh_cidx_paths.iter().zip(has_descendant) {
        if !has_descendant_write {
            continue;
        }
        let (key, parent_path) = cidx_path
            .split_last()
            .expect("qualified path carries at least the key");
        let existing = cost_return_on_error!(
            &mut cost,
            db.get_raw_optional_on_transaction_caching_optional(
                parent_path.into(),
                key,
                true,
                transaction,
                grove_version,
            )
        );
        if existing.is_some() {
            return Err(Error::NotSupported(
                "overwriting an EXISTING element with an indexed tree \
                 (ProvableCountIndexedTree / ProvableSumIndexedTree / \
                 ProvableCountProvableSumIndexedTree) while also writing under \
                 it in the same batch is not supported: the post-apply cleanup \
                 of the old element's storage would clear the new writes. \
                 DeleteTree the old element first, then create and populate \
                 the indexed tree in a follow-up batch (same transaction is \
                 fine)."
                    .to_string(),
            ))
            .wrap_with_cost(cost);
        }
    }
    Ok(()).wrap_with_cost(cost)
}

#[cfg(test)]
mod tests {
    use grovedb_merk::TreeType;
    use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};

    use super::*;
    use crate::{
        batch::{KeyInfoPath, SubelementsDeletionBehavior},
        tests::{make_empty_grovedb, TempGroveDb},
    };

    fn freshly_created_indexed_paths_old(ops: &[QualifiedGroveDbOp]) -> Vec<Vec<Vec<u8>>> {
        let mut fresh_cidx_paths: Vec<Vec<Vec<u8>>> = Vec::new();
        for op in ops {
            let elem = match &op.op {
                GroveOp::InsertOrReplace { element }
                | GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::InsertWithKnownToNotAlreadyExist { element }
                | GroveOp::InsertIfNotExists { element, .. }
                | GroveOp::Replace { element }
                | GroveOp::ReplaceDontCheckForBackwardsReferences { element }
                | GroveOp::Patch { element, .. }
                | GroveOp::PatchDontCheckForBackwardsReferences { element, .. } => element,
                _ => continue,
            };
            if matches!(
                elem.underlying(),
                Element::ProvableCountIndexedTree(..)
                    | Element::ProvableSumIndexedTree(..)
                    | Element::ProvableBigSumIndexedTree(..)
                    | Element::ProvableCountProvableSumIndexedTree(..)
                    | Element::ProvableCountProvableBigSumIndexedTree(..)
            ) && let Some(key) = &op.key
            {
                let mut cidx_path = op.path.to_path();
                cidx_path.push(key.get_key_clone());
                fresh_cidx_paths.push(cidx_path);
            }
        }
        fresh_cidx_paths
    }

    fn reject_indexed_overwrite_with_descendants_old(
        db: &GroveDb,
        ops: &[QualifiedGroveDbOp],
        transaction: &Transaction,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let mut cost = OperationCost::default();
        let fresh_cidx_paths = freshly_created_indexed_paths_old(ops);
        if fresh_cidx_paths.is_empty() {
            return Ok(()).wrap_with_cost(cost);
        }
        for cidx_path in &fresh_cidx_paths {
            let has_descendant_write = ops.iter().any(|op| {
                let mut op_target = op.path.to_path();
                if let Some(key) = &op.key {
                    op_target.push(key.get_key_clone());
                }
                op_target.len() > cidx_path.len() && op_target[..cidx_path.len()] == cidx_path[..]
            });
            if !has_descendant_write {
                continue;
            }
            let (key, parent_path) = cidx_path
                .split_last()
                .expect("qualified path carries at least the key");
            let existing = cost_return_on_error!(
                &mut cost,
                db.get_raw_optional_on_transaction_caching_optional(
                    parent_path.into(),
                    key,
                    true,
                    transaction,
                    grove_version,
                )
            );
            if existing.is_some() {
                return Err(Error::NotSupported(
                    "overwriting an EXISTING element with an indexed tree \
                     (ProvableCountIndexedTree / ProvableSumIndexedTree / \
                     ProvableCountProvableSumIndexedTree) while also writing under \
                     it in the same batch is not supported: the post-apply cleanup \
                     of the old element's storage would clear the new writes. \
                     DeleteTree the old element first, then create and populate \
                     the indexed tree in a follow-up batch (same transaction is \
                     fine)."
                        .to_string(),
                ))
                .wrap_with_cost(cost);
            }
        }
        Ok(()).wrap_with_cost(cost)
    }

    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn gen_range(&mut self, upper: usize) -> usize {
            (self.next_u64() as usize) % upper
        }
    }

    const ALPHABET: &[&[u8]] = &[b"", b"a", b"b", b"c"];

    fn gen_key_info(rng: &mut Rng) -> KeyInfo {
        let bytes = ALPHABET[rng.gen_range(ALPHABET.len())].to_vec();
        if rng.gen_range(4) == 0 {
            KeyInfo::MaxKeySize {
                unique_id: bytes,
                max_size: (rng.gen_range(64) + 1) as u8,
            }
        } else {
            KeyInfo::KnownKey(bytes)
        }
    }

    fn gen_path(rng: &mut Rng, max_depth: usize) -> KeyInfoPath {
        let depth = rng.gen_range(max_depth + 1);
        let segments = (0..depth).map(|_| gen_key_info(rng)).collect();
        KeyInfoPath::from_vec(segments)
    }

    fn gen_element(rng: &mut Rng, force_indexed: bool) -> Element {
        let base = if force_indexed || rng.gen_range(3) == 0 {
            match rng.gen_range(5) {
                0 => Element::ProvableCountIndexedTree(None, None, 0, None),
                1 => Element::ProvableSumIndexedTree(None, None, 0, None),
                2 => Element::ProvableBigSumIndexedTree(None, None, 0, None),
                3 => {
                    Element::ProvableCountProvableSumIndexedTree(None, 0, 0, vec![(0, None)], None)
                }
                _ => Element::ProvableCountProvableBigSumIndexedTree(
                    None,
                    0,
                    0,
                    vec![(0, None)],
                    None,
                ),
            }
        } else {
            match rng.gen_range(3) {
                0 => Element::new_item(vec![1, 2, 3]),
                1 => Element::empty_tree(),
                _ => Element::empty_provable_count_tree(),
            }
        };
        match rng.gen_range(6) {
            0 => Element::NonCounted(Box::new(base)),
            1 => Element::NotSummed(Box::new(base)),
            2 => Element::NotCountedOrSummed(Box::new(base)),
            _ => base,
        }
    }

    fn gen_insert_op(rng: &mut Rng, element: Element) -> GroveOp {
        match rng.gen_range(8) {
            0 => GroveOp::InsertOrReplace { element },
            1 => GroveOp::InsertOrReplaceDontCheckForBackwardsReferences { element },
            2 => GroveOp::InsertWithKnownToNotAlreadyExist { element },
            3 => GroveOp::InsertIfNotExists {
                element,
                error_if_exists: rng.gen_range(2) == 0,
            },
            4 => GroveOp::Replace { element },
            5 => GroveOp::ReplaceDontCheckForBackwardsReferences { element },
            6 => GroveOp::Patch {
                element,
                change_in_bytes: 0,
            },
            _ => GroveOp::PatchDontCheckForBackwardsReferences {
                element,
                change_in_bytes: 0,
            },
        }
    }

    fn gen_random_batch(rng: &mut Rng) -> Vec<QualifiedGroveDbOp> {
        let count = rng.gen_range(18);
        let mut ops: Vec<QualifiedGroveDbOp> = Vec::with_capacity(count);
        let mut indexed_targets: Vec<KeyInfoPath> = Vec::new();
        for _ in 0..count {
            let mode = rng.gen_range(10);
            if mode == 0 && !ops.is_empty() {
                let dup = ops[rng.gen_range(ops.len())].clone();
                ops.push(dup);
                continue;
            }
            if mode == 1 && !indexed_targets.is_empty() {
                let mut parent = indexed_targets[rng.gen_range(indexed_targets.len())].clone();
                if rng.gen_range(2) == 0 {
                    parent.push(gen_key_info(rng));
                }
                let key = gen_key_info(rng);
                let mut child_target = parent.clone();
                child_target.push(key.clone());
                let elem = gen_element(rng, true);
                indexed_targets.push(child_target);
                ops.push(QualifiedGroveDbOp {
                    path: parent,
                    key: Some(key),
                    op: gen_insert_op(rng, elem),
                });
                continue;
            }
            let path = gen_path(rng, 4);
            let op_kind = rng.gen_range(10);
            let op = match op_kind {
                0..=5 => {
                    let elem = gen_element(rng, false);
                    let key = if rng.gen_range(10) == 0 {
                        None
                    } else {
                        Some(gen_key_info(rng))
                    };
                    if elem.underlying().is_indexed_tree()
                        && let Some(k) = &key
                    {
                        let mut target = path.clone();
                        target.push(k.clone());
                        indexed_targets.push(target);
                    }
                    QualifiedGroveDbOp {
                        path,
                        key,
                        op: gen_insert_op(rng, elem),
                    }
                }
                6 => QualifiedGroveDbOp {
                    path,
                    key: Some(gen_key_info(rng)),
                    op: if rng.gen_range(2) == 0 {
                        GroveOp::Delete
                    } else {
                        GroveOp::DeleteDontCheckForBackwardsReferences
                    },
                },
                7 => QualifiedGroveDbOp {
                    path,
                    key: Some(gen_key_info(rng)),
                    op: GroveOp::DeleteTree(
                        TreeType::NormalTree,
                        SubelementsDeletionBehavior::Error,
                    ),
                },
                8 => QualifiedGroveDbOp {
                    path,
                    key: Some(gen_key_info(rng)),
                    op: GroveOp::Move {
                        new_key: ALPHABET[rng.gen_range(ALPHABET.len())].to_vec(),
                    },
                },
                _ => QualifiedGroveDbOp {
                    path,
                    key: None,
                    op: match rng.gen_range(3) {
                        0 => GroveOp::MmrTreeAppend { value: vec![1] },
                        1 => GroveOp::BulkAppend { value: vec![2] },
                        _ => GroveOp::DenseTreeInsert { value: vec![3] },
                    },
                },
            };
            ops.push(op);
        }
        ops
    }

    fn seed_db(grove_version: &GroveVersion) -> TempGroveDb {
        let db = make_empty_grovedb();
        db.insert(
            &[] as &[&[u8]],
            b"a",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[] as &[&[u8]],
            b"b",
            Element::new_item(vec![9]),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[b"a".as_slice()],
            b"a",
            Element::empty_tree(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[b"a".as_slice()],
            b"b",
            Element::new_item(vec![7]),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[b"a".as_slice(), b"a".as_slice()],
            b"c",
            Element::new_item(vec![5]),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db
    }

    #[test]
    fn differential_preflight_random_batches_all_grove_versions() {
        for grove_version in GROVE_VERSIONS {
            let db = seed_db(grove_version);
            let tx = db.start_transaction();
            let mut rng = Rng(0x5EED_1044_u64 ^ (grove_version.protocol_version as u64));
            let mut accepted = 0usize;
            let mut refused_overwrite = 0usize;
            let mut refused_other = 0usize;

            for case_idx in 0..300 {
                let ops = gen_random_batch(&mut rng);
                let old =
                    reject_indexed_overwrite_with_descendants_old(&db, &ops, &tx, grove_version);
                let new = reject_indexed_overwrite_with_descendants(&db, &ops, &tx, grove_version);

                assert_eq!(
                    old.cost, new.cost,
                    "cost mismatch on protocol_version={} case={case_idx}",
                    grove_version.protocol_version
                );
                match (old.value, new.value) {
                    (Ok(()), Ok(())) => accepted += 1,
                    (Err(old_err), Err(new_err)) => {
                        assert_eq!(
                            format!("{old_err:?}"),
                            format!("{new_err:?}"),
                            "error mismatch on protocol_version={} case={case_idx}",
                            grove_version.protocol_version
                        );
                        assert_eq!(old_err.to_string(), new_err.to_string());
                        if matches!(old_err, Error::NotSupported(_)) {
                            refused_overwrite += 1;
                        } else {
                            refused_other += 1;
                        }
                    }
                    (old_res, new_res) => panic!(
                        "verdict mismatch on protocol_version={} case={case_idx}: old={old_res:?}, new={new_res:?}",
                        grove_version.protocol_version
                    ),
                }
            }

            assert!(accepted > 0, "expected accepted cases");
            assert!(refused_overwrite > 0, "expected NotSupported cases");
            assert!(refused_other > 0, "expected non-NotSupported error cases");
        }
    }

    #[test]
    fn preflight_stops_at_first_offending_op_and_preserves_duplicate_cost() {
        for grove_version in GROVE_VERSIONS {
            let db = seed_db(grove_version);
            let tx = db.start_transaction();

            // First op targets [b"a", b"b"] (existing item -> NotSupported).
            // Second op targets [b"b", b"a"] (parent b"b" is an item -> InvalidPath).
            let op_existing = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"b".to_vec(),
                Element::ProvableCountIndexedTree(None, None, 0, None),
            );
            let desc_existing = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec(), b"b".to_vec()],
                b"x".to_vec(),
                Element::new_item(vec![1]),
            );
            let op_bad_parent = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"b".to_vec()],
                b"a".to_vec(),
                Element::ProvableSumIndexedTree(None, None, 0, None),
            );
            let desc_bad_parent = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"b".to_vec(), b"a".to_vec()],
                b"x".to_vec(),
                Element::new_item(vec![2]),
            );

            let order_a = vec![
                op_existing.clone(),
                op_bad_parent.clone(),
                desc_existing.clone(),
                desc_bad_parent.clone(),
            ];
            let old_a =
                reject_indexed_overwrite_with_descendants_old(&db, &order_a, &tx, grove_version);
            let new_a =
                reject_indexed_overwrite_with_descendants(&db, &order_a, &tx, grove_version);
            assert!(matches!(new_a.value, Err(Error::NotSupported(_))));
            assert_eq!(old_a.cost, new_a.cost);
            assert_eq!(format!("{:?}", old_a.value), format!("{:?}", new_a.value));

            let order_b = vec![op_bad_parent, op_existing, desc_existing, desc_bad_parent];
            let old_b =
                reject_indexed_overwrite_with_descendants_old(&db, &order_b, &tx, grove_version);
            let new_b =
                reject_indexed_overwrite_with_descendants(&db, &order_b, &tx, grove_version);
            assert!(!matches!(new_b.value, Err(Error::NotSupported(_))));
            assert!(new_b.value.is_err());
            assert_eq!(old_b.cost, new_b.cost);
            assert_eq!(format!("{:?}", old_b.value), format!("{:?}", new_b.value));

            // Duplicate absent indexed-tree creations with descendants must execute
            // the same number of existence reads and accumulate the exact same cost.
            let dup_absent = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec()],
                b"absent".to_vec(),
                Element::ProvableCountIndexedTree(None, None, 0, None),
            );
            let dup_desc = QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"a".to_vec(), b"absent".to_vec()],
                b"child".to_vec(),
                Element::new_item(vec![3]),
            );
            let dup_ops = vec![dup_absent.clone(), dup_absent, dup_desc];
            let old_dup =
                reject_indexed_overwrite_with_descendants_old(&db, &dup_ops, &tx, grove_version);
            let new_dup =
                reject_indexed_overwrite_with_descendants(&db, &dup_ops, &tx, grove_version);
            assert!(new_dup.value.is_ok());
            assert_eq!(old_dup.cost, new_dup.cost);
            assert!(new_dup.cost.seek_count > 0);
        }
    }

    #[test]
    fn large_nested_and_flat_batches_match_expected_descendant_flags() {
        let mut ops = Vec::with_capacity(4_000 * 2);
        for i in 0u32..4_000 {
            let k = i.to_be_bytes().to_vec();
            ops.push(QualifiedGroveDbOp::insert_or_replace_op(
                vec![b"root".to_vec()],
                k.clone(),
                Element::ProvableCountIndexedTree(None, None, 0, None),
            ));
            if i % 2 == 0 {
                ops.push(QualifiedGroveDbOp::insert_or_replace_op(
                    vec![b"root".to_vec(), k],
                    b"item".to_vec(),
                    Element::new_item(vec![1]),
                ));
            }
        }
        let fresh = freshly_created_indexed_paths(&ops);
        assert_eq!(fresh.len(), 4_000);
        let flags = indexed_paths_with_descendants(&fresh, &ops);
        assert_eq!(flags.len(), 4_000);
        for (i, has_desc) in flags.into_iter().enumerate() {
            assert_eq!(has_desc, i % 2 == 0);
        }

        // Deep chain of nested indexed trees: every tree except the deepest has
        // the next tree's creation op as a strict descendant.
        let depth = 64usize;
        let mut deep_ops = Vec::with_capacity(depth);
        let mut path = Vec::with_capacity(depth);
        for d in 0..depth {
            let seg = format!("d{d}").into_bytes();
            deep_ops.push(QualifiedGroveDbOp::insert_or_replace_op(
                path.clone(),
                seg.clone(),
                Element::ProvableCountIndexedTree(None, None, 0, None),
            ));
            path.push(seg);
        }
        let deep_fresh = freshly_created_indexed_paths(&deep_ops);
        let deep_flags = indexed_paths_with_descendants(&deep_fresh, &deep_ops);
        assert_eq!(deep_flags.len(), depth);
        for (i, has_desc) in deep_flags.into_iter().enumerate() {
            assert_eq!(has_desc, i + 1 < depth);
        }
    }
}
