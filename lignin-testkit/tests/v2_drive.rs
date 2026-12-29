//! Runs of the maker of one group (`lignin_testkit::maker::run`), held
//! to groves on RocksDB.
//!
//! 1. **The aging run through the maker gives the grove that GroveDB
//!    makes of it.** A small state of the reference workload is loaded
//!    into a grove on RocksDB and fed to the bulk builder. The blocks of
//!    the aging run are then applied to the grove, and through a driver
//!    to a forest whose groups the maker writes back, with a relayout
//!    beside them. After the run the pages hold what the aged grove
//!    holds: every Merk with the same keys, under each key the same
//!    value and the same keys of the two children, so the forest keeps
//!    Merk's shapes. Both indexes of the workload, into a store in
//!    memory and into a store of pages in a directory, which is opened
//!    again and verifies itself.
//! 2. **A state that is grown node by node holds the state.** The nodes
//!    of the fed store are put into a forest with no node, in the order
//!    of their keys and in a random order, four a step, and written back
//!    group by group: the pages hold every Merk with the same keys and
//!    values.
//! 3. **What a run counts adds up:** the pages of each kind by the
//!    layouts' counts are the pages that the store holds, the ways and
//!    the scan see every record, and the runs of a write-back are no more
//!    than its images.

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use grovedb::{Element, GroveDb, RocksDbEngine};
use grovedb_version::version::GroveVersion;
use lignin_format::{
    v2::{rows::Row, Columns, Generation, Identity, NodePlace, PageNumber},
    CommitVersion,
};
use lignin_io::StdVfs;
use lignin_store::v2::{First, Options, Pages, Store};
use lignin_testkit::{
    golden::run::STACK_BYTES,
    maker::{
        drive::Driver,
        feed::{feed, Fed, ROOT},
        run::{
            base_of, forest_of, gets, held_of, range, read_of, sample, scan, ways, Disk, OverPages,
            Run, RunError, Source, Target, ValueAt,
        },
    },
    workload::{
        aging::{Aging, BLOCK},
        apply::Transactions,
        drive::{Documents, Index},
        op::Write,
        Op,
    },
};
use lignin_tree::maker::{
    check::Walk,
    forest::{BaseRow, Forest},
    mem::MemStore,
    BulkParams,
};

const SEED: u64 = 0x12B5;
/// The transitions of a group, and the pages of the relayout with one.
const GROUP: u64 = 200;
const RELAY: u32 = 30;

fn on_a_big_stack<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, run)
            .expect("a thread")
            .join()
            .expect("the run ends")
    })
}

fn workload(index: Index) -> Documents {
    Documents {
        documents: 600,
        owners: 12,
        index,
        ..Documents::reference()
    }
}

/// A grove on RocksDB that the load of `workload` left.
fn loaded(workload: &Documents) -> (tempfile::TempDir, GroveDb<RocksDbEngine>) {
    let version = GroveVersion::latest();
    let dir = tempfile::tempdir().expect("a directory");
    let db = GroveDb::<RocksDbEngine>::open_with_engine(dir.path()).expect("a grove on RocksDB");
    {
        let mut transactions = Transactions::new(&db);
        for op in workload.stream(SEED) {
            let applied = transactions.apply(&op, version);
            applied.value.expect("the load is applied");
        }
        let committed = transactions.apply(&Op::Commit, version);
        committed.value.expect("the load is committed");
    }
    (dir, db)
}

/// What the pages hold: every node by the keys of the hosts above it,
/// each with the position of the Merk under it, and its own key; with
/// its value and the keys of its two children.
type Trees = BTreeMap<(Vec<(Vec<u8>, usize)>, Vec<u8>), (Vec<u8>, Vec<u8>, Vec<u8>)>;

struct TreesOf {
    root: Option<NodePlace>,
    own: bool,
    flat_root: Option<PageNumber>,
}

impl OverPages for TreesOf {
    type Out = Trees;

    fn over<P: Pages>(self, pages: &P) -> Trees {
        let mut trees = Trees::new();
        let Some(root) = self.root else {
            return trees;
        };
        // The path of the Merks that each host hosts.
        let mut paths: HashMap<Identity, Vec<(Vec<u8>, usize)>> = HashMap::new();
        let mut walk = Walk::new(pages);
        walk.merk(root, self.own, &mut |seen| {
            let path = match seen.host {
                None => Vec::new(),
                Some((host, position)) => {
                    let mut path = paths[&host].clone();
                    path.last_mut().expect("a host has a key").1 = position;
                    path
                }
            };
            let mut below = path.clone();
            below.push((seen.node.key.to_vec(), 0));
            paths.insert(seen.node.identity, below);
            let held = (
                seen.value.to_vec(),
                seen.child_keys[0].to_vec(),
                seen.child_keys[1].to_vec(),
            );
            let before = trees.insert((path, seen.node.key.to_vec()), held);
            assert!(before.is_none(), "a key twice in one Merk");
        })
        .expect("the pages are ones a reader may rely on");
        assert_eq!(walk.unnamed_values(), 0);
        if let Some(flat_root) = self.flat_root {
            (walk.flat(flat_root, &mut |_, _| {})).expect("the flat tree reads");
        }
        assert_eq!(
            walk.lost(pages.numbers()),
            Vec::new(),
            "pages that nothing names"
        );
        trees
    }
}

/// How two groves differ, for the text of a failure: how many nodes only
/// one has, how many differ in their value alone and how many in a
/// child, with the first of each.
fn differ(pages: &Trees, grove: &Trees) -> String {
    let hex = |bytes: &[u8]| -> String {
        let shown: String = (bytes.iter().take(6))
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("{shown}({})", bytes.len())
    };
    let at = |(path, key): &(Vec<(Vec<u8>, usize)>, Vec<u8>)| -> String {
        let path: Vec<String> = (path.iter())
            .map(|(key, position)| format!("{}#{position}", hex(key)))
            .collect();
        format!("/{} key {}", path.join("/"), hex(key))
    };
    let (mut only_pages, mut only_grove, mut value, mut child) = (0, 0, 0, 0);
    let mut first: Vec<String> = Vec::new();
    let mut note = |kind: &str, count: &mut u64, text: String| {
        *count += 1;
        if *count <= 3 {
            first.push(format!("{kind}: {text}"));
        }
    };
    for (key, held) in pages {
        match grove.get(key) {
            None => note("only in the pages", &mut only_pages, at(key)),
            Some(other) if other == held => {}
            Some(other) if (&other.1, &other.2) == (&held.1, &held.2) => {
                let text = format!("{} value {} for {}", at(key), hex(&held.0), hex(&other.0));
                note("another value", &mut value, text);
            }
            Some(other) => {
                let text = format!(
                    "{} children {} {} for {} {}",
                    at(key),
                    hex(&held.1),
                    hex(&held.2),
                    hex(&other.1),
                    hex(&other.2)
                );
                note("another child", &mut child, text);
            }
        }
    }
    for key in grove.keys().filter(|key| !pages.contains_key(*key)) {
        note("only in the grove", &mut only_grove, at(key));
    }
    format!(
        "pages {} nodes, grove {}: only in the pages {only_pages}, only in the grove \
         {only_grove}, another value {value}, another child {child}\n{}",
        pages.len(),
        grove.len(),
        first.join("\n")
    )
}

fn fed_into_memory(db: &GroveDb<RocksDbEngine>) -> (MemStore, Fed) {
    let mut store = MemStore::new();
    let version = GroveVersion::latest();
    let fed =
        feed(db, version, &mut store, BulkParams::DEFAULT, 90, None).expect("the grove is fed");
    (store, fed)
}

/// What the grove holds, by the pages that a feed of it makes.
fn trees_of_the_grove(db: &GroveDb<RocksDbEngine>) -> Trees {
    let (store, fed) = fed_into_memory(db);
    store.pages(TreesOf {
        root: fed.root.root,
        own: fed.root.own_value_pages,
        flat_root: fed.flat_root,
    })
}

/// Ages the grove and the run by the same blocks, a write-back with each
/// group, and holds what the run counts to what its store holds.
fn aged<T: Target>(
    db: &GroveDb<RocksDbEngine>,
    workload: Documents,
    run: &mut Run<T>,
    steps: u64,
) -> Result<(), RunError> {
    let version = GroveVersion::latest();
    let mut driver = Driver::new(version);
    let mut aging = Aging::new(workload, SEED, 0);
    let mut transactions = Transactions::new(db);
    let mut since = 0;
    for block in aging.blocks(steps) {
        for op in &block {
            let mut read = |place| run.target.pages(ValueAt(place));
            (driver.apply(&mut run.forest, op, &mut read)).expect("the driver takes the write");
            let applied = transactions.apply(op, version);
            applied.value.expect("the grove takes the write");
        }
        let committed = transactions.apply(&Op::Commit, version);
        committed.value.expect("the block is committed");
        run.step(BLOCK);
        run.commit()?;
        since += BLOCK;
        if since == GROUP {
            since = 0;
            let made = run.group(RELAY)?;
            let images = made.back().images().count() as u64;
            let lap = run.lap();
            assert_eq!((lap.groups, lap.steps, lap.images), (1, GROUP, images));
            assert!(lap.runs >= 1 && lap.runs <= images, "{lap:?}");
        }
    }
    if since > 0 {
        run.group(RELAY)?;
    }
    let driven = driver.driven();
    assert!(
        driven.came > 0 && driven.replaced > 0 && driven.went > 0,
        "{driven:?}"
    );
    // Roots changed, and the elements that host them were written again.
    assert!(driven.named > 0, "{driven:?}");
    Ok(())
}

/// Holds what a run counted and what its forest says to its pages.
struct Checked<'a> {
    forest: &'a Forest,
    own: bool,
    held: lignin_testkit::maker::run::Held,
}

impl OverPages for Checked<'_> {
    type Out = ();

    fn over<P: Pages>(self, pages: &P) {
        let forest = self.forest;
        assert_eq!(held_of(pages).unwrap(), self.held, "the layouts' counts");
        let scanned = scan(pages, forest, self.own).unwrap();
        assert_eq!(scanned.records, forest.len() as u64);
        assert_eq!(scanned.spine.pages, self.held.spine);
        assert_eq!(scanned.own.pages + scanned.shared.pages, self.held.value);
        // Every value outside its record has one entry, in a page of one
        // of the two kinds, and the entries take no more than their pages
        // hold.
        let merks = || scanned.merks.values();
        let outside: u64 = merks().map(|merk| merk.outside).sum();
        let (in_own, in_shared): (u64, u64) = (
            merks().map(|merk| merk.in_own.count).sum(),
            merks().map(|merk| merk.in_shared.count).sum(),
        );
        assert_eq!(in_own + in_shared, outside);
        assert!(merks().map(|merk| merk.in_own.bytes).sum::<u64>() <= scanned.own.bytes);
        assert!(merks().map(|merk| merk.in_shared.bytes).sum::<u64>() <= scanned.shared.bytes);
        assert_eq!(in_own == 0, scanned.own.bytes == 0);
        assert_eq!(in_shared == 0, scanned.shared.bytes == 0);
        let (with_own, with_shared) = scanned.merks_with_values();
        let with_a_value = merks().filter(|merk| merk.outside > 0).count() as u64;
        assert!(with_own <= with_a_value && with_shared <= with_a_value);
        assert!(with_own + with_shared >= with_a_value);
        // Of the Merks of any size: those with half a page in shared
        // pages are among those with a value there, and the one with the
        // most is one of them.
        let (large, bytes, most) = scanned.large_in_shared(0);
        assert!(large <= with_shared);
        assert!(bytes <= scanned.shared.bytes && most[2] <= bytes);
        assert_eq!(large == 0, most == [0; 4]);
        assert_eq!(scanned.large_in_shared(u64::MAX), (0, 0, [0; 4]));
        assert!(scanned.spine.percent() > 50.0 && scanned.spine.percent() <= 100.0);
        let measured = ways(forest).unwrap();
        assert_eq!(measured.all.values().sum::<u64>(), forest.len() as u64);
        let (mean, below_top) = measured.get();
        assert!(mean >= 1.0 && below_top <= mean, "{mean} {below_top}");
        assert!(!measured.top[0].is_empty() && measured.top[0].len() == 1);
        // A read of some records passes no more spine pages than a get of
        // each alone, and the pages of the first levels are among them.
        let all = gets(forest);
        let some = sample(&all, 50, SEED);
        let read = read_of(pages, forest, &measured, &some).unwrap();
        assert_eq!(read.records, 50);
        // A sample draws no node twice, and all of them when more are
        // asked for than there are.
        let whole: HashSet<_> = sample(&all, all.len() + 1, SEED).into_iter().collect();
        assert_eq!(whole.len(), all.len());
        assert_eq!(sample(&all, 50, SEED), some);
        assert!(
            read.spine >= 1 && read.spine_below_top < read.spine,
            "{read:?}"
        );
        assert!(read.bytes().0 > read.bytes().1);
        // A range reads neighbours: fewer spine pages than as many
        // records drawn from everywhere.
        let rows = range(forest, some[0], 20);
        assert!(!rows.is_empty() && rows.len() <= 20);
        let ranged = read_of(pages, forest, &measured, &rows).unwrap();
        assert!(ranged.spine <= read.spine, "{ranged:?} {read:?}");
    }
}

#[test]
fn the_aging_run_through_the_maker_gives_the_grove_that_grovedb_makes_of_it() {
    on_a_big_stack(|| {
        for index in Index::ALL {
            let workload = workload(index);
            let steps = 1_200;

            // Into a store in memory.
            let (_dir, db) = loaded(&workload);
            let (store, fed) = fed_into_memory(&db);
            let forest = forest_of(&store, fed.flat_root, fed.counter).unwrap();
            let held = held_of(&store).unwrap();
            let mut run = Run::new(store, forest, fed.flat_root, CommitVersion::EMPTY, held);
            aged(&db, workload, &mut run, steps).unwrap();
            let (root, own) = run.base();
            let flat_root = run.flat_root();
            let pages = run.target.pages(TreesOf {
                root,
                own,
                flat_root,
            });
            let grove = trees_of_the_grove(&db);
            assert!(
                pages == grove,
                "{index:?}: the pages are not the grove: {}",
                differ(&pages, &grove)
            );
            assert!(grove.len() > 1_000, "{index:?}: {}", grove.len());
            run.target.pages(Checked {
                forest: &run.forest,
                own,
                held: run.held,
            });
            // The relayout went on beside the groups.
            assert!(run.pass.begun() >= 1 && run.totals.report.relaid > 0);
            assert_eq!(run.totals.steps, steps);
            drop(db);

            // Into a store of pages in a directory, which is opened again.
            let (_dir, db) = loaded(&workload);
            let at = tempfile::tempdir().expect("a directory");
            let disk = || Arc::new(StdVfs);
            let version = GroveVersion::latest();
            let mut making = Store::make(disk(), at.path(), Options::default()).expect("a making");
            let fed = feed(&db, version, &mut making, BulkParams::DEFAULT, 90, None).expect("fed");
            let first = First {
                covers: CommitVersion::EMPTY,
                counter: fed.counter,
                flat_root: fed.flat_root,
            };
            let store = making.finish(first).expect("the store is made");
            let forest = forest_of(&store.view(), fed.flat_root, fed.counter).unwrap();
            let held = held_of(&store.view()).unwrap();
            let target = Disk::new(store);
            let mut run = Run::new(target, forest, fed.flat_root, CommitVersion::EMPTY, held);
            aged(&db, workload, &mut run, steps).unwrap();
            let (root, own) = run.base();
            run.target.pages(Checked {
                forest: &run.forest,
                own,
                held: run.held,
            });
            assert_eq!(run.totals.commits, steps.div_ceil(BLOCK));
            let flat_root_of_the_run = run.flat_root();
            let Run { target, .. } = run;
            target.store().verify().expect("the store verifies");
            drop(target);
            let store = Store::open(disk(), at.path(), Options::default()).expect("it opens");
            store.verify().expect("the store verifies after the open");
            let view = store.view();
            let head = view.table().head();
            assert_eq!(head.covers.get(), steps.div_ceil(BLOCK));
            let base = base_of(&view, head.flat_root).unwrap();
            assert_eq!((base.root, base.own_value_pages), (root, own));
            let flat_root = head.flat_root;
            assert_eq!(flat_root, flat_root_of_the_run);
            let pages = TreesOf {
                root,
                own,
                flat_root,
            }
            .over(&view);
            assert!(
                pages == grove,
                "{index:?}: the pages on the disk are not the grove: {}",
                differ(&pages, &grove)
            );
        }
    });
}

#[test]
fn a_state_that_is_grown_node_by_node_holds_the_state() {
    on_a_big_stack(|| {
        let workload = workload(Index::OwnerCreated);
        let (_dir, db) = loaded(&workload);
        let (store, fed) = fed_into_memory(&db);
        let state = trees_of_the_grove(&db);
        let base = base_of(&store, fed.flat_root).unwrap();
        let root = base.root.expect("the state has a node");
        let source = Source::read(&store, root, base.own_value_pages).unwrap();
        assert_eq!(source.len(), state.len());
        let random = source.in_random_order(SEED);
        let by_key = source.in_key_order();
        assert_ne!(random, by_key);
        for order in [by_key, random] {
            assert_eq!(order.len(), source.len());
            let forest = Forest::new(base.generation, base.row.clone());
            let mut run = Run::new(
                MemStore::new(),
                forest,
                None,
                CommitVersion::EMPTY,
                Default::default(),
            );
            let mut put = HashMap::new();
            // Four nodes a step, a commit with each twenty steps and a
            // write-back with each two hundred.
            for (at, &node) in order.iter().enumerate() {
                source.put(&mut run.forest, &mut put, node).unwrap();
                let nodes = at as u64 + 1;
                if !nodes.is_multiple_of(4) && at + 1 != order.len() {
                    continue;
                }
                run.step(1);
                if run.totals.steps.is_multiple_of(BLOCK) || at + 1 == order.len() {
                    run.commit().unwrap();
                }
                if run.totals.steps.is_multiple_of(GROUP) || at + 1 == order.len() {
                    run.group(GROUP as u32).unwrap();
                }
            }
            let (root, own) = run.base();
            let flat_root = run.flat_root();
            let grown = run.target.pages(TreesOf {
                root,
                own,
                flat_root,
            });
            // The same Merks with the same keys and values; the shapes
            // are those of the order the nodes came in.
            let held = |trees: &Trees| -> Vec<_> {
                (trees.iter())
                    .map(|(at, (value, ..))| (at.clone(), value.clone()))
                    .collect()
            };
            assert!(
                held(&grown) == held(&state),
                "the grown pages are not the state"
            );
            run.target.pages(Checked {
                forest: &run.forest,
                own,
                held: run.held,
            });
            assert!(run.totals.report.relaid > 0 && run.pass.begun() >= 1);
        }
    });
}

#[test]
fn a_tree_that_goes_and_comes_again_is_another_merk_for_the_driver() {
    let version = GroveVersion::latest();
    let generation = Generation::new(1 << 39).unwrap();
    let row = Row::Namespace {
        prefix: &ROOT,
        generation,
    };
    let base_row = BaseRow {
        key: row.key().unwrap(),
        tree_type: 0,
        columns: Columns::NONE,
        unlinked: false,
    };
    let mut forest = Forest::new(generation, base_row);
    let mut driver = Driver::new(version);
    let base = forest.base();
    let under = vec![b"tree".to_vec()];
    let insert = |path: &[Vec<u8>], key: &[u8], element: Element| {
        Op::Write(Write::Insert {
            path: path.to_vec(),
            key: key.to_vec(),
            element,
        })
    };
    let delete = |path: &[Vec<u8>], key: &[u8]| {
        Op::Write(Write::Delete {
            path: path.to_vec(),
            key: key.to_vec(),
        })
    };
    // No page is read: the element of the host is stated in the group.
    let mut apply = |forest: &mut Forest, op: Op| {
        (driver.apply(forest, &op, &mut |_| None)).expect("the driver takes the write");
    };
    let hosted = |forest: &Forest| {
        let host = forest.find(base, b"tree").expect("the tree");
        let stated = forest.stated(host).expect("the element was stated");
        let element = Element::deserialize(stated, version).expect("an element");
        (forest.hosted(host, 0).expect("its Merk"), element)
    };
    // A tree with one node: its element names the node as the root.
    apply(&mut forest, insert(&[], b"tree", Element::empty_tree()));
    apply(
        &mut forest,
        insert(&under, b"a", Element::new_item(vec![1; 20])),
    );
    let (first, element) = hosted(&forest);
    assert!(forest.find(first, b"a").is_some());
    assert_eq!(element, Element::Tree(Some(b"a".to_vec()), None));
    // The tree goes and comes again: what is put under its path goes into
    // the Merk of the tree that is there, which holds nothing of the one
    // before.
    apply(&mut forest, delete(&[], b"tree"));
    apply(&mut forest, insert(&[], b"tree", Element::empty_tree()));
    apply(
        &mut forest,
        insert(&under, b"b", Element::new_item(vec![2; 20])),
    );
    let (second, element) = hosted(&forest);
    assert_ne!(first, second);
    assert!(forest.find(second, b"b").is_some() && forest.find(second, b"a").is_none());
    assert_eq!(element, Element::Tree(Some(b"b".to_vec()), None));
    // Its last node goes: the element names no root.
    apply(&mut forest, delete(&under, b"b"));
    let (_, element) = hosted(&forest);
    assert_eq!(element, Element::Tree(None, None));
    let driven = driver.driven();
    assert_eq!(
        (driven.came, driven.went, driven.hosted, driven.named),
        (4, 2, 2, 3)
    );
}

#[test]
fn a_read_counts_the_pages_of_a_long_value_once_with_its_index_pages() {
    let kind = lignin_format::v2::spine::ValueKind([0, 0]);
    let generation = Generation::new(1 << 39).unwrap();
    let row = Row::Namespace {
        prefix: &ROOT,
        generation,
    };
    let base_row = BaseRow {
        key: row.key().unwrap(),
        tree_type: 0,
        columns: Columns::NONE,
        unlinked: false,
    };
    let forest = Forest::new(generation, base_row);
    let held = Default::default();
    let mut run = Run::new(MemStore::new(), forest, None, CommitVersion::EMPTY, held);
    let base = run.forest.base();
    // One value of five million bytes, which its entry names through
    // index pages, and one that its entry holds whole.
    let long = run
        .forest
        .put(base, b"long", &vec![7; 5_000_000], kind, true);
    let short = run.forest.put(base, b"short", &[8; 300], kind, true);
    run.commit().unwrap();
    run.group(0).unwrap();
    let held = run.held;
    assert_eq!(held, run.target.pages(Counted));
    // The long pages and the index pages of the store are all the long
    // value's: more than its bytes fill, by the index pages.
    let data = 5_000_000u64.div_ceil(lignin_format::v2::long::LONG_ROOM as u64);
    assert!(held.long > data && held.long <= data + 3, "{held:?}");
    let top = ways(&run.forest).unwrap();
    let forest = &run.forest;
    let read = |nodes: Vec<_>| -> lignin_testkit::maker::run::Reads {
        run.target.pages(ReadOf {
            forest,
            top: &top,
            nodes,
        })
    };
    // Its value page, every long page and every index page, each once,
    // also where the node is asked for twice.
    let once = read(vec![long]);
    assert_eq!((once.records, once.value), (1, 1 + held.long));
    assert_eq!(read(vec![long, long]), once);
    // A value that its entry holds whole is its value page.
    assert_eq!(read(vec![short]).value, 1);
    let both = read(vec![short, long, short]);
    assert_eq!(both.records, 2);
    assert!(both.value == once.value || both.value == once.value + 1);
}

struct Counted;

impl OverPages for Counted {
    type Out = lignin_testkit::maker::run::Held;

    fn over<P: Pages>(self, pages: &P) -> Self::Out {
        held_of(pages).unwrap()
    }
}

struct ReadOf<'a> {
    forest: &'a Forest,
    top: &'a lignin_testkit::maker::run::WaysOf,
    nodes: Vec<lignin_tree::maker::forest::NodeId>,
}

impl OverPages for ReadOf<'_> {
    type Out = lignin_testkit::maker::run::Reads;

    fn over<P: Pages>(self, pages: &P) -> Self::Out {
        read_of(pages, self.forest, self.top, &self.nodes).unwrap()
    }
}
