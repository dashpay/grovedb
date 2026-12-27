//! The forest in memory that states its changes as a group: what it
//! holds is what the pages hold after every group.

use std::collections::{BTreeMap, HashMap};

use lignin_format::{
    v2::{rows::Row, spine::ValueKind, Columns, Generation, Identity},
    CommitVersion,
};

use super::model::Rng;
use crate::maker::{
    check::{Seen, Walk},
    forest::{BaseRow, Forest, MerkId},
    group::Group,
    lay_out,
    mem::MemStore,
    Made,
};

const BASE: u64 = 1 << 39;

fn base_row() -> BaseRow {
    let row = Row::Namespace {
        prefix: &[0xee; 32],
        generation: Generation::new(BASE).unwrap(),
    };
    BaseRow {
        key: row.key().unwrap(),
        tree_type: 3,
        columns: Columns::NONE,
        unlinked: false,
    }
}

/// The nodes of the model: under the key of the node that hosts their
/// Merk, or under no key for the root Merk, each key with its value.
type Model = BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, Vec<u8>>>;

/// Makes the forest's group over the store, carries it out, and gives
/// the forest what was made.
fn write_back(store: &mut MemStore, forest: &mut Forest, covers: u64) -> Made {
    let made = {
        let group = forest.group(CommitVersion::new(covers).unwrap());
        let layout = lay_out(store, store.flat_root(), &group)
            .unwrap_or_else(|error| panic!("group {covers} of {} entries: {error}", group.len()));
        layout.write(store).unwrap().name_top(store).unwrap()
    };
    store.carry_out(made.back()).unwrap();
    forest.taken(&made);
    made
}

/// What the pages hold, as a model: every record under the key of the
/// node that hosts its Merk, with its value.
fn read(store: &MemStore, made: &Made) -> Model {
    let mut model = Model::new();
    let base = made.roots()[0];
    let Some(root) = base.root else {
        return model;
    };
    let mut keys: HashMap<Identity, Vec<u8>> = HashMap::new();
    let mut seen: Vec<(Option<Identity>, Vec<u8>, Vec<u8>)> = Vec::new();
    let mut walk = Walk::new(store);
    walk.merk(root, base.own_value_pages, &mut |record: &Seen<'_>| {
        keys.insert(record.node.identity, record.node.key.to_vec());
        seen.push((
            record.host.map(|(host, _)| host),
            record.node.key.to_vec(),
            record.value.to_vec(),
        ));
    })
    .expect("the pages are ones a reader may rely on");
    assert_eq!(walk.unnamed_values(), 0);
    for (host, key, value) in seen {
        let under = host.map_or(Vec::new(), |host| keys[&host].clone());
        assert!(model.entry(under).or_default().insert(key, value).is_none());
    }
    model
}

#[test]
fn what_a_forest_holds_is_what_the_pages_hold_after_every_group() {
    let kind = ValueKind([0, 0]);
    for seed in 0..6u64 {
        let mut rng = Rng::new(seed + 40);
        let mut store = MemStore::new();
        let mut forest = Forest::new(Generation::new(BASE).unwrap(), base_row());
        let mut model = Model::new();
        // The Merk that each host hosts, by the host's key.
        let mut hosts: BTreeMap<Vec<u8>, MerkId> = BTreeMap::new();
        let key = |rng: &mut Rng| vec![b'k', rng.below(40) as u8, rng.below(6) as u8];
        let value = |rng: &mut Rng| {
            let len = match rng.below(4) {
                0 => 150 + rng.below(700),
                _ => 1 + rng.below(100),
            };
            rng.bytes(len as usize)
        };
        for group in 1..=30u64 {
            for _ in 0..1 + rng.below(40) {
                // Where: the root Merk, or a Merk that a node of it hosts.
                let under = match rng.below(3) {
                    0 if !hosts.is_empty() => {
                        let at = rng.below(hosts.len() as u64) as usize;
                        hosts.keys().nth(at).cloned()
                    }
                    _ => None,
                };
                let merk = match &under {
                    Some(host) => hosts[host],
                    None => forest.base(),
                };
                let within = model.entry(under.clone().unwrap_or_default()).or_default();
                match rng.below(10) {
                    // A node goes, and with a host what it hosts.
                    0..=2 => {
                        let Some(gone) = within.keys().nth(rng.below(within.len() as u64) as usize)
                        else {
                            continue;
                        };
                        let gone = gone.clone();
                        assert!(forest.remove(merk, &gone));
                        within.remove(&gone);
                        if under.is_none() && hosts.remove(&gone).is_some() {
                            model.remove(&gone);
                        }
                    }
                    // A node of the root Merk gets a Merk to host.
                    3 if under.is_none() => {
                        let host = [&b"h"[..], &key(&mut rng)].concat();
                        if hosts.contains_key(&host) {
                            continue;
                        }
                        let bytes = value(&mut rng);
                        let node = forest.put(merk, &host, &bytes, kind, true);
                        within.insert(host.clone(), bytes);
                        hosts.insert(host, forest.host(node, 3));
                    }
                    // A node comes, or one that is there gets another value.
                    _ => {
                        let key = key(&mut rng);
                        let bytes = value(&mut rng);
                        forest.put(merk, &key, &bytes, kind, true);
                        within.insert(key, bytes);
                    }
                }
            }
            assert!(forest.is_balanced());
            let made = write_back(&mut store, &mut forest, group);
            // The pages hold the model, and a forest read from them is
            // the forest: the same nodes, links, places and Merks.
            model.retain(|under, within| !within.is_empty() || under.is_empty());
            let mut held = read(&store, &made);
            held.entry(Vec::new()).or_default();
            model.entry(Vec::new()).or_default();
            assert_eq!(held, model, "seed {seed}, group {group}");
            let base = made.roots()[0];
            let again = Forest::from_pages(
                &store,
                base.root,
                base.own_value_pages,
                Generation::new(BASE).unwrap(),
                base_row(),
                forest.group(CommitVersion::new(group).unwrap()).counter(),
            )
            .unwrap();
            let (one, other) = (again.shape(), forest.shape());
            let differs = one.iter().zip(&other).find(|(one, other)| one != other);
            assert_eq!(differs, None, "seed {seed}, group {group}");
            assert_eq!(one.len(), other.len());
            assert_eq!(again.len(), forest.len());
        }
        assert!(forest.len() > 20, "{}", forest.len());
    }
}
