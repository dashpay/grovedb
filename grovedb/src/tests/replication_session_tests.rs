//! Replication session round-trip tests

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use grovedb_version::version::GroveVersion;
    use tempfile::TempDir;

    use crate::{
        replication::CURRENT_STATE_SYNC_VERSION,
        tests::{make_empty_grovedb, make_test_grovedb, TempGroveDb, ANOTHER_TEST_LEAF, TEST_LEAF},
        Element, GroveDb,
    };

    /// Optional in-flight mutation of a non-Merk entry-replay page:
    /// `(more, aux, entries) -> (more, aux, entries)`. Used by tamper tests.
    type NonMerkPageMutator<'a> =
        &'a dyn Fn(bool, Vec<u8>, Vec<Vec<u8>>) -> (bool, Vec<u8>, Vec<Vec<u8>>);

    /// Optional in-flight mutation of one whole per-subtree chunk payload:
    /// `(tree_type, global_chunk_id, payload) -> payload`. Used by the
    /// indexed-tree tamper tests, which need to rewrite header pages and
    /// Merk chunks rather than entry-replay pages.
    type GlobalChunkMutator<'a> =
        &'a dyn Fn(grovedb_merk::tree_type::TreeType, &[u8], Vec<u8>) -> Vec<u8>;

    /// The single sync driver behind every test in this file: checkpoint the
    /// source (the standard replication pattern — the tutorial does the
    /// same), run the fetch/apply loop with the given subtree batch size
    /// and state sync protocol version, optionally mutating chunk payloads
    /// in flight, verify completion, and commit the session.
    fn run_sync_with_version(
        source: &TempGroveDb,
        grove_version: &GroveVersion,
        subtrees_batch_size: usize,
        mutate_page: Option<NonMerkPageMutator>,
        mutate_global: Option<GlobalChunkMutator>,
        version: u16,
    ) -> Result<TempGroveDb, crate::Error> {
        run_sync_with_version_and_mode(
            source,
            grove_version,
            subtrees_batch_size,
            mutate_page,
            mutate_global,
            version,
            crate::replication::RestoreCommitMode::Atomic,
        )
    }

    fn run_sync_with_version_and_mode(
        source: &TempGroveDb,
        grove_version: &GroveVersion,
        subtrees_batch_size: usize,
        mutate_page: Option<NonMerkPageMutator>,
        mutate_global: Option<GlobalChunkMutator>,
        version: u16,
        mode: crate::replication::RestoreCommitMode,
    ) -> Result<TempGroveDb, crate::Error> {
        use crate::replication::{
            non_merk_sync::{decode_non_merk_page, encode_non_merk_page, supports_entry_replay},
            utils::{decode_global_chunk_id, pack_nested_bytes, unpack_nested_bytes},
        };

        let checkpoint_dir = TempDir::new().expect("should create temp dir for checkpoint");
        let checkpoint_path = checkpoint_dir.path().join("checkpoint");
        source
            .create_checkpoint(&checkpoint_path)
            .expect("should create checkpoint");
        let checkpoint_db = GroveDb::open(&checkpoint_path).expect("should open checkpoint db");

        let app_hash = checkpoint_db
            .root_hash(None, grove_version)
            .unwrap()
            .expect("checkpoint root hash should be available");

        let dest = make_empty_grovedb();

        let mut session = dest.start_snapshot_syncing_with_mode(
            app_hash,
            subtrees_batch_size,
            version,
            mode,
            grove_version,
        )?;

        // Use a queue-based approach as shown in the tutorial
        let mut chunk_queue: VecDeque<Vec<u8>> = VecDeque::new();
        chunk_queue.push_back(app_hash.to_vec());

        while let Some(chunk_id) = chunk_queue.pop_front() {
            let mut chunk_data =
                checkpoint_db.fetch_chunk(chunk_id.as_slice(), None, version, grove_version)?;

            if mutate_page.is_some() || mutate_global.is_some() {
                // Mirror apply_chunk's unpacking to find the per-subtree
                // payloads and run them through the mutators.
                let global_ids: Vec<Vec<u8>> = if chunk_id.as_slice() == app_hash.as_slice() {
                    vec![chunk_id.clone()]
                } else {
                    unpack_nested_bytes(&chunk_id)?
                };
                let global_data = unpack_nested_bytes(&chunk_data)?;
                assert_eq!(global_ids.len(), global_data.len());
                let mut mutated_globals = Vec::with_capacity(global_data.len());
                for (gid, gdata) in global_ids.iter().zip(global_data) {
                    let (_, _, tree_type, _) = decode_global_chunk_id(gid, &app_hash)?;
                    let mut gdata = gdata;
                    if let Some(mutate) = mutate_page
                        && supports_entry_replay(tree_type)
                    {
                        let pages = unpack_nested_bytes(&gdata)?;
                        let mut mutated_pages = Vec::with_capacity(pages.len());
                        for page in pages {
                            let (more, aux, entries) = decode_non_merk_page(&page)?;
                            let (more, aux, entries) = mutate(more, aux, entries);
                            mutated_pages.push(encode_non_merk_page(more, aux, entries)?);
                        }
                        gdata = pack_nested_bytes(mutated_pages)?;
                    }
                    if let Some(mutate) = mutate_global {
                        gdata = mutate(tree_type, gid, gdata);
                    }
                    mutated_globals.push(gdata);
                }
                chunk_data = pack_nested_bytes(mutated_globals)?;
            }

            let more_ids =
                match session.apply_chunk(chunk_id.as_slice(), &chunk_data, version, grove_version)
                {
                    Ok(ids) => ids,
                    Err(err) => {
                        let committed_early = session.intermediate_commits() > 0;
                        // Rejection must leave the session unusable even if a
                        // caller ignores the original error and tries to commit.
                        assert!(
                            !session.is_sync_completed(),
                            "failed sync reports completion: {err}"
                        );
                        assert!(session
                            .apply_chunk(&chunk_id, &chunk_data, version, grove_version)
                            .is_err());
                        assert!(
                            dest.commit_session(session, grove_version).is_err(),
                            "failed sync committed: {err}"
                        );
                        if committed_early {
                            assert!(dest.has_incomplete_restore().unwrap());
                        } else {
                            assert_eq!(
                                dest.root_hash(None, grove_version).unwrap().unwrap(),
                                grovedb_merk::tree::hash::NULL_HASH
                            );
                        }
                        return Err(err);
                    }
                };

            chunk_queue.extend(more_ids);
        }

        if !session.is_sync_completed() {
            return Err(crate::Error::InternalError(
                "sync did not complete".to_string(),
            ));
        }

        let committed_early = session.intermediate_commits() > 0;
        if matches!(
            mode,
            crate::replication::RestoreCommitMode::Incremental {
                budget_bytes: 1,
                ..
            }
        ) {
            assert!(
                committed_early,
                "the one-byte-budget test must exercise intermediate commits"
            );
        }
        if let Err(err) = dest.commit_session(session, grove_version) {
            if committed_early {
                assert!(
                    dest.has_incomplete_restore().unwrap(),
                    "a failed final verification must preserve the incomplete marker"
                );
            } else {
                assert_eq!(
                    dest.root_hash(None, grove_version).unwrap().unwrap(),
                    grovedb_merk::tree::hash::NULL_HASH,
                    "a failed final verification must roll back atomic restore"
                );
            }
            return Err(err);
        }
        assert!(!dest.has_incomplete_restore().unwrap());
        Ok(dest)
    }

    /// [`run_sync_with_version`] at `CURRENT_STATE_SYNC_VERSION` without a
    /// global-chunk mutator.
    fn run_sync(
        source: &TempGroveDb,
        grove_version: &GroveVersion,
        subtrees_batch_size: usize,
        mutate_page: Option<NonMerkPageMutator>,
    ) -> Result<TempGroveDb, crate::Error> {
        run_sync_with_version(
            source,
            grove_version,
            subtrees_batch_size,
            mutate_page,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
    }

    /// Helper: perform a full state sync from source to destination,
    /// panicking on any error.
    ///
    /// Returns the destination TempGroveDb after committing the session.
    fn sync_source_to_destination(
        source: &TempGroveDb,
        grove_version: &GroveVersion,
    ) -> TempGroveDb {
        run_sync(source, grove_version, 64, None).expect("state sync should succeed")
    }

    #[test]
    fn state_sync_wrapped_reference_targets_round_trip() {
        use crate::{
            batch::QualifiedGroveDbOp, reference_path::ReferencePathType::SiblingReference,
            replication::RestoreCommitMode,
        };

        let version = GroveVersion::latest();
        for terminal in [
            Element::new_item(b"value".to_vec()),
            Element::new_sum_item(11),
            Element::new_item_with_sum_item(b"value".to_vec(), 11),
        ] {
            let source = make_empty_grovedb();
            source
                .insert(
                    &[] as &[&[u8]],
                    b"ct",
                    Element::empty_count_sum_tree(),
                    None,
                    None,
                    version,
                )
                .unwrap()
                .unwrap();
            let target = Element::new_non_counted(terminal.clone()).unwrap();
            let batch_ref = Element::new_reference(SiblingReference(b"target".to_vec()));
            let chain = Element::new_non_counted(Element::new_reference_with_sum_item(
                SiblingReference(b"batch_ref".to_vec()),
                7,
            ))
            .unwrap();
            // The target and both references are written together, exercising
            // batch resolution through a wrapped ReferenceWithSumItem as well.
            source
                .apply_batch(
                    vec![
                        QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"target".to_vec(),
                            target.clone(),
                        ),
                        QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"batch_ref".to_vec(),
                            batch_ref,
                        ),
                        QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"chain".to_vec(),
                            chain.clone(),
                        ),
                    ],
                    None,
                    None,
                    version,
                )
                .unwrap()
                .unwrap();
            // Cover both paths for already-persisted batch targets: a one-hop
            // stored-hash lookup and resolution through an intermediate ref.
            source
                .apply_batch(
                    vec![
                        QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"one_hop".to_vec(),
                            Element::new_reference_with_hops(
                                SiblingReference(b"target".to_vec()),
                                Some(1),
                            ),
                        ),
                        QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"persisted_chain".to_vec(),
                            Element::new_reference(SiblingReference(b"chain".to_vec())),
                        ),
                    ],
                    None,
                    None,
                    version,
                )
                .unwrap()
                .unwrap();
            // Direct inserts strip the terminal wrapper before hashing. These
            // references must keep working alongside the batch-created ones.
            source
                .insert(
                    [b"ct"].as_ref(),
                    b"direct_ref",
                    Element::new_reference(SiblingReference(b"chain".to_vec())),
                    None,
                    None,
                    version,
                )
                .unwrap()
                .unwrap();

            for mode in [
                RestoreCommitMode::Atomic,
                RestoreCommitMode::Incremental {
                    budget_bytes: 1,
                    max_subtrees_in_flight: 1,
                },
            ] {
                let dest = run_sync_with_version_and_mode(
                    &source,
                    version,
                    1,
                    None,
                    None,
                    CURRENT_STATE_SYNC_VERSION,
                    mode,
                )
                .expect("wrapped reference targets must sync");
                assert_eq!(
                    source.root_hash(None, version).unwrap().unwrap(),
                    dest.root_hash(None, version).unwrap().unwrap()
                );
                assert_eq!(
                    dest.get_raw([b"ct"].as_ref().into(), b"target", None, version)
                        .unwrap()
                        .unwrap(),
                    target
                );
                assert_eq!(
                    dest.get_raw([b"ct"].as_ref().into(), b"chain", None, version)
                        .unwrap()
                        .unwrap(),
                    chain
                );
                for key in [
                    b"batch_ref".as_slice(),
                    b"chain",
                    b"one_hop",
                    b"persisted_chain",
                    b"direct_ref",
                ] {
                    assert_eq!(
                        dest.get([b"ct"].as_ref(), key, None, version)
                            .unwrap()
                            .unwrap(),
                        terminal
                    );
                }
            }
        }
    }

    #[test]
    fn state_sync_forged_reference_to_wrapped_target_is_rejected() {
        use crate::{
            batch::QualifiedGroveDbOp,
            reference_path::ReferencePathType::SiblingReference,
            replication::{
                utils::{decode_vec_ops, encode_vec_ops, pack_nested_bytes, unpack_nested_bytes},
                RestoreCommitMode,
            },
        };
        use grovedb_merk::{
            proofs::{Node, Op},
            tree_type::TreeType,
        };
        use std::cell::Cell;

        let version = GroveVersion::latest();
        for direct_insert in [false, true] {
            let source = make_empty_grovedb();
            source
                .insert(
                    &[] as &[&[u8]],
                    b"ct",
                    Element::empty_count_sum_tree(),
                    None,
                    None,
                    version,
                )
                .unwrap()
                .unwrap();
            for (key, value) in [
                (b"target".as_slice(), b"value".as_slice()),
                (b"other", b"wrong"),
            ] {
                source
                    .insert(
                        [b"ct"].as_ref(),
                        key,
                        Element::new_non_counted(Element::new_item(value.to_vec())).unwrap(),
                        None,
                        None,
                        version,
                    )
                    .unwrap()
                    .unwrap();
            }
            let reference = Element::new_reference(SiblingReference(b"target".to_vec()));
            if direct_insert {
                source
                    .insert([b"ct"].as_ref(), b"ref", reference, None, None, version)
                    .unwrap()
                    .unwrap();
            } else {
                source
                    .apply_batch(
                        vec![QualifiedGroveDbOp::insert_or_replace_op(
                            vec![b"ct".to_vec()],
                            b"ref".to_vec(),
                            reference,
                        )],
                        None,
                        None,
                        version,
                    )
                    .unwrap()
                    .unwrap();
            }
            for mode in [
                RestoreCommitMode::Atomic,
                RestoreCommitMode::Incremental {
                    budget_bytes: 1,
                    max_subtrees_in_flight: 1,
                },
            ] {
                let mutated = Cell::new(false);
                let error = run_sync_with_version_and_mode(
                    &source,
                    version,
                    1,
                    None,
                    Some(&|tree_type, _, payload| {
                        if tree_type != TreeType::CountSumTree {
                            return payload;
                        }
                        let chunks = unpack_nested_bytes(&payload)
                            .unwrap()
                            .into_iter()
                            .map(|chunk| {
                                let ops = decode_vec_ops(&chunk)
                                    .unwrap()
                                    .into_iter()
                                    .map(|op| match op {
                                        Op::Push(Node::KVValueHashFeatureType(
                                            key,
                                            _,
                                            hash,
                                            feature,
                                        )) if key == b"ref" => {
                                            mutated.set(true);
                                            let forged = Element::new_reference(SiblingReference(
                                                b"other".to_vec(),
                                            ));
                                            Op::Push(Node::KVValueHashFeatureType(
                                                key,
                                                forged.serialize(version).unwrap(),
                                                hash,
                                                feature,
                                            ))
                                        }
                                        other => other,
                                    })
                                    .collect();
                                encode_vec_ops(ops).unwrap()
                            })
                            .collect();
                        pack_nested_bytes(chunks).unwrap()
                    }),
                    CURRENT_STATE_SYNC_VERSION,
                    mode,
                )
                .err()
                .expect("forged reference cannot commit");
                assert!(mutated.get());
                assert!(
                    format!("{error}").contains("value hash mismatch"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn state_sync_legacy_empty_aggregate_trees_round_trip_after_upgrade() {
        use crate::replication::RestoreCommitMode;
        use grovedb_version::version::{v1::GROVE_V1, v2::GROVE_V2};

        for write_version in [&GROVE_V1, &GROVE_V2] {
            let source = make_empty_grovedb();
            for (key, element) in [
                (b"cs".as_slice(), Element::empty_count_sum_tree()),
                (b"pc", Element::empty_provable_count_tree()),
                (b"pcs", Element::empty_provable_count_sum_tree()),
            ] {
                source
                    .insert(&[] as &[&[u8]], key, element, None, None, write_version)
                    .unwrap()
                    .unwrap();
            }
            // Unchanged legacy entries retain their plain value hash after
            // upgrading: the restore version cannot identify their encoding.
            for read_version in [write_version, GroveVersion::latest()] {
                for mode in [
                    RestoreCommitMode::Atomic,
                    RestoreCommitMode::Incremental {
                        budget_bytes: 1,
                        max_subtrees_in_flight: 1,
                    },
                ] {
                    let dest = run_sync_with_version_and_mode(
                        &source,
                        read_version,
                        1,
                        None,
                        None,
                        CURRENT_STATE_SYNC_VERSION,
                        mode,
                    )
                    .expect("legacy empty trees must sync");
                    assert_eq!(
                        source.root_hash(None, read_version).unwrap().unwrap(),
                        dest.root_hash(None, read_version).unwrap().unwrap()
                    );
                    for key in [b"cs".as_slice(), b"pc", b"pcs"] {
                        assert_eq!(
                            source
                                .get_raw((&[] as &[&[u8]]).into(), key, None, read_version)
                                .unwrap()
                                .unwrap(),
                            dest.get_raw((&[] as &[&[u8]]).into(), key, None, read_version)
                                .unwrap()
                                .unwrap()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn state_sync_populated_legacy_aggregate_trees_reject_empty_payloads() {
        use crate::replication::{utils::pack_nested_bytes, RestoreCommitMode};
        use grovedb_merk::tree_type::TreeType;
        use grovedb_version::version::v2::GROVE_V2;
        use std::cell::Cell;

        for element in [
            Element::empty_count_sum_tree(),
            Element::empty_provable_count_tree(),
            Element::empty_provable_count_sum_tree(),
        ] {
            let source = make_empty_grovedb();
            source
                .insert(&[] as &[&[u8]], b"ct", element, None, None, &GROVE_V2)
                .unwrap()
                .unwrap();
            source
                .insert(
                    [b"ct"].as_ref(),
                    b"item",
                    Element::new_item(b"value".to_vec()),
                    None,
                    None,
                    &GROVE_V2,
                )
                .unwrap()
                .unwrap();
            for mode in [
                RestoreCommitMode::Atomic,
                RestoreCommitMode::Incremental {
                    budget_bytes: 1,
                    max_subtrees_in_flight: 1,
                },
            ] {
                let mutated = Cell::new(false);
                let error = run_sync_with_version_and_mode(
                    &source,
                    GroveVersion::latest(),
                    1,
                    None,
                    Some(&|tree_type, _, payload| {
                        if tree_type != TreeType::NormalTree {
                            mutated.set(true);
                            pack_nested_bytes(vec![vec![]]).unwrap()
                        } else {
                            payload
                        }
                    }),
                    CURRENT_STATE_SYNC_VERSION,
                    mode,
                )
                .err()
                .expect("populated trees cannot be omitted");
                assert!(mutated.get());
                assert!(
                    format!("{error}").contains("empty payload for a subtree"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn start_snapshot_syncing_returns_session() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Insert an item so the tree is non-trivial
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"key1",
                Element::new_item(b"value1".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert item into source");

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let dest = make_empty_grovedb();
        let session = dest
            .start_snapshot_syncing(app_hash, 10, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("start_snapshot_syncing should return a session");

        // The session should not be completed yet (no chunks applied)
        assert!(
            !session.is_sync_completed(),
            "session should not be completed immediately after creation"
        );
    }

    #[test]
    fn start_snapshot_syncing_zero_batch_size_error() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let dest = make_empty_grovedb();
        let result =
            dest.start_snapshot_syncing(app_hash, 0, CURRENT_STATE_SYNC_VERSION, grove_version);

        let err = result
            .err()
            .expect("start_snapshot_syncing with batch_size=0 should return an error");
        let err_msg = format!("{:?}", err);
        assert!(
            err_msg.contains("zero"),
            "error message should mention zero, got: {}",
            err_msg
        );
    }

    #[test]
    fn start_snapshot_syncing_unsupported_version_error() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let dest = make_empty_grovedb();
        // Use version 0, which is not CURRENT_STATE_SYNC_VERSION (1)
        let err = dest
            .start_snapshot_syncing(app_hash, 10, 0, grove_version)
            .err()
            .expect("start_snapshot_syncing with unsupported version should return an error");
        let err_msg = format!("{:?}", err);
        assert!(
            err_msg.contains("Unsupported"),
            "error message should mention unsupported version, got: {}",
            err_msg
        );
    }

    #[test]
    fn full_round_trip_single_tree() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Insert several items into a single subtree
        for i in 0..5u8 {
            let key = format!("key{}", i);
            let value = format!("value{}", i);
            source
                .insert(
                    [TEST_LEAF].as_ref(),
                    key.as_bytes(),
                    Element::new_item(value.into_bytes()),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("should insert item into source");
        }

        let source_root_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source root hash");

        let dest = sync_source_to_destination(&source, grove_version);

        let dest_root_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get destination root hash");

        assert_eq!(
            source_root_hash, dest_root_hash,
            "destination root hash should match source after full sync"
        );
    }

    #[test]
    fn full_round_trip_nested_trees() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Create nested tree structure:
        //   root -> test_leaf -> inner_tree -> items
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"inner_tree",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert inner tree");

        source
            .insert(
                [TEST_LEAF, b"inner_tree"].as_ref(),
                b"nested_key1",
                Element::new_item(b"nested_value1".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert nested item 1");

        source
            .insert(
                [TEST_LEAF, b"inner_tree"].as_ref(),
                b"nested_key2",
                Element::new_item(b"nested_value2".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert nested item 2");

        // Also insert items in another_test_leaf
        source
            .insert(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"other_key",
                Element::new_item(b"other_value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert item in another test leaf");

        let source_root_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source root hash");

        let dest = sync_source_to_destination(&source, grove_version);

        let dest_root_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get destination root hash");

        assert_eq!(
            source_root_hash, dest_root_hash,
            "destination root hash should match source after syncing nested trees"
        );

        // Verify nested items are readable in destination
        let elem1 = dest
            .get(
                [TEST_LEAF, b"inner_tree"].as_ref(),
                b"nested_key1",
                None,
                grove_version,
            )
            .unwrap()
            .expect("should read nested_key1 from destination");
        assert_eq!(
            elem1,
            Element::new_item(b"nested_value1".to_vec()),
            "nested_key1 value should match"
        );

        let elem2 = dest
            .get(
                [TEST_LEAF, b"inner_tree"].as_ref(),
                b"nested_key2",
                None,
                grove_version,
            )
            .unwrap()
            .expect("should read nested_key2 from destination");
        assert_eq!(
            elem2,
            Element::new_item(b"nested_value2".to_vec()),
            "nested_key2 value should match"
        );

        let other_elem = dest
            .get(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"other_key",
                None,
                grove_version,
            )
            .unwrap()
            .expect("should read other_key from destination");
        assert_eq!(
            other_elem,
            Element::new_item(b"other_value".to_vec()),
            "other_key value should match"
        );
    }

    #[test]
    fn apply_chunk_wrong_version_error() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"key1",
                Element::new_item(b"value1".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert item");

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let dest = make_empty_grovedb();
        let mut session = dest
            .start_snapshot_syncing(app_hash, 10, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should start snapshot syncing");

        let root_chunk_data = source
            .fetch_chunk(&app_hash, None, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should fetch root chunk");

        // Apply chunk with wrong version (version 0 instead of 1)
        let result = session.apply_chunk(
            &app_hash,
            &root_chunk_data,
            0, // wrong version
            grove_version,
        );

        assert!(
            result.is_err(),
            "apply_chunk with wrong version should return an error"
        );
        let err = result.unwrap_err();
        let err_msg = format!("{:?}", err);
        assert!(
            err_msg.contains("Unsupported"),
            "error message should mention unsupported version, got: {}",
            err_msg
        );
    }

    #[test]
    fn is_sync_completed_transitions() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Insert a single item to keep the tree small
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"key1",
                Element::new_item(b"value1".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert item");

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let dest = make_empty_grovedb();
        let mut session = dest
            .start_snapshot_syncing(app_hash, 64, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should start snapshot syncing");

        // Initially, sync should NOT be completed
        assert!(
            !session.is_sync_completed(),
            "sync should not be completed before any chunks are applied"
        );

        // Fetch and apply root chunk
        let root_chunk_data = source
            .fetch_chunk(&app_hash, None, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should fetch root chunk");

        let mut next_chunk_ids = session
            .apply_chunk(
                &app_hash,
                &root_chunk_data,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect("should apply root chunk");

        // Continue applying all remaining chunks
        while !next_chunk_ids.is_empty() {
            let mut new_next_chunk_ids: Vec<Vec<u8>> = Vec::new();
            for packed_chunk_id in &next_chunk_ids {
                let chunk_data = source
                    .fetch_chunk(
                        packed_chunk_id,
                        None,
                        CURRENT_STATE_SYNC_VERSION,
                        grove_version,
                    )
                    .expect("should fetch chunk");

                let more_ids = session
                    .apply_chunk(
                        packed_chunk_id,
                        &chunk_data,
                        CURRENT_STATE_SYNC_VERSION,
                        grove_version,
                    )
                    .expect("should apply chunk");

                new_next_chunk_ids.extend(more_ids);
            }
            next_chunk_ids = new_next_chunk_ids;
        }

        // After all chunks applied, sync should be completed
        assert!(
            session.is_sync_completed(),
            "sync should be completed after all chunks are applied"
        );
    }

    #[test]
    fn commit_session_destination_readable() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Build a meaningful data set in source
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"alpha",
                Element::new_item(b"alpha_value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert alpha");

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"beta",
                Element::new_item(b"beta_value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert beta");

        source
            .insert(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"gamma",
                Element::new_item(b"gamma_value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert gamma");

        // Create a nested subtree with items
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"sub",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert subtree");

        source
            .insert(
                [TEST_LEAF, b"sub"].as_ref(),
                b"delta",
                Element::new_item(b"delta_value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert delta in subtree");

        // Perform full sync
        let dest = sync_source_to_destination(&source, grove_version);

        // Verify every item is readable and correct in the destination
        let alpha = dest
            .get([TEST_LEAF].as_ref(), b"alpha", None, grove_version)
            .unwrap()
            .expect("should read alpha from destination");
        assert_eq!(
            alpha,
            Element::new_item(b"alpha_value".to_vec()),
            "alpha value should match"
        );

        let beta = dest
            .get([TEST_LEAF].as_ref(), b"beta", None, grove_version)
            .unwrap()
            .expect("should read beta from destination");
        assert_eq!(
            beta,
            Element::new_item(b"beta_value".to_vec()),
            "beta value should match"
        );

        let gamma = dest
            .get([ANOTHER_TEST_LEAF].as_ref(), b"gamma", None, grove_version)
            .unwrap()
            .expect("should read gamma from destination");
        assert_eq!(
            gamma,
            Element::new_item(b"gamma_value".to_vec()),
            "gamma value should match"
        );

        let delta = dest
            .get([TEST_LEAF, b"sub"].as_ref(), b"delta", None, grove_version)
            .unwrap()
            .expect("should read delta from destination");
        assert_eq!(
            delta,
            Element::new_item(b"delta_value".to_vec()),
            "delta value should match"
        );

        // Root hashes should match
        let source_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source root hash");
        let dest_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get destination root hash");
        assert_eq!(
            source_hash, dest_hash,
            "root hashes should match after commit"
        );
    }

    /// Atomicity across discovery batches (issue #775): with a batch size
    /// of 1, earlier subtrees complete (and cross a batch boundary) before
    /// a later chunk fails. Nothing may be persisted by the failed sync —
    /// every restored subtree must stay inside the session transaction and
    /// roll back when the session is dropped.
    #[test]
    fn failed_chunk_after_batched_sync_rolls_back_all_restored_subtrees() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"sub",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert subtree");
        source
            .insert(
                [TEST_LEAF, b"sub"].as_ref(),
                b"nested",
                Element::new_item(b"value".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert nested item");

        let source_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source hash");

        let dest = make_empty_grovedb();
        let empty_dest_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get empty destination hash");
        let mut session = dest
            .start_snapshot_syncing(source_hash, 1, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should start snapshot syncing");

        let root_chunk_data = source
            .fetch_chunk(
                source_hash.as_slice(),
                None,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect("should fetch root chunk");
        let next_chunk_ids = session
            .apply_chunk(
                source_hash.as_slice(),
                &root_chunk_data,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect("should apply root chunk");
        assert!(
            !next_chunk_ids.is_empty(),
            "root chunk should discover child subtree chunks"
        );

        // Even before the failure, nothing of the root subtree may be
        // visible outside the session transaction.
        assert_eq!(
            dest.root_hash(None, grove_version)
                .unwrap()
                .expect("should get destination hash mid-sync"),
            empty_dest_hash,
            "in-flight sync must not persist restored subtrees"
        );

        let next_chunk_id = next_chunk_ids.first().expect("expected next chunk id");
        let mut corrupt_chunk_data = source
            .fetch_chunk(
                next_chunk_id.as_slice(),
                None,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect("should fetch child chunk");
        let last_byte = corrupt_chunk_data
            .last_mut()
            .expect("chunk data should not be empty");
        *last_byte ^= 0xFF;

        let err = session
            .apply_chunk(
                next_chunk_id.as_slice(),
                &corrupt_chunk_data,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect_err("corrupt child chunk should fail");
        let err_msg = format!("{err:?}");
        assert!(
            err_msg.contains("Unable to finalize Merk")
                || err_msg.contains("Unable to process incoming chunk")
                || err_msg.contains("Unable to decode incoming chunk")
                || err_msg.contains("Corrupted"),
            "unexpected error: {err:?}"
        );
        drop(session);
        assert_eq!(
            dest.root_hash(None, grove_version)
                .unwrap()
                .expect("should get destination hash after failed sync"),
            empty_dest_hash,
            "failed sync must not persist any restored subtree"
        );
    }

    #[test]
    fn sync_with_empty_subtree_succeeds() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Insert a subtree with no items — it will be genuinely empty
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"empty_child",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert empty subtree");

        // Also insert a non-empty sibling so the tree is non-trivial
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"item",
                Element::new_item(b"val".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert item");

        // Full sync should succeed (exercises the is_subtree_empty path)
        let dest = sync_source_to_destination(&source, grove_version);

        let source_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source hash");
        let dest_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get dest hash");
        assert_eq!(source_hash, dest_hash);
    }

    /// A grove holding `ProvableCountProvableBigSumTree`s: one with children
    /// totalling past the `i64` range (sum items, a reference with a sum, a
    /// nested wide tree), an empty one, and one wrapped in `NotSummed` under
    /// a `BigSumTree`.
    fn source_with_big_sum_trees(grove_version: &GroveVersion) -> TempGroveDb {
        use crate::reference_path::ReferencePathType;

        let source = make_test_grovedb(grove_version);
        let insert = |path: &[&[u8]], key: &[u8], element: Element| {
            source
                .insert(path, key, element, None, None, grove_version)
                .unwrap()
                .expect("should insert");
        };

        insert(
            &[TEST_LEAF],
            b"big",
            Element::empty_provable_count_provable_big_sum_tree(),
        );
        for index in 0u8..40 {
            insert(
                &[TEST_LEAF, b"big"],
                &[index],
                Element::new_sum_item(i64::MAX - i64::from(index)),
            );
        }
        insert(
            &[TEST_LEAF],
            b"target",
            Element::new_item(b"referenced".to_vec()),
        );
        insert(
            &[TEST_LEAF, b"big"],
            b"reference",
            Element::new_reference_with_sum_item(
                ReferencePathType::AbsolutePathReference(vec![
                    TEST_LEAF.to_vec(),
                    b"target".to_vec(),
                ]),
                i64::MAX,
            ),
        );
        insert(
            &[TEST_LEAF, b"big"],
            b"nested",
            Element::empty_provable_count_provable_big_sum_tree(),
        );
        for index in 0u8..10 {
            insert(
                &[TEST_LEAF, b"big", b"nested"],
                &[index],
                Element::new_sum_item(i64::MIN + i64::from(index)),
            );
        }
        insert(
            &[TEST_LEAF],
            b"empty_big",
            Element::empty_provable_count_provable_big_sum_tree(),
        );

        insert(
            &[ANOTHER_TEST_LEAF],
            b"big_sum",
            Element::empty_big_sum_tree(),
        );
        insert(
            &[ANOTHER_TEST_LEAF, b"big_sum"],
            b"hidden",
            Element::new_not_summed(Element::empty_provable_count_provable_big_sum_tree())
                .expect("a sum-bearing tree can be not summed"),
        );
        insert(
            &[ANOTHER_TEST_LEAF, b"big_sum", b"hidden"],
            b"a",
            Element::new_sum_item(i64::MAX),
        );
        source
    }

    /// State sync restores `ProvableCountProvableBigSumTree`s to the source's
    /// root hash, with their counts and 128-bit sums, whether the subtrees
    /// are fetched many per request or one at a time.
    #[test]
    fn state_sync_provable_count_provable_big_sum_trees_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = source_with_big_sum_trees(grove_version);
        let source_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source hash");

        for subtrees_batch_size in [64, 1] {
            let dest = run_sync(&source, grove_version, subtrees_batch_size, None)
                .expect("state sync should succeed");
            assert_eq!(
                dest.root_hash(None, grove_version)
                    .unwrap()
                    .expect("should get dest hash"),
                source_hash
            );
            for (path, key) in [
                (vec![TEST_LEAF], b"big".as_slice()),
                (vec![TEST_LEAF, b"big".as_slice()], b"nested".as_slice()),
                (vec![TEST_LEAF], b"empty_big".as_slice()),
                (
                    vec![ANOTHER_TEST_LEAF, b"big_sum".as_slice()],
                    b"hidden".as_slice(),
                ),
            ] {
                let restored = dest
                    .get(path.as_slice(), key, None, grove_version)
                    .unwrap()
                    .expect("should get the restored tree");
                let original = source
                    .get(path.as_slice(), key, None, grove_version)
                    .unwrap()
                    .expect("should get the source tree");
                assert_eq!(restored, original);
                assert!(restored.is_provable_count_provable_big_sum_tree());
            }
            let (count, sum) = dest
                .get([TEST_LEAF].as_ref(), b"big", None, grove_version)
                .unwrap()
                .expect("should get the restored tree")
                .as_provable_count_provable_big_sum_tree_value()
                .expect("the tree's count and sum");
            assert_eq!(count, 51);
            assert!(sum > i128::from(i64::MAX));
            let issues = dest
                .verify_grovedb(None, true, false, grove_version)
                .expect("should verify the restored database");
            assert!(issues.is_empty(), "unexpected issues: {issues:?}");
        }
    }

    /// A chunk of a `ProvableCountProvableBigSumTree` altered in flight is
    /// refused: the sync does not complete.
    #[test]
    fn state_sync_refuses_an_altered_provable_count_provable_big_sum_tree_chunk() {
        let grove_version = GroveVersion::latest();
        let source = source_with_big_sum_trees(grove_version);

        let altered = std::cell::Cell::new(0u32);
        let result = run_sync_with_version(
            &source,
            grove_version,
            1,
            None,
            Some(&|tree_type, _, mut payload: Vec<u8>| {
                if tree_type == grovedb_merk::tree_type::TreeType::ProvableCountProvableBigSumTree
                    && let Some(last) = payload.last_mut()
                {
                    *last ^= 0xFF;
                    altered.set(altered.get() + 1);
                }
                payload
            }),
            CURRENT_STATE_SYNC_VERSION,
        );
        assert!(altered.get() > 0, "a wide tree chunk must have been served");
        assert!(result.is_err(), "an altered chunk must fail the sync");
    }

    /// The other end of the empty-payload check: an entirely empty grove
    /// is the one case where the ROOT subtree legitimately answers with
    /// no chunk at all. Its restorer carries the `app_hash` directly
    /// rather than a parent binding, so the empty-tree commitment it must
    /// match is the bare `NULL_HASH` — a case the ordinary
    /// `combine_hash(H(element), NULL_HASH)` form would reject.
    #[test]
    fn sync_of_an_entirely_empty_grove_succeeds() {
        let grove_version = GroveVersion::latest();
        let source = make_empty_grovedb();
        let dest = run_sync(&source, grove_version, 64, None).expect("empty grove should sync");

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
    }

    /// Byzantine-source coverage for the empty-payload path.
    ///
    /// An empty per-subtree payload is the honest wire signal for a
    /// subtree that really is empty: the source finds `is_empty_tree()`
    /// and sends no chunk. Nothing is applied for it, so no chunk is ever
    /// verified against the hash the parent committed to.
    ///
    /// A source that answers "empty" for a POPULATED subtree must
    /// therefore be rejected right at completion. Nothing downstream can
    /// catch it: the restored Merk's root hash is NULL either way, and
    /// the final GroveDB root-hash check cannot see it — the parent Merk
    /// already stores the source-committed combined child hash, and the
    /// root hash is never re-derived from the child's actual contents.
    /// Left unchecked, a byzantine source silently nulls out any subtree
    /// (and everything below it) and still commits a "verified" restore.
    #[test]
    fn state_sync_empty_payload_for_a_populated_subtree_is_rejected() {
        use grovedb_storage::rocksdb_storage::RocksDbStorage;

        use crate::replication::utils::{
            decode_global_chunk_id, pack_nested_bytes, unpack_nested_bytes,
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"child",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert child subtree");
        for i in 0..8u32 {
            source
                .insert(
                    [TEST_LEAF, b"child"].as_ref(),
                    &i.to_be_bytes(),
                    Element::new_item(vec![i as u8; 32]),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("should insert item into child");
        }
        // A grandchild, so a successful hollowing-out would also erase a
        // whole branch rather than a single subtree's leaves.
        source
            .insert(
                [TEST_LEAF, b"child"].as_ref(),
                b"grandchild",
                Element::empty_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("should insert grandchild subtree");

        let source_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get source hash");

        // The subtree the byzantine source will claim is empty.
        let victim_path: &[&[u8]] = &[TEST_LEAF, b"child"];
        let victim_prefix = RocksDbStorage::build_prefix(victim_path.into()).unwrap();

        let dest = make_empty_grovedb();
        let empty_dest_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get empty destination hash");
        let mut session = dest
            .start_snapshot_syncing(source_hash, 64, CURRENT_STATE_SYNC_VERSION, grove_version)
            .expect("should start snapshot syncing");

        let mut chunk_queue: VecDeque<Vec<u8>> = VecDeque::new();
        chunk_queue.push_back(source_hash.to_vec());

        let mut hollowed_out = false;
        let mut apply_error = None;
        while let Some(chunk_id) = chunk_queue.pop_front() {
            let chunk_data = source
                .fetch_chunk(
                    chunk_id.as_slice(),
                    None,
                    CURRENT_STATE_SYNC_VERSION,
                    grove_version,
                )
                .expect("should fetch chunk");

            // Replace the victim's payload with exactly what the source
            // emits for a genuinely empty Merk: one empty local chunk.
            let global_ids: Vec<Vec<u8>> = if chunk_id.as_slice() == source_hash.as_slice() {
                vec![chunk_id.clone()]
            } else {
                unpack_nested_bytes(&chunk_id).expect("should unpack chunk ids")
            };
            let global_data =
                unpack_nested_bytes(&chunk_data).expect("should unpack chunk payloads");
            assert_eq!(global_ids.len(), global_data.len());
            let mut mutated = Vec::with_capacity(global_data.len());
            for (gid, gdata) in global_ids.iter().zip(global_data) {
                let (prefix, ..) =
                    decode_global_chunk_id(gid, &source_hash).expect("should decode chunk id");
                if prefix == victim_prefix {
                    hollowed_out = true;
                    mutated.push(pack_nested_bytes(vec![vec![]]).expect("should pack empty chunk"));
                } else {
                    mutated.push(gdata);
                }
            }
            let chunk_data = pack_nested_bytes(mutated).expect("should repack payloads");

            match session.apply_chunk(
                chunk_id.as_slice(),
                &chunk_data,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            ) {
                Ok(more_ids) => chunk_queue.extend(more_ids),
                Err(e) => {
                    apply_error = Some(e);
                    break;
                }
            }
        }

        assert!(
            hollowed_out,
            "the test never reached the victim subtree, so it proves nothing"
        );
        let err = apply_error.expect(
            "an empty payload for a populated subtree must be rejected while applying chunks",
        );
        assert!(
            format!("{err}").contains("empty payload for a subtree"),
            "unexpected error: {err}"
        );

        assert!(
            !session.is_sync_completed(),
            "rejected subtree must keep the sync incomplete"
        );
        assert!(
            dest.commit_session(session, grove_version).is_err(),
            "rejected subtree must prevent commit"
        );
        assert_eq!(
            dest.root_hash(None, grove_version)
                .unwrap()
                .expect("should get destination hash after the rejected sync"),
            empty_dest_hash,
            "a rejected sync must leave the destination untouched"
        );
    }

    #[test]
    fn is_sync_completed_returns_false_before_any_sync() {
        let dest = make_empty_grovedb();
        let session = crate::replication::MultiStateSyncSession::new(
            &dest,
            [0u8; 32],
            64,
            CURRENT_STATE_SYNC_VERSION,
            crate::replication::RestoreCommitMode::Atomic,
        );
        assert!(
            !session.is_sync_completed(),
            "is_sync_completed should return false when no sync has ever started"
        );
    }

    #[test]
    fn fetch_chunk_unsupported_version_error() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("should get root hash");

        let result = source.fetch_chunk(
            &app_hash,
            None,
            0, // unsupported version
            grove_version,
        );

        assert!(
            result.is_err(),
            "fetch_chunk with unsupported version should return an error"
        );
        let err = result.unwrap_err();
        let err_msg = format!("{:?}", err);
        assert!(
            err_msg.contains("Unsupported"),
            "error message should mention unsupported version, got: {}",
            err_msg
        );
    }

    #[test]
    fn commit_session_rejects_incomplete_session() {
        let grove_version = GroveVersion::latest();
        let dest = make_empty_grovedb();

        // Create a session that has never synced any chunks
        let session = crate::replication::MultiStateSyncSession::new(
            &dest,
            [0xAB; 32],
            64,
            CURRENT_STATE_SYNC_VERSION,
            crate::replication::RestoreCommitMode::Atomic,
        );

        // commit() should reject because the session is incomplete
        let err = dest
            .commit_session(session, grove_version)
            .expect_err("commit should fail for incomplete session");
        match err {
            crate::Error::CorruptedData(message) => assert!(
                message.contains("incomplete"),
                "error should mention incomplete, got: {}",
                message
            ),
            other => panic!("expected CorruptedData, got: {:?}", other),
        }
    }

    fn assert_not_supported_append_only(err: &crate::Error, context: &str) {
        let msg = format!("{err:?}");
        assert!(
            matches!(err, crate::Error::NotSupported(_)),
            "{context}: expected Error::NotSupported, got: {msg}"
        );
        assert!(
            msg.contains("append-only"),
            "{context}: error should mention append-only trees, got: {msg}"
        );
    }

    /// Full state-sync round trip for a POPULATED CommitmentTree (issue
    /// #785, Phase 1). Uses chunk_power 2 (epoch of 4) with 6 notes so the
    /// payload spans a compacted chunk blob AND the current buffer, plus
    /// the Sinsemilla frontier.
    #[test]
    fn state_sync_populated_commitment_tree_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        // A sibling item so the parent subtree holds mixed content.
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"sibling",
                Element::new_item(b"item next to the ct".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert sibling item");

        for i in 1u8..=6 {
            source
                .commitment_tree_insert_raw(
                    [TEST_LEAF].as_ref(),
                    b"ct",
                    [i; 32],
                    [i.wrapping_add(100); 32],
                    [i.wrapping_add(200); 32],
                    vec![i; 216],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert commitment tree note");
        }

        let source_root_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("source root hash");
        let source_anchor = source
            .commitment_tree_anchor([TEST_LEAF].as_ref(), b"ct", None, grove_version)
            .unwrap()
            .expect("source anchor");

        let dest = sync_source_to_destination(&source, grove_version);

        let dest_root_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("dest root hash");
        assert_eq!(source_root_hash, dest_root_hash, "app hash must match");

        // The anchor (recomputed from the transferred frontier) matches.
        let dest_anchor = dest
            .commitment_tree_anchor([TEST_LEAF].as_ref(), b"ct", None, grove_version)
            .unwrap()
            .expect("dest anchor must be readable");
        assert_eq!(source_anchor, dest_anchor, "anchor must match");

        // Every note value survives, both in the compacted chunk (positions
        // 0..4) and in the buffer (positions 4..6).
        for pos in 0u64..6 {
            let source_value = source
                .commitment_tree_get_value([TEST_LEAF].as_ref(), b"ct", pos, None, grove_version)
                .unwrap()
                .expect("source note value")
                .expect("source note value present");
            let dest_value = dest
                .commitment_tree_get_value([TEST_LEAF].as_ref(), b"ct", pos, None, grove_version)
                .unwrap()
                .expect("dest note value")
                .expect("dest note value present");
            assert_eq!(source_value, dest_value, "note {pos} must match");
        }

        // The destination passes a full integrity check.
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(
            dest_issues.is_empty(),
            "destination must verify clean, got: {:?}",
            dest_issues
        );

        // The restored subtree is fully usable for future writes: appending
        // the same note on both sides keeps the states identical.
        for db in [&source, &dest] {
            db.commitment_tree_insert_raw(
                [TEST_LEAF].as_ref(),
                b"ct",
                // Small repeated bytes stay below the Pallas field modulus.
                [7u8; 32],
                [8u8; 32],
                [9u8; 32],
                vec![77u8; 216],
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync append");
        }
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "post-sync appends must produce identical states"
        );
    }

    /// An append-only subtree request must carry a page cursor in the
    /// global chunk id. The source must reject a cursor-less request
    /// descriptively instead of trying (and opaquely failing) to build a
    /// Merk chunk producer.
    #[test]
    fn fetch_chunk_rejects_append_only_request_without_page_cursor() {
        use crate::replication::utils::{encode_global_chunk_id, pack_nested_bytes};

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(4).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        source
            .commitment_tree_insert_raw(
                [TEST_LEAF].as_ref(),
                b"ct",
                [1u8; 32],
                [2u8; 32],
                [3u8; 32],
                vec![0u8; 216],
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree note");

        let tx = source.start_transaction();
        let (merk, root_key, tree_type, _element) = source
            .open_merk_for_replication([TEST_LEAF, b"ct"].as_ref().into(), &tx, grove_version)
            .expect("open ct merk for replication");
        drop(merk);
        assert!(
            tree_type.uses_non_merk_data_storage(),
            "sanity: opened tree must be a non-Merk data tree, got {tree_type:?}"
        );

        let ct_path: &[&[u8]] = &[TEST_LEAF, b"ct"];
        let prefix =
            grovedb_storage::rocksdb_storage::RocksDbStorage::build_prefix(ct_path.as_ref().into())
                .unwrap();
        // No nested chunk ids — a malformed, cursor-less request.
        let global_chunk_id =
            encode_global_chunk_id(prefix, root_key, tree_type, vec![]).expect("encode chunk id");
        let packed = pack_nested_bytes(vec![global_chunk_id]).expect("pack chunk id");

        let err = source
            .fetch_chunk(
                packed.as_slice(),
                Some(&tx),
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
            .expect_err("cursor-less append-only chunk request must be rejected");
        assert_not_supported_append_only(&err, "source-side fetch_chunk");
    }

    /// The MMR page cursor's `state` (the mmr_size) is peer-controlled. A
    /// non-canonical size must be rejected before it drives any leaf →
    /// position arithmetic: `state = u64::MAX` yields a leaf count of
    /// `2^63`, and `start = 2^63 - 1` would then overflow `leaf_to_pos`
    /// (a debug-build panic, a wrapped position in release).
    #[test]
    fn fetch_chunk_rejects_non_canonical_mmr_cursor() {
        use crate::replication::{
            non_merk_sync::NonMerkChunkId,
            utils::{encode_global_chunk_id, pack_nested_bytes},
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"mmr",
                Element::empty_mmr_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert mmr tree");
        for i in 0u8..3 {
            source
                .mmr_tree_append(
                    [TEST_LEAF].as_ref(),
                    b"mmr",
                    vec![i; 8],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("append mmr leaf");
        }

        let tx = source.start_transaction();
        let (merk, root_key, tree_type, _element) = source
            .open_merk_for_replication([TEST_LEAF, b"mmr"].as_ref().into(), &tx, grove_version)
            .expect("open mmr merk for replication");
        drop(merk);
        let mmr_path: &[&[u8]] = &[TEST_LEAF, b"mmr"];
        let prefix = grovedb_storage::rocksdb_storage::RocksDbStorage::build_prefix(
            mmr_path.as_ref().into(),
        )
        .unwrap();

        let fetch = |id: NonMerkChunkId| -> Result<Vec<u8>, crate::Error> {
            let global_chunk_id =
                encode_global_chunk_id(prefix, root_key.clone(), tree_type, vec![id.encode()])?;
            let packed = pack_nested_bytes(vec![global_chunk_id])?;
            source.fetch_chunk(
                packed.as_slice(),
                Some(&tx),
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
        };

        // Sanity: the honest cursor (3 leaves → mmr_size 4) serves the page.
        fetch(NonMerkChunkId {
            start: 0,
            state: 4,
            param: 0,
        })
        .expect("honest cursor must be served");

        for (state, start) in [
            (u64::MAX, (1u64 << 63) - 1),
            (u64::MAX, 0),
            ((1u64 << 63) + 1, 0),
            (5, 0),
            (2, 1),
        ] {
            let err = fetch(NonMerkChunkId {
                start,
                state,
                param: 0,
            })
            .expect_err("non-canonical mmr size in cursor must be rejected");
            assert!(
                format!("{err:?}").contains("not a valid MMR size"),
                "state {state} start {start}: got {err:?}"
            );
        }

        // A canonical-but-wrong size (2^63 = 2^62 + 1 leaves) passes the
        // shape check and then fails as a bounded read of a missing leaf —
        // never a panic, never an unrelated position.
        let err = fetch(NonMerkChunkId {
            start: 0,
            state: 1u64 << 63,
            param: 0,
        })
        .expect_err("oversized canonical mmr size must fail as a missing-leaf read");
        assert!(
            format!("{err:?}").contains("missing MMR leaf"),
            "got {err:?}"
        );
    }

    /// An EMPTY `PrivateDocumentStore` syncs through the entry-replay path
    /// with a single empty page; verification reduces to the
    /// config-parametrized empty state root, and the restored store must be
    /// usable afterwards.
    #[test]
    fn state_sync_empty_private_document_store_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"docs",
                Element::empty_private_document_store(16, 2).expect("valid config"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert empty private document store");

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);

        for db in [&source, &dest] {
            db.private_document_store_insert(
                [TEST_LEAF].as_ref(),
                b"docs",
                vec![9u8; 16],
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync document insert");
        }
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "post-sync inserts must produce identical states"
        );
    }

    /// Full state-sync round trip for a POPULATED `PrivateDocumentStore`
    /// (issues #783 / #784). Uses chunk_power 2 (epoch of 4) with 10
    /// fixed-size documents so the payload spans two compacted chunk blobs
    /// AND the current buffer.
    #[test]
    fn state_sync_populated_private_document_store_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"docs",
                Element::empty_private_document_store(16, 2).expect("valid config"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert private document store");
        // A sibling item so the parent subtree holds mixed content.
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"sibling",
                Element::new_item(b"item next to the docs".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert sibling item");

        for i in 0u8..10 {
            source
                .private_document_store_insert(
                    [TEST_LEAF].as_ref(),
                    b"docs",
                    vec![i; 16],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert document");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "app hash must match"
        );

        // Every document survives, both in the compacted chunks (positions
        // 0..8) and in the buffer (positions 8..10).
        for pos in 0u64..10 {
            let source_value = source
                .private_document_store_get_value(
                    [TEST_LEAF].as_ref(),
                    b"docs",
                    pos,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("source document")
                .expect("source document present");
            let dest_value = dest
                .private_document_store_get_value(
                    [TEST_LEAF].as_ref(),
                    b"docs",
                    pos,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("dest document")
                .expect("dest document present");
            assert_eq!(source_value, dest_value, "document {pos} must match");
        }

        // The destination passes a full integrity check.
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(
            dest_issues.is_empty(),
            "destination must verify clean, got: {:?}",
            dest_issues
        );

        // The restored store is fully usable for future writes: appending
        // the same document on both sides keeps the states identical.
        for db in [&source, &dest] {
            db.private_document_store_insert(
                [TEST_LEAF].as_ref(),
                b"docs",
                vec![42u8; 16],
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync document insert");
        }
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "post-sync inserts must produce identical states"
        );
    }

    /// Byzantine-source coverage for `PrivateDocumentStore` pages: a
    /// flipped document byte, a wrong-sized document, and a dropped
    /// document must all fail the sync instead of committing corrupt
    /// state. The wrong-size case is rejected at replay time by the
    /// committed `entry_size` from the target's hash-verified element,
    /// before the finalize-time state-root check even runs.
    #[test]
    fn state_sync_private_document_store_tampered_pages_rejected() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"docs",
                Element::empty_private_document_store(16, 2).expect("valid config"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert private document store");
        for i in 0u8..6 {
            source
                .private_document_store_insert(
                    [TEST_LEAF].as_ref(),
                    b"docs",
                    vec![i; 16],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert document");
        }

        // Sanity: with the identity mutation the sync completes.
        try_sync_with_page_mutation(&source, grove_version, &|more, aux, entries| {
            (more, aux, entries)
        })
        .expect("un-tampered sync must succeed");

        // 1. Flip one byte of one document: the replayed payload no longer
        //    hashes to the bound state root.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, mut entries| {
            if let Some(first) = entries.first_mut() {
                first[0] ^= 0x01;
            }
            (more, aux, entries)
        })
        .expect_err("flipped document byte must be rejected");
        assert!(
            format!("{err:?}").contains("state root mismatch after replay"),
            "expected state-root rejection, got: {err:?}"
        );

        // 2. A document of the wrong size: rejected by the committed
        //    entry_size before anything is written.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, mut entries| {
            if let Some(first) = entries.first_mut() {
                first.push(0xAB);
            }
            (more, aux, entries)
        })
        .expect_err("wrong-sized document must be rejected");
        assert!(
            format!("{err:?}").contains("cannot replay private document store entries"),
            "expected entry-size rejection, got: {err:?}"
        );

        // 3. Drop the last document while still claiming the page is final.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, mut entries| {
            if !more {
                entries.pop();
            }
            (more, aux, entries)
        })
        .expect_err("dropped document must be rejected");
        assert!(
            format!("{err:?}").contains("replay incomplete"),
            "expected incomplete-replay rejection, got: {err:?}"
        );
    }

    /// An EMPTY CommitmentTree state-syncs cleanly: it has no payload
    /// entries, so the entry-replay path transfers a single empty page and
    /// verification reduces to the empty-tree state-root convention.
    #[test]
    fn state_sync_empty_commitment_tree_succeeds() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct_empty",
                Element::empty_commitment_tree(4).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");

        let source_root_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("source root hash");

        let dest = sync_source_to_destination(&source, grove_version);

        let dest_root_hash = dest
            .root_hash(None, grove_version)
            .unwrap()
            .expect("dest root hash");
        assert_eq!(source_root_hash, dest_root_hash);

        // The empty CT element survives and is intact on the destination.
        let elem = dest
            .get([TEST_LEAF].as_ref(), b"ct_empty", None, grove_version)
            .unwrap()
            .expect("CT element must exist on destination");
        match elem.underlying() {
            Element::CommitmentTree(total_count, _, _) => {
                assert_eq!(*total_count, 0);
            }
            other => panic!("expected CommitmentTree element, got {:?}", other),
        }

        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(
            dest_issues.is_empty(),
            "empty-CT destination must verify clean, got: {:?}",
            dest_issues
        );
    }

    /// Round trip for a populated MmrTree.
    #[test]
    fn state_sync_populated_mmr_tree_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"mmr",
                Element::empty_mmr_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert mmr tree");
        for i in 0u8..3 {
            source
                .mmr_tree_append(
                    [TEST_LEAF].as_ref(),
                    b"mmr",
                    format!("leaf-{i}").into_bytes(),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("append mmr leaf");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        for i in 0u64..3 {
            assert_eq!(
                dest.mmr_tree_get_value([TEST_LEAF].as_ref(), b"mmr", i, None, grove_version)
                    .unwrap()
                    .expect("dest mmr leaf"),
                Some(format!("leaf-{i}").into_bytes()),
                "mmr leaf {i} must survive the sync"
            );
        }
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Round trip for a populated BulkAppendTree spanning multiple
    /// compacted chunks plus the buffer (chunk_power 2 → epoch of 4;
    /// 10 values → 2 chunk blobs + 2 buffer entries).
    #[test]
    fn state_sync_populated_bulk_append_tree_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"bulk",
                Element::empty_bulk_append_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert bulk append tree");
        for i in 0u8..10 {
            source
                .bulk_append(
                    [TEST_LEAF].as_ref(),
                    b"bulk",
                    format!("value-{i}").into_bytes(),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("bulk append");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        for i in 0u64..10 {
            assert_eq!(
                dest.bulk_get_value([TEST_LEAF].as_ref(), b"bulk", i, None, grove_version)
                    .unwrap()
                    .expect("dest bulk value"),
                Some(format!("value-{i}").into_bytes()),
                "bulk value {i} must survive the sync"
            );
        }
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Round trip for a populated DenseAppendOnlyFixedSizeTree.
    #[test]
    fn state_sync_populated_dense_tree_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"dense",
                Element::empty_dense_tree(4),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert dense tree");
        for i in 0u8..3 {
            source
                .dense_tree_insert(
                    [TEST_LEAF].as_ref(),
                    b"dense",
                    vec![i; 32],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("dense insert");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        for i in 0u16..3 {
            assert_eq!(
                dest.dense_tree_get([TEST_LEAF].as_ref(), b"dense", i, None, grove_version)
                    .unwrap()
                    .expect("dest dense value"),
                Some(vec![i as u8; 32]),
                "dense value {i} must survive the sync"
            );
        }
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Entry payloads larger than the page byte budget force the transfer
    /// across multiple pages; the multi-page path must round-trip too.
    #[test]
    fn state_sync_mmr_tree_multi_page_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"mmr_big",
                Element::empty_mmr_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert mmr tree");
        // Size each leaf from the page budget so any two leaves exceed one
        // page: the transfer is guaranteed to split into at least two pages
        // even if MAX_PAGE_BYTES is raised later.
        let leaf_size = crate::replication::non_merk_sync::MAX_PAGE_BYTES / 2 + 1;
        for i in 0u8..4 {
            source
                .mmr_tree_append(
                    [TEST_LEAF].as_ref(),
                    b"mmr_big",
                    vec![i; leaf_size],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("append big mmr leaf");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        for i in 0u64..4 {
            assert_eq!(
                dest.mmr_tree_get_value([TEST_LEAF].as_ref(), b"mmr_big", i, None, grove_version)
                    .unwrap()
                    .expect("dest mmr leaf"),
                Some(vec![i as u8; leaf_size]),
                "big mmr leaf {i} must survive the sync"
            );
        }
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Drive the full sync loop while mutating the wire bytes of non-Merk
    /// entry-replay pages. Every mutation must be rejected before the
    /// session can complete — the target recomputes the state root from the
    /// replayed payload and checks it against the parent binding.
    fn try_sync_with_page_mutation(
        source: &TempGroveDb,
        grove_version: &GroveVersion,
        mutate_page: NonMerkPageMutator,
    ) -> Result<(), crate::Error> {
        run_sync(source, grove_version, 64, Some(mutate_page)).map(|_| ())
    }

    /// Byzantine-source coverage: any tampering with commitment tree wire
    /// bytes — a flipped entry byte, a stripped frontier, a dropped entry —
    /// must fail the sync instead of committing corrupt state.
    #[test]
    fn state_sync_commitment_tree_tampered_pages_rejected() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        for i in 1u8..=6 {
            source
                .commitment_tree_insert_raw(
                    [TEST_LEAF].as_ref(),
                    b"ct",
                    [i; 32],
                    [i.wrapping_add(100); 32],
                    [i.wrapping_add(200); 32],
                    vec![i; 216],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert commitment tree note");
        }

        // Sanity: with the identity mutation the sync completes.
        try_sync_with_page_mutation(&source, grove_version, &|more, aux, entries| {
            (more, aux, entries)
        })
        .expect("un-tampered sync must succeed");

        // 1. Flip one byte of one entry: the replayed payload no longer
        //    hashes to the bound state root.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, mut entries| {
            if let Some(first) = entries.first_mut() {
                first[0] ^= 0x01;
            }
            (more, aux, entries)
        })
        .expect_err("flipped entry byte must be rejected");
        assert!(
            format!("{err:?}").contains("state root mismatch after replay"),
            "expected state-root rejection, got: {err:?}"
        );

        // 2. Strip the frontier from the first page.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, _aux, entries| {
            (more, Vec::new(), entries)
        })
        .expect_err("stripped frontier must be rejected");
        assert!(
            format!("{err:?}").contains("missing the frontier"),
            "expected missing-frontier rejection, got: {err:?}"
        );

        // 3. Tamper with the frontier bytes: the recomputed sinsemilla root
        //    diverges from the one bound into ct_state.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, mut aux, entries| {
            if !aux.is_empty() {
                let last = aux.len() - 1;
                aux[last] ^= 0x01;
            }
            (more, aux, entries)
        })
        .expect_err("tampered frontier must be rejected");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("state root mismatch after replay")
                || msg.contains("commitment tree frontier is invalid")
                || msg.contains("cannot open commitment tree")
                || msg.contains("cannot compute commitment tree state root"),
            "expected frontier-integrity rejection, got: {msg}"
        );

        // 4. Drop the last entry while still claiming the page is final.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, mut entries| {
            if !more {
                entries.pop();
            }
            (more, aux, entries)
        })
        .expect_err("dropped entry must be rejected");
        assert!(
            format!("{err:?}").contains("replay incomplete"),
            "expected incomplete-replay rejection, got: {err:?}"
        );
    }

    /// A Byzantine source can pad the serialized frontier with trailing
    /// bytes: `CommitmentFrontier::deserialize` tolerates them, so the
    /// Sinsemilla root — and therefore the bound state root — is unchanged.
    /// The target must still reject the page: it stores the frontier bytes
    /// verbatim, and their length feeds the V4 storage-cost accounting of
    /// every later frontier save, so accepting padded bytes would make the
    /// synced node's fee computation diverge from the network's.
    #[test]
    fn state_sync_commitment_tree_rejects_non_canonical_frontier() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        for i in 1u8..=3 {
            source
                .commitment_tree_insert_raw(
                    [TEST_LEAF].as_ref(),
                    b"ct",
                    [i; 32],
                    [i.wrapping_add(100); 32],
                    [i.wrapping_add(200); 32],
                    vec![i; 216],
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert commitment tree note");
        }

        // Padded frontier: decodes to the genuine frontier, different bytes.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, mut aux, entries| {
            if !aux.is_empty() {
                aux.push(0x00);
            }
            (more, aux, entries)
        })
        .expect_err("padded frontier must be rejected");
        assert!(
            format!("{err:?}").contains("not canonically encoded"),
            "expected canonical-encoding rejection, got: {err:?}"
        );

        // Garbage that does not decode at all is rejected too.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, aux, entries| {
            let aux = if aux.is_empty() {
                aux
            } else {
                vec![0x07, 0x07, 0x07]
            };
            (more, aux, entries)
        })
        .expect_err("undecodable frontier must be rejected");
        assert!(
            format!("{err:?}").contains("frontier is invalid"),
            "expected frontier-decoding rejection, got: {err:?}"
        );
    }

    /// An EMPTY commitment tree never has a stored frontier, so an honest
    /// source sends an empty aux section. A Byzantine source planting one
    /// must be rejected: the empty-tree state root is a constant that would
    /// never look at the planted bytes, yet the target's next append would
    /// load them.
    #[test]
    fn state_sync_empty_commitment_tree_rejects_planted_frontier() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert empty commitment tree");

        // `[0x00]` is the canonical serialization of an EMPTY frontier: a
        // perfectly well-formed value that still must not be accepted.
        let err = try_sync_with_page_mutation(&source, grove_version, &|more, _aux, entries| {
            (more, vec![0x00], entries)
        })
        .expect_err("planted frontier on an empty commitment tree must be rejected");
        assert!(
            format!("{err:?}").contains("must not carry a frontier"),
            "expected planted-frontier rejection, got: {err:?}"
        );
    }

    /// Non-Merk subtrees interleaved with the subtree-batch boundary:
    /// a batch size of 1 forces a transaction swap after every completed
    /// subtree, including append-only ones.
    #[test]
    fn state_sync_non_merk_trees_with_batch_size_one() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        source
            .commitment_tree_insert_raw(
                [TEST_LEAF].as_ref(),
                b"ct",
                [1u8; 32],
                [2u8; 32],
                [3u8; 32],
                vec![9u8; 216],
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree note");
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"mmr",
                Element::empty_mmr_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert mmr tree");
        source
            .mmr_tree_append(
                [TEST_LEAF].as_ref(),
                b"mmr",
                b"leaf".to_vec(),
                None,
                grove_version,
            )
            .unwrap()
            .expect("append mmr leaf");
        source
            .insert(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"dense",
                Element::empty_dense_tree(4),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert dense tree");
        source
            .dense_tree_insert(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"dense",
                vec![5u8; 32],
                None,
                grove_version,
            )
            .unwrap()
            .expect("dense insert");

        // Same sync loop as the shared driver but with subtrees_batch_size
        // of 1, exercising the discovery-pacing batch boundary between
        // subtrees.
        let dest = run_sync(&source, grove_version, 1, None)
            .expect("state sync with batch size 1 should succeed");

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Empty append-only trees of every type survive state sync: nothing
    /// to transfer, and verification reduces to the empty-tree state-root
    /// conventions (NULL_HASH for MMR / bulk / dense).
    #[test]
    fn state_sync_empty_non_merk_trees_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"mmr_empty",
                Element::empty_mmr_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert empty mmr tree");
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"bulk_empty",
                Element::empty_bulk_append_tree(2).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert empty bulk tree");
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"dense_empty",
                Element::empty_dense_tree(4),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert empty dense tree");

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// Direct misuse/malformed-input coverage for the non-Merk restorer:
    /// every wire-level validation must reject before touching storage.
    #[test]
    fn non_merk_restorer_rejects_malformed_input() {
        use crate::replication::non_merk_sync::{
            encode_non_merk_page, NonMerkChunkId, NonMerkRestorer,
        };

        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);
        let tx = db.start_transaction();
        let path: Vec<Vec<u8>> = vec![TEST_LEAF.to_vec(), b"ct".to_vec()];

        // Non append-only elements are rejected outright.
        let err = NonMerkRestorer::new(Element::new_item(b"nope".to_vec()), [0u8; 32], [1u8; 32])
            .expect_err("item element must be rejected");
        assert!(
            format!("{err:?}").contains("non append-only"),
            "got: {err:?}"
        );

        // A commitment tree declaring 3 entries with chunk_power 2.
        let mut restorer =
            NonMerkRestorer::new(Element::CommitmentTree(3, 2, None), [0u8; 32], [1u8; 32])
                .expect("valid CT element");
        let frontier = b"opaque frontier bytes".to_vec();

        // Malformed cursor: wrong length.
        let page = encode_non_merk_page(false, frontier.clone(), vec![b"e".to_vec()])
            .expect("encode page");
        let err = restorer
            .apply_page(&db, &tx, &path, &[0u8; 3], &page, grove_version)
            .expect_err("short chunk id must be rejected");
        assert!(format!("{err:?}").contains("17 bytes"), "got: {err:?}");

        // Out-of-order cursor: wrong start position.
        let bad_id = NonMerkChunkId {
            start: 1,
            state: 3,
            param: 2,
        }
        .encode();
        let err = restorer
            .apply_page(&db, &tx, &path, &bad_id, &page, grove_version)
            .expect_err("out-of-order cursor must be rejected");
        assert!(format!("{err:?}").contains("out of order"), "got: {err:?}");

        let good_id = restorer.initial_chunk_id();

        // Empty page data cannot even be decoded.
        let err = restorer
            .apply_page(&db, &tx, &path, &good_id, &[], grove_version)
            .expect_err("empty page must be rejected");
        assert!(
            format!("{err:?}").contains("missing more-flag"),
            "got: {err:?}"
        );

        // A page claiming more data but carrying no entries would loop
        // forever; it must be rejected.
        let page = encode_non_merk_page(true, frontier.clone(), vec![]).expect("encode page");
        let err = restorer
            .apply_page(&db, &tx, &path, &good_id, &page, grove_version)
            .expect_err("more-without-entries must be rejected");
        assert!(
            format!("{err:?}").contains("carries no entries"),
            "got: {err:?}"
        );

        // More entries than the element declares.
        let too_many: Vec<Vec<u8>> = (0u8..4).map(|i| vec![i; 8]).collect();
        let page = encode_non_merk_page(false, frontier.clone(), too_many).expect("encode page");
        let err = restorer
            .apply_page(&db, &tx, &path, &good_id, &page, grove_version)
            .expect_err("entry overflow must be rejected");
        assert!(format!("{err:?}").contains("overflows"), "got: {err:?}");

        // A populated commitment tree page 0 without the frontier.
        let page =
            encode_non_merk_page(false, Vec::new(), vec![b"e".to_vec()]).expect("encode page");
        let err = restorer
            .apply_page(&db, &tx, &path, &good_id, &page, grove_version)
            .expect_err("missing frontier must be rejected");
        assert!(
            format!("{err:?}").contains("missing the frontier"),
            "got: {err:?}"
        );

        // Finalizing before all entries arrived is rejected.
        let err = restorer
            .finalize(&db, &tx, &path, grove_version)
            .expect_err("incomplete replay must be rejected");
        assert!(
            format!("{err:?}").contains("replay incomplete"),
            "got: {err:?}"
        );

        // Aux data is only valid on a commitment tree's first page; any
        // other tree type must reject it.
        let mmr_path: Vec<Vec<u8>> = vec![TEST_LEAF.to_vec(), b"mmr".to_vec()];
        let mut mmr_restorer =
            NonMerkRestorer::new(Element::MmrTree(0, None), [0u8; 32], [1u8; 32])
                .expect("valid MMR element");
        let page = encode_non_merk_page(false, b"bogus aux".to_vec(), vec![]).expect("encode page");
        let err = mmr_restorer
            .apply_page(
                &db,
                &tx,
                &mmr_path,
                &mmr_restorer.initial_chunk_id(),
                &page,
                grove_version,
            )
            .expect_err("aux on a non-CT page must be rejected");
        assert!(
            format!("{err:?}").contains("unexpected aux"),
            "got: {err:?}"
        );

        // A page arriving after the final page is rejected.
        let dense_path: Vec<Vec<u8>> = vec![TEST_LEAF.to_vec(), b"dense".to_vec()];
        let mut dense_restorer = NonMerkRestorer::new(
            Element::DenseAppendOnlyFixedSizeTree(0, 4, None),
            [0u8; 32],
            [1u8; 32],
        )
        .expect("valid dense element");
        let final_page = encode_non_merk_page(false, Vec::new(), vec![]).expect("encode page");
        let dense_id = dense_restorer.initial_chunk_id();
        dense_restorer
            .apply_page(&db, &tx, &dense_path, &dense_id, &final_page, grove_version)
            .expect("final page applies");
        let err = dense_restorer
            .apply_page(&db, &tx, &dense_path, &dense_id, &final_page, grove_version)
            .expect_err("page after final must be rejected");
        assert!(
            format!("{err:?}").contains("after the final page"),
            "got: {err:?}"
        );
    }

    /// A populated bidirectional-reference graph round-trips through state
    /// sync: the chunk producer emits a `BidirectionalReference` stored in
    /// a normal tree as a `KVValueHash` node (via the `KvRefValueHash`
    /// mapping), which the restorer must accept under the plain-reference
    /// trust model — its value hash embeds the resolved end-of-chain hash,
    /// which is not locally derivable. The item variants restore through
    /// the recompute-checked `KVValueHashFeatureType` path, and their
    /// referrer lists, which no hash covers, through the reciprocity pass
    /// that runs before the session commits.
    #[test]
    fn state_sync_populated_bidirectional_reference_graph_round_trip() {
        use crate::{
            bidirectional_references::BidirectionalReference, reference_path::ReferencePathType,
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"value",
                Element::new_item_allowing_bidirectional_references(b"hello".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        for (key, target) in [(b"r1".as_slice(), b"value".as_slice()), (b"r2", b"r1")] {
            source
                .insert(
                    [TEST_LEAF].as_ref(),
                    key,
                    Element::BidirectionalReference(
                        BidirectionalReference {
                            forward_reference_path: ReferencePathType::SiblingReference(
                                target.to_vec(),
                            ),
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
        }

        let source_root_hash = source.root_hash(None, grove_version).unwrap().unwrap();
        let dest = sync_source_to_destination(&source, grove_version);
        assert_eq!(
            source_root_hash,
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "destination root hash should match source after full sync"
        );
        assert!(
            dest.verify_grovedb(None, true, true, grove_version)
                .unwrap()
                .is_empty(),
            "the restored graph must verify, referrer lists included"
        );
    }

    /// A source whose `TEST_LEAF` holds two backward-references items,
    /// `value` (referred to by the bidirectional references `r1` and `r2`)
    /// and `spare` (no referrer).
    fn source_with_registered_referrers(grove_version: &GroveVersion) -> TempGroveDb {
        use crate::reference_path::ReferencePathType;

        let source = make_test_grovedb(grove_version);
        for (key, payload) in [(b"value".as_slice(), b"hello"), (b"spare", b"world")] {
            source
                .insert(
                    [TEST_LEAF].as_ref(),
                    key,
                    Element::new_item_allowing_bidirectional_references(payload.to_vec()),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .unwrap();
        }
        for referrer in [b"r1", b"r2"] {
            source
                .insert(
                    [TEST_LEAF].as_ref(),
                    referrer,
                    Element::new_bidirectional_reference_with_options(
                        ReferencePathType::SiblingReference(b"value".to_vec()),
                        None,
                        true,
                        None,
                    ),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .unwrap();
        }
        source
    }

    /// Run a sync of [`source_with_registered_referrers`] in which the
    /// stored element under `key` is replaced in flight by
    /// `alter(element)`, with its chunk node's carried value hash left as
    /// the source sent it.
    fn sync_with_altered_backward_references_item(
        key: &'static [u8],
        alter: &dyn Fn(Element) -> Element,
        grove_version: &GroveVersion,
    ) -> Result<TempGroveDb, crate::Error> {
        use crate::replication::utils::{
            decode_vec_ops, encode_vec_ops, pack_nested_bytes, unpack_nested_bytes,
        };
        use grovedb_merk::proofs::{Node, Op};
        use std::cell::Cell;

        let source = source_with_registered_referrers(grove_version);
        let altered = Cell::new(false);
        let result = run_sync_with_version(
            &source,
            grove_version,
            1,
            None,
            Some(&|_, _, payload| {
                let chunks = unpack_nested_bytes(&payload)
                    .unwrap()
                    .into_iter()
                    .map(|chunk| {
                        let ops = decode_vec_ops(&chunk)
                            .unwrap()
                            .into_iter()
                            .map(|op| match op {
                                Op::Push(Node::KVValueHashFeatureType(
                                    node_key,
                                    value,
                                    hash,
                                    feature,
                                )) if node_key == key => {
                                    altered.set(true);
                                    let element =
                                        Element::deserialize(&value, grove_version).unwrap();
                                    Op::Push(Node::KVValueHashFeatureType(
                                        node_key,
                                        alter(element).serialize(grove_version).unwrap(),
                                        hash,
                                        feature,
                                    ))
                                }
                                other => other,
                            })
                            .collect();
                        encode_vec_ops(ops).unwrap()
                    })
                    .collect();
                pack_nested_bytes(chunks).unwrap()
            }),
            CURRENT_STATE_SYNC_VERSION,
        );
        assert!(altered.get(), "the chunk must carry `{key:?}`");
        result
    }

    /// The untouched chunk of [`sync_with_altered_backward_references_item`]
    /// restores, so the refusals below come from the alterations alone.
    #[test]
    fn state_sync_restores_an_unaltered_referrer_list() {
        let grove_version = GroveVersion::latest();
        let source = source_with_registered_referrers(grove_version);
        let dest = sync_with_altered_backward_references_item(b"value", &|e| e, grove_version)
            .expect("an unaltered chunk restores");
        assert_eq!(
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            source.root_hash(None, grove_version).unwrap().unwrap()
        );
        assert!(dest
            .verify_grovedb(None, true, true, grove_version)
            .unwrap()
            .is_empty());
    }

    /// A referrer list is in no hash, so a chunk can alter one and still
    /// reconstruct the app hash. The session checks every restored list
    /// against the restored bidirectional references before it commits,
    /// and refuses a list that drops a registration, names a referrer that
    /// does not exist, records another cascade policy than its referrer
    /// declares, or holds the right entries in another order than the
    /// canonical one (referrers are walked in list order, so the order has
    /// to be the same on every node).
    #[test]
    fn state_sync_refuses_an_altered_referrer_list() {
        use crate::{
            bidirectional_references::BackwardReference, reference_path::ReferencePathType,
        };

        let grove_version = GroveVersion::latest();
        let cases: [(&str, &'static [u8], &dyn Fn(Element) -> Element); 4] = [
            ("a dropped registration", b"value", &|mut element| {
                element.backward_references_mut().unwrap().clear();
                element
            }),
            (
                "a referrer that does not exist",
                b"spare",
                &|mut element| {
                    element
                        .backward_references_mut()
                        .unwrap()
                        .push(BackwardReference {
                            inverted_reference: ReferencePathType::SiblingReference(
                                b"absent".to_vec(),
                            ),
                            cascade_on_update: true,
                        });
                    element
                },
            ),
            ("another cascade policy", b"value", &|mut element| {
                let entry = &mut element.backward_references_mut().unwrap()[0];
                entry.cascade_on_update = !entry.cascade_on_update;
                element
            }),
            ("another order", b"value", &|mut element| {
                let entries = element.backward_references_mut().unwrap();
                assert_eq!(entries.len(), 2);
                entries.reverse();
                element
            }),
        ];
        for (name, key, alter) in cases {
            let error = sync_with_altered_backward_references_item(key, alter, grove_version)
                .err()
                .unwrap_or_else(|| panic!("{name}: the altered list must not commit"));
            assert!(
                format!("{error}").contains("restored backward references are not reciprocal"),
                "{name}: {error}"
            );
        }
    }

    /// An ordinary reference commits to the hash its target commits to. For
    /// a backward-references item with registered referrers that is the
    /// hash of the item with its list emptied, not of its stored bytes, and
    /// the restore check on the reference has to use the same hash.
    #[test]
    fn state_sync_restores_a_plain_reference_to_an_item_with_referrers() {
        use crate::reference_path::ReferencePathType;

        let grove_version = GroveVersion::latest();
        let source = source_with_registered_referrers(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"plain",
                Element::new_reference(ReferencePathType::SiblingReference(b"value".to_vec())),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();

        let dest = sync_source_to_destination(&source, grove_version);
        assert_eq!(
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            source.root_hash(None, grove_version).unwrap().unwrap()
        );
        assert!(dest
            .verify_grovedb(None, true, true, grove_version)
            .unwrap()
            .is_empty());
    }

    /// The payload of a backward-references item is hashed: a chunk that
    /// alters it no longer matches the carried value hash and is refused
    /// while it is written.
    #[test]
    fn state_sync_refuses_an_altered_backward_references_item_payload() {
        let grove_version = GroveVersion::latest();
        let error = sync_with_altered_backward_references_item(
            b"value",
            &|element| {
                let entries = element.backward_references().unwrap().to_vec();
                Element::ItemWithBackwardsReferences(b"altered".to_vec(), entries.into(), None)
            },
            grove_version,
        )
        .err()
        .expect("the altered payload must not commit");
        assert!(
            format!("{error:?}").contains("do not hash to the carried value hash"),
            "{error:?}"
        );
    }

    // ---------- Indexed-tree state sync ----------

    /// Shared assertions for a completed indexed round trip: identical app
    /// hash, a clean full integrity check (which re-derives every axis
    /// secondary against its primary), and — via the caller's closure —
    /// identical post-sync writes on both sides.
    fn assert_indexed_round_trip(
        source: &TempGroveDb,
        dest: &TempGroveDb,
        grove_version: &GroveVersion,
        post_sync_write: impl Fn(&TempGroveDb),
    ) {
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "app hash must match after indexed sync"
        );
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(
            dest_issues.is_empty(),
            "destination must verify clean, got: {:?}",
            dest_issues
        );
        for db in [source, dest] {
            post_sync_write(db);
        }
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "post-sync writes must produce identical states"
        );
    }

    /// Full round trip for a populated `ProvableCountIndexedTree` whose
    /// entries are themselves subtrees — exercising both the axis
    /// secondary transfer and subtree discovery recursion into the
    /// primary's children.
    #[test]
    fn state_sync_populated_pcit_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pcit",
                Element::empty_provable_count_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PCIT");
        for (k, c) in &[(b"a" as &[u8], 3u64), (b"b" as &[u8], 7u64)] {
            source
                .insert_into_count_indexed_tree(
                    [TEST_LEAF, b"pcit"].as_ref(),
                    k,
                    Element::empty_provable_count_tree(),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PCIT entry");
            for i in 0..*c {
                source
                    .insert(
                        [TEST_LEAF, b"pcit", k].as_ref(),
                        &i.to_be_bytes(),
                        Element::new_item(vec![i as u8]),
                        None,
                        None,
                        grove_version,
                    )
                    .unwrap()
                    .expect("derive PCIT entry count");
            }
        }

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync of a populated PCIT should succeed");

        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_count_indexed_tree(
                [TEST_LEAF, b"pcit"].as_ref(),
                b"c",
                Element::empty_provable_count_tree(),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync PCIT insert");
        });
    }

    /// Full round trip for a populated `ProvableSumIndexedTree`.
    #[test]
    fn state_sync_populated_psit_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"psit",
                Element::empty_provable_sum_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PSIT");
        for (k, s) in &[
            (b"a" as &[u8], 4i64),
            (b"b" as &[u8], -2i64),
            (b"c" as &[u8], 10i64),
        ] {
            source
                .insert_into_provable_sum_indexed_tree(
                    [TEST_LEAF, b"psit"].as_ref(),
                    k,
                    Element::new_sum_item(*s),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PSIT entry");
        }

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync of a populated PSIT should succeed");

        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_provable_sum_indexed_tree(
                [TEST_LEAF, b"psit"].as_ref(),
                b"d",
                Element::new_sum_item(21),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync PSIT insert");
        });
    }

    /// Full round trip for a three-axis (count + sum + avg)
    /// `ProvableCountProvableSumIndexedTree` — one primary plus three axis
    /// secondaries in one group. Runs with the default batch size AND with
    /// `subtrees_batch_size` of 1, which forces the group's secondaries
    /// through the discovery-pacing parking path. The incremental runs have
    /// fewer slots than the group has secondaries, so some stay parked.
    #[test]
    fn state_sync_pcpsit_three_axes_round_trip() {
        use crate::replication::RestoreCommitMode;

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let axes: Vec<(u8, Option<Vec<u8>>)> = vec![(0, None), (1, None), (2, None)];
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pcpsit",
                Element::empty_provable_count_provable_sum_indexed_tree(axes)
                    .expect("canonical axes"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PCPSIT");
        for (k, s) in &[
            (b"a" as &[u8], 5i64),
            (b"b" as &[u8], -3i64),
            (b"c" as &[u8], 12i64),
            (b"d" as &[u8], 0i64),
        ] {
            source
                .insert_into_provable_count_provable_sum_indexed_tree(
                    [TEST_LEAF, b"pcpsit"].as_ref(),
                    k,
                    Element::new_item_with_sum_item(b"v".to_vec(), *s),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PCPSIT entry");
        }

        let incremental = |max_subtrees_in_flight| RestoreCommitMode::Incremental {
            budget_bytes: 1,
            max_subtrees_in_flight,
        };
        for (batch_size, mode) in [
            (64usize, RestoreCommitMode::Atomic),
            (1, RestoreCommitMode::Atomic),
            (64, incremental(1)),
            (64, incremental(2)),
        ] {
            let dest = run_sync_with_version_and_mode(
                &source,
                grove_version,
                batch_size,
                None,
                None,
                CURRENT_STATE_SYNC_VERSION,
                mode,
            )
            .unwrap_or_else(|e| {
                panic!("sync of a 3-axis PCPSIT (batch {batch_size}, {mode:?}) failed: {e:?}")
            });
            assert_eq!(
                source.root_hash(None, grove_version).unwrap().unwrap(),
                dest.root_hash(None, grove_version).unwrap().unwrap(),
                "app hash must match (batch {batch_size})"
            );
            let dest_issues = dest
                .verify_grovedb(None, true, false, grove_version)
                .expect("dest verify_grovedb should run");
            assert!(
                dest_issues.is_empty(),
                "batch {batch_size}: destination must verify clean, got: {:?}",
                dest_issues
            );
        }

        // Post-sync usability on the default-batch destination.
        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync should succeed");
        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_provable_count_provable_sum_indexed_tree(
                [TEST_LEAF, b"pcpsit"].as_ref(),
                b"e",
                Element::new_item_with_sum_item(b"w".to_vec(), 7),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync PCPSIT insert");
        });
    }

    /// The entries the 128-bit indexed round trips sync: subtrees of sum
    /// items whose sums reach past an `i64` in both directions.
    fn wide_indexed_entries() -> Vec<(&'static [u8], Vec<i64>)> {
        vec![
            (b"a", vec![i64::MAX, i64::MAX]),
            (b"b", vec![i64::MAX, i64::MAX, i64::MAX]),
            (b"c", vec![5]),
            (b"d", vec![i64::MIN, i64::MIN]),
        ]
    }

    /// The big sum axis of the tree at `[TEST_LEAF, tree]` ranks the entries
    /// of [`wide_indexed_entries`] by the sums written out here, lowest
    /// first. The expected sums are literals, so the check does not lean on
    /// the code that derives the secondary keys.
    fn assert_big_sum_ranking_of_wide_entries(
        db: &GroveDb,
        tree: &[u8],
        grove_version: &GroveVersion,
    ) {
        use grovedb_element::indexed::IndexAxis;
        use grovedb_merk::proofs::query::AxisQuery;

        use crate::{
            operations::get::PathQueryRun,
            query_result_type::{AxisKeys, QueryResultType},
            PathQuery,
        };

        let query = PathQuery::new_axis(
            vec![TEST_LEAF.to_vec(), tree.to_vec()],
            AxisQuery::top_k(IndexAxis::BigSum, 10, 0, false).keys_only(),
        );
        let PathQueryRun::AxisKeys {
            keys: AxisKeys::BigSum(ranked),
            ..
        } = db
            .run_path_query(
                &query,
                true,
                true,
                true,
                QueryResultType::QueryKeyElementPairResultType,
                None,
                grove_version,
            )
            .unwrap()
            .expect("read the big sum axis")
        else {
            panic!("expected the keys of the big sum axis");
        };
        assert_eq!(
            ranked,
            vec![
                (2 * (i64::MIN as i128), b"d".to_vec()),
                (5, b"c".to_vec()),
                (2 * (i64::MAX as i128), b"a".to_vec()),
                (3 * (i64::MAX as i128), b"b".to_vec()),
            ]
        );
    }

    /// Full round trip for a populated `ProvableBigSumIndexedTree`, whose
    /// one secondary is on the big sum axis.
    #[test]
    fn state_sync_populated_pbsit_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pbsit",
                Element::empty_provable_big_sum_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PBSIT");
        for (k, items) in wide_indexed_entries() {
            source
                .insert_into_provable_big_sum_indexed_tree(
                    [TEST_LEAF, b"pbsit"].as_ref(),
                    k,
                    Element::empty_big_sum_tree(),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PBSIT entry");
            for (i, item) in items.iter().enumerate() {
                source
                    .insert(
                        [TEST_LEAF, b"pbsit", k].as_ref(),
                        &[i as u8],
                        Element::new_sum_item(*item),
                        None,
                        None,
                        grove_version,
                    )
                    .unwrap()
                    .expect("derive PBSIT entry sum");
            }
        }

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync of a populated PBSIT should succeed");

        assert_big_sum_ranking_of_wide_entries(&dest, b"pbsit", grove_version);
        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_provable_big_sum_indexed_tree(
                [TEST_LEAF, b"pbsit"].as_ref(),
                b"e",
                Element::new_sum_item(21),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync PBSIT insert");
        });
    }

    /// Full round trip for a three-axis (count + avg + big sum)
    /// `ProvableCountProvableBigSumIndexedTree`, with the default batch size
    /// and with a `subtrees_batch_size` of 1.
    #[test]
    fn state_sync_pcpbsit_three_axes_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let axes: Vec<(u8, Option<Vec<u8>>)> = vec![(0, None), (2, None), (3, None)];
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pcpbsit",
                Element::empty_provable_count_provable_big_sum_indexed_tree(axes)
                    .expect("canonical axes"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PCPBSIT");
        for (k, items) in wide_indexed_entries() {
            source
                .insert_into_provable_count_provable_big_sum_indexed_tree(
                    [TEST_LEAF, b"pcpbsit"].as_ref(),
                    k,
                    Element::empty_count_big_sum_tree(),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PCPBSIT entry");
            for (i, item) in items.iter().enumerate() {
                source
                    .insert(
                        [TEST_LEAF, b"pcpbsit", k].as_ref(),
                        &[i as u8],
                        Element::new_sum_item(*item),
                        None,
                        None,
                        grove_version,
                    )
                    .unwrap()
                    .expect("derive PCPBSIT entry count and sum");
            }
        }

        for batch_size in [64usize, 1] {
            let dest = run_sync_with_version(
                &source,
                grove_version,
                batch_size,
                None,
                None,
                CURRENT_STATE_SYNC_VERSION,
            )
            .unwrap_or_else(|e| {
                panic!("sync of a 3-axis PCPBSIT (batch {batch_size}) failed: {e:?}")
            });
            assert_big_sum_ranking_of_wide_entries(&dest, b"pcpbsit", grove_version);
            assert_indexed_round_trip(&source, &dest, grove_version, |_| {});
        }

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync should succeed");
        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_provable_count_provable_big_sum_indexed_tree(
                [TEST_LEAF, b"pcpbsit"].as_ref(),
                b"e",
                Element::new_sum_item(7),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync PCPBSIT insert");
        });
    }

    /// A NESTED indexed tree: a PCPSIT entry that is itself a populated
    /// PCPSIT. The outer group's primary transfer must discover the inner
    /// indexed child and open a second group for it.
    #[test]
    fn state_sync_nested_indexed_tree_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        let axes: Vec<(u8, Option<Vec<u8>>)> = vec![(0, None), (1, None)];
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"outer",
                Element::empty_provable_count_provable_sum_indexed_tree(axes.clone())
                    .expect("canonical axes"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create outer PCPSIT");
        source
            .insert_into_provable_count_provable_sum_indexed_tree(
                [TEST_LEAF, b"outer"].as_ref(),
                b"plain",
                Element::new_item_with_sum_item(b"v".to_vec(), 3),
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert plain outer entry");
        source
            .insert_into_provable_count_provable_sum_indexed_tree(
                [TEST_LEAF, b"outer"].as_ref(),
                b"inner",
                Element::empty_provable_count_provable_sum_indexed_tree(axes)
                    .expect("canonical axes"),
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert nested PCPSIT");
        for (k, s) in &[(b"x" as &[u8], 8i64), (b"y" as &[u8], -1i64)] {
            source
                .insert_into_provable_count_provable_sum_indexed_tree(
                    [TEST_LEAF, b"outer", b"inner"].as_ref(),
                    k,
                    Element::new_item_with_sum_item(b"n".to_vec(), *s),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert nested entry");
        }

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync of a nested indexed tree should succeed");

        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_provable_count_provable_sum_indexed_tree(
                [TEST_LEAF, b"outer", b"inner"].as_ref(),
                b"z",
                Element::new_item_with_sum_item(b"n".to_vec(), 2),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync nested insert");
        });
    }

    /// Empty indexed trees of all three variants round trip: the primary
    /// is empty, every configured axis secondary is empty (contributing
    /// `NULL_HASH` to the binding), and the joint verification still runs.
    #[test]
    fn state_sync_empty_indexed_trees_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pcit_empty",
                Element::empty_provable_count_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create empty PCIT");
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"psit_empty",
                Element::empty_provable_sum_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create empty PSIT");
        let axes: Vec<(u8, Option<Vec<u8>>)> = vec![(0, None), (1, None), (2, None)];
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"pcpsit_empty",
                Element::empty_provable_count_provable_sum_indexed_tree(axes)
                    .expect("canonical axes"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create empty PCPSIT");

        let dest = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("sync of empty indexed trees should succeed");

        assert_indexed_round_trip(&source, &dest, grove_version, |db| {
            db.insert_into_count_indexed_tree(
                [TEST_LEAF, b"pcit_empty"].as_ref(),
                b"a",
                Element::empty_provable_count_tree(),
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync insert into previously empty PCIT");
        });
    }

    /// Builds a small populated PSIT source for the tamper tests below.
    fn tamper_test_psit_source(grove_version: &GroveVersion) -> TempGroveDb {
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"psit",
                Element::empty_provable_sum_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("create PSIT");
        for (k, s) in &[(b"a" as &[u8], 4i64), (b"b" as &[u8], -2i64)] {
            source
                .insert_into_provable_sum_indexed_tree(
                    [TEST_LEAF, b"psit"].as_ref(),
                    k,
                    Element::new_sum_item(*s),
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert PSIT entry");
        }
        source
    }

    /// Rewrites an indexed header page payload through `mutate`, leaving
    /// any other payload untouched. The header page is the only indexed
    /// primary payload of shape `pack([pack([header, root_chunk_ops])])`.
    fn mutate_indexed_header_page(
        gdata: Vec<u8>,
        mutate: impl Fn(Vec<u8>, Vec<u8>) -> (Vec<u8>, Vec<u8>),
    ) -> Vec<u8> {
        use crate::replication::{
            indexed_sync::IndexedHeader,
            utils::{pack_nested_bytes, unpack_nested_bytes},
        };
        let Ok(locals) = unpack_nested_bytes(&gdata) else {
            return gdata;
        };
        if locals.len() != 1 {
            return gdata;
        }
        let Ok(sections) = unpack_nested_bytes(&locals[0]) else {
            return gdata;
        };
        if sections.len() != 2 || IndexedHeader::decode(&sections[0]).is_err() {
            return gdata;
        }
        let [header_bytes, ops]: [Vec<u8>; 2] = sections.try_into().expect("checked length");
        let (header_bytes, ops) = mutate(header_bytes, ops);
        pack_nested_bytes(vec![
            pack_nested_bytes(vec![header_bytes, ops]).expect("repack payload")
        ])
        .expect("repack global")
    }

    /// A header whose primary root hash was tampered with must be rejected
    /// as soon as the bundled root chunk fails verification against it —
    /// the sync never gets to commit.
    #[test]
    fn state_sync_indexed_tampered_header_rejected() {
        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);

        let err = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            Some(&|tree_type, _gid: &[u8], gdata: Vec<u8>| {
                if !tree_type.is_indexed_primary() {
                    return gdata;
                }
                mutate_indexed_header_page(gdata, |mut header_bytes, ops| {
                    // Flip one byte of the primary root hash.
                    header_bytes[0] ^= 0x01;
                    (header_bytes, ops)
                })
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("tampered indexed header must be rejected");
        assert!(
            format!("{err:?}").contains("Unable to process indexed primary root chunk"),
            "expected root-chunk rejection against the tampered header, got: {err:?}"
        );
    }

    /// A CONSISTENT byzantine lie — the header claims an empty primary
    /// (NULL root hash) and serves no root chunk, so every per-chunk check
    /// passes trivially — must still be caught by the unconditional
    /// finalize-time joint verification against the parent binding. This
    /// pins the security boundary: the header is a hint, never trusted.
    #[test]
    fn state_sync_indexed_lying_empty_header_rejected() {
        use grovedb_merk::tree::hash::NULL_HASH;

        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);

        let err = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            Some(&|tree_type, _gid: &[u8], gdata: Vec<u8>| {
                use crate::replication::{
                    indexed_sync::IndexedHeader,
                    utils::{pack_nested_bytes, unpack_nested_bytes},
                };
                // The lie must be CONSISTENT: the secondary's chunks are
                // served empty too, so its empty-restore NULL_HASH check
                // passes and nothing fails before the joint verification.
                if matches!(
                    tree_type,
                    grovedb_merk::tree_type::TreeType::ProvableCountProvableSumTree
                ) {
                    let locals = unpack_nested_bytes(&gdata).expect("unpack secondary payload");
                    return pack_nested_bytes(vec![Vec::new(); locals.len()])
                        .expect("repack empty secondary payload");
                }
                if !tree_type.is_indexed_primary() {
                    return gdata;
                }
                mutate_indexed_header_page(gdata, |header_bytes, _ops| {
                    let mut header =
                        IndexedHeader::decode(&header_bytes).expect("checked decodable");
                    header.primary_root_hash = NULL_HASH;
                    for (_, hash) in header.axes.iter_mut() {
                        *hash = NULL_HASH;
                    }
                    // Empty root chunk: "nothing to restore".
                    (header.encode(), Vec::new())
                })
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("a consistently lying empty header must be rejected");
        assert!(
            format!("{err:?}").contains("failed joint verification"),
            "expected the finalize-time joint check to reject, got: {err:?}"
        );
    }

    /// A tampered axis-secondary chunk must be rejected by per-chunk
    /// verification against the (honest) header's secondary root hash.
    #[test]
    fn state_sync_indexed_tampered_secondary_chunk_rejected() {
        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);

        let err = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            Some(&|tree_type, _gid: &[u8], mut gdata: Vec<u8>| {
                // The PSIT fixture's only ProvableCountProvableSumTree
                // payloads are its sum-axis secondary chunks.
                if matches!(
                    tree_type,
                    grovedb_merk::tree_type::TreeType::ProvableCountProvableSumTree
                ) && let Some(last) = gdata.last_mut()
                {
                    *last ^= 0xFF;
                }
                gdata
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("tampered secondary chunk must be rejected");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("Unable to process incoming chunk")
                || msg.contains("Unable to decode incoming chunk"),
            "expected per-chunk rejection of the tampered secondary, got: {msg}"
        );
    }

    // ---------- Aggregate-tree round trips ----------
    //
    // One state-sync round trip per aggregate-carrying Merk tree type.
    // The Provable* variants bake their aggregates into every node hash,
    // so these also pin the finalize-time aggregate rewrite in the Merk
    // restorer (chunk proof nodes carry subtree AGGREGATES, not own
    // values); the plain variants pin correct link aggregate_data on the
    // restored tree, which `verify_grovedb`'s aggregate audit checks.

    /// Build `[TEST_LEAF, name]` as `tree_element`, fill it with
    /// `children`, sync, and require: identical app hash, a clean
    /// destination integrity check, and identical post-sync writes.
    fn aggregate_tree_round_trip(
        name: &[u8],
        tree_element: Element,
        children: &[(&[u8], Element)],
    ) {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        source
            .insert(
                [TEST_LEAF].as_ref(),
                name,
                tree_element,
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert aggregate tree");
        for (key, element) in children {
            source
                .insert(
                    [TEST_LEAF, name].as_ref(),
                    key,
                    element.clone(),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert child");
        }

        let dest = sync_source_to_destination(&source, grove_version);

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "app hash must match for {:?}",
            String::from_utf8_lossy(name)
        );
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(
            dest_issues.is_empty(),
            "{:?}: destination must verify clean, got: {:?}",
            String::from_utf8_lossy(name),
            dest_issues
        );

        // The restored tree stays writable and both sides evolve
        // identically.
        let (_, post_element) = &children[0];
        for db in [&source, &dest] {
            db.insert(
                [TEST_LEAF, name].as_ref(),
                b"post_sync",
                post_element.clone(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("post-sync insert");
        }
        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
            "post-sync writes must produce identical states for {:?}",
            String::from_utf8_lossy(name)
        );
    }

    fn sum_children() -> Vec<(&'static [u8], Element)> {
        vec![
            (b"a", Element::new_sum_item(4)),
            (b"b", Element::new_sum_item(-2)),
            (b"c", Element::new_sum_item(10)),
            (b"d", Element::new_sum_item(0)),
            (b"e", Element::new_sum_item(-7)),
        ]
    }

    fn item_children() -> Vec<(&'static [u8], Element)> {
        vec![
            (b"a", Element::new_item(b"one".to_vec())),
            (b"b", Element::new_item(b"two".to_vec())),
            (b"c", Element::new_item(b"three".to_vec())),
            (b"d", Element::new_item(b"four".to_vec())),
            (b"e", Element::new_item(b"five".to_vec())),
        ]
    }

    #[test]
    fn state_sync_sum_tree_round_trip() {
        aggregate_tree_round_trip(b"sum", Element::empty_sum_tree(), &sum_children());
    }

    #[test]
    fn state_sync_big_sum_tree_round_trip() {
        aggregate_tree_round_trip(b"big_sum", Element::empty_big_sum_tree(), &sum_children());
    }

    #[test]
    fn state_sync_count_tree_round_trip() {
        aggregate_tree_round_trip(b"count", Element::empty_count_tree(), &item_children());
    }

    #[test]
    fn state_sync_count_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"count_sum",
            Element::empty_count_sum_tree(),
            &sum_children(),
        );
    }

    #[test]
    fn state_sync_provable_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"provable_sum",
            Element::empty_provable_sum_tree(),
            &sum_children(),
        );
    }

    #[test]
    fn state_sync_provable_count_tree_round_trip() {
        aggregate_tree_round_trip(
            b"provable_count",
            Element::empty_provable_count_tree(),
            &item_children(),
        );
    }

    #[test]
    fn state_sync_provable_count_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"provable_count_sum",
            Element::empty_provable_count_sum_tree(),
            &sum_children(),
        );
    }

    #[test]
    fn state_sync_provable_count_provable_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"pcps",
            Element::empty_provable_count_provable_sum_tree(),
            &sum_children(),
        );
    }

    /// Children whose sum passes the `i64` range, so the restored totals
    /// only fit the 128-bit trees.
    fn wide_sum_children() -> Vec<(&'static [u8], Element)> {
        vec![
            (b"a", Element::new_sum_item(i64::MAX)),
            (b"b", Element::new_sum_item(i64::MAX)),
            (b"c", Element::new_sum_item(i64::MAX)),
            (b"d", Element::new_sum_item(-5)),
            (b"e", Element::new_sum_item(i64::MAX)),
        ]
    }

    #[test]
    fn state_sync_count_big_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"count_big_sum",
            Element::empty_count_big_sum_tree(),
            &wide_sum_children(),
        );
    }

    #[test]
    fn state_sync_provable_big_sum_tree_round_trip() {
        aggregate_tree_round_trip(
            b"provable_big_sum",
            Element::empty_provable_big_sum_tree(),
            &wide_sum_children(),
        );
    }

    /// A deep (6-level), many-subtree hierarchy with mixed tree types at
    /// every level, synced with a small batch size so discovery pacing
    /// crosses batch boundaries repeatedly.
    #[test]
    fn state_sync_deep_hierarchy_round_trip() {
        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);

        // Level 1..=5 under TEST_LEAF: lvl1/lvl2/lvl3/lvl4/lvl5, each
        // level carrying two sibling subtrees and a couple of items.
        let mut path: Vec<Vec<u8>> = vec![TEST_LEAF.to_vec()];
        for level in 1u8..=5 {
            let path_refs: Vec<&[u8]> = path.iter().map(|p| p.as_slice()).collect();
            let level_key = format!("lvl{level}").into_bytes();

            // The spine subtree the next level nests into.
            source
                .insert(
                    path_refs.as_slice(),
                    &level_key,
                    Element::empty_tree(),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert spine subtree");
            // A sibling aggregate subtree with content.
            let sibling_key = format!("side{level}").into_bytes();
            source
                .insert(
                    path_refs.as_slice(),
                    &sibling_key,
                    Element::empty_sum_tree(),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert sibling sum tree");
            let mut sibling_path = path.clone();
            sibling_path.push(sibling_key);
            let sibling_refs: Vec<&[u8]> = sibling_path.iter().map(|p| p.as_slice()).collect();
            for i in 0u8..3 {
                source
                    .insert(
                        sibling_refs.as_slice(),
                        &[i],
                        Element::new_sum_item(i64::from(i) * i64::from(level)),
                        None,
                        None,
                        grove_version,
                    )
                    .unwrap()
                    .expect("insert sibling sum item");
            }
            // Items alongside the subtrees.
            source
                .insert(
                    path_refs.as_slice(),
                    format!("item{level}").as_bytes(),
                    Element::new_item(vec![level; 8]),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert level item");

            path.push(level_key);
        }
        // A leaf item at the deepest level (6 levels below the root).
        let path_refs: Vec<&[u8]> = path.iter().map(|p| p.as_slice()).collect();
        source
            .insert(
                path_refs.as_slice(),
                b"deep_leaf",
                Element::new_item(b"bottom".to_vec()),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert deepest item");

        // Small batch size: discovery must park and resume repeatedly.
        let dest = run_sync_with_version(
            &source,
            grove_version,
            2,
            None,
            None,
            CURRENT_STATE_SYNC_VERSION,
        )
        .expect("deep hierarchy sync should succeed");

        assert_eq!(
            source.root_hash(None, grove_version).unwrap().unwrap(),
            dest.root_hash(None, grove_version).unwrap().unwrap(),
        );
        let deep = dest
            .get(path_refs.as_slice(), b"deep_leaf", None, grove_version)
            .unwrap()
            .expect("deepest item must be readable on destination");
        assert_eq!(deep, Element::new_item(b"bottom".to_vec()));
        let dest_issues = dest
            .verify_grovedb(None, true, false, grove_version)
            .expect("dest verify_grovedb should run");
        assert!(dest_issues.is_empty(), "got: {:?}", dest_issues);
    }

    /// The value bytes of a `KVValueHashFeatureType` chunk node are not
    /// bound by the chunk hash: the hash is computed from the carried
    /// `value_hash`, never from `H(value)`. A byzantine source can keep
    /// every hash-bound field of an honest node and substitute forged
    /// element bytes, and the chunk still verifies against the parent's
    /// commitment. Element-mode finalization derives the subtree's
    /// aggregates from exactly those bytes, so the restore must refuse
    /// them rather than commit a sum tree whose stored items and aggregate
    /// disagree with every honest node.
    #[test]
    fn state_sync_forged_element_bytes_under_honest_value_hash_rejected() {
        assert_state_sync_forged_element_rejected(
            Element::new_sum_item(1_000_000),
            crate::replication::RestoreCommitMode::Atomic,
        );
    }

    #[test]
    fn state_sync_item_to_reference_type_forgery_rejected() {
        use crate::reference_path::ReferencePathType;
        use crate::replication::RestoreCommitMode;
        for mode in [
            RestoreCommitMode::Atomic,
            RestoreCommitMode::Incremental {
                budget_bytes: 1,
                max_subtrees_in_flight: 1,
            },
        ] {
            assert_state_sync_forged_element_rejected(
                Element::new_reference_with_sum_item(
                    ReferencePathType::SiblingReference(vec![0]),
                    1_000_000,
                ),
                mode,
            );
        }
    }

    #[test]
    fn state_sync_normal_tree_value_hash_forgery_rejected() {
        use std::cell::Cell;

        use grovedb_merk::{
            proofs::{Node, Op},
            tree::value_hash,
        };
        use grovedb_storage::rocksdb_storage::RocksDbStorage;

        use crate::replication::utils::{
            decode_vec_ops, encode_vec_ops, pack_nested_bytes, unpack_nested_bytes,
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"victim",
                Element::new_item(vec![1]),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        let prefix = RocksDbStorage::build_prefix([TEST_LEAF].as_ref().into()).unwrap();
        let forged_bytes = Element::new_item(vec![2]).serialize(grove_version).unwrap();
        let forged = Cell::new(0);
        let err = run_sync_with_version(
            &source,
            grove_version,
            1,
            None,
            Some(&|_, gid, gdata| {
                if gid.get(..32) != Some(prefix.as_slice()) {
                    return gdata;
                }
                let chunks = unpack_nested_bytes(&gdata)
                    .unwrap()
                    .into_iter()
                    .map(|chunk| {
                        let ops = decode_vec_ops(&chunk)
                            .unwrap()
                            .into_iter()
                            .map(|op| match op {
                                Op::Push(Node::KV(key, bytes)) if key == b"victim" => {
                                    forged.set(forged.get() + 1);
                                    Op::Push(Node::KVValueHash(
                                        key,
                                        forged_bytes.clone(),
                                        value_hash(&bytes).unwrap(),
                                    ))
                                }
                                other => other,
                            })
                            .collect();
                        encode_vec_ops(ops).unwrap()
                    })
                    .collect();
                pack_nested_bytes(chunks).unwrap()
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("forged plain item must not commit");
        assert!(forged.get() > 0);
        assert!(format!("{err}").contains("value hash"), "{err}");
    }

    #[test]
    fn state_sync_index_reference_bytes_forgery_rejected() {
        use std::cell::Cell;

        use grovedb_merk::{
            proofs::{Node, Op},
            tree_type::TreeType,
        };

        use crate::replication::utils::{
            decode_vec_ops, encode_vec_ops, pack_nested_bytes, unpack_nested_bytes,
        };

        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);
        let forged = Cell::new(0);
        let err = run_sync_with_version(
            &source,
            grove_version,
            1,
            None,
            Some(&|tree_type, _, gdata| {
                if tree_type != TreeType::ProvableCountProvableSumTree {
                    return gdata;
                }
                let chunks = unpack_nested_bytes(&gdata)
                    .unwrap()
                    .into_iter()
                    .map(|chunk| {
                        let ops = decode_vec_ops(&chunk)
                            .unwrap()
                            .into_iter()
                            .map(|op| match op {
                                Op::Push(Node::KVValueHashFeatureType(
                                    key,
                                    bytes,
                                    hash,
                                    feature,
                                )) => {
                                    let Element::ReferenceWithSumItem(path, hops, sum, _) =
                                        Element::deserialize(&bytes, grove_version).unwrap()
                                    else {
                                        panic!("expected an index reference row");
                                    };
                                    forged.set(forged.get() + 1);
                                    let bytes = Element::ReferenceWithSumItem(
                                        path,
                                        hops,
                                        sum,
                                        Some(vec![0xFF]),
                                    )
                                    .serialize(grove_version)
                                    .unwrap();
                                    Op::Push(Node::KVValueHashFeatureType(
                                        key, bytes, hash, feature,
                                    ))
                                }
                                other => other,
                            })
                            .collect();
                        encode_vec_ops(ops).unwrap()
                    })
                    .collect();
                pack_nested_bytes(chunks).unwrap()
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("forged index row must not commit");
        assert!(forged.get() > 0);
        assert!(format!("{err}").contains("value hash"), "{err}");
    }

    #[test]
    fn state_sync_references_across_discovery_batches_round_trip() {
        use crate::reference_path::ReferencePathType::{AbsolutePathReference, SiblingReference};
        use crate::replication::RestoreCommitMode;

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"target",
                Element::new_item(vec![42]),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ref",
                Element::new_reference(SiblingReference(b"target".to_vec())),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        source
            .insert(
                [ANOTHER_TEST_LEAF].as_ref(),
                b"sums",
                Element::empty_sum_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        source
            .insert(
                [ANOTHER_TEST_LEAF, b"sums"].as_ref(),
                b"chain",
                Element::new_reference_with_sum_item(
                    AbsolutePathReference(vec![TEST_LEAF.to_vec(), b"ref".to_vec()]),
                    7,
                ),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();

        // The index row must bind this reference's stored combined hash,
        // while the reference itself binds the terminal item's bytes.
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"index",
                Element::empty_provable_count_indexed_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();
        source
            .insert_into_count_indexed_tree(
                [TEST_LEAF, b"index"].as_ref(),
                b"indexed_ref",
                Element::new_reference(AbsolutePathReference(vec![
                    ANOTHER_TEST_LEAF.to_vec(),
                    b"sums".to_vec(),
                    b"chain".to_vec(),
                ])),
                None,
                grove_version,
            )
            .unwrap()
            .unwrap();

        for mode in [
            RestoreCommitMode::Atomic,
            RestoreCommitMode::Incremental {
                budget_bytes: 1,
                max_subtrees_in_flight: 1,
            },
        ] {
            let dest = run_sync_with_version_and_mode(
                &source,
                grove_version,
                1,
                None,
                None,
                CURRENT_STATE_SYNC_VERSION,
                mode,
            )
            .expect("cross-subtree reference chain must sync");
            assert_eq!(
                source.root_hash(None, grove_version).unwrap().unwrap(),
                dest.root_hash(None, grove_version).unwrap().unwrap()
            );
            assert_eq!(
                source
                    .get_raw(
                        [ANOTHER_TEST_LEAF, b"sums"].as_ref().into(),
                        b"chain",
                        None,
                        grove_version
                    )
                    .unwrap()
                    .unwrap(),
                dest.get_raw(
                    [ANOTHER_TEST_LEAF, b"sums"].as_ref().into(),
                    b"chain",
                    None,
                    grove_version
                )
                .unwrap()
                .unwrap()
            );
            assert!(dest
                .verify_grovedb(None, true, false, grove_version)
                .unwrap()
                .is_empty());
        }
    }

    fn assert_state_sync_forged_element_rejected(
        forged_element: Element,
        mode: crate::replication::RestoreCommitMode,
    ) {
        use std::cell::Cell;

        use grovedb_merk::proofs::{Node, Op};
        use grovedb_storage::rocksdb_storage::RocksDbStorage;

        use crate::replication::utils::{
            decode_vec_ops, encode_vec_ops, pack_nested_bytes, unpack_nested_bytes,
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"sums",
                Element::empty_sum_tree(),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert sum tree");
        for i in 0..8u8 {
            source
                .insert(
                    [TEST_LEAF, b"sums"].as_ref(),
                    &[i],
                    Element::new_sum_item(5),
                    None,
                    None,
                    grove_version,
                )
                .unwrap()
                .expect("insert sum item");
        }
        let victim_path: &[&[u8]] = &[TEST_LEAF, b"sums"];
        let victim_prefix = RocksDbStorage::build_prefix(victim_path.into()).unwrap();
        let victim_key = vec![3u8];
        let forged_bytes = forged_element
            .serialize(grove_version)
            .expect("serialize forged sum item");

        let forged = Cell::new(0usize);
        let result = run_sync_with_version_and_mode(
            &source,
            grove_version,
            64,
            None,
            Some(&|_tree_type, gid: &[u8], gdata: Vec<u8>| {
                if gid.len() < 32 || gid[..32] != victim_prefix {
                    return gdata;
                }
                let locals = unpack_nested_bytes(&gdata).expect("unpack victim payload");
                let mutated: Vec<Vec<u8>> = locals
                    .into_iter()
                    .map(|local| {
                        if local.is_empty() {
                            return local;
                        }
                        let ops = decode_vec_ops(&local).expect("decode chunk ops");
                        let ops: Vec<Op> = ops
                            .into_iter()
                            .map(|op| match op {
                                Op::Push(Node::KVValueHashFeatureType(
                                    key,
                                    _honest_value,
                                    honest_value_hash,
                                    feature,
                                )) if key == victim_key => {
                                    forged.set(forged.get() + 1);
                                    Op::Push(Node::KVValueHashFeatureType(
                                        key,
                                        forged_bytes.clone(),
                                        honest_value_hash,
                                        feature,
                                    ))
                                }
                                other => other,
                            })
                            .collect();
                        encode_vec_ops(ops).expect("re-encode chunk ops")
                    })
                    .collect();
                pack_nested_bytes(mutated).expect("repack victim payload")
            }),
            CURRENT_STATE_SYNC_VERSION,
            mode,
        );
        assert!(
            forged.get() > 0,
            "the victim node must have been forged for this test to mean anything"
        );
        match result {
            Ok(dest) => {
                let element = dest
                    .get([TEST_LEAF].as_ref(), b"sums", None, grove_version)
                    .unwrap()
                    .expect("read the restored sum tree element");
                let item = dest
                    .get_raw(
                        [TEST_LEAF, b"sums"].as_ref().into(),
                        &victim_key,
                        None,
                        grove_version,
                    )
                    .unwrap()
                    .expect("read the restored victim item");
                panic!(
                    "forged element bytes were accepted: parent element {element:?}, restored \
                     victim item {item:?}"
                );
            }
            Err(err) => assert!(
                format!("{err:?}").contains("value hash"),
                "expected the value-hash binding to reject the forgery, got: {err:?}"
            ),
        }
    }

    /// `fetch_chunk` serves one bounded chunk per requested id but used to
    /// place no bound on how many ids one request may carry, so a peer
    /// could repeat a single valid id thousands of times and have the
    /// source build a response thousands of times larger than any honest
    /// one. An honest target never packs more than
    /// `CONST_GROUP_PACKING_SIZE` global ids, nor more than that many
    /// local ids per global id, and asks for exactly one page cursor per
    /// append-only subtree; anything beyond is refused up front.
    #[test]
    fn fetch_chunk_bounds_the_number_of_chunk_ids_per_request() {
        use grovedb_storage::rocksdb_storage::RocksDbStorage;

        use crate::replication::{
            non_merk_sync::NonMerkChunkId,
            utils::{encode_global_chunk_id, pack_nested_bytes},
            CONST_GROUP_PACKING_SIZE,
        };

        let grove_version = GroveVersion::latest();
        let source = make_test_grovedb(grove_version);
        source
            .insert(
                [TEST_LEAF].as_ref(),
                b"ct",
                Element::empty_commitment_tree(4).expect("valid chunk power"),
                None,
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree");
        source
            .commitment_tree_insert_raw(
                [TEST_LEAF].as_ref(),
                b"ct",
                [1u8; 32],
                [2u8; 32],
                [3u8; 32],
                vec![0u8; 216],
                None,
                grove_version,
            )
            .unwrap()
            .expect("insert commitment tree note");
        let app_hash = source
            .root_hash(None, grove_version)
            .unwrap()
            .expect("source root hash");
        let fetch = |packed: Vec<u8>| {
            source.fetch_chunk(
                packed.as_slice(),
                None,
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
        };
        let assert_bounded = |err: crate::Error, what: &str| {
            assert!(
                format!("{err}").contains("too many"),
                "{what}: expected a descriptive bound error, got {err}"
            );
        };

        // Global ids per request: the honest maximum is served, one more
        // is refused.
        let honest_max = pack_nested_bytes(vec![app_hash.to_vec(); CONST_GROUP_PACKING_SIZE])
            .expect("pack honest maximum");
        fetch(honest_max).expect("the honest maximum number of global ids must be served");
        let too_many = pack_nested_bytes(vec![app_hash.to_vec(); CONST_GROUP_PACKING_SIZE + 1])
            .expect("pack one too many");
        assert_bounded(
            fetch(too_many).expect_err("one global id beyond the bound must be refused"),
            "global ids",
        );

        // Local ids per global id, on an ordinary Merk subtree.
        let tx = source.start_transaction();
        let (merk, root_key, tree_type, _element) = source
            .open_merk_for_replication([TEST_LEAF].as_ref().into(), &tx, grove_version)
            .expect("open test leaf for replication");
        drop(merk);
        let leaf_path: &[&[u8]] = &[TEST_LEAF];
        let leaf_prefix = RocksDbStorage::build_prefix(leaf_path.into()).unwrap();
        let honest_max = encode_global_chunk_id(
            leaf_prefix,
            root_key.clone(),
            tree_type,
            vec![vec![]; CONST_GROUP_PACKING_SIZE],
        )
        .expect("encode honest maximum");
        fetch(pack_nested_bytes(vec![honest_max]).expect("pack"))
            .expect("the honest maximum number of local ids must be served");
        let too_many = encode_global_chunk_id(
            leaf_prefix,
            root_key,
            tree_type,
            vec![vec![]; CONST_GROUP_PACKING_SIZE + 1],
        )
        .expect("encode one too many");
        assert_bounded(
            fetch(pack_nested_bytes(vec![too_many]).expect("pack"))
                .expect_err("one local id beyond the bound must be refused"),
            "local ids",
        );

        // Page cursors per append-only subtree: exactly one.
        let (merk, ct_root_key, ct_tree_type, _element) = source
            .open_merk_for_replication([TEST_LEAF, b"ct"].as_ref().into(), &tx, grove_version)
            .expect("open commitment tree for replication");
        drop(merk);
        let ct_path: &[&[u8]] = &[TEST_LEAF, b"ct"];
        let ct_prefix = RocksDbStorage::build_prefix(ct_path.into()).unwrap();
        let cursor = NonMerkChunkId {
            start: 0,
            state: 1,
            param: 4,
        }
        .encode();
        let one = encode_global_chunk_id(
            ct_prefix,
            ct_root_key.clone(),
            ct_tree_type,
            vec![cursor.clone()],
        )
        .expect("encode one cursor");
        fetch(pack_nested_bytes(vec![one]).expect("pack"))
            .expect("a single page cursor must be served");
        let two = encode_global_chunk_id(
            ct_prefix,
            ct_root_key,
            ct_tree_type,
            vec![cursor.clone(), cursor],
        )
        .expect("encode two cursors");
        assert_bounded(
            fetch(pack_nested_bytes(vec![two]).expect("pack"))
                .expect_err("a second page cursor in one request must be refused"),
            "page cursors",
        );
    }

    /// Issue #883: a local chunk id is a Merk traversal instruction, and a
    /// subtree of height `h` has no node deeper than `h - 1` steps. The
    /// producer used to backtrack an over-depth id one recursion level per
    /// byte before failing, so a peer could make the source do work (and
    /// consume stack) proportional to its request rather than to the tree.
    /// Through the public `fetch_chunk` path such an id is now refused with
    /// a descriptive error, while the honest root id keeps being served.
    #[test]
    fn fetch_chunk_rejects_chunk_id_longer_than_subtree_depth() {
        let handle = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                use grovedb_storage::rocksdb_storage::RocksDbStorage;

                use crate::replication::utils::{encode_global_chunk_id, pack_nested_bytes};

                let grove_version = GroveVersion::latest();
                let source = make_test_grovedb(grove_version);
                for i in 0..15u8 {
                    source
                        .insert(
                            [TEST_LEAF].as_ref(),
                            &[i],
                            Element::new_item(vec![i]),
                            None,
                            None,
                            grove_version,
                        )
                        .unwrap()
                        .expect("insert item");
                }
                let tx = source.start_transaction();
                let (merk, root_key, tree_type, _element) = source
                    .open_merk_for_replication([TEST_LEAF].as_ref().into(), &tx, grove_version)
                    .expect("open test leaf for replication");
                let height = merk.height().expect("non-empty subtree") as usize;
                drop(merk);
                drop(tx);
                let leaf_path: &[&[u8]] = &[TEST_LEAF];
                let leaf_prefix = RocksDbStorage::build_prefix(leaf_path.into()).unwrap();

                let fetch = |local_id: Vec<u8>| {
                    let global = encode_global_chunk_id(
                        leaf_prefix,
                        root_key.clone(),
                        tree_type,
                        vec![local_id],
                    )
                    .expect("encode global chunk id");
                    source.fetch_chunk(
                        pack_nested_bytes(vec![global]).expect("pack").as_slice(),
                        None,
                        CURRENT_STATE_SYNC_VERSION,
                        grove_version,
                    )
                };
                let assert_refused = |err: crate::Error, what: &str| {
                    let message = format!("{err}");
                    assert!(
                        message.contains("traversal instruction"),
                        "{what}: expected a traversal-instruction error, got {message}"
                    );
                };

                fetch(vec![]).expect("the root chunk id must be served");
                // the deepest node the subtree has is still a valid request
                fetch(vec![1u8; height - 1]).expect("an id at the depth bound must be served");
                assert_refused(
                    fetch(vec![1u8; height]).expect_err("an id past the leaves must be refused"),
                    "one past the depth bound",
                );
                assert_refused(
                    fetch(vec![0u8; 1_000_000])
                        .expect_err("a request-length-driven id must be refused"),
                    "a million-step id",
                );
            })
            .expect("spawn thread");
        handle
            .join()
            .expect("an over-depth chunk id must not overflow the stack");
    }

    /// A header page must carry exactly a header and a root chunk; any
    /// other section count is refused before the header is even decoded.
    #[test]
    fn state_sync_indexed_header_page_with_wrong_section_count_rejected() {
        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);

        let err = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            Some(&|tree_type, _gid: &[u8], gdata: Vec<u8>| {
                use crate::replication::utils::{pack_nested_bytes, unpack_nested_bytes};
                if !tree_type.is_indexed_primary() {
                    return gdata;
                }
                let locals = unpack_nested_bytes(&gdata).expect("unpack header payload");
                let mut sections = unpack_nested_bytes(&locals[0]).expect("unpack header sections");
                sections.push(Vec::new());
                pack_nested_bytes(vec![pack_nested_bytes(sections).expect("repack sections")])
                    .expect("repack payload")
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("a three-section header page must be rejected");
        assert!(
            format!("{err:?}").contains("exactly a header and a root chunk"),
            "got: {err:?}"
        );
    }

    /// A header whose axis tags differ from the element's configured axes
    /// is refused when it is registered, before any secondary is opened.
    #[test]
    fn state_sync_indexed_header_with_foreign_axis_tags_rejected() {
        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);

        let err = run_sync_with_version(
            &source,
            grove_version,
            64,
            None,
            Some(&|tree_type, _gid: &[u8], gdata: Vec<u8>| {
                if !tree_type.is_indexed_primary() {
                    return gdata;
                }
                mutate_indexed_header_page(gdata, |mut header_bytes, ops| {
                    // Layout: primary hash (32) | count (1) | tag (1) | hash.
                    // The PSIT's single axis is Sum (tag 1); claim Count.
                    assert_eq!(
                        header_bytes[33], 1,
                        "sanity: PSIT header carries the sum axis"
                    );
                    header_bytes[33] = 0;
                    (header_bytes, ops)
                })
            }),
            CURRENT_STATE_SYNC_VERSION,
        )
        .map(|_| ())
        .expect_err("a header with foreign axis tags must be rejected");
        assert!(
            format!("{err:?}").contains("do not match the element's configured axes"),
            "got: {err:?}"
        );
    }

    /// Every peer-controlled field of an indexed header request is
    /// rejected descriptively on the source: a request that is not alone
    /// in its global chunk, an unknown axis tag, a primary root key that
    /// opens nothing, and a dropped secondary root key for a populated
    /// secondary. (A secondary root key that names no node opens as an
    /// empty Merk and is answered with the NULL hash, which the target's
    /// joint verification then rejects.)
    #[test]
    fn fetch_chunk_rejects_malformed_indexed_header_requests() {
        use grovedb_storage::rocksdb_storage::RocksDbStorage;

        use crate::replication::{
            indexed_sync::IndexedHeaderRequest,
            utils::{encode_global_chunk_id, pack_nested_bytes},
        };

        let grove_version = GroveVersion::latest();
        let source = tamper_test_psit_source(grove_version);
        let tx = source.start_transaction();
        let (merk, root_key, tree_type, element) = source
            .open_merk_for_replication([TEST_LEAF, b"psit"].as_ref().into(), &tx, grove_version)
            .expect("open indexed primary for replication");
        drop(merk);
        assert!(tree_type.is_indexed_primary(), "sanity: {tree_type:?}");
        let secondary_root_key = match element {
            Some(Element::ProvableSumIndexedTree(_, secondary_root_key, ..)) => secondary_root_key,
            other => panic!("sanity: expected a PSIT element, got {other:?}"),
        };
        assert!(secondary_root_key.is_some(), "sanity: populated secondary");
        let path: &[&[u8]] = &[TEST_LEAF, b"psit"];
        let prefix = RocksDbStorage::build_prefix(path.into()).unwrap();
        let fetch = |global_id: Vec<u8>| {
            source.fetch_chunk(
                &pack_nested_bytes(vec![global_id]).expect("pack"),
                Some(&tx),
                CURRENT_STATE_SYNC_VERSION,
                grove_version,
            )
        };
        let valid_request = IndexedHeaderRequest {
            axes: vec![(1, None)],
        }
        .encode();

        let err = fetch(
            encode_global_chunk_id(
                prefix,
                root_key.clone(),
                tree_type,
                vec![valid_request.clone(), vec![]],
            )
            .unwrap(),
        )
        .expect_err("a header request bundled with another id must be refused");
        assert!(
            format!("{err}").contains("must be the only chunk id"),
            "{err}"
        );

        let err = fetch(
            encode_global_chunk_id(
                prefix,
                root_key.clone(),
                tree_type,
                vec![IndexedHeaderRequest {
                    axes: vec![(0xFF, None)],
                }
                .encode()],
            )
            .unwrap(),
        )
        .expect_err("an unknown axis tag must be refused");
        assert!(
            format!("{err}").contains("invalid axis tag in indexed header request"),
            "{err}"
        );

        let err = fetch(
            encode_global_chunk_id(
                prefix,
                Some(b"no such node".to_vec()),
                tree_type,
                vec![IndexedHeaderRequest {
                    axes: vec![(1, secondary_root_key)],
                }
                .encode()],
            )
            .unwrap(),
        )
        .expect_err("a primary root key that opens nothing must be refused");
        // The layered Merk opens (a root key is only a pointer) but has no
        // root node to chunk from, so the refusal comes from the producer.
        assert!(
            format!("{err}").contains("failed to create indexed primary chunk producer"),
            "{err}"
        );

        // Without a root key the source opens the secondary through its
        // persisted base root as a `NormalTree`, whose family is not the
        // secondary's; it is refused rather than hashed under that type.
        let err = fetch(
            encode_global_chunk_id(prefix, root_key, tree_type, vec![valid_request]).unwrap(),
        )
        .expect_err("a dropped secondary root key for a populated secondary must be refused");
        assert!(
            format!("{err}").contains("does not belong to the subtree"),
            "{err}"
        );
    }

    /// The commit mode reports whether it ever commits early, and the
    /// session constructors honour the replication feature gate like the
    /// rest of the versioned API.
    #[test]
    fn commit_mode_predicate_and_session_version_gate() {
        use crate::replication::RestoreCommitMode;

        assert!(!RestoreCommitMode::Atomic.is_incremental());
        assert!(RestoreCommitMode::incremental().is_incremental());
        assert!(RestoreCommitMode::Incremental {
            budget_bytes: 1,
            max_subtrees_in_flight: 0,
        }
        .is_incremental());

        let mut gated = GroveVersion::latest().clone();
        gated.grovedb_versions.replication.start_snapshot_syncing = 1;
        let dest = make_empty_grovedb();
        let err = dest
            .start_syncing_session([0u8; 32], 64, CURRENT_STATE_SYNC_VERSION, &gated)
            .map(|_| ())
            .expect_err("an unknown feature version must be refused");
        assert!(
            matches!(err, crate::Error::VersionError(_)),
            "expected a version error, got {err:?}"
        );
    }
}
