//! The engine crash campaign over a page store: its short form, and its
//! own acceptance test.
//!
//! The long form is the command `lignin-crash engine run --over-a-store`
//! (`lignin-ci.sh crash-engine-store`): these are the runs that the tests
//! of the crates get through beside the others.
//!
//! The engine of these databases writes into a page store in the
//! directory of its database, through its writer
//! (`lignin_testkit::crash::engine`, "Over a page store"). What the
//! caller's thread does to the store is a function of the seed: the
//! database in the directory, which is opened beside the store, has the
//! three threads whose changes fall where the machine says, and it holds
//! nothing of what the engine wrote.

// The engine the golden corpus is pinned to has no LigninDB under GroveDB
// (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::sync::Arc;

use grovedb::Element;
use grovedb_version::version::GroveVersion;
use lignin_format::PageSize;
use lignin_io::sim::{Fault, FaultRule, OpSet, SimConfig, SimVfs};
use lignin_testkit::crash::{
    campaign::Faults,
    engine::{
        campaign::{
            campaign, Fall, Planted, Report, Settings, Shape, ACTED, DRY_RUNS, HAND_OVERS_MADE,
            OPENS_OF_A_STORE, READERS_BEFORE, READERS_BESIDE, REFUSED_BEHIND_A_SYNC, WENT_ON,
        },
        cli::DEFECTS_OVER_A_STORE,
        grove::{self, db_dir, OverAStore, Tuning},
        model::Places,
    },
};
use lignin_testkit::workload::apply::DELETE_OPTIONS;

/// A run over a page store that the tests get through in seconds: two
/// lineages of thirty steps, the first and one that goes on from a state
/// a crash left, with six crash plans of an image at most.
fn short() -> Shape {
    Shape {
        over_a_store: true,
        ops: 30,
        lineages: 2,
        depth: 1,
        max_plans: 6,
        again_one_in: 8,
        faults: Some(Faults::None),
        ..Shape::default()
    }
}

fn run(seed: u64, runs: u64, shape: Shape) -> Report {
    let settings = Settings {
        seed,
        runs: Some(runs),
        shape,
        ..Settings::default()
    };
    let report = campaign(&settings, &mut |_, _| {});
    println!("{report}");
    report
}

/// **The short form of the campaign.** Every state that the crash plans
/// leave at the write boundaries of twelve runs opens, which is the
/// recovery of its store, at a committed block, with that block's root
/// hash and records, and holds the same when it is opened a second time.
/// The crashes fall in every place of a store that the campaign names but
/// four: the making of a store, which these runs do not crash; a close,
/// which writes nothing; the cut of the log by a commit that finds no
/// file ready, which few runs come to; and a change of the database in
/// the directory, which comes where the machine says. No write boundary
/// of these runs is of no place.
#[test]
fn every_crash_state_of_a_short_campaign_over_a_page_store_is_a_committed_block() {
    let report = run(1, 12, short());
    assert!(report.clean(), "{report}");
    assert_eq!(report.runs, 12);
    let tally = &report.tally;
    for fall in Fall::ALL {
        let (boundaries, states) = (tally.get(fall.boundaries()), tally.get(fall.states()));
        match fall {
            // The first lineage begins with a store that was made, and a
            // close of such an engine changes nothing of its store.
            Fall::Create | Fall::Close | Fall::Other => {
                assert_eq!((boundaries, states), (0, 0), "{}", fall.name());
            }
            // The threads of the database in the directory change it
            // where the machine says, and few runs have a commit that
            // finds no file of the log ready.
            Fall::Database | Fall::CutInACommit => {}
            _ => assert!(
                boundaries > 0 && states > 0,
                "{}: {boundaries}, {states}",
                fall.name()
            ),
        }
    }
    // What a run has to have done for its states to say anything: its
    // opens were recoveries, its commits were tried behind, its steps
    // handed over, states went on beside RocksDB, and readers read beside
    // its open blocks, some on a transaction begun before the block's.
    for name in [
        OPENS_OF_A_STORE,
        DRY_RUNS,
        HAND_OVERS_MADE,
        WENT_ON,
        READERS_BESIDE,
        READERS_BEFORE,
    ] {
        assert!(tally.get(name) > 0, "{name}");
    }
}

/// The blocks that the first lineage of a run commits are a function of
/// its seed, over a page store as elsewhere, and so are the bytes that
/// it writes into its store, which the caller's thread alone writes:
/// two runs of one seed have both digests in common, and a run of
/// another seed has others. A run that is told so has no readers.
#[test]
fn the_blocks_of_a_run_over_a_page_store_are_a_function_of_its_seed() {
    let first = run(3, 2, short());
    let again = run(3, 2, short());
    let other = run(5, 2, short());
    assert!(first.clean() && again.clean() && other.clean());
    assert_eq!(first.digest, again.digest);
    assert_ne!(first.digest, other.digest);
    assert_eq!(first.digests, again.digests);
    assert_eq!(first.digests.len(), 2);
    for ((_, blocks, store), (_, other_blocks, other_store)) in
        first.digests.iter().zip(&other.digests)
    {
        assert!(*store != 0 && blocks != other_blocks && store != other_store);
    }
    let alone = Shape {
        readers_beside: false,
        ..short()
    };
    let without = run(3, 2, alone);
    assert!(without.clean());
    assert_eq!(without.tally.get(READERS_BESIDE), 0);
}

/// With four writes of a write-back in flight the states of a crash
/// inside a hand-over are committed blocks as with one.
#[test]
fn a_campaign_with_four_writes_of_a_write_back_in_flight_is_clean() {
    let shape = Shape {
        store: OverAStore {
            writes_in_flight: 4,
            ..OverAStore::default()
        },
        ..short()
    };
    let report = run(21, 6, shape);
    assert!(report.clean(), "{report}");
    let tally = &report.tally;
    for fall in [
        Fall::HandOverWrite,
        Fall::HandOverSync,
        Fall::HandOverRecord,
    ] {
        assert!(tally.get(fall.states()) > 0, "{}", fall.name());
    }
}

/// Syncs of the store that fail: a sync of a file of the store fails in a
/// flush or in a hand-over. The error reaches the caller, behind it no
/// commit is taken, and the store that is opened again holds the last
/// block that was published.
#[test]
fn a_campaign_with_failed_syncs_in_its_store_is_clean() {
    let syncs = Shape {
        faults: Some(Faults::Syncs),
        ops: 60,
        ..short()
    };
    let report = run(31, 3, syncs);
    assert!(report.clean(), "{report}");
    // Behind each sync that a fault failed, one commit was refused.
    let tally = &report.tally;
    let failed: u64 = [
        "syncs of the log in a flush that a fault failed",
        "syncs of the log in a hand-over that a fault failed",
        "syncs of a page file in a hand-over that a fault failed",
        "syncs of the journal in a hand-over that a fault failed",
    ]
    .into_iter()
    .map(|name| tally.get(name))
    .sum();
    assert!(failed > 1, "{report}");
    assert_eq!(tally.get(REFUSED_BEHIND_A_SYNC), failed, "{report}");
}

/// Faults of every kind in the store: a write or a sync of a file of the
/// store fails in a commit, in a flush or in a hand-over, and the store
/// that is opened again holds the last block that was published.
#[test]
fn a_campaign_with_faults_of_every_kind_in_its_store_is_clean() {
    let all = Shape {
        faults: Some(Faults::All),
        ops: 60,
        ..short()
    };
    let report = run(42, 2, all);
    assert!(report.clean(), "{report}");
    let tally = &report.tally;
    for name in [
        "writes to the log in a commit that a fault failed",
        "writes of a page file in a hand-over that a fault failed",
    ] {
        assert!(tally.get(name) > 0, "{name}: {report}");
    }
}

/// **The acceptance test over a page store.** A reader beside the open
/// block that is answered by the transaction of that block is found, by
/// a violation of a reader in a block beside which it was answered so,
/// and the run of the same seed with no defect finds nothing.
#[test]
fn the_campaign_over_a_page_store_finds_a_reader_that_the_open_block_answers() {
    let [defect] = DEFECTS_OVER_A_STORE;
    let planted = Shape {
        planted: Some(Planted::OpenAnswer),
        ..short()
    };
    let report = run(1, 1, planted);
    assert!(report.tally.get(ACTED) > 0, "{report}");
    let found = (report.violations.iter()).find(|found| defect.found_by(found, &report.acts));
    assert!(found.is_some(), "{report}");
    assert!(run(1, 1, short()).clean());
}

/// A commit that was made before a transaction first wrote is no
/// conflict for it (`docs/lignindb/transactions.md`, CF2): the commit
/// wrote no key after the transaction first wrote that key. A
/// transaction is begun; the commits of the engine's writer are handed
/// over to the pages of its store, for the first time in the session;
/// a write with no transaction is committed; and the transaction then
/// writes for the first time, under another tree, and commits. A
/// lineage of the campaign comes to this where the first block of a
/// session has not written yet when the session first hands over and
/// a write beside the block is made, and counts the blocks that both of
/// its databases refuse so (`campaign::REFUSED_WITH_NONE_BESIDE`).
#[test]
#[ignore = "the writer over a page store refuses this commit as a conflict where the first \
            hand-over of its session fell between the beginning of the transaction and its \
            first write"]
fn a_commit_before_the_first_write_of_a_transaction_is_no_conflict_behind_a_hand_over() {
    let version = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let files = Arc::new(SimVfs::new(SimConfig::new(7)));
    let tuning = Tuning::at_rest(PageSize::MIN).over_a_store(2);
    let db = grove::open(files, db_dir(), &tuning, true).expect("a database over a page store");
    // No hand-over but the one of this history.
    grove::hand_over_at(&db, usize::MAX);
    db.insert(root, b"s", Element::empty_tree(), None, None, version)
        .unwrap()
        .expect("a tree");
    let block = db.start_transaction();
    assert_eq!(grove::hand_over(&db), Ok(true));
    db.insert(
        root,
        b"beside",
        Element::new_item(vec![1]),
        None,
        None,
        version,
    )
    .unwrap()
    .expect("a write beside the transaction");
    let under: &[&[u8]] = &[b"s"];
    db.insert(
        under,
        b"k",
        Element::new_item(vec![7]),
        None,
        Some(&block),
        version,
    )
    .unwrap()
    .expect("the first write of the transaction");
    let committed = db.commit_transaction(block).unwrap();
    assert!(committed.is_ok(), "{committed:?}");
}

/// A hand-over is one write-back. An append to the journal of the page
/// store fails in a hand-over, which answers the error; the fault is
/// taken back, a write is committed, and the next hand-over is asked
/// for. Whatever it answers, it does not write its pages over and over:
/// it makes fewer calls of the file layer than a hundred hand-overs of
/// this tree do. A lineage of the campaign with faults in its store
/// comes to this, and a run in which a database makes more write
/// boundaries between two looks at its crash images than a watcher
/// holds images of finds it (`campaign::BOUNDARIES_WITH_NO_IMAGE`).
#[test]
#[ignore = "behind a failed append to the journal of its page store, the writer makes the \
            write-back of every later hand-over of the session 4,097 times, and each is \
            refused: the journal waits for a file that a base of the store begins, and \
            nothing makes one"]
fn a_hand_over_behind_a_failed_append_to_the_journal_writes_its_pages_once() {
    let version = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let files = Arc::new(SimVfs::new(SimConfig::new(7)));
    let tuning = Tuning::at_rest(PageSize::MIN).over_a_store(2);
    let db =
        grove::open(files.clone(), db_dir(), &tuning, true).expect("a database over a page store");
    // No hand-over but those of this history.
    grove::hand_over_at(&db, usize::MAX);
    let put = |key: &[u8]| {
        db.insert(root, key, Element::new_item(vec![1]), None, None, version)
            .unwrap()
            .expect("an item")
    };
    put(b"a");
    let before = files.stats().ops;
    assert_eq!(grove::hand_over(&db), Ok(true));
    let one = files.stats().ops - before;
    put(b"b");
    for file in grove::newest_of_the_store(&files, "journal", 2) {
        files.add_rule(FaultRule::new(Fault::Eio).on(OpSet::WRITES).at(&file));
    }
    let faults = files.stats().faults;
    assert!(grove::hand_over(&db).is_err());
    assert_eq!(files.stats().faults, faults + 1);
    files.clear_rules();
    put(b"c");
    let before = files.stats().ops;
    let _ = grove::hand_over(&db);
    let behind = files.stats().ops - before;
    assert!(
        behind < 100 * one,
        "{behind} calls of the file layer, and {one} in a hand-over"
    );
}

/// The delete of a tree leaves a drop record, and the engine over a page
/// store has no drain of drop records: the pages that held nothing but
/// the tree stay in the table of the store. The walk of a recovered
/// store knows them by that: they are reached by the Merk of the drop
/// record, and no page of the table is named by nothing, behind the
/// hand-over of the delete and behind a close and an open.
#[test]
fn the_pages_of_a_dropped_tree_are_under_its_drop_record() {
    let version = GroveVersion::latest();
    let root: &[&[u8]] = &[];
    let under: &[&[u8]] = &[b"tree"];
    let files = Arc::new(SimVfs::new(SimConfig::new(11)));
    let tuning = Tuning::at_rest(PageSize::MIN).over_a_store(2);
    let open = |create| grove::open(files.clone(), db_dir(), &tuning, create);
    let walked = || {
        let image = files.crash_image();
        let copy = Arc::new(
            image
                .recover(&image.keep_all())
                .expect("a plan of the image"),
        );
        let (_, _, unreached) =
            grove::verify_the_store(copy, db_dir(), &tuning, version, &Places::new())
                .expect("a sound store");
        unreached
    };
    let db = open(true).expect("a database over a page store");
    // No hand-over but those of this history.
    grove::hand_over_at(&db, usize::MAX);
    let block = db.start_transaction();
    db.insert(
        root,
        b"tree",
        Element::empty_tree(),
        None,
        Some(&block),
        version,
    )
    .unwrap()
    .expect("a tree");
    for item in 0..300u32 {
        let value = Element::new_item(vec![7; 60]);
        db.insert(
            under,
            &item.to_be_bytes(),
            value,
            None,
            Some(&block),
            version,
        )
        .unwrap()
        .expect("an item of the tree");
    }
    db.commit_transaction(block).unwrap().expect("the commit");
    assert_eq!(grove::hand_over(&db), Ok(true));
    let made = walked();
    assert_eq!(
        (made.pages.len(), made.under_drops.len()),
        (0, 0),
        "{made:?}"
    );

    db.delete(root, b"tree", Some(DELETE_OPTIONS), None, version)
        .unwrap()
        .expect("the delete of the tree");
    assert_eq!(grove::hand_over(&db), Ok(true));
    let dropped = walked();
    assert_eq!(dropped.named_by_nothing(), None);
    assert!(dropped.under_drops.len() > 1, "{dropped:?}");

    drop(db);
    drop(open(false).expect("opened again"));
    assert_eq!(walked(), dropped);
}
