//! The walk over the hosts of the pages of the new store
//! (`grovedb_merk::store::lignin::reader::hosts`, with the names of a
//! grove from `grovedb::engine::lignin::reader::hosts`), and the entries among the
//! namespaces as the lower half on those pages shows them
//! (`grovedb_merk::store::lignin::reader::Hosts`), held to the grove on
//! RocksDB that the pages were made from.
//!
//! The grove is fed to the bulk builder (`lignin_testkit::maker::feed`),
//! into a store in memory. What the walk then shows is held to readings
//! that are none of its own:
//!
//! 1. **The subtrees, their prefixes and their order** to the grove on
//!    RocksDB, read Merk by Merk along the links of its nodes, with the
//!    subtrees that each element hosts.
//! 2. **The generations** to what the maker's check walk reads of the
//!    hosts' records, and those above a subtree to the ones of the
//!    subtrees on its path.
//! 3. **The entries among the namespaces** to the rows of the flat tree
//!    as the maker's check walk reads them.
//!
//! The same is held for a walk in pieces, under one lower half and under
//! a new one for each piece, for a walk that begins at a Merk below the
//! base, and for one that goes on from a place whose keys the Merks no
//! longer hold. Two last tests hold what fails a walk, and that the search
//! for the hosts of a Merk goes as deep as a Merk can be and no deeper.
//!
//! The test of the corpus walks every grove of it. The walk in pieces,
//! the Merks by their prefixes and what lies beside a subtree, with
//! RocksDB's own cursor, it holds in one grove in eight, drawn from a
//! seed, and in every grove in the night's run ([`Sample`]).

// The feeder reads a grove through the `Engine` seam, which the engine
// the golden corpus is pinned to does not have (`build.rs`).
#![cfg(grovedb_engine_seam)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Debug,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::Instant,
};

use grovedb::{
    engine::lignin::reader::hosts::{prefix_at, GroveNames},
    Element, GroveDb, RocksDbEngine,
};
use grovedb_merk::{
    store::lignin::reader::{
        hosts::{Place, Root, Shown, Step, Walk, ROUND},
        walked::{by_prefix, fringe, TWICE},
        Hosts, Hung, Lower, Named, Names, Span, Spine, SpineBase, SpineMerk, Stop,
    },
    TreeType,
};
use grovedb_version::version::{GroveVersion, GROVE_VERSIONS};
use lignin_format::v2::{
    flat,
    rows::{Column, Columns, NamespaceEntry, Unhosted},
    spine::{
        Heights, HostedMerk, HostedMerks, Hosting, Link, Node, SpineBuilder, SpinePage, Value,
        DEEPEST, SHORT_FEATURE,
    },
    Generation, PageKind, Slot,
};
use lignin_store::v2::{Identity, Image, Load, NodePlace, PageNumber, Pages, Places};
use lignin_testkit::{
    golden::{plan, record::TraceSpec, run::STACK_BYTES},
    maker::feed::{Fed, ROOT},
    workload::{rng::Rng, Transactions},
};
use lignin_tree::maker::{check, mem::MemStore};

mod v2_grove;
use v2_grove::{
    by_hand, empty, fed_whole, fed_with_a_fringe, fringe_rows, grove, item, latest, longest,
    passes, path, put, source, with_rows, Asked, Grove, Subtree,
};

/// A Merk as a walk showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Came {
    path: Vec<Vec<u8>>,
    position: usize,
    under: bool,
    prefix: [u8; 32],
    above: Vec<u64>,
    generation: u64,
    tree_type: u8,
    has_node: bool,
    unlinked: bool,
    /// The Merk as the lower half names it.
    merk: String,
}

impl Came {
    fn of<M: Debug>(shown: &Shown<'_, M>) -> Self {
        Self {
            path: shown.path.to_vec(),
            position: shown.position,
            under: shown.under,
            prefix: shown.prefix,
            above: shown.above.to_vec(),
            generation: shown.hung.generation,
            tree_type: shown.hung.tree_type,
            has_node: shown.hung.has_node,
            unlinked: shown.hung.unlinked,
            merk: format!("{:?}", shown.hung.merk),
        }
    }

    fn subtree(&self) -> Subtree {
        Subtree {
            path: self.path.clone(),
            position: self.position,
            prefix: self.prefix,
            tree_type: self.tree_type,
            has_node: self.has_node,
        }
    }
}

/// What a walk below `root` shows, in pieces of `most` records: the
/// Merks, how many records it read, and in how many pieces.
fn walked<L: Hosts>(lower: &mut L, root: Root<L::Merk>, most: usize) -> (Vec<Came>, u64, usize)
where
    L::Merk: Debug,
{
    let mut walk = Walk::new(root);
    let (mut all, mut pieces) = (Vec::new(), 0);
    loop {
        pieces += 1;
        let before = walk.read();
        let ended = walk.piece(lower, &mut GroveNames, most, &mut |shown| {
            all.push(Came::of(&shown));
            Ok(())
        });
        let ended = ended.expect("a piece of the walk");
        assert!(walk.read() - before <= most.max(1) as u64);
        if ended {
            break;
        }
        assert!(walk.place().is_some());
    }
    assert_eq!(walk.place(), None);
    (all, walk.read(), pieces)
}

fn base<L: Hosts>(lower: &mut L) -> Root<L::Merk> {
    let base = Root::base(lower).expect("the entries are read");
    base.expect("a Merk that no element hosts")
}

/// What a walk from the base shows where each piece of `most` records is
/// made under a lower half of its own, from the place that the piece
/// before ended at.
fn walked_by_places(
    store: &MemStore,
    flat_root: Option<PageNumber>,
    most: usize,
) -> (Vec<Came>, u64) {
    let (mut all, mut read) = (Vec::new(), 0);
    let mut place = Some(Place::default());
    while let Some(from) = place {
        let mut lower = Spine::new(store, flat_root);
        let root = base(&mut lower);
        let mut walk =
            Walk::at(&mut lower, &mut GroveNames, root, &from).expect("the way down is read");
        let piece = walk.piece(&mut lower, &mut GroveNames, most, &mut |shown| {
            all.push(Came::of(&shown));
            Ok(())
        });
        piece.expect("a piece of the walk");
        read += walk.read();
        place = walk.place();
        assert_ne!(place.as_ref(), Some(&from), "a piece came no further");
    }
    (all, read)
}

/// What the records of the store say of the Merks that they host, as the
/// maker's check walk reads them: the generation of each, its tree type,
/// whether it has a node and whether it holds a record that no node
/// links, in the order of the generations.
fn hosted_in_the_records(store: &MemStore, fed: &Fed) -> Vec<(u64, u8, bool, bool)> {
    let mut all = Vec::new();
    let Some(root) = fed.root.root else {
        return all;
    };
    let mut walk = check::Walk::new(store);
    let walked = walk.merk(root, fed.root.own_value_pages, &mut |seen| {
        if let Hosting::Merks(merks) = seen.node.hosting {
            all.extend(merks.iter().map(|merk| {
                (
                    merk.generation.get(),
                    merk.tree_type,
                    merk.root.is_some(),
                    merk.unlinked,
                )
            }));
        }
    });
    walked.expect("the pages are walked");
    all.sort_unstable();
    all
}

/// An entry among the namespaces: its prefix, its generation, the lines
/// that hold records, whether its Merk holds a record that no node
/// links, and of a Merk that no element hosts the tree type and whether
/// it has a node.
type Entry = ([u8; 32], u64, [bool; 4], bool, Option<(u8, bool)>);

fn entry_of<M>(named: &Named<M>) -> Entry {
    let unhosted = named.unhosted.as_ref().map(|hung| {
        assert_eq!(hung.generation, named.generation);
        assert_eq!(hung.unlinked, named.unlinked);
        (hung.tree_type, hung.has_node)
    });
    (
        named.prefix,
        named.generation,
        named.lines,
        named.unlinked,
        unhosted,
    )
}

/// The entries among the namespaces as the maker's check walk reads the
/// rows of the flat tree.
fn entries_in_the_rows(store: &MemStore, flat_root: Option<PageNumber>) -> Vec<Entry> {
    let mut all = Vec::new();
    let Some(flat_root) = flat_root else {
        return all;
    };
    let mut walk = check::Walk::new(store);
    let walked = walk.flat(flat_root, &mut |key, value| {
        let Some((column, prefix, generation, own)) = flat::split_name(key) else {
            return;
        };
        if column != Column::Namespaces.code() {
            return;
        }
        assert!(own.is_empty());
        let entry = NamespaceEntry::read(value).expect("an entry");
        all.push((
            *prefix,
            generation.get(),
            Column::RECORDS.map(|column| entry.columns.has(column)),
            entry.unlinked,
            (entry.unhosted).map(|unhosted| (entry.tree_type, unhosted.root.is_some())),
        ));
    });
    walked.expect("the flat tree is walked");
    all
}

/// The entries as the lower half shows them, in pieces of `most`.
fn entries_shown<L: Hosts>(lower: &mut L, most: usize) -> (Vec<Entry>, usize) {
    let (mut all, mut pieces) = (Vec::new(), 0);
    let mut behind = None;
    loop {
        pieces += 1;
        let mut shown = 0;
        let last = lower.entries(behind.as_ref(), most, &mut |named| {
            all.push(entry_of(&named));
            shown += 1;
            Ok(true)
        });
        let last = last.expect("the entries are read");
        // Each prefix of these stores has one generation.
        assert!(shown <= most.max(1));
        match last {
            Some(prefix) => {
                assert_eq!(all.last().map(|entry| entry.0), Some(prefix));
                behind = Some(prefix);
            }
            None => return (all, pieces),
        }
    }
}

/// A grove, the pages that it was fed to, and a walk from their base
/// that was held against it.
struct Held {
    /// The grove as RocksDB has it.
    grove: Grove,
    store: MemStore,
    fed: Fed,
    /// What the walk showed.
    came: Vec<Came>,
    /// The records that it read.
    read: u64,
}

/// Feeds `db` to the pages of a store and holds a walk from their base
/// against the grove.
fn held(db: &GroveDb<RocksDbEngine>, version: &GroveVersion) -> Held {
    let (store, fed) = fed_whole(db, version);
    let grove = source(db, version);
    let (came, read) = held_to(&grove, &store, &fed);
    Held {
        grove,
        store,
        fed,
        came,
        read,
    }
}

/// Holds a walk from the base of the pages of `store` against `grove`,
/// which they were fed from, and answers what it showed with the records
/// it read.
fn held_to(grove: &Grove, store: &MemStore, fed: &Fed) -> (Vec<Came>, u64) {
    let nodes = grove.nodes;
    assert_eq!(nodes, fed.counts.nodes);
    let mut lower = Spine::new(store, fed.flat_root);
    let entries = entries_in_the_rows(store, fed.flat_root);
    assert_eq!(entries.len() as u64, fed.counts.namespaces);
    assert_eq!(entries_shown(&mut lower, usize::MAX), (entries.clone(), 1));
    let Some(root) = Root::base(&mut lower).expect("the entries are read") else {
        // A store with no row has no Merk that no element hosts.
        assert!(entries.is_empty() && nodes == 0);
        return (Vec::new(), 0);
    };
    assert!(root.path.is_empty());
    let top = root.generations.clone();
    assert_eq!(top.len(), 1);
    let (came, read, _) = walked(&mut lower, root, usize::MAX);
    // 1. The subtrees, with their prefixes, in the walk's order.
    let shown: Vec<Subtree> = came.iter().map(Came::subtree).collect();
    assert_eq!(shown, grove.subtrees);
    assert_eq!(read, nodes);
    assert!(came.iter().all(|came| !came.under));
    // 2. The generations, as the hosts' records have them, and each
    //    one's own.
    let mut generations: Vec<(u64, u8, bool, bool)> = came
        .iter()
        .map(|came| {
            (
                came.generation,
                came.tree_type,
                came.has_node,
                came.unlinked,
            )
        })
        .collect();
    generations.sort_unstable();
    assert_eq!(generations, hosted_in_the_records(store, fed));
    let own: BTreeSet<u64> = came.iter().map(|came| came.generation).collect();
    assert_eq!(own.len(), came.len());
    assert!(!own.contains(&top[0]));
    // Those above a subtree are those above the Merk that holds its
    // host, and that Merk's own. In these groves the Merk at a later
    // place holds no host.
    let by_path: BTreeMap<&[Vec<u8>], &Came> = came
        .iter()
        .filter(|came| came.position == 0)
        .map(|came| (came.path.as_slice(), came))
        .collect();
    for came in &came {
        let (_, above) = came.path.split_last().expect("a host has a key");
        let expected = match by_path.get(above) {
            None => {
                assert!(above.is_empty(), "{came:?}");
                top.clone()
            }
            Some(holder) => {
                let mut expected = holder.above.clone();
                expected.push(holder.generation);
                expected
            }
        };
        assert_eq!(came.above, expected, "{came:?}");
    }
    // 3. An entry of a subtree that the walk came to has the walk's
    //    generation, and the one of the root Merk is the walk's first.
    let by_prefix: BTreeMap<[u8; 32], u64> = came
        .iter()
        .map(|came| (came.prefix, came.generation))
        .collect();
    assert_eq!(by_prefix.len(), came.len(), "a prefix was shown twice");
    //    Every store has the entry of the namespace of the pending-drop
    //    records, which no host leads to: it has a generation that no
    //    Merk of the walk has, no row but of the roots column, no record
    //    that no node links, the engine's byte for no type of a tree,
    //    and no Merk with a node.
    let namespace = *grovedb_storage::flat::pending_prefix_drops_namespace();
    for entry in &entries {
        match by_prefix.get(&entry.0) {
            Some(generation) => assert_eq!(entry.1, *generation),
            None if entry.0 == namespace => {
                assert!(entry.1 != top[0] && !own.contains(&entry.1), "{entry:?}");
                let [data, aux, _, meta] = entry.2;
                assert!(!data && !aux && !meta && !entry.3, "{entry:?}");
                let no_type = grovedb::engine::lignin::NO_TREE_TYPE;
                assert_eq!(entry.4, Some((no_type, false)), "{entry:?}");
            }
            None => assert_eq!((entry.0, entry.1), (ROOT, top[0])),
        }
    }
    assert!(entries.iter().any(|entry| entry.0 == namespace));
    (came, read)
}

#[test]
fn a_walk_shows_every_subtree_with_its_prefix_and_the_generations_above_it() {
    let (_dir, db) = grove();
    let Held { came, read, .. } = held(&db, latest());
    // The grove has what the test is of.
    let at = |segments: &[&[u8]], position: usize| {
        let path = path(segments);
        let found = came
            .iter()
            .find(|came| came.path == path && came.position == position);
        found.unwrap_or_else(|| panic!("no subtree at {segments:?}, place {position}"))
    };
    assert_eq!(at(&[b"deep", b"mid", b"low", b"leaf"], 0).above.len(), 4);
    assert!(!at(&[b"nil"], 0).has_node);
    assert!(!at(&[b"deep", b"mid", b"low", b"none"], 0).has_node);
    assert!(!at(&[b"p", b"flat"], 0).has_node);
    assert!(at(&[&longest()], 0).has_node);
    let secondaries = [1, 2, 3].map(|position| at(&[b"p", b"idx"], position));
    assert!(secondaries.iter().all(|secondary| secondary.has_node));
    let primary = at(&[b"p", b"idx"], 0);
    for secondary in secondaries {
        assert_eq!(secondary.above, primary.above);
        assert_ne!(secondary.prefix, primary.prefix);
    }
    assert_eq!(came.len(), 22);
    // The pages: every spine page of the store, and no other page.
    let (store, fed) = fed_whole(&db, latest());
    let pages = Asked::of(&store);
    let mut lower = Spine::new(&pages, fed.flat_root);
    let root = base(&mut lower);
    pages.asked.take();
    assert_eq!(
        walked(&mut lower, root, usize::MAX),
        (came.clone(), read, 1)
    );
    let asked: BTreeSet<PageNumber> = pages.asked.take().into_iter().collect();
    let spine = (store.numbers())
        .filter(|page| store.page(*page).expect("a page")[0] == PageKind::Spine.code());
    assert_eq!(asked, spine.collect::<BTreeSet<_>>());
    // The entries: of the root Merk, with its aux record and its record
    // of a root key, of the tree of flat records, and of each secondary,
    // which has a record of a root key.
    let entries = entries_in_the_rows(&store, fed.flat_root);
    let root_entry = (entries.iter()).find(|entry| entry.0 == ROOT);
    let root_entry = root_entry.expect("the root Merk's entry");
    assert_eq!(root_entry.2, [false, true, true, false]);
    assert_eq!(
        root_entry.4,
        Some((TreeType::NormalTree.discriminant(), true))
    );
    let flat_entry = (entries.iter()).find(|entry| entry.0 == at(&[b"p", b"flat"], 0).prefix);
    let flat_entry = flat_entry.expect("the entry of the tree of flat records");
    assert!(flat_entry.2[0] && flat_entry.4.is_none());
    for most in [0, 1, 2, 3, entries.len(), entries.len() + 1] {
        let (shown, pieces) = entries_shown(&mut lower, most);
        assert_eq!(shown, entries, "in pieces of {most}");
        assert!(pieces >= entries.len() / most.max(1), "in pieces of {most}");
    }
}

#[test]
fn a_walk_in_pieces_shows_what_a_walk_in_one_shows() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let mut lower = Spine::new(&store, fed.flat_root);
    let root = base(&mut lower);
    let (whole, read, pieces) = walked(&mut lower, root.clone(), usize::MAX);
    assert_eq!((read, pieces), (fed.counts.nodes, 1));
    for most in [0, 1, 2, 3, 7, 50, 299, 300, 301] {
        let (came, in_pieces, pieces) = walked(&mut lower, root.clone(), most);
        assert_eq!(came, whole, "in pieces of {most}");
        assert_eq!(in_pieces, read, "in pieces of {most}");
        // A piece ends where it has read its count, and a piece that
        // ends the walk may have read less.
        let most = most.max(1) as u64;
        assert!(
            pieces as u64 >= read.div_ceil(most) && pieces as u64 <= read.div_ceil(most) + 1,
            "{pieces} pieces of {most}"
        );
        // Each piece under a lower half of its own, from the place of
        // the piece before.
        let (came, in_pieces) = walked_by_places(&store, fed.flat_root, most as usize);
        assert_eq!(came, whole, "from places, in pieces of {most}");
        assert_eq!(in_pieces, read, "from places, in pieces of {most}");
    }
}

#[test]
fn a_walk_begins_at_a_merk_that_its_caller_names() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let pages = Asked::of(&store);
    let mut lower = Spine::new(&pages, fed.flat_root);
    let root = base(&mut lower);
    let top = root.generations.clone();
    // The whole walk, with the Merks as the lower half names them.
    let mut whole = Vec::new();
    let mut merks = Vec::new();
    let mut walk = Walk::new(root);
    let ended = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |shown| {
        whole.push(Came::of(&shown));
        merks.push(shown.hung.merk);
        Ok(())
    });
    assert!(ended.expect("the walk"));
    let named = |segments: &[&[u8]], position: usize| {
        let path = path(segments);
        let at = whole
            .iter()
            .position(|came| came.path == path && came.position == position);
        at.expect("a subtree of the grove")
    };
    let below = |at: usize| -> Vec<Came> {
        let root = &whole[at].path;
        let below = whole
            .iter()
            .filter(|came| came.path.len() > root.len() && came.path.starts_with(root));
        below.cloned().collect()
    };
    // A Merk two trees down, with the generations above it and its own.
    let mid = named(&[b"deep", b"mid"], 0);
    let mut generations = whole[mid].above.clone();
    generations.push(whole[mid].generation);
    assert_eq!(generations.len(), 3);
    assert_eq!(generations[0], top[0]);
    let root = Root {
        merk: merks[mid],
        path: whole[mid].path.clone(),
        generations: generations.clone(),
    };
    pages.asked.take();
    let (came, read, _) = walked(&mut lower, root.clone(), usize::MAX);
    assert_eq!(came, below(mid));
    assert_eq!(came.len(), 4);
    // It reads the Merk it begins at and those below it: ten items and
    // two trees, an item in one, two trees and an item in the other, and
    // two items below that.
    assert_eq!(read, 12 + 1 + 3 + 2);
    let asked: BTreeSet<PageNumber> = pages.asked.take().into_iter().collect();
    assert!(asked.len() < store.numbers().count());
    // In pieces, and from places.
    for most in [1, 2, 5] {
        assert_eq!(walked(&mut lower, root.clone(), most).0, came);
        let mut walk = Walk::new(root.clone());
        let mut shown = Vec::new();
        loop {
            let ended = walk.piece(&mut lower, &mut GroveNames, most, &mut |merk| {
                shown.push(Came::of(&merk));
                Ok(())
            });
            if ended.expect("a piece") {
                break;
            }
            let place = walk.place().expect("a place");
            walk =
                Walk::at(&mut lower, &mut GroveNames, root.clone(), &place).expect("the way down");
        }
        assert_eq!(shown, came, "from places, in pieces of {most}");
    }
    // With its own generation alone, the walk shows those from it down.
    let alone = Root {
        generations: vec![whole[mid].generation],
        ..root.clone()
    };
    let (cut, ..) = walked(&mut lower, alone, usize::MAX);
    assert_eq!(cut.len(), came.len());
    for (cut, came) in cut.iter().zip(&came) {
        assert_eq!(cut.above, came.above[2..]);
        assert_eq!((cut.prefix, cut.generation), (came.prefix, came.generation));
    }
    // A Merk with no host in it: every record is read, and nothing is
    // shown. So for the Merk at a later place of a host.
    let sums: [&[u8]; 1] = [b"sums"];
    let idx: [&[u8]; 2] = [b"p", b"idx"];
    for (segments, position, records) in [
        (&sums[..], 0, Some(5)),
        (&idx[..], 0, Some(12)),
        (&idx[..], 2, None),
    ] {
        let at = named(segments, position);
        let root = Root {
            merk: merks[at],
            path: whole[at].path.clone(),
            generations: vec![whole[at].generation],
        };
        let (came, read, _) = walked(&mut lower, root, 4);
        assert!(came.is_empty() && read > 0, "{segments:?}");
        assert!(
            records.is_none_or(|records| records == read),
            "{segments:?}"
        );
    }
}

#[test]
fn a_walk_from_a_place_whose_keys_are_gone_goes_on_behind_them() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let mut lower = Spine::new(&store, fed.flat_root);
    let root = base(&mut lower);
    let (whole, ..) = walked(&mut lower, root.clone(), usize::MAX);
    let step = |key: &[u8], position: usize| Step {
        key: key.to_vec(),
        position,
    };
    let from = |way: Vec<Step>, behind: Option<&[u8]>| {
        let place = Place {
            way,
            behind: behind.map(<[u8]>::to_vec),
        };
        let mut lower = Spine::new(&store, fed.flat_root);
        let mut walk =
            Walk::at(&mut lower, &mut GroveNames, root.clone(), &place).expect("the way down");
        let mut came = Vec::new();
        let ended = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |shown| {
            came.push(Came::of(&shown));
            Ok(())
        });
        assert!(ended.expect("the walk"));
        came
    };
    // What the whole walk shows behind a key of a Merk: below the hosts
    // of that Merk behind the key, and behind the Merk's own host in
    // the Merks above.
    let behind = |merk: &[&[u8]], key: &[u8]| -> Vec<Came> {
        let merk = path(merk);
        let shown = whole.iter().filter(|came| {
            let within = came.path.len() > merk.len() && came.path.starts_with(&merk);
            match within {
                true => came.path[merk.len()].as_slice() > key,
                false => came.path.as_slice() > merk.as_slice(),
            }
        });
        shown.cloned().collect()
    };
    // The place of a walk that has not begun.
    assert_eq!(from(Vec::new(), None), whole);
    assert_eq!(from(Vec::new(), Some(b"deep")), behind(&[], b"deep"));
    // A key of the way that holds no record: the walk goes on behind it
    // in the Merk above, and what the place says of the Merk below is
    // of no Merk.
    let gone = from(
        vec![step(b"deep", 0), step(b"gone", 0), step(b"low", 0)],
        Some(b"zzz"),
    );
    assert_eq!(gone, behind(&[b"deep"], b"gone"));
    assert!(gone
        .iter()
        .any(|came| came.path == path(&[b"deep", b"mid"])));
    assert!(gone
        .iter()
        .all(|came| came.path != path(&[b"deep", b"count"])));
    // A key that holds an item, from which nothing hangs.
    let item = from(vec![step(b"deep", 0), step(b"d-30", 0)], Some(b"zzz"));
    assert_eq!(item, behind(&[b"deep"], b"d-30"));
    // A host with nothing at the place, or behind it.
    let past = from(vec![step(b"deep", 0), step(b"mid", 1)], Some(b"zzz"));
    assert_eq!(past, behind(&[b"deep"], b"mid"));
    let none = from(vec![step(b"nil", 0)], None);
    assert_eq!(none, behind(&[], b"nil"));
    // A later place of a host: the Merks before it were walked, and
    // those behind it wait.
    let later = from(vec![step(b"p", 0), step(b"idx", 2)], Some(b"row05"));
    assert_eq!(later, behind(&[b"p"], b"idx"));
    // The way to a Merk that is there, behind a key of it.
    let there = from(
        vec![step(b"deep", 0), step(b"mid", 0)],
        Some(b"low".as_slice()),
    );
    assert_eq!(there, behind(&[b"deep", b"mid"], b"low"));
    assert_eq!(there[0].path, path(&[b"deep", b"mid", b"other"]));
}

/// The spine page of `store` that holds the record under `host`.
fn page_of_host(store: &MemStore, host: &[u8]) -> PageNumber {
    (store.numbers())
        .filter(|page| store.page(*page).expect("a page")[0] == PageKind::Spine.code())
        .find(|page| {
            let image = store.page(*page).expect("a page");
            let page = SpinePage::from_opened(image).expect("a spine page");
            let mut nodes = page.nodes();
            nodes.any(|node| node.expect("a node").1.key == host)
        })
        .expect("the page of the host's record")
}

/// The Merks that the record under `host` hosts, by their places.
fn all_hosted_by(store: &MemStore, host: &[u8]) -> Vec<HostedMerk> {
    let image = store.page(page_of_host(store, host)).expect("a page");
    let page = SpinePage::from_opened(image).expect("a spine page");
    let mut nodes = page.nodes().map(|node| node.expect("a node").1);
    let node = nodes.find(|node| node.key == host).expect("the host");
    let Hosting::Merks(hosted) = node.hosting else {
        panic!("the node hosts no Merk");
    };
    let hosted = (0..hosted.len()).map(|at| hosted.get(at).expect("a Merk"));
    hosted.collect()
}

/// The Merk that the record under `host` hosts at the first place.
fn hosted_by(store: &MemStore, host: &[u8]) -> HostedMerk {
    all_hosted_by(store, host)[0]
}

/// Writes the spine page of `store` that holds the record under `host`
/// again, with `merks` as the Merks that the record hosts.
fn host_says(store: &mut MemStore, host: &[u8], merks: &[HostedMerk]) {
    let merks = HostedMerks::new(merks).expect("one to four Merks");
    host_hosts(store, host, Hosting::Merks(merks));
}

/// Writes the spine page of `store` that holds the record under `host`
/// again, with `hosting` as what hangs from the record.
fn host_hosts(store: &mut MemStore, host: &[u8], hosting: Hosting<'_>) {
    let page = page_of_host(store, host);
    let image: Image = *store.get(page).expect("the page").1;
    let read = SpinePage::from_opened(&image).expect("a spine page");
    let mut builder = SpineBuilder::new(page);
    for node in read.nodes() {
        let (slot, mut node) = node.expect("a node");
        if node.key == host {
            node.hosting = hosting;
        }
        builder.push(slot, &node).expect("the node has room");
    }
    store.give_up(page).expect("the page leaves the table");
    assert_eq!(store.number().expect("a number"), page);
    let place = store.place().expect("a place");
    let image = builder.finish(place).expect("a page");
    store
        .write(page, place, &image)
        .expect("the page is written");
}

fn failed_with(walked: Result<bool, Stop>, words: &str) {
    match walked {
        Err(Stop::Failed(error)) => {
            let said = error.to_string();
            assert!(said.contains(words), "{said}");
        }
        other => panic!("the walk did not fail: {other:?}"),
    }
}

/// The names of a grove fail by the element where its subtrees cannot
/// be named, and name none for what hosts nothing.
#[test]
fn an_element_whose_subtrees_have_no_names_fails_the_names_of_a_grove() {
    use grovedb_merk::store::lignin::reader::Names;
    let own = [7; 32];
    // An indexed tree that names an axis which is none.
    let no_axis =
        Element::ProvableCountProvableSumIndexedTree(None, 0, 0, vec![(0xff, None)], None);
    let value = no_axis.serialize(latest());
    let value = value.expect("the bytes of an element");
    match Names::hosted(&mut GroveNames, &value, own) {
        Err(Stop::Failed(error)) => {
            let said = error.to_string();
            assert!(said.contains("the subtrees of an element"), "{said}");
            assert!(said.contains("invalid axis tag"), "{said}");
        }
        other => panic!("the subtrees of an axis that is none were named: {other:?}"),
    }
    // Bytes of no element and an element that is no tree host nothing,
    // and a tree hosts the subtree of its own path.
    let nothing = Names::hosted(&mut GroveNames, &[0xff; 3], own);
    assert!(nothing.expect("no subtree").is_empty());
    let value = item(1).serialize(latest());
    let value = value.expect("the bytes of an element");
    let nothing = Names::hosted(&mut GroveNames, &value, own);
    assert!(nothing.expect("no subtree").is_empty());
    let value = Element::empty_tree().serialize(latest());
    let value = value.expect("the bytes of an element");
    let one = Names::hosted(&mut GroveNames, &value, own);
    assert_eq!(one.expect("a subtree"), [own]);
}

#[test]
fn hosts_that_lead_in_a_round_and_a_record_of_more_merks_than_its_element_fail_the_walk() {
    let (_dir, db) = empty();
    put(&db, &[], b"round", Element::empty_tree());
    put(&db, &path(&[b"round"]), b"again", Element::empty_tree());
    put(&db, &path(&[b"round", b"again"]), b"in", item(1));
    put(&db, &[], b"two", Element::empty_tree());
    put(&db, &path(&[b"two"]), b"in", item(2));
    let whole = |store: &MemStore, fed: &Fed| {
        let mut lower = Spine::new(store, fed.flat_root);
        let root = base(&mut lower);
        let mut walk = Walk::new(root);
        let mut shown = 0_usize;
        let walked = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |_| {
            shown += 1;
            Ok(())
        });
        (walked, shown)
    };
    let (store, fed) = fed_whole(&db, latest());
    let (walked, shown) = whole(&store, &fed);
    assert!(walked.expect("the walk"));
    assert_eq!(shown, 3);
    // The record under `again`, two trees down, says that it hosts the
    // root Merk: the hosts lead in a round of two. The walk comes to the
    // Merk under `round` a second time, and ends there.
    let (mut round, fed) = fed_whole(&db, latest());
    let again = hosted_by(&round, b"again");
    let above = HostedMerk {
        root: fed.root.root,
        ..again
    };
    host_says(&mut round, b"again", &[above]);
    let (walked, shown) = whole(&round, &fed);
    failed_with(walked, ROUND);
    assert_eq!(shown, 3);
    // A walk that begins below the base is on the way that its caller
    // names. The record under `again` hosts its Merk under a generation
    // that no Merk of the store has, so the walk from the base ends
    // well, and so does one from the Merk under `round` that is given
    // with that Merk's own generation alone.
    let (mut far, fed) = fed_whole(&db, latest());
    let again = hosted_by(&far, b"again");
    let named_above = Generation::new(1 << 30).expect("a generation");
    let renamed = HostedMerk {
        generation: named_above,
        ..again
    };
    host_says(&mut far, b"again", &[renamed]);
    let mut lower = Spine::new(&far, fed.flat_root);
    let root = base(&mut lower);
    let mut merks = Vec::new();
    let mut walk = Walk::new(root);
    let ended = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |shown| {
        merks.push((shown.path.to_vec(), shown.hung.merk, shown.hung.generation));
        Ok(())
    });
    assert!(ended.expect("the walk"));
    assert_eq!(merks.len(), 3);
    // A walk says of itself where it is and how much it read.
    let said = format!("{walk:?}");
    assert!(
        said.starts_with("Walk { path: [], read: ") && said.ends_with(", .. }"),
        "{said}"
    );
    let under_round = merks.iter().find(|(at, ..)| *at == path(&[b"round"]));
    let (_, merk, own) = under_round.expect("the Merk under `round`").clone();
    let from_round = |generations: Vec<u64>| {
        let mut lower = Spine::new(&far, fed.flat_root);
        let root = Root {
            merk,
            path: path(&[b"round"]),
            generations,
        };
        let mut walk = Walk::new(root);
        let mut shown = 0_usize;
        let walked = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |_| {
            shown += 1;
            Ok(())
        });
        (walked, shown)
    };
    let (walked, shown) = from_round(vec![own]);
    assert!(walked.expect("the walk"));
    assert_eq!(shown, 1);
    // Given with that generation above it, the same walk comes to a
    // generation of its way a second time, in a Merk that it never
    // entered.
    let (walked, shown) = from_round(vec![named_above.get(), own]);
    failed_with(walked, ROUND);
    assert_eq!(shown, 1);
    // And a root that is given with one generation twice is on a round
    // before its first step, whole and from a place.
    let (walked, shown) = from_round(vec![own, own]);
    failed_with(walked, ROUND);
    assert_eq!(shown, 0);
    let twice = Root {
        merk,
        path: path(&[b"round"]),
        generations: vec![own, own],
    };
    let mut lower = Spine::new(&far, fed.flat_root);
    match Walk::at(&mut lower, &mut GroveNames, twice, &Place::default()) {
        Err(Stop::Failed(error)) => assert!(error.to_string().contains(ROUND), "{error}"),
        other => panic!("a walk on a round was begun: {other:?}"),
    }
    // The record of a tree with one subtree says that it hosts two
    // Merks.
    let (mut more, fed) = fed_whole(&db, latest());
    let two = hosted_by(&more, b"two");
    host_says(&mut more, b"two", &[two, two]);
    let (walked, shown) = whole(&more, &fed);
    failed_with(
        walked,
        "a record hosts more Merks than its element has subtrees",
    );
    assert_eq!(shown, 2);
    // A host of four Merks says that its second is under the generation
    // of the Merk that the host's own record is in. The walk shows the
    // four where it finds the host, goes through the first, and comes to
    // a generation of its way where it leaves the first for the second.
    let (_dir, db) = grove();
    let (mut later, fed) = fed_whole(&db, latest());
    let mut lower = Spine::new(&later, fed.flat_root);
    let root = base(&mut lower);
    let (came, ..) = crate::walked(&mut lower, root, usize::MAX);
    let idx = path(&[b"p", b"idx"]);
    let last = came.iter().rposition(|came| came.path == idx);
    let last = last.expect("the Merks of the host");
    assert_eq!(came[last].position, 3);
    // No Merk hangs below the four.
    let mut below = came.iter().filter(|came| came.path.len() > 2);
    assert!(!below.any(|came| came.path.starts_with(&idx)));
    let mut merks = all_hosted_by(&later, b"idx");
    assert_eq!(merks.len(), 4);
    merks[1].generation = hosted_by(&later, b"p").generation;
    host_says(&mut later, b"idx", &merks);
    let (walked, shown) = whole(&later, &fed);
    failed_with(walked, ROUND);
    assert_eq!(shown, last + 1);
}

/// The nodes of `merk` as a walk of its keys shows them: each key with
/// its value.
fn rows_of<L: Lower>(lower: &mut L, merk: &L::Merk, path: &[Vec<u8>]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut keys = lower.keys(Some(merk), path).expect("a walk of the keys");
    let whole = Span {
        from: None,
        to: None,
        ascending: true,
    };
    let mut rows = Vec::new();
    let ended = lower.values(&mut keys, whole, &mut |row| {
        let value = row.value.expect("a row within the span");
        rows.push((row.key.to_vec(), value.to_vec()));
        Ok(true)
    });
    assert!(ended.expect("the rows are read"));
    rows
}

/// The spine pages among `pages` of `store`.
fn spine_among(
    store: &MemStore,
    pages: impl IntoIterator<Item = PageNumber>,
) -> BTreeSet<PageNumber> {
    let pages = pages.into_iter();
    pages
        .filter(|page| store.page(*page).expect("a page")[0] == PageKind::Spine.code())
        .collect()
}

/// The names of a grove, but that every Merk of an element is given the
/// prefix of the element's own path.
struct OneName;

impl Names for OneName {
    fn hosted(&mut self, value: &[u8], own: [u8; 32]) -> Result<Vec<[u8; 32]>, Stop> {
        let named = GroveNames.hosted(value, own)?;
        Ok(vec![own; named.len()])
    }
}

#[test]
fn the_merks_of_a_state_are_found_by_their_prefixes() {
    let (_dir, db) = grove();
    let (store, fed) = fed_whole(&db, latest());
    let read = source(&db, latest());
    let pages = Asked::of(&store);
    let every_spine_page = spine_among(&store, store.numbers());
    let said = |hung: Option<&Hung<SpineMerk>>| format!("{hung:?}");

    let mut lower = Spine::new(&pages, fed.flat_root);
    let merks = by_prefix(&mut lower, &mut GroveNames).expect("the Merks of the state");
    // Every subtree that an element leads to, the root Merk and the
    // namespace of the pending-drop records, which every store has and
    // whose entry names a Merk with no node that no element hosts: each
    // once, in the order of their prefixes.
    let namespace = *grovedb_storage::flat::pending_prefix_drops_namespace();
    let mut prefixes: Vec<[u8; 32]> = (read.subtrees.iter())
        .map(|subtree| subtree.prefix)
        .collect();
    prefixes.extend([ROOT, namespace]);
    prefixes.sort_unstable();
    let held: Vec<[u8; 32]> = merks.iter().map(|(prefix, _)| *prefix).collect();
    assert_eq!(held, prefixes);
    assert_eq!((merks.len(), merks.is_empty()), (24, false));
    let each = std::mem::size_of::<([u8; 32], Hung<SpineMerk>)>();
    assert_eq!(merks.bytes(), 24 * each);
    assert!(merks.get(&namespace).is_some_and(|hung| !hung.has_node));
    // Each is the Merk that RocksDB has under the prefix, node by node.
    for subtree in &read.subtrees {
        let hung = merks.get(&subtree.prefix);
        let hung = hung.unwrap_or_else(|| panic!("no Merk for {subtree:?}"));
        assert_eq!(
            (hung.tree_type, hung.has_node),
            (subtree.tree_type, subtree.has_node),
            "{subtree:?}"
        );
        let nodes = read.merks.get(&subtree.prefix).cloned();
        let nodes = nodes.unwrap_or_default();
        assert_eq!(nodes.is_empty(), !subtree.has_node, "{subtree:?}");
        assert_eq!(
            rows_of(&mut lower, &hung.merk, &subtree.path),
            nodes,
            "{subtree:?}"
        );
    }
    let root = merks.get(&ROOT).expect("the root Merk");
    assert_eq!(rows_of(&mut lower, &root.merk, &[]), read.merks[&ROOT]);
    assert!(read.merks[&ROOT].len() > 40);
    // No Merk under a prefix beside one, nor under that of a path which
    // the grove has no subtree at.
    let nowhere = prefix_at(&[b"nowhere"]);
    assert!(merks.get(&nowhere).is_none());
    for prefix in &prefixes {
        let mut beside = *prefix;
        beside[31] ^= 1;
        assert!(merks.get(&beside).is_none());
    }

    // The open by prefix, under lower halves that share what is kept of
    // the state. The root Merk is named by the entry of its namespace:
    // no page of a Merk is asked for it.
    let base = SpineBase::with_a_fringe_of(1);
    let mut first = Spine::on(&pages, fed.flat_root, &base);
    pages.asked.take();
    let found = first.by_prefix(&ROOT, &mut GroveNames).expect("a read");
    assert_eq!(said(found.as_ref()), said(Some(root)));
    assert!(spine_among(&store, pages.asked.take()).is_empty());
    // A Merk that an element hosts: the first such question walks every
    // host of the state.
    let leaf = prefix_at(&path(&[b"deep", b"mid", b"low", b"leaf"]));
    assert!(merks.get(&leaf).is_some_and(|hung| hung.has_node));
    let found = first.by_prefix(&leaf, &mut GroveNames).expect("a read");
    assert_eq!(said(found.as_ref()), said(merks.get(&leaf)));
    assert_eq!(spine_among(&store, pages.asked.take()), every_spine_page);
    // What it made is kept with the state: another lower half on it
    // answers every prefix, and asks for no page of a Merk.
    let mut second = Spine::on(&pages, fed.flat_root, &base);
    for (prefix, hung) in merks.iter() {
        let found = second.by_prefix(prefix, &mut GroveNames).expect("a read");
        assert_eq!(said(found.as_ref()), said(Some(hung)));
        let mut beside = *prefix;
        beside[31] ^= 1;
        let found = second.by_prefix(&beside, &mut GroveNames).expect("a read");
        assert!(found.is_none());
    }
    assert!(spine_among(&store, pages.asked.take()).is_empty());
    // A lower half that shares nothing walks for the one question, each
    // time, and answers the same.
    let mut alone = Spine::new(&pages, fed.flat_root);
    for asked in [leaf, nowhere, leaf] {
        let found = alone.by_prefix(&asked, &mut GroveNames).expect("a read");
        assert_eq!(said(found.as_ref()), said(merks.get(&asked)));
        assert_eq!(spine_among(&store, pages.asked.take()), every_spine_page);
    }

    // The Merks by their prefixes say of themselves how many they are.
    assert_eq!(format!("{merks:?}"), "ByPrefix { merks: 24 }");
    // A store of no page has no Merk under any prefix.
    let no_page = MemStore::new();
    let of_no_page = by_prefix(&mut Spine::new(&no_page, None), &mut GroveNames);
    assert!(of_no_page.expect("the Merks of no state").is_empty());
    // The entries of more namespaces than one pass over the entries
    // reads, none of which names a Merk, are read in passes and leave
    // the Merks as they are.
    let (others, mut rows) = v2_grove::namespaces_of_an_aux_record(5_000);
    // A drop record lies behind the entries in the order of the rows: a
    // row with a name, of another column, before which the entries end.
    let dropped = Generation::new(1 << 30).expect("a generation");
    let drop_record = flat::name_head(Column::Drops.code(), &[0x11; 32], dropped);
    rows.push((drop_record.to_vec(), Vec::new()));
    let mut more = store.clone();
    let more_root = with_rows(&mut more, fed.flat_root, rows);
    let mut lower_of_more = Spine::new(&more, more_root);
    let (entries, passes) = entries_shown(&mut lower_of_more, 4_096);
    assert_eq!(entries, entries_in_the_rows(&more, more_root));
    assert!(passes > 1, "{passes}");
    // The namespace of the pending-drop records has its entry behind
    // more of them than one pass reads: a making that read one pass of
    // the entries would not hold its Merk.
    let at = entries.iter().position(|entry| entry.0 == namespace);
    assert!(at.is_some_and(|at| at > 4_096), "{at:?}");
    let of_more = by_prefix(&mut lower_of_more, &mut GroveNames);
    let of_more = of_more.expect("the Merks of the state");
    let each = |(prefix, hung): (&[u8; 32], &Hung<SpineMerk>)| format!("{prefix:?} {hung:?}");
    assert_eq!(
        of_more.iter().map(each).collect::<Vec<_>>(),
        merks.iter().map(each).collect::<Vec<_>>()
    );
    assert!(others.iter().all(|prefix| of_more.get(prefix).is_none()));

    // Names that give two Merks one prefix fail the making by name: the
    // grove has an element that hosts four.
    match by_prefix(&mut lower, &mut OneName) {
        Err(Stop::Failed(error)) => {
            let said = error.to_string();
            assert!(said.contains(TWICE), "{said}");
        }
        other => panic!("two Merks under one prefix were taken: {other:?}"),
    }
}

#[test]
fn a_subtree_under_an_element_that_is_no_tree_is_walked_and_found_by_its_entry() {
    let (_dir, db) = empty();
    put(&db, &[], b"item", item(1));
    put(&db, &[], b"tree", Element::empty_tree());
    put(&db, &path(&[b"tree"]), b"in", item(2));
    put(&db, &path(&[b"tree"]), b"low", Element::empty_tree());
    put(&db, &path(&[b"tree", b"low"]), b"x", item(3));
    let (mut store, fed) = fed_whole(&db, latest());
    // The record under `item` says that a subtree is under it, and the
    // namespace of its path gets an entry, under a generation of its own,
    // that names a Merk which no element hosts: the nodes of the Merk of
    // `tree`.
    let tree = hosted_by(&store, b"tree");
    let low = hosted_by(&store, b"low");
    let own = Generation::new(1 << 30).expect("a generation");
    let under = prefix_at(&[b"item"]);
    host_hosts(&mut store, b"item", Hosting::Under);
    let entry = NamespaceEntry {
        tree_type: tree.tree_type,
        columns: Columns::NONE,
        unlinked: false,
        unhosted: Some(Unhosted {
            root: tree.root,
            own_value_pages: tree.own_value_pages,
        }),
    };
    let mut value = Vec::new();
    entry.write(&mut value).expect("an entry");
    let key = flat::name_head(Column::Namespaces.code(), &under, own).to_vec();
    let flat_root = with_rows(&mut store, fed.flat_root, vec![(key, value)]);

    // The walk shows the subtree with the prefix of its host's path and
    // with what the entry says, and goes down into it as into any other.
    let pages = Asked::of(&store);
    let mut lower = Spine::new(&pages, flat_root);
    let root = base(&mut lower);
    let top = root.generations.clone();
    let (came, ..) = walked(&mut lower, root, usize::MAX);
    let shown = |came: &Came| {
        (
            came.path.clone(),
            came.under,
            came.prefix,
            came.above.clone(),
            came.generation,
            came.has_node,
        )
    };
    let below = [top.clone(), vec![own.get()]].concat();
    assert_eq!(
        came.iter().map(shown).collect::<Vec<_>>(),
        [
            (path(&[b"item"]), true, under, top.clone(), own.get(), true),
            (
                path(&[b"item", b"low"]),
                false,
                prefix_at(&[&b"item"[..], b"low"]),
                below,
                low.generation.get(),
                true
            ),
            (
                path(&[b"tree"]),
                false,
                prefix_at(&[b"tree"]),
                top.clone(),
                tree.generation.get(),
                true
            ),
            (
                path(&[b"tree", b"low"]),
                false,
                prefix_at(&[&b"tree"[..], b"low"]),
                [top, vec![tree.generation.get()]].concat(),
                low.generation.get(),
                true
            ),
        ]
    );
    // Among the Merks by their prefixes it is held once, as its entry
    // names it, beside the root Merk, the three that hosts name and the
    // namespace of the pending-drop records.
    let merks = by_prefix(&mut lower, &mut GroveNames).expect("the Merks of the state");
    assert_eq!(merks.len(), 6);
    let held = merks.get(&under).expect("the Merk under the item");
    assert_eq!((held.generation, held.has_node), (own.get(), true));
    let nodes = rows_of(&mut lower, &held.merk, &path(&[b"item"]));
    let keys: Vec<&[u8]> = nodes.iter().map(|(key, _)| &key[..]).collect();
    assert_eq!(keys, [&b"in"[..], b"low"]);
    // What lies beside the root Merk counts those two nodes once, by the
    // entry, and not once more where the walk shows the Merk: with them
    // the node below it, the two of `tree` and the one of its subtree.
    let beside = lower.beyond(Column::Data, &ROOT, false, usize::MAX, &mut GroveNames);
    assert_eq!(beside.expect("a count"), 6);
    // And the open by prefix finds it by that entry, with no walk: a
    // lower half that has read nothing asks for no page of a Merk.
    let mut fresh = Spine::new(&pages, flat_root);
    pages.asked.take();
    let found = fresh.by_prefix(&under, &mut GroveNames).expect("a read");
    assert_eq!(format!("{found:?}"), format!("{:?}", Some(held)));
    assert!(spine_among(&store, pages.asked.take()).is_empty());
}

/// Writes a Merk that is one way down into `store`, and answers the place
/// of its root: each of its `nodes` nodes hangs from the one before on
/// the right, the keys ascending, and with `round` the last names the
/// first as its child on the right. The last hosts `hosted`, where one is
/// given. The records lie 32 to a page.
fn one_way_down(
    store: &mut MemStore,
    nodes: usize,
    round: bool,
    hosted: Option<HostedMerk>,
) -> NodePlace {
    const A_PAGE: usize = 32;
    let numbers: Vec<PageNumber> = (0..nodes.div_ceil(A_PAGE))
        .map(|_| store.number().expect("a number"))
        .collect();
    let place_of = |at: usize| {
        let slot = Slot::new(at % A_PAGE).expect("a slot");
        NodePlace::new(numbers[at / A_PAGE], slot)
    };
    let keys: Vec<Vec<u8>> = (0..nodes)
        .map(|at| format!("key-{at:05}").into_bytes())
        .collect();
    let value = item(1).serialize(latest()).expect("an item has its bytes");
    let hash = [7; 32];
    let hosted = hosted.map(|merk| [merk]);
    for (page, number) in numbers.iter().enumerate() {
        let mut builder = SpineBuilder::new(*number);
        for at in (page * A_PAGE..nodes).take(A_PAGE) {
            let below = match (at + 1 == nodes, round) {
                (false, _) => Some(at + 1),
                (true, true) => Some(0),
                (true, false) => None,
            };
            // A link states what hangs under its child, and 255 where
            // more hangs there.
            let under = u8::try_from(nodes.saturating_sub(at + 2)).unwrap_or(u8::MAX);
            let right = below.map(|below| Link {
                child: place_of(below),
                heights: Heights {
                    left: 0,
                    right: under,
                },
                key_len: keys[below].len() as u8,
                hash: &hash,
                aggregate: SHORT_FEATURE,
            });
            let hosting = match (&hosted, at + 1 == nodes) {
                (Some(merks), true) => Hosting::Merks(HostedMerks::new(merks).expect("one Merk")),
                _ => Hosting::Nothing,
            };
            let node = Node {
                identity: Identity::new((1 << 32) + at as u64).expect("an identity"),
                key: &keys[at],
                left: None,
                right,
                feature: SHORT_FEATURE,
                value_hash: None,
                hosting,
                value: Value::Inline(&value),
            };
            let slot = Slot::new(at % A_PAGE).expect("a slot");
            builder.push(slot, &node).expect("the record has room");
        }
        let place = store.place().expect("a place");
        let image = builder.finish(place).expect("a page");
        store
            .write(*number, place, &image)
            .expect("the page is written");
    }
    place_of(0)
}

/// The search for the hosts of a Merk goes as deep as a Merk can be
/// (`lignin_format::v2::spine::DEEPEST`) and no deeper, and keeps its way
/// off the stack. A Merk that is one way down, its last record the 257th
/// on the way, is searched whole and in pieces, on a thread with a
/// quarter of the stack of an ordinary thread, and a host at its end is
/// found. One of a record more fails the walk, and so does one whose
/// last record names the first as its child, whether the round lies in
/// one page or goes through several, in one piece and in pieces.
#[test]
fn the_search_for_hosts_goes_as_deep_as_a_merk_is_and_keeps_its_way_off_the_stack() {
    let (_dir, db) = empty();
    put(&db, &[], b"deep", Element::empty_tree());
    put(&db, &path(&[b"deep"]), b"one", item(1));
    let (fed_to, fed) = fed_whole(&db, latest());
    let flat_root = fed.flat_root;
    // The Merk of the one item.
    let small = hosted_by(&fed_to, b"deep");
    // A store whose element `deep` hosts a Merk that is one way down. The
    // Merk that the last record of the way hosts has a generation of its
    // own, as every Merk of a store has.
    let at_the_end = HostedMerk {
        generation: Generation::new(small.generation.get() + (1 << 30)).expect("a generation"),
        ..small
    };
    let with = |nodes: usize, round: bool, hosts: bool| {
        let mut store = fed_to.clone();
        let root = one_way_down(&mut store, nodes, round, hosts.then_some(at_the_end));
        let down = HostedMerk {
            root: Some(root),
            own_value_pages: false,
            ..small
        };
        host_says(&mut store, b"deep", &[down]);
        store
    };
    // What a walk from the base shows and reads, in pieces of `most`.
    let walked = |store: &MemStore, most: usize| -> Result<(usize, u64), String> {
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(512 << 10);
            let walk = || {
                let mut lower = Spine::new(store, flat_root);
                let root = base(&mut lower);
                let mut walk = Walk::new(root);
                let mut shown = 0;
                loop {
                    let piece = walk.piece(&mut lower, &mut GroveNames, most, &mut |_| {
                        shown += 1;
                        Ok(())
                    });
                    match piece {
                        Ok(true) => return Ok((shown, walk.read())),
                        Ok(false) => {}
                        Err(stop) => return Err(stop.to_string()),
                    }
                }
            };
            let thread = thread.spawn_scoped(scope, walk).expect("a thread");
            thread.join().expect("the walk overflowed no stack")
        })
    };
    let too_deep = |walked: Result<(usize, u64), String>| {
        let said = walked.expect_err("a walk that leads too deep");
        assert!(
            said.ends_with("the links of a Merk lead deeper than a Merk is"),
            "{said}"
        );
    };
    // The host in the root Merk, and the records down the way.
    let records = 1 + DEEPEST as u64;
    let store = with(DEEPEST, false, false);
    for most in [usize::MAX, 1, 7, 100] {
        assert_eq!(walked(&store, most), Ok((1, records)), "pieces of {most}");
    }
    // The last record of the way hosts the Merk of the one item.
    let store = with(DEEPEST, false, true);
    for most in [usize::MAX, 1, 100] {
        assert_eq!(
            walked(&store, most),
            Ok((2, records + 1)),
            "pieces of {most}"
        );
    }
    too_deep(walked(&with(DEEPEST + 1, false, false), usize::MAX));
    too_deep(walked(&with(DEEPEST + 1, false, true), 100));
    // A round of two nodes lies in one page, one of forty in two, and
    // one of 257 in nine.
    for nodes in [2, 40, DEEPEST] {
        let store = with(nodes, true, false);
        too_deep(walked(&store, usize::MAX));
        too_deep(walked(&store, 3));
    }
}

/// Writes a chain of `hosts` Merks into `store`, each of one record that
/// hosts the next, and answers the place of the first one's root. The
/// last record hosts `at_the_end`, where one is given, and nothing
/// otherwise. Each Merk has a generation of its own, from `like`'s on.
fn chain_of_hosts(
    store: &mut MemStore,
    hosts: usize,
    like: HostedMerk,
    at_the_end: Option<HostedMerk>,
) -> NodePlace {
    const A_PAGE: usize = 32;
    let numbers: Vec<PageNumber> = (0..hosts.div_ceil(A_PAGE))
        .map(|_| store.number().expect("a number"))
        .collect();
    let place_of = |at: usize| {
        let slot = Slot::new(at % A_PAGE).expect("a slot");
        NodePlace::new(numbers[at / A_PAGE], slot)
    };
    let value = Element::empty_tree()
        .serialize(latest())
        .expect("a tree has its bytes");
    for (page, number) in numbers.iter().enumerate() {
        let mut builder = SpineBuilder::new(*number);
        for at in (page * A_PAGE..hosts).take(A_PAGE) {
            let below = match at + 1 == hosts {
                true => at_the_end,
                false => Some(HostedMerk {
                    root: Some(place_of(at + 1)),
                    generation: Generation::new(like.generation.get() + 1 + at as u64)
                        .expect("a generation"),
                    ..like
                }),
            };
            let merks = below.map(|below| [below]);
            let node = Node {
                identity: Identity::new((3 << 32) + at as u64).expect("an identity"),
                key: b"k",
                left: None,
                right: None,
                feature: SHORT_FEATURE,
                value_hash: None,
                hosting: match &merks {
                    Some(merks) => Hosting::Merks(HostedMerks::new(merks).expect("one Merk")),
                    None => Hosting::Nothing,
                },
                value: Value::Inline(&value),
            };
            let slot = Slot::new(at % A_PAGE).expect("a slot");
            builder.push(slot, &node).expect("the record has room");
        }
        let place = store.place().expect("a place");
        let image = builder.finish(place).expect("a page");
        store
            .write(*number, place, &image)
            .expect("the page is written");
    }
    place_of(0)
}

/// The walk has no bound of depth: a grove of five thousand trees below
/// one another is walked, whole and in pieces, to its last tree. Where
/// the last of them hosts the first again, the hosts lead in a round,
/// and the walk fails by name when it comes to a generation that is on
/// its way already.
#[test]
fn a_grove_of_any_depth_is_walked_and_hosts_that_lead_in_a_round_fail_by_their_generation() {
    const HOSTS: usize = 5_000;
    let (_dir, db) = empty();
    put(&db, &[], b"deep", Element::empty_tree());
    put(&db, &path(&[b"deep"]), b"one", item(1));
    let (fed_to, fed) = fed_whole(&db, latest());
    let small = hosted_by(&fed_to, b"deep");
    // The Merk under `deep` is the first of the chain.
    let with = |at_the_end: Option<HostedMerk>| {
        let mut store = fed_to.clone();
        let first = chain_of_hosts(&mut store, HOSTS, small, at_the_end);
        let down = HostedMerk {
            root: Some(first),
            own_value_pages: false,
            ..small
        };
        host_says(&mut store, b"deep", &[down]);
        (store, first)
    };
    let (store, _) = with(None);
    for most in [usize::MAX, 1_000] {
        let mut lower = Spine::new(&store, fed.flat_root);
        let root = base(&mut lower);
        let (came, read, _) = walked(&mut lower, root, most);
        // The Merk under `deep`, and one under each record of the chain
        // but the last; a record in the root Merk and one in each Merk
        // of the chain.
        assert_eq!((came.len(), read), (HOSTS, 1 + HOSTS as u64));
        let deepest = came.last().expect("a Merk");
        assert_eq!((deepest.path.len(), deepest.above.len()), (HOSTS, HOSTS));
        let own: BTreeSet<u64> = came.iter().map(|came| came.generation).collect();
        assert_eq!(own.len(), HOSTS);
    }
    // The last record of the chain hosts the chain's first Merk again.
    let (_, first) = with(None);
    let again = HostedMerk {
        root: Some(first),
        own_value_pages: false,
        ..small
    };
    let (round, _) = with(Some(again));
    let mut lower = Spine::new(&round, fed.flat_root);
    let root = base(&mut lower);
    let mut walk = Walk::new(root);
    let mut shown = 0_usize;
    let walked = walk.piece(&mut lower, &mut GroveNames, usize::MAX, &mut |_| {
        shown += 1;
        Ok(())
    });
    failed_with(walked, ROUND);
    // Every Merk of the chain was shown, and the first a second time.
    assert_eq!(shown, HOSTS + 1);
}

/// One trace of the corpus: its grove version, its name and what gives
/// its operations.
struct Trace {
    version: &'static GroveVersion,
    name: String,
    spec: TraceSpec,
}

fn corpus() -> Vec<Trace> {
    let planned = GROVE_VERSIONS.iter().flat_map(plan::standard);
    let traces = planned.map(|planned| Trace {
        version: planned.spec.grove_version,
        name: planned.spec.name.clone(),
        spec: planned.spec,
    });
    traces.collect()
}

/// How much of the corpus a run of its test holds.
///
/// Every grove is fed to the pages of a store, and a walk from their
/// base is held against it. The rest is held of the groves that are held
/// whole: the walk in pieces from places, the Merks by their prefixes,
/// and what lies beside each subtree, with RocksDB's own cursor stepped
/// off some. A run that is told nothing holds one grove in [`GROVES`]
/// whole, drawn from the seed 1, so that the tests of a pull request stay
/// short. `LIGNIN_HOSTS_GROVES=all` holds every grove whole, which is
/// the night's run (`lignin-ci.sh hosts`, `docs/lignindb/ci.md`), and
/// `LIGNIN_HOSTS_GROVES=N` one in `N`; `LIGNIN_HOSTS_SEED` is the seed
/// of the draws.
#[derive(Debug, Clone, Copy)]
struct Sample {
    seed: u64,
    /// One grove in so many is held whole.
    one_in: u64,
}

/// One grove in so many is held whole where nobody says.
const GROVES: u64 = 8;

/// The subtrees of a grove that are asked what the rows of a short
/// fringe do not answer, and that RocksDB's cursor is stepped off: the
/// root Merk, the first two subtrees, and so many more that are drawn
/// from the seed. Where every grove is held whole, one in so many of
/// all of them is.
const FAR: u64 = 8;

impl Sample {
    fn asked() -> Self {
        let number = |name: &str, unsaid: u64| match std::env::var(name) {
            Err(_) => unsaid,
            Ok(said) => said
                .parse()
                .unwrap_or_else(|_| panic!("{name}={said} is no number")),
        };
        let one_in = match std::env::var("LIGNIN_HOSTS_GROVES") {
            Ok(all) if all == "all" => 1,
            _ => number("LIGNIN_HOSTS_GROVES", GROVES),
        };
        assert!(one_in > 0, "LIGNIN_HOSTS_GROVES=0 holds no grove");
        Self {
            seed: number("LIGNIN_HOSTS_SEED", 1),
            one_in,
        }
    }

    /// Whether the grove at `grove` of the corpus is held whole.
    fn whole(&self, grove: usize) -> bool {
        Rng::derive(self.seed, u64::MAX, grove as u64).below(self.one_in) == 0
    }

    /// Which of the `subtrees` subtrees of the grove at `grove`, the
    /// root Merk counted as the first, are asked what the rows do not
    /// answer ([`FAR`]).
    fn far(&self, grove: usize, subtrees: usize) -> BTreeSet<usize> {
        let mut far: BTreeSet<usize> = (0..subtrees.min(3)).collect();
        let drawn = |at: u64, of: u64| Rng::derive(self.seed, grove as u64, at).below(of);
        match self.one_in {
            1 => far.extend((3..subtrees).filter(|at| drawn(*at as u64, FAR) == 0)),
            _ if subtrees > 3 => {
                far.extend((0..FAR).map(|draw| drawn(draw, subtrees as u64) as usize));
            }
            _ => {}
        }
        far
    }
}

/// The milliseconds that the threads of a run spent, by what they did.
#[derive(Debug, Default, Clone, Copy)]
struct Spent {
    /// The groves made on RocksDB, each from the operations of its
    /// trace.
    made: u64,
    /// Each fed, read on RocksDB and held against a walk.
    held: u64,
    /// Of the groves held whole: the walk in pieces from places.
    in_pieces: u64,
    by_prefix: u64,
    /// The grove fed with the rows of a fringe, and those held against
    /// the rows that a walk makes.
    rows: u64,
    /// What lies beside the subtrees, RocksDB's cursor among it.
    beside: u64,
    /// RocksDB's cursor alone.
    stepped: u64,
}

/// The milliseconds since `since`, which becomes now.
fn lap(since: &mut Instant) -> u64 {
    let spent = since.elapsed().as_millis() as u64;
    *since = Instant::now();
    spent
}

/// What the walks of some groves came to.
#[derive(Debug, Default, Clone, Copy)]
struct Sum {
    subtrees: usize,
    records: u64,
    later: usize,
    deepest: usize,
    /// The groves that were held whole.
    whole: usize,
    /// The counts of what lies beside a subtree that were asked.
    beside: usize,
    /// The ends of subtrees that RocksDB's own cursor was stepped off.
    stepped: usize,
    spent: Spent,
}

/// The grove of the trace at `at` of the corpus: a walk of it held
/// against the grove on RocksDB, and the rest where `sample` holds the
/// grove whole.
fn of_a_trace(trace: &Trace, at: usize, sample: Sample) -> Sum {
    let mut since = Instant::now();
    let (_dir, db) = empty();
    {
        // The operations of a trace are made where they are applied, by
        // the thread that makes its grove.
        let spec = &trace.spec;
        let mut transactions = Transactions::new(&db);
        for segment in &spec.segments {
            for op in segment.source.ops(spec.seed) {
                drop(transactions.apply(&op, trace.version));
            }
        }
    }
    let made = lap(&mut since);
    let held = held(&db, trace.version);
    let came = &held.came;
    let mut sum = Sum {
        subtrees: came.len(),
        records: held.read,
        later: came.iter().filter(|came| came.position > 0).count(),
        deepest: came.iter().map(|came| came.path.len()).max().unwrap_or(0),
        ..Sum::default()
    };
    sum.spent.made = made;
    sum.spent.held = lap(&mut since);
    if sample.whole(at) {
        sum.whole = 1;
        let far = sample.far(at, came.len() + 1);
        the_rest_of(&db, trace.version, &held, &far, &mut sum);
    }
    sum
}

/// The rest of a grove that is held whole: the walk in pieces from
/// places, its Merks by their prefixes, and what lies beside each of its
/// subtrees, with RocksDB's own cursor stepped off those that `far`
/// names.
fn the_rest_of(
    db: &GroveDb<RocksDbEngine>,
    version: &GroveVersion,
    held: &Held,
    far: &BTreeSet<usize>,
    sum: &mut Sum,
) {
    let Held {
        grove,
        store,
        fed,
        came,
        read,
    } = held;
    let mut since = Instant::now();
    for most in [1, 64] {
        let in_pieces = walked_by_places(store, fed.flat_root, most);
        assert_eq!(in_pieces, (came.clone(), *read));
    }
    sum.spent.in_pieces = lap(&mut since);
    // The Merks by their prefixes: each that the walk came to, as it
    // came to it, and the root Merk.
    let mut lower = Spine::new(store, fed.flat_root);
    let merks = by_prefix(&mut lower, &mut GroveNames).expect("the Merks of the state");
    // With the root Merk and the namespace of the pending-drop records.
    assert_eq!(merks.len(), came.len() + 2);
    assert!(merks.get(&ROOT).is_some());
    let namespace = *grovedb_storage::flat::pending_prefix_drops_namespace();
    assert!(merks.get(&namespace).is_some_and(|hung| !hung.has_node));
    for came in came {
        let hung = merks.get(&came.prefix);
        let hung = hung.unwrap_or_else(|| panic!("no Merk for {came:?}"));
        assert_eq!(
            Came {
                merk: format!("{:?}", hung.merk),
                ..came.clone()
            },
            *came
        );
        assert_eq!(
            (
                hung.generation,
                hung.tree_type,
                hung.has_node,
                hung.unlinked
            ),
            (
                came.generation,
                came.tree_type,
                came.has_node,
                came.unlinked
            )
        );
    }
    sum.spent.by_prefix = lap(&mut since);
    // What lies beside each subtree. The rows of the fringe that the
    // feeder writes are those that the walk makes; a count from them is
    // what the cursors of RocksDB's subtrees pass under the prefixes
    // beyond; and RocksDB's own cursor, stepped off the keys of a
    // subtree, passes as many.
    let (made, with_a_fringe) = fed_with_a_fringe(db, version, 4);
    let rows = fringe(&mut lower, &mut GroveNames, 4).expect("a fringe");
    assert_eq!(fringe_rows(&made, with_a_fringe.flat_root), rows.rows());
    let mut from_rows = Spine::new(&made, with_a_fringe.flat_root);
    sum.spent.rows = lap(&mut since);
    let prefixes = [ROOT]
        .into_iter()
        .chain(came.iter().map(|came| came.prefix));
    for (at, prefix) in prefixes.enumerate() {
        // A count past the four rows reads the records of the store,
        // and RocksDB's cursor is stepped as far as records lie. Both
        // are asked of the subtrees that `far` names; a count that the
        // rows answer of every one.
        let far = far.contains(&at);
        let limits: &[usize] = match far {
            true => &[1, 2, 5, usize::MAX],
            false => &[1, 2],
        };
        for back in [false, true] {
            for (line, records) in [(Column::Data, &grove.data), (Column::Aux, &grove.aux)] {
                let what = format!("{line:?} back {back}, the prefix {prefix:?}");
                let all = by_hand(records, &prefix, back, usize::MAX);
                if far {
                    let began = Instant::now();
                    if let Some(passed) = passes(db, line, prefix, back, all as u64) {
                        assert!(passed, "RocksDB's cursor passes no {all} records: {what}");
                        sum.stepped += 1;
                    }
                    sum.spent.stepped += began.elapsed().as_millis() as u64;
                }
                for &limit in limits {
                    let said = from_rows.beyond(line, &prefix, back, limit, &mut GroveNames);
                    assert_eq!(said.expect("a count"), all.min(limit), "{what}, to {limit}");
                    sum.beside += 1;
                }
            }
        }
    }
    sum.spent.beside = lap(&mut since);
}

#[test]
fn the_groves_of_the_corpus_are_walked_as_rocksdb_has_them() {
    let sample = Sample::asked();
    let traces = corpus();
    assert!(traces.len() >= GROVE_VERSIONS.len());
    // The traces of the most streams go first. The grove of a trace that
    // applies every workload takes several times as long to make as any
    // other: begun in its turn, it would end long after the rest, on one
    // core.
    let mut order: Vec<usize> = (0..traces.len()).collect();
    order.sort_by_key(|at| std::cmp::Reverse(traces[*at].spec.segments.len()));
    let next = AtomicUsize::new(0);
    let ended = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let turn = next.fetch_add(1, Ordering::Relaxed);
                let Some(&at) = order.get(turn) else {
                    break;
                };
                let trace = &traces[at];
                let came = std::thread::scope(|inner| {
                    std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn_scoped(inner, || of_a_trace(trace, at, sample))
                        .expect("a thread")
                        .join()
                });
                let came = came.map_err(|panic| {
                    let message = (panic.downcast_ref::<String>().cloned())
                        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string));
                    message.unwrap_or_default()
                });
                ended.lock().expect("no worker panics").push((at, came));
            });
        }
    });
    let ended = ended.into_inner().expect("no worker panics");
    assert_eq!(ended.len(), traces.len());
    let mut all = Sum::default();
    for (at, came) in ended {
        let name = &traces[at].name;
        let version = traces[at].version.protocol_version;
        let came = came.unwrap_or_else(|what| panic!("{name} on grove version {version}: {what}"));
        all.subtrees += came.subtrees;
        all.records += came.records;
        all.later += came.later;
        all.deepest = all.deepest.max(came.deepest);
        all.whole += came.whole;
        all.beside += came.beside;
        all.stepped += came.stepped;
        all.spent.made += came.spent.made;
        all.spent.held += came.spent.held;
        all.spent.in_pieces += came.spent.in_pieces;
        all.spent.by_prefix += came.spent.by_prefix;
        all.spent.rows += came.spent.rows;
        all.spent.beside += came.spent.beside;
        all.spent.stepped += came.spent.stepped;
    }
    println!("the corpus, {} groves, {sample:?}: {all:?}", traces.len());
    // The corpus has what the walk is of: subtrees below subtrees, and
    // hosts of more than one Merk.
    assert!(
        all.subtrees > 100 && all.records > 1_000 && all.later > 0 && all.deepest >= 3,
        "{all:?}"
    );
    // And the groves that were held whole have what is asked of them.
    assert!(
        all.whole > 0 && all.beside > 0 && all.stepped > 0,
        "{all:?}"
    );
    if sample.one_in == 1 {
        assert_eq!(all.whole, traces.len());
        assert!(all.beside > 1_000 && all.stepped > 100, "{all:?}");
    }
}
