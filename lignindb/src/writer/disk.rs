//! A page store on disk under a session: the group of each commit of
//! the session is appended to the store's log before anything of the
//! commit is kept or published, the commits are made into pages of the
//! store by a write-back, and the session reads those pages from then
//! on.
//!
//! The store is the page store of the new design
//! (`lignin_store::v2`). One write-back is made at a time, by the
//! thread that hands over, which holds the lock that a commit holds
//! ([`Session::hand_over`]): no commit runs beside it.
//!
//! **What is durable.** An append makes nothing durable, and neither
//! does a commit of the session: [`DiskPages::sync`] makes every commit
//! durable that has happened. A write-back is durable when the store
//! has handed it over, and the log is cut behind it, up to what its
//! record covers.
//!
//! **What a call that fails leaves.** A group that the log does not
//! take leaves the store as it was, and its commit has not happened. A
//! write-back that fails before the store hands it over leaves the
//! pages and the session as they were: the commits stay to be handed
//! over. A cut of the log that fails behind a hand-over leaves the
//! pages handed over and the log longer than it has to be: it is said
//! by [`DiskPages::uncut`], and the next hand-over cuts.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use lignin_io::Vfs;
use lignin_store::v2::{CommitVersion, Counter, Error as StoreError, First, Options, Store, View};
use lignin_tree::{
    layer::{Below, Generation, Given, Handle, Identity, Place},
    maker::{
        group::{Change, EntryBy, Group, HostingBy, RecordBy, RootKind},
        lay_out, MakeError,
    },
};

use super::{
    base::Base,
    fault::{planted, Fault},
    lower::Made,
    over::{Epoch, Hosts, Over, TreeTypes},
    session::NotMade,
    Recovered, Session, WriterError,
};

/// What the maker stopped at, as a hand-over is answered: an answer of
/// the store says nothing of the group, and every other is of it.
fn not_made(error: &MakeError) -> NotMade {
    match error {
        MakeError::Store(_) => NotMade::Store(error.to_string()),
        _ => NotMade::Group(error.to_string()),
    }
}

/// How many times a call of the store is made again while the store
/// answers that it is not ready and that nothing was taken.
const TRIES: usize = 4_096;

/// The Merks that a node hosts, by position: each by its generation,
/// with its tree type as the one byte of it and the node that is its
/// root.
type HostedBy = Vec<(Generation, u8, Option<Identity>)>;

/// What the record of a node hosts in the pages, where it lies at the
/// place: nothing for a node that has no record there.
type Kept<'a> = dyn Fn(Identity, Option<Place>) -> Result<HostedBy, String> + 'a;

/// A node as a link, a hosted root or a root names it: with the place
/// of its record in the pages, where it has one.
type Named = (Identity, Option<Place>);

/// What the pages hold under a node: the children that its record
/// links, and the Merks that the node hosts with their roots.
#[derive(Debug, Default)]
struct Under {
    children: Vec<Named>,
    merks: Vec<(Generation, Option<Named>)>,
}

/// [`Under`] of a node whose record lies at the place: nothing for a
/// node that has no record there.
type AskedUnder<'a> = dyn Fn(Identity, Option<Place>) -> Result<Under, String> + 'a;

/// The code of a drop record among the roots of [`Makes`].
const DROPPED: u8 = 2;

/// What a group that is given to the maker makes of the flat rows and
/// of the roots of the Merks: what the dry run of an open holds that
/// open to, against the hand-over of the same commits
/// ([`DiskPages::would_recover`]).
#[derive(Debug, Default)]
struct Makes {
    /// Each flat row that the group states, with its value, and with
    /// none where the group removes it.
    rows: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// The roots that the group names by a row: of the root Merk, of a
    /// Merk that no element hosts and of one that is dropped, in the
    /// order of the generations.
    roots: Vec<(Generation, u8, Option<Identity>)>,
    /// What each node that the group states hosts once the group is
    /// made. A node whose record keeps what its cell hosts is read
    /// there.
    hosts: BTreeMap<Identity, HostedBy>,
    /// Where the record of each of those nodes lies in the pages.
    at: BTreeMap<Identity, Option<Place>>,
    /// The nodes that a drop record of the group takes
    /// ([`Self::take`]).
    taken: BTreeSet<Identity>,
    /// The Merks that a drop record of the group takes: each that one
    /// drops, and each that a node of [`Self::taken`] hosts.
    taken_merks: BTreeSet<Generation>,
    /// The nodes that the group states as gone, each with its Merk.
    removed: BTreeMap<Identity, Generation>,
}

impl Makes {
    fn of(given: &Given<'_>, kept: &Kept<'_>, under: &AskedUnder<'_>) -> Result<Self, String> {
        let mut makes = Self::default();
        for row in Group::rows(given) {
            let value = row.value.map(<[u8]>::to_vec);
            makes.rows.insert(row.key.to_vec(), value);
        }
        for root in Group::roots(given) {
            let kind = match root.kind {
                RootKind::Base => 0,
                RootKind::Unhosted => 1,
                RootKind::Dropped => DROPPED,
            };
            let named = root.root.map(|root| root.identity);
            makes.roots.push((root.generation, kind, named));
        }
        makes.roots.sort_unstable();
        for entry in Group::entries(given) {
            let hosted = match entry.change {
                Change::Removed => {
                    makes.removed.insert(entry.identity, entry.generation);
                    Vec::new()
                }
                Change::Record(RecordBy {
                    hosting: HostingBy::Merks(merks),
                    ..
                }) => {
                    let root = |merk: &lignin_tree::maker::group::MerkBy| {
                        let root = merk.root.map(|root| root.identity);
                        (merk.generation, merk.tree_type, root)
                    };
                    merks.iter().map(root).collect()
                }
                Change::Record(RecordBy {
                    hosting: HostingBy::Nothing | HostingBy::Under,
                    ..
                }) => Vec::new(),
                Change::Record(RecordBy {
                    hosting: HostingBy::Kept,
                    ..
                })
                | Change::Hashes { .. } => kept(entry.identity, entry.at)?,
            };
            makes.hosts.insert(entry.identity, hosted);
            makes.at.insert(entry.identity, entry.at);
        }
        makes.take(given, under)?;
        Ok(makes)
    }

    /// Says what the drop records of the group take. The walk from the
    /// root of each goes through the entries of the group, by their
    /// links and by the roots of the Merks that they host, and from a
    /// node on that the group does not state as the pages have it. An
    /// entry that says its node is gone ends the walk there.
    fn take(&mut self, given: &Given<'_>, under: &AskedUnder<'_>) -> Result<(), String> {
        let mut ahead: Vec<Named> = Vec::new();
        for root in Group::roots(given) {
            if root.kind == RootKind::Dropped {
                self.taken_merks.insert(root.generation);
                ahead.extend(root.root.map(|root| (root.identity, root.at)));
            }
        }
        while let Some((node, at)) = ahead.pop() {
            if !self.taken.insert(node) {
                continue;
            }
            let (place, record) = match Group::entry(given, node) {
                Some(EntryBy {
                    change: Change::Removed,
                    ..
                }) => continue,
                Some(EntryBy {
                    at,
                    change: Change::Record(record),
                    ..
                }) => (at, Some(record)),
                Some(EntryBy {
                    at,
                    change: Change::Hashes { .. },
                    ..
                }) => (at, None),
                None => (at, None),
            };
            let below = match record {
                Some(record) => {
                    let links = [record.left, record.right].into_iter().flatten();
                    let children = links.map(|link| (link.child.identity, link.child.at));
                    let merks = match record.hosting {
                        HostingBy::Merks(merks) => {
                            let root = |merk: &lignin_tree::maker::group::MerkBy| {
                                let root = merk.root.map(|root| (root.identity, root.at));
                                (merk.generation, root)
                            };
                            merks.iter().map(root).collect()
                        }
                        HostingBy::Kept => under(node, place)?.merks,
                        HostingBy::Nothing | HostingBy::Under => Vec::new(),
                    };
                    Under {
                        children: children.collect(),
                        merks,
                    }
                }
                None => under(node, place)?,
            };
            ahead.extend(below.children);
            for (generation, root) in below.merks {
                self.taken_merks.insert(generation);
                ahead.extend(root);
            }
        }
        Ok(())
    }

    /// What the pages hold under `node`, where its record lies at
    /// `at`: nothing for a node that has no record there.
    fn under(below: &dyn Epoch, node: Identity, at: Option<Place>) -> Result<Under, String> {
        let Some(place) = at else {
            return Ok(Under::default());
        };
        let Some(record) = Base::at(below, Handle::at(node, place))? else {
            return Ok(Under::default());
        };
        let links = [&record.left, &record.right].into_iter().flatten();
        let children = links.filter_map(|link| Some((link.child?, link.hint)));
        let hosted = Below::hosted(below, node, place)?;
        let root = |merk: &lignin_tree::layer::HostedBelow| {
            let root = merk.root.map(|root| (root.identity, root.at));
            (merk.generation, root)
        };
        Ok(Under {
            children: children.collect(),
            merks: hosted.iter().map(root).collect(),
        })
    }

    /// What the record of `node` hosts in the pages, where it lies at
    /// `at`: nothing for a node that has no record there.
    fn kept(below: &dyn Epoch, node: Identity, at: Option<Place>) -> Result<HostedBy, String> {
        let Some(at) = at else {
            return Ok(Vec::new());
        };
        let hosted = Below::hosted(below, node, at)?;
        let root = |merk: &lignin_tree::layer::HostedBelow| {
            let root = merk.root.map(|root| root.identity);
            (merk.generation, merk.tree_type, root)
        };
        Ok(hosted.iter().map(root).collect())
    }

    /// In what an open that makes `opened` of the log makes other
    /// pages than the hand-over that makes `self` of the same commits,
    /// and how many differences were left out as lying under a drop.
    ///
    /// **What lies under a drop is not held to the hand-over.** A node
    /// that a drop record of the group takes for both of them, each by
    /// its own walk ([`Self::take`]), is compared in nothing: the
    /// hand-over lets go of what the commits stated of a Merk below a
    /// dropped one where its walk does not come to it, and leaves the
    /// pages there as they were, and an open writes what the log
    /// states of it. No reader comes below a drop, and the drop takes
    /// either. A node that only one of them has under a drop is held as
    /// any other.
    ///
    /// So of a tree that a commit deleted below a tree which a later
    /// commit deletes: the hand-over lets the removal of its element
    /// leave and withholds its drop record, and an open keeps both. A
    /// node that one of them states as gone lies under a drop for that
    /// one where a drop takes its Merk. A drop record that only one of
    /// them states is left out where the other comes to its Merk from
    /// a drop record of its own, and named everywhere else.
    /// or `None` where the two make the same of the rows and the
    /// roots. A node that one of the two does not state is as its page
    /// has it.
    fn differs(&self, opened: &Self, kept: &Kept<'_>) -> Result<(Option<String>, u64), String> {
        let mut spared = 0;
        if self.rows != opened.rows {
            let alone = |one: &Self, other: &Self| {
                let missed = |(key, value): &(&Vec<u8>, &Option<Vec<u8>>)| {
                    other.rows.get(*key) != Some(*value)
                };
                one.rows.iter().find(missed).map(|(key, _)| key.clone())
            };
            let why = format!(
                "the flat rows are others: the hand-over alone states {:?}, and the open alone \
                 {:?}",
                alone(self, opened),
                alone(opened, self)
            );
            return Ok((Some(why), spared));
        }
        if self.roots != opened.roots {
            // A drop record that one of them alone states, of a Merk
            // that the other comes to from a drop record of its own.
            let withheld = |one: &Self, other: &Self| {
                let alone = one.roots.iter().filter(|root| !other.roots.contains(root));
                let (mut left_out, mut named) = (0, false);
                for (generation, kind, _) in alone {
                    let stated = other.roots.iter().any(|(known, ..)| known == generation);
                    match *kind == DROPPED && !stated && other.taken_merks.contains(generation) {
                        true => left_out += 1,
                        false => named = true,
                    }
                }
                (left_out, named)
            };
            let (by_hand_over, by_open) = (withheld(self, opened), withheld(opened, self));
            if by_hand_over.1 || by_open.1 {
                let why = format!(
                    "the roots that a row names are {:?} by the hand-over and {:?} by the open",
                    self.roots, opened.roots
                );
                return Ok((Some(why), spared));
            }
            spared += by_hand_over.0 + by_open.0;
        }
        let nodes: BTreeSet<Identity> =
            (self.hosts.keys().chain(opened.hosts.keys()).copied()).collect();
        for node in &nodes {
            let of = |one: &Self, other: &Self| match one.hosts.get(node) {
                Some(hosted) => Ok(hosted.clone()),
                None => kept(*node, other.at.get(node).copied().flatten()),
            };
            let (by_hand_over, by_open) = (of(self, opened)?, of(opened, self)?);
            if by_hand_over == by_open {
                continue;
            }
            let under_a_drop = |one: &Self| {
                let gone = one.removed.get(node);
                one.taken.contains(node) || gone.is_some_and(|merk| one.taken_merks.contains(merk))
            };
            if under_a_drop(self) && under_a_drop(opened) {
                spared += 1;
                continue;
            }
            let why = format!(
                "the node {node} hosts {by_hand_over:?} by the hand-over and {by_open:?} by the \
                 open"
            );
            return Ok((Some(why), spared));
        }
        Ok((None, spared))
    }
}

/// A page store on disk, with the hashes that `M` makes and the hosts
/// that the callers of its session tell.
pub struct DiskPages<M> {
    store: Store,
    made: Arc<M>,
    /// The hosts that the newest epoch was told.
    hosts: Mutex<Arc<Hosts>>,
    no_tree_type: Option<u8>,
    types: Option<Arc<dyn TreeTypes>>,
    /// Why the log was not cut behind the last hand-over, where it was
    /// not.
    uncut: Mutex<Option<String>>,
    /// How often the dry run of an open left out what lies under a
    /// drop ([`Self::spared_under_a_drop`]).
    spared: [AtomicU64; 2],
    /// How many dry runs of an open were asked for
    /// ([`Self::dry_runs`]).
    dry_runs: AtomicU64,
}

impl<M> std::fmt::Debug for DiskPages<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskPages").finish_non_exhaustive()
    }
}

/// What the pages of a store that was made or opened begin with.
#[derive(Debug, Clone)]
pub struct Begun {
    /// The identity counter of the last commit.
    pub counter: Counter,
    /// The identity counter that the pages cover: that of the last
    /// commit that they hold.
    pub covers: Counter,
    /// The version of the last commit.
    pub version: u64,
    /// The version of the last commit that the pages hold: every commit
    /// above it is a group of [`Self::outstanding`].
    pub covered: u64,
    /// The groups of the commits that no write-back covers, one behind
    /// the other in the order of the commits, as the open read them
    /// from the log: none for a store that was made.
    pub outstanding: Vec<u8>,
}

/// Makes `call` again while the store answers that it is not ready and
/// that nothing was taken, [`TRIES`] times at most.
fn ready<T>(mut call: impl FnMut() -> Result<T, StoreError>) -> Result<T, StoreError> {
    let mut answer = call();
    for _ in 0..TRIES {
        if !matches!(answer, Err(StoreError::NotReady { .. })) {
            break;
        }
        std::thread::yield_now();
        answer = call();
    }
    answer
}

impl<M: Made + Send + Sync + 'static> DiskPages<M> {
    /// Makes a store in `dir`, which holds nothing, and its pages: they
    /// begin with none.
    pub fn make(vfs: Arc<dyn Vfs>, dir: &Path, made: M) -> Result<(Self, Begun), StoreError> {
        let making = Store::make(vfs, dir, Options::default())?;
        let first = First {
            covers: CommitVersion::EMPTY,
            counter: Counter::NONE,
            flat_root: None,
        };
        Self::begun(making.finish(first)?, made)
    }

    /// Opens the store in `dir` and its pages. The open is the store's
    /// recovery: what it read of the log above its pages is given back
    /// as [`Begun::outstanding`].
    pub fn open(vfs: Arc<dyn Vfs>, dir: &Path, made: M) -> Result<(Self, Begun), StoreError> {
        Self::begun(Store::open(vfs, dir, Options::default())?, made)
    }

    fn begun(store: Store, made: M) -> Result<(Self, Begun), StoreError> {
        let head = store.view().table().head();
        let begun = Begun {
            counter: store.counter(),
            covers: head.counter,
            version: store.versions().0.get(),
            covered: head.covers.get(),
            outstanding: store.take_replayed().unwrap_or_default(),
        };
        Ok((Self::new(store, made), begun))
    }

    /// The pages of `store`.
    pub fn new(store: Store, made: M) -> Self {
        Self {
            store,
            made: Arc::new(made),
            hosts: Mutex::default(),
            no_tree_type: None,
            types: None,
            uncut: Mutex::default(),
            spared: [AtomicU64::new(0), AtomicU64::new(0)],
            dry_runs: AtomicU64::new(0),
        }
    }

    /// The store, told what the caller of its session knows of the tree
    /// types ([`Session::with_tree_types`]).
    #[must_use]
    pub fn with_tree_types(mut self, types: Arc<dyn TreeTypes>) -> Self {
        self.types = Some(types);
        self
    }

    /// The store, told the byte that stands for no tree type
    /// ([`Session::with_no_tree_type`]).
    #[must_use]
    pub const fn naming_no_tree_type(mut self, byte: u8) -> Self {
        self.no_tree_type = Some(byte);
        self
    }

    /// The store underneath.
    pub const fn store(&self) -> &Store {
        &self.store
    }

    /// The epoch that `view` is. With `next` it is one that a hand-over
    /// made: it begins with what the epoch before was told of the
    /// hosts, and is told from there on by itself.
    fn of(&self, view: View, next: bool) -> Arc<dyn Epoch> {
        let hosts = {
            let mut newest = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            if next {
                *newest = Arc::new(newest.for_the_next_epoch());
            }
            Arc::clone(&newest)
        };
        let flat_root = view.table().head().flat_root;
        let over = Over::new(view, flat_root, Arc::clone(&self.made), hosts);
        let over = over.naming_no_tree_type(self.no_tree_type);
        Arc::new(over.with_tree_types(self.types.clone()))
    }

    /// The pages as they are now: what a session is made over
    /// ([`Session::over_pages`]).
    pub fn epoch(&self) -> Arc<dyn Epoch> {
        self.of(self.store.view(), false)
    }

    /// How many pages the store holds.
    pub fn len(&self) -> usize {
        self.store.view().table().len()
    }

    /// Whether the store holds no page.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the group of one commit to the store's log
    /// ([`Session::logging_to`]). Nothing is made durable by it. Where
    /// the log has no file that takes a group, the log is cut, which
    /// makes one, and the group is appended then.
    pub fn append(&self, group: &[u8]) -> Result<(), StoreError> {
        match ready(|| self.store.commit(group, None)) {
            Err(StoreError::NoFileReady) => {
                ready(|| self.store.cut_log())?;
                ready(|| self.store.commit(group, None)).map(|_| ())
            }
            appended => appended.map(|_| ()),
        }
    }

    /// Makes every commit durable that has happened, and answers the
    /// version of the last.
    pub fn sync(&self) -> Result<u64, StoreError> {
        self.store.sync_log().map(CommitVersion::get)
    }

    /// Why the log was not cut behind the last hand-over, where it was
    /// not: the pages were handed over all the same.
    pub fn uncut(&self) -> Option<String> {
        self.uncut
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes the commits of `session` since its last hand-over into
    /// pages of this store by one write-back, cuts the log behind it,
    /// and says whether there was one to make. The pages are made as
    /// an open of this store would make them of the log
    /// ([`Session::hand_over_as_opened`]): of the groups and the pages
    /// alone.
    ///
    /// A write-back that the store was not ready to carry out took
    /// nothing, and is made anew. One that fails before the store hands
    /// it over leaves the pages and the session as they were. Where it
    /// fails for the group, and not for an answer of the store, a
    /// session whose commits go to a log takes no commit from then on
    /// ([`Session::stopped`]).
    pub fn hand_over(&self, session: &Session) -> Result<bool, WriterError> {
        let make = &mut |given: &Given<'_>| self.write_back(given);
        session.hand_over_as_opened(self.epoch(), make)
    }

    /// Whether the commits of `session` since its last hand-over can be
    /// laid out as pages of this store: the group is made as the
    /// hand-over makes it ([`Self::hand_over`]) and laid out, nothing
    /// is written, and the session is answered as by a hand-over that
    /// was refused, so it holds its commits as before. Asked after
    /// every commit, this names the commit that left a group which no
    /// hand-over takes.
    pub fn would_hand_over(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the group was laid out over the pages, and nothing was written";
        let make = &mut |given: &Given<'_>| {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| not_made(&error))?;
            Err(NotMade::Store(TRIED.to_owned()))
        };
        let tried = session.would_hand_over_as_opened(self.epoch(), make);
        match tried {
            Ok(_) => Ok(()),
            Err(WriterError::HandOver(why)) if why == TRIED => Ok(()),
            Err(refused) => Err(refused),
        }
    }

    /// Whether an open of this store would make the commits of
    /// `session` since its last hand-over into pages, were the store
    /// closed or cut off now with their groups in its log
    /// ([`Session::would_recover`]): the groups are laid over the pages
    /// as an open lays them, sealed and laid out, and nothing is
    /// written. Asked after every commit, this names the commit that
    /// left a log which no open takes.
    ///
    /// The open is held to the views of the session as well, which are
    /// tried first ([`Session::would_hand_over`]) and answer as there:
    /// what the open would make of the log has to be what the views
    /// make of the same commits, in the flat rows, in the roots that a
    /// row names, and in what each node hosts that either of them
    /// states: each Merk with its tree type and its root.
    /// A commit that leaves a record which no node links, and one that
    /// moves a root under a host which its group states by a change
    /// alone, leave a group that an open takes for a whole one: it is
    /// here that they are named.
    ///
    /// What a drop record of the group takes for both is held to
    /// nothing: under a drop the views let go of what their walk does
    /// not come to, and an open lays every record of the log
    /// ([`Self::spared_under_a_drop`]).
    pub fn would_recover(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the groups were laid out over the pages, and nothing was written";
        self.dry_runs.fetch_add(1, Ordering::Relaxed);
        let below = self.epoch();
        let kept = |node: Identity, at: Option<Place>| Makes::kept(&*below, node, at);
        let under = |node: Identity, at: Option<Place>| Makes::under(&*below, node, at);
        let lay = |given: &Given<'_>| -> Result<Makes, String> {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| error.to_string())?;
            Makes::of(given, &kept, &under)
        };
        let mut handed = None;
        let tried = session.would_hand_over(&mut |given: &Given<'_>| {
            handed = Some(lay(given).map_err(NotMade::Group)?);
            Err(NotMade::Store(TRIED.to_owned()))
        });
        match tried {
            Ok(_) => {}
            Err(WriterError::HandOver(why)) if why == TRIED => {}
            Err(refused) => return Err(refused),
        }
        let mut opened = None;
        let tried = session.would_recover(self.epoch(), &mut |given: &Given<'_>| {
            opened = Some(lay(given).map_err(NotMade::Group)?);
            Err(NotMade::Store(TRIED.to_owned()))
        });
        match tried {
            Ok(_) => {}
            Err(WriterError::Recover(why)) if why == TRIED => {}
            Err(refused) => return Err(refused),
        }
        if let Some(handed) = &mut handed
            && planted(Fault::UnderADropForTheOpenAlone)
        {
            handed.taken.clear();
            handed.taken_merks.clear();
        }
        if let Some(opened) = &mut opened
            && planted(Fault::DropLeftOutOfTheOpen)
        {
            opened.roots.retain(|(_, kind, _)| *kind != DROPPED);
            opened.taken.clear();
            opened.taken_merks.clear();
        }
        let (differs, spared) = match (&handed, &opened) {
            (Some(handed), Some(opened)) => handed
                .differs(opened, &kept)
                .map_err(WriterError::Recover)?,
            (None, None) => (None, 0),
            (Some(_), None) => {
                let why = "the hand-over makes pages, and the open none";
                (Some(why.to_owned()), 0)
            }
            (None, Some(_)) => {
                let why = "the open makes pages, and the hand-over none";
                (Some(why.to_owned()), 0)
            }
        };
        match differs {
            Some(why) => Err(WriterError::Recover(format!(
                "an open would not make of the log what the hand-over makes: {why}"
            ))),
            None => {
                if spared > 0 {
                    self.spared[0].fetch_add(1, Ordering::Relaxed);
                    self.spared[1].fetch_add(spared, Ordering::Relaxed);
                }
                Ok(())
            }
        }
    }

    /// How often [`Self::would_recover`] left out what lies under a
    /// drop: the dry runs that passed with a difference left out, and
    /// the differences that they left out, each a node that hosts
    /// otherwise or a drop record that one of the two alone states.
    pub fn spared_under_a_drop(&self) -> [u64; 2] {
        [&self.spared[0], &self.spared[1]].map(|count| count.load(Ordering::Relaxed))
    }

    /// How many times [`Self::would_recover`] was asked.
    pub fn dry_runs(&self) -> u64 {
        self.dry_runs.load(Ordering::Relaxed)
    }

    /// Makes the commits that the open of this store read from its log
    /// into pages, before `session` is read or written
    /// ([`Session::recover`]): `begun` is what the open gave. The log
    /// is cut behind the write-back, as behind any.
    pub fn recover(&self, session: &Session, begun: &Begun) -> Result<Recovered, WriterError> {
        let make = &mut |given: &Given<'_>| self.write_back(given);
        session.recover(begun.covered, &begun.outstanding, make)
    }

    /// One write-back of the group `given`, and the epoch of the pages
    /// that it made.
    fn write_back(&self, given: &Given<'_>) -> Result<Arc<dyn Epoch>, NotMade> {
        let said = |error: StoreError| NotMade::Store(error.to_string());
        let mut tries = 0;
        let view = loop {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            let mut back = ready(|| self.store.write_back()).map_err(said)?;
            let layout = lay_out(&view, flat_root, given);
            let written = layout.and_then(|layout| layout.write(&mut back));
            let made = written.and_then(|written| written.name_top(&view));
            let made = made.map_err(|error| not_made(&error))?;
            match back.carry_out(made.back()) {
                Err(StoreError::NotReady { .. }) if tries < TRIES => {
                    tries += 1;
                    std::thread::yield_now();
                }
                carried => break carried.map_err(said)?.hand_over().map_err(said)?,
            }
        };
        // The pages are the store's from here on, whatever the cut
        // answers.
        let cut = ready(|| self.store.cut_log()).err();
        let cut = cut.map(|error| error.to_string());
        *self.uncut.lock().unwrap_or_else(PoisonError::into_inner) = cut;
        Ok(self.of(view, true))
    }
}

#[cfg(test)]
mod makes {
    use lignin_format::v2::{PageNumber, Slot};
    use lignin_tree::layer::{Generation, Identity, Place};

    use super::{HostedBy, Makes};

    fn generation(number: u64) -> Generation {
        Generation::new(number).expect("a generation")
    }

    fn node(number: u64) -> Identity {
        Identity::new(number).expect("an identity")
    }

    /// The record of the node 7 hosts the Merk 3 with the root 8 in
    /// the pages, and no other node hosts one.
    fn kept(of: Identity, at: Option<Place>) -> Result<HostedBy, String> {
        Ok(match (of == node(7), at) {
            (true, Some(_)) => vec![(generation(3), 0, Some(node(8)))],
            _ => Vec::new(),
        })
    }

    /// What an open makes is held to what the hand-over makes in the
    /// flat rows, in the roots that a row names, and in what each node
    /// hosts that either of them states, each Merk with its tree type
    /// and its root: a node that one of them does not state is as its
    /// page has it.
    #[test]
    fn what_an_open_makes_is_held_to_the_hand_over_in_rows_roots_and_hosts() {
        let at = Place::new(PageNumber::new(9).expect("a page"), Slot::MIN);
        let handed = || {
            let mut makes = Makes::default();
            makes.rows.insert(b"row".to_vec(), Some(b"value".to_vec()));
            makes.roots.push((generation(1), 0, Some(node(2))));
            makes
                .hosts
                .insert(node(7), vec![(generation(3), 0, Some(node(8)))]);
            makes.at.insert(node(7), Some(at));
            makes
        };
        let differs = |opened: &Makes| {
            let (differs, spared) = handed().differs(opened, &kept).expect("no read fails");
            assert_eq!(spared, 0, "nothing lies under a drop");
            differs
        };
        assert_eq!(differs(&handed()), None);
        // The open does not state the host: its page says the same.
        let mut unstated = handed();
        unstated.hosts.clear();
        unstated.at.clear();
        assert_eq!(differs(&unstated), None);
        let mut rows = handed();
        rows.rows.clear();
        assert!(differs(&rows).is_some_and(|why| why.contains("the flat rows are others")));
        let mut roots = handed();
        roots.roots[0].2 = Some(node(9));
        assert!(differs(&roots).is_some_and(|why| why.contains("the roots that a row names")));
        let mut hosts = handed();
        hosts
            .hosts
            .insert(node(7), vec![(generation(3), 0, Some(node(9)))]);
        assert!(differs(&hosts).is_some_and(|why| why.contains("hosts")));
        // The same Merk with the same root, as a tree of another type.
        let mut typed = handed();
        typed
            .hosts
            .insert(node(7), vec![(generation(3), 4, Some(node(8)))]);
        assert!(differs(&typed).is_some_and(|why| why.contains("hosts")));
        // A host that the hand-over states with another root than its
        // page has, or with another tree type of its Merk, and that
        // the open does not state.
        for (kind, root) in [(0, 9), (4, 8)] {
            let mut moved = handed();
            moved
                .hosts
                .insert(node(7), vec![(generation(3), kind, Some(node(root)))]);
            let (differs, _) = moved.differs(&unstated, &kept).expect("no read fails");
            assert!(differs.is_some_and(|why| why.contains("hosts")));
        }
    }

    /// What a drop record takes for the hand-over and for the open is
    /// compared in nothing, and counted where it differs. A node that
    /// only one of them has under a drop is held as any other.
    #[test]
    fn a_node_is_left_out_only_where_a_drop_takes_it_for_both() {
        let at = Place::new(PageNumber::new(9).expect("a page"), Slot::MIN);
        // The hand-over does not state the host, whose page names the
        // root 8; the open states it with the root 9.
        let handed = |taken: bool| {
            let mut makes = Makes::default();
            makes
                .roots
                .push((generation(1), super::DROPPED, Some(node(2))));
            makes.taken.extend(taken.then(|| node(7)));
            makes
        };
        let opened = |taken: bool| {
            let mut makes = handed(taken);
            makes
                .hosts
                .insert(node(7), vec![(generation(3), 0, Some(node(9)))]);
            makes.at.insert(node(7), Some(at));
            makes
        };
        let differs = |handed: &Makes, opened: &Makes| {
            let (differs, spared) = handed.differs(opened, &kept).expect("no read fails");
            (differs.is_some_and(|why| why.contains("hosts")), spared)
        };
        assert_eq!(differs(&handed(true), &opened(true)), (false, 1));
        assert_eq!(differs(&handed(false), &opened(true)), (true, 0));
        assert_eq!(differs(&handed(true), &opened(false)), (true, 0));
        assert_eq!(differs(&handed(false), &opened(false)), (true, 0));
        // The open states the host as gone: it lies under a drop for
        // the open where a drop takes its Merk, and nowhere else.
        let gone = |merk: u64, taken: bool| {
            let mut makes = handed(false);
            makes.hosts.insert(node(7), Vec::new());
            makes.at.insert(node(7), Some(at));
            makes.removed.insert(node(7), generation(merk));
            makes.taken_merks.extend(taken.then(|| generation(5)));
            makes
        };
        assert_eq!(differs(&handed(true), &gone(5, true)), (false, 1));
        assert_eq!(differs(&handed(true), &gone(5, false)), (true, 0));
        assert_eq!(differs(&handed(true), &gone(6, true)), (true, 0));
        assert_eq!(differs(&handed(false), &gone(5, true)), (true, 0));
    }

    /// A drop record that only one of them states is left out where
    /// the other comes to its Merk from a drop record of its own, and
    /// named where it does not, where it states another root of the
    /// Merk, and where the record is no drop.
    #[test]
    fn a_drop_record_of_one_alone_is_left_out_only_under_a_drop_of_the_other() {
        let outer = (generation(1), super::DROPPED, Some(node(2)));
        let inner = (generation(4), super::DROPPED, Some(node(5)));
        // The hand-over withholds the inner drop record: its walk from
        // the outer one comes to that Merk or does not.
        let handed = |comes: bool| {
            let mut makes = Makes::default();
            makes.roots.push(outer);
            makes.taken_merks.insert(generation(1));
            makes.taken_merks.extend(comes.then(|| generation(4)));
            makes
        };
        let mut opened = Makes::default();
        opened.roots.extend([outer, inner]);
        opened.taken_merks.extend([generation(1), generation(4)]);
        let differs = |handed: &Makes, opened: &Makes| {
            let (differs, spared) = handed.differs(opened, &kept).expect("no read fails");
            (differs.is_some_and(|why| why.contains("the roots")), spared)
        };
        assert_eq!(differs(&handed(true), &opened), (false, 1));
        assert_eq!(differs(&opened, &handed(true)), (false, 1));
        assert_eq!(differs(&handed(false), &opened), (true, 0));
        // A drop record that the other has none of at all, and no drop
        // to come to its Merk from.
        assert_eq!(differs(&handed(true), &Makes::default()), (true, 0));
        // Another root of the same dropped Merk.
        let mut other = handed(true);
        other
            .roots
            .push((generation(4), super::DROPPED, Some(node(6))));
        assert_eq!(differs(&other, &opened), (true, 0));
        // A root that is no drop.
        let mut live = handed(true);
        live.roots.push((generation(4), 1, Some(node(5))));
        let mut unhosted = handed(true);
        unhosted.taken_merks.insert(generation(4));
        assert_eq!(differs(&live, &unhosted), (true, 0));
    }
}
