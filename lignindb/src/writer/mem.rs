//! A page store in memory under a session: the commits of the session
//! are made into pages of it, and the session reads those pages from
//! then on.
//!
//! Nothing here is durable. The store is the maker's own
//! (`lignin_tree::maker::mem`), which takes a write-back as the page
//! store does and checks it in the same way; an epoch of it is a copy
//! of its table, so a hand-over costs by the size of the store. It is
//! for tests and for measuring what the writer and the maker do.

use std::sync::{Arc, Mutex, PoisonError};

use lignin_tree::{
    layer::Given,
    maker::{lay_out, mem::MemStore},
};

use super::{
    lower::Made,
    over::{Epoch, Hosts, Over, TreeTypes},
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
        }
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
    /// nothing: the store takes a write-back whole or not at all.
    pub fn hand_over(&self, session: &Session) -> Result<bool, WriterError> {
        session.hand_over(&mut |given: &Given<'_>| {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let layout = lay_out(&*store, store.flat_root(), given);
            let written = layout.and_then(|layout| layout.write(&mut *store));
            let made = written.and_then(|written| written.name_top(&*store));
            let made = made.map_err(|error| error.to_string())?;
            let carried = store.carry_out(made.back());
            carried.map_err(|error| error.to_string())?;
            Ok(self.of(&store, true))
        })
    }
}
