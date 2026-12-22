//! What a snapshot that is held costs (`transactions.md` PN7, FL5, PV3):
//! no commit waits for it, and the pool keeps for it the page versions it
//! can see and no others.
//!
//! The sessions of these tests have none of the database's threads
//! ([`open_at_rest`]). A turn of write-back is made by a commit that finds
//! write-back over its bounds and by nobody else, so the same commits
//! make the same turns in every run, and two sessions that are given the
//! same commits can be compared commit by commit. Each test runs one
//! workload on two sessions, one with a snapshot held from the first
//! commit of the workload on and one with none.

use lignin_store::flush::FlushConfig;

use super::*;

const SUBTREE: u8 = 1;

/// A database with one subtree and no thread of its own. Its committers
/// are made to wait at `pending` bytes of pending values and at 32 page
/// versions that wait to be written back.
fn at_rest(dir: &Path, cache_size: usize, pending: usize) -> Db {
    let mut flush = FlushConfig::new(PageSize::MIN);
    flush.max_pending_bytes = pending;
    flush.max_unwritten = 32;
    let options = Options {
        cache_size,
        flush: Some(flush),
        ..options()
    };
    let db = open_at_rest(dir, &options).expect("a new database");
    let entered = SubtreeWrite::Enter {
        subtree: subtree(SUBTREE),
        tree_type: b"t",
        host: None,
    };
    let batch = Batch {
        subtrees: &[entered],
        ..Batch::default()
    };
    db.write(&batch, &mut NoStaleHashes).expect("entered");
    db
}

fn write(db: &Db, records: &[RecordWrite<'_>]) {
    let batch = Batch {
        records,
        ..Batch::default()
    };
    db.write(&batch, &mut NoStaleHashes).expect("a commit");
}

/// `len` bytes that no other `seed` gives.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    (0..len).map(next).collect()
}

/// One value of 8 KiB a commit, over 8 keys, back to back. Each commit
/// supersedes a page version whose values are still pending, and
/// write-back keeps that version in the pool for its readers, with its
/// values: in 400 commits that is a hundred times write-back's bound on
/// pending values.
///
/// The versions that were born after the snapshot go as they do with
/// none, and the one that the snapshot reads is not what a commit waits
/// for (FL5). So the session with the snapshot waits for room as often as
/// the one without, commit by commit, never in vain (PN7), and keeps one
/// value more.
#[test]
fn commits_under_a_held_snapshot_wait_as_they_do_without_one() {
    const VALUE: usize = 8 << 10;
    let (with, without) = (temp(), temp());
    let held = at_rest(with.path(), 16 << 20, 8 * VALUE);
    let free = at_rest(without.path(), 16 << 20, 8 * VALUE);
    let key = |number: u64| format!("key{:02}", number % 8).into_bytes();
    let put = |db: &Db, round: u64| {
        let (key, value) = (key(round), bytes(round, VALUE));
        write(
            db,
            &[RecordWrite::put(
                Column::Aux,
                subtree(SUBTREE),
                &key,
                &value,
            )],
        );
    };

    // The snapshot is taken with the first value pending: it reads a page
    // version that the next commit supersedes before the value is placed.
    put(&held, 0);
    put(&free, 0);
    let snapshot = held.snapshot();
    let mut most_held = 0;
    for round in 1..=400 {
        put(&held, round);
        put(&free, round);
        let (under, beside) = (held.stats().store.watch, free.stats().store.watch);
        assert_eq!(under.room_stalls, 0, "commit {round} waited in vain");
        assert_eq!(
            under.room_waits, beside.room_waits,
            "commit {round}: the waits for room with a snapshot and without"
        );
        assert_eq!(under.pending_value_bytes, beside.pending_value_bytes);
        most_held = most_held.max(under.held_value_bytes);
        // What is kept for readers beyond what the session without a
        // snapshot keeps is what the snapshot reads: the first value.
        assert!(
            under.held_value_bytes <= beside.held_value_bytes + VALUE,
            "commit {round}: {} bytes are kept for readers, and {} with no snapshot",
            under.held_value_bytes,
            beside.held_value_bytes
        );
    }
    assert!(held.stats().store.watch.room_waits > 0, "the bound was met");
    assert!(most_held >= VALUE, "the snapshot's version was kept");

    // The snapshot reads what it read when it was taken.
    let operation = snapshot.operation();
    let opened = operation.open(subtree(SUBTREE)).expect("a read");
    let opened = opened.expect("the subtree was entered");
    let mut value = Vec::new();
    assert!(opened
        .get(Column::Aux, &key(0), &mut value)
        .expect("a read"));
    assert_eq!(value, bytes(0, VALUE));
    drop(opened);
    drop(operation);
    drop(snapshot);

    // With the snapshot gone the two sessions keep the same.
    put(&held, 401);
    put(&free, 401);
    let (under, beside) = (held.stats().store.watch, free.stats().store.watch);
    assert_eq!(under.held_value_bytes, beside.held_value_bytes);
    held.close().expect("closed");
    free.close().expect("closed");
}

/// Each commit puts 100 new records of 200 bytes and deletes the 100 of
/// the commit before, so what the subtree holds stays the same size, and
/// pages are made and freed commit after commit. A page that is freed
/// before write-back wrote it keeps its unwritten versions in the pool,
/// not evictable and counted by no bound of write-back, for the readers
/// that can see them.
///
/// A page that was made and freed after the snapshot keeps nothing for
/// it. So the session with the snapshot holds the frames the session
/// without one holds, and those of the page versions the snapshot reads:
/// the pool stays within its size and what a pin can see, however many
/// pages are made and freed under the snapshot.
#[test]
fn pages_made_and_freed_under_a_held_snapshot_stay_in_no_frame() {
    const CACHE: usize = 2 << 20;
    const ROUNDS: u64 = 300;
    let (with, without) = (temp(), temp());
    let held = at_rest(with.path(), CACHE, 32 << 20);
    let free = at_rest(without.path(), CACHE, 32 << 20);
    let key = |round: u64, record: u64| format!("key{:08}", round * 100 + record).into_bytes();
    let churn = |db: &Db, round: u64| {
        let puts: Vec<(Vec<u8>, Vec<u8>)> = (0..100)
            .map(|record| (key(round, record), bytes(round * 100 + record, 200)))
            .collect();
        let gone: Vec<Vec<u8>> = match round {
            0 => Vec::new(),
            _ => (0..100).map(|record| key(round - 1, record)).collect(),
        };
        let column = Column::Aux;
        let puts = (puts.iter())
            .map(|(key, value)| RecordWrite::put(column, subtree(SUBTREE), key, value));
        let gone = (gone.iter()).map(|key| RecordWrite::delete(column, subtree(SUBTREE), key));
        let records: Vec<RecordWrite<'_>> = puts.chain(gone).collect();
        write(db, &records);
    };

    churn(&held, 0);
    churn(&free, 0);
    let snapshot = held.snapshot();
    let frame = PageSize::MIN.get();
    // The page versions the snapshot can see, generously: what the subtree
    // held when it was taken is 100 records of 200 bytes, under 8 pages.
    const SEEN: usize = 8;
    let (mut freed, mut most_kept) = (0, 0);
    for round in 1..=ROUNDS {
        churn(&held, round);
        churn(&free, round);
        let (under, beside) = (held.stats(), free.stats());
        freed = under.ids.retired.max(freed);
        let kept = held.shared.store.pool.census().held;
        let kept_beside = free.shared.store.pool.census().held;
        most_kept = most_kept.max(kept);
        assert!(
            kept <= kept_beside + SEEN,
            "commit {round}: {kept} page versions are kept for readers, and {kept_beside} with \
             no snapshot"
        );
        assert!(
            under.memory.held <= beside.memory.held + SEEN * 2 * frame,
            "commit {round}: the pool holds {} bytes, and {} with no snapshot",
            under.memory.held,
            beside.memory.held
        );
    }
    // The workload did free pages under the snapshot, by the hundred, and
    // the snapshot kept the ids of every one: what it no longer keeps is
    // their frames.
    assert!(freed > 2 * ROUNDS, "{freed} ids wait for the snapshot");
    assert!(
        most_kept <= SEEN + 32 + 8,
        "{most_kept} page versions were kept"
    );

    // The snapshot reads the records of the first commit, which the
    // second deleted.
    let operation = snapshot.operation();
    let opened = operation.open(subtree(SUBTREE)).expect("a read");
    let opened = opened.expect("the subtree was entered");
    for record in [0, 57, 99] {
        let mut value = Vec::new();
        assert!(opened
            .get(Column::Aux, &key(0, record), &mut value)
            .expect("a read"));
        assert_eq!(value, bytes(record, 200));
    }
    drop(opened);
    drop(operation);
    drop(snapshot);
    held.close().expect("closed");
    free.close().expect("closed");
}
