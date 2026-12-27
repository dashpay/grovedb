use incrementalmerkletree::{Hashable, Level};
use orchard::{
    tree::{Anchor, MerkleHashOrchard},
    NOTE_COMMITMENT_TREE_DEPTH,
};

use crate::{
    commitment_frontier::{empty_sinsemilla_root, CommitmentFrontier, EMPTY_SINSEMILLA_ROOT},
    test_utils::test_leaf,
};

#[test]
fn test_empty_frontier() {
    let f = CommitmentFrontier::new();
    assert_eq!(f.position(), None);
    assert_eq!(f.tree_size(), 0);

    let empty_anchor = Anchor::empty_tree();
    assert_eq!(f.anchor(), empty_anchor);
}

#[test]
fn test_append_changes_root() {
    let mut f = CommitmentFrontier::new();
    let empty_root = f.root_hash();

    let result = f.append(test_leaf(0));
    let new_root = result.value.expect("append should succeed");
    assert_ne!(empty_root, new_root);
    assert_eq!(f.root_hash(), new_root);
}

#[test]
fn test_append_tracks_position() {
    let mut f = CommitmentFrontier::new();
    assert_eq!(f.position(), None);
    assert_eq!(f.tree_size(), 0);

    f.append(test_leaf(0)).value.expect("append 0");
    assert_eq!(f.position(), Some(0));
    assert_eq!(f.tree_size(), 1);

    f.append(test_leaf(1)).value.expect("append 1");
    assert_eq!(f.position(), Some(1));
    assert_eq!(f.tree_size(), 2);

    for i in 2..100u64 {
        f.append(test_leaf(i)).value.expect("append loop");
    }
    assert_eq!(f.position(), Some(99));
    assert_eq!(f.tree_size(), 100);
}

#[test]
fn test_deterministic_roots() {
    let mut f1 = CommitmentFrontier::new();
    let mut f2 = CommitmentFrontier::new();

    for i in 0..10u64 {
        f1.append(test_leaf(i)).value.expect("append f1");
        f2.append(test_leaf(i)).value.expect("append f2");
    }

    assert_eq!(f1.root_hash(), f2.root_hash());
}

#[test]
fn test_different_leaves_different_roots() {
    let mut f1 = CommitmentFrontier::new();
    let mut f2 = CommitmentFrontier::new();

    f1.append(test_leaf(0)).value.expect("append f1");
    f2.append(test_leaf(1)).value.expect("append f2");

    assert_ne!(f1.root_hash(), f2.root_hash());
}

#[test]
fn test_serialize_empty() {
    let f = CommitmentFrontier::new();
    let data = f.serialize();
    let f2 = CommitmentFrontier::deserialize(&data).expect("deserialize empty frontier");

    assert_eq!(f.root_hash(), f2.root_hash());
    assert_eq!(f.position(), f2.position());
}

#[test]
fn test_serialize_roundtrip() {
    let mut f = CommitmentFrontier::new();
    for i in 0..100u64 {
        f.append(test_leaf(i)).value.expect("append");
    }

    let data = f.serialize();
    let f2 = CommitmentFrontier::deserialize(&data).expect("deserialize frontier");

    assert_eq!(f.root_hash(), f2.root_hash());
    assert_eq!(f.position(), f2.position());
    assert_eq!(f.tree_size(), f2.tree_size());
}

#[test]
fn test_serialize_roundtrip_with_many_leaves() {
    let mut f = CommitmentFrontier::new();
    for i in 0..1000u64 {
        f.append(test_leaf(i)).value.expect("append");
    }

    let data = f.serialize();
    // Frontier should be small regardless of leaf count
    // 1 (flag) + 8 (position) + 32 (leaf) + 1 (ommer_count) + N*32 (ommers)
    // Max ommers for depth 32 = 32, so max ~1.1KB
    assert!(
        data.len() < 1200,
        "frontier serialized to {} bytes",
        data.len()
    );

    let f2 = CommitmentFrontier::deserialize(&data).expect("deserialize frontier with many leaves");
    assert_eq!(f.root_hash(), f2.root_hash());
    assert_eq!(f.tree_size(), f2.tree_size());
}

#[test]
fn test_invalid_field_element() {
    // All 0xFF bytes is not a valid Pallas field element
    let result = CommitmentFrontier::new().append([0xff; 32]);
    assert!(result.value.is_err());
}

#[test]
fn test_deserialize_invalid_data() {
    assert!(CommitmentFrontier::deserialize(&[]).is_err());
    assert!(CommitmentFrontier::deserialize(&[0x02]).is_err());
    assert!(CommitmentFrontier::deserialize(&[0x01]).is_err());
}

#[test]
fn test_root_hash_is_32_bytes() {
    let f = CommitmentFrontier::new();
    assert_eq!(f.root_hash().len(), 32);
}

#[test]
fn test_empty_tree_root_matches_orchard() {
    let f = CommitmentFrontier::new();
    let root = f.root_hash();
    let expected =
        MerkleHashOrchard::empty_root(Level::from(NOTE_COMMITMENT_TREE_DEPTH as u8)).to_bytes();
    assert_eq!(root, expected);
}

#[test]
fn test_empty_sinsemilla_root_constant() {
    // Verify the precomputed constant matches the runtime value
    let computed = empty_sinsemilla_root();
    assert_eq!(
        computed, EMPTY_SINSEMILLA_ROOT,
        "EMPTY_SINSEMILLA_ROOT constant is stale. Update it to: {:?}",
        computed
    );
}

#[test]
fn test_default_impl() {
    let f = CommitmentFrontier::default();
    assert_eq!(f.position(), None);
    assert_eq!(f.tree_size(), 0);
    assert_eq!(f.root_hash(), CommitmentFrontier::new().root_hash());
}

#[test]
fn test_deserialize_truncated_ommers() {
    // Build a valid serialized frontier with 1 leaf so we know the ommer
    // count byte, then truncate the ommer data.
    let mut f = CommitmentFrontier::new();
    // Append enough leaves to generate ommers. After 3 appends (positions
    // 0,1,2), position=2 has trailing_ones=0 so ommer_count may be 1.
    // After 4 appends position=3 has trailing_ones=2, generating ommers.
    for i in 0..4u64 {
        f.append(test_leaf(i)).value.expect("append");
    }
    let data = f.serialize();
    // data layout: 1 (flag) + 8 (position) + 32 (leaf) + 1 (ommer_count) + N*32
    let ommer_count = data[42] as usize;
    assert!(
        ommer_count > 0,
        "need at least one ommer to test truncation"
    );
    // Truncate: keep header + ommer_count byte but chop the ommer data
    let truncated = &data[..43];
    let err = CommitmentFrontier::deserialize(truncated);
    assert!(err.is_err(), "should fail on truncated ommers");
    let msg = format!("{}", err.expect_err("should be an error"));
    assert!(
        msg.contains("truncated ommers"),
        "expected 'truncated ommers' error, got: {msg}"
    );
}

#[test]
fn test_deserialize_invalid_leaf_field_element() {
    // Construct bytes with valid header but an invalid Pallas field element
    // as the leaf (all 0xFF is not a valid point).
    let mut data = vec![0x01]; // has_frontier = true
    data.extend_from_slice(&0u64.to_be_bytes()); // position = 0
    data.extend_from_slice(&[0xFF; 32]); // invalid leaf
    data.push(0); // ommer_count = 0

    let err = CommitmentFrontier::deserialize(&data);
    assert!(err.is_err(), "should fail on invalid leaf field element");
    let msg = format!("{}", err.expect_err("should be an error"));
    assert!(
        msg.contains("invalid Pallas field element"),
        "expected InvalidFieldElement error, got: {msg}"
    );
}

#[test]
fn test_deserialize_invalid_ommer_field_element() {
    // Build a valid frontier, then replace one ommer with 0xFF bytes.
    let mut f = CommitmentFrontier::new();
    for i in 0..4u64 {
        f.append(test_leaf(i)).value.expect("append");
    }
    let mut data = f.serialize();
    let ommer_count = data[42] as usize;
    assert!(ommer_count > 0, "need at least one ommer");
    // First ommer starts at byte 43, replace it with all 0xFF
    for b in &mut data[43..43 + 32] {
        *b = 0xFF;
    }
    let err = CommitmentFrontier::deserialize(&data);
    assert!(err.is_err(), "should fail on invalid ommer field element");
    let msg = format!("{}", err.expect_err("should be an error"));
    assert!(
        msg.contains("invalid Pallas field element"),
        "expected InvalidFieldElement error, got: {msg}"
    );
}

#[test]
fn test_deserialize_from_parts_failure() {
    // Construct technically valid field elements but with an inconsistent
    // position/ommer combination that `Frontier::from_parts` rejects.
    // Position 0 should have 0 ommers; providing 1 ommer triggers the
    // from_parts validation error.
    let valid_leaf = test_leaf(0);
    let valid_ommer = test_leaf(1);

    let mut data = vec![0x01]; // has_frontier
    data.extend_from_slice(&0u64.to_be_bytes()); // position = 0
    data.extend_from_slice(&valid_leaf); // leaf
    data.push(1); // ommer_count = 1 (wrong for position 0)
    data.extend_from_slice(&valid_ommer); // ommer

    let err = CommitmentFrontier::deserialize(&data);
    assert!(err.is_err(), "should fail on inconsistent from_parts");
    let msg = format!("{}", err.expect_err("should be an error"));
    assert!(
        msg.contains("frontier reconstruction"),
        "expected 'frontier reconstruction' error, got: {msg}"
    );
}

#[test]
fn test_append_cost_sinsemilla_hash_calls() {
    let mut f = CommitmentFrontier::new();

    // First append (position 0): 32 hashes + 0 trailing_ones(empty) = 32
    let r0 = f.append(test_leaf(0));
    r0.value.expect("append 0");
    assert_eq!(r0.cost.sinsemilla_hash_calls, 32);

    // Second append (position 0 in frontier before append): trailing_ones(0)
    // = 0 0 in binary is ...0, trailing_ones = 0, so 32 + 0 = 32
    let r1 = f.append(test_leaf(1));
    r1.value.expect("append 1");
    assert_eq!(r1.cost.sinsemilla_hash_calls, 32);

    // Third append (position 1): trailing_ones(1) = 1, so 32 + 1 = 33
    let r2 = f.append(test_leaf(2));
    r2.value.expect("append 2");
    assert_eq!(r2.cost.sinsemilla_hash_calls, 33);

    // Fourth append (position 2): trailing_ones(2=0b10) = 0, so 32
    let r3 = f.append(test_leaf(3));
    r3.value.expect("append 3");
    assert_eq!(r3.cost.sinsemilla_hash_calls, 32);

    // Fifth append (position 3): trailing_ones(3=0b11) = 2, so 34
    let r4 = f.append(test_leaf(4));
    r4.value.expect("append 4");
    assert_eq!(r4.cost.sinsemilla_hash_calls, 34);
}

fn frontier_from_parts_pair(
    position: u64,
    leaf: [u8; 32],
    ommers: &[[u8; 32]],
) -> (
    CommitmentFrontier,
    incrementalmerkletree::frontier::Frontier<
        MerkleHashOrchard,
        { NOTE_COMMITMENT_TREE_DEPTH as u8 },
    >,
) {
    let mut raw_bytes = Vec::with_capacity(1 + 8 + 32 + 1 + ommers.len() * 32);
    raw_bytes.push(0x01);
    raw_bytes.extend_from_slice(&position.to_be_bytes());
    raw_bytes.extend_from_slice(&leaf);
    raw_bytes.push(ommers.len() as u8);
    for ommer in ommers {
        raw_bytes.extend_from_slice(ommer);
    }
    let cf = CommitmentFrontier::deserialize(&raw_bytes).expect("valid serialized frontier");

    let leaf_h = crate::commitment_frontier::merkle_hash_from_bytes(&leaf).expect("valid leaf");
    let ommer_hs = ommers
        .iter()
        .map(|o| crate::commitment_frontier::merkle_hash_from_bytes(o).expect("valid ommer"))
        .collect();
    let raw = incrementalmerkletree::frontier::Frontier::from_parts(
        incrementalmerkletree::Position::from(position),
        leaf_h,
        ommer_hs,
    )
    .expect("valid raw frontier");
    (cf, raw)
}

#[test]
fn test_memoized_root_matches_raw_frontier_sizes_and_orders() {
    let mut cf = CommitmentFrontier::new();
    let mut raw: incrementalmerkletree::frontier::Frontier<
        MerkleHashOrchard,
        { NOTE_COMMITMENT_TREE_DEPTH as u8 },
    > = incrementalmerkletree::frontier::Frontier::empty();

    let mut cases: Vec<(CommitmentFrontier, MerkleHashOrchard)> = Vec::new();
    cases.push((cf.clone(), raw.root()));

    for i in 0..40u64 {
        let leaf = test_leaf(10_000 + i);
        let leaf_h = crate::commitment_frontier::merkle_hash_from_bytes(&leaf).expect("valid leaf");
        cf.append_no_root(leaf).value.expect("append cf");
        assert!(raw.append(leaf_h));
        cases.push((cf.clone(), raw.root()));
    }

    let pool: Vec<[u8; 32]> = (0..33u64).map(|i| test_leaf(20_000 + i)).collect();
    let power_of_two_sizes: &[u64] = &[
        63,
        64,
        65,
        127,
        128,
        129,
        255,
        256,
        257,
        511,
        512,
        513,
        1023,
        1024,
        1025,
        (1u64 << 16) - 1,
        1u64 << 16,
        (1u64 << 16) + 1,
        (1u64 << 31) - 1,
        1u64 << 31,
        (1u64 << 31) + 1,
        (1u64 << 32) - 1,
        1u64 << 32,
    ];
    for (idx, &size) in power_of_two_sizes.iter().enumerate() {
        let pos = size - 1;
        let ommer_count = pos.count_ones() as usize;
        let leaf = pool[idx % pool.len()];
        let ommers = &pool[..ommer_count];
        let (f, r) = frontier_from_parts_pair(pos, leaf, ommers);
        cases.push((f, r.root()));
    }

    assert!(cases.len() > 8);

    // Ask each twice, plus via serialize/deserialize roundtrip.
    for (f, expected) in &cases {
        assert_eq!(f.root_hash(), expected.to_bytes());
        assert_eq!(f.root_hash(), expected.to_bytes());
        assert_eq!(f.anchor(), Anchor::from(*expected));
        assert_eq!(f.anchor(), Anchor::from(*expected));
        let reloaded = CommitmentFrontier::deserialize(&f.serialize()).expect("roundtrip");
        assert_eq!(reloaded.root_hash(), expected.to_bytes());
        assert_eq!(reloaded.anchor(), Anchor::from(*expected));
    }

    // Reverse order (evicts and repopulates > 8 frontiers).
    for (f, expected) in cases.iter().rev() {
        assert_eq!(f.root_hash(), expected.to_bytes());
        assert_eq!(f.anchor(), Anchor::from(*expected));
    }

    // Interleaved order: keep a hot frontier active across > 8 other frontiers.
    let (hot, hot_expected) = &cases[5];
    for step in (0..cases.len()).step_by(3) {
        let (other, other_expected) = &cases[step];
        assert_eq!(hot.root_hash(), hot_expected.to_bytes());
        assert_eq!(other.root_hash(), other_expected.to_bytes());
        assert_eq!(hot.anchor(), Anchor::from(*hot_expected));
    }
}

#[test]
fn test_memoized_root_concurrent_threads() {
    let mut cf = CommitmentFrontier::new();
    let mut raw: incrementalmerkletree::frontier::Frontier<
        MerkleHashOrchard,
        { NOTE_COMMITMENT_TREE_DEPTH as u8 },
    > = incrementalmerkletree::frontier::Frontier::empty();

    let mut cases: Vec<(CommitmentFrontier, MerkleHashOrchard)> = Vec::new();
    for i in 0..16u64 {
        let leaf = test_leaf(30_000 + i);
        let leaf_h = crate::commitment_frontier::merkle_hash_from_bytes(&leaf).expect("valid leaf");
        cf.append_no_root(leaf).value.expect("append");
        assert!(raw.append(leaf_h));
        cases.push((cf.clone(), raw.root()));
    }

    let threads = 8;
    let barrier = std::sync::Barrier::new(threads);
    std::thread::scope(|s| {
        for tid in 0..threads {
            let cases = &cases;
            let barrier = &barrier;
            s.spawn(move || {
                barrier.wait();
                // Same frontier from all threads at once (cold miss + hot hits).
                for _ in 0..4 {
                    let (f, expected) = &cases[0];
                    assert_eq!(f.root_hash(), expected.to_bytes());
                    assert_eq!(f.anchor(), Anchor::from(*expected));
                }
                barrier.wait();
                // Different frontiers (> 8) in per-thread rotated order.
                for round in 0..2 {
                    for j in 0..cases.len() {
                        let idx = (j + tid * 3 + round) % cases.len();
                        let (f, expected) = &cases[idx];
                        assert_eq!(f.root_hash(), expected.to_bytes());
                        assert_eq!(f.anchor(), Anchor::from(*expected));
                    }
                }
            });
        }
    });
}

#[test]
fn test_memoized_root_distinguishes_position_only() {
    let leaf = test_leaf(40_000);
    let ommers = [test_leaf(40_001), test_leaf(40_002), test_leaf(40_003)];
    // Positions 0b1011 (11) and 0b1101 (13) both require 3 ommers.
    let (base, raw_base) = frontier_from_parts_pair(0b1011, leaf, &ommers);
    let (diff_pos, raw_diff) = frontier_from_parts_pair(0b1101, leaf, &ommers);

    let base_root = base.root_hash();
    assert_eq!(base_root, raw_base.root().to_bytes());

    let diff_root = diff_pos.root_hash();
    assert_eq!(diff_root, raw_diff.root().to_bytes());
    assert_ne!(diff_root, base_root);
    assert_eq!(diff_pos.anchor(), Anchor::from(raw_diff.root()));
}

#[test]
fn test_memoized_root_distinguishes_leaf_only() {
    let ommers = [test_leaf(41_001), test_leaf(41_002), test_leaf(41_003)];
    let (base, raw_base) = frontier_from_parts_pair(0b1011, test_leaf(41_000), &ommers);
    let (diff_leaf, raw_diff) = frontier_from_parts_pair(0b1011, test_leaf(41_099), &ommers);

    let base_root = base.root_hash();
    assert_eq!(base_root, raw_base.root().to_bytes());

    let diff_root = diff_leaf.root_hash();
    assert_eq!(diff_root, raw_diff.root().to_bytes());
    assert_ne!(diff_root, base_root);
    assert_eq!(diff_leaf.anchor(), Anchor::from(raw_diff.root()));
}

#[test]
fn test_memoized_root_distinguishes_ommer_only() {
    let leaf = test_leaf(42_000);
    let base_ommers = [test_leaf(42_001), test_leaf(42_002), test_leaf(42_003)];
    let (base, raw_base) = frontier_from_parts_pair(0b1011, leaf, &base_ommers);
    let expected_base = raw_base.root().to_bytes();

    for slot in 0..base_ommers.len() {
        assert_eq!(base.root_hash(), expected_base);

        let mut modified = base_ommers;
        modified[slot] = test_leaf(42_100 + slot as u64);
        let (diff_ommer, raw_diff) = frontier_from_parts_pair(0b1011, leaf, &modified);

        let diff_root = diff_ommer.root_hash();
        assert_eq!(diff_root, raw_diff.root().to_bytes());
        assert_ne!(diff_root, expected_base);
        assert_eq!(diff_ommer.anchor(), Anchor::from(raw_diff.root()));
    }
}

#[test]
fn test_memoized_root_costs_unchanged_on_repeated_calls() {
    let mut f1 = CommitmentFrontier::new();
    for i in 0..10u64 {
        f1.append_no_root(test_leaf(50_000 + i))
            .value
            .expect("append_no_root");
    }
    let mut f2 = CommitmentFrontier::deserialize(&f1.serialize()).expect("roundtrip");

    let first = f1.root_hash_with_cost();
    let second = f1.root_hash_with_cost();
    let from_reload = f2.root_hash_with_cost();
    assert_eq!(first.value, second.value);
    assert_eq!(first.value, from_reload.value);
    assert_eq!(first.cost, second.cost);
    assert_eq!(first.cost, from_reload.cost);
    assert_eq!(first.cost.sinsemilla_hash_calls, 32);

    let next_leaf = test_leaf(50_999);
    let r1 = f1.append(next_leaf);
    let r2 = f2.append(next_leaf);
    assert_eq!(r1.value.expect("append f1"), r2.value.expect("append f2"));
    assert_eq!(r1.cost, r2.cost);
}

#[test]
fn test_deserialize_invalid_frontier_flag() {
    // Test with a frontier flag value that is neither 0x00 nor 0x01
    let err = CommitmentFrontier::deserialize(&[0x42]);
    assert!(err.is_err());
    let msg = format!("{}", err.expect_err("should be an error"));
    assert!(
        msg.contains("invalid frontier flag: 0x42"),
        "expected 'invalid frontier flag' error, got: {msg}"
    );
}
