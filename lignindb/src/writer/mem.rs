//! A page store in memory under a session: the commits of the session
//! are made into pages of it, and the session reads those pages from
//! then on.
//!
//! Nothing here is durable. The store is the maker's own
//! (`lignin_tree::maker::mem`), which takes a write-back as the page
//! store does and checks it in the same way; an epoch of it is a copy
//! of its table, and a write-back is made in a copy that takes the
//! store's place once it is carried out, so a hand-over costs by the
//! size of the store. It is for tests and for measuring what the writer
//! and the maker do.

use std::sync::{Arc, Mutex, PoisonError};

use lignin_tree::{
    layer::Given,
    maker::{lay_out, mem::MemStore},
};

use super::{
    fault::{planted, Fault},
    lower::Made,
    over::{Epoch, Hosts, Over, TreeTypes},
    session::NotMade,
    Session, WriterError,
};

/// A page store in memory, with the hashes that `M` makes and the hosts
/// that the callers of its session tell.
pub struct MemPages<M> {
    store: Mutex<MemStore>,
    made: Arc<M>,
    /// The hosts that the newest epoch was told.
    hosts: Mutex<Arc<Hosts>>,
    no_tree_type: Option<u8>,
    types: Option<Arc<dyn TreeTypes>>,
    /// Whether the next write-back fails once its pages are written,
    /// before the store takes it.
    #[cfg(test)]
    refused: std::sync::atomic::AtomicBool,
}

impl<M> std::fmt::Debug for MemPages<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemPages").finish_non_exhaustive()
    }
}

impl<M: Made + Send + Sync + 'static> MemPages<M> {
    /// A store with no page.
    pub fn new(made: M) -> Self {
        Self {
            store: Mutex::default(),
            made: Arc::new(made),
            hosts: Mutex::default(),
            no_tree_type: None,
            types: None,
            #[cfg(test)]
            refused: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Has the next write-back fail once the maker has written its
    /// pages, before the store takes it.
    #[cfg(test)]
    pub(super) fn refuse_the_next_write_back(&self) {
        (self.refused).store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The store, told what the caller of its session knows of the tree
    /// types ([`Session::with_tree_types`]).
    #[must_use]
    pub fn with_tree_types(mut self, types: Arc<dyn TreeTypes>) -> Self {
        self.types = Some(types);
        self
    }

    /// The store, told the byte that stands for no tree type: a Merk
    /// that its pages name with the byte is answered with no bytes
    /// ([`Session::with_no_tree_type`]).
    #[must_use]
    pub const fn naming_no_tree_type(mut self, byte: u8) -> Self {
        self.no_tree_type = Some(byte);
        self
    }

    /// The epoch that `store` is. With `next` it is one that a
    /// hand-over made: it begins with what the epoch before was told of
    /// the hosts, and is told from there on by itself.
    fn of(&self, store: &MemStore, next: bool) -> Arc<dyn Epoch> {
        let hosts = {
            let mut newest = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
            if next {
                *newest = Arc::new(newest.for_the_next_epoch());
            }
            Arc::clone(&newest)
        };
        let made = Arc::clone(&self.made);
        let over = Over::new(store.clone(), store.flat_root(), made, hosts);
        let over = over.naming_no_tree_type(self.no_tree_type);
        Arc::new(over.with_tree_types(self.types.clone()))
    }

    /// The pages as they are now: what a session is made over
    /// ([`Session::over_pages`]).
    pub fn epoch(&self) -> Arc<dyn Epoch> {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        self.of(&store, false)
    }

    /// How many pages the store holds.
    pub fn len(&self) -> usize {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        store.len()
    }

    /// Whether the store holds no page.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The flat row under `key` in the store as it is now, whatever
    /// Merk the row is of.
    #[cfg(test)]
    pub(super) fn row(&self, key: &[u8]) -> Option<Vec<u8>> {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let lower = super::lower::Lower::new(&*store, &*self.made);
        let row = lower.row(store.flat_root(), key);
        row.expect("a read of the flat tree")
    }

    /// Makes the commits of `session` since its last hand-over into
    /// pages of this store ([`Session::hand_over`]), and says whether
    /// there was one to make. A hand-over that is refused changes
    /// nothing of the store: the maker is given numbers and places as
    /// it writes its pages, so the write-back is made in a copy of the
    /// store, and the copy takes the store's place once the write-back
    /// is carried out.
    pub fn hand_over(&self, session: &Session) -> Result<bool, WriterError> {
        session.hand_over(&mut |given: &Given<'_>| {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let in_place = planted(Fault::WriteBackIntoTheStore);
            let mut next = MemStore::clone(&store);
            {
                let into: &mut MemStore = match in_place {
                    true => &mut store,
                    false => &mut next,
                };
                let layout = lay_out(&*into, into.flat_root(), given);
                let written = layout.and_then(|layout| layout.write(&mut *into));
                let made = written.and_then(|written| written.name_top(&*into));
                let made = made.map_err(|error| NotMade::Group(error.to_string()))?;
                #[cfg(test)]
                if (self.refused).swap(false, std::sync::atomic::Ordering::Relaxed) {
                    let why = "the write-back is refused for a test";
                    return Err(NotMade::Store(why.to_owned()));
                }
                let carried = into.carry_out(made.back());
                carried.map_err(|error| NotMade::Store(error.to_string()))?;
            }
            if !in_place {
                *store = next;
            }
            Ok(self.of(&store, true))
        })
    }

    /// Whether the commits of `session` since its last hand-over can be
    /// made into pages of this store. The hand-over is carried out in a
    /// copy of the store, which is then let go, and the session is
    /// answered as by a hand-over that was refused: it holds its
    /// commits as before, and the store is as it was
    /// ([`Session::hand_over`]).
    ///
    /// A hand-over that is refused is refused for a group, and a group
    /// is made by its commits: asked after every commit, this names the
    /// commit that left the group so, where the hand-over itself names
    /// only the moment that the group was handed over at.
    pub fn would_hand_over(&self, session: &Session) -> Result<(), WriterError> {
        const TRIED: &str = "the hand-over was tried in a copy of the pages and let go";
        let tried = session.would_hand_over(&mut |given: &Given<'_>| {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let mut copy = MemStore::clone(&store);
            let into: &mut MemStore = match planted(Fault::TrialIntoTheStore) {
                true => &mut store,
                false => &mut copy,
            };
            let layout = lay_out(&*into, into.flat_root(), given);
            let written = layout.and_then(|layout| layout.write(&mut *into));
            let made = written.and_then(|written| written.name_top(&*into));
            let made = made.map_err(|error| NotMade::Group(error.to_string()))?;
            let carried = into.carry_out(made.back());
            carried.map_err(|error| NotMade::Store(error.to_string()))?;
            Err(NotMade::Store(TRIED.to_owned()))
        });
        match tried {
            Ok(_) => Ok(()),
            Err(WriterError::HandOver(why)) if why == TRIED => Ok(()),
            Err(refused) => Err(refused),
        }
    }
}
