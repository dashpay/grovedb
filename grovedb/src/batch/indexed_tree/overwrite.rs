//! Classification of batch overwrites that target an existing indexed tree.
//!
//! Runs on V4+ only (`overwrite_indexed_cleanup_inspection`), against the OLD
//! element bytes the merk apply already fetched: when a batch put lands on an
//! existing key, the tree walk loads that node to rewrite it, and the batch
//! layer receives its stored value through the merk old-value observer. The
//! classification therefore adds no storage read and no tracked cost — which
//! is also why V1..V3 (which skip the classification entirely) and V4 charge
//! identical costs for overwrite-capable ops.

use std::{collections::BTreeMap, ops::Bound};

use grovedb_version::version::GroveVersion;

use crate::{batch::GroveOp, Element, Error};

/// What "empty" means for each indexed variant offered as a replacement:
/// `Some(true)` for an empty indexed element, `Some(false)` for a non-empty
/// one, `None` when the element is not indexed at all.
///
/// Emptiness cannot be read off any single field. The primary root key, the
/// aggregate(s) AND every secondary root key must all be unset — and for
/// PCPSIT the axes TLV itself stays canonically non-empty even for an empty
/// tree, so only its per-axis root keys count, not its length.
fn replacement_indexed_emptiness(new_element: &Element) -> Option<bool> {
    match new_element.underlying() {
        Element::ProvableSumIndexedTree(p, s, sum, _) => {
            Some(p.is_none() && s.is_none() && *sum == 0)
        }
        Element::ProvableCountIndexedTree(p, s, c, _) => {
            Some(p.is_none() && s.is_none() && *c == 0)
        }
        Element::ProvableCountProvableSumIndexedTree(p, c, sum, axes, _) => Some(
            p.is_none()
                && *c == 0
                && *sum == 0
                && axes.iter().all(|(_, root_key)| root_key.is_none()),
        ),
        Element::ProvableBigSumIndexedTree(p, s, sum, _) => {
            Some(p.is_none() && s.is_none() && *sum == 0)
        }
        Element::ProvableCountProvableBigSumIndexedTree(p, c, sum, axes, _) => Some(
            p.is_none()
                && *c == 0
                && *sum == 0
                && axes.iter().all(|(_, root_key)| root_key.is_none()),
        ),
        _ => None,
    }
}

/// Classify an `op_could_overwrite` insert at `path / key` against the
/// element it displaced (`old_value` — the stored bytes surfaced by the merk
/// old-value observer), when the op reached the merk apply without
/// tree-override protection rejecting it. Allows indexed-tree safe-subset
/// overwrites and rejects the ambiguous ones:
///
/// |  existing              |  new                       |  outcome                      |
/// |------------------------|----------------------------|-------------------------------|
/// |  non-indexed           |  *                         |  `Ok(None)`                   |
/// |  indexed               |  non-indexed               |  `Ok(Some(indexed_path))`     |
/// |  indexed               |  empty indexed             |  `Ok(Some(indexed_path))`     |
/// |  indexed               |  non-empty indexed         |  `Err(NotSupported)`          |
///
/// (The "no existing element" row of the old table cannot occur here: the
/// observer only fires for keys that exist, and a fresh insert never
/// classifies — exactly the case that used to pay a wasted read. The
/// `Err(NotSupported)` row is normally preempted too: the ungated
/// empty-at-batch-insertion guard in the op loop refuses any NON-EMPTY
/// indexed element before the merk apply runs, so the arm here is defense
/// in depth should that guard ever be relaxed.)
///
/// When `Ok(Some(cidx_path))` is returned, the caller should push
/// `cidx_path` onto its `cidx_overwrite_cleanup_paths` list so the
/// post-apply pass can clear the old cidx's storage namespaces
/// (subtree prefixes + secondary namespace at
/// `Blake3(primary_prefix ‖ 0x01)`). Non-empty cidx replacement stays
/// rejected because the new element's primary_root_key /
/// secondary_root_key would point at on-disk data while our post-apply
/// cleanup of the OLD cidx's prefixes also clears that data — the
/// storage-pointer semantics are ambiguous (reuse old? fresh?) and
/// the safe answer is to force the caller through delete-then-recreate.
///
/// Additionally, if a safe-subset overwrite is detected but the batch
/// contains *any* write whose qualified path lies strictly under the
/// cidx primary's path, the function returns
/// `Err(InvalidBatchOperation)` — the post-apply cleanup would
/// silently lose those writes. The generic consistency check
/// (`verify_consistency_of_operations`) only blocks writes under
/// `Delete` / `DeleteTree` paths; it does not know about safe-subset
/// cidx-overwrite cleanup, so the descendant-check lives here.
pub(crate) fn classify_cidx_overwrite(
    old_value: &[u8],
    path: &[Vec<u8>],
    key: &[u8],
    new_element: &Element,
    ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
    grove_version: &GroveVersion,
) -> Result<Option<Vec<Vec<u8>>>, Error> {
    let existing_element = Element::deserialize(old_value, grove_version)
        .map_err(|_| Error::CorruptedData("unable to deserialize existing element".to_string()))?;

    if !existing_element.is_indexed_tree() {
        return Ok(None);
    }

    if matches!(replacement_indexed_emptiness(new_element), Some(false)) {
        return Err(Error::NotSupported(
            "overwriting an existing indexed tree with a NON-EMPTY indexed tree via the \
             batch path is not supported (storage-pointer semantics \
             are ambiguous: the new element's root_keys would refer to data while the \
             post-apply cleanup also clears it). DeleteTree the old indexed tree and re-create \
             the new state in a follow-up batch"
                .to_string(),
        ));
    }

    // Safe subset: indexed → non-indexed OR indexed → empty indexed.
    // Schedule the OLD indexed tree's storage namespaces for cleanup. Its path is
    // `path + key`.
    let mut cidx_path = path.to_vec();
    cidx_path.push(key.to_vec());

    // CONSISTENCY CHECK: writes UNDER the cidx's path in the same batch
    // would be silently lost when the post-apply cleanup clears the prefix.
    //
    // This loop is currently UNREACHABLE, and deliberately kept anyway.
    // The reason it cannot fire is self-cancelling: a descendant write makes
    // the deeper level bubble a `ReplaceTreeRootKey` into this key's slot
    // before the shallower level runs, so by the time this classification
    // sees the displaced element it no longer is an indexed tree and the
    // function returns above, never reaching here. In other words the very
    // condition being checked for is what prevents the check from running.
    //
    // It stays because the unreachability is a property of the ORDER the
    // levels are processed in, not of this function — reorder the bubble-up,
    // or call the classifier from anywhere that reads the pre-batch element,
    // and the hazard is live again. Do not treat it as protection that exists
    // today.
    let cidx_path_len = cidx_path.len();
    if let Some((next_path, _)) = ops_by_qualified_paths
        .range::<[Vec<u8>], _>((Bound::Excluded(cidx_path.as_slice()), Bound::Unbounded))
        .next()
        && next_path.len() > cidx_path_len
        && next_path[..cidx_path_len] == cidx_path[..]
    {
        return Err(Error::InvalidBatchOperation(
            "batch contains a write under a cidx primary path that is being \
             safe-subset-overwritten in the same batch; the post-apply cleanup \
             would silently clear the descendant write. Split into two batches: \
             delete + recreate first, then populate.",
        ));
    }

    Ok(Some(cidx_path))
}

#[cfg(test)]
mod tests {
    use grovedb_version::version::v4::GROVE_V4;

    use super::*;

    fn has_strict_descendant_old(
        cidx_path: &[Vec<u8>],
        ops_by_qualified_paths: &BTreeMap<Vec<Vec<u8>>, GroveOp>,
    ) -> bool {
        let cidx_path_len = cidx_path.len();
        ops_by_qualified_paths
            .keys()
            .any(|q_path| q_path.len() > cidx_path_len && q_path[..cidx_path_len] == cidx_path[..])
    }

    #[test]
    fn differential_classify_cidx_overwrite_descendant_check() {
        let alphabet: &[&[u8]] = &[b"", b"a", b"b"];
        let mut seed = 0xC1D0_5EED_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let old_elem = Element::ProvableCountIndexedTree(None, None, 0, None);
        let old_bytes = old_elem.serialize(&GROVE_V4).expect("serialize");
        let new_elem = Element::new_item(vec![1]);

        let mut saw_err = 0usize;
        let mut saw_ok = 0usize;
        for _ in 0..400 {
            let mut ops = BTreeMap::new();
            let count = next() % 16;
            for _ in 0..count {
                let len = next() % 5;
                let path: Vec<Vec<u8>> = (0..len)
                    .map(|_| alphabet[next() % alphabet.len()].to_vec())
                    .collect();
                ops.insert(path, GroveOp::Delete);
            }
            let parent_len = next() % 4;
            let parent: Vec<Vec<u8>> = (0..parent_len)
                .map(|_| alphabet[next() % alphabet.len()].to_vec())
                .collect();
            let key = alphabet[next() % alphabet.len()];
            let mut full_path = parent.clone();
            full_path.push(key.to_vec());

            let expected_err = has_strict_descendant_old(&full_path, &ops);
            let res = classify_cidx_overwrite(&old_bytes, &parent, key, &new_elem, &ops, &GROVE_V4);
            if expected_err {
                assert!(matches!(res, Err(Error::InvalidBatchOperation(_))));
                saw_err += 1;
            } else {
                assert_eq!(res.expect("expected Ok"), Some(full_path));
                saw_ok += 1;
            }
        }
        assert!(saw_err > 0 && saw_ok > 0);
    }
}
