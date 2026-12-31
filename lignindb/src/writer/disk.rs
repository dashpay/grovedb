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
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use lignin_io::Vfs;
use lignin_store::v2::{CommitVersion, Counter, Error as StoreError, First, Options, Store, View};
use lignin_tree::{
    layer::{Below, Generation, Given, Identity, Place},
    maker::{
        group::{Change, Group, HostingBy, RecordBy, RootKind},
        lay_out, MakeError,
    },
};

use super::{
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
/// with the node that is its root.
type HostedBy = Vec<(Generation, Option<Identity>)>;

/// What the record of a node hosts in the pages, where it lies at the
/// place: nothing for a node that has no record there.
type Kept<'a> = dyn Fn(Identity, Option<Place>) -> Result<HostedBy, String> + 'a;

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
}

impl Makes {
    fn of(given: &Given<'_>, kept: &Kept<'_>) -> Result<Self, String> {
        let mut makes = Self::default();
        for row in Group::rows(given) {
            let value = row.value.map(<[u8]>::to_vec);
            makes.rows.insert(row.key.to_vec(), value);
        }
        for root in Group::roots(given) {
            let kind = match root.kind {
                RootKind::Base => 0,
                RootKind::Unhosted => 1,
                RootKind::Dropped => 2,
            };
            let named = root.root.map(|root| root.identity);
            makes.roots.push((root.generation, kind, named));
        }
        makes.roots.sort_unstable();
        for entry in Group::entries(given) {
            let hosted = match entry.change {
                Change::Removed => Vec::new(),
                Change::Record(RecordBy {
                    hosting: HostingBy::Merks(merks),
                    ..
                }) => {
                    let root = |merk: &lignin_tree::maker::group::MerkBy| {
                        (merk.generation, merk.root.map(|root| root.identity))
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
        Ok(makes)
    }

    /// What the record of `node` hosts in the pages, where it lies at
    /// `at`: nothing for a node that has no record there.
    fn kept(below: &dyn Epoch, node: Identity, at: Option<Place>) -> Result<HostedBy, String> {
        let Some(at) = at else {
            return Ok(Vec::new());
        };
        let hosted = Below::hosted(below, node, at)?;
        let root = |merk: &lignin_tree::layer::HostedBelow| {
            (merk.generation, merk.root.map(|root| root.identity))
        };
        Ok(hosted.iter().map(root).collect())
    }

    /// In what an open that makes `opened` of the log makes other
    /// pages than the hand-over that makes `self` of the same commits,
    /// or `None` where the two make the same of the rows and the
    /// roots. A node that one of the two does not state is as its page
    /// has it.
    fn differs(&self, opened: &Self, kept: &Kept<'_>) -> Result<Option<String>, String> {
        if self.rows != opened.rows {
            let alone = |one: &Self, other: &Self| {
                let missed = |(key, value): &(&Vec<u8>, &Option<Vec<u8>>)| {
                    other.rows.get(*key) != Some(*value)
                };
                one.rows.iter().find(missed).map(|(key, _)| key.clone())
            };
            return Ok(Some(format!(
                "the flat rows are others: the hand-over alone states {:?}, and the open alone \
                 {:?}",
                alone(self, opened),
                alone(opened, self)
            )));
        }
        if self.roots != opened.roots {
            return Ok(Some(format!(
                "the roots that a row names are {:?} by the hand-over and {:?} by the open",
                self.roots, opened.roots
            )));
        }
        for node in self.hosts.keys().chain(opened.hosts.keys()) {
            let of = |one: &Self, other: &Self| match one.hosts.get(node) {
                Some(hosted) => Ok(hosted.clone()),
                None => kept(*node, other.at.get(node).copied().flatten()),
            };
            let (by_hand_over, by_open) = (of(self, opened)?, of(opened, self)?);
            if by_hand_over != by_open {
                return Ok(Some(format!(
                    "the node {node} hosts {by_hand_over:?} by the hand-over and {by_open:?} by \
                     the open"
                )));
            }
        }
        Ok(None)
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
    /// pages of this store by one write-back ([`Session::hand_over`]),
    /// cuts the log behind it, and says whether there was one to make.
    ///
    /// A write-back that the store was not ready to carry out took
    /// nothing, and is made anew. One that fails before the store hands
    /// it over leaves the pages and the session as they were. Where it
    /// fails for the group, and not for an answer of the store, a
    /// session whose commits go to a log takes no commit from then on
    /// ([`Session::stopped`]).
    pub fn hand_over(&self, session: &Session) -> Result<bool, WriterError> {
        session.hand_over(&mut |given: &Given<'_>| self.write_back(given))
    }

    /// Whether the commits of `session` since its last hand-over can be
    /// laid out as pages of this store: the group is sealed over the
    /// newest view and laid out, nothing is written, and the session is
    /// answered as by a hand-over that was refused, so it holds its
    /// commits as before ([`Session::hand_over`]). Asked after every
    /// commit, this names the commit that left a group which no
    /// hand-over takes.
    pub fn would_hand_over(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the group was laid out over the pages, and nothing was written";
        let tried = session.would_hand_over(&mut |given: &Given<'_>| {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| not_made(&error))?;
            Err(NotMade::Store(TRIED.to_owned()))
        });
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
    /// The open is held to the hand-over as well, which is tried first
    /// ([`Self::would_hand_over`]) and answers as there: what the open
    /// would make of the log has to be what the hand-over would make
    /// of the same commits, in the flat rows, in the roots that a row
    /// names, and in what each node hosts that either of them states.
    /// A commit that leaves a record which no node links, and one that
    /// moves a root under a host which its group states by a change
    /// alone, leave a group that an open takes for a whole one: it is
    /// here that they are named.
    pub fn would_recover(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the groups were laid out over the pages, and nothing was written";
        let below = self.epoch();
        let kept = |node: Identity, at: Option<Place>| Makes::kept(&*below, node, at);
        let lay = |given: &Given<'_>| -> Result<Makes, String> {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| error.to_string())?;
            Makes::of(given, &kept)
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
        let differs = match (&handed, &opened) {
            (Some(handed), Some(opened)) => handed
                .differs(opened, &kept)
                .map_err(WriterError::Recover)?,
            (None, None) => None,
            (Some(_), None) => Some("the hand-over makes pages, and the open none".to_owned()),
            (None, Some(_)) => Some("the open makes pages, and the hand-over none".to_owned()),
        };
        match differs {
            Some(why) => Err(WriterError::Recover(format!(
                "an open would not make of the log what the hand-over makes: {why}"
            ))),
            None => Ok(()),
        }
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
            (true, Some(_)) => vec![(generation(3), Some(node(8)))],
            _ => Vec::new(),
        })
    }

    /// What an open makes is held to what the hand-over makes in the
    /// flat rows, in the roots that a row names, and in what each node
    /// hosts that either of them states: a node that one of them does
    /// not state is as its page has it.
    #[test]
    fn what_an_open_makes_is_held_to_the_hand_over_in_rows_roots_and_hosts() {
        let at = Place::new(PageNumber::new(9).expect("a page"), Slot::MIN);
        let handed = || {
            let mut makes = Makes::default();
            makes.rows.insert(b"row".to_vec(), Some(b"value".to_vec()));
            makes.roots.push((generation(1), 0, Some(node(2))));
            makes
                .hosts
                .insert(node(7), vec![(generation(3), Some(node(8)))]);
            makes.at.insert(node(7), Some(at));
            makes
        };
        let differs = |opened: &Makes| handed().differs(opened, &kept).expect("no read fails");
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
            .insert(node(7), vec![(generation(3), Some(node(9)))]);
        assert!(differs(&hosts).is_some_and(|why| why.contains("hosts")));
        // A host that the hand-over states with another root than its
        // page has, and that the open does not state.
        let mut moved = handed();
        moved
            .hosts
            .insert(node(7), vec![(generation(3), Some(node(9)))]);
        let differs = moved.differs(&unstated, &kept).expect("no read fails");
        assert!(differs.is_some_and(|why| why.contains("hosts")));
    }
}
