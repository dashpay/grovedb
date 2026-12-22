//! What a snapshot that is held costs (`transactions.md` PN7, FL5, PV3):
//! no commit waits for it, and the pool keeps for it the page versions it
//! can see and no others.
//!
//! The sessions of these tests have none of the database's threads
//! ([`open_at_rest`]). A turn of write-back is made by a commit that finds
//! write-back over its bounds and by nobody else, so the same commits
//! make the same turns in every run, and two sessions that are given the
//! same commits can be compared commit by commit. Each test runs one
//! workload on two sessions, one with a snapshot that is taken at one of
//! the first commits of the workload and held to its end, and one with
//! none.

use lignin_format::manifest::FileState;
use lignin_store::flush::FlushConfig;

use super::*;
use crate::snapshot::Snapshot;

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

/// One value of 8 KiB a commit, over 8 keys, back to back. Three commits
/// in four supersede a page version whose values are still pending, with
/// one, two and three values. At the fourth write-back takes a turn and
/// keeps those versions in the pool for their readers, with their
/// values: 48 KiB a turn, and in 400 commits 75 times write-back's bound
/// on pending values.
///
/// The snapshot is taken with three values pending, at the last commit
/// before the first turn of write-back: the page version it reads is kept
/// with all three for as long as it lives. The versions that were born
/// after the snapshot go as they do with none, and the one that the
/// snapshot reads is not what a commit waits for (FL5): its values and
/// the most that are pending together are more than the bound, so a
/// commit would wait a commit early if they were counted. So the session
/// with the snapshot waits for room as often as the one without, commit
/// by commit, never in vain (PN7), and keeps three values more.
#[test]
fn commits_under_a_held_snapshot_wait_as_they_do_without_one() {
    const VALUE: usize = 8 << 10;
    const KEPT: u64 = 3;
    let bound = 8 * VALUE;
    let (with, without) = (temp(), temp());
    let held = at_rest(with.path(), 16 << 20, bound);
    let free = at_rest(without.path(), 16 << 20, bound);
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

    // The snapshot is taken with the first three values pending and no
    // turn of write-back made yet: it reads a page version that the next
    // commit supersedes before any of them is placed.
    for round in 0..KEPT {
        put(&held, round);
        put(&free, round);
    }
    let before = held.stats().store.watch;
    assert_eq!((before.room_waits, before.held_value_bytes), (0, 0));
    assert!(before.pending_value_bytes >= KEPT as usize * VALUE);
    let kept = KEPT as usize * VALUE;
    let snapshot = held.snapshot();
    let mut most_pending = 0;
    for round in KEPT..=400 {
        put(&held, round);
        put(&free, round);
        let (under, beside) = (held.stats().store.watch, free.stats().store.watch);
        assert_eq!(under.room_stalls, 0, "commit {round} waited in vain");
        assert_eq!(
            under.room_waits, beside.room_waits,
            "commit {round}: the waits for room with a snapshot and without"
        );
        assert_eq!(under.pending_value_bytes, beside.pending_value_bytes);
        most_pending = most_pending.max(under.pending_value_bytes);
        // A turn keeps the versions it finds superseded until the next
        // commit's reclaim, in both sessions, and at the first commit
        // after the snapshot the version the snapshot reads is one of
        // them. From the next commit on, what is kept for readers
        // beyond what the session without a snapshot keeps is that
        // version, with its three values, and nothing else.
        let more = if round == KEPT { 0 } else { kept };
        assert_eq!(
            under.held_value_bytes,
            beside.held_value_bytes + more,
            "commit {round}: the bytes kept for readers with a snapshot and without"
        );
    }
    assert!(held.stats().store.watch.room_waits > 0, "the bound was met");
    // Counted against the bound, what the snapshot keeps would have made
    // a commit wait that found room.
    assert!(
        most_pending <= bound && most_pending + kept > bound,
        "{most_pending} bytes were pending at the most"
    );

    // The snapshot reads what it read when it was taken.
    let operation = snapshot.operation();
    let opened = operation.open(subtree(SUBTREE)).expect("a read");
    let opened = opened.expect("the subtree was entered");
    let mut value = Vec::new();
    for round in 0..KEPT {
        value.clear();
        assert!(opened
            .get(Column::Aux, &key(round), &mut value)
            .expect("a read"));
        assert_eq!(value, bytes(round, VALUE), "key {round}");
    }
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
    // the snapshot kept the ids of every one: the frames of the pages
    // that were made after it was taken are what it does not keep.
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

/// Turns of write-back until nothing waits to be written or placed, and
/// then passes of the cleaner: the state a store comes to at rest.
fn settled(db: &Db) {
    crate::db::with_page_values(&db.shared, |write_back| {
        for turn in 0.. {
            write_back.tick().expect("a turn of write-back");
            let watch = db.stats().store.watch;
            if watch.unwritten == 0 && watch.pending_value_bytes == 0 {
                break;
            }
            assert!(turn < 50, "write-back stands still: {}", db.stats());
        }
    });
    for _ in 0..3 {
        db.clean().expect("a turn of the cleaner");
    }
}

/// Gives each of `records` records of the subtree the value of `round`,
/// of `len` bytes, in commits of 50 records.
fn rewrite(db: &Db, round: u64, records: u64, len: usize) {
    for first in (0..records).step_by(50) {
        let puts: Vec<(Vec<u8>, Vec<u8>)> = (first..records.min(first + 50))
            .map(|record| (record_key(record), bytes(round * 10_000 + record, len)))
            .collect();
        let puts: Vec<RecordWrite<'_>> = (puts.iter())
            .map(|(key, value)| RecordWrite::put(Column::Aux, subtree(SUBTREE), key, value))
            .collect();
        write(db, &puts);
    }
}

fn record_key(record: u64) -> Vec<u8> {
    format!("record{record:05}").into_bytes()
}

/// What a snapshot reads of the records `records`: each must have the
/// value that `round` gave it.
fn reads(snapshot: &Snapshot<'_>, round: u64, records: &[u64], len: usize) {
    let operation = snapshot.operation();
    let opened = operation.open(subtree(SUBTREE)).expect("a read");
    let opened = opened.expect("the subtree was entered");
    for &record in records {
        let mut value = Vec::new();
        assert!(opened
            .get(Column::Aux, &record_key(record), &mut value)
            .expect("a read"));
        assert_eq!(
            value,
            bytes(round * 10_000 + record, len),
            "record {record}"
        );
    }
}

/// Every record of the subtree is written anew, round after round, and
/// the store comes to rest after each round. A snapshot that is held from
/// before the first round keeps the blocks of its own version, which is
/// no more than the store held when it was taken. The page versions of
/// the rounds between it and the latest are trimmed out of their chains
/// as they are with no snapshot, so what the snapshot keeps is the same
/// after the last round as after the first, and what the latest version
/// reads takes the bytes it takes with no snapshot (`page-table.md` T11).
#[test]
fn a_held_snapshot_keeps_the_blocks_of_its_version_and_of_none_after_it() {
    const RECORDS: u64 = 600;
    const LEN: usize = 200;
    let (with, without) = (temp(), temp());
    let held = at_rest(with.path(), 16 << 20, 32 << 20);
    let free = at_rest(without.path(), 16 << 20, 32 << 20);
    for db in [&held, &free] {
        rewrite(db, 0, RECORDS, LEN);
        settled(db);
    }
    let (taken_at, _) = held.space().expect("the space");
    assert_eq!(taken_at.pinned_bytes(), 0);
    let links_at_rest = held.shared.store.table.links();
    assert_eq!(links_at_rest, free.shared.store.table.links());
    let snapshot = held.snapshot();

    let mut kept = Vec::new();
    for round in 1..=6 {
        for db in [&held, &free] {
            rewrite(db, round, RECORDS, LEN);
            settled(db);
        }
        let (under, _) = held.space().expect("the space");
        let (beside, _) = free.space().expect("the space");
        assert_eq!(beside.pinned_bytes(), 0, "round {round}");
        assert_eq!(
            under.live_bytes() - under.pinned_bytes(),
            beside.live_bytes(),
            "round {round}: what the latest version reads, with the snapshot and without"
        );
        assert!(
            under.pinned_bytes() <= taken_at.live_bytes(),
            "round {round}: {} bytes are kept for a snapshot of a store of {}",
            under.pinned_bytes(),
            taken_at.live_bytes()
        );
        let links = held.shared.store.table.links();
        assert_eq!(free.shared.store.table.links(), links_at_rest);
        kept.push((under.pinned_bytes(), links - links_at_rest));
    }
    // Every leaf changed in the first round, and from then on the
    // snapshot keeps the same blocks and the same links.
    let (bytes_kept, links_kept) = kept[0];
    assert!(bytes_kept > 0 && links_kept > 0, "{kept:?}");
    assert!(kept.iter().all(|round| *round == kept[0]), "{kept:?}");
    reads(&snapshot, 0, &[0, 299, RECORDS - 1], LEN);

    // With the snapshot gone the cleaner trims what it kept, and the two
    // stores hold the same.
    drop(snapshot);
    settled(&held);
    let (under, _) = held.space().expect("the space");
    let (beside, _) = free.space().expect("the space");
    assert_eq!(under.pinned_bytes(), 0);
    assert_eq!(under.live_bytes(), beside.live_bytes());
    assert_eq!(held.shared.store.table.links(), links_at_rest);
    held.close().expect("closed");
    free.close().expect("closed");
}

/// Closes the value-log file that write-back fills, if it fills one, so
/// that the values of the next commits go to a file of their own.
fn next_value_file(db: &Db) {
    let store = &db.shared.store;
    let open = store
        .values
        .files_named()
        .expect("the files of the value log");
    for file in open.iter().filter(|file| file.state() == FileState::Open) {
        (db.shared.write_back().close_value_file(file.id())).expect("the file is closed");
    }
}

/// Every long value of the subtree is written anew, round after round,
/// into a value-log file of the round, and the store comes to rest after
/// each round. A snapshot that is held from before the first round reads
/// its values in the file of before it, which waits for it. The file of
/// a round is emptied by the next round, and no snapshot is on a version
/// that points into it: it is deleted with the snapshot held. So what the
/// value log keeps for the snapshot is the same after the last round as
/// after the first (`value-log-format.md` O8).
#[test]
fn a_held_snapshot_keeps_the_value_files_its_version_points_into_and_no_later_one() {
    const RECORDS: u64 = 24;
    const LEN: usize = 6 << 10;
    let (with, without) = (temp(), temp());
    let held = at_rest(with.path(), 16 << 20, 32 << 20);
    let free = at_rest(without.path(), 16 << 20, 32 << 20);
    let round = |db: &Db, round: u64| {
        rewrite(db, round, RECORDS, LEN);
        settled(db);
        next_value_file(db);
        settled(db);
    };
    round(&held, 0);
    round(&free, 0);
    let (_, taken_at) = held.space().expect("the space");
    assert!(taken_at.live_bytes >= RECORDS * LEN as u64, "{taken_at:?}");
    assert_eq!(taken_at.waiting_bytes, 0, "{taken_at:?}");
    let snapshot = held.snapshot();

    let mut kept = Vec::new();
    for number in 1..=6 {
        round(&held, number);
        round(&free, number);
        let (_, under) = held.space().expect("the space");
        let (_, beside) = free.space().expect("the space");
        assert_eq!(beside.waiting_bytes, 0, "round {number}: {beside:?}");
        assert_eq!(under.live_bytes, beside.live_bytes, "round {number}");
        assert_eq!(
            under.bytes - under.waiting_bytes,
            beside.bytes,
            "round {number}: {under:?}, and with no snapshot {beside:?}"
        );
        kept.push((under.waiting_bytes, under.files - beside.files));
    }
    // The file of before the snapshot, and no other.
    assert!(kept[0].0 >= RECORDS * LEN as u64, "{kept:?}");
    assert!(kept[0].0 <= taken_at.bytes, "{kept:?}, of {taken_at:?}");
    assert!(kept.iter().all(|round| *round == kept[0]), "{kept:?}");
    reads(&snapshot, 0, &[0, 11, RECORDS - 1], LEN);

    drop(snapshot);
    settled(&held);
    let (_, under) = held.space().expect("the space");
    let (_, beside) = free.space().expect("the space");
    assert_eq!(under, beside);
    held.close().expect("closed");
    free.close().expect("closed");
}
