//! The pages as the writer asks them by prefix, held to a forest that the
//! maker wrote.

use std::{collections::BTreeMap, ops::Bound, sync::Arc};

use lignin_format::v2::{
    rows::{Column as RowColumn, Columns, NamespaceEntry, Row},
    Generation, Identity, NodePlace, PageNumber, Slot,
};
use lignin_store::v2::Pages as StorePages;
use lignin_tree::{
    layer::{Handle, Value},
    maker::mem::MemStore,
};

use super::{Hosts, Over, TreeTypes};
use crate::{
    txn::{Column, HostName, Subtree, Unit},
    writer::{
        lower::tests::{Seeded, Written, BASE, ZERO},
        session::{OfBase, ToldHost},
        Asker, Base, Made, Pages, PagesHosted, Session, WriterError,
    },
};

/// Makes the two hashes that a page does not keep, with no state.
#[derive(Debug, Clone, Copy, Default)]
struct Plain;

impl Made for Plain {
    fn value_hash(&self, value: &[u8]) -> [u8; 32] {
        [value.len() as u8; 32]
    }

    fn kv_hash(&self, key: &[u8], value_hash: &[u8; 32]) -> [u8; 32] {
        let mut hash = *value_hash;
        hash[0] ^= key.len() as u8;
        hash
    }
}

type Epoch = Over<MemStore, Plain>;

/// The prefix that the test gives the Merk `merk` of a forest: the root
/// Merk has the prefix of 32 zero bytes, under which its entry lies.
fn prefix(merk: usize) -> Subtree {
    Subtree::new([merk as u8; 32])
}

/// The element that hosts the Merk `merk` of the forest, or `None` for
/// the root Merk.
fn host_of(written: &Written, merk: usize) -> Option<HostName> {
    let forest = &written.forest;
    let host = forest.host_of(written.merks[merk])?;
    let above = forest.merk_of(host);
    let above = written.merks.iter().position(|known| *known == above);
    let position = (0..forest.hosts(host))
        .find(|at| forest.hosted(host, *at) == Some(written.merks[merk]))
        .expect("the host names the Merk");
    Some(HostName {
        subtree: prefix(above.expect("a Merk of the test")),
        key: forest.key(host).into(),
        position: position as u8,
    })
}

/// A flat row that a forest was written with: its key, and its value
/// or `None` for one that was removed.
type Put = (Vec<u8>, Option<Vec<u8>>);

/// A forest of a root Merk with nodes that host one to three Merks,
/// one of them with no node and one below another, written in two
/// groups.
fn written(seed: u64) -> (Written, Vec<Put>) {
    let mut random = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut written = Written::new();
    let key_of = |random: &mut Seeded| -> Vec<u8> {
        let len = 1 + random.below(20) as usize;
        (0..len).map(|_| random.below(9) as u8 + b'a').collect()
    };
    let value_of = |random: &mut Seeded| -> Vec<u8> {
        let len = match random.below(10) {
            0 => 0,
            1 => 400 + random.below(600) as usize,
            _ => 1 + random.below(100) as usize,
        };
        (0..len).map(|at| (at as u64 ^ random.0) as u8).collect()
    };
    for _ in 0..50 {
        let (key, value) = (key_of(&mut random), value_of(&mut random));
        written.put(0, &key, &value, true);
    }
    // Three hosts in the root Merk, with one, two and three Merks.
    for (at, count) in [(b"host-a", 1), (b"host-b", 2), (b"host-c", 3)] {
        let node = written.put(0, at, b"an element that hosts", true);
        for _ in 0..count {
            written.host(node, 2);
        }
    }
    // The Merks 1 to 6: all but the last have nodes, and a node of the
    // first hosts the Merk 7.
    for merk in 1..6 {
        for _ in 0..20 {
            let (key, value) = (key_of(&mut random), value_of(&mut random));
            written.put(merk, &key, &value, true);
        }
    }
    let below = written.put(1, b"host-below", b"an element that hosts", true);
    assert_eq!(written.host(below, 4), 7);
    for _ in 0..12 {
        let (key, value) = (key_of(&mut random), value_of(&mut random));
        written.put(7, &key, &value, true);
    }
    // Flat rows of the root Merk's namespace in two columns, beside
    // rows of another generation and of another prefix, and the entry
    // of a namespace that an element hosts.
    let generation = Generation::new(BASE).unwrap();
    let row = |column, prefix: &[u8; 32], generation, key: &[u8]| {
        let row = Row::Record {
            column,
            prefix,
            generation,
            key,
        };
        row.key().unwrap()
    };
    let mut rows = Vec::new();
    for n in 0..40u8 {
        rows.push((
            row(RowColumn::Aux, &ZERO, generation, &[b'k', n]),
            Some(vec![n; 3 + usize::from(n)]),
        ));
    }
    rows.push((row(RowColumn::Meta, &ZERO, generation, b"m"), Some(vec![1])));
    let other = Generation::new(BASE + 1).unwrap();
    rows.push((row(RowColumn::Aux, &ZERO, other, b"k"), Some(vec![2])));
    rows.push((
        row(RowColumn::Aux, &[1; 32], generation, b"k"),
        Some(vec![3]),
    ));
    let hosted = Row::Namespace {
        prefix: &[9; 32],
        generation: Generation::new(BASE + 2).unwrap(),
    };
    let entry = NamespaceEntry {
        tree_type: 9,
        columns: Columns::NONE.with(RowColumn::Data).unwrap(),
        unlinked: false,
        unhosted: None,
    };
    let mut value = Vec::new();
    entry.write(&mut value).unwrap();
    rows.push((hosted.key().unwrap(), Some(value)));
    rows.sort();
    written.write_back(&rows);
    (written, rows)
}

fn epoch(written: &Written, hosts: &Arc<Hosts>) -> Epoch {
    let flat_root = written.store.flat_root();
    Over::new(written.store.clone(), flat_root, Plain, hosts.clone())
}

/// Tells the epoch the host of every Merk of the forest, the Merks
/// above first, and holds what it answers to the forest.
fn tell_all(written: &Written, over: &Epoch) {
    let forest = &written.forest;
    for merk in 1..written.merks.len() {
        let host = host_of(written, merk).expect("a hosted Merk");
        let root = forest.root(written.merks[merk]);
        match Base::hosted(over, prefix(merk), &host, None).unwrap() {
            PagesHosted::Merk {
                root_key,
                tree_type,
                merk: Some(said),
            } => {
                assert_eq!(root_key.as_deref(), root.map(|root| forest.key(root)));
                assert_eq!(tree_type, [if merk == 7 { 4 } else { 2 }]);
                let named = root.map(|root| Handle {
                    identity: forest.identity(root),
                    place: forest.place(root),
                });
                assert_eq!(said.root, named, "the root of the Merk {merk}");
                assert!(!said.unlinked);
            }
            other => panic!("the Merk {merk} under {host:?}: {other:?}"),
        }
        assert!(Base::hosts_any(over, &host, None).unwrap());
    }
}

/// Holds every node of the forest, as the epoch shows it by its key and
/// by its place, to the forest and the test's values.
fn hold(written: &Written, over: &Epoch) -> usize {
    let forest = &written.forest;
    let mut stale = 0;
    let mut first: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    for ((merk, key), (value, _)) in &written.model {
        first.entry(*merk).or_insert_with(|| key.clone());
        let node = forest.find(written.merks[*merk], key).expect("a node");
        let (identity, place) = (forest.identity(node), forest.place(node).unwrap());
        let subtree = prefix(*merk);
        let (found, record) = (Base::find(over, subtree, key).unwrap()).expect("by its key");
        assert_eq!(found, identity);
        assert_eq!(&*record.key, key.as_slice());
        assert_eq!(record.cell, Some(place));
        assert_eq!(record.value, Value::Cell);
        assert_eq!(record.value_len as usize, value.len());
        let children = forest.children(node);
        for (child, link) in children.into_iter().zip([&record.left, &record.right]) {
            let named = link
                .as_ref()
                .map(|link| (link.child, link.hint, &*link.key));
            let child = child.map(|child| {
                (
                    Some(forest.identity(child)),
                    forest.place(child),
                    forest.key(child),
                )
            });
            assert_eq!(named, child);
        }
        // By its identity with the place it has, with a place of
        // another node, and with none: the same record each time.
        let other = written
            .model
            .keys()
            .find(|(of, other)| of == merk && other != key);
        let elsewhere = other
            .and_then(|(of, other)| forest.place(forest.find(written.merks[*of], other).unwrap()));
        for hint in [Some(place), elsewhere, None] {
            let at = Handle {
                identity,
                place: hint,
            };
            stale += usize::from(hint != Some(place));
            let held = Base::node(over, subtree, key, at).unwrap();
            assert_eq!(
                held.as_ref(),
                Some(&record),
                "{key:02x?} with the hint {hint:?}"
            );
            assert_eq!(Base::value(over, subtree, key, at).unwrap(), *value);
            let node = Pages::node(over, subtree, key, Some(at), true)
                .unwrap()
                .unwrap();
            assert_eq!(node.value.as_deref(), Some(value.as_slice()));
            assert_eq!(
                Pages::handle(over, &node),
                Some(Handle {
                    identity,
                    place: Some(place)
                })
            );
            let brought = Pages::record(over, key, &node).expect("a record");
            assert_eq!(
                brought.brought.get().map(|bytes| &**bytes),
                Some(value.as_slice())
            );
        }
        // Another identity at the node's place and key is no node.
        let nobody = Handle {
            identity: Identity::new(identity.get() + 5_000_000).unwrap(),
            place: Some(place),
        };
        assert_eq!(Base::node(over, subtree, key, nobody).unwrap(), None);
        assert!(Base::value(over, subtree, key, nobody).is_err());
        // The node's identity under another key is no node either.
        let at = Handle {
            identity,
            place: Some(place),
        };
        assert_eq!(Base::node(over, subtree, b"\xFFnone", at).unwrap(), None);
        let by_key = Pages::node(over, subtree, key, None, false)
            .unwrap()
            .unwrap();
        assert_eq!((by_key.identity, by_key.place), (identity, place));
    }
    for (merk, least) in first {
        let subtree = prefix(merk);
        let beside = Pages::beside(over, subtree, Bound::Unbounded, false).unwrap();
        assert_eq!(beside.as_deref(), Some(least.as_slice()));
        let root = forest.root(written.merks[merk]).expect("a Merk with nodes");
        let at = Pages::root_at(over, subtree, forest.key(root)).unwrap();
        let named = Handle {
            identity: forest.identity(root),
            place: forest.place(root),
        };
        assert_eq!(at, Some(named));
        assert_eq!(Pages::root_at(over, subtree, b"\xFFnone").unwrap(), None);
        assert_eq!(Base::find(over, subtree, b"\xFFnone").unwrap(), None);
    }
    stale
}

#[test]
fn a_merk_is_found_through_its_host_and_its_nodes_by_key_and_by_identity() {
    for seed in 1..=3u64 {
        let (mut written, rows) = written(seed);
        let hosts = Arc::new(Hosts::default());
        let over = epoch(&written, &hosts);
        // The root Merk has its entry; a hosted Merk that came with no
        // host has none, and is taken for nothing.
        let base = Base::entry(&over, prefix(0))
            .unwrap()
            .expect("the root Merk");
        let root = written.forest.root(written.merks[0]).unwrap();
        assert_eq!(base.root_key.as_deref(), Some(written.forest.key(root)));
        assert_eq!(base.host, None);
        let said = base.merk.expect("named by its generation");
        assert_eq!(said.generation, Generation::new(BASE).unwrap());
        assert_eq!(
            said.root.map(|root| root.identity),
            Some(written.forest.identity(root))
        );
        let unasked = epoch(&written, &Arc::new(Hosts::default()));
        assert_eq!(Base::entry(&unasked, prefix(1)).unwrap(), None);
        assert_eq!(Base::find(&unasked, prefix(1), b"a").unwrap(), None);
        tell_all(&written, &over);
        // The Merk with no node: named, with no root.
        let empty = host_of(&written, 6).unwrap();
        match Base::hosted(&over, prefix(6), &empty, None).unwrap() {
            PagesHosted::Merk {
                root_key: None,
                merk: Some(said),
                ..
            } => assert_eq!(said.root, None),
            other => panic!("a Merk with no node: {other:?}"),
        }
        assert_eq!(Base::find(&over, prefix(6), b"a").unwrap(), None);
        assert_eq!(
            Pages::beside(&over, prefix(6), Bound::Unbounded, true).unwrap(),
            None
        );
        // A position that the host's record has not, and a key that
        // has no node.
        let past = HostName {
            position: 3,
            ..host_of(&written, 4).unwrap()
        };
        let nothing = Base::hosted(&over, Subtree::new([40; 32]), &past, None).unwrap();
        assert_eq!(nothing, PagesHosted::Nothing);
        assert!(!Base::hosts_any(&over, &past, None).unwrap());
        let absent = HostName {
            subtree: prefix(0),
            key: b"\xFFnone"[..].into(),
            position: 0,
        };
        let nothing = Base::hosted(&over, Subtree::new([41; 32]), &absent, None).unwrap();
        assert_eq!(nothing, PagesHosted::Nothing);
        assert!(!Base::hosts_any(&over, &absent, None).unwrap());
        let stale = hold(&written, &over);
        assert!(stale > 100, "places that do not hold: {stale}");
        // A second group moves roots and records. The next epoch is
        // told nothing: the hosts are the session's, and every Merk is
        // found through them in the pages as they are now.
        let before: Vec<_> = (0..written.merks.len())
            .map(|merk| written.forest.root(written.merks[merk]))
            .collect();
        let keys: Vec<(usize, Vec<u8>)> = written.model.keys().cloned().collect();
        let mut random = Seeded(seed + 77);
        for (merk, key) in keys {
            let hosts = (written.forest.find(written.merks[merk], &key))
                .is_some_and(|node| written.forest.hosts(node) != 0);
            match random.below(3) {
                0 if !hosts => written.remove(merk, &key),
                1 if !hosts => {
                    written.put(merk, &key, &[7; 9], true);
                }
                _ => {}
            }
        }
        for merk in [0, 1, 4, 7] {
            for n in 0..30u8 {
                written.put(merk, &[b'z', n], &[n; 40], true);
            }
        }
        written.write_back(&[]);
        let moved = (0..written.merks.len())
            .filter(|merk| written.forest.root(written.merks[*merk]) != before[*merk])
            .count();
        assert!(moved > 0, "Merks whose root is another node now");
        let next = epoch(&written, &hosts);
        hold(&written, &next);
        // The first epoch is as it was.
        assert_eq!(Base::find(&over, prefix(0), b"z\x00").unwrap(), None);
        assert!(Base::find(&next, prefix(0), b"z\x00").unwrap().is_some());
        drop(rows);
    }
}

#[test]
fn the_flat_records_of_a_unit_are_read_by_key_in_a_range_and_from_either_side() {
    let (written, _) = written(5);
    let over = epoch(&written, &Arc::new(Hosts::default()));
    let aux = Unit {
        column: Column::Aux,
        subtree: prefix(0),
    };
    let key = |n: u8| vec![b'k', n];
    for n in 0..40u8 {
        let value = Base::record(&over, aux, &key(n)).unwrap();
        assert_eq!(value, Some(vec![n; 3 + usize::from(n)]));
    }
    assert_eq!(Base::record(&over, aux, b"k").unwrap(), None);
    assert_eq!(Base::record(&over, aux, b"m").unwrap(), None);
    let meta = Unit {
        column: Column::Meta,
        subtree: prefix(0),
    };
    assert_eq!(Base::record(&over, meta, b"m").unwrap(), Some(vec![1]));
    // A range: every key of the unit, no row of another column, of
    // another generation or of another prefix.
    let all: Vec<Vec<u8>> = (0..40).map(key).collect();
    assert_eq!(Base::flat_keys(&over, aux, b"", None).unwrap(), all);
    assert_eq!(
        Base::flat_keys(&over, aux, &key(7), Some(&key(11))).unwrap(),
        all[7..11]
    );
    assert_eq!(
        Base::flat_keys(&over, aux, &key(39), None).unwrap(),
        all[39..]
    );
    assert_eq!(
        Base::flat_keys(&over, aux, b"l", None).unwrap(),
        Vec::<Vec<u8>>::new()
    );
    assert_eq!(
        Base::flat_keys(&over, meta, b"", None).unwrap(),
        vec![b"m".to_vec()]
    );
    let data = Unit {
        column: Column::Data,
        subtree: prefix(0),
    };
    assert_eq!(
        Base::flat_keys(&over, data, b"", None).unwrap(),
        Vec::<Vec<u8>>::new()
    );
    // The nearest key on either side, and none past an end of the
    // unit.
    let beside = |from: Bound<&[u8]>, back| Pages::flat_beside(&over, aux, from, back).unwrap();
    assert_eq!(beside(Bound::Unbounded, false), Some(key(0)));
    assert_eq!(beside(Bound::Unbounded, true), Some(key(39)));
    assert_eq!(beside(Bound::Included(&key(5)), false), Some(key(5)));
    assert_eq!(beside(Bound::Excluded(&key(5)), false), Some(key(6)));
    assert_eq!(beside(Bound::Excluded(&key(5)), true), Some(key(4)));
    assert_eq!(beside(Bound::Included(b"k\x05\x00"), true), Some(key(5)));
    assert_eq!(beside(Bound::Excluded(&key(39)), false), None);
    assert_eq!(beside(Bound::Excluded(&key(0)), true), None);
    let of_meta = Pages::flat_beside(&over, meta, Bound::Unbounded, true).unwrap();
    assert_eq!(of_meta, Some(b"m".to_vec()));
    assert_eq!(
        Pages::flat_beside(&over, data, Bound::Unbounded, false).unwrap(),
        None
    );
    // A prefix under which nothing is entered has no record.
    let nowhere = Unit {
        column: Column::Aux,
        subtree: Subtree::new([200; 32]),
    };
    assert_eq!(Base::record(&over, nowhere, b"k").unwrap(), None);
    assert_eq!(
        Base::flat_keys(&over, nowhere, b"", None).unwrap(),
        Vec::<Vec<u8>>::new()
    );
    assert_eq!(
        Pages::flat_beside(&over, nowhere, Bound::Unbounded, false).unwrap(),
        None
    );
}

#[test]
fn what_these_pages_do_not_answer_is_refused_by_name() {
    let (written, _) = written(6);
    let over = epoch(&written, &Arc::new(Hosts::default()));
    let below = Base::below(&over, prefix(0)).expect_err("no list of what is below");
    assert!(below.contains("a move is not taken"), "{below}");
    // The pages have no order of the prefixes, and know of no subtree
    // besides those that were handed over to them.
    for back in [false, true] {
        let beside = Pages::neighbour(&over, Column::Data, prefix(0), back);
        assert_eq!(beside.expect("an answer"), None);
    }
    // A namespace that an element hosts, asked for with no host.
    let hosted = Base::entry(&over, Subtree::new([9; 32])).expect_err("no host");
    assert!(hosted.contains("asked for with no host"), "{hosted}");
    // A page that the epoch does not have is no place of a node.
    let nowhere = NodePlace::new(PageNumber::new(3_000_000).unwrap(), Slot::new(0).unwrap());
    let root = written.forest.root(written.merks[0]).unwrap();
    let key = written.forest.key(root).to_vec();
    let at = Handle {
        identity: written.forest.identity(root),
        place: Some(nowhere),
    };
    let held = Base::node(&over, prefix(0), &key, at)
        .unwrap()
        .expect("found all the same");
    assert_eq!(held.cell, written.forest.place(root));
    assert!(StorePages::page(over.pages(), nowhere.page()).is_err());
}

/// Reads an element of the test's forest as one that hosts the
/// subtrees whose prefixes follow that of its own, three in all.
struct ByPrefix;

impl TreeTypes for ByPrefix {
    fn has_parameter(&self, _kind: u8) -> bool {
        false
    }

    fn of_element(&self, _value: &[u8], _position: u8) -> Option<Vec<u8>> {
        None
    }

    fn place(&self, value: &[u8], own: &[u8; 32], of: &[u8; 32]) -> Option<u8> {
        assert_eq!(value, b"an element that hosts");
        of[0].checked_sub(own[0]).filter(|place| *place < 3)
    }
}

#[test]
fn a_subtree_beside_the_first_of_its_element_has_the_place_that_the_element_says() {
    let (written, _) = written(9);
    // The element under `host-c` hosts the Merks 4, 5 and 6. A caller
    // names it as the host of one beside the first, and no place.
    let own = prefix(4);
    let from = |position: u8| HostName {
        position,
        ..host_of(&written, 4).unwrap()
    };
    // Pages that read no element say nothing of it.
    let plain = epoch(&written, &Arc::new(Hosts::default()));
    let unread = Base::hosted_beside(&plain, prefix(5), &from(1), None, own);
    assert_eq!(unread.unwrap(), None);
    let reading = |hosts: &Arc<Hosts>| {
        let types: Arc<dyn TreeTypes> = Arc::new(ByPrefix);
        epoch(&written, hosts).with_tree_types(Some(types))
    };
    let hosts = Arc::new(Hosts::default());
    let over = Arc::new(reading(&hosts));
    for (merk, place) in [(5, 1), (6, 2)] {
        let said = Base::hosted_beside(&*over, prefix(merk), &from(1), None, own);
        let (at, hosted) = said.unwrap().expect("pages that read the element");
        assert_eq!(at, Some(place));
        let named = host_of(&written, merk).unwrap();
        assert_eq!(named.position, place);
        assert_eq!(
            Base::hosted(&plain, prefix(merk), &named, None).unwrap(),
            hosted
        );
        assert!(matches!(hosted, PagesHosted::Merk { .. }), "{hosted:?}");
        // The epoch is asked by the prefix alone from here on.
        let entry = Base::entry(&*over, prefix(merk))
            .unwrap()
            .expect("an entry");
        assert_eq!(entry.host, Some(named));
    }
    // A subtree that the element does not host, and a host that is no
    // node of the pages: nothing is under the prefix.
    let nothing = Some((None, PagesHosted::Nothing));
    let other = Subtree::new([40; 32]);
    let unhosted = Base::hosted_beside(&*over, other, &from(1), None, own);
    assert_eq!(unhosted.unwrap(), nothing);
    let gone = HostName {
        key: b"no such node".to_vec().into(),
        ..from(1)
    };
    let fresh = reading(&Arc::new(Hosts::default()));
    let absent = Base::hosted_beside(&fresh, prefix(5), &gone, None, own);
    assert_eq!(absent.unwrap(), nothing);
    // A session that was told the same finds the Merk at the place
    // that the element gives it, and not at the one it was told from.
    let fresh = Arc::new(reading(&Arc::new(Hosts::default())));
    let session = Session::after(written.forest.counter()).over_pages(fresh.clone());
    let told = ToldHost {
        host: from(1),
        at: None,
        placed: false,
        own: Some(own),
    };
    assert!(session.tell(prefix(6), || Some(told.clone())));
    let standing = session.of_pages::<WriterError>(prefix(6), &OfBase(&*fresh, Asker::Read));
    let standing = standing.unwrap().expect("the Merk of the pages");
    assert_eq!(standing.host, host_of(&written, 6));
    let PagesHosted::Merk {
        merk: Some(said), ..
    } = Base::hosted(&plain, prefix(6), &from(2), None).unwrap()
    else {
        panic!("the Merk 6 of the pages");
    };
    assert_eq!(standing.generation, said.generation);
}

#[test]
fn a_session_takes_the_pages_name_of_a_merk_and_refuses_a_prefix_that_was_named_too_early() {
    let (written, _) = written(8);
    let hosts = Arc::new(Hosts::default());
    let over = Arc::new(epoch(&written, &hosts));
    let counter = written.forest.counter();
    let session = || Session::after(counter).over_pages(over.clone());
    let base = Generation::new(BASE).unwrap();
    // The root Merk has an entry of its own: it is asked at once.
    let first = session();
    assert_eq!(first.generation(prefix(0)).unwrap(), base);
    // A hosted Merk whose host was told: the pages' own generation,
    // which is none that the session gives.
    let host = host_of(&written, 2).unwrap();
    let told = ToldHost {
        host: host.clone(),
        at: None,
        placed: true,
        own: None,
    };
    assert!(first.tell(prefix(2), || Some(told.clone())));
    let named = first.generation(prefix(2)).unwrap();
    let of_pages = match Base::hosted(&*over, prefix(2), &host, None).unwrap() {
        PagesHosted::Merk {
            merk: Some(said), ..
        } => said.generation,
        other => panic!("the Merk under {host:?}: {other:?}"),
    };
    assert_eq!(named, of_pages);
    let standing = first.of_pages::<WriterError>(prefix(2), &OfBase(&*over, Asker::Read));
    let standing = standing.unwrap().expect("the Merk of the pages");
    assert_eq!(standing.generation, named);
    assert_eq!(standing.host, Some(host));
    // A prefix that nothing was told of and that has no entry is
    // numbered by the session. Where its host is told afterwards and
    // the pages hold a Merk there, the read is refused.
    let second = session();
    let given = second.generation(prefix(3)).unwrap();
    assert_ne!(given, named);
    let told = ToldHost {
        host: host_of(&written, 3).unwrap(),
        at: None,
        placed: true,
        own: None,
    };
    assert!(second.tell(prefix(3), || Some(told.clone())));
    let refused = second.of_pages::<WriterError>(prefix(3), &OfBase(&*over, Asker::Read));
    let refused = refused.expect_err("named too early");
    assert!(
        refused
            .to_string()
            .contains("was named before the pages were asked"),
        "{refused}"
    );
    // The same prefix with nothing under it in the pages: the number
    // stands.
    let nothing = Subtree::new([210; 32]);
    let given = second.generation(nothing).unwrap();
    let asked = second.of_pages::<WriterError>(nothing, &OfBase(&*over, Asker::Read));
    assert_eq!(asked.unwrap(), None);
    assert_eq!(second.generation(nothing).unwrap(), given);
}
