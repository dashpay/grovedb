//! When a pass trims the chain of a page it gave a base image: once no
//! version pin and no running operation reads below that image
//! (`transactions.md` RD4, PN5, PN6).

use super::*;
use crate::flush::trim_bound::TrimBound;

/// A store in which every block is a base image, as every block of a flat
/// page is, with page 1 committed and written back. Returns the version
/// of that commit.
fn written() -> (Db, CommitVersion) {
    let db = Db::with(FlushConfig {
        max_chain_deltas: 0,
        ..FlushConfig::new(Db::SIZE)
    });
    let first = db.commit(&[insert((1, 1), b"k", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    (db, first)
}

/// What a reader at `at` is given of page 1 when the pool does not hold
/// the page: what the page table and the segments give.
fn cold(db: &Db, at: CommitVersion) -> Result<Vec<Cell>, LoadError> {
    let pool = new_pool(db.size);
    let frame = db.loader(&pool).get(page(1), at, &mut LoadBuffers::new())?;
    Ok(db.cells(page(1), &frame, None))
}

/// Checks that such a reader is given page 1 as the commits left it at
/// `at`.
fn reads(db: &Db, at: CommitVersion) {
    let found = cold(db, at).unwrap_or_else(|error| panic!("page 1 at version {at}: {error}"));
    let model = db.model.lock().expect("the model");
    let (_, expected) = model.at(page(1), at).expect("a version of page 1");
    assert!(
        same(&found, expected),
        "page 1 at version {at}: {found:?}, not {expected:?}"
    );
}

/// How many pages wait for a trim, and how many answers about the oldest
/// pin wait for their operations.
fn waiting(db: &Db) -> (usize, usize) {
    let files = db.state.files.lock().expect("the files");
    (files.untrimmed.len(), files.trim_bound.waiting())
}

/// The window: an operation holds a guard and no pin, and reads the
/// latest version of its beginning. A commit supersedes a page that the
/// operation has not looked up yet, and a pass writes the new image and
/// trims. The link of the operation's version must still be there when it
/// looks the page up.
#[test]
fn an_operation_that_pins_nothing_reads_its_version_after_a_pass_wrote_a_newer_image() {
    let (db, read_at) = written();
    db.versions.hold_guard();
    assert_eq!(db.latest(), read_at);

    let newer = db.commit(&[hash((1, 1), 7)]);
    let pass = db.wb().pass().expect("a pass");
    assert_eq!((pass.written, pass.waiting), (1, 0));

    reads(&db, read_at);
    reads(&db, newer);
    assert_eq!(db.shape(page(1)), "BB");
    assert_eq!(db.dead_blocks(), 0);
    db.versions.release_guard();
}

/// The first control: the same operation and the same commit with no pass
/// between them.
#[test]
fn an_operation_that_pins_nothing_reads_its_version_after_a_commit() {
    let (db, read_at) = written();
    db.versions.hold_guard();
    db.commit(&[hash((1, 1), 7)]);
    reads(&db, read_at);
    assert_eq!(db.shape(page(1)), "B");
    db.versions.release_guard();
}

/// The second control: a reader with a version pin, which a trim has
/// always waited for.
#[test]
fn a_snapshot_reads_its_version_after_a_pass_wrote_a_newer_image() {
    let (db, read_at) = written();
    assert_eq!(db.versions.pin_latest(), read_at);
    let newer = db.commit(&[hash((1, 1), 7)]);
    db.wb().pass().expect("a pass");
    reads(&db, read_at);
    reads(&db, newer);
    assert_eq!(db.shape(page(1)), "BB");
    // The page does not wait: its newest image is at the bound of the
    // pins, and nothing more of its chain can go while the snapshot
    // stays.
    assert_eq!(waiting(&db), (0, 0));

    // The image the snapshot was given stays when it has gone, for
    // whoever cleans segments to trim, as the chain of a freed page does.
    db.versions.unpin();
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BB");
    assert_eq!(waiting(&db), (0, 0));
    db.check_cold();
}

/// With no operation running, nothing waits: the pass that writes the
/// image trims, and the version before it has no link any more.
#[test]
fn the_pass_that_wrote_the_image_trims_when_no_operation_runs() {
    let (db, read_at) = written();
    let newer = db.commit(&[hash((1, 1), 7)]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    assert_eq!(db.chain(page(1))[0].version, newer);
    assert_eq!(db.dead_blocks(), 1);
    assert_eq!(waiting(&db), (0, 0));
    assert!(
        matches!(cold(&db, read_at), Err(LoadError::NoPage { .. })),
        "the version before the image was trimmed"
    );
    db.check_cold();
}

/// A trim that waited is made by the first pass after the guard is
/// released, also by a pass that has nothing to write: nothing is left
/// untrimmed for good.
#[test]
fn a_trim_that_waited_for_a_guard_is_made_by_a_later_pass() {
    let (db, read_at) = written();
    db.versions.hold_guard();
    let newer = db.commit(&[hash((1, 1), 7)]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BB");
    assert_eq!(waiting(&db), (1, 1));

    // Another pass under the guard asks nothing new, and trims nothing.
    let pass = db.wb().pass().expect("a pass");
    assert_eq!(pass.written, 0);
    assert_eq!(db.shape(page(1)), "BB");
    assert_eq!(waiting(&db), (1, 1));
    reads(&db, read_at);

    db.versions.release_guard();
    let pass = db.wb().pass().expect("a pass");
    assert_eq!(pass.written, 0);
    assert_eq!(db.shape(page(1)), "B");
    assert_eq!(db.chain(page(1))[0].version, newer);
    assert_eq!(db.dead_blocks(), 1);
    assert_eq!(waiting(&db), (0, 0));
    assert!(matches!(cold(&db, read_at), Err(LoadError::NoPage { .. })));
    db.check_cold();
    db.check_chains();
}

/// The trim waits for the operations that were running when the pass
/// asked, and for no other: an operation that begins afterwards reads a
/// version at or after the image.
#[test]
fn an_operation_that_begins_after_the_pass_asked_does_not_hold_the_trim_back() {
    let (db, _) = written();
    db.versions.hold_guard();
    let newer = db.commit(&[hash((1, 1), 7)]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BB");

    // The first operation ends and another begins: it reads the latest
    // version of now.
    db.versions.release_guard();
    db.versions.hold_guard();
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    reads(&db, newer);
    assert_eq!(waiting(&db), (0, 0));
    db.versions.release_guard();
}

/// A guard that is never released stalls these trims as a pin does: every
/// version from the one its operation reads is kept, write-back keeps a
/// bounded number of answers, and backpressure counts none of it. Two
/// passes after it is released nothing waits any more.
#[test]
fn a_guard_that_is_not_released_holds_the_trims_and_nothing_else() {
    let (db, read_at) = written();
    db.versions.hold_guard();
    const ROUNDS: u8 = 12;
    for round in 0..ROUNDS {
        db.commit(&[hash((1, 1), round)]);
        let pass = db.wb().pass().expect("a pass");
        assert_eq!((pass.written, pass.waiting), (1, 0));
        assert!(db.wb().has_room());
    }
    assert_eq!(db.shape(page(1)), "B".repeat(1 + usize::from(ROUNDS)));
    assert_eq!(waiting(&db), (1, trim_bound::MAX_BOUNDS));
    assert_eq!(db.dead_blocks(), 0);
    for at in (read_at.get()..=db.latest().get()).map(version) {
        reads(&db, at);
    }

    db.versions.release_guard();
    db.wb().pass().expect("a pass");
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    assert_eq!(db.dead_blocks(), u64::from(ROUNDS));
    assert_eq!(waiting(&db), (0, 0));
    db.check_cold();
}

/// Operations that follow one another without a gap, so that one is
/// running whenever a pass asks, and a page that gets an image in every
/// pass, as a flat page that every commit changes does. The page never
/// has an image within the version of the last answer when a pass ends,
/// and it is trimmed all the same: below the image that the operation of
/// that moment reads, one pass late.
#[test]
fn a_page_that_gets_an_image_in_every_pass_is_trimmed_under_operations_without_a_gap() {
    let (db, _) = written();
    for round in 0..12u8 {
        db.versions.hold_guard();
        let read_at = db.latest();
        db.commit(&[hash((1, 1), round)]);
        db.wb().pass().expect("a pass");
        reads(&db, read_at);
        reads(&db, db.latest());
        let chain = db.chain(page(1));
        assert_eq!(db.shape(page(1)), "BB", "in round {round}");
        assert_eq!(chain[0].version, read_at);
        assert_eq!(db.dead_blocks(), u64::from(round));
        db.versions.release_guard();
    }
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    assert_eq!(waiting(&db), (0, 0));
    db.check_cold();
}

/// A page that waits is trimmed by each answer about the pins as the
/// operations of before it end, and not only once an answer's bound has
/// reached the page's newest image. Page 1 gets an image in every pass
/// while one operation after another runs: the images under the newest
/// one that an answer speaks of go, though the page still waits for its
/// newest.
#[test]
fn a_page_that_waits_is_trimmed_by_each_answer_as_its_operations_end() {
    let db = Db::with(FlushConfig {
        max_chain_deltas: 0,
        ..FlushConfig::new(Db::SIZE)
    });
    let first = db.commit(&[insert((1, 1), b"k", inline(b"v"))]);
    db.wb().pass().expect("a pass");
    assert_eq!(waiting(&db), (0, 0));

    // An operation runs while two commits each give the page an image.
    db.versions.hold_guard();
    db.commit(&[hash((1, 1), 3)]);
    db.wb().pass().expect("a pass");
    let third = db.commit(&[hash((1, 1), 4)]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BBB");
    assert_eq!(waiting(&db), (1, 2));
    reads(&db, first);

    // It ends and another begins, which reads the third image. A pass
    // writes a fourth: the answers of before the second operation are
    // ready, the first two images go, and the page waits for the fourth.
    db.versions.release_guard();
    db.versions.hold_guard();
    let newest = db.commit(&[hash((1, 1), 5)]);
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "BB");
    assert_eq!(db.chain(page(1))[0].version, third);
    assert_eq!(db.dead_blocks(), 2);
    assert_eq!(waiting(&db), (1, 1));
    reads(&db, third);
    reads(&db, newest);

    db.versions.release_guard();
    db.wb().pass().expect("a pass");
    assert_eq!(db.shape(page(1)), "B");
    assert_eq!(db.chain(page(1))[0].version, newest);
    assert_eq!(db.dead_blocks(), 3);
    assert_eq!(waiting(&db), (0, 0));
    db.check_cold();
}

/// A pass makes one step of the compaction of the page table's older
/// links while one is due or under way, and counts it: the chain that a
/// reader's long stay left, once it is trimmed back, is in an arena of its
/// own size a few passes later, and reads as before.
#[test]
fn a_pass_makes_one_step_of_the_page_tables_compaction_while_one_is_due() {
    let (db, first) = written();
    db.wb().pass().expect("a pass");
    assert_eq!(db.stats().table_compaction_steps, 0);

    // The chain of a page in another chunk of the table's array, as a
    // reader that stayed leaves it: 9,000 links, of which a trim keeps an
    // image and three deltas.
    let far = page(10_000);
    let block = |born: u64| crate::segment::BlockLocation {
        file: lignin_format::FileId::new(77).expect("a file id"),
        offset: 20 + born * 64,
        len: 64,
    };
    db.table
        .push(far, Link::base(version(1), block(1)))
        .expect("an image");
    for born in 2..=9_000 {
        let link = match born {
            8_997 => Link::base(version(born), block(born)),
            _ => Link::delta(version(born), block(born)),
        };
        db.table.push(far, link).expect("a link");
    }
    let held = db.table.memory_usage();
    db.wb().pass().expect("a pass");
    assert_eq!(db.stats().table_compaction_steps, 0);
    db.table.trim(far, version(8_997), &mut Vec::new());
    assert_eq!(db.shape(far), "Bddd");
    let chain = db.chain(far);

    // The chunk of page 1, the chunk of the far page, and the end.
    for steps in 1..=3 {
        assert!(db.table.memory_usage() >= held);
        db.wb().pass().expect("a pass");
        assert_eq!(db.stats().table_compaction_steps, steps);
        assert_eq!(db.chain(far), chain);
    }
    assert_eq!(
        db.table.memory_usage(),
        held - 2 * 4096 * PageTable::LINK_BYTES
    );
    db.wb().pass().expect("a pass");
    assert_eq!(db.stats().table_compaction_steps, 3);
    reads(&db, first);
}

/// A keeper of pins that answers what a test set, with one operation
/// guard that the test holds or not.
struct Scripted {
    pinned: Mutex<Pinned>,
    epoch: AtomicU64,
    guard: AtomicU64,
}

impl Scripted {
    fn new() -> Self {
        Self {
            pinned: Mutex::new(Pinned::from_oldest(version(0))),
            epoch: AtomicU64::new(0),
            guard: AtomicU64::new(u64::MAX),
        }
    }

    fn set(&self, below: &[u64], from: u64) {
        *self.pinned.lock().expect("the answer") = pinned_on(below, from);
    }

    fn epochs(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
}

impl Pins for Scripted {
    fn oldest_pin(&self) -> CommitVersion {
        self.pinned.lock().expect("the answer").oldest()
    }

    fn pinned(&self, pinned: &mut Pinned) {
        pinned.clone_from(&self.pinned.lock().expect("the answer"));
    }

    fn next_epoch(&self) -> Epoch {
        Epoch::new(self.epoch.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn oldest_guard(&self) -> Epoch {
        Epoch::new(self.epochs().min(self.guard.load(Ordering::SeqCst)))
    }
}

fn pinned_on(below: &[u64], from: u64) -> Pinned {
    let mut pinned = Pinned::from_oldest(version(from));
    for pin in below {
        pinned.add(version(*pin));
    }
    pinned
}

/// What chains are trimmed by ([`TrimBound`]): an answer about the pins
/// is used once the operations of before its epoch have ended, each
/// answer rules out what the one before it ruled out, and the last answer
/// again starts no epoch.
#[test]
fn an_answer_about_the_pins_waits_for_its_operations_and_only_narrows() {
    let pins = Scripted::new();
    let mut bound = TrimBound::default();
    let mut ask = |pins: &Scripted| {
        let answer = bound.ask(pins);
        let answer = answer.map(|(pinned, turn)| (pinned.clone(), turn));
        (answer, bound.waiting())
    };

    // With no operation running an answer is used at once.
    pins.set(&[2], 5);
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 0));
    assert_eq!(pins.epochs(), 1);
    // The same answer again starts no epoch, and is no other answer.
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 0));
    assert_eq!(pins.epochs(), 1);

    // An operation runs. A later answer waits for it, and the one before
    // it is used.
    pins.guard.store(pins.epochs(), Ordering::SeqCst);
    pins.set(&[2, 5], 7);
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 1));
    assert_eq!(pins.epochs(), 2);
    // A reader announced version 4 and did not keep it: an earlier answer
    // had ruled the version out, and the answer that is kept does not
    // list it.
    pins.set(&[2, 4, 5], 8);
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 2));
    // The pin on version 2 goes.
    pins.set(&[5], 9);
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 3));
    assert_eq!(pins.epochs(), 4);
    // An answer that lists a version the last one ruled out is narrowed to
    // the last one: version 2 stays ruled out, and no epoch is started.
    pins.set(&[2, 5], 9);
    assert_eq!(ask(&pins), (Some((pinned_on(&[2], 5), 1)), 3));
    assert_eq!(pins.epochs(), 4);

    // The operation ends: the last of the answers that waited is used,
    // and it is the third answer since the first.
    pins.guard.store(u64::MAX, Ordering::SeqCst);
    pins.set(&[5], 9);
    assert_eq!(ask(&pins), (Some((pinned_on(&[5], 9), 4)), 0));
    assert_eq!(pins.epochs(), 4);
}

/// No more than eight answers wait at once: one that has no room starts
/// no epoch, and a later call asks again.
#[test]
fn an_answer_that_has_no_room_to_wait_starts_no_epoch() {
    let pins = Scripted::new();
    let mut bound = TrimBound::default();
    pins.guard.store(0, Ordering::SeqCst);
    for from in 1..=20 {
        pins.set(&[], from);
        assert!(bound.ask(&pins).is_none());
        assert_eq!(bound.waiting() as u64, from.min(8));
        assert_eq!(pins.epochs(), from.min(8));
    }
    // The eight that waited speak of the versions up to 8, and the call
    // that finds them ready had no room for its own answer. The next call
    // asks again, and its answer is the ninth.
    pins.guard.store(u64::MAX, Ordering::SeqCst);
    let (answer, turn) = bound.ask(&pins).expect("an answer");
    assert_eq!((answer.clone(), turn), (pinned_on(&[], 8), 8));
    assert_eq!((bound.waiting(), pins.epochs()), (0, 8));
    let (answer, turn) = bound.ask(&pins).expect("an answer");
    assert_eq!((answer.clone(), turn), (pinned_on(&[], 20), 9));
    assert_eq!((bound.waiting(), pins.epochs()), (0, 9));
}
