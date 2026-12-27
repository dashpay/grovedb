use std::sync::{Arc, Mutex};

use incrementalmerkletree::{Marking, Position, Retention};
use rusqlite::Connection;

use crate::{test_utils::test_leaf, ClientPersistentCommitmentTree, CommitmentTreeError};

fn checkpoint(id: u32, marking: Marking) -> Retention<u32> {
    Retention::Checkpoint { id, marking }
}

fn memory_tree(max_checkpoints: usize) -> ClientPersistentCommitmentTree {
    let conn = Connection::open_in_memory().unwrap();
    ClientPersistentCommitmentTree::open(conn, max_checkpoints).unwrap()
}

fn assert_same(
    one_by_one: &ClientPersistentCommitmentTree,
    batched: &ClientPersistentCommitmentTree,
    depths: usize,
    seed: u64,
) {
    let last = one_by_one.max_leaf_position().unwrap();
    assert_eq!(batched.max_leaf_position().unwrap(), last, "seed {seed}");
    assert_eq!(
        batched.anchor().unwrap(),
        one_by_one.anchor().unwrap(),
        "seed {seed}"
    );
    for position in 0..last.map_or(0, |p| u64::from(p) + 1) {
        for depth in 0..depths {
            let witness = |tree: &ClientPersistentCommitmentTree| {
                tree.witness(Position::from(position), depth)
                    .map(|path| path.map(|path| (path.position(), path.auth_path())))
                    .map_err(|e| e.to_string())
            };
            assert_eq!(
                witness(batched),
                witness(one_by_one),
                "seed {seed}, position {position}, depth {depth}"
            );
        }
    }
}

#[test]
fn append_batch_matches_single_appends() {
    for seed in 0..8u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let max_checkpoints = 1 + next(5) as usize;
        let checkpoint_every = 2 + next(12);
        let mut one_by_one = memory_tree(max_checkpoints);
        let mut batched = memory_tree(max_checkpoints);
        let mut leaves = 0;
        let mut id = 0;
        for _ in 0..4 {
            let notes: Vec<_> = (0..next(24))
                .map(|_| {
                    let retention = if next(checkpoint_every) == 0 {
                        id += 1 + next(3) as u32;
                        let marking = [Marking::None, Marking::Marked][next(2) as usize];
                        checkpoint(id, marking)
                    } else {
                        [Retention::Marked, Retention::Ephemeral][next(2) as usize]
                    };
                    leaves += 1;
                    (test_leaf(leaves), retention)
                })
                .collect();
            for (cmx, retention) in &notes {
                one_by_one.append(*cmx, *retention).unwrap();
            }
            batched.append_batch(notes).unwrap();
            if next(2) == 0 {
                id += 1;
                assert_eq!(
                    batched.checkpoint(id).unwrap(),
                    one_by_one.checkpoint(id).unwrap()
                );
            }
            assert_eq!(batched.anchor().unwrap(), one_by_one.anchor().unwrap());
        }
        assert_same(&one_by_one, &batched, max_checkpoints + 1, seed);
    }
}

#[test]
fn append_batch_without_notes_changes_nothing() {
    let mut tree = memory_tree(100);
    let empty = tree.anchor().unwrap();
    tree.append_batch([]).unwrap();
    assert_eq!(tree.max_leaf_position().unwrap(), None);
    assert_eq!(tree.anchor().unwrap(), empty);
}

#[test]
fn append_batch_refuses_bad_notes_before_writing() {
    let mut tree = memory_tree(100);
    tree.append(test_leaf(0), checkpoint(5, Marking::Marked))
        .unwrap();
    let anchor = tree.anchor().unwrap();
    let good = |i| (test_leaf(i), Retention::Marked);

    let err = tree
        .append_batch([good(1), ([0xff; 32], Retention::Marked), good(2)])
        .unwrap_err();
    assert!(matches!(err, CommitmentTreeError::InvalidFieldElement));

    for (ids, provided, max) in [([5, 6], 5, 5), ([6, 6], 6, 6), ([8, 7], 7, 8)] {
        let notes = ids.map(|id| (test_leaf(id as u64), checkpoint(id, Marking::None)));
        let err = tree
            .append_batch([good(1)].into_iter().chain(notes))
            .unwrap_err();
        match err {
            CommitmentTreeError::CheckpointOutOfOrder {
                provided: p,
                max: m,
            } => assert_eq!((p, m), (provided, max)),
            other => panic!("unexpected error: {other}"),
        }
    }

    assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(0)));
    assert_eq!(tree.anchor().unwrap(), anchor);
}

#[test]
fn append_batch_storage_error_undoes_every_shard() {
    let conn = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
    let mut tree =
        ClientPersistentCommitmentTree::open_on_shared_connection(conn.clone(), 100).unwrap();
    tree.append(test_leaf(0), Retention::Marked).unwrap();
    let anchor = tree.anchor().unwrap();
    conn.lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_third_shard BEFORE INSERT ON commitment_tree_shards
             WHEN NEW.shard_index = 2 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();

    let notes: Vec<_> = (1..60).map(|i| (test_leaf(i), Retention::Marked)).collect();
    let err = tree.append_batch(notes.clone()).unwrap_err();
    assert!(err.to_string().contains("injected"), "{err}");
    assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(0)));
    assert_eq!(tree.anchor().unwrap(), anchor);

    conn.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_third_shard")
        .unwrap();
    tree.append_batch(notes).unwrap();
    assert_eq!(tree.max_leaf_position().unwrap(), Some(Position::from(59)));
}
