//! The V0 proof envelope is served only by the grove versions whose provers
//! emit it (`proof.reject_v0_envelope`).

use grovedb_version::{
    error::GroveVersionError,
    version::{v1::GROVE_V1, v2::GROVE_V2, v3::GROVE_V3, v4::GROVE_V4, v5::GROVE_V5, GroveVersion},
};

use crate::{
    operations::proof::GroveDBProof,
    query::PathTrunkChunkQuery,
    query_result_type::PathKeyOptionalElementTrio,
    tests::{common::EMPTY_PATH, make_empty_grovedb, make_test_grovedb, TempGroveDb, TEST_LEAF},
    Element, Error, GroveDb, PathQuery, Query, SizedQuery, VerifyOptions,
};

const V0_VERSIONS: [&GroveVersion; 2] = [&GROVE_V1, &GROVE_V2];
const V1_VERSIONS: [&GroveVersion; 3] = [&GROVE_V3, &GROVE_V4, &GROVE_V5];

const KEY: &[u8] = b"item";
const COUNT_TREE: &[u8] = b"counts";

type EntryPoint = (
    &'static str,
    fn(&[u8], &GroveVersion) -> Result<[u8; 32], Error>,
);

fn key_query() -> PathQuery {
    PathQuery::new(
        vec![TEST_LEAF.to_vec()],
        SizedQuery::new(Query::new_single_key(KEY.to_vec()), Some(1), None),
    )
}

fn trunk_query() -> PathTrunkChunkQuery {
    PathTrunkChunkQuery::new(vec![COUNT_TREE.to_vec()], 2)
}

fn decode(proof: &[u8]) -> GroveDBProof {
    let config = bincode::config::standard()
        .with_big_endian()
        .with_no_limit();
    bincode::decode_from_slice(proof, config)
        .expect("decode proof")
        .0
}

fn options() -> VerifyOptions {
    VerifyOptions {
        absence_proofs_for_non_existing_searched_keys: false,
        verify_proof_succinctness: true,
        include_empty_trees_in_result: false,
    }
}

const KEY_SELECTION_ENTRY_POINTS: [EntryPoint; 17] = [
    ("verify_query", |p, v| {
        GroveDb::verify_query(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_query_with_options", |p, v| {
        GroveDb::verify_query_with_options(p, &key_query(), options(), v).map(|r| r.0)
    }),
    ("verify_query_with_absence_proof", |p, v| {
        GroveDb::verify_query_with_absence_proof(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_query_get_parent_tree_info", |p, v| {
        GroveDb::verify_query_get_parent_tree_info(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_query_get_parent_tree_info_with_options", |p, v| {
        GroveDb::verify_query_get_parent_tree_info_with_options(p, &key_query(), options(), v)
            .map(|r| r.0)
    }),
    ("verify_query_with_chained_path_queries", |p, v| {
        let next = |_: Vec<PathKeyOptionalElementTrio>| Some(key_query());
        GroveDb::verify_query_with_chained_path_queries(p, &key_query(), vec![next], v).map(|r| r.0)
    }),
    ("verify_subset_query", |p, v| {
        GroveDb::verify_subset_query(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_subset_query_with_absence_proof", |p, v| {
        GroveDb::verify_subset_query_with_absence_proof(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_subset_query_get_parent_tree_info", |p, v| {
        GroveDb::verify_subset_query_get_parent_tree_info(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_query_raw", |p, v| {
        GroveDb::verify_query_raw(p, &key_query(), v).map(|r| r.0)
    }),
    ("verify_path_query", |p, v| {
        GroveDb::verify_path_query(p, &key_query(), v).map(|r| *r.root_hash())
    }),
    ("GroveDBProof::verify", |p, v| {
        decode(p).verify(&key_query(), v).map(|r| r.0)
    }),
    ("GroveDBProof::verify_with_options", |p, v| {
        decode(p)
            .verify_with_options(&key_query(), options(), v)
            .map(|r| r.0)
    }),
    ("GroveDBProof::verify_raw", |p, v| {
        decode(p).verify_raw(&key_query(), v).map(|r| r.0)
    }),
    ("GroveDBProof::verify_subset", |p, v| {
        decode(p).verify_subset(&key_query(), v).map(|r| r.0)
    }),
    ("GroveDBProof::verify_with_absence_proof", |p, v| {
        decode(p)
            .verify_with_absence_proof(&key_query(), v)
            .map(|r| r.0)
    }),
    ("GroveDBProof::verify_subset_with_absence_proof", |p, v| {
        decode(p)
            .verify_subset_with_absence_proof(&key_query(), v)
            .map(|r| r.0)
    }),
];

const TRUNK_ENTRY_POINT: EntryPoint = ("verify_trunk_chunk_proof", |p, v| {
    GroveDb::verify_trunk_chunk_proof(p, &trunk_query(), v).map(|r| r.0)
});

fn key_db(version: &GroveVersion) -> TempGroveDb {
    let db = make_test_grovedb(version);
    db.insert(
        [TEST_LEAF].as_ref(),
        KEY,
        Element::new_item(b"value".to_vec()),
        None,
        None,
        version,
    )
    .unwrap()
    .expect("insert item");
    db
}

fn trunk_db(version: &GroveVersion) -> TempGroveDb {
    let db = make_empty_grovedb();
    db.insert(
        EMPTY_PATH,
        COUNT_TREE,
        Element::empty_count_tree(),
        None,
        None,
        version,
    )
    .unwrap()
    .expect("insert count tree");
    for i in 0u8..15 {
        db.insert(
            [COUNT_TREE].as_ref(),
            &[i],
            Element::new_item(vec![i]),
            None,
            None,
            version,
        )
        .unwrap()
        .expect("insert item");
    }
    db
}

fn key_proof(version: &GroveVersion) -> (Vec<u8>, [u8; 32]) {
    let db = key_db(version);
    let proof = db
        .prove_query(&key_query(), None, version)
        .unwrap()
        .expect("prove query");
    (proof, db.root_hash(None, version).unwrap().unwrap())
}

fn trunk_proof(version: &GroveVersion) -> (Vec<u8>, [u8; 32]) {
    let db = trunk_db(version);
    let proof = db
        .prove_trunk_chunk(&trunk_query(), version)
        .unwrap()
        .expect("prove trunk chunk");
    (proof, db.root_hash(None, version).unwrap().unwrap())
}

fn is_v0(proof: &[u8]) -> bool {
    matches!(decode(proof), GroveDBProof::V0(_))
}

fn assert_accepted((name, verify): &EntryPoint, proof: &[u8], root: [u8; 32], v: &GroveVersion) {
    let verified = verify(proof, v)
        .unwrap_or_else(|e| panic!("{name} under grove v{}: {e:?}", v.protocol_version));
    assert_eq!(verified, root, "{name} under grove v{}", v.protocol_version);
}

fn assert_v0_rejected((name, verify): &EntryPoint, proof: &[u8], v: &GroveVersion) {
    match verify(proof, v) {
        Err(Error::NotSupported(message)) if message.contains("V0 proof envelopes") => {}
        other => panic!(
            "{name} under grove v{} must refuse a V0 envelope, got {other:?}",
            v.protocol_version
        ),
    }
}

#[test]
fn v0_envelopes_verify_under_the_versions_that_emit_them() {
    for version in V0_VERSIONS {
        let (proof, root) = key_proof(version);
        assert!(is_v0(&proof));
        for entry_point in &KEY_SELECTION_ENTRY_POINTS {
            assert_accepted(entry_point, &proof, root, version);
        }

        let (proof, root) = trunk_proof(version);
        assert!(is_v0(&proof));
        assert_accepted(&TRUNK_ENTRY_POINT, &proof, root, version);
    }
}

#[test]
fn v0_envelopes_are_rejected_from_v3() {
    for emitter in V0_VERSIONS {
        let (key_proof, _) = key_proof(emitter);
        let (trunk_proof, _) = trunk_proof(emitter);
        assert!(is_v0(&key_proof) && is_v0(&trunk_proof));
        for version in V1_VERSIONS {
            for entry_point in &KEY_SELECTION_ENTRY_POINTS {
                assert_v0_rejected(entry_point, &key_proof, version);
            }
            assert_v0_rejected(&TRUNK_ENTRY_POINT, &trunk_proof, version);
        }
    }
}

#[test]
fn v1_envelopes_verify_from_v3() {
    for version in V1_VERSIONS {
        let (proof, root) = key_proof(version);
        assert!(!is_v0(&proof));
        for entry_point in &KEY_SELECTION_ENTRY_POINTS {
            assert_accepted(entry_point, &proof, root, version);
        }

        let (proof, root) = trunk_proof(version);
        assert!(!is_v0(&proof));
        assert_accepted(&TRUNK_ENTRY_POINT, &proof, root, version);
    }
}

#[test]
fn an_unknown_gate_version_is_reported() {
    let mut version = GROVE_V2.clone();
    version.grovedb_versions.operations.proof.reject_v0_envelope = 2;
    let (key_proof, _) = key_proof(&GROVE_V2);
    let (trunk_proof, _) = trunk_proof(&GROVE_V2);
    let cases = KEY_SELECTION_ENTRY_POINTS
        .iter()
        .map(|entry_point| (entry_point, &key_proof))
        .chain([(&TRUNK_ENTRY_POINT, &trunk_proof)]);
    for ((name, verify), proof) in cases {
        let error = verify(proof, &version).expect_err(name);
        assert!(
            matches!(
                error,
                Error::VersionError(GroveVersionError::UnknownVersionMismatch { received: 2, .. })
            ),
            "{name}: {error:?}"
        );
    }
}
