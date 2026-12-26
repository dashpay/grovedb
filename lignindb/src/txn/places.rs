//! Where a transaction last saw the cells of the nodes it was asked for
//! by their keys.
//!
//! A node that is asked for by its key, with no handle or with one that
//! has ended, is found from the root of its Merk, one cell for each level
//! ([`find`](super::pages::find)). GroveDB opens the Merks of a path anew
//! for every batch of a block. Where it opens a Merk that is there
//! already and that an element hosts, it reads that element by its key,
//! and does so again in every batch whose path goes through the Merk; a
//! batch in between may have written the node. So the transaction keeps
//! a table of what its reads by key found, through its own writes of
//! those nodes, and a read or a write that looks for the cell of a key
//! can be answered from it (`tree-layout.md` P5, `transactions.md` PN8).
//!
//! # What the table promises
//!
//! The table is a cache, and two things of it are promises:
//!
//! - a place that the transaction kept from a read or from a write
//!   leads, where it is followed, to the cell that the search by the key
//!   comes to, and so does a told place where the caller told a handle
//!   that it was shown for the node of that Merk ("What a place is good
//!   for", "What a told place is good for");
//! - where the table says that a key has no cell, and that is taken,
//!   the search finds none ("What a key with no cell is good for").
//!
//! "What holds the table to the search" says how a build checks both at
//! every answer. Nothing else is promised: not that the table has an
//! entry of a key, not that it has one still, and not that a given read
//! or write asks it. No caller may count on a search being spared.
//!
//! # What is kept
//!
//! The table has entries, one for a key of a subtree. An entry has the
//! handle of the node under the key (a place), or that no cell is under
//! the key, or a handle that a caller told, or nothing.
//!
//! Entries are made by reads of a node by its key that search for it
//! ([`Places::put`], [`Places::put_absent`]) and by places that a caller
//! tells ([`Places::tell`]). A write makes none. It may renew an
//! existing entry with a reported handle or forget its contents
//! ([`Places::renew`], [`Places::forget`],
//! [`Places::forget_subtree`]). The table holds at most a number of keys
//! and of their bytes ([`KEPT_PLACES`], [`KEPT_KEY_BYTES`]).
//!
//! Which read, told place or write does which of these, and when the
//! table is emptied, is what those functions and their callers in
//! `frames` and `txn` do. None of it is a promise, and the tests of
//! `txn::tests::places` hold the cases that the count of keyed lookups
//! rests on. A node that is reached from its parent needs no place here:
//! the cell of the parent says where it is.
//!
//! # What a place is good for
//!
//! A place is a hint, as a handle that a caller names is
//! ([`NodePut::at`]): it is followed only while its lease is the one the
//! pages are read under, no cell has left its page since, and the cell
//! there has the key ([`follow`](super::pages::follow)). A place that is
//! not followed says nothing, and the node is found by its key.
//!
//! A cell does not say which Merk it is in, so a place is kept under the
//! subtree whose read or write gave it, and is asked for under that
//! subtree alone.
//!
//! Nor does a cell say that the tree of its Merk reaches it. A change set
//! can leave a node with no link to it: one that the search by its key
//! came to before the write and does not come to after it, and that the
//! change set does not remove ([`MerkWrite`], "Unlinked records"). The
//! write takes the cell of such a node out of its page and keeps the
//! node as a record of its key. The lease ends with every write that may
//! leave one, as it does for one that drops or clears a Merk: with
//! every write in which a cell loses the link that led to it, and is not
//! taken out by the write, is not the root after it, and is not linked
//! again from the root by the nodes of the change set (`leaves_a_cell`
//! in `frames`). No place and no handle from before the write answers
//! after it, and neither does a handle that the write reports: it can be
//! of a node that the write put into a branch it cut off. So a place
//! that the transaction kept from a search or from a write is followed
//! only to a cell that the search by its key comes to, and no cell is
//! out of its tree after such a write: a later write that names the key
//! of a node that was left finds the record under it, and no node. A
//! commit of a Merk that was made of the tree it is written to leaves no
//! such node, and no lease ends by this rule at its write.
//!
//! That is said of a Merk whose links keep its keys in order, and that is
//! no deeper than a search by key goes ([`find`](super::pages::find):
//! 128 cells, where a Merk of 2^64 nodes is at most 93 deep). The
//! transaction takes the links of a change set as they are stated, and
//! holds them to neither: a search by key is right of no tree that is
//! out of order, and fails in one that is deeper.
//!
//! # What a told place is good for
//!
//! A caller that was shown a node with a handle, and that will name the
//! node by its key alone in a later write, as the delete of a node does,
//! can tell the transaction the handle. A told place is the caller's word
//! and nothing the transaction found:
//!
//! - it is taken only where the table has nothing of the key, so it
//!   changes nothing that a search or a write put there, and of two that
//!   are told for one key, the second while the table has the first, the
//!   first stands;
//! - it is not taken where the handle is of another lease than the pages
//!   are read under, or where the key is new to a table that is full,
//!   by its keys ([`KEPT_PLACES`]) or by their bytes
//!   ([`KEPT_KEY_BYTES`]): it is dropped, and nothing else changes. A
//!   full table has room for it where it has an entry of the key
//!   already with nothing in it;
//! - **a write** that names the key with no good handle can follow it,
//!   while the entry has the told handle still, as it follows a handle
//!   the write names itself, after the same check. One that puts the
//!   node does to the entry what a write does to any ("What is kept"):
//!   a place that it leaves there is the write's, and can answer a read;
//! - **no read is answered from it**: what a read by key finds by its
//!   search takes the told place's entry.
//!
//! # What a key with no cell is good for
//!
//! That no cell is under a key is no hint: it is taken as it was found.
//! So it is kept only while it holds, by whoever keeps the table:
//!
//! - in transaction pages, a put replaces or forgets a current-lease
//!   absence mark ([`Places::renew`], [`Places::forget`]), and a
//!   whole-Merk load forgets the subtree's entries
//!   ([`Places::forget_subtree`]). A write that the transaction keeps
//!   as records only, with no page of its own, gives no key a cell;
//! - a write that gives a Merk another prefix, and one that drops or
//!   clears a Merk, are made under a new lease
//!   (`lignin_tree::node::Lease`); one that may leave a node of a Merk
//!   with no link to it, whose cell leaves its page, ends the lease it
//!   was made under;
//!   and everything that reads other pages than those the table was
//!   filled from reads them under another lease.
//!
//! A table is of one lease: every handle in it was issued under that
//! lease, and what it says of a key was found under it. It answers
//! nothing under another lease, it is emptied before anything is put
//! into it under another, and a write under another keeps nothing in it.
//! So nothing has to empty a table where a lease ends.
//!
//! # What holds the table to the search
//!
//! In a test build of this crate, and in a build with its feature
//! `held_reads`, every answer that is taken from the table is held to
//! the search from the root that it stands for, and a difference panics
//! with both (`super::pages::held`): the cell of a place that a read or
//! a write follows, that a key has no cell, and the cell of a told place
//! that a write follows.
//!
//! [`Applied::nodes`]: super::Applied::nodes
//! [`MerkWrite`]: super::MerkWrite
//! [`NodePut::at`]: super::NodePut::at
//! [`WriteTxn::place`]: super::WriteTxn::place

use std::{
    cell::Cell,
    collections::HashMap,
    hash::{BuildHasher, Hasher, RandomState},
};

use lignin_format::{PageId, SlotId};
use lignin_tree::{
    mixing::Mixing,
    node::{Lease, NodeHandle},
};

use super::key::Subtree;

/// The most keys a table takes before it is made smaller. A key that is
/// new to a table that took this many makes the table keep only what it
/// answered since it was last made smaller, or empties it where that is
/// more than half of this (`Places::keep_asked`): a transaction that comes
/// to more keys than this under one lease searches for those of them that
/// it comes back to and that were not kept. A key that was forgotten
/// counts until the table is made smaller.
pub(crate) const KEPT_PLACES: usize = 1 << 16;

/// The most bytes of keys a table takes before it is emptied. A key that
/// is new to a table whose keys would be more bytes than this with it
/// empties the table first, as one that is new to a table of
/// [`KEPT_PLACES`] keys does, and a key that is longer than this by
/// itself is not taken. Where a key is in the buffer, and how long it
/// is, are held in 32 bits each.
pub(crate) const KEPT_KEY_BYTES: usize = 1 << 24;

const _: () = assert!(KEPT_KEY_BYTES <= u32::MAX as usize);

/// What a table has of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// The handle the node under the key last had.
    At(NodeHandle),
    /// No cell is under the key.
    Absent,
    /// The handle a caller told for the node under the key: a hint for a
    /// write, and nothing for a read.
    Told(NodeHandle),
}

/// One key of a table.
#[derive(Debug)]
struct Entry {
    subtree: Subtree,
    /// Where the key is in [`Places::keys`], and how long it is.
    key: (u32, u32),
    /// What is kept of the key: nothing once it is forgotten.
    place: Option<Place>,
    /// The entry that was put before this one under the same hash, or no
    /// entry of the table.
    before: u32,
    /// Whether the table answered a read or a write of the key from the
    /// entry since it was put or the table was last made smaller.
    asked: Cell<bool>,
}

/// What one lease has shown of the keys of each subtree.
///
/// The keys are in one buffer and the entries in one list, so a table
/// that is dropped gives its memory back in three pieces, however many
/// keys it took. One that is emptied keeps the three for the keys it
/// takes next.
#[derive(Debug, Default)]
pub(crate) struct Places<S = RandomState> {
    lease: Option<Lease>,
    /// The entry that was put last under each hash of a subtree and a key.
    newest: HashMap<u64, u32>,
    entries: Vec<Entry>,
    keys: Vec<u8>,
    /// How many entries have something of their key.
    len: usize,
    /// For each page that a handle of an entry named since the table was
    /// last emptied, the entries that named it: every entry whose handle
    /// names the page is among them, with others.
    by_page: HashMap<PageId, Vec<u32>, Mixing>,
    /// How many entries [`Self::by_page`] holds, with those of entries that
    /// name another page now.
    indexed: usize,
    hashes: S,
}

impl<S: BuildHasher> Places<S> {
    /// What the table has of `key` in `subtree`, if it is of `lease`.
    pub(crate) fn get(&self, lease: Lease, subtree: &Subtree, key: &[u8]) -> Option<Place> {
        let place = self.peek(lease, subtree, key);
        if place.is_some() {
            self.asked(subtree, key);
        }
        place
    }

    /// Notes that the table answered `key` of `subtree` (`Self::keep_asked`).
    pub(crate) fn asked(&self, subtree: &Subtree, key: &[u8]) {
        if let Some(entry) = self.entry(self.hash(subtree, key), subtree, key) {
            self.entries[entry].asked.set(true);
        }
    }

    /// What [`Self::get`] answers, without noting that the table answered.
    pub(crate) fn peek(&self, lease: Lease, subtree: &Subtree, key: &[u8]) -> Option<Place> {
        if self.len == 0 || self.lease != Some(lease) {
            return None;
        }
        let entry = &self.entries[self.entry(self.hash(subtree, key), subtree, key)?];
        let place = entry.place?;
        // A handle of a lease before the table's names its cell under the
        // table's ([`Self::relet`]).
        Some(match place {
            Place::At(handle) => Place::At(handle.under(lease)),
            Place::Told(handle) => Place::Told(handle.under(lease)),
            Place::Absent => Place::Absent,
        })
    }

    /// The same table under `lease`, which no handle was issued under yet:
    /// for a transaction whose first read is of the version that the
    /// commit of the transaction that kept the table published, with no
    /// commit after it. What the table says of each key is so of that
    /// version: a place names the cell there that it named in the frames
    /// of that transaction, which became the version's pages, and a key
    /// with no cell has none there.
    ///
    /// A page of the version can be made anew under its id by the lease
    /// that the table is of now, once a commit freed it: what a place
    /// of a lease before names in such a page is forgotten before the
    /// table is asked again ([`Self::forget_older_in`]).
    ///
    /// `from` is the lease the frames of that transaction were read under
    /// last. A table of any other lease answers nothing there, and is
    /// emptied.
    ///
    /// A told place is the word of the caller of that transaction, and no
    /// caller of this one: it is forgotten.
    pub(crate) fn relet(&mut self, from: Lease, lease: Lease) {
        if self.lease != Some(from) {
            self.clear();
            return;
        }
        self.lease = Some(lease);
        for entry in &mut self.entries {
            if let Some(Place::Told(_)) = entry.place {
                entry.place = None;
                self.len -= 1;
            }
        }
    }

    /// Forgets the places that a lease before the table's issued in
    /// `page`: one that is made anew under the table's lease.
    pub(crate) fn forget_older_in(&mut self, page: PageId) {
        if self.len == 0 {
            return;
        }
        let lease = self.lease;
        let Some(named) = self.by_page.get(&page) else {
            return;
        };
        let mut forgotten = 0;
        for &entry in named {
            let entry = &mut self.entries[entry as usize];
            if let Some(Place::At(handle) | Place::Told(handle)) = entry.place
                && handle.page() == page
                && Some(handle.lease()) != lease
            {
                entry.place = None;
                forgotten += 1;
            }
        }
        self.len -= forgotten;
    }

    /// Takes the places in `page` that a read or a write kept, that were
    /// good when its count of departures was `before`, and whose slots are
    /// not among `left`, the slots that cells left the page from since
    /// then: each names the cell it named, under the handle `now` gives of
    /// the cell in its slot with the entry's key, and is forgotten where
    /// `now` gives none. A told place is left as it is.
    pub(crate) fn refresh_in(
        &mut self,
        page: PageId,
        before: u64,
        left: &[SlotId],
        mut now: impl FnMut(SlotId, &[u8]) -> Option<NodeHandle>,
    ) {
        if self.len == 0 {
            return;
        }
        let Some(named) = self.by_page.get_mut(&page) else {
            return;
        };
        let mut forgotten = 0;
        named.retain(|&at| {
            let entry = &mut self.entries[at as usize];
            let handle = match entry.place {
                Some(Place::At(handle)) => handle,
                // A told place is the caller's word, and ends with any
                // cell that leaves its page.
                Some(Place::Told(handle)) => return handle.page() == page,
                Some(Place::Absent) | None => return false,
            };
            if handle.page() != page {
                return false;
            }
            if handle.departures() != before || left.contains(&handle.slot()) {
                return true;
            }
            let (start, len) = (entry.key.0 as usize, entry.key.1 as usize);
            entry.place = now(handle.slot(), &self.keys[start..start + len]).map(Place::At);
            if entry.place.is_none() {
                forgotten += 1;
            }
            true
        });
        self.len -= forgotten;
    }

    /// Keeps `handle` as the place of the node that a search found under
    /// `key` of `subtree`.
    pub(crate) fn put(&mut self, subtree: Subtree, key: &[u8], handle: NodeHandle) {
        self.set(handle.lease(), subtree, key, Place::At(handle));
    }

    /// Keeps `handle` as the place of the node that a write put under
    /// `key` of `subtree`, where the table has the key and is of the
    /// lease of `handle`. A key that is new to the table is not taken.
    pub(crate) fn renew(&mut self, subtree: &Subtree, key: &[u8], handle: NodeHandle) {
        if self.entries.is_empty() || self.lease != Some(handle.lease()) {
            return;
        }
        if let Some(entry) = self.entry(self.hash(subtree, key), subtree, key) {
            let place = &mut self.entries[entry].place;
            let was = place.replace(Place::At(handle));
            if was.is_none() {
                self.len += 1;
            }
            self.named(entry, was, Place::At(handle));
        }
    }

    /// Keeps that no cell is under `key` of `subtree`, as the pages that
    /// are read under `lease` have it.
    pub(crate) fn put_absent(&mut self, lease: Lease, subtree: Subtree, key: &[u8]) {
        self.set(lease, subtree, key, Place::Absent);
    }

    /// Takes `handle` as where a caller says the node under `key` of
    /// `subtree` is, for the pages that are read under `lease`: only if
    /// the handle is of that lease, the table has nothing of the key, and
    /// it has the key already or has room for a new one. A table of a
    /// lease that has ended holds nothing that answers, and starts anew.
    pub(crate) fn tell(&mut self, lease: Lease, subtree: Subtree, key: &[u8], handle: NodeHandle) {
        if handle.lease() != lease {
            return;
        }
        if self.lease != Some(lease) {
            self.clear();
            self.lease = Some(lease);
        }
        let hash = self.hash(&subtree, key);
        match self.entry(hash, &subtree, key) {
            Some(entry) => {
                let place = &mut self.entries[entry].place;
                if place.is_none() {
                    *place = Some(Place::Told(handle));
                    self.len += 1;
                    self.named(entry, None, Place::Told(handle));
                }
            }
            None if self.room_for(key) => {
                self.push(hash, subtree, key, Place::Told(handle));
            }
            None => {}
        }
    }

    /// Whether the table takes `key`, which is new to it, without being
    /// emptied first.
    fn room_for(&self, key: &[u8]) -> bool {
        self.entries.len() < KEPT_PLACES && self.keys.len() + key.len() <= KEPT_KEY_BYTES
    }

    /// A new entry, for a key the table has none of.
    fn push(&mut self, hash: u64, subtree: Subtree, key: &[u8], place: Place) {
        let entry = self.entries.len() as u32;
        self.named(entry as usize, None, place);
        let before = self.newest.insert(hash, entry).unwrap_or(u32::MAX);
        self.entries.push(Entry {
            subtree,
            key: (self.keys.len() as u32, key.len() as u32),
            place: Some(place),
            before,
            asked: Cell::new(false),
        });
        self.keys.extend_from_slice(key);
        self.len += 1;
    }

    fn hash(&self, subtree: &Subtree, key: &[u8]) -> u64 {
        let mut hasher = self.hashes.build_hasher();
        hasher.write(subtree.as_bytes());
        hasher.write(key);
        hasher.finish()
    }

    /// The entry of `key` in `subtree`, whose hash is `hash`.
    fn entry(&self, hash: u64, subtree: &Subtree, key: &[u8]) -> Option<usize> {
        let mut at = *self.newest.get(&hash)? as usize;
        loop {
            let entry = self.entries.get(at)?;
            let (start, len) = (entry.key.0 as usize, entry.key.1 as usize);
            if entry.subtree == *subtree && self.keys[start..start + len] == *key {
                return Some(at);
            }
            at = entry.before as usize;
        }
    }

    fn set(&mut self, lease: Lease, subtree: Subtree, key: &[u8], place: Place) {
        if self.lease != Some(lease) {
            self.clear();
            self.lease = Some(lease);
        }
        let hash = self.hash(&subtree, key);
        if let Some(entry) = self.entry(hash, &subtree, key) {
            let was = self.entries[entry].place.replace(place);
            if was.is_none() {
                self.len += 1;
            }
            self.named(entry, was, place);
            return;
        }
        if key.len() > KEPT_KEY_BYTES {
            return;
        }
        if !self.room_for(key) {
            self.keep_asked();
            if !self.room_for(key) {
                self.clear();
            }
            self.lease = Some(lease);
        }
        self.push(hash, subtree, key, place);
    }

    /// Forgets what is kept of `key` in `subtree`.
    pub(crate) fn forget(&mut self, subtree: &Subtree, key: &[u8]) {
        if self.len == 0 {
            return;
        }
        if let Some(entry) = self.entry(self.hash(subtree, key), subtree, key)
            && self.entries[entry].place.take().is_some()
        {
            self.len -= 1;
        }
    }

    /// Forgets what is kept of every key of `subtree`.
    pub(crate) fn forget_subtree(&mut self, subtree: &Subtree) {
        if self.len == 0 {
            return;
        }
        let of_subtree = (self.entries.iter_mut()).filter(|entry| entry.subtree == *subtree);
        let forgotten = of_subtree.filter_map(|entry| entry.place.take()).count();
        self.len -= forgotten;
    }

    /// Notes that `entry`, which had `was`, names the page of `place`
    /// now, if that names one.
    fn named(&mut self, entry: usize, was: Option<Place>, place: Place) {
        let page = |place: Place| match place {
            Place::At(handle) | Place::Told(handle) => Some(handle.page()),
            Place::Absent => None,
        };
        let Some(now) = page(place) else {
            return;
        };
        if was.and_then(page) != Some(now) {
            self.by_page.entry(now).or_default().push(entry as u32);
            self.indexed += 1;
            if self.indexed > 2 * self.entries.len() + 1024 {
                self.index_again();
            }
        }
    }

    /// Makes a full table smaller: it keeps the places and the keys with
    /// no cell that it answered since they were put or since it was last
    /// made smaller, where those are at most half of what it takes, and is
    /// emptied otherwise. What it forgets is forgotten as when it is
    /// emptied; what it keeps it keeps as any entry it holds.
    fn keep_asked(&mut self) {
        let kept = |entry: &Entry| {
            entry.asked.get() && matches!(entry.place, Some(Place::At(_) | Place::Absent))
        };
        let (count, bytes) = (self.entries.iter())
            .filter(|entry| kept(entry))
            .fold((0, 0), |(count, bytes), entry| {
                (count + 1, bytes + entry.key.1 as usize)
            });
        if count > KEPT_PLACES / 2 || bytes > KEPT_KEY_BYTES / 2 {
            self.clear();
            return;
        }
        let lease = self.lease;
        let entries = std::mem::take(&mut self.entries);
        let keys = std::mem::take(&mut self.keys);
        self.clear();
        self.lease = lease;
        for entry in entries.into_iter().filter(kept) {
            let (start, len) = (entry.key.0 as usize, entry.key.1 as usize);
            let key = &keys[start..start + len];
            let place = entry.place.expect("a kept entry has something of its key");
            let hash = self.hash(&entry.subtree, key);
            self.push(hash, entry.subtree, key, place);
        }
    }

    /// Makes [`Self::by_page`] again of the entries as they are.
    fn index_again(&mut self) {
        self.by_page.clear();
        self.indexed = 0;
        for (at, entry) in self.entries.iter().enumerate() {
            if let Some(Place::At(handle) | Place::Told(handle)) = entry.place {
                self.by_page
                    .entry(handle.page())
                    .or_default()
                    .push(at as u32);
                self.indexed += 1;
            }
        }
    }

    /// Forgets everything.
    pub(crate) fn clear(&mut self) {
        self.newest.clear();
        self.entries.clear();
        self.keys.clear();
        self.by_page.clear();
        self.indexed = 0;
        self.len = 0;
        self.lease = None;
    }

    /// How many keys the table has something of.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use lignin_format::{
        delta::Delta,
        tree_page::{CellContent, CellValue},
        PageSize,
    };
    use lignin_tree::node::{ChangeSink, NodePageMut};

    use super::*;

    fn subtree(name: u8) -> Subtree {
        Subtree::new([name; 32])
    }

    #[test]
    fn a_table_that_is_let_again_answers_under_the_new_lease_alone() {
        let (lease, next, other) = (Lease::take(), Lease::take(), Lease::take());
        let mut places = Places::<RandomState>::default();
        places.put_absent(lease, subtree(1), b"a");
        places.relet(lease, next);
        assert_eq!(places.get(lease, &subtree(1), b"a"), None);
        assert_eq!(places.get(next, &subtree(1), b"a"), Some(Place::Absent));

        // A table of another lease than the one it is let from is emptied.
        places.relet(other, Lease::take());
        assert_eq!(places.len(), 0);
    }

    #[test]
    fn a_table_answers_under_its_lease_alone() {
        let (lease, other) = (Lease::take(), Lease::take());
        let mut places = Places::<RandomState>::default();
        assert_eq!(places.get(lease, &subtree(1), b"a"), None);

        places.put_absent(lease, subtree(1), b"a");
        places.put_absent(lease, subtree(1), b"b");
        places.put_absent(lease, subtree(2), b"a");
        assert_eq!(places.len(), 3);
        assert_eq!(places.get(lease, &subtree(1), b"a"), Some(Place::Absent));
        assert_eq!(places.get(lease, &subtree(2), b"b"), None);
        assert_eq!(places.get(lease, &subtree(3), b"a"), None);
        assert_eq!(places.get(other, &subtree(1), b"a"), None);

        // What is put under another lease empties the table first.
        places.put_absent(other, subtree(2), b"c");
        assert_eq!(places.len(), 1);
        assert_eq!(places.get(lease, &subtree(1), b"a"), None);
        assert_eq!(places.get(other, &subtree(1), b"a"), None);
        assert_eq!(places.get(other, &subtree(2), b"c"), Some(Place::Absent));
    }

    /// A page's sink that keeps nothing.
    struct Unwatched;

    impl ChangeSink for Unwatched {
        fn created(&mut self, _: PageId, _: u64) {}

        fn changed(&mut self, _: PageId, _: &Delta<'_>) {}
    }

    /// The handle of the one node, under `key`, of a page of its own.
    fn handle(page: u32, lease: Lease, key: &[u8]) -> NodeHandle {
        let mut frame = vec![0; PageSize::DEFAULT.get()];
        let page = PageId::new(page).expect("not zero");
        let mut nodes = NodePageMut::create(&mut frame, PageSize::DEFAULT, page, lease, Unwatched)
            .expect("a page");
        let node = CellContent {
            key,
            feature: &[0],
            value_hash: &[1; 32],
            kv_hash: &[2; 32],
            left: None,
            right: None,
            hosted_roots: &[],
            value: CellValue::Inline(b"value"),
            fragment_root: true,
        };
        nodes.insert(&node).expect("room")
    }

    /// A key whose cell goes to and fro between two pages leaves a row of
    /// the index of places by page each time. The index is made again
    /// before the rows of gone places are more than twice the entries and
    /// 1,024, and has every place that is kept.
    #[test]
    fn the_index_by_page_is_made_again_and_keeps_every_place() {
        let lease = Lease::take();
        let mut places = Places::<RandomState>::default();
        let still = handle(3, lease, b"b");
        places.put(subtree(1), b"b", still);
        let between = [handle(1, lease, b"a"), handle(2, lease, b"a")];
        let mut most = 0;
        for turn in 0..5_000 {
            places.put(subtree(1), b"a", between[turn % 2]);
            most = most.max(places.indexed);
        }
        assert_eq!(places.len(), 2);
        assert_eq!(most, 2 * 2 + 1024);
        assert!(places.indexed <= most);

        // A place is told of what its page went through by the index alone.
        for (page, key, there) in [(3, b"b", still), (2, b"a", between[1])] {
            let mut asked = Vec::new();
            let page = PageId::new(page).expect("not zero");
            places.refresh_in(page, there.departures(), &[], |slot, key| {
                asked.push((slot, key.to_vec()));
                None
            });
            assert_eq!(asked, [(there.slot(), key.to_vec())]);
            assert_eq!(places.get(lease, &subtree(1), key), None);
        }
        assert_eq!(places.len(), 0);
    }

    #[test]
    fn a_key_is_forgotten_alone_or_with_its_subtree() {
        let lease = Lease::take();
        let mut places = Places::<RandomState>::default();
        for key in [b"a", b"b", b"c"] {
            places.put_absent(lease, subtree(1), key);
        }
        places.put_absent(lease, subtree(2), b"a");
        places.put_absent(lease, subtree(1), b"a");
        assert_eq!(places.len(), 4, "a key is kept once");

        places.forget(&subtree(1), b"b");
        places.forget(&subtree(1), b"b");
        places.forget(&subtree(9), b"b");
        assert_eq!(places.len(), 3);
        assert_eq!(places.get(lease, &subtree(1), b"b"), None);
        assert_eq!(places.get(lease, &subtree(1), b"c"), Some(Place::Absent));

        places.forget_subtree(&subtree(1));
        places.forget_subtree(&subtree(1));
        assert_eq!(places.len(), 1);
        assert_eq!(places.get(lease, &subtree(1), b"c"), None);
        assert_eq!(places.get(lease, &subtree(2), b"a"), Some(Place::Absent));

        places.clear();
        assert_eq!(places.len(), 0);
        assert_eq!(places.get(lease, &subtree(2), b"a"), None);
    }

    #[test]
    fn a_full_table_is_emptied_by_the_next_key() {
        let lease = Lease::take();
        let mut places = Places::<RandomState>::default();
        for key in 0..KEPT_PLACES as u32 {
            places.put_absent(lease, subtree(1), &key.to_be_bytes());
            // A key the table has is put in its place.
            places.put_absent(lease, subtree(1), &key.to_be_bytes());
        }
        assert_eq!(places.len(), KEPT_PLACES);
        // A key that is forgotten counts for the table's size until the
        // table is emptied, and a full table takes it again.
        places.forget(&subtree(1), &7u32.to_be_bytes());
        assert_eq!(places.len(), KEPT_PLACES - 1);
        places.put_absent(lease, subtree(1), &7u32.to_be_bytes());
        assert_eq!(places.len(), KEPT_PLACES);
        places.forget(&subtree(1), &7u32.to_be_bytes());
        places.put_absent(lease, subtree(1), b"one more");
        assert_eq!(places.len(), 1);
        assert_eq!(places.get(lease, &subtree(1), &0u32.to_be_bytes()), None);
        assert_eq!(
            places.get(lease, &subtree(1), b"one more"),
            Some(Place::Absent)
        );
    }

    /// The keys of a table are held to a number of bytes: a key that is
    /// new to a table whose buffer has no room for it empties the table
    /// first, a key the table has is put in its place whatever the buffer
    /// holds, and a key that is longer than a table takes is not kept.
    #[test]
    fn the_keys_of_a_table_are_held_to_a_number_of_bytes() {
        let lease = Lease::take();
        let mut places = Places::<RandomState>::default();
        let long = |first: u8| {
            let mut key = vec![0; KEPT_KEY_BYTES / 4];
            key[0] = first;
            key
        };
        for first in 0..4 {
            places.put_absent(lease, subtree(1), &long(first));
        }
        assert_eq!(places.len(), 4, "the buffer is full to the byte");
        places.put_absent(lease, subtree(1), &long(2));
        assert_eq!(places.len(), 4);
        assert_eq!(
            places.get(lease, &subtree(1), &long(3)),
            Some(Place::Absent)
        );

        // The full table keeps what it answered, a quarter of its bytes.
        places.put_absent(lease, subtree(1), b"a");
        assert_eq!(places.len(), 2);
        assert_eq!(places.get(lease, &subtree(1), &long(0)), None);
        assert_eq!(places.get(lease, &subtree(1), b"a"), Some(Place::Absent));
        let kept = places.get(lease, &subtree(1), &long(3));
        assert_eq!(kept, Some(Place::Absent));

        let longer = vec![7; KEPT_KEY_BYTES + 1];
        places.put_absent(lease, subtree(1), &longer);
        assert_eq!(places.len(), 2);
        assert_eq!(places.get(lease, &subtree(1), &longer), None);
        assert_eq!(places.get(lease, &subtree(1), b"a"), Some(Place::Absent));

        // What it answered is more than half of its bytes: it is emptied.
        for first in [4, 5] {
            places.put_absent(lease, subtree(1), &long(first));
            assert!(places.get(lease, &subtree(1), &long(first)).is_some());
        }
        places.put_absent(lease, subtree(1), &long(6));
        assert_eq!(places.len(), 1);
        assert_eq!(places.get(lease, &subtree(1), &long(3)), None);
    }

    /// Every key under one hash.
    #[derive(Default)]
    struct OneHash;

    impl BuildHasher for OneHash {
        type Hasher = Self;

        fn build_hasher(&self) -> Self {
            Self
        }
    }

    impl Hasher for OneHash {
        fn finish(&self) -> u64 {
            7
        }

        fn write(&mut self, _: &[u8]) {}
    }

    /// Keys that share a hash are told apart by their subtree and their
    /// bytes: a key that is a part of another, the same key in another
    /// subtree, and the empty key.
    #[test]
    fn keys_under_one_hash_are_kept_apart() {
        let lease = Lease::take();
        let mut places = Places::<OneHash>::default();
        let keys: [(u8, &[u8]); 6] = [
            (1, b"ab"),
            (1, b"a"),
            (1, b"abc"),
            (2, b"ab"),
            (1, b""),
            (2, b""),
        ];
        for (name, key) in keys {
            assert_eq!(places.get(lease, &subtree(name), key), None, "{key:?}");
            places.put_absent(lease, subtree(name), key);
        }
        assert_eq!(places.len(), keys.len());
        for (at, (name, key)) in keys.into_iter().enumerate() {
            let kept = places.get(lease, &subtree(name), key);
            assert_eq!(kept, Some(Place::Absent), "{key:?}");
            places.forget(&subtree(name), key);
            assert_eq!(places.get(lease, &subtree(name), key), None, "{key:?}");
            assert_eq!(places.len(), keys.len() - at - 1);
        }
        assert_eq!(places.get(lease, &subtree(1), b"b"), None);
        places.forget(&subtree(1), b"b");

        // A key that was forgotten is kept again in its entry.
        places.put_absent(lease, subtree(1), b"a");
        places.put_absent(lease, subtree(2), b"ab");
        assert_eq!(places.len(), 2);
        assert_eq!(places.get(lease, &subtree(1), b"a"), Some(Place::Absent));
        assert_eq!(places.get(lease, &subtree(1), b"ab"), None);
        places.forget_subtree(&subtree(2));
        assert_eq!(places.len(), 1);
        assert_eq!(places.get(lease, &subtree(2), b"ab"), None);
    }
}
