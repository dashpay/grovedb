//! A Merk that the bulk builder lays out over the load of an open store,
//! the commit that adopts its pages, and groups of the maker over it.
//!
//! The store is one on the disk: its load, its commits and its
//! write-backs are the store's own, and the pages are read through its
//! views. The Merk is of the model, so the pages are held to the model
//! after every write-back as the groups on the store in memory are.
//!
//! A load takes no page of the flat tree, so nothing names the Merk when
//! its pages are adopted: the first group that names it writes its entry
//! among the namespaces, and says of its values what the builder said
//! when it placed the root.

use std::{path::Path, sync::Arc};

use lignin_format::v2::{log::GroupWriter, Adopted};
use lignin_io::StdVfs;
use lignin_store::v2::{Error as StoreError, First, Loaded, Options, Store, View};

use super::*;
use crate::maker::{Built, Bulk, BulkParams, HostingIn, LinkIn, NodeIn, Placed};

/// A load that writes through to the load it is over and keeps what it
/// wrote: the pages that the commit which adopts them names.
struct Recording<L> {
    load: L,
    wrote: Vec<Adopted>,
}

impl<L> Recording<L> {
    /// The load it is over, and what it wrote.
    fn ended(self) -> (L, Vec<Adopted>) {
        (self.load, self.wrote)
    }
}

impl<L: Load> Places for Recording<L> {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        self.load.number()
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        self.load.place()
    }

    fn places(&mut self, count: usize) -> Result<Vec<Place>, StoreError> {
        self.load.places(count)
    }
}

impl<L: Load> Load for Recording<L> {
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), StoreError> {
        self.load.write(page, place, image)?;
        self.wrote.push(Adopted { page, place });
        Ok(())
    }
}

/// Makes a call of the store again while it answers that it is not ready
/// and nothing was taken.
fn ready<T>(mut call: impl FnMut() -> Result<T, StoreError>) -> T {
    loop {
        match call() {
            Err(StoreError::NotReady { .. }) => std::thread::yield_now(),
            other => return other.expect("the store takes the call"),
        }
    }
}

/// The commit `raw`, after which the identity counter stands at
/// `counter`, and which adopts the pages `adopted` of `loaded`. It gives
/// the state of the store after it.
fn commit(
    store: &Store,
    raw: u64,
    counter: u64,
    adopted: &[Adopted],
    loaded: Option<&Loaded<'_>>,
) -> View {
    let mut group = Vec::new();
    let version = CommitVersion::new(raw).expect("a version");
    let counter = Identity::new(counter).map_or(Counter::NONE, Counter::at);
    let mut writer = GroupWriter::new(version, counter, &mut group);
    for adopted in adopted {
        writer.adopted(*adopted).expect("an adopted page");
    }
    writer.finish().expect("a group");
    let committed = ready(|| store.commit(&group, loaded));
    assert_eq!(committed.version, version);
    committed.view
}

/// Lays `group` out over the newest state of `store`, carries the
/// write-back out and hands it over. It gives the roots of the group
/// after it and the nodes that were given a place.
fn write_back(store: &Store, group: &OwnedGroup) -> (Vec<RootMade>, Vec<(Identity, NodePlace)>) {
    loop {
        let view = store.view();
        let flat_root = view.table().head().flat_root;
        let mut session = ready(|| store.write_back());
        let layout = lay_out(&view, flat_root, group).expect("the group is laid out");
        let written = layout.write(&mut session).expect("the pages are written");
        let made = written.name_top(&view).expect("the top is named");
        let moved = (made.back().moved_nodes().iter())
            .map(|moved| (moved.identity, moved.place))
            .collect();
        // A write-back that the store was not ready for took nothing,
        // and is made anew.
        let carried = match session.carry_out(made.back()) {
            Err(StoreError::NotReady { .. }) => {
                std::thread::yield_now();
                continue;
            }
            carried => carried.expect("the write-back is carried out"),
        };
        carried.hand_over().expect("the write-back is in force");
        ready(|| store.cut_log());
        return (made.roots().to_vec(), moved);
    }
}

/// A store on the disk and the model of it.
struct Disk {
    store: Store,
    model: Model,
    rng: Rng,
    /// The version of the last commit.
    commits: u64,
}

impl Disk {
    /// A store with no page in `dir`, and the model of nothing.
    fn new(dir: &Path) -> Self {
        let making = Store::make(Arc::new(StdVfs), dir, Options::default()).expect("a making");
        let first = First {
            covers: CommitVersion::EMPTY,
            counter: Counter::NONE,
            flat_root: None,
        };
        Self {
            store: making.finish(first).expect("a store with no page"),
            model: Model::default(),
            rng: Rng::new(29),
            commits: 0,
        }
    }

    /// Carries out what `change` does to the model as one commit and its
    /// group, which `state` may state otherwise before it is laid out,
    /// and holds the pages to the model. It gives the root of the root
    /// Merk.
    fn group(
        &mut self,
        change: impl FnOnce(&mut Model),
        state: impl FnOnce(&mut OwnedGroup),
    ) -> RootMade {
        let before = self.model.clone();
        change(&mut self.model);
        self.commits += 1;
        commit(&self.store, self.commits, self.model.given, &[], None);
        let mut group = OwnedGroup::between(&before, &self.model, self.commits, &mut self.rng);
        state(&mut group);
        let (roots, moved) = write_back(&self.store, &group);
        let root = take(&mut self.model, &group, &roots, &moved);
        self.held(root);
        root
    }

    /// Holds the newest state of the store to the model.
    fn held(&self, root: RootMade) -> u64 {
        let view = self.store.view();
        let flat_root = view.table().head().flat_root;
        held(&view, flat_root, &self.model, root)
    }
}

/// Gives the Merk `merk` of `model` to `bulk`, in the order of its keys,
/// with the hashes that the model has, and ends it.
fn give<L: Load>(bulk: &mut Bulk, load: &mut L, model: &Model, merk: MerkAt) -> Built {
    let mut memo = HashMap::new();
    let mut nodes = model.nodes_of(merk);
    nodes.sort_by(|one, other| model.nodes[one].key.cmp(&model.nodes[other].key));
    let open = bulk.begin();
    for node in nodes {
        let held = &model.nodes[&node];
        let links = [
            model.link(held.left, &mut memo),
            model.link(held.right, &mut memo),
        ];
        let link = |side: usize| {
            links[side].as_ref().map(|link| LinkIn {
                key_len: link.key_len,
                heights: Heights {
                    left: link.heights.0,
                    right: link.heights.1,
                },
                hash: &link.hash,
                aggregate: SHORT_FEATURE,
            })
        };
        // A record that holds its value goes without the hash of it, as
        // the model has it.
        let value_hash = model.value_hash(node, &mut memo);
        let given = NodeIn {
            identity: id(node),
            key: &held.key,
            feature: SHORT_FEATURE,
            value: &held.value,
            kind: [0, 0],
            value_hash: value_hash.as_ref().unwrap_or(&[0; 32]),
            value_hash_made: value_hash.is_none(),
            left: link(0),
            right: link(1),
            hosting: HostingIn::Nothing,
        };
        bulk.push(load, open, &given).expect("a node of the Merk");
    }
    bulk.end(load, open).expect("the Merk ends")
}

/// The key and the value of each record of a Merk, in the order of the
/// keys.
type Records = Vec<(Vec<u8>, Vec<u8>)>;

/// What a walk of `view` from the root that was placed passes: its
/// records, and the place of each node.
fn walked(view: &View, placed: Placed) -> (Records, HashMap<u64, NodePlace>) {
    let (mut records, mut places) = (Vec::new(), HashMap::new());
    let mut walk = Walk::new(view);
    let root = placed.root.expect("the Merk has a node");
    walk.merk(root, placed.own_value_pages, &mut |record: &Seen<'_>| {
        records.push((record.node.key.to_vec(), record.value.to_vec()));
        places.insert(record.node.identity.get(), record.place);
    })
    .expect("the pages are ones a reader may rely on");
    assert_eq!(walk.unnamed_values(), 0);
    (records, places)
}

/// A store with a root Merk of six nodes, a Merk of `count` nodes with
/// values of `value` bytes that the bulk builder laid out over a load of
/// the store, and the commit that adopted the pages of that load.
struct Adopting {
    disk: Disk,
    /// The model with the Merk as one that no record hosts.
    with: Model,
    /// The generation of the Merk.
    merk: u64,
    placed: Placed,
    /// The pages of the load, each at its place.
    wrote: Vec<Adopted>,
    /// The state of the store after the commit that adopted them.
    view: View,
}

/// The key of the node `at` of the Merk.
fn key_of(at: u64) -> Vec<u8> {
    // In another order than that of their numbers, so that the tree of
    // the model is no chain.
    let spread = (at * 37) % 251;
    vec![b'm', spread as u8, (at >> 8) as u8, at as u8]
}

fn adopting(dir: &Path, count: u64, value: usize) -> Adopting {
    let mut disk = Disk::new(dir);
    disk.group(
        |model| {
            for at in 0..6u8 {
                model.put(MerkAt::Base, &[b'b', at], vec![at; 40]);
            }
        },
        |_| (),
    );

    // The Merk, in the model alone: nothing of the store names it.
    let mut with = disk.model.clone();
    with.given += 1;
    let merk = with.given;
    let loose = Loose {
        merk: MMerk {
            generation: merk,
            tree_type: 1,
            unlinked: false,
            root: None,
        },
        dropped: false,
        own: false,
    };
    with.loose.insert(merk, loose);
    for at in 0..count {
        with.put(MerkAt::Loose(merk), &key_of(at), vec![at as u8; value]);
    }

    // The builder over the load of the open store.
    let before = disk.store.view();
    let mut load = Recording {
        load: disk.store.load().expect("a load of the open store"),
        wrote: Vec::new(),
    };
    let mut bulk = Bulk::new(BulkParams::DEFAULT);
    let built = give(&mut bulk, &mut load, &with, MerkAt::Loose(merk));
    let placed = bulk.place(&mut load, built).expect("a place for the root");
    bulk.finish(&mut load).expect("nothing is left");
    let (load, mut wrote) = load.ended();
    let loaded = load.finish().expect("the load ends");
    assert_eq!(loaded.pages(), wrote.len());
    assert!(!wrote.is_empty());

    // No state of the table has the pages before a commit adopts them,
    // and the commit's state has each at its place.
    wrote.sort_by_key(|adopted| (adopted.page, adopted.place));
    let unnamed =
        |view: &View| (wrote.iter()).all(|adopted| view.table().place(adopted.page).is_none());
    assert!(unnamed(&before) && unnamed(&disk.store.view()));
    disk.commits += 1;
    let view = commit(&disk.store, disk.commits, with.given, &wrote, Some(&loaded));
    assert_eq!(loaded.pages(), 0);
    for adopted in &wrote {
        assert_eq!(view.table().place(adopted.page), Some(adopted.place));
    }
    // The state that was read before the load is as it was read.
    assert!(unnamed(&before));
    drop(loaded);
    Adopting {
        disk,
        with,
        merk,
        placed,
        wrote,
        view,
    }
}

/// The records of the Merk as the model has them, in the order of their
/// keys.
fn records_of(model: &Model, merk: u64) -> Records {
    let mut records: Records = (model.nodes_of(MerkAt::Loose(merk)).iter())
        .map(|node| {
            let held = &model.nodes[node];
            (held.key.clone(), held.value.clone())
        })
        .collect();
    records.sort();
    records
}

/// The Merks of these tests, each by the count of its nodes, the length
/// of its values and whether the builder says, when it places the root,
/// that every value lies in value pages of the Merk's own: one whose
/// values lie in its records; one with pages of its own that a group
/// reads whole; and one with pages of its own that is larger than a
/// group reads whole.
const MERKS: [(u64, usize, bool); 3] = [(12, 40, false), (40, 300, true), (300, 300, true)];

/// The bulk builder lays a Merk out over the load of an open store, and
/// the commit that adopts the pages of the load has the Merk: a walk
/// from the root that the builder placed passes every node that was
/// given, with its value, in pages of the load alone; the store's own
/// check holds; and an open of the store finds the same.
#[test]
fn a_merk_that_the_bulk_builder_lays_out_over_a_load_of_an_open_store_is_adopted_whole() {
    for (count, value, own) in MERKS {
        let dir = tempfile::tempdir().expect("a directory");
        let adopting = adopting(dir.path(), count, value);
        let Adopting {
            disk,
            with,
            merk,
            placed,
            wrote,
            view,
        } = adopting;
        assert_eq!(placed.own_value_pages, own, "{count} values of {value}");
        let given = records_of(&with, merk);
        assert_eq!(given.len() as u64, count);
        let (records, places) = walked(&view, placed);
        assert_eq!(records, given);
        assert_eq!(places.len() as u64, count);
        // Every record of the Merk lies in a page of the load.
        let in_the_load = |page: PageNumber| wrote.iter().any(|adopted| adopted.page == page);
        assert!(places.values().all(|place| in_the_load(place.page())));
        // Nothing names the Merk yet: a walk from the flat tree and the
        // root Merk reaches every page of the table but those of the
        // load, and with the Merk from its root it reaches all.
        let mut walk = Walk::new(&view);
        let flat_root = view.table().head().flat_root.expect("a flat tree");
        walk.flat(flat_root, &mut |_, _| ())
            .expect("the flat tree is one a reader may rely on");
        let base = disk.model.root.map(|root| disk.model.places[&root]);
        walk.merk(base.expect("a root"), disk.model.base_own, &mut |_| ())
            .expect("the pages are ones a reader may rely on");
        let mut unnamed = walk.lost(view.numbers());
        unnamed.sort();
        let of_the_load: Vec<PageNumber> = wrote.iter().map(|adopted| adopted.page).collect();
        assert_eq!(unnamed, of_the_load);
        let root = placed.root.expect("a root");
        walk.merk(root, placed.own_value_pages, &mut |_| ())
            .expect("the pages are ones a reader may rely on");
        assert_eq!(walk.lost(view.numbers()), Vec::new());
        assert_eq!(walk.unnamed_values(), 0);
        disk.store.verify().expect("the store holds");

        // An open finds the pages that the commit adopted.
        disk.store.sync_log().expect("the log is durable");
        drop(view);
        drop(disk.store);
        let store = Store::open(Arc::new(StdVfs), dir.path(), Options::default());
        let store = store.expect("the store opens");
        store.verify().expect("the store holds");
        let (records, again) = walked(&store.view(), placed);
        assert_eq!(records, given);
        assert_eq!(again, places);
    }
}

/// The maker lays a group out over a Merk that lies in adopted pages.
/// The first group names the Merk by its entry among the namespaces,
/// puts a node into it and gives another node another value; the second
/// puts it under a node of the root Merk, which hosts it from then on,
/// and changes it again. After each the pages are the model, and pages
/// of the load that no group wrote again lie where they were adopted.
///
/// What the first group says of the Merk's values is the builder's word,
/// since no row of the epoch below says anything of the Merk. Where it
/// says nothing instead, the entry of a Merk that is larger than a group
/// reads whole never says that its values lie in pages of its own,
/// though they do; a Merk that is read whole is asked anew. The same
/// holds under the host: its record says it of a Merk that is read
/// whole, and not of a larger one, whatever the entry said.
///
/// This is how the maker stands today, and the test holds it as that.
/// Two rules are still to be built: whoever adopts a load hands the
/// builder's word to the first group that names the Merk, and the record
/// of a node that comes to host a Merk takes what the entry that goes
/// said. With them, what is asserted below of the Merk of 300 nodes
/// changes: that its entry does not say it where the first group stated
/// nothing, and that the record of its host does not say it.
#[test]
fn groups_over_a_merk_in_adopted_pages_name_it_by_its_entry_and_then_by_a_host() {
    for ((count, value, own), states) in MERKS
        .into_iter()
        .flat_map(|merk| [(merk, true), (merk, false)])
    {
        let dir = tempfile::tempdir().expect("a directory");
        let adopting = adopting(dir.path(), count, value);
        let Adopting {
            mut disk,
            with,
            merk,
            placed,
            wrote,
            view,
        } = adopting;
        assert_eq!(placed.own_value_pages, own);
        let (_, places) = walked(&view, placed);
        drop(view);

        // What the store has below the first group: the nodes of the
        // Merk at their places, and no row that names the Merk.
        let named = with.loose[&merk].clone();
        disk.model = with;
        disk.model.loose.remove(&merk);
        (disk.model.places).extend(places.iter().map(|(node, place)| (*node, *place)));

        disk.group(
            |model| {
                model.loose.insert(merk, named);
                model.put(MerkAt::Loose(merk), b"m a node more", vec![0xA7; value]);
                model.put(MerkAt::Loose(merk), &key_of(3), vec![0xB3; value]);
            },
            |group| {
                let root = group.roots.iter_mut().find(|root| root.generation == merk);
                let root = root.expect("the group names the Merk");
                assert_eq!(root.kind, RootKind::Unhosted);
                assert!(root.row.is_some() && !root.own);
                root.own = states && placed.own_value_pages;
            },
        );
        // A Merk of at most 64 nodes is read whole and asked anew.
        let said = own && (states || count <= 64);
        assert_eq!(disk.model.loose[&merk].own, said, "{count} of {value}");
        disk.store.verify().expect("the store holds");

        let root = disk.group(
            |model| {
                let host = model.seek(MerkAt::Base, &[b'b', 2]).0.expect("a node");
                let hosted = model.loose.remove(&merk).expect("the Merk").merk;
                let host_node = model.nodes.get_mut(&host).expect("the host");
                host_node.hosted.push(hosted);
                model.put(
                    MerkAt::Hosted(host, 0),
                    b"m under a host",
                    vec![0xC1; value],
                );
                model.put(MerkAt::Hosted(host, 0), &key_of(5), vec![0xD5; value]);
            },
            |_| (),
        );
        assert!(disk.model.loose.is_empty());
        // The record of the host says of the Merk's values what a group
        // that reads the Merk whole finds, and nothing of a larger one:
        // what the entry said of it is not carried under the host.
        assert_eq!(disk.held(root), u64::from(own && count <= 64));
        disk.store.verify().expect("the store holds");
        // Two groups changed four nodes of the Merk: of a Merk of many
        // pages, most pages of the load lie where they were adopted.
        let view = disk.store.view();
        let stay = (wrote.iter())
            .filter(|adopted| view.table().place(adopted.page) == Some(adopted.place))
            .count();
        if count > 64 {
            assert!(stay * 2 > wrote.len(), "{stay} of {}", wrote.len());
        }
        drop(view);

        // An open finds the same.
        disk.store.sync_log().expect("the log is durable");
        let Disk { store, model, .. } = disk;
        drop(store);
        let store = Store::open(Arc::new(StdVfs), dir.path(), Options::default());
        let store = store.expect("the store opens");
        store.verify().expect("the store holds");
        let view = store.view();
        held(&view, view.table().head().flat_root, &model, root);
    }
}
