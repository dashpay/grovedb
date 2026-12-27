use grovedb_element::{
    error::ElementError, reference_path::ReferencePathType, Element, ElementFlags,
};
use grovedb_version::version::GroveVersion;
use integer_encoding::VarInt;

fn sample_flags() -> Option<ElementFlags> {
    Some(vec![9, 8, 7])
}

#[test]
fn constructors_create_expected_tree_variants() {
    // Empty tree constructors
    assert_eq!(Element::empty_tree(), Element::Tree(None, None));
    assert_eq!(
        Element::empty_tree_with_flags(sample_flags()),
        Element::Tree(None, sample_flags())
    );

    // Non-empty tree constructors
    assert_eq!(
        Element::new_tree(Some(vec![1, 2, 3])),
        Element::Tree(Some(vec![1, 2, 3]), None)
    );
    assert_eq!(
        Element::new_tree_with_flags(Some(vec![2]), sample_flags()),
        Element::Tree(Some(vec![2]), sample_flags())
    );
}

#[test]
fn constructors_create_expected_sum_and_big_sum_tree_variants() {
    // Empty sum tree constructors
    assert_eq!(Element::empty_sum_tree(), Element::SumTree(None, 0, None));
    assert_eq!(
        Element::empty_sum_tree_with_flags(sample_flags()),
        Element::SumTree(None, 0, sample_flags())
    );

    // Non-empty sum tree constructors
    assert_eq!(
        Element::new_sum_tree(Some(vec![3])),
        Element::SumTree(Some(vec![3]), 0, None)
    );
    assert_eq!(
        Element::new_sum_tree_with_flags(Some(vec![3]), sample_flags()),
        Element::SumTree(Some(vec![3]), 0, sample_flags())
    );
    assert_eq!(
        Element::new_sum_tree_with_flags_and_sum_value(Some(vec![3]), 11, sample_flags()),
        Element::SumTree(Some(vec![3]), 11, sample_flags())
    );

    // Empty big sum tree constructors
    assert_eq!(
        Element::empty_big_sum_tree(),
        Element::BigSumTree(None, 0, None)
    );
    assert_eq!(
        Element::empty_big_sum_tree_with_flags(sample_flags()),
        Element::BigSumTree(None, 0, sample_flags())
    );

    // Non-empty big sum tree constructors
    assert_eq!(
        Element::new_big_sum_tree(Some(vec![4])),
        Element::BigSumTree(Some(vec![4]), 0, None)
    );
    assert_eq!(
        Element::new_big_sum_tree_with_flags(Some(vec![4]), sample_flags()),
        Element::BigSumTree(Some(vec![4]), 0, sample_flags())
    );
    assert_eq!(
        Element::new_big_sum_tree_with_flags_and_sum_value(
            Some(vec![4]),
            i128::from(i64::MAX) + 1,
            sample_flags()
        ),
        Element::BigSumTree(Some(vec![4]), i128::from(i64::MAX) + 1, sample_flags())
    );
}

#[test]
fn constructors_create_expected_count_and_count_sum_tree_variants() {
    // Empty count tree constructors
    assert_eq!(
        Element::empty_count_tree(),
        Element::CountTree(None, 0, None)
    );
    assert_eq!(
        Element::empty_count_tree_with_flags(sample_flags()),
        Element::CountTree(None, 0, sample_flags())
    );

    // Non-empty count tree constructors
    assert_eq!(
        Element::new_count_tree(Some(vec![5])),
        Element::CountTree(Some(vec![5]), 0, None)
    );
    assert_eq!(
        Element::new_count_tree_with_flags(Some(vec![5]), sample_flags()),
        Element::CountTree(Some(vec![5]), 0, sample_flags())
    );
    assert_eq!(
        Element::new_count_tree_with_flags_and_count_value(Some(vec![5]), 9, sample_flags()),
        Element::CountTree(Some(vec![5]), 9, sample_flags())
    );

    // Empty count sum tree constructors
    assert_eq!(
        Element::empty_count_sum_tree(),
        Element::CountSumTree(None, 0, 0, None)
    );
    assert_eq!(
        Element::empty_count_sum_tree_with_flags(sample_flags()),
        Element::CountSumTree(None, 0, 0, sample_flags())
    );

    // Non-empty count sum tree constructors
    assert_eq!(
        Element::new_count_sum_tree(Some(vec![6])),
        Element::CountSumTree(Some(vec![6]), 0, 0, None)
    );
    assert_eq!(
        Element::new_count_sum_tree_with_flags(Some(vec![6]), sample_flags()),
        Element::CountSumTree(Some(vec![6]), 0, 0, sample_flags())
    );
    assert_eq!(
        Element::new_count_sum_tree_with_flags_and_sum_and_count_value(
            Some(vec![6]),
            2,
            -3,
            sample_flags()
        ),
        Element::CountSumTree(Some(vec![6]), 2, -3, sample_flags())
    );
}

#[test]
fn constructors_create_expected_reference_variants() {
    let ref_path = ReferencePathType::SiblingReference(vec![5]);
    assert_eq!(
        Element::new_reference(ref_path.clone()),
        Element::Reference(ref_path.clone(), None, None)
    );
    assert_eq!(
        Element::new_reference_with_flags(ref_path.clone(), sample_flags()),
        Element::Reference(ref_path.clone(), None, sample_flags())
    );
    assert_eq!(
        Element::new_reference_with_hops(ref_path.clone(), Some(5)),
        Element::Reference(ref_path.clone(), Some(5), None)
    );
    assert_eq!(
        Element::new_reference_with_max_hops_and_flags(ref_path, Some(6), sample_flags()),
        Element::Reference(
            ReferencePathType::SiblingReference(vec![5]),
            Some(6),
            sample_flags()
        )
    );
}

#[test]
fn constructors_create_expected_provable_tree_variants() {
    // Provable count tree constructors
    assert_eq!(
        Element::empty_provable_count_tree(),
        Element::ProvableCountTree(None, 0, None)
    );
    assert_eq!(
        Element::empty_provable_count_tree_with_flags(sample_flags()),
        Element::ProvableCountTree(None, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_tree(Some(vec![7])),
        Element::ProvableCountTree(Some(vec![7]), 0, None)
    );
    assert_eq!(
        Element::new_provable_count_tree_with_flags(Some(vec![7]), sample_flags()),
        Element::ProvableCountTree(Some(vec![7]), 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_tree_with_flags_and_count_value(
            Some(vec![7]),
            12,
            sample_flags()
        ),
        Element::ProvableCountTree(Some(vec![7]), 12, sample_flags())
    );

    // Provable count sum tree constructors
    assert_eq!(
        Element::empty_provable_count_sum_tree(),
        Element::ProvableCountSumTree(None, 0, 0, None)
    );
    assert_eq!(
        Element::empty_provable_count_sum_tree_with_flags(sample_flags()),
        Element::ProvableCountSumTree(None, 0, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_sum_tree(Some(vec![8])),
        Element::ProvableCountSumTree(Some(vec![8]), 0, 0, None)
    );
    assert_eq!(
        Element::new_provable_count_sum_tree_with_flags(Some(vec![8]), sample_flags()),
        Element::ProvableCountSumTree(Some(vec![8]), 0, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_sum_tree_with_flags_and_sum_and_count_value(
            Some(vec![8]),
            7,
            -9,
            sample_flags()
        ),
        Element::ProvableCountSumTree(Some(vec![8]), 7, -9, sample_flags())
    );
}

#[test]
fn constructors_create_expected_commitment_mmr_bulk_dense_variants() {
    // Commitment tree constructors
    assert_eq!(
        Element::empty_commitment_tree(4).expect("valid chunk_power"),
        Element::CommitmentTree(0, 4, None)
    );
    assert_eq!(
        Element::empty_commitment_tree_with_flags(4, sample_flags()).expect("valid chunk_power"),
        Element::CommitmentTree(0, 4, sample_flags())
    );
    assert_eq!(
        Element::new_commitment_tree(11, 5, sample_flags()),
        Element::CommitmentTree(11, 5, sample_flags())
    );

    // MMR tree constructors
    assert_eq!(Element::empty_mmr_tree(), Element::MmrTree(0, None));
    assert_eq!(
        Element::empty_mmr_tree_with_flags(sample_flags()),
        Element::MmrTree(0, sample_flags())
    );
    assert_eq!(
        Element::new_mmr_tree(17, sample_flags()),
        Element::MmrTree(17, sample_flags())
    );

    // Bulk append tree constructors
    assert_eq!(
        Element::empty_bulk_append_tree(6).expect("valid chunk_power"),
        Element::BulkAppendTree(0, 6, None)
    );
    assert_eq!(
        Element::empty_bulk_append_tree_with_flags(6, sample_flags()).expect("valid chunk_power"),
        Element::BulkAppendTree(0, 6, sample_flags())
    );
    assert_eq!(
        Element::new_bulk_append_tree(99, 7, sample_flags()),
        Element::BulkAppendTree(99, 7, sample_flags())
    );

    // Dense tree constructors
    assert_eq!(
        Element::empty_dense_tree(9),
        Element::DenseAppendOnlyFixedSizeTree(0, 9, None)
    );
    assert_eq!(
        Element::empty_dense_tree_with_flags(9, sample_flags()),
        Element::DenseAppendOnlyFixedSizeTree(0, 9, sample_flags())
    );
    assert_eq!(
        Element::new_dense_tree(13, 9, sample_flags()),
        Element::DenseAppendOnlyFixedSizeTree(13, 9, sample_flags())
    );
}

#[test]
fn value_helpers_and_conversion_errors_work() {
    let item = Element::new_item(vec![1, 2, 3]);
    let sum_item = Element::new_sum_item(-5);
    let item_with_sum = Element::new_item_with_sum_item(vec![4, 5], 8);
    let sum_tree = Element::new_sum_tree_with_flags_and_sum_value(Some(vec![10]), -22, None);
    let big_sum_tree =
        Element::new_big_sum_tree_with_flags_and_sum_value(Some(vec![11]), 123_456_789_012, None);
    let count_tree = Element::new_count_tree_with_flags_and_count_value(Some(vec![12]), 42, None);
    let count_sum_tree =
        Element::new_count_sum_tree_with_flags_and_sum_and_count_value(Some(vec![13]), 7, -6, None);
    let provable_count_tree =
        Element::new_provable_count_tree_with_flags_and_count_value(Some(vec![14]), 19, None);
    let provable_count_sum_tree =
        Element::new_provable_count_sum_tree_with_flags_and_sum_and_count_value(
            Some(vec![15]),
            5,
            4,
            None,
        );

    assert_eq!(item.sum_value_or_default(), 0);
    assert_eq!(sum_item.sum_value_or_default(), -5);
    assert_eq!(item_with_sum.sum_value_or_default(), 8);
    assert_eq!(sum_tree.sum_value_or_default(), -22);
    assert_eq!(count_sum_tree.sum_value_or_default(), -6);
    assert_eq!(provable_count_sum_tree.sum_value_or_default(), 4);

    assert_eq!(item.count_value_or_default(), 1);
    assert_eq!(count_tree.count_value_or_default(), 42);
    assert_eq!(count_sum_tree.count_value_or_default(), 7);
    assert_eq!(provable_count_tree.count_value_or_default(), 19);
    assert_eq!(provable_count_sum_tree.count_value_or_default(), 5);

    assert_eq!(item.count_sum_value_or_default(), (1, 0));
    assert_eq!(sum_item.count_sum_value_or_default(), (1, -5));
    assert_eq!(item_with_sum.count_sum_value_or_default(), (1, 8));
    assert_eq!(sum_tree.count_sum_value_or_default(), (1, -22));
    assert_eq!(count_tree.count_sum_value_or_default(), (42, 0));
    assert_eq!(count_sum_tree.count_sum_value_or_default(), (7, -6));
    assert_eq!(provable_count_tree.count_sum_value_or_default(), (19, 0));
    assert_eq!(provable_count_sum_tree.count_sum_value_or_default(), (5, 4));

    assert_eq!(item.big_sum_value_or_default(), 0);
    assert_eq!(sum_item.big_sum_value_or_default(), -5);
    assert_eq!(item_with_sum.big_sum_value_or_default(), 8);
    assert_eq!(sum_tree.big_sum_value_or_default(), -22);
    assert_eq!(count_sum_tree.big_sum_value_or_default(), -6);
    assert_eq!(provable_count_sum_tree.big_sum_value_or_default(), 4);
    assert_eq!(big_sum_tree.big_sum_value_or_default(), 123_456_789_012);

    assert_eq!(sum_item.as_sum_item_value().unwrap(), -5);
    assert_eq!(item_with_sum.as_sum_item_value().unwrap(), 8);
    assert!(matches!(
        item.as_sum_item_value(),
        Err(ElementError::WrongElementType("expected a sum item"))
    ));

    assert_eq!(sum_item.clone().into_sum_item_value().unwrap(), -5);
    assert_eq!(item_with_sum.clone().into_sum_item_value().unwrap(), 8);
    assert!(matches!(
        item.clone().into_sum_item_value(),
        Err(ElementError::WrongElementType("expected a sum item"))
    ));

    assert_eq!(sum_tree.as_sum_tree_value().unwrap(), -22);
    assert!(matches!(
        item.as_sum_tree_value(),
        Err(ElementError::WrongElementType("expected a sum tree"))
    ));
    assert_eq!(sum_tree.clone().into_sum_tree_value().unwrap(), -22);
    assert!(matches!(
        item.clone().into_sum_tree_value(),
        Err(ElementError::WrongElementType("expected a sum tree"))
    ));

    assert_eq!(item.as_item_bytes().unwrap(), &[1, 2, 3]);
    assert_eq!(item_with_sum.as_item_bytes().unwrap(), &[4, 5]);
    assert!(matches!(
        sum_item.as_item_bytes(),
        Err(ElementError::WrongElementType("expected an item"))
    ));

    assert_eq!(item.clone().into_item_bytes().unwrap(), vec![1, 2, 3]);
    assert_eq!(item_with_sum.clone().into_item_bytes().unwrap(), vec![4, 5]);
    assert!(matches!(
        sum_item.clone().into_item_bytes(),
        Err(ElementError::WrongElementType("expected an item"))
    ));

    let ref_path = ReferencePathType::AbsolutePathReference(vec![vec![1], vec![2]]);
    let reference = Element::new_reference(ref_path.clone());
    assert_eq!(
        reference.clone().into_reference_path_type().unwrap(),
        ref_path.clone()
    );
    assert!(matches!(
        item.clone().into_reference_path_type(),
        Err(ElementError::WrongElementType("expected a reference"))
    ));

    assert!(sum_tree.is_sum_tree());
    assert!(big_sum_tree.is_big_sum_tree());
    assert!(Element::empty_tree().is_basic_tree());
    assert!(Element::empty_tree().is_any_tree());
    assert!(Element::empty_sum_tree().is_any_tree());
    assert!(Element::empty_big_sum_tree().is_any_tree());
    assert!(Element::empty_count_tree().is_any_tree());
    assert!(Element::empty_count_sum_tree().is_any_tree());
    assert!(Element::empty_provable_count_tree().is_any_tree());
    assert!(Element::empty_provable_count_sum_tree().is_any_tree());
    assert!(Element::empty_commitment_tree(1)
        .expect("valid chunk_power")
        .is_any_tree());
    assert!(Element::empty_mmr_tree().is_any_tree());
    assert!(Element::empty_bulk_append_tree(1)
        .expect("valid chunk_power")
        .is_any_tree());
    assert!(Element::empty_dense_tree(2).is_any_tree());

    assert!(Element::empty_commitment_tree(2)
        .expect("valid chunk_power")
        .is_commitment_tree());
    assert!(Element::empty_mmr_tree().is_mmr_tree());
    assert!(Element::empty_bulk_append_tree(2)
        .expect("valid chunk_power")
        .is_bulk_append_tree());
    assert!(Element::empty_dense_tree(3).is_dense_tree());

    assert!(reference.is_reference());
    assert!(item.is_any_item());
    assert!(sum_item.is_any_item());
    assert!(item_with_sum.is_any_item());
    assert!(item.is_basic_item());
    assert!(item.has_basic_item());
    assert!(item_with_sum.has_basic_item());
    assert!(sum_item.is_sum_item());
    assert!(item_with_sum.is_sum_item());
    assert!(item_with_sum.is_item_with_sum_item());

    assert!(Element::empty_commitment_tree(2)
        .expect("valid chunk_power")
        .uses_non_merk_data_storage());
    assert!(Element::empty_mmr_tree().uses_non_merk_data_storage());
    assert!(Element::empty_bulk_append_tree(2)
        .expect("valid chunk_power")
        .uses_non_merk_data_storage());
    assert!(Element::empty_dense_tree(2).uses_non_merk_data_storage());
    assert!(!Element::empty_tree().uses_non_merk_data_storage());
    assert!(!item.uses_non_merk_data_storage());

    assert_eq!(
        Element::new_commitment_tree(44, 2, None).non_merk_entry_count(),
        Some(44)
    );
    assert_eq!(
        Element::new_mmr_tree(66, None).non_merk_entry_count(),
        Some(66)
    );
    assert_eq!(
        Element::new_bulk_append_tree(77, 2, None).non_merk_entry_count(),
        Some(77)
    );
    assert_eq!(
        Element::new_dense_tree(88, 3, None).non_merk_entry_count(),
        Some(88)
    );
    assert_eq!(Element::empty_tree().non_merk_entry_count(), None);
    assert_eq!(item.non_merk_entry_count(), None);
}

#[test]
fn flag_accessors_and_setters_cover_all_paths() {
    let mut element = Element::new_sum_item_with_flags(5, Some(vec![1, 2]));

    assert_eq!(element.get_flags(), &Some(vec![1, 2]));

    {
        let flags_mut = element.get_flags_mut();
        *flags_mut = Some(vec![9, 9]);
    }
    assert_eq!(element.get_flags(), &Some(vec![9, 9]));

    element.set_flags(None);
    assert_eq!(element.get_flags(), &None);

    let owned = element.get_flags_owned();
    assert_eq!(owned, None);

    let owned_item = Element::new_item_with_flags(vec![1], Some(vec![4, 5]));
    assert_eq!(owned_item.get_flags_owned(), Some(vec![4, 5]));
}

#[test]
fn required_item_space_matches_manual_formula() {
    let grove_version = GroveVersion::latest();
    let len: u32 = 127;
    let flag_len: u32 = 511;

    let required = Element::required_item_space(len, flag_len, grove_version).unwrap();
    let expected =
        len + len.required_space() as u32 + flag_len + flag_len.required_space() as u32 + 1;

    assert_eq!(required, expected);
}

/// Exercise the `check_grovedb_v0!` mismatch arm for both new helpers
/// so the macro-expanded error path is covered. The helpers only know
/// version `0`; flipping the version field to `1` must return a
/// `VersionError` instead of a value.
#[test]
fn required_with_sum_item_space_helpers_reject_unknown_version() {
    let mut bad_version = GroveVersion::latest().clone();
    bad_version
        .grovedb_versions
        .element
        .required_item_with_sum_item_space = 1;
    bad_version
        .grovedb_versions
        .element
        .required_reference_with_sum_item_space = 1;

    let item_err = Element::required_item_with_sum_item_space(1, 1, &bad_version).unwrap_err();
    assert!(
        matches!(item_err, ElementError::VersionError(_)),
        "expected VersionError, got {:?}",
        item_err
    );

    let ref_err = Element::required_reference_with_sum_item_space(1, 1, &bad_version).unwrap_err();
    assert!(
        matches!(ref_err, ElementError::VersionError(_)),
        "expected VersionError, got {:?}",
        ref_err
    );
}

#[test]
fn required_item_with_sum_item_space_matches_manual_formula() {
    let grove_version = GroveVersion::latest();
    let len: u32 = 127;
    let flag_len: u32 = 511;

    let required =
        Element::required_item_with_sum_item_space(len, flag_len, grove_version).unwrap();
    let expected =
        len + len.required_space() as u32 + flag_len + flag_len.required_space() as u32 + 10 + 1;

    assert_eq!(required, expected);
}

/// The load-bearing contract for fee estimation: the helper must return
/// at least the actual serialized size of every `ItemWithSumItem`. Exact
/// equality is not required — undercounting is what would break dry-run
/// fees. We test boundary sum values (small / large positive / large
/// negative) because bincode varint encoding has different lengths at
/// each step.
#[test]
fn required_item_with_sum_item_space_is_upper_bound() {
    let grove_version = GroveVersion::latest();

    let payloads: &[&[u8]] = &[&[], b"a", &[0xAB; 250], &[0xCD; 65_500]];
    let flag_variants: &[Option<Vec<u8>>] =
        &[None, Some(vec![]), Some(vec![1]), Some(vec![9; 250])];
    let sum_values: &[i64] = &[0, 1, -1, 250, -250, i64::MAX, i64::MIN, i32::MAX as i64];

    for payload in payloads {
        for flags in flag_variants {
            for &sum in sum_values {
                let element = Element::new_item_with_sum_item_with_flags(
                    payload.to_vec(),
                    sum,
                    flags.clone(),
                );
                let serialized_len = element.serialize(grove_version).unwrap().len() as u32;
                let flag_len = flags.as_ref().map(|f| f.len()).unwrap_or(0) as u32;
                let required = Element::required_item_with_sum_item_space(
                    payload.len() as u32,
                    flag_len,
                    grove_version,
                )
                .unwrap();

                assert!(
                    required >= serialized_len,
                    "required={} must be >= serialized={} for payload_len={} flag_len={} sum={}",
                    required,
                    serialized_len,
                    payload.len(),
                    flag_len,
                    sum,
                );
            }
        }
    }
}

#[test]
fn required_reference_with_sum_item_space_matches_manual_formula() {
    let grove_version = GroveVersion::latest();
    let path_len: u32 = 64;
    let flag_len: u32 = 32;

    let required =
        Element::required_reference_with_sum_item_space(path_len, flag_len, grove_version).unwrap();
    let expected = path_len
        + path_len.required_space() as u32
        + flag_len
        + flag_len.required_space() as u32
        + 10
        + 1;

    assert_eq!(required, expected);
}

/// Upper-bound contract for `ReferenceWithSumItem`. Builds a reference
/// from a known absolute path and asserts the helper returns at least
/// the actual serialized length once the caller has folded `max_hop`
/// into `path_len`. We serialize the reference path separately to
/// compute the worst-case path payload size the way real callers do
/// (e.g. dash-platform's `add_document_to_primary_storage`).
#[test]
fn required_reference_with_sum_item_space_is_upper_bound() {
    use bincode::config;

    let grove_version = GroveVersion::latest();

    let path_variants: &[Vec<Vec<u8>>] = &[
        vec![vec![0]],
        vec![vec![0], b"contracts".to_vec(), b"documents".to_vec()],
        vec![vec![0xFF; 32], vec![0xAB; 32], vec![0xCD; 32]],
    ];
    let max_hops: &[Option<u8>] = &[None, Some(0), Some(255)];
    let flag_variants: &[Option<Vec<u8>>] = &[None, Some(vec![]), Some(vec![1, 2, 3])];
    let sum_values: &[i64] = &[0, 1, -1, i64::MAX, i64::MIN];

    let bincode_cfg = config::standard().with_big_endian().with_no_limit();

    for raw_path in path_variants {
        let reference_path = ReferencePathType::AbsolutePathReference(raw_path.clone());
        // Caller-side worst-case for the variable-length payload: the
        // serialized size of the ReferencePathType plus the max_hop
        // (`Option<u8>` ≤ 2 bytes) that the helper expects folded in.
        let path_payload_len = bincode::encode_to_vec(&reference_path, bincode_cfg)
            .unwrap()
            .len() as u32
            + 2;

        for &max_hop in max_hops {
            for flags in flag_variants {
                for &sum in sum_values {
                    let element = Element::new_reference_with_sum_item_with_max_hops_and_flags(
                        reference_path.clone(),
                        max_hop,
                        sum,
                        flags.clone(),
                    );
                    let serialized_len = element.serialize(grove_version).unwrap().len() as u32;
                    let flag_len = flags.as_ref().map(|f| f.len()).unwrap_or(0) as u32;
                    let required = Element::required_reference_with_sum_item_space(
                        path_payload_len,
                        flag_len,
                        grove_version,
                    )
                    .unwrap();

                    assert!(
                        required >= serialized_len,
                        "required={} must be >= serialized={} for path_payload_len={} flag_len={} max_hop={:?} sum={}",
                        required,
                        serialized_len,
                        path_payload_len,
                        flag_len,
                        max_hop,
                        sum,
                    );
                }
            }
        }
    }
}

#[test]
fn convert_if_reference_to_absolute_reference_converts_and_preserves_other_types() {
    let path = [b"root".as_ref(), b"branch".as_ref()];
    let key = Some(b"leaf".as_ref());

    let cousin_ref = Element::new_reference_with_max_hops_and_flags(
        ReferencePathType::CousinReference(b"other".to_vec()),
        Some(3),
        Some(vec![7]),
    );
    let converted = cousin_ref
        .clone()
        .convert_if_reference_to_absolute_reference(&path, key)
        .unwrap();
    assert_eq!(
        converted,
        Element::Reference(
            ReferencePathType::AbsolutePathReference(vec![
                b"root".to_vec(),
                b"other".to_vec(),
                b"leaf".to_vec(),
            ]),
            Some(3),
            Some(vec![7]),
        )
    );

    let absolute_ref = Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
        b"a".to_vec(),
        b"b".to_vec(),
    ]));
    assert_eq!(
        absolute_ref
            .clone()
            .convert_if_reference_to_absolute_reference(&path, key)
            .unwrap(),
        absolute_ref
    );

    let non_ref = Element::new_item(vec![1, 2, 3]);
    assert_eq!(
        non_ref
            .clone()
            .convert_if_reference_to_absolute_reference(&path, key)
            .unwrap(),
        non_ref
    );

    let bad_ref = Element::new_reference(ReferencePathType::CousinReference(b"x".to_vec()));
    let err = bad_ref
        .convert_if_reference_to_absolute_reference(&[], None)
        .unwrap_err();
    assert!(matches!(
        err,
        ElementError::InvalidInput("reference stored path cannot satisfy reference constraints")
    ));
}

/// Coverage for every `ProvableSumTree` constructor and helper. Mirrors
/// `constructors_create_expected_provable_tree_variants` plus the relevant
/// sections of `value_helpers_and_conversion_errors_work`.
#[test]
fn provable_sum_tree_constructors_and_helpers() {
    // --- Constructors ---
    assert_eq!(
        Element::empty_provable_sum_tree(),
        Element::ProvableSumTree(None, 0, None)
    );
    assert_eq!(
        Element::empty_provable_sum_tree_with_flags(sample_flags()),
        Element::ProvableSumTree(None, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_sum_tree(Some(vec![20])),
        Element::ProvableSumTree(Some(vec![20]), 0, None)
    );
    assert_eq!(
        Element::new_provable_sum_tree_with_flags(Some(vec![20]), sample_flags()),
        Element::ProvableSumTree(Some(vec![20]), 0, sample_flags())
    );
    let with_sum = Element::new_provable_sum_tree_with_flags_and_sum_value(
        Some(vec![20]),
        -123,
        sample_flags(),
    );
    assert_eq!(
        with_sum,
        Element::ProvableSumTree(Some(vec![20]), -123, sample_flags())
    );

    // --- Type predicates / classification ---
    assert!(with_sum.is_provable_sum_tree());
    assert!(with_sum.is_any_tree());
    assert!(!with_sum.is_sum_tree());
    assert!(!with_sum.is_basic_tree());
    assert!(!with_sum.is_commitment_tree());
    assert!(!with_sum.is_mmr_tree());
    assert!(!with_sum.is_bulk_append_tree());
    assert!(!with_sum.is_dense_tree());
    assert!(!with_sum.uses_non_merk_data_storage());
    assert_eq!(with_sum.non_merk_entry_count(), None);

    // --- Value accessors (borrowed) ---
    assert_eq!(with_sum.as_provable_sum_tree_value().unwrap(), -123);
    assert_eq!(with_sum.sum_value_or_default(), -123);
    assert_eq!(with_sum.big_sum_value_or_default(), -123);

    // Wrong-element error paths for as_provable_sum_tree_value / into_provable_sum_tree_value.
    let item = Element::new_item(vec![1, 2, 3]);
    assert!(matches!(
        item.as_provable_sum_tree_value(),
        Err(ElementError::WrongElementType(
            "expected a provable sum tree"
        ))
    ));
    assert!(matches!(
        item.clone().into_provable_sum_tree_value(),
        Err(ElementError::WrongElementType(
            "expected a provable sum tree"
        ))
    ));

    // --- Value accessor (owned) ---
    assert_eq!(
        with_sum.clone().into_provable_sum_tree_value().unwrap(),
        -123
    );

    // is_provable_sum_tree returns false for non-ProvableSumTree variants.
    assert!(!Element::empty_tree().is_provable_sum_tree());
    assert!(!Element::empty_sum_tree().is_provable_sum_tree());
    assert!(!Element::empty_provable_count_tree().is_provable_sum_tree());
}

/// Coverage for every `ProvableCountProvableSumTree` constructor and
/// helper. Mirrors `provable_sum_tree_constructors_and_helpers` for the
/// dual-axis variant: predicates, value accessors (borrowed + owned),
/// wrong-element error paths, and boundary value (negative sum +
/// non-trivial count) round-trips.
#[test]
fn provable_count_provable_sum_tree_constructors_and_helpers() {
    // --- Constructors ---
    assert_eq!(
        Element::empty_provable_count_provable_sum_tree(),
        Element::ProvableCountProvableSumTree(None, 0, 0, None)
    );
    assert_eq!(
        Element::empty_provable_count_provable_sum_tree_with_flags(sample_flags()),
        Element::ProvableCountProvableSumTree(None, 0, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_provable_sum_tree(Some(vec![21])),
        Element::ProvableCountProvableSumTree(Some(vec![21]), 0, 0, None)
    );
    assert_eq!(
        Element::new_provable_count_provable_sum_tree_with_flags(Some(vec![21]), sample_flags()),
        Element::ProvableCountProvableSumTree(Some(vec![21]), 0, 0, sample_flags())
    );
    // Boundary: maximal count + minimal sum simultaneously — exercises the
    // dual-axis arithmetic without any overflow concern at this layer.
    let with_count_and_sum =
        Element::new_provable_count_provable_sum_tree_with_flags_and_sum_and_count_value(
            Some(vec![21]),
            u64::MAX,
            i64::MIN,
            sample_flags(),
        );
    assert_eq!(
        with_count_and_sum,
        Element::ProvableCountProvableSumTree(Some(vec![21]), u64::MAX, i64::MIN, sample_flags())
    );

    // --- Type predicates / classification ---
    assert!(with_count_and_sum.is_provable_count_provable_sum_tree());
    assert!(with_count_and_sum.is_any_tree());
    // The variant is NOT a basic/sum/big-sum tree — those predicates must
    // return false to avoid misclassification in code that needs to know
    // which specific tree flavor it has.
    assert!(!with_count_and_sum.is_sum_tree());
    assert!(!with_count_and_sum.is_big_sum_tree());
    assert!(!with_count_and_sum.is_basic_tree());
    assert!(!with_count_and_sum.is_provable_sum_tree());
    assert!(!with_count_and_sum.is_commitment_tree());
    assert!(!with_count_and_sum.is_mmr_tree());
    assert!(!with_count_and_sum.is_bulk_append_tree());
    assert!(!with_count_and_sum.is_dense_tree());
    assert!(!with_count_and_sum.uses_non_merk_data_storage());
    assert_eq!(with_count_and_sum.non_merk_entry_count(), None);

    // --- Value accessors (borrowed) ---
    assert_eq!(
        with_count_and_sum
            .as_provable_count_provable_sum_tree_value()
            .unwrap(),
        (u64::MAX, i64::MIN)
    );
    assert_eq!(with_count_and_sum.sum_value_or_default(), i64::MIN);
    assert_eq!(with_count_and_sum.count_value_or_default(), u64::MAX);
    assert_eq!(
        with_count_and_sum.big_sum_value_or_default(),
        i64::MIN as i128
    );
    assert_eq!(
        with_count_and_sum.count_sum_value_or_default(),
        (u64::MAX, i64::MIN)
    );

    // --- Wrong-element error paths ---
    let item = Element::new_item(vec![1, 2, 3]);
    assert!(matches!(
        item.as_provable_count_provable_sum_tree_value(),
        Err(ElementError::WrongElementType(
            "expected a provable count provable sum tree"
        ))
    ));
    assert!(matches!(
        item.clone().into_provable_count_provable_sum_tree_value(),
        Err(ElementError::WrongElementType(
            "expected a provable count provable sum tree"
        ))
    ));

    // --- Value accessor (owned) ---
    assert_eq!(
        with_count_and_sum
            .clone()
            .into_provable_count_provable_sum_tree_value()
            .unwrap(),
        (u64::MAX, i64::MIN)
    );

    // is_provable_count_provable_sum_tree returns false for every
    // non-PCPS variant we test.
    assert!(!Element::empty_tree().is_provable_count_provable_sum_tree());
    assert!(!Element::empty_sum_tree().is_provable_count_provable_sum_tree());
    assert!(!Element::empty_provable_sum_tree().is_provable_count_provable_sum_tree());
    assert!(!Element::empty_provable_count_tree().is_provable_count_provable_sum_tree());
    assert!(!Element::empty_provable_count_sum_tree().is_provable_count_provable_sum_tree());

    // Negative-sum + positive-count combinations work the same.
    let neg = Element::new_provable_count_provable_sum_tree_with_flags_and_sum_and_count_value(
        None, 5, -42, None,
    );
    assert_eq!(
        neg.count_sum_value_or_default(),
        (5, -42),
        "non-trivial (count, sum) must round-trip via count_sum_value_or_default"
    );
}

#[test]
fn constructors_create_expected_reference_with_sum_item_variants() {
    let ref_path = ReferencePathType::AbsolutePathReference(vec![b"a".to_vec(), b"b".to_vec()]);

    assert_eq!(
        Element::new_reference_with_sum_item(ref_path.clone(), 42),
        Element::ReferenceWithSumItem(ref_path.clone(), None, 42, None)
    );
    assert_eq!(
        Element::new_reference_with_sum_item_with_flags(ref_path.clone(), 42, sample_flags()),
        Element::ReferenceWithSumItem(ref_path.clone(), None, 42, sample_flags())
    );
    assert_eq!(
        Element::new_reference_with_sum_item_with_hops(ref_path.clone(), Some(7), 42),
        Element::ReferenceWithSumItem(ref_path.clone(), Some(7), 42, None)
    );
    assert_eq!(
        Element::new_reference_with_sum_item_with_max_hops_and_flags(
            ref_path.clone(),
            Some(7),
            42,
            sample_flags()
        ),
        Element::ReferenceWithSumItem(ref_path, Some(7), 42, sample_flags())
    );
}

#[test]
fn reference_with_sum_item_helpers_pass_through_sum_and_reference_predicates() {
    let ref_path = ReferencePathType::SiblingReference(b"k".to_vec());
    let element = Element::new_reference_with_sum_item(ref_path.clone(), 42);

    // It is a reference, NOT an item — even though it carries a sum value.
    assert!(element.is_reference());
    assert!(element.is_reference_with_sum_item());
    assert!(!element.is_any_item());
    assert!(!element.is_basic_item());
    assert!(!element.has_basic_item());
    assert!(!element.is_sum_item());
    assert!(!element.is_item_with_sum_item());
    assert!(!element.is_any_tree());

    // Sum propagation: contributes its explicit value, independent of target.
    assert_eq!(element.sum_value_or_default(), 42);
    assert_eq!(element.big_sum_value_or_default(), 42);
    // Counts as a single element.
    assert_eq!(element.count_value_or_default(), 1);
    assert_eq!(element.count_sum_value_or_default(), (1, 42));

    // Negative sum is preserved.
    let neg = Element::new_reference_with_sum_item(ref_path.clone(), -100);
    assert_eq!(neg.sum_value_or_default(), -100);
    assert_eq!(neg.count_sum_value_or_default(), (1, -100));

    // `as_sum_item_value` extracts the sum even though this is not an item.
    assert_eq!(element.as_sum_item_value().unwrap(), 42);
    assert_eq!(element.clone().into_sum_item_value().unwrap(), 42);

    // Path round-trips through the reference accessor.
    assert_eq!(
        element.clone().into_reference_path_type().unwrap(),
        ref_path
    );
}

#[test]
fn non_counted_reference_with_sum_item_zeros_count_keeps_sum() {
    let inner = Element::new_reference_with_sum_item(
        ReferencePathType::AbsolutePathReference(vec![b"a".to_vec()]),
        50,
    );
    let nc = Element::new_non_counted(inner.clone()).expect("wrap ok");
    assert!(nc.is_non_counted());
    // Count is suppressed; sum still propagates.
    assert_eq!(nc.count_value_or_default(), 0);
    assert_eq!(nc.sum_value_or_default(), 50);
    assert_eq!(nc.count_sum_value_or_default(), (0, 50));
    // The reference predicate looks through the wrapper.
    assert!(nc.is_reference());
    assert!(nc.is_reference_with_sum_item());
    // Underlying returns the inner.
    assert_eq!(nc.underlying(), &inner);
}

#[test]
fn not_summed_rejects_reference_with_sum_item() {
    // NotSummed accepts only sum-tree variants; a reference-with-sum-item is
    // not a tree.
    let element = Element::new_reference_with_sum_item(
        ReferencePathType::SiblingReference(b"k".to_vec()),
        10,
    );
    assert!(Element::new_not_summed(element).is_err());
}

#[test]
fn convert_if_reference_to_absolute_reference_preserves_sum_value() {
    let path = [b"root".as_ref(), b"branch".as_ref()];
    let key = Some(b"leaf".as_ref());

    // Cousin reference with explicit sum gets converted to absolute, sum is
    // preserved.
    let cousin = Element::new_reference_with_sum_item_with_max_hops_and_flags(
        ReferencePathType::CousinReference(b"other".to_vec()),
        Some(3),
        77,
        Some(vec![7]),
    );
    let converted = cousin
        .convert_if_reference_to_absolute_reference(&path, key)
        .unwrap();
    assert_eq!(
        converted,
        Element::ReferenceWithSumItem(
            ReferencePathType::AbsolutePathReference(vec![
                b"root".to_vec(),
                b"other".to_vec(),
                b"leaf".to_vec(),
            ]),
            Some(3),
            77,
            Some(vec![7]),
        )
    );

    // Already-absolute variant is returned unchanged.
    let absolute = Element::new_reference_with_sum_item(
        ReferencePathType::AbsolutePathReference(vec![b"a".to_vec(), b"b".to_vec()]),
        15,
    );
    assert_eq!(
        absolute
            .clone()
            .convert_if_reference_to_absolute_reference(&path, key)
            .unwrap(),
        absolute
    );
}

#[test]
fn into_stripped_of_backward_references_matches_borrowed() {
    use grovedb_element::{BackwardReference, BackwardReferences, BidirectionalReference};

    let backref = BackwardReference {
        inverted_reference: ReferencePathType::SiblingReference(b"ref1".to_vec()),
        cascade_on_update: true,
    };
    let populated = BackwardReferences::from(vec![backref.clone()]);
    let flags = Some(vec![4, 5]);
    let cases = [
        Element::Item(b"plain".to_vec(), flags.clone()),
        Element::Tree(Some(b"r".to_vec()), flags.clone()),
        Element::new_non_counted(Element::Item(b"nc".to_vec(), flags.clone())).unwrap(),
        Element::ItemWithBackwardsReferences(b"v".to_vec(), populated.clone(), flags.clone()),
        Element::SumItemWithBackwardsReferences(-9, populated.clone(), flags.clone()),
        Element::ItemWithSumItemWithBackwardsReferences(
            b"vs".to_vec(),
            12,
            populated,
            flags.clone(),
        ),
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::SiblingReference(b"t".to_vec()),
                cascade_on_update: true,
                max_hop: Some(4),
                backward_references: vec![backref],
            },
            flags,
        ),
    ];

    for el in cases {
        let expected = el.stripped_of_backward_references();
        let actual = el.into_stripped_of_backward_references();
        assert_eq!(actual, expected);
        if let Some(refs) = actual.backward_references() {
            assert!(refs.is_empty());
        }
    }
}

#[test]
fn convert_if_reference_to_absolute_reference_preserves_bidi_fields_and_non_counted() {
    use grovedb_element::{BackwardReference, BidirectionalReference};

    let path = [b"root".as_ref(), b"branch".as_ref()];
    let key = Some(b"leaf".as_ref());
    let backref = BackwardReference {
        inverted_reference: ReferencePathType::SiblingReference(b"k".to_vec()),
        cascade_on_update: false,
    };
    let bidi = Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: ReferencePathType::SiblingReference(b"target".to_vec()),
            cascade_on_update: true,
            max_hop: Some(5),
            backward_references: vec![backref.clone()],
        },
        Some(vec![9, 8]),
    );
    let converted = bidi
        .convert_if_reference_to_absolute_reference(&path, key)
        .unwrap();
    assert_eq!(
        converted,
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::AbsolutePathReference(vec![
                    b"root".to_vec(),
                    b"branch".to_vec(),
                    b"target".to_vec(),
                ]),
                cascade_on_update: true,
                max_hop: Some(5),
                backward_references: vec![backref],
            },
            Some(vec![9, 8]),
        )
    );

    let nc_ref = Element::new_non_counted(Element::new_reference_with_max_hops_and_flags(
        ReferencePathType::SiblingReference(b"sib".to_vec()),
        Some(2),
        Some(vec![3]),
    ))
    .unwrap();
    let nc_converted = nc_ref
        .convert_if_reference_to_absolute_reference(&path, key)
        .unwrap();
    assert_eq!(
        nc_converted,
        Element::new_non_counted(Element::new_reference_with_max_hops_and_flags(
            ReferencePathType::AbsolutePathReference(vec![
                b"root".to_vec(),
                b"branch".to_vec(),
                b"sib".to_vec(),
            ]),
            Some(2),
            Some(vec![3]),
        ))
        .unwrap()
    );
}

#[test]
fn flag_accessors_handle_reference_with_sum_item() {
    let mut element = Element::new_reference_with_sum_item_with_flags(
        ReferencePathType::AbsolutePathReference(vec![b"k".to_vec()]),
        99,
        Some(vec![1, 2]),
    );

    assert_eq!(element.get_flags(), &Some(vec![1, 2]));

    {
        let flags_mut = element.get_flags_mut();
        *flags_mut = Some(vec![9, 9]);
    }
    assert_eq!(element.get_flags(), &Some(vec![9, 9]));

    element.set_flags(None);
    assert_eq!(element.get_flags(), &None);

    let owned = element.clone().get_flags_owned();
    assert_eq!(owned, None);
}

/// Drive the `ProvableCountProvableSumTree` arms in `get_flags`,
/// `get_flags_owned`, `get_flags_mut`, and `set_flags` (lines 543,
/// 571, 599 in `grovedb-element/src/element/helpers.rs`). The
/// flag-accessor match arms use OR-patterns over every Element
/// variant; the PCPS arm in each only lights up when called against
/// a PCPS element. Mirror of
/// `flag_accessors_handle_reference_with_sum_item` for the
/// dual-axis variant.
#[test]
fn flag_accessors_handle_provable_count_provable_sum_tree() {
    let mut element =
        Element::new_provable_count_provable_sum_tree_with_flags_and_sum_and_count_value(
            Some(vec![21]),
            7,
            -42,
            Some(vec![1, 2]),
        );

    // Borrowed accessor — covers the PCPS arm in `get_flags`.
    assert_eq!(element.get_flags(), &Some(vec![1, 2]));

    // Mutable accessor — covers the PCPS arm in `get_flags_mut`
    // (line 571 in helpers.rs).
    {
        let flags_mut = element.get_flags_mut();
        *flags_mut = Some(vec![9, 9]);
    }
    assert_eq!(element.get_flags(), &Some(vec![9, 9]));

    // Setter — covers the PCPS arm in `set_flags` (line 599).
    element.set_flags(None);
    assert_eq!(element.get_flags(), &None);

    // Owned accessor — covers the PCPS arm in `get_flags_owned`
    // (line 543).
    let owned = element.clone().get_flags_owned();
    assert_eq!(owned, None);

    // Round-trip with non-empty flags so the owned accessor returns
    // a `Some(_)` and the test pins both the present-flags and
    // absent-flags paths.
    let with_flags =
        Element::new_provable_count_provable_sum_tree_with_flags_and_sum_and_count_value(
            None,
            3,
            17,
            Some(vec![4, 5]),
        );
    assert_eq!(with_flags.get_flags_owned(), Some(vec![4, 5]));
}

#[test]
fn reference_with_sum_item_round_trips_through_bincode() {
    let grove_version = GroveVersion::latest();
    let original = Element::new_reference_with_sum_item_with_max_hops_and_flags(
        ReferencePathType::AbsolutePathReference(vec![b"a".to_vec(), b"bb".to_vec()]),
        Some(5),
        -42,
        Some(vec![1, 2, 3]),
    );
    let bytes = original.serialize(grove_version).expect("serialize ok");
    // Discriminant byte is pinned to 18.
    assert_eq!(bytes[0], 18, "first byte must be discriminant 18");
    let back = Element::deserialize(&bytes, grove_version).expect("deserialize ok");
    assert_eq!(back, original);

    // Round trip through the NonCounted wrapper.
    let wrapped = Element::new_non_counted(original).expect("wrap ok");
    let wrapped_bytes = wrapped.serialize(grove_version).expect("serialize ok");
    // First byte is the wrapper byte (15), second is the inner discriminant (18).
    assert_eq!(wrapped_bytes[0], 15);
    assert_eq!(wrapped_bytes[1], 18);
    let back = Element::deserialize(&wrapped_bytes, grove_version).expect("deserialize ok");
    assert_eq!(back, wrapped);
}

/// Every `ProvableCountProvableBigSumTree` constructor and helper: what the
/// constructors build, what the tree contributes to each kind of parent, how
/// the wrappers change that, and its serialized form.
#[test]
fn provable_count_provable_big_sum_tree_constructors_and_helpers() {
    let grove_version = GroveVersion::latest();
    let past_i64 = i128::from(i64::MAX) * 3;

    assert_eq!(
        Element::empty_provable_count_provable_big_sum_tree(),
        Element::ProvableCountProvableBigSumTree(None, 0, 0, None)
    );
    assert_eq!(
        Element::empty_provable_count_provable_big_sum_tree_with_flags(sample_flags()),
        Element::ProvableCountProvableBigSumTree(None, 0, 0, sample_flags())
    );
    assert_eq!(
        Element::new_provable_count_provable_big_sum_tree(Some(vec![29])),
        Element::ProvableCountProvableBigSumTree(Some(vec![29]), 0, 0, None)
    );
    assert_eq!(
        Element::new_provable_count_provable_big_sum_tree_with_flags(
            Some(vec![29]),
            sample_flags()
        ),
        Element::ProvableCountProvableBigSumTree(Some(vec![29]), 0, 0, sample_flags())
    );
    let tree = Element::new_provable_count_provable_big_sum_tree_with_flags_and_sum_and_count_value(
        Some(vec![29]),
        7,
        past_i64,
        sample_flags(),
    );
    assert_eq!(
        tree,
        Element::ProvableCountProvableBigSumTree(Some(vec![29]), 7, past_i64, sample_flags())
    );

    assert!(tree.is_provable_count_provable_big_sum_tree());
    assert!(!tree.is_provable_count_provable_sum_tree());
    assert!(!tree.is_big_sum_tree());
    assert!(tree.is_any_tree());
    assert!(tree.is_non_empty_tree());
    assert!(tree.is_non_empty_merk_tree());
    assert!(!Element::empty_provable_count_provable_big_sum_tree().is_non_empty_tree());
    assert_eq!(tree.get_flags(), &sample_flags());
    assert_eq!(
        tree.as_provable_count_provable_big_sum_tree_value()
            .expect("the tree's count and sum"),
        (7, past_i64)
    );
    assert_eq!(
        tree.clone()
            .into_provable_count_provable_big_sum_tree_value()
            .expect("the tree's count and sum"),
        (7, past_i64)
    );
    let item = Element::new_item(vec![1]);
    assert!(matches!(
        item.as_provable_count_provable_big_sum_tree_value(),
        Err(ElementError::WrongElementType(_))
    ));
    assert!(matches!(
        item.into_provable_count_provable_big_sum_tree_value(),
        Err(ElementError::WrongElementType(_))
    ));

    // What the tree contributes: its count to a count, its sum to a 128-bit
    // sum, and no sum to an i64 sum, which cannot hold it.
    assert_eq!(tree.count_value_or_default(), 7);
    assert_eq!(tree.big_sum_value_or_default(), past_i64);
    assert_eq!(tree.count_big_sum_value_or_default(), (7, past_i64));
    assert_eq!(tree.sum_value_or_default(), 0);
    assert_eq!(tree.count_sum_value_or_default(), (7, 0));

    // What other elements contribute to a tree of this type.
    assert_eq!(
        Element::new_sum_item(i64::MIN).count_big_sum_value_or_default(),
        (1, i128::from(i64::MIN))
    );
    assert_eq!(
        Element::new_item(vec![1]).count_big_sum_value_or_default(),
        (1, 0)
    );
    assert_eq!(
        Element::new_count_sum_tree_with_flags_and_sum_and_count_value(None, 4, -9, None)
            .count_big_sum_value_or_default(),
        (4, -9)
    );
    assert_eq!(
        Element::new_big_sum_tree_with_flags_and_sum_value(None, past_i64, None)
            .count_big_sum_value_or_default(),
        (1, past_i64)
    );

    // The wrappers hide what they name.
    let non_counted = Element::new_non_counted(tree.clone()).expect("a tree can be non counted");
    assert_eq!(non_counted.count_big_sum_value_or_default(), (0, past_i64));
    assert!(non_counted.is_provable_count_provable_big_sum_tree());
    let not_summed = Element::new_not_summed(tree.clone()).expect("a sum tree can be not summed");
    assert_eq!(not_summed.count_big_sum_value_or_default(), (7, 0));
    let not_counted_or_summed = Element::new_not_counted_or_summed(tree.clone())
        .expect("a sum tree can be not counted or summed");
    assert_eq!(
        not_counted_or_summed.count_big_sum_value_or_default(),
        (0, 0)
    );

    // Serialized form: discriminant 29, and each wrapper byte before it.
    let bytes = tree.serialize(grove_version).expect("serialize ok");
    assert_eq!(bytes[0], 29, "first byte must be discriminant 29");
    assert_eq!(
        Element::deserialize(&bytes, grove_version).expect("deserialize ok"),
        tree
    );
    for (wrapped, wrapper_byte) in [
        (non_counted, 15u8),
        (not_summed, 16),
        (not_counted_or_summed, 17),
    ] {
        let bytes = wrapped.serialize(grove_version).expect("serialize ok");
        assert_eq!(bytes[0], wrapper_byte);
        assert_eq!(bytes[1], 29);
        assert_eq!(
            Element::deserialize(&bytes, grove_version).expect("deserialize ok"),
            wrapped
        );
    }

    assert_eq!(
        format!(
            "{}",
            Element::ProvableCountProvableBigSumTree(None, 3, -5, None)
        ),
        "ProvableCountProvableBigSumTree(None, 3, -5)"
    );
}
