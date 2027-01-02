//! What lies beside each subtree of a grove, as the lower half on the
//! pages of the new store counts it and as RocksDB's cursors pass it.
//!
//! ```text
//! v2_beside DIR [--fringe PREFIXES] [--budget MIB] [--named FILE] [--counts N,N,...] [--every N]
//! ```
//!
//! `DIR` is a GroveDB on RocksDB. It is opened as GroveDB opens it, which
//! writes to it: give it a copy. The grove is fed to the bulk builder
//! (`lignin_testkit::maker::feed`) into a store in memory, with the rows
//! of a fringe each of whose ends keeps `--fringe` prefixes (4,096 with
//! no such option).
//!
//! The other reading is RocksDB's. The grove is walked by its elements,
//! Merk by Merk along the links of its nodes, and the records under each
//! prefix that an element leads to are counted with the cursors of its
//! subtree, in the data column and in the aux column. `--named FILE`
//! names prefixes that no element leads to, in hex, one at the head of
//! each line: their records are counted the same way. RocksDB's cursor
//! passes those records, and the pages hold none of them.
//!
//! For every subtree and the root Merk, each of the two lines, each end
//! and each of `--counts` (1, 2, 3, 7 and 50 with no such option):
//!
//! 1. What the lower half answers (`Spine::beyond`) is held to the
//!    records under the prefixes that an element leads to.
//! 2. RocksDB's own cursor of the subtree is stepped off the subtree's
//!    keys a number of times and back as many. A cursor that has stepped
//!    past the end of its column takes no further step, so it comes back
//!    to its key exactly where that many records lie beyond. Where the
//!    pages hold fewer records beyond the subtree than the largest count,
//!    the most steps that come back are searched, up to that count: the
//!    count as RocksDB has it. For every `--every`th subtree otherwise
//!    (64th with no such option) the cursor is stepped that count once,
//!    which it must come back from. What the cursor passes is held to
//!    the records under every prefix that is known, the named ones with
//!    the others. It has a key to begin at only where the subtree has a
//!    record on the line: the counts of a subtree with none are held to
//!    the records by their prefixes alone.
//!
//! A count that differs with the records of the named prefixes is one
//! that they touch. Those are counted apart, and each is named on a line
//! that begins `TOUCHED`: the path of its subtree, the line, the end, the
//! count, what the store answers and what RocksDB's cursor passes. The
//! process ends with a failure where any count is not what is said here,
//! so a prefix that is left out of the names fails it wherever its
//! records lie within a count that is searched. With no prefix
//! named, a count of the cursor above what the prefixes of the grove
//! hold is counted apart too, and is no failure: the cursor passed
//! records that no element leads to, and nothing says here whose they
//! are.

use std::{collections::BTreeMap, path::PathBuf, time::Instant};

use grovedb::{
    engine::lignin::{hosted_by_element, reader::hosts::GroveNames},
    GroveDb, RocksDbEngine, Transaction,
};
use grovedb_merk::{
    store::lignin::reader::Spine,
    tree::{kv::ValueDefinedCostType, TreeNode},
};
use grovedb_path::SubtreePath;
use grovedb_storage::{prefix::build_prefix, RawIterator, Storage, StorageContext};
use grovedb_version::version::GroveVersion;
use lignin_format::v2::{rows::Column, PageKind};
use lignin_store::v2::{Epoch, Error as StoreError, Identity, Image, NodePlace, PageNumber, Pages};
use lignin_testkit::maker::feed::{feed, ROOT};
use lignin_tree::maker::{mem::MemStore, BulkParams};

/// The walk of a grove goes one call deeper for each tree on a path.
const STACK_BYTES: usize = 256 << 20;

/// How many prefixes each end of a line keeps in the rows of the fringe,
/// where the command line names no length.
const FRINGE: usize = 4096;

type NoCost = fn(&[u8], &GroveVersion) -> Option<ValueDefinedCostType>;

/// How many records a column holds under each prefix that has one.
type Records = BTreeMap<[u8; 32], u64>;

struct Options {
    dir: PathBuf,
    fringe: usize,
    budget: usize,
    named: Option<PathBuf>,
    counts: Vec<usize>,
    every: usize,
}

fn options() -> Options {
    let mut options = Options {
        dir: PathBuf::new(),
        fringe: FRINGE,
        budget: usize::MAX,
        named: None,
        counts: vec![1, 2, 3, 7, 50],
        every: 64,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} takes a value"))
        };
        let number = |name: &str, given: &str| -> usize {
            (given.parse()).unwrap_or_else(|_| panic!("{name} takes a number, not {given}"))
        };
        match arg.as_str() {
            "--fringe" => options.fringe = number("--fringe", &value("--fringe")),
            "--budget" => options.budget = number("--budget", &value("--budget")) << 20,
            "--named" => options.named = Some(PathBuf::from(value("--named"))),
            "--counts" => {
                let given = value("--counts");
                let counts = given.split(',').map(|count| number("--counts", count));
                options.counts = counts.collect();
            }
            "--every" => options.every = number("--every", &value("--every")).max(1),
            dir if !dir.starts_with("--") => options.dir = PathBuf::from(dir),
            other => panic!("no option {other}"),
        }
    }
    assert!(
        options.dir.is_dir(),
        "give the directory of a GroveDB on RocksDB"
    );
    options
}

/// The grove on RocksDB while it is read.
struct Source<'a> {
    db: &'a GroveDb<RocksDbEngine>,
    transaction: &'a Transaction<'a, RocksDbEngine>,
    version: &'a GroveVersion,
    /// The prefixes that an element leads to, the root Merk's first.
    subtrees: Vec<[u8; 32]>,
    /// For each of them the path of its host, and which of the host's
    /// subtrees it is.
    paths: Vec<(Vec<Vec<u8>>, usize)>,
    nodes: u64,
    data: Records,
    aux: Records,
}

/// The records that the cursors of the subtree under `prefix` pass, in
/// the data column and in the aux column.
fn records_under(
    db: &GroveDb<RocksDbEngine>,
    transaction: &Transaction<'_, RocksDbEngine>,
    prefix: [u8; 32],
) -> [u64; 2] {
    let storage = db.raw_storage();
    let context = storage
        .get_transactional_storage_context_by_subtree_prefix(prefix, None, transaction)
        .unwrap();
    [context.raw_iter(), context.raw_iter_aux()].map(|mut cursor| {
        cursor.seek_to_first().unwrap();
        let mut records = 0;
        while cursor.valid().unwrap() {
            records += 1;
            cursor.next().unwrap();
        }
        cursor.status().expect("the cursor read");
        records
    })
}

impl Source<'_> {
    fn count(&mut self, prefix: [u8; 32]) {
        let [data, aux] = records_under(self.db, self.transaction, prefix);
        if data > 0 {
            self.data.insert(prefix, data);
        }
        if aux > 0 {
            self.aux.insert(prefix, aux);
        }
    }

    /// Reads the Merk under `prefix` along its links from the node under
    /// `root_key`, and every subtree below it. `path` is its path.
    fn merk(&mut self, prefix: [u8; 32], root_key: Vec<u8>, path: &mut Vec<Vec<u8>>) {
        let (db, transaction, version) = (self.db, self.transaction, self.version);
        let storage = db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(prefix, None, transaction)
            .unwrap();
        let fetch = |key: Vec<u8>| {
            let record = context.get(&key).unwrap().expect("a read");
            let record = record.expect("a node under a key that is named");
            TreeNode::decode_raw(&record, key, None::<NoCost>, version).expect("a node")
        };
        let mut stack = Vec::new();
        let mut down = Some(root_key);
        loop {
            while let Some(key) = down.take() {
                let tree = fetch(key);
                down = tree.link(true).map(|link| link.key().to_vec());
                stack.push(tree);
            }
            let Some(tree) = stack.pop() else {
                break;
            };
            self.nodes += 1;
            path.push(tree.key().to_vec());
            let own = build_prefix(SubtreePath::from(path.as_slice())).value;
            let hosted = hosted_by_element(tree.value_as_slice(), own).expect("an element");
            for (position, below) in hosted.into_iter().enumerate() {
                self.subtrees.push(below.prefix);
                self.paths.push((path.clone(), position));
                self.count(below.prefix);
                // A tree of flat records has no Merk, and a Merk whose
                // element names no root has no node.
                let root_key = match below.tree_type.uses_non_merk_data_storage() {
                    true => None,
                    false => below.root_key,
                };
                if let Some(root_key) = root_key {
                    self.merk(below.prefix, root_key, path);
                }
            }
            path.pop();
            down = tree.link(false).map(|link| link.key().to_vec());
        }
    }
}

/// The records of a line by prefix, with their sums from the low end.
struct Line {
    prefixes: Vec<[u8; 32]>,
    /// `sums[at]` is how many records lie under the prefixes before the
    /// one at `at`.
    sums: Vec<u64>,
}

impl Line {
    fn of(records: &Records) -> Self {
        let mut sums = vec![0];
        for held in records.values() {
            sums.push(sums[sums.len() - 1] + held);
        }
        Self {
            prefixes: records.keys().copied().collect(),
            sums,
        }
    }

    fn all(&self) -> u64 {
        self.sums[self.prefixes.len()]
    }

    /// How many records lie behind `prefix`, or with `back` before it.
    fn beyond(&self, prefix: &[u8; 32], back: bool) -> u64 {
        match back {
            true => self.sums[self.prefixes.partition_point(|held| held < prefix)],
            false => self.all() - self.sums[self.prefixes.partition_point(|held| held <= prefix)],
        }
    }
}

/// Whether RocksDB's cursor of `column` for the subtree under `prefix`,
/// set at the last key of the subtree, or with `back` at the first,
/// comes back to that key after `steps` steps off the subtree's keys and
/// as many back. `None` for a subtree with no record in the column.
fn comes_back(
    db: &GroveDb<RocksDbEngine>,
    transaction: &Transaction<'_, RocksDbEngine>,
    column: Column,
    prefix: [u8; 32],
    back: bool,
    steps: usize,
) -> Option<bool> {
    let storage = db.raw_storage();
    let context = storage
        .get_transactional_storage_context_by_subtree_prefix(prefix, None, transaction)
        .unwrap();
    let mut cursor = match column {
        Column::Data => context.raw_iter(),
        _ => context.raw_iter_aux(),
    };
    match back {
        true => cursor.seek_to_first().unwrap(),
        false => cursor.seek_to_last().unwrap(),
    }
    let began_at = cursor.key().unwrap().map(<[u8]>::to_vec)?;
    for outwards in [true, false] {
        for _ in 0..steps {
            match outwards == back {
                true => cursor.prev().unwrap(),
                false => cursor.next().unwrap(),
            }
        }
    }
    Some(cursor.key().unwrap() == Some(&began_at[..]))
}

/// How many records RocksDB's cursor of `column` passes beyond the keys
/// of the subtree under `prefix`, counted up to `most`: the most steps
/// that it comes back from ([`comes_back`]), found by halving. `None` for
/// a subtree with no record in the column.
fn passes(
    db: &GroveDb<RocksDbEngine>,
    transaction: &Transaction<'_, RocksDbEngine>,
    column: Column,
    prefix: [u8; 32],
    back: bool,
    most: usize,
) -> Option<usize> {
    if comes_back(db, transaction, column, prefix, back, most)? {
        return Some(most);
    }
    // It comes back from no step, and not from `most`.
    let (mut comes, mut too_many) = (0, most);
    while too_many - comes > 1 {
        let between = comes + (too_many - comes) / 2;
        match comes_back(db, transaction, column, prefix, back, between)? {
            true => comes = between,
            false => too_many = between,
        }
    }
    Some(comes)
}

/// The pages of a store in memory, which count the spine pages that they
/// are asked for.
struct Asked<'s> {
    pages: &'s MemStore,
    spine: std::cell::Cell<u64>,
}

impl Pages for Asked<'_> {
    type Pin<'a>
        = &'a Image
    where
        Self: 'a;

    fn epoch(&self) -> Epoch {
        self.pages.epoch()
    }

    fn page(&self, page: PageNumber) -> Result<&Image, StoreError> {
        let image = self.pages.page(page)?;
        if image[0] == PageKind::Spine.code() {
            self.spine.set(self.spine.get() + 1);
        }
        Ok(image)
    }

    fn moved(&self, identity: Identity) -> Option<NodePlace> {
        self.pages.moved(identity)
    }

    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_ {
        self.pages.numbers()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The prefixes that `file` names: 64 hex digits at the head of a line.
fn named_in(file: &PathBuf) -> Vec<[u8; 32]> {
    let text = std::fs::read_to_string(file).expect("the file of the named prefixes");
    let mut named = Vec::new();
    for line in text.lines() {
        let Some(word) = line.split_whitespace().next() else {
            continue;
        };
        let digits: Vec<u8> = (word.chars())
            .map(|digit| digit.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()
            .unwrap_or_else(|| panic!("no prefix in hex: {word}"));
        assert_eq!(digits.len(), 64, "no prefix in hex: {word}");
        let mut prefix = [0; 32];
        for (byte, pair) in prefix.iter_mut().zip(digits.chunks(2)) {
            *byte = pair[0] << 4 | pair[1];
        }
        named.push(prefix);
    }
    named
}

/// How many counts that the named prefixes touch are named on a line of
/// their own.
const TOUCHED_NAMED: u64 = 10_000;

/// A path as its keys in hex, each behind a stroke, and the position of
/// a subtree that is not its host's first.
fn path_of((path, position): &(Vec<Vec<u8>>, usize)) -> String {
    let mut said: String = path.iter().map(|key| format!("/{}", hex(key))).collect();
    if path.is_empty() {
        said.push('/');
    }
    if *position > 0 {
        said.push_str(&format!(" (subtree {position} of its host)"));
    }
    said
}

/// What the reads of one line came to.
#[derive(Debug, Default)]
struct Came {
    /// The reads that the lower half answered.
    reads: u64,
    /// Of them, those for which it asked for a spine page: the records
    /// were counted.
    counted: u64,
    /// The reads that were not answered with the records under the
    /// prefixes that an element leads to.
    wrong: u64,
    /// The ends of subtrees at which the count of RocksDB's cursor was
    /// searched, and those at which it was stepped the largest count
    /// once.
    searched: u64,
    stepped: u64,
    /// The reads that were held to RocksDB's cursor.
    by_the_cursor: u64,
    /// Of them, those for which the cursor does not pass what the
    /// records under every known prefix say.
    stepped_wrong: u64,
    /// Of them, with no prefix named, those for which the cursor passes
    /// more than the prefixes of the grove hold: records under a prefix
    /// that no element leads to.
    stepped_past_more: u64,
    /// Of them, those for which the cursor passes another count than the
    /// lower half answers.
    not_as_the_cursor: u64,
    /// The reads whose count differs with the records of the named
    /// prefixes.
    touched: u64,
}

fn run(options: &Options) -> bool {
    let version = GroveVersion::latest();
    let db =
        GroveDb::<RocksDbEngine>::open_with_engine(&options.dir).expect("a GroveDB on RocksDB");
    // The pages.
    let began = Instant::now();
    let mut store = MemStore::new();
    let params = BulkParams {
        fill: 90,
        budget: options.budget,
    };
    let fed = feed(&db, version, &mut store, params, 90, Some(options.fringe));
    let fed = fed.expect("the grove is fed");
    println!(
        "fed: fringe={} merks={} empty_merks={} flat_trees={} nodes={} fringe_rows={} fringe_bytes={} \
         pages={} seconds={:.1}",
        options.fringe,
        fed.counts.merks,
        fed.counts.empty_merks,
        fed.counts.flat_trees,
        fed.counts.nodes,
        fed.counts.fringe_rows,
        fed.counts.fringe_bytes,
        store.numbers().count(),
        began.elapsed().as_secs_f64(),
    );
    // RocksDB's own reading.
    let began = Instant::now();
    let transaction = db.start_transaction();
    let mut source = Source {
        db: &db,
        transaction: &transaction,
        version,
        subtrees: vec![ROOT],
        paths: vec![(Vec::new(), 0)],
        nodes: 0,
        data: Records::new(),
        aux: Records::new(),
    };
    source.count(ROOT);
    let root_key = {
        let storage = db.raw_storage();
        let context = storage
            .get_transactional_storage_context_by_subtree_prefix(ROOT, None, &transaction)
            .unwrap();
        context.get_root(b"r").unwrap().expect("a read")
    };
    if let Some(root_key) = root_key {
        source.merk(ROOT, root_key, &mut Vec::new());
    }
    let Source {
        subtrees,
        paths,
        nodes,
        data,
        aux,
        ..
    } = source;
    println!(
        "rocksdb, by its elements: subtrees={} nodes={} data: prefixes={} records={} aux: prefixes={} \
         records={} seconds={:.1}",
        subtrees.len(),
        nodes,
        data.len(),
        data.values().sum::<u64>(),
        aux.len(),
        aux.values().sum::<u64>(),
        began.elapsed().as_secs_f64(),
    );
    let mut failed = nodes != fed.counts.nodes;
    // The prefixes that no element leads to.
    let (mut every_data, mut every_aux) = (data.clone(), aux.clone());
    let named = options.named.as_ref().map_or(Vec::new(), named_in);
    let (mut led_to, mut empty) = (0, 0);
    for prefix in &named {
        if subtrees.contains(prefix) {
            led_to += 1;
            continue;
        }
        let [data, aux] = records_under(&db, &transaction, *prefix);
        empty += u64::from(data + aux == 0);
        if data > 0 {
            every_data.insert(*prefix, data);
        }
        if aux > 0 {
            every_aux.insert(*prefix, aux);
        }
    }
    println!(
        "named: prefixes={} of_them_led_to_by_an_element={led_to} with_no_record_on_a_line={empty} \
         data: prefixes={} records={} aux: prefixes={} records={}",
        named.len(),
        every_data.len() - data.len(),
        every_data.values().sum::<u64>() - data.values().sum::<u64>(),
        every_aux.len() - aux.len(),
        every_aux.values().sum::<u64>() - aux.values().sum::<u64>(),
    );
    failed |= led_to > 0;
    // The reads.
    let pages = Asked {
        pages: &store,
        spine: std::cell::Cell::new(0),
    };
    let mut lower = Spine::new(&pages, fed.flat_root);
    let lines = [
        (Column::Data, Line::of(&data), Line::of(&every_data), &data),
        (Column::Aux, Line::of(&aux), Line::of(&every_aux), &aux),
    ];
    for (column, held, passed, with_a_record) in &lines {
        let began = Instant::now();
        let mut came = Came::default();
        let (mut shown, mut shown_more) = (0, 0);
        let largest = options.counts.iter().copied().max().unwrap_or(0);
        for (at, prefix) in subtrees.iter().enumerate() {
            for back in [false, true] {
                let (on_pages, in_rocksdb) =
                    (held.beyond(prefix, back), passed.beyond(prefix, back));
                // RocksDB's own cursor: its count up to the largest that
                // is asked, searched where the pages hold fewer beyond,
                // and stepped once that far for a subtree in every so
                // many otherwise.
                let near_an_end = on_pages < largest as u64;
                let stepped = match with_a_record.contains_key(prefix)
                    && (near_an_end || at % options.every == 0)
                {
                    true => passes(&db, &transaction, *column, *prefix, back, largest),
                    false => None,
                };
                if stepped.is_some() {
                    came.searched += u64::from(near_an_end);
                    came.stepped += u64::from(!near_an_end);
                }
                for &count in &options.counts {
                    let expected = on_pages.min(count as u64);
                    let known = in_rocksdb.min(count as u64);
                    pages.spine.set(0);
                    let said = lower.beyond(*column, prefix, back, count, &mut GroveNames);
                    let said = said.expect("a count") as u64;
                    came.reads += 1;
                    came.counted += u64::from(pages.spine.get() > 0);
                    if expected != known {
                        came.touched += 1;
                        if came.touched <= TOUCHED_NAMED {
                            let cursor = match stepped {
                                Some(stepped) => format!("passes {}", stepped.min(count)),
                                None => "has no key to begin at".to_owned(),
                            };
                            println!(
                                "TOUCHED {column:?} {} the subtree at {} (prefix {}), count {count}: \
                                 the store answers {said}, RocksDB's cursor {cursor}, and {known} \
                                 records lie there under every prefix that is known",
                                match back {
                                    true => "before",
                                    false => "behind",
                                },
                                path_of(&paths[at]),
                                hex(prefix)
                            );
                        }
                    }
                    if said != expected {
                        came.wrong += 1;
                        if shown < 20 {
                            shown += 1;
                            println!(
                                "WRONG {column:?} prefix {} back {back} count {count}: the lower half \
                                 says {said}, the records under the prefixes of the grove {expected}",
                                hex(prefix)
                            );
                        }
                    }
                    let Some(stepped) = stepped else {
                        continue;
                    };
                    let cursor = stepped.min(count) as u64;
                    came.by_the_cursor += 1;
                    came.not_as_the_cursor += u64::from(cursor != said);
                    if cursor > known && named.is_empty() {
                        // More records lie there than the prefixes of
                        // the grove hold, and none were named.
                        came.stepped_past_more += 1;
                        if shown_more < 20 {
                            shown_more += 1;
                            println!(
                                "MORE {column:?} prefix {} back {back} count {count}: RocksDB's cursor \
                                 passes {cursor}, and {known} records lie beyond under the prefixes of \
                                 the grove",
                                hex(prefix)
                            );
                        }
                    } else if cursor != known {
                        came.stepped_wrong += 1;
                        if shown < 20 {
                            shown += 1;
                            println!(
                                "WRONG {column:?} prefix {} back {back} count {count}: RocksDB's cursor \
                                 passes {cursor}, and {known} records lie beyond under every prefix that \
                                 is known",
                                hex(prefix)
                            );
                        }
                    }
                }
            }
        }
        println!(
            "{column:?}: subtrees={} counts={:?} reads={} of_them_counted_from_the_records={} wrong={} | \
             rocksdb_s_cursor: ends_searched={} ends_stepped_once={} reads_held_to_it={} \
             not_as_the_known_prefixes_hold={} past_more_than_the_grove_holds={} \
             not_as_the_lower_half_answers={} | reads_that_the_named_prefixes_touch={} seconds={:.1}",
            subtrees.len(),
            options.counts,
            came.reads,
            came.counted,
            came.wrong,
            came.searched,
            came.stepped,
            came.by_the_cursor,
            came.stepped_wrong,
            came.stepped_past_more,
            came.not_as_the_cursor,
            came.touched,
            began.elapsed().as_secs_f64(),
        );
        failed |= came.wrong > 0 || came.stepped_wrong > 0;
    }
    failed
}

fn main() {
    let options = options();
    let failed = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || run(&options))
        .expect("a thread")
        .join()
        .expect("the run ends");
    if failed {
        println!("FAILED");
        std::process::exit(1);
    }
    println!("held");
}
