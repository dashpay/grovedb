//! The two modes of the walk of a source give the same grove.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use grovedb::{engine::lignin::hosted_by_element, Element};
use grovedb_merk::{
    tree::{NoopCommit, TreeNode},
    TreeFeatureType::BasicMerkNode,
};
use grovedb_path::SubtreePath;
use grovedb_storage::prefix::build_prefix;
use grovedb_version::version::GroveVersion;

use super::{
    Chunk, Found, Frame, Keyspace, MerkHeld, Node, Place, Prefix, Side, Source, Stream, Visit,
    Walk, ROOT, ROOT_KEY,
};
use crate::{migrate::grove::decode, ToolError};

/// A Merk of `items`, which are in the order of their keys, built and
/// hashed by Merk's own tree code.
fn merk(items: &[(Vec<u8>, Vec<u8>)]) -> Option<TreeNode> {
    fn build(items: &[(Vec<u8>, Vec<u8>)]) -> Option<TreeNode> {
        let (left, rest) = items.split_at(items.len() / 2);
        let ((key, value), right) = rest.split_first()?;
        let node = TreeNode::new(key.clone(), value.clone(), None, BasicMerkNode).unwrap();
        let node = node.attach(true, build(left)).expect("the left child");
        Some(node.attach(false, build(right)).expect("the right child"))
    }
    let mut root = build(items)?;
    (root.commit(&mut NoopCommit {}, &|_, _| Ok(0)).unwrap()).expect("the hashes");
    Some(root)
}

/// The records of the nodes of the tree under `node`, each by its key.
fn records(node: &TreeNode, found: &mut Vec<(Vec<u8>, Vec<u8>)>) {
    found.push((node.key().to_vec(), node.encode()));
    for left in [true, false] {
        if let Some(child) = node.child(left) {
            records(child, found);
        }
    }
}

fn prefix_of(path: &[&[u8]]) -> Prefix {
    build_prefix(SubtreePath::from(path)).value
}

fn value(element: Element) -> Vec<u8> {
    element
        .serialize(GroveVersion::latest())
        .expect("an element")
}

fn item(key: &str, byte: u8) -> (Vec<u8>, Vec<u8>) {
    (
        key.as_bytes().to_vec(),
        value(Element::new_item(vec![byte; 40])),
    )
}

/// A grove on RocksDB in `dir`, written record by record as GroveDB's
/// storage keeps them: trees three deep, a tree with no node, a tree of
/// flat records, node records that no tree links beside the nodes of a
/// Merk and in a Merk with none, and aux and meta records.
fn grove(dir: &Path) {
    let mut options = rocksdb::Options::default();
    options.create_if_missing(true);
    options.create_missing_column_families(true);
    let families = [rocksdb::DEFAULT_COLUMN_FAMILY_NAME, "aux", "roots", "meta"];
    let db = rocksdb::DB::open_cf(&options, dir, families).expect("a RocksDB database");
    let family = |name| db.cf_handle(name).expect("the family");
    let stored = |prefix: &Prefix, key: &[u8]| [prefix.as_slice(), key].concat();
    // Writes the Merk of `items` under `prefix`, and gives the key of
    // its root.
    let write = |prefix: Prefix, items: &[(Vec<u8>, Vec<u8>)]| -> Option<Vec<u8>> {
        let root = merk(items)?;
        let mut found = Vec::new();
        records(&root, &mut found);
        for (key, record) in &found {
            db.put(stored(&prefix, key), record).expect("a node");
        }
        Some(root.key().to_vec())
    };
    let tree = |root: Option<Vec<u8>>| value(Element::new_tree(root));

    let deep: Vec<_> = (0..7).map(|n| item(&format!("deep-{n}"), n)).collect();
    let deep_root = write(prefix_of(&[b"b", b"in"]), &deep);
    let b_root = write(
        prefix_of(&[b"b"]),
        &[
            (b"in".to_vec(), tree(deep_root)),
            item("item", 9),
            (b"none".to_vec(), tree(None)),
        ],
    );
    let a: Vec<_> = (0..12).map(|n| item(&format!("a-{n:02}"), n)).collect();
    let a_root = write(prefix_of(&[b"a"]), &a);
    let root = write(
        ROOT,
        &[
            (b"a".to_vec(), tree(a_root)),
            (b"b".to_vec(), tree(b_root)),
            (b"e".to_vec(), tree(None)),
            (b"m".to_vec(), value(Element::empty_mmr_tree())),
            item("x", 1),
        ],
    );
    let root = root.expect("the root Merk has nodes");
    (db.put_cf(family("roots"), stored(&ROOT, ROOT_KEY), root)).expect("the root key");

    // Records that no tree links: beside the nodes of a Merk, before the
    // first of them and behind the last, and in a Merk with no node.
    let unlinked = merk(&[item("left behind", 3)]).expect("a node").encode();
    for (prefix, key) in [
        (prefix_of(&[b"a"]), b"\x00 before".as_slice()),
        (prefix_of(&[b"a"]), b"zz behind"),
        (prefix_of(&[b"e"]), b"in a Merk with no node"),
    ] {
        db.put(stored(&prefix, key), &unlinked).expect("a record");
    }
    // The flat records of the tree at `m`, and aux and meta records.
    for n in 0..3u8 {
        (db.put(stored(&prefix_of(&[b"m"]), &[n]), [n; 20])).expect("a flat record");
    }
    for (name, prefix) in [
        ("aux", ROOT),
        ("aux", prefix_of(&[b"a"])),
        ("meta", prefix_of(&[b"b"])),
    ] {
        (db.put_cf(family(name), stored(&prefix, b"beside"), b"a record")).expect("a record");
    }
    db.flush().expect("a flush");
}

/// What one walk of a grove showed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Shown {
    /// Each subtree that was entered, found and left, in the order of
    /// the calls.
    calls: Vec<String>,
    /// The nodes of each Merk, by the prefix of the Merk and the key,
    /// without the subtrees they host.
    nodes: BTreeMap<(Prefix, Vec<u8>), Node>,
    /// The records that no tree links.
    unlinked: BTreeSet<(Prefix, Vec<u8>)>,
}

impl Shown {
    fn node(&mut self, place: &Place, mut node: Node) {
        node.hosted.clear();
        let before = self.nodes.insert((place.prefix, node.key.clone()), node);
        assert!(before.is_none(), "a node is shown once");
    }
}

/// The visitor of a walk in either mode. In the streaming mode it also
/// holds the order to what that mode says of it.
struct Shows {
    takes: bool,
    shown: Shown,
    /// The subtrees that were entered, and those of them that were left.
    entered: BTreeSet<Prefix>,
    left: BTreeSet<Prefix>,
    /// The key of the last node of each Merk that is entered.
    last: BTreeMap<Prefix, Vec<u8>>,
}

impl Visit for Shows {
    fn takes_records(&self) -> bool {
        self.takes
    }

    fn enter(&mut self, place: &Place, _: &[Frame]) -> Result<(), ToolError> {
        self.shown.calls.push(format!("enter {place:?}"));
        assert!(
            self.entered.insert(place.prefix),
            "a subtree is entered once"
        );
        Ok(())
    }

    fn found(&mut self, place: &Place, found: &Found) -> Result<(), ToolError> {
        self.shown
            .calls
            .push(format!("found {} {found:?}", place.named()));
        Ok(())
    }

    fn records(&mut self, _: &Place, _: Keyspace, _: Chunk, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }

    fn merk(&mut self, place: &Place, merk: MerkHeld) -> Result<(), ToolError> {
        for node in merk.nodes {
            self.shown.node(place, node);
        }
        for node in merk.unlinked {
            self.shown.unlinked.insert((place.prefix, node.key));
        }
        Ok(())
    }

    fn leave(&mut self, place: &Place, _: &[Frame]) -> Result<(), ToolError> {
        self.shown.calls.push(format!("leave {}", place.named()));
        self.left.insert(place.prefix);
        Ok(())
    }
}

impl Stream for Shows {
    fn node(&mut self, place: &Place, key: &[u8], record: &[u8]) -> Result<(), ToolError> {
        // In the order of the keys.
        let last = self.last.insert(place.prefix, key.to_vec());
        assert!(last.is_none_or(|last| last.as_slice() < key), "{key:?}");
        let decoded = decode(key, record).expect("a node");
        // Every subtree that the element hosts and that the walk entered
        // was left before its node is shown.
        let mut path = place.path.clone();
        path.push(key.to_vec());
        let own = build_prefix(SubtreePath::from(path.as_slice())).value;
        let hosted = hosted_by_element(decoded.value_as_slice(), own).expect("an element");
        for below in &hosted {
            assert!(
                !self.entered.contains(&below.prefix) || self.left.contains(&below.prefix),
                "the subtree under {:?} is left before its host is shown",
                below.prefix
            );
        }
        self.shown.node(place, Node::of(&decoded, Vec::new()));
        Ok(())
    }

    fn unlinked(&mut self, place: &Place, key: &[u8], _: &[u8]) -> Result<(), ToolError> {
        self.shown.unlinked.insert((place.prefix, key.to_vec()));
        Ok(())
    }
}

/// The walk that hands each Merk over whole and the walk that streams
/// enter, find and leave the same subtrees in the same order, and show
/// the same nodes and the same records that no tree links. The streaming
/// one shows the nodes of a Merk in the order of their keys, each after
/// the subtrees that its element hosts were left.
#[test]
fn both_modes_of_the_walk_show_the_same_grove() {
    let dir = tempfile::tempdir().expect("a directory");
    grove(dir.path());
    let source = Source::open(dir.path()).expect("the source opens");
    let side = Side::read(&source).expect("the aux and the meta keyspace");
    let shows = |takes| Shows {
        takes,
        shown: Shown::default(),
        entered: BTreeSet::new(),
        left: BTreeSet::new(),
        last: BTreeMap::new(),
    };
    let whole = Walk::new(&source, &side, shows(true), false).run();
    let whole = whole
        .expect("the walk that hands each Merk over whole")
        .shown;
    let streamed = Walk::new(&source, &side, shows(false), false).streamed();
    let streamed = streamed.expect("the walk that streams").shown;

    // The grove is what was written: of its seven subtrees, the root
    // Merk among them, the tree that holds no record is not entered.
    let entered = |shown: &Shown| {
        let calls = shown.calls.iter();
        calls.filter(|call| call.starts_with("enter")).count()
    };
    assert_eq!(entered(&whole), 6, "{:#?}", whole.calls);
    assert_eq!(whole.nodes.len(), 5 + 12 + 3 + 7);
    assert_eq!(whole.unlinked.len(), 3);
    assert_eq!(whole.calls, streamed.calls);
    assert_eq!(whole.nodes, streamed.nodes);
    assert_eq!(whole.unlinked, streamed.unlinked);
}

/// A visitor that counts what it is shown and keeps nothing.
struct Counts {
    takes: bool,
    nodes: u64,
    bytes: u64,
}

impl Visit for Counts {
    fn takes_records(&self) -> bool {
        self.takes
    }

    fn enter(&mut self, _: &Place, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }

    fn found(&mut self, _: &Place, _: &Found) -> Result<(), ToolError> {
        Ok(())
    }

    fn records(&mut self, _: &Place, _: Keyspace, _: Chunk, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }

    fn merk(&mut self, _: &Place, merk: MerkHeld) -> Result<(), ToolError> {
        for node in merk.nodes {
            self.nodes += 1;
            self.bytes += (node.key.len() + node.value.len()) as u64;
        }
        Ok(())
    }

    fn leave(&mut self, _: &Place, _: &[Frame]) -> Result<(), ToolError> {
        Ok(())
    }
}

impl Stream for Counts {
    fn node(&mut self, _: &Place, key: &[u8], record: &[u8]) -> Result<(), ToolError> {
        let decoded = decode(key, record).expect("a node");
        self.nodes += 1;
        self.bytes += (key.len() + decoded.value_as_slice().len()) as u64;
        Ok(())
    }

    fn unlinked(&mut self, _: &Place, _: &[u8], _: &[u8]) -> Result<(), ToolError> {
        Ok(())
    }
}

/// How the figures of the module's documentation were measured: the
/// grove in `LIGNIN_WALK_SOURCE`, a RocksDB database at rest, walked
/// three ways, three times over, with the seconds of each. The first
/// walk reads each Merk once and is handed no node; the second is handed
/// each Merk whole, for which a Merk with subtrees below it is read a
/// second time; the third streams, for which every Merk is read a second
/// time and each node is decoded again.
#[test]
#[ignore = "a measurement: LIGNIN_WALK_SOURCE names a RocksDB grove at rest"]
fn what_the_second_read_of_a_merk_costs() {
    let dir = std::env::var_os("LIGNIN_WALK_SOURCE").expect("LIGNIN_WALK_SOURCE names a grove");
    let source = Source::open(Path::new(&dir)).expect("the source opens");
    let side = Side::read(&source).expect("the aux and the meta keyspace");
    let counts = |takes| Counts {
        takes,
        nodes: 0,
        bytes: 0,
    };
    for round in 1..=3 {
        let began = std::time::Instant::now();
        (Walk::new(&source, &side, counts(false), false).run()).expect("a walk");
        let once = began.elapsed();
        let began = std::time::Instant::now();
        let whole = Walk::new(&source, &side, counts(true), false).run();
        let (whole, whole_in) = (whole.expect("a walk"), began.elapsed());
        let began = std::time::Instant::now();
        let streamed = Walk::new(&source, &side, counts(false), false).streamed();
        let (streamed, streamed_in) = (streamed.expect("a walk"), began.elapsed());
        assert_eq!((whole.nodes, whole.bytes), (streamed.nodes, streamed.bytes));
        println!(
            "round {round}: {} nodes; each Merk read once {:.2} s; handed over whole {:.2} s; \
             streamed {:.2} s",
            streamed.nodes,
            once.as_secs_f64(),
            whole_in.as_secs_f64(),
            streamed_in.as_secs_f64()
        );
    }
}
