//! Integration tests for the backward-references flows: the `GROVE_V4`
//! insert/delete routers, the rule checks in
//! `bidirectional_references::handling`, and the query paths over the new
//! element family.

use crate::operations::delete::ClearOptions;
use crate::BackwardsReferences;
use crate::TransactionArg;
use grovedb_path::SubtreePath;
use grovedb_version::version::GroveVersion;

use crate::{
    bidirectional_references::BidirectionalReference,
    operations::{delete::DeleteOptions, get::QueryItemOrSumReturnType, insert::InsertOptions},
    query_result_type::{QueryResultElement, QueryResultType},
    reference_path::ReferencePathType,
    tests::{make_test_grovedb, TempGroveDb, TEST_LEAF},
    Element, Error, GroveDb, PathQuery, Query,
};

fn flag_on() -> Option<InsertOptions> {
    Some(InsertOptions {
        backwards_references: BackwardsReferences::Check,
        ..Default::default()
    })
}

fn sibling_bidi(key: &[u8], cascade: bool) -> Element {
    Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: ReferencePathType::SiblingReference(key.to_vec()),
            backward_references: Vec::new(),
            cascade_on_update: cascade,
            max_hop: None,
        },
        None,
    )
}

/// A test_leaf with one item-with-backwards-references under `value`.
fn db_with_bwr_item() -> TempGroveDb {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db
}

/// A bidirectional reference to an absolute position, for a referrer that
/// lives in a different subtree than its target.
fn absolute_bidi(path: Vec<Vec<u8>>, cascade: bool, max_hop: Option<u8>) -> Element {
    Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: ReferencePathType::AbsolutePathReference(path),
            backward_references: Vec::new(),
            cascade_on_update: cascade,
            max_hop,
        },
        None,
    )
}

/// A fresh `tree` at `[parent.., name]` holding `key => element`.
fn nested<'db>(
    db: &'db TempGroveDb,
    parent: &[&[u8]],
    name: &[u8],
    tree: Element,
    key: &[u8],
    element: Element,
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) {
    db.insert(parent, name, tree, None, transaction, grove_version)
        .unwrap()
        .unwrap();
    let mut child: Vec<&[u8]> = parent.to_vec();
    child.push(name);
    db.insert(
        child.as_slice(),
        key,
        element,
        None,
        transaction,
        grove_version,
    )
    .unwrap()
    .unwrap();
}

/// Empty the subtree at `path` through the one route that reads nothing and
/// is therefore trusted with a `DontCheck` claim it cannot check: a raw
/// `clear_subtree`. Registrations pointing at, or held by, the removed
/// element are deliberately left stale; that inconsistency is what the
/// regressions below reproduce.
fn raw_clear<'db>(
    db: &'db TempGroveDb,
    path: &[&[u8]],
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) {
    db.clear_subtree(
        path,
        Some(ClearOptions {
            check_for_subtrees: false,
            backwards_references: BackwardsReferences::DontCheck,
            ..Default::default()
        }),
        transaction,
        grove_version,
    )
    .unwrap();
}

#[test]
fn bidi_reference_must_target_backward_references_element() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"plain",
        Element::new_item(b"v".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"ref",
            sibling_bidi(b"plain", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

#[test]
fn bidi_reference_chain_allows_only_one_backward_reference() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    db.insert(
        &[TEST_LEAF],
        b"refc",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"refb",
        sibling_bidi(b"refc", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // A second bidirectional reference onto `refc` (which is itself a
    // bidirectional reference) exceeds the 1-backward-reference budget for
    // reference chain members.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"refx",
            sibling_bidi(b"refc", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

#[test]
fn item_supports_up_to_32_backward_references() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    for i in 0..32u8 {
        db.insert(
            &[TEST_LEAF],
            format!("ref{i:02}").as_bytes(),
            sibling_bidi(b"value", true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap_or_else(|e| panic!("reference {i} should fit: {e}"));
    }

    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"ref32",
            sibling_bidi(b"value", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

#[test]
fn bidi_reference_cannot_overwrite_item_with_backward_references() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"value2",
        Element::new_item_allowing_bidirectional_references(b"other".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Overwriting `value` (an item that may carry up to 32 backward
    // references) with a bidirectional reference (which carries at most 1)
    // is refused.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"value",
            sibling_bidi(b"value2", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

#[test]
fn overwriting_bidi_reference_retargets_backward_bookkeeping() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    db.insert(
        &[TEST_LEAF],
        b"value2",
        Element::new_item_allowing_bidirectional_references(b"second".to_vec()),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"refc",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Retarget refc from `value` to `value2`.
    db.insert(
        &[TEST_LEAF],
        b"refc",
        sibling_bidi(b"value2", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let ref_hash = |tx| {
        use grovedb_merk::element::get::ElementFetchFromStorageExtensions;
        Element::get_value_hash(
            &db.open_transactional_merk_at_path(
                SubtreePath::from(&[TEST_LEAF]),
                tx,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap(),
            b"refc",
            true,
            grove_version,
        )
        .unwrap()
        .unwrap()
        .unwrap()
    };

    // Updating the OLD target no longer touches refc...
    let before = ref_hash(&tx);
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"updated".to_vec()),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert_eq!(ref_hash(&tx), before);

    // ...while updating the NEW target propagates into refc.
    db.insert(
        &[TEST_LEAF],
        b"value2",
        Element::new_item_allowing_bidirectional_references(b"changed".to_vec()),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert_ne!(ref_hash(&tx), before);

    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    // The whole graph still verifies.
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn overwriting_bidi_reference_with_backward_references_item_keeps_consistency() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"refc",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Overwrite the reference itself with an item that supports backward
    // references: the old backward slot on `value` is released and hashes
    // stay consistent.
    db.insert(
        &[TEST_LEAF],
        b"refc",
        Element::new_item_allowing_bidirectional_references(b"now an item".to_vec()),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert_eq!(
        db.get(&[TEST_LEAF], b"refc", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"now an item".to_vec())
    );
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn cascade_requires_opt_in() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"stubborn",
        sibling_bidi(b"value", false),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Overwriting the target with a non-backward-references element would
    // cascade-delete `stubborn`, which did not opt in — the operation is
    // refused and nothing is committed.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"value",
            Element::new_item(b"plain now".to_vec()),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
    assert_eq!(
        db.get(&[TEST_LEAF], b"value", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec())
    );

    // Deleting the target is refused for the same reason.
    assert!(matches!(
        db.delete(
            &[TEST_LEAF],
            b"value",
            Some(DeleteOptions {
                backwards_references: BackwardsReferences::Check,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

#[test]
fn plain_references_work_under_the_flag() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    // A plain reference and a sum-carrying reference both insert through
    // the backward-references flow when the flag is set.
    db.insert(
        &[TEST_LEAF],
        b"plain_ref",
        Element::new_reference(ReferencePathType::SiblingReference(b"value".to_vec())),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"sum_ref",
        Element::new_reference_with_sum_item(
            ReferencePathType::SiblingReference(b"value".to_vec()),
            7,
        ),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert_eq!(
        db.get(&[TEST_LEAF], b"plain_ref", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec())
    );

    // References may not point at subtrees under the flag either.
    db.insert(
        &[TEST_LEAF],
        b"subtree",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"tree_ref",
            Element::new_reference(ReferencePathType::SiblingReference(b"subtree".to_vec())),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn empty_trees_insert_under_the_flag() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);

    db.insert(
        &[TEST_LEAF],
        b"tree",
        Element::empty_tree(),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"sum_tree",
        Element::empty_sum_tree(),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // A tree literal claiming a root key is rejected outside batches.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"claimed",
            Element::Tree(Some(b"root".to_vec()), None),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::InvalidCodeExecution(_))
    ));

    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn specialized_types_and_wrappers_work_with_automatic_maintenance() {
    let version = GroveVersion::latest();
    let db = make_test_grovedb(version);
    db.insert(
        &[TEST_LEAF],
        b"counts",
        Element::empty_count_tree(),
        None,
        None,
        version,
    )
    .unwrap()
    .unwrap();
    for (key, element) in [
        (b"mmr".as_slice(), Element::MmrTree(0, None)),
        (
            b"wrapped",
            Element::new_non_counted(Element::new_item(b"x".to_vec())).unwrap(),
        ),
    ] {
        db.insert(
            &[TEST_LEAF, b"counts"],
            key,
            element.clone(),
            None,
            None,
            version,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            db.get_raw(
                SubtreePath::from(&[TEST_LEAF, b"counts"]),
                key,
                None,
                version
            )
            .unwrap()
            .unwrap(),
            element
        );
    }
    assert!(db
        .verify_grovedb(None, true, true, version)
        .unwrap()
        .is_empty());
}

#[test]
fn override_checks_apply_under_the_flag() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"value",
            Element::new_item_allowing_bidirectional_references(b"nope".to_vec()),
            Some(InsertOptions {
                backwards_references: BackwardsReferences::Check,
                validate_insertion_does_not_override: true,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::OverrideNotAllowed(_))
    ));

    db.insert(
        &[TEST_LEAF],
        b"subtree",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    // Default options refuse overriding a tree; the flag routes through the
    // backward-references flow which applies the same check.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"subtree",
            Element::new_item_allowing_bidirectional_references(b"nope".to_vec()),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::OverrideNotAllowed(_))
    ));
}

#[test]
fn delete_with_flag_handles_trees() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);

    // Empty tree: plain removal.
    db.insert(
        &[TEST_LEAF],
        b"empty",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.delete(
        &[TEST_LEAF],
        b"empty",
        Some(DeleteOptions {
            backwards_references: BackwardsReferences::Check,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Non-empty tree without permission: refused (or silently skipped when
    // the options say not to error).
    db.insert(
        &[TEST_LEAF],
        b"full",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"full"],
        b"k",
        Element::new_item(b"v".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        db.delete(
            &[TEST_LEAF],
            b"full",
            Some(DeleteOptions {
                backwards_references: BackwardsReferences::Check,
                allow_deleting_non_empty_trees: false,
                deleting_non_empty_trees_returns_error: true,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::DeletingNonEmptyTree(_))
    ));
    db.delete(
        &[TEST_LEAF],
        b"full",
        Some(DeleteOptions {
            backwards_references: BackwardsReferences::Check,
            allow_deleting_non_empty_trees: false,
            deleting_non_empty_trees_returns_error: false,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap()
    .expect("refusal without error flag is not an error");
    assert!(db
        .get(&[TEST_LEAF], b"full", None, grove_version)
        .unwrap()
        .is_ok());

    // Specialized data trees contain no reference participants and delete normally.
    db.insert(
        &[TEST_LEAF],
        b"mmr",
        Element::MmrTree(0, None),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.delete(&[TEST_LEAF], b"mmr", None, None, grove_version)
        .unwrap()
        .unwrap();
    assert!(db
        .get_raw(SubtreePath::from(&[TEST_LEAF]), b"mmr", None, grove_version)
        .unwrap()
        .is_err());
}

#[test]
fn queries_resolve_backward_references_elements() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"value".to_vec());
    query.insert_key(b"ref".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);

    // Raw item values: the item directly and through the reference.
    let (values, _) = db
        .query_item_value(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(values, vec![b"hello".to_vec(), b"hello".to_vec()]);

    // Item-or-sum view.
    let (values, _) = db
        .query_item_value_or_sum(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert!(matches!(
        values.as_slice(),
        [
            QueryItemOrSumReturnType::ItemData(a),
            QueryItemOrSumReturnType::ItemData(b)
        ] if a == b"hello" && b == b"hello"
    ));

    // Element view: the reference resolves to the underlying item element.
    let (elements, _) = db
        .query(
            &path_query,
            true,
            true,
            true,
            QueryResultType::QueryElementResultType,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    let elements: Vec<_> = elements
        .into_iterator()
        .map(|r| match r {
            QueryResultElement::ElementResultItem(e) => e,
            other => panic!("unexpected result shape: {other:?}"),
        })
        .collect();
    assert_eq!(
        elements,
        vec![
            Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
            Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
        ]
    );
}

#[test]
fn sum_queries_resolve_backward_references_sum_items() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"sums",
        Element::empty_sum_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"s",
        Element::new_sum_item_allowing_bidirectional_references(5),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"rs",
        sibling_bidi(b"s", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"s".to_vec());
    query.insert_key(b"rs".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"sums".to_vec()], query);

    let (sums, _) = db
        .query_sums(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(sums, vec![5, 5]);

    let (values, _) = db
        .query_item_value_or_sum(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert!(matches!(
        values.as_slice(),
        [
            QueryItemOrSumReturnType::SumValue(a),
            QueryItemOrSumReturnType::SumValue(b)
        ] if *a == 5 && *b == 5
    ));

    // The aggregate-sum surface honors per-edge budgets like every other
    // read: a one-hop edge with a direct sum-item terminal resolves…
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"one_hop",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::SiblingReference(b"s2".to_vec()),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: Some(1),
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect_err("dangling target rejected — insert s2 first");
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"s2",
        Element::new_sum_item_allowing_bidirectional_references(7),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"one_hop",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::SiblingReference(b"s2".to_vec()),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: Some(1),
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let mut query = Query::new();
    query.insert_key(b"one_hop".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"sums".to_vec()], query);
    let (sums, _) = db
        .query_sums(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(sums, vec![7], "a direct terminal is within a 1-hop budget");

    // …while a one-hop edge whose chain needs two hops is rejected at the
    // WRITE now (dead edges never persist)…
    let capped_at_chain = Element::BidirectionalReference(
        BidirectionalReference {
            forward_reference_path: ReferencePathType::SiblingReference(b"rs".to_vec()),
            backward_references: Vec::new(),
            cascade_on_update: true,
            max_hop: Some(1),
        },
        None,
    );
    assert!(matches!(
        db.insert(
            &[TEST_LEAF, b"sums"],
            b"capped",
            capped_at_chain,
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));

    // …and an edge that falls out of budget AFTER insertion (its target
    // evolved into a reference behind a raw clear, the trusted route that
    // reads nothing) hits the budget on the read.
    nested(
        &db,
        &[TEST_LEAF, b"sums"],
        b"s3s",
        Element::empty_sum_tree(),
        b"s3",
        Element::new_sum_item_allowing_bidirectional_references(9),
        None,
        grove_version,
    );
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"capped",
        absolute_bidi(
            vec![
                TEST_LEAF.to_vec(),
                b"sums".to_vec(),
                b"s3s".to_vec(),
                b"s3".to_vec(),
            ],
            true,
            Some(1),
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    raw_clear(&db, &[TEST_LEAF, b"sums", b"s3s"], None, grove_version);
    db.insert(
        &[TEST_LEAF, b"sums", b"s3s"],
        b"s3",
        Element::new_reference_with_sum_item(
            ReferencePathType::AbsolutePathReference(vec![
                TEST_LEAF.to_vec(),
                b"sums".to_vec(),
                b"s".to_vec(),
            ]),
            0,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let mut query = Query::new();
    query.insert_key(b"capped".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"sums".to_vec()], query);
    assert!(matches!(
        db.query_sums(&path_query, true, true, true, None, grove_version)
            .unwrap(),
        Err(Error::ReferenceLimit)
    ));
}

#[test]
fn retargeting_onto_a_chained_reference_propagates_the_end_hash() {
    // Regression for the overwrite branch of
    // `process_bidirectional_reference_insertion`: when the NEW target is
    // itself a bidirectional reference (a chain), the hash pushed to the
    // overwritten reference's own backward references must be the resolved
    // END-of-chain value hash, not the intermediate node's combined hash.
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    let tx = db.start_transaction();

    for (key, value) in [(b"v1".as_ref(), b"one".as_ref()), (b"v2", b"two")] {
        db.insert(
            &[TEST_LEAF],
            key,
            Element::new_item_allowing_bidirectional_references(value.to_vec()),
            None,
            Some(&tx),
            grove_version,
        )
        .unwrap()
        .unwrap();
    }
    // An intermediate reference onto v2, a target reference onto v1, and an
    // origin chained onto the target reference.
    db.insert(
        &[TEST_LEAF],
        b"mid",
        sibling_bidi(b"v2", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"target_ref",
        sibling_bidi(b"v1", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"origin",
        sibling_bidi(b"target_ref", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Retarget `target_ref` onto `mid` — a CHAINED target (mid -> v2).
    // `origin`'s stored hash must be refreshed with v2's value hash.
    db.insert(
        &[TEST_LEAF],
        b"target_ref",
        sibling_bidi(b"mid", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert_eq!(
        db.get(&[TEST_LEAF], b"origin", Some(&tx), grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"two".to_vec())
    );
    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn retargeting_into_a_cycle_is_rejected() {
    // Regression for a reproduced hang: with `A -> terminal` and `C -> A`,
    // retargeting `A -> C` used to validate against the pre-write graph
    // (following C resolved through the OLD A) and then loop forever in
    // backward propagation. The chain is now followed from the position
    // being written, so the prospective cycle is rejected before mutation.
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    db.insert(
        &[TEST_LEAF],
        b"a",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"c",
        sibling_bidi(b"a", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"a",
            sibling_bidi(b"c", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::CyclicReference)
    ));

    // Nothing was mutated: `a` still resolves through its original target
    // and the graph verifies.
    assert_eq!(
        db.get(&[TEST_LEAF], b"a", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec())
    );
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn reinserting_an_identical_edge_is_a_no_op() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    // A second reference chained onto `ref` occupies its single backward
    // slot — an identical reinsertion of `chained` must still succeed.
    db.insert(
        &[TEST_LEAF],
        b"chained",
        sibling_bidi(b"ref", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let root_before = db.root_hash(None, grove_version).unwrap().unwrap();

    for key in [b"ref".as_ref(), b"chained"] {
        db.insert(
            &[TEST_LEAF],
            key,
            sibling_bidi(if key == b"ref" { b"value" } else { b"ref" }, true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap_or_else(|e| panic!("identical reinsertion of {key:?} must be a no-op: {e}"));
    }

    assert_eq!(
        db.root_hash(None, grove_version).unwrap().unwrap(),
        root_before,
        "identical reinsertions must not move the root hash"
    );
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn propagation_skips_and_cleans_origins_removed_without_bookkeeping() {
    // An origin removed through a path that performs no backward-references
    // bookkeeping (here: a raw `clear_subtree` declared `DontCheck`,
    // the trusted claim that reads nothing) leaves a dangling slot on its
    // target. Later flagged updates must not fail on it: the slot is
    // skipped and lazily cleaned.
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    db.insert(
        &[TEST_LEAF],
        b"origins",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"origins"],
        b"origin",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::AbsolutePathReference(vec![
                    TEST_LEAF.to_vec(),
                    b"value".to_vec(),
                ]),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: None,
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Raw-clear the origin's subtree: no backward-references bookkeeping runs.
    db.clear_subtree(
        &[TEST_LEAF, b"origins"],
        Some(ClearOptions {
            backwards_references: BackwardsReferences::DontCheck,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap();

    // A flagged update of the target now encounters the dangling slot —
    // it must succeed, and afterwards the slot is free again.
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"updated".to_vec()),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .expect("dangling backward reference must be skipped, not fatal");

    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

#[test]
fn delete_with_flag_rejects_rows_of_indexed_primaries() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"pcit",
        Element::empty_provable_count_indexed_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // The guard fires on the CONTAINING Merk's type, before any key lookup.
    assert!(matches!(
        db.delete(
            &[TEST_LEAF, b"pcit"],
            b"row",
            Some(DeleteOptions {
                backwards_references: BackwardsReferences::Check,
                ..Default::default()
            }),
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::NotSupported(_))
    ));
}

/// The design invariant of on-element referrer lists: registering a new
/// referrer rewrites only the TARGET's stored bytes (its referrer list).
/// No value hash moves: the target's is taken over its bytes with the list
/// emptied, and referrers that already point at it commit to that same
/// hash.
#[test]
fn registering_a_referrer_leaves_existing_referrer_nodes_untouched() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();

    let node_hash = |tx, key: &[u8]| {
        Element::get_value_hash(
            &db.open_transactional_merk_at_path(
                SubtreePath::from(&[TEST_LEAF]),
                tx,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap(),
            key,
            true,
            grove_version,
        )
        .unwrap()
        .unwrap()
        .unwrap()
    };

    db.insert(
        &[TEST_LEAF],
        b"ra",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let ra_before = node_hash(&tx, b"ra");
    let target_before = node_hash(&tx, b"value");

    db.insert(
        &[TEST_LEAF],
        b"rb",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // The target's value hash is untouched (its referrer list is outside
    // the hash)...
    assert_eq!(node_hash(&tx, b"value"), target_before);
    // ...and so is the first referrer's.
    assert_eq!(node_hash(&tx, b"ra"), ra_before);

    // The referrer list lives on the element at the merk level (both
    // registrations present)...
    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let full = Element::get(&merk, b"value", true, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(full.backward_references().unwrap().len(), 2);
    drop(merk);

    // ...but is stripped from public reads.
    let public = db
        .get(&[TEST_LEAF], b"value", Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(public.backward_references().unwrap().len(), 0);

    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// A referrer list is kept in a canonical order, so the bytes stored on a
/// target depend on which referrers exist and not on the order they
/// registered in.
#[test]
fn referrer_lists_do_not_depend_on_registration_order() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let stored_target = |order: [&[u8]; 3]| {
        let db = db_with_bwr_item();
        for referrer in order {
            db.insert(
                &[TEST_LEAF],
                referrer,
                sibling_bidi(b"value", true),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        }
        let tx = db.start_transaction();
        let merk = db
            .open_transactional_merk_at_path(
                SubtreePath::from(&[TEST_LEAF]),
                &tx,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        Element::get(&merk, b"value", true, grove_version)
            .unwrap()
            .unwrap()
    };

    let ascending = stored_target([b"ra", b"rb", b"rc"]);
    let entries = ascending.backward_references().unwrap();
    assert_eq!(entries.len(), 3);
    assert!(grovedb_element::backward_references_are_canonical(entries));
    for order in [[b"rc".as_slice(), b"rb", b"ra"], [b"rb", b"rc", b"ra"]] {
        assert_eq!(
            stored_target(order).serialize(grove_version).unwrap(),
            ascending.serialize(grove_version).unwrap(),
            "registered in order {order:?}"
        );
    }
}

/// Proofs over backward-references items use the ordinary `KV` node: the
/// payload is the STRIPPED element, whose hash is the node's value hash,
/// and the referrer list is in no hash. The verifier recomputes the hash
/// from the payload, so tampering with it breaks the root-hash chain.
#[test]
fn proofs_carry_the_stripped_payload_in_an_ordinary_node() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    // A registered referrer, so the stored bytes differ from the proved ones.
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"value".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);

    let proof = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .unwrap();

    // Honest proof: verifies against the live root hash and yields the
    // stripped element (no referrer list crosses the proof boundary).
    let (hash, result_set) = GroveDb::verify_query(&proof, &path_query, grove_version).unwrap();
    assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
    assert_eq!(
        result_set,
        vec![(
            vec![TEST_LEAF.to_vec()],
            b"value".to_vec(),
            Some(Element::new_item_allowing_bidirectional_references(
                b"hello".to_vec()
            ))
        )]
    );

    // The proved bytes are the element with its referrer list emptied,
    // carried by a plain `KV` node.
    let stripped = Element::new_item_allowing_bidirectional_references(b"hello".to_vec())
        .serialize(grove_version)
        .unwrap();
    let mut proved = None;
    tamper_backward_references_node(&proof, &path_query, |value| proved = Some(value.clone()))
        .expect("proof must carry the item in a KV node");
    assert_eq!(proved, Some(stripped));

    // Tampering with the stripped payload bytes breaks verification.
    let tampered = tamper_backward_references_node(&proof, &path_query, |value| {
        let last = value.len() - 1;
        value[last] ^= 1;
    })
    .expect("proof must carry the item in a KV node");
    assert!(
        GroveDb::verify_query(&tampered, &path_query, grove_version).is_err(),
        "flipped payload byte must be rejected"
    );

    // So does presenting the STORED bytes, referrer list included: the
    // value hash is taken over the stripped bytes only.
    let stored = {
        use grovedb_merk::element::get::ElementFetchFromStorageExtensions;
        let tx = db.start_transaction();
        let merk = db
            .open_transactional_merk_at_path(
                SubtreePath::from(&[TEST_LEAF]),
                &tx,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        Element::get(&merk, b"value", true, grove_version)
            .unwrap()
            .unwrap()
    };
    assert_eq!(stored.backward_references().unwrap().len(), 1);
    let stored_bytes = stored.serialize(grove_version).unwrap();
    let tampered = tamper_backward_references_node(&proof, &path_query, |value| {
        *value = stored_bytes.clone();
    })
    .expect("proof must carry the item in a KV node");
    assert!(
        GroveDb::verify_query(&tampered, &path_query, grove_version).is_err(),
        "the stored bytes do not hash to the value hash"
    );
}

/// Decode the GroveDB proof envelope, walk to the leaf merk proof, apply
/// `mutate` to the value of the first `KV` node that carries a
/// backward-references item, and re-encode. `None` if the leaf proof holds
/// no such node.
fn tamper_backward_references_node(
    proof: &[u8],
    path_query: &PathQuery,
    mut mutate: impl FnMut(&mut Vec<u8>),
) -> Option<Vec<u8>> {
    use bincode::config;
    use grovedb_merk::proofs::{encoding::encode_into, Decoder, Node, Op};

    use crate::operations::proof::{GroveDBProof, GroveDBProofV1, LayerProof, ProofBytes};

    let cfg = config::standard()
        .with_big_endian()
        .with_limit::<{ 256 * 1024 * 1024 }>();
    let (mut decoded, _): (GroveDBProof, _) = bincode::decode_from_slice(proof, cfg).ok()?;

    let GroveDBProof::V1(GroveDBProofV1 { root_layer }) = &mut decoded else {
        return None;
    };
    let mut layer: &mut LayerProof = root_layer;
    for key in &path_query.path {
        layer = layer.lower_layers.get_mut(key)?;
    }
    let ProofBytes::Merk(leaf_bytes) = &mut layer.merk_proof else {
        return None;
    };

    let mut ops: Vec<Op> = Vec::new();
    for op in Decoder::new(leaf_bytes) {
        ops.push(op.ok()?);
    }

    let mut tampered = false;
    for op in ops.iter_mut() {
        match op {
            Op::Push(Node::KV(_, value)) | Op::PushInverted(Node::KV(_, value))
                if is_backward_references_item_bytes(value) =>
            {
                mutate(value);
                tampered = true;
                break;
            }
            _ => {}
        }
    }
    if !tampered {
        return None;
    }

    let mut new_leaf = Vec::new();
    encode_into(ops.iter(), &mut new_leaf);
    *leaf_bytes = new_leaf;

    bincode::encode_to_vec(
        decoded,
        config::standard().with_big_endian().with_no_limit(),
    )
    .ok()
}

fn is_backward_references_item_bytes(value: &[u8]) -> bool {
    grovedb_element::ElementType::from_serialized_value(value)
        .map(|element_type| element_type.is_backward_references_item())
        .unwrap_or(false)
}

/// Proving a bidirectional reference through the main V1 subquery loop:
/// the emitted `KVRefValueHash` node must carry the reference's
/// combined-hash override and the STRIPPED dereferenced target, in both
/// query directions.
#[test]
fn proofs_dereference_bidirectional_references_in_both_directions() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    for left_to_right in [true, false] {
        let mut query = Query::new_with_direction(left_to_right);
        query.insert_key(b"value".to_vec());
        query.insert_key(b"ref".to_vec());
        let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);

        let proof = db
            .prove_query(&path_query, None, grove_version)
            .unwrap()
            .unwrap();
        let (hash, result_set) = GroveDb::verify_query(&proof, &path_query, grove_version).unwrap();
        assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
        let expected = Some(Element::new_item_allowing_bidirectional_references(
            b"hello".to_vec(),
        ));
        assert_eq!(result_set.len(), 2);
        for (_, _, element) in result_set {
            assert_eq!(element, expected, "left_to_right: {left_to_right}");
        }
    }
}

/// Bidirectional references living inside aggregate parents resolve
/// through the aggregate-carrying `KVRefValueHash{Sum,Count}` proof nodes
/// with the combined-hash override as the carried self-hash.
#[test]
fn proofs_dereference_bidirectional_references_in_aggregate_parents() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);

    // Plain aggregate parents hold the backward-references TARGET locally;
    // Provable* parents reject the item family, so their bidirectional
    // references point at a target outside the tree.
    db.insert(
        &[TEST_LEAF],
        b"ext",
        Element::new_item_allowing_bidirectional_references(b"external".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let external =
        ReferencePathType::AbsolutePathReference(vec![TEST_LEAF.to_vec(), b"ext".to_vec()]);
    for (tree_key, tree, target, forward) in [
        (
            b"sums".as_slice(),
            Element::new_sum_tree(None),
            Some(Element::new_sum_item_allowing_bidirectional_references(41)),
            None,
        ),
        (
            b"counts".as_slice(),
            Element::new_count_tree(None),
            Some(Element::new_item_allowing_bidirectional_references(
                b"counted".to_vec(),
            )),
            None,
        ),
        (
            b"psums",
            Element::new_provable_sum_tree(None),
            None,
            Some(external.clone()),
        ),
        (
            b"pcounts",
            Element::new_provable_count_tree(None),
            None,
            Some(external.clone()),
        ),
        (
            b"pcps",
            Element::new_provable_count_provable_sum_tree(None),
            None,
            Some(external.clone()),
        ),
    ] {
        db.insert(&[TEST_LEAF], tree_key, tree, None, None, grove_version)
            .unwrap()
            .unwrap();
        let (reference, expected) = match (target, forward) {
            (Some(target), None) => {
                db.insert(
                    &[TEST_LEAF, tree_key],
                    b"target",
                    target.clone(),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .unwrap();
                (sibling_bidi(b"target", true), target)
            }
            (None, Some(forward)) => {
                let Element::BidirectionalReference(mut reference, _) = sibling_bidi(b"x", true)
                else {
                    unreachable!()
                };
                reference.forward_reference_path = forward;
                (
                    Element::BidirectionalReference(reference, None),
                    Element::new_item_allowing_bidirectional_references(b"external".to_vec()),
                )
            }
            _ => unreachable!(),
        };
        db.insert(
            &[TEST_LEAF, tree_key],
            b"zref",
            reference,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();

        let mut query = Query::new();
        query.insert_key(b"zref".to_vec());
        let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), tree_key.to_vec()], query);
        let proof = db
            .prove_query(&path_query, None, grove_version)
            .unwrap()
            .unwrap();
        let (hash, result_set) = GroveDb::verify_query(&proof, &path_query, grove_version).unwrap();
        assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
        assert_eq!(
            result_set,
            vec![(
                vec![TEST_LEAF.to_vec(), tree_key.to_vec()],
                b"zref".to_vec(),
                Some(expected)
            )],
            "tree: {}",
            String::from_utf8_lossy(tree_key)
        );
    }
}

/// Pre-V4 versions can neither store nor prove the family: inserts under
/// `GROVE_V1` are refused, and the V0 prover refuses to serve a tree that
/// contains it (the V0 wire format is frozen).
#[test]
fn pre_v4_versions_reject_the_family_end_to_end() {
    use grovedb_version::version::v1::GROVE_V1;

    let latest = GroveVersion::latest();
    let db = db_with_bwr_item();

    let v1 = &GROVE_V1;
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"old",
            Element::new_item_allowing_bidirectional_references(b"x".to_vec()),
            None,
            None,
            v1,
        )
        .unwrap(),
        Err(Error::NotSupported(_))
    ));

    let mut query = Query::new();
    query.insert_key(b"value".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    assert!(matches!(
        db.prove_query(&path_query, None, v1).unwrap(),
        Err(Error::NotSupported(_))
    ));

    // Sanity: the same db serves the same query under the latest version.
    db.prove_query(&path_query, None, latest).unwrap().unwrap();
}

/// A batch-inserted PLAIN reference may resolve through a pre-existing
/// bidirectional reference: the chain hash it commits to is the end
/// target's logical hash.
#[test]
fn batch_references_resolve_through_pre_existing_bidirectional_references() {
    use crate::batch::QualifiedGroveDbOp;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
        vec![TEST_LEAF.to_vec()],
        b"batchref".to_vec(),
        Element::new_reference(ReferencePathType::SiblingReference(b"ref".to_vec())),
    )];
    db.apply_batch(ops, None, None, grove_version)
        .unwrap()
        .expect("a plain reference chaining through a bidi reference is fine");

    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// The flagged insert path applies the same overwrite guards as the plain
/// path: overwriting a tree is refused when the option forbids it, and a
/// fresh tree insert must arrive empty.
#[test]
fn flagged_inserts_enforce_tree_shape_guards() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"tree",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let opts = Some(InsertOptions {
        validate_insertion_does_not_override: false,
        validate_insertion_does_not_override_tree: true,
        backwards_references: BackwardsReferences::Check,
        ..Default::default()
    });
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"tree",
            Element::new_item(b"clobber".to_vec()),
            opts,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::OverrideNotAllowed(_))
    ));

    // A non-empty tree element cannot be written through the non-batch path.
    assert!(db
        .insert(
            &[TEST_LEAF],
            b"tree2",
            Element::Tree(Some(b"phantom".to_vec()), None),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap()
        .is_err());
}

/// Reads that follow a reference whose target was removed without
/// bookkeeping surface the dedicated corrupted-reference error.
#[test]
fn dangling_bidirectional_reference_reads_report_corruption() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    nested(
        &db,
        &[TEST_LEAF],
        b"targets",
        Element::empty_tree(),
        b"value",
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
        None,
        grove_version,
    );
    db.insert(
        &[TEST_LEAF],
        b"ref",
        absolute_bidi(
            vec![TEST_LEAF.to_vec(), b"targets".to_vec(), b"value".to_vec()],
            true,
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // The target vanishes behind a raw clear, which reads nothing and so
    // cannot maintain the referrer: consistency forfeited.
    raw_clear(&db, &[TEST_LEAF, b"targets"], None, grove_version);

    assert!(matches!(
        db.get(&[TEST_LEAF], b"ref", None, grove_version).unwrap(),
        Err(Error::CorruptedReferencePathKeyNotFound(_))
    ));

    // Same through a transaction.
    let tx = db.start_transaction();
    assert!(matches!(
        db.get(&[TEST_LEAF], b"ref", Some(&tx), grove_version)
            .unwrap(),
        Err(Error::CorruptedReferencePathKeyNotFound(_))
    ));
}

/// Lazy cleanup of dangling referrer entries ON A REFERENCE node: in the
/// chain a -> b -> value, removing `a` without bookkeeping leaves `b`
/// with a dead referrer entry; the next flagged propagation through `b`
/// clears it (and rewrites `b` against the end hash it commits to).
#[test]
fn propagation_cleans_dangling_referrers_on_chained_references() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    db.insert(
        &[TEST_LEAF],
        b"b",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    nested(
        &db,
        &[TEST_LEAF],
        b"heads",
        Element::empty_tree(),
        b"a",
        absolute_bidi(vec![TEST_LEAF.to_vec(), b"b".to_vec()], true, None),
        Some(&tx),
        grove_version,
    );

    // Remove the chain head without bookkeeping.
    raw_clear(&db, &[TEST_LEAF, b"heads"], Some(&tx), grove_version);

    // Flagged update of the end target propagates through `b`, which finds
    // its referrer `a` dangling and lazily drops the entry.
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"updated".to_vec()),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let b_full = Element::get(&merk, b"b", true, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(
        b_full.backward_references().unwrap().len(),
        0,
        "the dangling referrer entry must be lazily dropped"
    );
    drop(merk);

    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// Retargeting tolerates old targets that were rewritten without
/// bookkeeping: the removal step finds either an element that no longer
/// supports backward references or one whose referrer entry is gone, and
/// treats both as already-clean.
#[test]
fn retargeting_tolerates_targets_rewritten_without_bookkeeping() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    for (key, value) in [(b"t2".as_slice(), b"two".as_slice()), (b"t4", b"four")] {
        db.insert(
            &[TEST_LEAF],
            key,
            Element::new_item_allowing_bidirectional_references(value.to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    }
    // t1 and t3 live in their own subtrees so they can be rewritten behind
    // the raw clear, the trusted route that reads nothing.
    nested(
        &db,
        &[TEST_LEAF],
        b"t1s",
        Element::empty_tree(),
        b"t1",
        Element::new_item_allowing_bidirectional_references(b"one".to_vec()),
        None,
        grove_version,
    );
    nested(
        &db,
        &[TEST_LEAF],
        b"t3s",
        Element::empty_tree(),
        b"t3",
        Element::new_item_allowing_bidirectional_references(b"three".to_vec()),
        None,
        grove_version,
    );
    db.insert(
        &[TEST_LEAF],
        b"r1",
        absolute_bidi(
            vec![TEST_LEAF.to_vec(), b"t1s".to_vec(), b"t1".to_vec()],
            true,
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"r2",
        absolute_bidi(
            vec![TEST_LEAF.to_vec(), b"t3s".to_vec(), b"t3".to_vec()],
            true,
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // t1 rewritten as a PLAIN item (no backward-references support) behind
    // the raw clear; retargeting r1 finds nothing to clean.
    raw_clear(&db, &[TEST_LEAF, b"t1s"], None, grove_version);
    db.insert(
        &[TEST_LEAF, b"t1s"],
        b"t1",
        Element::new_item(b"plain".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"r1",
        sibling_bidi(b"t2", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // t3 rewritten as a FRESH backward-references item (empty referrer
    // list) behind the raw clear; retargeting r2 finds its entry gone.
    raw_clear(&db, &[TEST_LEAF, b"t3s"], None, grove_version);
    db.insert(
        &[TEST_LEAF, b"t3s"],
        b"t3",
        Element::new_item_allowing_bidirectional_references(b"fresh".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"r2",
        sibling_bidi(b"t4", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// A bidirectional reference cannot be written through the plain
/// `Element::insert` (it must carry its resolved end hash). Provable
/// parents accepting the family is covered in
/// `backward_references_in_provable_trees_tests`.
#[test]
fn direct_inserts_reject_a_bidirectional_reference() {
    use grovedb_merk::element::insert::ElementInsertToStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);

    let tx = db.start_transaction();
    let mut merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    assert!(
        sibling_bidi(b"whatever", true)
            .insert(&mut merk, b"direct", None, grove_version)
            .unwrap()
            .is_err(),
        "plain Element::insert must refuse bidirectional references"
    );
}

/// The V1 verifier refuses backward-references items inside the node kinds
/// that carry a value hash instead of recomputing it: the value bytes
/// would ride unbound on the carried hash. A V0 envelope is checked by the
/// frozen V0 rules.
#[test]
fn verifier_rejects_family_items_in_carried_hash_nodes() {
    use bincode::config;
    use grovedb_merk::{proofs::Node, TreeFeatureType};

    use crate::operations::proof::{
        GroveDBProof, GroveDBProofV0, GroveDBProofV1, LayerProof, MerkOnlyLayerProof, ProofBytes,
        ProveOptions,
    };

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"value".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    let proof = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .unwrap();

    // Rebuild the honest node as a KVValueHash carrying the genuine value
    // hash: rejected by node-type triage even though the root still matches.
    let forged = swap_backward_references_node(&proof, &path_query, |key, value, value_hash| {
        Node::KVValueHash(key, value, value_hash)
    })
    .expect("proof must carry the item in a KV node");
    let err = GroveDb::verify_query(&forged, &path_query, grove_version)
        .expect_err("KVValueHash smuggling must fail");
    assert!(
        err.to_string()
            .contains("KVValueHash node must not contain"),
        "got: {err}"
    );

    // Same through KVValueHashFeatureType.
    let forged = swap_backward_references_node(&proof, &path_query, |key, value, value_hash| {
        Node::KVValueHashFeatureType(key, value, value_hash, TreeFeatureType::BasicMerkNode)
    })
    .expect("proof must carry the item in a KV node");
    let err = GroveDb::verify_query(&forged, &path_query, grove_version)
        .expect_err("KVValueHashFeatureType smuggling must fail");
    assert!(
        err.to_string()
            .contains("KVValueHashFeatureType node must not contain"),
        "got: {err}"
    );

    // Downgrade the honest V1 envelope to V0 wholesale. The V0 prover
    // refuses the family, so no honest V0 proof carries it; the V0
    // verifier has no rule for it and checks the `KV` row like any other,
    // by recomputing the value hash from the carried bytes.
    let cfg = config::standard()
        .with_big_endian()
        .with_limit::<{ 256 * 1024 * 1024 }>();
    let (decoded, _): (GroveDBProof, _) = bincode::decode_from_slice(&proof, cfg).unwrap();
    let GroveDBProof::V1(GroveDBProofV1 { root_layer }) = decoded else {
        panic!("expected a V1 envelope");
    };
    fn downgrade(layer: LayerProof) -> Option<MerkOnlyLayerProof> {
        let ProofBytes::Merk(merk_proof) = layer.merk_proof else {
            return None;
        };
        let mut lower_layers = std::collections::BTreeMap::new();
        for (key, lower) in layer.lower_layers {
            lower_layers.insert(key, downgrade(lower)?);
        }
        Some(MerkOnlyLayerProof {
            merk_proof,
            lower_layers,
        })
    }
    let v0 = GroveDBProof::V0(GroveDBProofV0 {
        root_layer: downgrade(root_layer).expect("plain merk layers"),
        prove_options: ProveOptions::default(),
    });
    let v0_bytes =
        bincode::encode_to_vec(v0, config::standard().with_big_endian().with_no_limit()).unwrap();
    let (root, rows) = GroveDb::verify_query(&v0_bytes, &path_query, grove_version)
        .expect("a V0 envelope carries the row in a hash-checked KV node");
    assert_eq!(root, db.root_hash(None, grove_version).unwrap().unwrap());
    assert_eq!(
        rows,
        vec![(
            vec![TEST_LEAF.to_vec()],
            b"value".to_vec(),
            Some(Element::new_item_allowing_bidirectional_references(
                b"hello".to_vec()
            ))
        )]
    );
}

/// Replace the first `KV` node carrying a backward-references item in the
/// leaf merk proof with whatever `build` returns from its key, its value
/// and the value's hash, re-encoding the envelope. `None` if no such node
/// exists.
fn swap_backward_references_node(
    proof: &[u8],
    path_query: &PathQuery,
    build: impl Fn(Vec<u8>, Vec<u8>, [u8; 32]) -> grovedb_merk::proofs::Node,
) -> Option<Vec<u8>> {
    use bincode::config;
    use grovedb_merk::proofs::{encoding::encode_into, Decoder, Node, Op};

    use crate::operations::proof::{GroveDBProof, GroveDBProofV1, LayerProof, ProofBytes};

    let cfg = config::standard()
        .with_big_endian()
        .with_limit::<{ 256 * 1024 * 1024 }>();
    let (mut decoded, _): (GroveDBProof, _) = bincode::decode_from_slice(proof, cfg).ok()?;
    let GroveDBProof::V1(GroveDBProofV1 { root_layer }) = &mut decoded else {
        return None;
    };
    let mut layer: &mut LayerProof = root_layer;
    for key in &path_query.path {
        layer = layer.lower_layers.get_mut(key)?;
    }
    let ProofBytes::Merk(leaf_bytes) = &mut layer.merk_proof else {
        return None;
    };

    let mut ops: Vec<Op> = Vec::new();
    for op in Decoder::new(leaf_bytes) {
        ops.push(op.ok()?);
    }
    let mut swapped = false;
    for op in ops.iter_mut() {
        let rebuilt = match op {
            Op::Push(Node::KV(key, value)) if is_backward_references_item_bytes(value) => {
                let hash = grovedb_merk::tree::value_hash(value).unwrap();
                Op::Push(build(key.clone(), value.clone(), hash))
            }
            Op::PushInverted(Node::KV(key, value)) if is_backward_references_item_bytes(value) => {
                let hash = grovedb_merk::tree::value_hash(value).unwrap();
                Op::PushInverted(build(key.clone(), value.clone(), hash))
            }
            _ => continue,
        };
        *op = rebuilt;
        swapped = true;
        break;
    }
    if !swapped {
        return None;
    }

    let mut new_leaf = Vec::new();
    encode_into(ops.iter(), &mut new_leaf);
    *leaf_bytes = new_leaf;
    bincode::encode_to_vec(
        decoded,
        config::standard().with_big_endian().with_no_limit(),
    )
    .ok()
}

/// Plain writes routed through the pre-V4 dispatch arms still work on a
/// database that also holds V4 content elsewhere: the flag-less v0 bodies
/// are selected for `GROVE_V3` and overwrite through the storage-read
/// funnel.
#[test]
fn plain_writes_still_route_through_pre_v4_dispatch() {
    use grovedb_version::version::v3::GROVE_V3;

    let db = make_test_grovedb(GroveVersion::latest());
    let v3 = &GROVE_V3;
    db.insert(
        &[TEST_LEAF],
        b"plain",
        Element::new_item(b"one".to_vec()),
        None,
        None,
        v3,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"plain",
        Element::new_item(b"two".to_vec()),
        None,
        None,
        v3,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        db.get(&[TEST_LEAF], b"plain", None, v3).unwrap().unwrap(),
        Element::new_item(b"two".to_vec())
    );
}

/// `verify_grovedb` recomputes the combined (inner ‖ backrefs) hash for
/// backward-references items and reports nodes whose stored value hash
/// does not match — e.g. one written with a corrupt provided hash.
#[test]
fn verify_grovedb_reports_corrupt_provided_value_hashes() {
    use crate::{tests::SuiteBatch, Engine};
    use grovedb_merk::{tree::Op as MerkOp, TreeFeatureType};

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();

    let bytes = Element::new_item_allowing_bidirectional_references(b"evil".to_vec())
        .serialize(grove_version)
        .unwrap();
    let batch = SuiteBatch::default();
    let mut merk = db
        .open_transactional_merk_at_path(
            SubtreePath::from(&[TEST_LEAF]),
            &tx,
            Some(&batch),
            grove_version,
        )
        .unwrap()
        .unwrap();
    merk.apply::<_, Vec<u8>>(
        &[(
            b"bad".to_vec(),
            MerkOp::PutWithProvidedValueHash(bytes, [7; 32], None, TreeFeatureType::BasicMerkNode),
        )],
        &[],
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    drop(merk);
    db.db.apply_batch(batch, &tx).unwrap().unwrap();

    let issues = db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap();
    assert!(
        issues
            .keys()
            .any(|path| path.last().map(|k| k.as_slice()) == Some(b"bad".as_slice())),
        "the corrupt node must be reported, got: {issues:?}"
    );
}

/// The batch fast path for hop-budget-1 references binds the target's
/// merk-stored value hash directly; for a backward-references terminal
/// that stored hash is the COMBINED (inner ‖ backrefs) hash, so the fast
/// path must fall back to the logical hash instead.
#[test]
fn batch_hop_one_references_commit_the_logical_hash_of_family_targets() {
    use crate::batch::QualifiedGroveDbOp;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    // Register a referrer so combined != logical.
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
        vec![TEST_LEAF.to_vec()],
        b"hop1".to_vec(),
        Element::Reference(
            ReferencePathType::SiblingReference(b"value".to_vec()),
            Some(1),
            None,
        ),
    )];
    db.apply_batch(ops, None, None, grove_version)
        .unwrap()
        .expect("hop-1 reference to a backward-references item is well-formed");

    // The sum-carrying twin takes the same shortcut: its stored node hash
    // also includes the referrer list, so the hop-1 path must recompute
    // the stripped logical hash for it too.
    db.insert(
        &[TEST_LEAF],
        b"sums",
        Element::new_sum_tree(None),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"twin",
        Element::new_item_with_sum_item_allowing_bidirectional_references(b"pay".to_vec(), 5),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"twinref",
        sibling_bidi(b"twin", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let ops = vec![QualifiedGroveDbOp::insert_or_replace_op(
        vec![TEST_LEAF.to_vec(), b"sums".to_vec()],
        b"hop1twin".to_vec(),
        Element::Reference(
            ReferencePathType::SiblingReference(b"twin".to_vec()),
            Some(1),
            None,
        ),
    )];
    db.apply_batch(ops, None, None, grove_version)
        .unwrap()
        .expect("hop-1 reference to the sum-carrying twin is well-formed");

    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// Every query surface resolves the whole terminal-element zoo through
/// references: plain items, sum items, combined items, and their
/// backward-references twins — directly and dereferenced.
#[test]
fn query_surfaces_resolve_every_terminal_shape_through_references() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"sums",
        Element::new_sum_tree(None),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    for (key, element) in [
        (b"sum".as_slice(), Element::new_sum_item(9)),
        (b"isi", Element::ItemWithSumItem(b"both".to_vec(), 4, None)),
        (
            b"bsum",
            Element::new_sum_item_allowing_bidirectional_references(2),
        ),
    ] {
        db.insert(
            &[TEST_LEAF, b"sums"],
            key,
            element,
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    }
    let into_sums = |key: &[u8]| {
        ReferencePathType::AbsolutePathReference(vec![
            TEST_LEAF.to_vec(),
            b"sums".to_vec(),
            key.to_vec(),
        ])
    };
    for (key, target) in [
        (b"r_sum".as_slice(), into_sums(b"sum")),
        (b"r_isi", into_sums(b"isi")),
        (
            b"r_val",
            ReferencePathType::SiblingReference(b"value".to_vec()),
        ),
    ] {
        db.insert(
            &[TEST_LEAF],
            key,
            Element::new_reference(target),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    }
    db.insert(
        &[TEST_LEAF],
        b"r_bsum",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: into_sums(b"bsum"),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: None,
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let query_for = |path: Vec<Vec<u8>>, keys: &[&[u8]]| {
        let mut query = Query::new();
        for key in keys {
            query.insert_key(key.to_vec());
        }
        PathQuery::new_unsized(path, query)
    };
    let deref_query = query_for(
        vec![TEST_LEAF.to_vec()],
        &[b"value", b"r_sum", b"r_isi", b"r_val", b"r_bsum"],
    );
    let direct_query = query_for(
        vec![TEST_LEAF.to_vec(), b"sums".to_vec()],
        &[b"sum", b"isi", b"bsum"],
    );

    // Raw item values across dereferenced and direct shapes.
    let (values, _) = db
        .query_item_value(&deref_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(values.len(), 5);
    let (values, _) = db
        .query_item_value(&direct_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(values.len(), 3);

    // Item-or-sum view sees the sums as sums.
    for query in [&deref_query, &direct_query] {
        let (values, _) = db
            .query_item_value_or_sum(query, true, true, true, None, grove_version)
            .unwrap()
            .unwrap();
        assert!(!values.is_empty());
    }

    // Sum-only surface: direct and dereferenced sum items.
    let (values, _) = db
        .query_sums(
            &query_for(vec![TEST_LEAF.to_vec()], &[b"r_sum", b"r_bsum"]),
            true,
            true,
            true,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    assert_eq!(values.iter().sum::<i64>(), 9 + 2);
    let (values, _) = db
        .query_sums(
            &query_for(
                vec![TEST_LEAF.to_vec(), b"sums".to_vec()],
                &[b"sum", b"bsum"],
            ),
            true,
            true,
            true,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    assert_eq!(values.iter().sum::<i64>(), 9 + 2);

    // The deprecated encoded-many surface accepts reference-only results.
    let refs_query = query_for(
        vec![TEST_LEAF.to_vec()],
        &[b"r_sum", b"r_isi", b"r_val", b"r_bsum"],
    );
    #[allow(deprecated)]
    let encoded = db
        .query_encoded_many(&[&refs_query], true, true, true, None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(encoded.len(), 4);
}

/// The non-batch insert path refuses every non-empty tree variant, not
/// just plain trees.
#[test]
fn flagged_inserts_refuse_every_non_empty_tree_variant() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    let phantom = Some(b"phantom".to_vec());
    for (idx, tree) in [
        Element::Tree(phantom.clone(), None),
        Element::SumTree(phantom.clone(), 0, None),
        Element::BigSumTree(phantom.clone(), 0, None),
        Element::CountTree(phantom.clone(), 0, None),
        Element::CountSumTree(phantom.clone(), 0, 0, None),
        Element::ProvableCountTree(phantom.clone(), 0, None),
        Element::ProvableCountSumTree(phantom.clone(), 0, 0, None),
        Element::ProvableSumTree(phantom.clone(), 0, None),
        Element::ProvableCountProvableSumTree(phantom.clone(), 0, 0, None),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            matches!(
                db.insert(
                    &[TEST_LEAF],
                    format!("t{idx}").as_bytes(),
                    tree,
                    flag_on(),
                    None,
                    grove_version,
                )
                .unwrap(),
                Err(Error::InvalidCodeExecution(_))
            ),
            "non-empty tree variant {idx} must be refused"
        );
    }
}

/// An edge update that keeps the forward path but changes an option
/// (cascade, max_hop, flags) must refresh the single registration in
/// place — never append a duplicate, and never strip the edge when the
/// old registration is cleaned up.
#[test]
fn option_only_edge_updates_keep_exactly_one_registration() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Same forward path, cascade flipped.
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", false),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let target = Element::get(&merk, b"value", true, grove_version)
        .unwrap()
        .unwrap();
    let refs = target.backward_references().unwrap();
    assert_eq!(refs.len(), 1, "one registration, refreshed in place");
    assert!(!refs[0].cascade_on_update, "the option change must stick");
    drop(merk);

    // Same again on a CHAINED reference target (1-registration budget):
    // updating an option on a referrer of a bidirectional reference must
    // not trip the budget.
    db.insert(
        &[TEST_LEAF],
        b"head",
        sibling_bidi(b"ref", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"head",
        sibling_bidi(b"ref", false),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .expect("option change on a chained edge must not exceed the budget");

    // The refreshed edges still propagate: update the end target and check
    // the whole graph verifies.
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"updated".to_vec()),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// Different `ReferencePathType` encodings can resolve to the same
/// position: retargeting an edge from a sibling encoding to an absolute
/// encoding of the SAME target must replace the registration entry — not
/// duplicate it, and (the reported bug) not strip it via a stale removal
/// write racing the registration.
#[test]
fn same_target_retarget_with_different_encoding_keeps_the_registration() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // Same target, absolute encoding.
    db.insert(
        &[TEST_LEAF],
        b"ref",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::AbsolutePathReference(vec![
                    TEST_LEAF.to_vec(),
                    b"value".to_vec(),
                ]),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: None,
            },
            None,
        ),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let target = Element::get(&merk, b"value", true, grove_version)
        .unwrap()
        .unwrap();
    let refs = target.backward_references().unwrap();
    assert_eq!(
        refs.len(),
        1,
        "the registration must survive the re-encoding, exactly once"
    );
    assert!(matches!(
        refs[0].inverted_reference,
        ReferencePathType::AbsolutePathReference(..)
    ));
    drop(merk);

    // The refreshed edge still propagates and the whole graph verifies.
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references(b"updated".to_vec()),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// The stored referrer list is bookkeeping the insert flow maintains:
/// caller-supplied entries on a fresh insert are discarded, so forged
/// inverted paths can never be planted for later cascades to follow.
#[test]
fn caller_supplied_referrer_lists_are_discarded_on_insert() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    let tx = db.start_transaction();

    let forged = crate::bidirectional_references::BackwardReference {
        inverted_reference: ReferencePathType::SiblingReference(b"victim".to_vec()),
        cascade_on_update: true,
    };
    db.insert(
        &[TEST_LEAF],
        b"planted",
        Element::ItemWithBackwardsReferences(b"x".to_vec(), vec![forged.clone()].into(), None),
        flag_on(),
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let stored = Element::get(&merk, b"planted", true, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.backward_references().unwrap().len(),
        0,
        "forged referrer entries must not persist"
    );
    drop(merk);

    // Same for a bidirectional reference insert.
    db.insert(
        &[TEST_LEAF],
        b"target",
        Element::new_item_allowing_bidirectional_references(b"t".to_vec()),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    let Element::BidirectionalReference(mut reference, _) = sibling_bidi(b"target", true) else {
        unreachable!()
    };
    reference.backward_references = vec![forged];
    db.insert(
        &[TEST_LEAF],
        b"planted_ref",
        Element::BidirectionalReference(reference, None),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    let merk = db
        .open_transactional_merk_at_path(SubtreePath::from(&[TEST_LEAF]), &tx, None, grove_version)
        .unwrap()
        .unwrap();
    let stored = Element::get(&merk, b"planted_ref", true, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(stored.backward_references().unwrap().len(), 0);
}

/// A backward-references node is a legitimate absence-proof boundary: a
/// proof for a missing key adjacent to one must verify (in range and
/// key-list shapes, both directions).
#[test]
fn backward_references_nodes_are_valid_absence_boundaries() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    // "value" is the greatest key; "zz"/"aa" are absent on each side.
    for keys in [
        vec![b"value".to_vec(), b"zz".to_vec()],
        vec![b"aa".to_vec(), b"value".to_vec()],
        vec![b"value".to_vec(), b"x".to_vec(), b"zz".to_vec()],
    ] {
        for left_to_right in [true, false] {
            let mut query = Query::new_with_direction(left_to_right);
            for key in &keys {
                query.insert_key(key.clone());
            }
            let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
            let proof = db
                .prove_query(&path_query, None, grove_version)
                .unwrap()
                .expect("absence next to a backward-references node must prove");
            let (hash, result_set) = GroveDb::verify_query(&proof, &path_query, grove_version)
                .expect("a backward-references boundary node must be accepted by absence checks");
            assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
            assert_eq!(result_set.len(), 1, "only `value` exists");
        }
    }
}

/// V1 verifiers reject a bidirectional reference smuggled into a plain
/// KVValueHash RESULT node (downgraded from the bound KVRefValueHash
/// shape): the raw reference bytes would ride unbound on the carried hash.
#[test]
fn verifier_rejects_downgraded_bidirectional_reference_results() {
    use bincode::config;
    use grovedb_merk::{
        proofs::{encoding::encode_into, Decoder, Node, Op},
        tree::{combine_hash, value_hash},
    };

    use crate::operations::proof::{GroveDBProof, GroveDBProofV1, LayerProof, ProofBytes};

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"ref".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    let proof = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .unwrap();
    GroveDb::verify_query(&proof, &path_query, grove_version).expect("honest proof verifies");

    // Downgrade: rebuild the dereferenced node as a plain KVValueHash whose
    // carried hash still reconstructs the same node hash, but whose value
    // bytes are now arbitrary reference bytes.
    let raw_reference_bytes = sibling_bidi(b"value", true)
        .serialize(grove_version)
        .unwrap();
    let cfg = config::standard()
        .with_big_endian()
        .with_limit::<{ 256 * 1024 * 1024 }>();
    let (mut decoded, _): (GroveDBProof, _) = bincode::decode_from_slice(&proof, cfg).unwrap();
    let GroveDBProof::V1(GroveDBProofV1 { root_layer }) = &mut decoded else {
        panic!("expected V1");
    };
    let mut layer: &mut LayerProof = root_layer;
    for key in &path_query.path {
        layer = layer.lower_layers.get_mut(key).unwrap();
    }
    let ProofBytes::Merk(leaf_bytes) = &mut layer.merk_proof else {
        panic!("expected merk bytes");
    };
    let mut ops: Vec<Op> = Decoder::new(leaf_bytes).collect::<Result<_, _>>().unwrap();
    let mut swapped = false;
    for op in ops.iter_mut() {
        if let Op::Push(Node::KVRefValueHash(key, target_bytes, self_hash))
        | Op::PushInverted(Node::KVRefValueHash(key, target_bytes, self_hash)) = op
        {
            let node_value_hash =
                combine_hash(self_hash, &value_hash(target_bytes).unwrap()).unwrap();
            *op = Op::Push(Node::KVValueHash(
                key.clone(),
                raw_reference_bytes.clone(),
                node_value_hash,
            ));
            swapped = true;
            break;
        }
    }
    assert!(swapped, "proof must contain the dereferenced node");
    let mut new_leaf = Vec::new();
    encode_into(ops.iter(), &mut new_leaf);
    *leaf_bytes = new_leaf;
    let forged = bincode::encode_to_vec(
        decoded,
        config::standard().with_big_endian().with_no_limit(),
    )
    .unwrap();

    let err = GroveDb::verify_query(&forged, &path_query, grove_version)
        .expect_err("downgraded bidirectional result must be rejected");
    assert!(err.to_string().contains("must be"), "got: {err}");
}

/// Limit-truncated proofs still verify when a bidirectional reference
/// lands past the window: the prover rewrites filler rows into the bound
/// shape too.
#[test]
fn truncated_windows_over_bidirectional_references_still_verify() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"zref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    for limit in [1u16, 2] {
        let mut query = Query::new();
        query.insert_range_inclusive(b"a".to_vec()..=b"zz".to_vec());
        let path_query = PathQuery::new(
            vec![TEST_LEAF.to_vec()],
            crate::SizedQuery::new(query, Some(limit), None),
        );
        let proof = db
            .prove_query(&path_query, None, grove_version)
            .unwrap()
            .unwrap();
        let (hash, _) = GroveDb::verify_query(&proof, &path_query, grove_version)
            .unwrap_or_else(|e| panic!("limit {limit} proof must verify, got {e}"));
        assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
    }
}

/// A per-edge `max_hop` on a bidirectional reference caps resolution:
/// an edge declaring one hop cannot resolve through a second reference.
#[test]
fn per_edge_max_hop_is_enforced_on_reads() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"mid",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    // head -> mid -> value with head declaring max_hop 1: the chain needs
    // two hops, so the write path now rejects the dead edge outright.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"head",
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: ReferencePathType::SiblingReference(b"mid".to_vec()),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: Some(1),
                },
                None,
            ),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));

    // An edge can still fall OUT of budget after insertion: head points at
    // a family item within budget, then that target evolves into a plain
    // reference behind a raw clear (the trusted route that reads nothing);
    // reads must now hit the budget.
    nested(
        &db,
        &[TEST_LEAF],
        b"mids",
        Element::empty_tree(),
        b"mid_evolved",
        Element::new_item_allowing_bidirectional_references(b"m".to_vec()),
        None,
        grove_version,
    );
    db.insert(
        &[TEST_LEAF],
        b"head",
        absolute_bidi(
            vec![
                TEST_LEAF.to_vec(),
                b"mids".to_vec(),
                b"mid_evolved".to_vec(),
            ],
            true,
            Some(1),
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    raw_clear(&db, &[TEST_LEAF, b"mids"], None, grove_version);
    db.insert(
        &[TEST_LEAF, b"mids"],
        b"mid_evolved",
        Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
            TEST_LEAF.to_vec(),
            b"value".to_vec(),
        ])),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"head".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    assert!(
        matches!(
            db.query_item_value(&path_query, true, true, true, None, grove_version)
                .unwrap(),
            Err(Error::ReferenceLimit)
        ),
        "a one-hop edge must not resolve through a second reference"
    );

    // The unrestricted sibling still resolves.
    let mut query = Query::new();
    query.insert_key(b"mid".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    db.query_item_value(&path_query, true, true, true, None, grove_version)
        .unwrap()
        .unwrap();

    // Direct `get` honors the source edge's budget too: head's one-hop
    // declaration must not resolve through mid.
    assert!(matches!(
        db.get(&[TEST_LEAF], b"head", None, grove_version).unwrap(),
        Err(Error::ReferenceLimit)
    ));

    // A MID-CHAIN one-hop edge whose target is the direct terminal is
    // valid: the budget counts hops from that edge, not from the chain
    // start — `mid2(max_hop=1) -> value` resolves…
    db.insert(
        &[TEST_LEAF],
        b"mid2",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::SiblingReference(b"value".to_vec()),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: Some(1),
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"head2",
        sibling_bidi(b"mid2", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        db.get(&[TEST_LEAF], b"head2", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
        "one direct terminal hop past a max_hop-1 edge is within budget"
    );

    // …while the same edge one link earlier in a chain (its target is
    // ANOTHER reference) stays out of budget.
    db.insert(
        &[TEST_LEAF],
        b"value2",
        Element::new_item_allowing_bidirectional_references(b"v2".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"mid_a",
        sibling_bidi(b"value2", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let result = db
        .insert(
            &[TEST_LEAF],
            b"mid3",
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: ReferencePathType::SiblingReference(b"mid_a".to_vec()),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: Some(1),
                },
                None,
            ),
            None,
            None,
            grove_version,
        )
        .unwrap();
    match result {
        // Insert-time chain resolution may already enforce the declared
        // budget; if it admits the edge, the read must enforce it.
        Err(_) => {}
        Ok(()) => {
            assert!(matches!(
                db.get(&[TEST_LEAF], b"mid3", None, grove_version).unwrap(),
                Err(Error::ReferenceLimit)
            ));
        }
    }
}

/// Raw query surfaces also strip referrer lists — public reads never see
/// the bookkeeping.
#[test]
fn raw_queries_strip_referrer_lists() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"value".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    let (results, _) = db
        .query_raw(
            &path_query,
            true,
            true,
            true,
            crate::query_result_type::QueryResultType::QueryElementResultType,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    for result in results.into_iterator() {
        let crate::query_result_type::QueryResultElement::ElementResultItem(element) = result
        else {
            panic!("unexpected result shape")
        };
        assert_eq!(element.backward_references().unwrap().len(), 0);
    }
}

/// Flagged deletion refuses to sweep through descendant specialized trees
/// instead of corrupting or failing mid-way.
#[test]
fn automatic_delete_handles_specialized_descendants() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"outer",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"outer"],
        b"mmr",
        Element::new_mmr_tree(0, None),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let options = DeleteOptions {
        allow_deleting_non_empty_trees: true,
        deleting_non_empty_trees_returns_error: false,
        backwards_references: BackwardsReferences::Check,
        ..Default::default()
    };
    db.delete(&[TEST_LEAF], b"outer", Some(options), None, grove_version)
        .unwrap()
        .unwrap();
    assert!(db
        .get_raw(
            SubtreePath::from(&[TEST_LEAF]),
            b"outer",
            None,
            grove_version
        )
        .unwrap()
        .is_err());
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// `verify_grovedb` audits reciprocity: a forged referrer entry naming a
/// position that does not point back is reported.
#[test]
fn verify_grovedb_reports_forged_referrer_entries() {
    use crate::{tests::SuiteBatch, Engine};
    use grovedb_merk::{tree::Op as MerkOp, TreeFeatureType};

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();

    // Forge an item claiming `value` refers to it — with a CONSISTENT
    // value hash, so only the reciprocity audit can catch it.
    let forged_element = Element::ItemWithBackwardsReferences(
        b"x".to_vec(),
        vec![crate::bidirectional_references::BackwardReference {
            inverted_reference: ReferencePathType::SiblingReference(b"value".to_vec()),
            cascade_on_update: true,
        }]
        .into(),
        None,
    );
    use grovedb_merk::element::ElementExt;
    let combined = forged_element
        .logical_value_hash(grove_version)
        .unwrap()
        .unwrap();
    let bytes = forged_element.serialize(grove_version).unwrap();
    let batch = SuiteBatch::default();
    let mut merk = db
        .open_transactional_merk_at_path(
            SubtreePath::from(&[TEST_LEAF]),
            &tx,
            Some(&batch),
            grove_version,
        )
        .unwrap()
        .unwrap();
    merk.apply::<_, Vec<u8>>(
        &[(
            b"forged".to_vec(),
            MerkOp::PutWithProvidedValueHash(bytes, combined, None, TreeFeatureType::BasicMerkNode),
        )],
        &[],
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    drop(merk);
    db.db.apply_batch(batch, &tx).unwrap().unwrap();

    let issues = db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap();
    assert!(
        !issues.is_empty(),
        "the forged referrer entry must be reported"
    );
}

/// The `ItemWithSumItemWithBackwardsReferences` twin: a valid
/// bidirectional-reference target that carries item bytes AND a sum
/// contribution, end to end — writes, hash isolation, sum aggregation,
/// every query surface, proofs, and the family's fail-closed rules.
#[test]
fn item_with_sum_item_twin_works_end_to_end() {
    use grovedb_merk::element::get::ElementFetchFromStorageExtensions;

    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    let tx = db.start_transaction();

    // Lives in a sum tree, contributing its sum like ItemWithSumItem.
    db.insert(
        &[TEST_LEAF],
        b"sums",
        Element::new_sum_tree(None),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    let twin =
        Element::new_item_with_sum_item_allowing_bidirectional_references(b"payload".to_vec(), 9);
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"twin",
        twin.clone(),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"plain",
        Element::new_sum_item(5),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();

    // A bidirectional reference can target it; registration changes no
    // existing node's value hash.
    let node_hash = |tx, key: &[u8]| {
        Element::get_value_hash(
            &db.open_transactional_merk_at_path(
                SubtreePath::from(&[TEST_LEAF, b"sums"]),
                tx,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap(),
            key,
            true,
            grove_version,
        )
        .unwrap()
        .unwrap()
        .unwrap()
    };
    let plain_before = node_hash(&tx, b"plain");
    let twin_before = node_hash(&tx, b"twin");
    db.insert(
        &[TEST_LEAF, b"sums"],
        b"zref",
        sibling_bidi(b"twin", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    assert_eq!(node_hash(&tx, b"twin"), twin_before);
    assert_eq!(node_hash(&tx, b"plain"), plain_before);

    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    // The parent sum totals all three contributions (9 + 5 + 0 for the ref).
    let sums_element = db
        .get(&[TEST_LEAF], b"sums", Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(sums_element.sum_value_or_default(), 14);

    // Public reads strip; merk-level reads carry the registration.
    let public = db
        .get(&[TEST_LEAF, b"sums"], b"twin", Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(
        public,
        Element::new_item_with_sum_item_allowing_bidirectional_references(b"payload".to_vec(), 9)
    );
    let merk = db
        .open_transactional_merk_at_path(
            SubtreePath::from(&[TEST_LEAF, b"sums"]),
            &tx,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        Element::get(&merk, b"twin", true, grove_version)
            .unwrap()
            .unwrap()
            .backward_references()
            .unwrap()
            .len(),
        1
    );
    drop(merk);

    // Every query surface sees the ItemWithSumItem shape.
    let mut query = Query::new();
    query.insert_key(b"twin".to_vec());
    query.insert_key(b"zref".to_vec());
    let path_query =
        PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"sums".to_vec()], query.clone());
    let (values, _) = db
        .query_item_value(&path_query, true, true, true, Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(values, vec![b"payload".to_vec(), b"payload".to_vec()]);
    let (values, _) = db
        .query_item_value_or_sum(&path_query, true, true, true, Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert!(values.iter().all(|v| matches!(
        v,
        QueryItemOrSumReturnType::ItemDataWithSumValue(data, 9) if data == b"payload"
    )));
    let (values, _) = db
        .query_sums(&path_query, true, true, true, Some(&tx), grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(values, vec![9, 9]);

    // The whole graph verifies, including the twin's value hash and the
    // reciprocal registration.
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());
    db.commit_transaction(tx).unwrap().unwrap();

    // Proof roundtrip: the twin arrives stripped, directly and
    // dereferenced.
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec(), b"sums".to_vec()], query);
    let proof = db
        .prove_query(&path_query, None, grove_version)
        .unwrap()
        .unwrap();
    let (hash, result_set) = GroveDb::verify_query(&proof, &path_query, grove_version).unwrap();
    assert_eq!(hash, db.root_hash(None, grove_version).unwrap().unwrap());
    assert_eq!(result_set.len(), 2);
    for (_, _, element) in result_set {
        assert_eq!(
            element,
            Some(
                Element::new_item_with_sum_item_allowing_bidirectional_references(
                    b"payload".to_vec(),
                    9
                )
            )
        );
    }

    // Tampering with the twin's proved bytes still fails.
    let tampered = tamper_backward_references_node(&proof, &path_query, |value| {
        let last = value.len() - 1;
        value[last] ^= 1;
    })
    .expect("proof must carry the twin in a value-carrying node");
    assert!(GroveDb::verify_query(&tampered, &path_query, grove_version).is_err());

    // Family fail-closed rules hold for the twin.
    {
        use crate::batch::QualifiedGroveDbOp;
        assert!(db
            .apply_batch(
                vec![QualifiedGroveDbOp::insert_or_replace_op(
                    vec![TEST_LEAF.to_vec()],
                    b"batched".to_vec(),
                    Element::new_item_with_sum_item_allowing_bidirectional_references(
                        b"x".to_vec(),
                        1,
                    ),
                )],
                None,
                None,
                grove_version,
            )
            .unwrap()
            .is_err());
    }
    let v1 = &grovedb_version::version::v1::GROVE_V1;
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"old",
            Element::new_item_with_sum_item_allowing_bidirectional_references(b"x".to_vec(), 1),
            None,
            None,
            v1,
        )
        .unwrap(),
        Err(Error::NotSupported(_))
    ));
}

/// A bidirectional edge whose declared `max_hop` cannot admit its own
/// chain is a dead edge (reads would deterministically return
/// `ReferenceLimit`) — the write path rejects it up front, in live and
/// batch flows alike (shared planner).
#[test]
fn bidi_insert_rejects_undersized_max_hop() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();

    // max_hop 0 cannot even reach a direct target.
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"dead",
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: ReferencePathType::SiblingReference(b"value".to_vec()),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: Some(0),
                },
                None,
            ),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));

    // max_hop 1 admits exactly a direct target.
    db.insert(
        &[TEST_LEAF],
        b"alive",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::SiblingReference(b"value".to_vec()),
                backward_references: Vec::new(),
                cascade_on_update: true,
                max_hop: Some(1),
            },
            None,
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("a direct edge fits a one-hop declaration");

    // …but not a two-hop chain, in the batch flow either.
    assert!(matches!(
        db.apply_batch(
            vec![crate::batch::QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"dead2".to_vec(),
                Element::BidirectionalReference(
                    BidirectionalReference {
                        forward_reference_path: ReferencePathType::SiblingReference(
                            b"alive".to_vec()
                        ),
                        backward_references: Vec::new(),
                        cascade_on_update: true,
                        max_hop: Some(1),
                    },
                    None,
                ),
            )],
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
}

/// Proof generation honors a bidirectional edge's declared budget exactly
/// like reads: an edge that fell out of budget after insertion (its
/// target evolved into a plain reference) fails proof generation with
/// `ReferenceLimit` instead of proving a value `get` would refuse.
#[test]
fn proof_generation_respects_bidi_max_hop() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    // head -> mid within budget, then mid evolves into a plain reference
    // behind a raw clear (the trusted route that reads nothing): the chain
    // now needs two hops.
    nested(
        &db,
        &[TEST_LEAF],
        b"mids",
        Element::empty_tree(),
        b"mid",
        Element::new_item_allowing_bidirectional_references(b"m".to_vec()),
        None,
        grove_version,
    );
    db.insert(
        &[TEST_LEAF],
        b"head",
        absolute_bidi(
            vec![TEST_LEAF.to_vec(), b"mids".to_vec(), b"mid".to_vec()],
            true,
            Some(1),
        ),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    raw_clear(&db, &[TEST_LEAF, b"mids"], None, grove_version);
    db.insert(
        &[TEST_LEAF, b"mids"],
        b"mid",
        Element::new_reference(ReferencePathType::AbsolutePathReference(vec![
            TEST_LEAF.to_vec(),
            b"value".to_vec(),
        ])),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut query = Query::new();
    query.insert_key(b"head".to_vec());
    let path_query = PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query);
    assert!(
        matches!(
            db.prove_query(&path_query, None, grove_version).unwrap(),
            Err(Error::ReferenceLimit)
        ),
        "proving must not dereference past the edge's declared budget"
    );
}

/// The reciprocity audit reports BOTH directions: a live edge whose
/// target lost its registration (planted via a direct merk write with a
/// consistent hash, so only the forward-membership audit can see it) and
/// a corrupt empty inverse path.
#[test]
fn verify_grovedb_reports_missing_forward_registration_and_empty_inverse() {
    use crate::{tests::SuiteBatch, Engine};
    use grovedb_merk::{element::ElementExt, tree::Op as MerkOp, TreeFeatureType};

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        None,
        Some(&tx),
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.finalize(&tx, grove_version)
        .unwrap()
        .expect("the finalize");
    assert!(db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap()
        .is_empty());

    // Strip the registration off the target with a hash-consistent direct
    // write: the ref commits to the LOGICAL (stripped) hash, so nothing
    // but the forward-membership audit can notice.
    let stripped_target = Element::new_item_allowing_bidirectional_references(b"hello".to_vec());
    let combined = stripped_target
        .logical_value_hash(grove_version)
        .unwrap()
        .unwrap();
    let bytes = stripped_target.serialize(grove_version).unwrap();
    let batch = SuiteBatch::default();
    let mut merk = db
        .open_transactional_merk_at_path(
            SubtreePath::from(&[TEST_LEAF]),
            &tx,
            Some(&batch),
            grove_version,
        )
        .unwrap()
        .unwrap();
    merk.apply::<_, Vec<u8>>(
        &[(
            b"value".to_vec(),
            MerkOp::PutWithProvidedValueHash(bytes, combined, None, TreeFeatureType::BasicMerkNode),
        )],
        &[],
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    drop(merk);
    db.db.apply_batch(batch, &tx).unwrap().unwrap();

    let issues = db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap();
    assert!(
        issues
            .keys()
            .any(|path| path.last().map(|k| k.as_slice()) == Some(b"?missing-registration")),
        "a live edge without its reverse registration must be reported: {issues:?}"
    );

    // A corrupt EMPTY inverse path on a target must also be reported.
    let db = db_with_bwr_item();
    let tx = db.start_transaction();
    let forged = Element::ItemWithBackwardsReferences(
        b"x".to_vec(),
        vec![crate::bidirectional_references::BackwardReference {
            inverted_reference: ReferencePathType::AbsolutePathReference(vec![]),
            cascade_on_update: true,
        }]
        .into(),
        None,
    );
    let combined = forged.logical_value_hash(grove_version).unwrap().unwrap();
    let bytes = forged.serialize(grove_version).unwrap();
    let batch = SuiteBatch::default();
    let mut merk = db
        .open_transactional_merk_at_path(
            SubtreePath::from(&[TEST_LEAF]),
            &tx,
            Some(&batch),
            grove_version,
        )
        .unwrap()
        .unwrap();
    merk.apply::<_, Vec<u8>>(
        &[(
            b"forged".to_vec(),
            MerkOp::PutWithProvidedValueHash(bytes, combined, None, TreeFeatureType::BasicMerkNode),
        )],
        &[],
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    drop(merk);
    db.db.apply_batch(batch, &tx).unwrap().unwrap();
    let issues = db
        .verify_grovedb(Some(&tx), true, true, grove_version)
        .unwrap();
    assert!(
        !issues.is_empty(),
        "an empty resolved inverse path must be reported"
    );
}

/// Retargeting an edge must revalidate every UPSTREAM ancestor's declared
/// budget against the new downstream length: `A(max_hop=2) -> B -> C` is
/// valid, but retargeting B onto a two-hop chain would leave A needing
/// three hops — reads through A would deterministically fail, so the
/// retarget is rejected atomically, in live and batch flows alike.
#[test]
fn retarget_rejects_upstream_max_hop_violation() {
    let grove_version = GroveVersion::latest();
    let build = || {
        let db = db_with_bwr_item();
        // B -> value, A(max_hop=2) -> B: A's chain is exactly 2 hops.
        db.insert(
            &[TEST_LEAF],
            b"b",
            sibling_bidi(b"value", true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[TEST_LEAF],
            b"a",
            Element::BidirectionalReference(
                BidirectionalReference {
                    forward_reference_path: ReferencePathType::SiblingReference(b"b".to_vec()),
                    backward_references: Vec::new(),
                    cascade_on_update: true,
                    max_hop: Some(2),
                },
                None,
            ),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        // An independent two-hop tail: d -> e.
        db.insert(
            &[TEST_LEAF],
            b"e",
            Element::new_item_allowing_bidirectional_references(b"tail".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db.insert(
            &[TEST_LEAF],
            b"d",
            sibling_bidi(b"e", true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
        db
    };

    // Live retarget of B onto d -> e: A would need 3 hops.
    let db = build();
    assert!(matches!(
        db.insert(
            &[TEST_LEAF],
            b"b",
            sibling_bidi(b"d", true),
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
    // A still resolves through the unchanged chain.
    assert_eq!(
        db.get(&[TEST_LEAF], b"a", None, grove_version)
            .unwrap()
            .unwrap(),
        Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
    );

    // The flagged batch flow shares the planner and rejects identically.
    let db = build();
    assert!(matches!(
        db.apply_batch(
            vec![crate::batch::QualifiedGroveDbOp::insert_or_replace_op(
                vec![TEST_LEAF.to_vec()],
                b"b".to_vec(),
                sibling_bidi(b"d", true),
            )],
            None,
            None,
            grove_version,
        )
        .unwrap(),
        Err(Error::BidirectionalReferenceRule(_))
    ));
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}

/// A cascade must physically remove the referrers it deletes. Deleting
/// `value` rebalances the subtree and rewrites `ref`'s node in the shared
/// batch; the cascade's later delete of `ref` must supersede that rewrite
/// rather than being dropped by put-wins merging.
#[cfg(all(feature = "unsafe-dump-load", grovedb_test_engine = "rocksdb"))]
#[test]
fn cascade_removes_the_physical_referrer_record() {
    use grovedb_storage::{Storage, StorageContext};

    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    db.insert(
        &[TEST_LEAF],
        b"ref",
        sibling_bidi(b"value", true),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    db.delete(
        &[TEST_LEAF],
        b"value",
        Some(DeleteOptions {
            backwards_references: BackwardsReferences::Check,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap()
    .expect("cascade delete");

    // The raw row is gone, not just unreachable.
    let tx = db.start_transaction();
    let storage = db
        .raw_storage()
        .get_immediate_storage_context((&[TEST_LEAF]).into(), &tx)
        .unwrap();
    let ghost = storage.get(b"ref").unwrap().unwrap();
    drop(storage);
    drop(tx);
    assert!(
        ghost.is_none(),
        "cascade left a physical referrer record behind"
    );

    // And a later unrelated insert cannot resurrect it into range results.
    db.insert(
        &[TEST_LEAF],
        b"fresh",
        Element::new_item(b"new".to_vec()),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    let mut query = Query::new();
    query.insert_all();
    let (results, _) = db
        .query_raw(
            &PathQuery::new_unsized(vec![TEST_LEAF.to_vec()], query),
            true,
            true,
            true,
            QueryResultType::QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .unwrap();
    let keys: Vec<Vec<u8>> = results
        .into_iterator()
        .map(|r| match r {
            QueryResultElement::KeyElementPairResultItem((key, _)) => key,
            other => panic!("unexpected result shape: {other:?}"),
        })
        .collect();
    assert_eq!(keys, vec![b"fresh".to_vec()]);
}

/// Cascaded deletions honour the caller's sectioned-removal policy: the
/// callback sees the referrer's flags too, and its accounting decision
/// applies to the referrer's removed bytes.
#[test]
fn cascade_forwards_the_sectioned_removal_callback() {
    use grovedb_costs::storage_cost::removal::StorageRemovedBytes;

    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"value",
        Element::new_item_allowing_bidirectional_references_with_flags(
            b"old".to_vec(),
            Some(vec![1]),
        ),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    db.insert(
        &[TEST_LEAF],
        b"refs",
        Element::empty_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();
    // The referrer lives in a separate subtree, with its own flags.
    db.insert(
        &[TEST_LEAF, b"refs"],
        b"ref",
        Element::BidirectionalReference(
            BidirectionalReference {
                forward_reference_path: ReferencePathType::AbsolutePathReference(vec![
                    TEST_LEAF.to_vec(),
                    b"value".to_vec(),
                ]),
                cascade_on_update: true,
                max_hop: None,
                backward_references: vec![],
            },
            Some(vec![2]),
        ),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .unwrap();

    let mut seen_flags = vec![];
    db.delete_with_sectional_storage_function(
        SubtreePath::from(&[TEST_LEAF]),
        b"value",
        Some(DeleteOptions {
            backwards_references: BackwardsReferences::Check,
            ..Default::default()
        }),
        None,
        &mut |flags, _, _| {
            seen_flags.push(flags.clone());
            Ok((
                StorageRemovedBytes::NoStorageRemoval,
                StorageRemovedBytes::NoStorageRemoval,
            ))
        },
        grove_version,
    )
    .unwrap()
    .expect("cascade delete");

    assert!(
        db.get_raw(
            SubtreePath::from(&[TEST_LEAF, b"refs"]),
            b"ref",
            None,
            grove_version
        )
        .unwrap()
        .is_err(),
        "the referrer must be cascaded away"
    );
    assert!(
        seen_flags.contains(&vec![1]) && seen_flags.contains(&vec![2]),
        "the callback must run for the target AND the cascaded referrer, saw {seen_flags:?}"
    );
}

/// A registration whose referrer was removed without bookkeeping is stale
/// bookkeeping: it must neither require consent nor block deleting its
/// former target.
#[test]
fn stale_nonconsenting_registration_does_not_block_target_deletion() {
    let grove_version = GroveVersion::latest();
    let db = db_with_bwr_item();
    nested(
        &db,
        &[TEST_LEAF],
        b"refs",
        Element::empty_tree(),
        b"ref",
        absolute_bidi(vec![TEST_LEAF.to_vec(), b"value".to_vec()], false, None),
        None,
        grove_version,
    );
    // Removing the non-consenting referrer behind a raw clear leaves its
    // registration dangling on `value`.
    raw_clear(&db, &[TEST_LEAF, b"refs"], None, grove_version);

    db.delete(
        &[TEST_LEAF],
        b"value",
        Some(DeleteOptions {
            backwards_references: BackwardsReferences::Check,
            ..Default::default()
        }),
        None,
        grove_version,
    )
    .unwrap()
    .expect("a stale registration must not block deleting its former target");
    assert!(matches!(
        db.get(&[TEST_LEAF], b"value", None, grove_version).unwrap(),
        Err(Error::PathKeyNotFound(_))
    ));
}

/// Hand-built wrappers around backward-references elements (no constructor
/// produces them, deserialization rejects them) are refused by every insert
/// version: the GROVE_V4 router before either route, and the pre-V4 gate,
/// which checks the underlying element.
#[test]
fn wrapped_backward_references_elements_are_refused_on_insert() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"ct",
        Element::empty_count_tree(),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("count tree host");
    let wrapped = Element::NonCounted(Box::new(Element::ItemWithBackwardsReferences(
        b"x".to_vec(),
        Default::default(),
        None,
    )));

    let err = db
        .insert(
            &[TEST_LEAF, b"ct"],
            b"w",
            wrapped.clone(),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect_err("GROVE_V4 refuses a wrapped family element");
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");

    let v3 = &grovedb_version::version::v3::GROVE_V3;
    assert_eq!(v3.protocol_version, 3);
    let err = db
        .insert(&[TEST_LEAF, b"ct"], b"w", wrapped, None, None, v3)
        .unwrap()
        .expect_err("pre-V4 refuses a wrapped family element");
    assert!(matches!(err, Error::NotSupported(_)), "{err:?}");

    assert!(db
        .get_raw(
            [TEST_LEAF, b"ct"].as_ref().into(),
            b"w",
            None,
            grove_version
        )
        .unwrap()
        .is_err());
}

/// An item's declared referrer capacity is enforced on the live path: a
/// full target refuses another reference, an update may not lower the
/// capacity below the registered referrers, and raising it admits more.
#[test]
fn declared_capacity_is_enforced_on_live_registration_and_updates() {
    let grove_version = GroveVersion::latest();
    let db = make_test_grovedb(grove_version);
    db.insert(
        &[TEST_LEAF],
        b"target",
        Element::new_item_allowing_bidirectional_references_with_capacity(b"v".to_vec(), 1),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("target declaring one referrer");
    db.insert(
        &[TEST_LEAF],
        b"r1",
        sibling_bidi(b"target", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("the first referrer fits");

    let err = db
        .insert(
            &[TEST_LEAF],
            b"r2",
            sibling_bidi(b"target", true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect_err("the target is full");
    assert!(
        matches!(&err, Error::BidirectionalReferenceRule(msg) if msg.contains("full")),
        "{err:?}"
    );
    assert!(
        db.get_raw([TEST_LEAF].as_ref().into(), b"r2", None, grove_version)
            .unwrap()
            .is_err(),
        "a refused reference is not stored"
    );

    // Lowering the capacity below the registered referrer is refused …
    let err = db
        .insert(
            &[TEST_LEAF],
            b"target",
            Element::new_item_allowing_bidirectional_references_with_capacity(b"w".to_vec(), 0),
            flag_on(),
            None,
            grove_version,
        )
        .unwrap()
        .expect_err("one referrer does not fit a capacity of zero");
    assert!(
        matches!(err, Error::BidirectionalReferenceRule(_)),
        "{err:?}"
    );
    assert_eq!(
        db.get(&[TEST_LEAF], b"r1", None, grove_version)
            .unwrap()
            .unwrap()
            .as_item_bytes()
            .unwrap(),
        b"v",
        "the refused update changed nothing"
    );

    // … raising it propagates like any update and admits the second.
    db.insert(
        &[TEST_LEAF],
        b"target",
        Element::new_item_allowing_bidirectional_references_with_capacity(b"w".to_vec(), 3),
        flag_on(),
        None,
        grove_version,
    )
    .unwrap()
    .expect("raising the capacity");
    db.insert(
        &[TEST_LEAF],
        b"r2",
        sibling_bidi(b"target", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("the second referrer now fits");
    for referrer in [b"r1".as_ref(), b"r2"] {
        assert_eq!(
            db.get(&[TEST_LEAF], referrer, None, grove_version)
                .unwrap()
                .unwrap()
                .as_item_bytes()
                .unwrap(),
            b"w"
        );
    }
    // Public reads strip the referrer list but keep the declaration.
    let stored = db
        .get_raw([TEST_LEAF].as_ref().into(), b"target", None, grove_version)
        .unwrap()
        .unwrap();
    assert_eq!(stored.max_incoming_references(), Some(3));
    assert!(stored.backward_references().unwrap().is_empty());
    // A third referrer still fits the raised capacity, a fourth does not:
    // the two registrations survived the update.
    db.insert(
        &[TEST_LEAF],
        b"r3",
        sibling_bidi(b"target", true),
        None,
        None,
        grove_version,
    )
    .unwrap()
    .expect("the third referrer fits a capacity of three");
    assert!(db
        .insert(
            &[TEST_LEAF],
            b"r4",
            sibling_bidi(b"target", true),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .is_err());
    assert!(db
        .verify_grovedb(None, true, true, grove_version)
        .unwrap()
        .is_empty());
}
