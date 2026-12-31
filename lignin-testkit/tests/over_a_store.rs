//! The engine's writer over a page store on a file
//! (`LigninEngine::open_over_a_store`): what is written goes to the
//! store's log and into its pages, a close writes nothing, and the
//! store that is opened again holds every commit.

use grovedb::{engine::lignin::LigninEngine, Element, GroveDb};
use grovedb_version::version::GroveVersion;
use lignindb::Options;

type Grove = GroveDb<LigninEngine>;

const NOWHERE: &[&[u8]] = &[];
const TREE: &[&[u8]] = &[b"tree"];

fn item(n: u8) -> Element {
    Element::new_item(vec![n; 40])
}

/// The engine over the page store in `dir`, which hands nothing over
/// by itself: each test says where a hand-over is made.
fn open(dir: &std::path::Path) -> Grove {
    let engine = LigninEngine::open_over_a_store(dir, &Options::default());
    let engine = engine.expect("the engine over a page store on a file");
    engine.unkept_hand_over_at(usize::MAX);
    GroveDb::from_engine(engine)
}

fn put(db: &Grove, path: &[&[u8]], key: &[u8], element: Element) {
    let version = GroveVersion::latest();
    (db.insert(path, key, element, None, None, version))
        .unwrap()
        .expect("an insert");
}

fn get(db: &Grove, path: &[&[u8]], key: &[u8]) -> Element {
    let version = GroveVersion::latest();
    let read = db.get(path, key, None, version).unwrap();
    read.unwrap_or_else(|error| panic!("the read of {key:?}: {error}"))
}

fn root_hash(db: &Grove) -> [u8; 32] {
    let version = GroveVersion::latest();
    db.root_hash(None, version).unwrap().expect("a root hash")
}

fn hand_over(db: &Grove) {
    let handed = db.engine().unkept_hand_over();
    let handed = handed.expect("the engine writes through the writer");
    assert!(handed.expect("a hand-over"), "there were commits to make");
}

#[test]
fn what_is_written_is_read_after_the_store_is_opened_again() {
    let dir = tempfile::tempdir().expect("a directory");
    let root = {
        let db = open(dir.path());
        assert_eq!(db.engine().unkept_recovered(), None, "a store that is made");
        put(&db, NOWHERE, b"tree", Element::empty_tree());
        for n in 0..50 {
            put(&db, TREE, &[n], item(n));
        }
        hand_over(&db);
        assert!(db.engine().unkept_pages().expect("the writer's pages").0 > 0);
        // A commit behind the hand-over, which the close leaves in the
        // log.
        put(&db, TREE, b"last", item(99));
        root_hash(&db)
    };
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    assert_eq!(recovered.commits, 1, "{recovered:?}");
    assert!(recovered.read > 0, "the commit changed nodes of the pages");
    assert_eq!(root_hash(&db), root);
    for n in 0..50 {
        assert_eq!(get(&db, TREE, &[n]), item(n));
    }
    assert_eq!(get(&db, TREE, b"last"), item(99));
    // A write behind the open is read from the layer, and from the
    // pages once it is handed over.
    put(&db, TREE, b"after", item(7));
    assert_eq!(get(&db, TREE, b"after"), item(7));
    let after = root_hash(&db);
    hand_over(&db);
    assert_eq!(get(&db, TREE, b"after"), item(7));
    assert_eq!(root_hash(&db), after);
    drop(db);
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    assert_eq!((recovered.commits, recovered.read), (0, 0));
    assert_eq!(root_hash(&db), after);
}

#[test]
fn a_store_that_is_closed_with_every_commit_in_its_log_holds_them_after_its_open() {
    let dir = tempfile::tempdir().expect("a directory");
    let root = {
        let db = open(dir.path());
        put(&db, NOWHERE, b"tree", Element::empty_tree());
        put(&db, TREE, b"inner", Element::empty_tree());
        for n in 0..20 {
            put(&db, TREE, &[n], item(n));
            put(&db, &[b"tree", b"inner"], &[n], item(n));
        }
        // An item is written again and one is deleted, in the log too.
        put(&db, TREE, &[3], item(33));
        let version = GroveVersion::latest();
        (db.delete(TREE, &[4], None, None, version))
            .unwrap()
            .expect("a delete");
        assert_eq!(db.engine().unkept_pages().expect("pages").0, 0);
        root_hash(&db)
    };
    let db = open(dir.path());
    let recovered = db
        .engine()
        .unkept_recovered()
        .expect("a store that is opened");
    // The commit that entered the root Merk, the two trees, 40 items,
    // the item written again and the delete.
    assert_eq!(recovered.commits, 45, "{recovered:?}");
    assert_eq!(root_hash(&db), root);
    assert_eq!(get(&db, TREE, &[3]), item(33));
    assert_eq!(get(&db, &[b"tree", b"inner"], &[19]), item(19));
    let version = GroveVersion::latest();
    let gone = db.get(TREE, &[4], None, version).unwrap();
    assert!(gone.is_err(), "the deleted item is read: {gone:?}");
    assert!(db.engine().unkept_pages().expect("pages").0 > 0);
}

#[test]
fn a_directory_that_holds_something_else_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("a file"), b"of another").expect("a file");
    let refused = LigninEngine::open_over_a_store(dir.path(), &Options::default());
    let refused = refused.expect_err("a directory that is not empty");
    assert!(refused.to_string().contains("not empty"), "{refused}");
}
