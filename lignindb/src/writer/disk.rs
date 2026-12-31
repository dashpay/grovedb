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
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use lignin_io::Vfs;
use lignin_store::v2::{CommitVersion, Counter, Error as StoreError, First, Options, Store, View};
use lignin_tree::{layer::Given, maker::lay_out};

use super::{
    lower::Made,
    over::{Epoch, Hosts, Over, TreeTypes},
    Recovered, Session, WriterError,
};

/// How many times a call of the store is made again while the store
/// answers that it is not ready and that nothing was taken.
const TRIES: usize = 4_096;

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
    /// it over leaves the pages and the session as they were.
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
        let tried = session.hand_over(&mut |given: &Given<'_>| {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| error.to_string())?;
            Err(TRIED.to_owned())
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
    pub fn would_recover(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the groups were laid out over the pages, and nothing was written";
        let tried = session.would_recover(self.epoch(), &mut |given: &Given<'_>| {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            lay_out(&view, flat_root, given).map_err(|error| error.to_string())?;
            Err(TRIED.to_owned())
        });
        match tried {
            Ok(_) => Ok(()),
            Err(WriterError::Recover(why)) if why == TRIED => Ok(()),
            Err(refused) => Err(refused),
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
    fn write_back(&self, given: &Given<'_>) -> Result<Arc<dyn Epoch>, String> {
        let said = |error: StoreError| error.to_string();
        let mut tries = 0;
        let view = loop {
            let view = self.store.view();
            let flat_root = view.table().head().flat_root;
            let mut back = ready(|| self.store.write_back()).map_err(said)?;
            let layout = lay_out(&view, flat_root, given);
            let written = layout.and_then(|layout| layout.write(&mut back));
            let made = written.and_then(|written| written.name_top(&view));
            let made = made.map_err(|error| error.to_string())?;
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
        let cut = ready(|| self.store.cut_log()).err().map(said);
        *self.uncut.lock().unwrap_or_else(PoisonError::into_inner) = cut;
        Ok(self.of(view, true))
    }
}
