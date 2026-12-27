//! What the bulk builder holds under a budget, measured at the allocator.
//!
//! The test binary runs under an allocator that counts the bytes the
//! calling thread has asked for and not given back, and keeps the most.
//! A Merk is given to the builder node by node from a generator that
//! holds nothing of it, and the pages go to a store that keeps none. So
//! what the allocator counts is the builder's own: the records awaiting
//! their spine pages, the entries awaiting encoding into value pages, and
//! what a layout takes while it runs.
//!
//! The builder of a flat tree has no budget: it holds a page of each
//! level, and the test holds it to that.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use lignin_format::v2::{spine::Heights, Generation, Identity, Image, PageNumber, Place};
use lignin_store::v2::{Error as StoreError, Load, Places};
use lignin_tree::maker::{
    Bulk, BulkParams, BulkReport, FlatBulk, HostedIn, HostingIn, LinkIn, MerkIn, NodeIn,
};

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static MOST: Cell<usize> = const { Cell::new(0) };
}

struct CountingAllocator;

impl CountingAllocator {
    /// The thread asked for `bytes`.
    fn took(bytes: usize) {
        let _ = LIVE.try_with(|live| {
            live.set(live.get() + bytes);
            let _ = MOST.try_with(|most| most.set(most.get().max(live.get())));
        });
    }

    /// The thread gave `bytes` back.
    fn gave(bytes: usize) {
        let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
    }
}

// SAFETY: every method counts and then hands its arguments, unchanged, to
// the same method of `System`, so the memory is what `System` gives and takes
// back under the contract the caller keeps. Counting adds to thread-local
// cells that are constants at first and have no destructor, so it allocates
// nothing, and it cannot unwind: its sums saturate or stay below the bytes
// of an address space.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::took(layout.size());
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc`, which
        // is the contract of `System.alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::took(layout.size());
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc_zeroed`, which
        // is the contract of `System.alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::gave(layout.size());
        Self::took(new_size);
        // SAFETY: the caller keeps the contract of `GlobalAlloc::realloc`, which
        // is the contract of `System.realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        Self::gave(layout.size());
        // SAFETY: the caller keeps the contract of `GlobalAlloc::dealloc`, which
        // is the contract of `System.dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The most bytes the thread held at once while `body` ran, above what it
/// held when `body` began.
fn most_held<T>(body: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.with(Cell::get);
    MOST.with(|most| most.set(before));
    let result = body();
    (result, MOST.with(Cell::get) - before)
}

/// A store that keeps no page: it gives numbers and places, and counts
/// what it is given.
#[derive(Default)]
struct Sink {
    numbers: u32,
    places: u32,
    written: u64,
}

impl Places for Sink {
    fn number(&mut self) -> Result<PageNumber, StoreError> {
        self.numbers += 1;
        PageNumber::new(self.numbers).ok_or(StoreError::NoNumber)
    }

    fn place(&mut self) -> Result<Place, StoreError> {
        self.places += 1;
        Place::new(
            1 + (self.places >> 26) as u8,
            self.places & Place::MAX_INDEX | 1,
        )
        .ok_or(StoreError::NoPlace)
    }
}

impl Load for Sink {
    fn write(&mut self, _: PageNumber, _: Place, _: &Image) -> Result<(), StoreError> {
        self.written += 1;
        Ok(())
    }
}

/// The height of a balanced tree of `nodes` nodes.
fn height(nodes: u64) -> u8 {
    (u64::BITS - nodes.leading_zeros()) as u8
}

/// The link to the root of a balanced tree of `nodes` nodes whose keys
/// have `key_len` bytes, or none.
fn link(nodes: u64, key_len: u8, hash: &[u8; 32]) -> Option<LinkIn<'_>> {
    (nodes > 0).then(|| LinkIn {
        key_len,
        heights: Heights {
            left: height(nodes / 2),
            right: height(nodes - 1 - nodes / 2),
        },
        hash,
        aggregate: &[0],
    })
}

/// Gives the builder a balanced Merk over the keys `from..to`, in the
/// order of the keys, and holds nothing of it. Every seventh node hosts a
/// Merk of two nodes whose values lie outside their records, and every
/// fifth value lies outside its record.
fn give(
    bulk: &mut Bulk,
    sink: &mut Sink,
    merk: lignin_tree::maker::MerkId,
    from: u64,
    to: u64,
    next: &mut u64,
) {
    if from >= to {
        return;
    }
    let (nodes, hash) = (to - from, [0x5A; 32]);
    let middle = from + nodes / 2;
    give(bulk, sink, merk, from, middle, next);
    let mut identity = || {
        *next += 1;
        Identity::new(*next).expect("an identity")
    };
    // The Merk that the node hosts, before the node.
    let hosted: Vec<HostedIn> = middle
        .is_multiple_of(7)
        .then(|| {
            let small = bulk.begin();
            let value = [0xE7; 150];
            for (at, key) in [&b"a"[..], b"b"].into_iter().enumerate() {
                let node = NodeIn {
                    identity: identity(),
                    key,
                    feature: &[0],
                    value: &value,
                    kind: [0xE7, 0xE7],
                    value_hash: &hash,
                    value_hash_made: false,
                    left: None,
                    right: link(1 - at as u64, 1, &hash),
                    hosting: HostingIn::Nothing,
                };
                bulk.push(sink, small, &node)
                    .expect("a node of a small Merk");
            }
            HostedIn {
                tree_type: 1,
                generation: Generation::new(identity().get()).expect("a generation"),
                unlinked: false,
                merk: MerkIn::Built(bulk.end(sink, small).expect("a small Merk")),
            }
        })
        .into_iter()
        .collect();
    let long = [0xC3; 300];
    let value = match middle % 5 {
        0 => &long[..],
        _ => &long[..40],
    };
    let key = middle.to_be_bytes();
    let node = NodeIn {
        identity: identity(),
        key: &key,
        feature: &[0],
        value,
        kind: [0xC3, 0xC3],
        value_hash: &hash,
        value_hash_made: false,
        left: link(middle - from, 8, &hash),
        right: link(to - middle - 1, 8, &hash),
        hosting: match hosted.is_empty() {
            true => HostingIn::Nothing,
            false => HostingIn::Merks(&hosted),
        },
    };
    bulk.push(sink, merk, &node).expect("a node");
    give(bulk, sink, merk, middle + 1, to, next);
}

/// Builds a Merk of `nodes` nodes under `budget` and says what the
/// builder did, how many pages it wrote, and the most it held.
fn build(nodes: u64, budget: usize) -> (BulkReport, u64, usize) {
    let ((report, written), held) = most_held(|| {
        let mut sink = Sink::default();
        let mut bulk = Bulk::new(BulkParams { fill: 90, budget });
        let merk = bulk.begin();
        give(&mut bulk, &mut sink, merk, 0, nodes, &mut 0);
        let built = bulk.end(&mut sink, merk).expect("the Merk");
        bulk.place(&mut sink, built).expect("a place for its root");
        (
            bulk.finish(&mut sink).expect("nothing is left"),
            sink.written,
        )
    });
    (report, written, held)
}

#[test]
fn a_merk_of_150_000_nodes_is_built_within_its_budget() {
    const NODES: u64 = 150_000;
    // In one piece it holds all of it: tens of mebibytes.
    let (whole, pages, held_whole) = build(NODES, usize::MAX);
    assert_eq!(whole.stretches, 0);
    assert!(
        held_whole > 48 << 20,
        "held {held_whole} bytes in one piece"
    );
    // Its own account is no less than what the allocator saw.
    assert!(
        whole.held_peak >= held_whole,
        "{} of {held_whole}",
        whole.held_peak
    );
    assert!(whole.values.shared_pages > 100 && whole.values.own_pages > 1_000);
    for budget in [4 << 20, 16 << 20] {
        let (report, written, held) = build(NODES, budget);
        assert!(report.stretches > 0);
        assert!(
            held <= budget,
            "held {held} bytes under a budget of {budget}"
        );
        assert!(
            report.held_peak <= budget,
            "{} by its own account",
            report.held_peak
        );
        // It follows the budget, and is not far below it.
        assert!(
            held > budget / 2,
            "held {held} bytes under a budget of {budget}"
        );
        assert_eq!(report.nodes, whole.nodes);
        assert!(
            written >= pages && written < pages + pages / 20,
            "{written} pages for {pages}"
        );
    }
}

#[test]
fn the_builder_of_a_flat_tree_holds_a_page_of_each_level() {
    let ((root, counts), held) = most_held(|| {
        let mut sink = Sink::default();
        let mut flat = FlatBulk::new(90);
        let value = [7u8; 120];
        for row in 0..200_000u64 {
            let mut key = vec![2u8; 38];
            key.extend_from_slice(&row.to_be_bytes());
            flat.push(&mut sink, &key, &value).expect("a row");
        }
        flat.finish(&mut sink).expect("a tree")
    });
    assert!(root.is_some());
    assert_eq!(counts.rows, 200_000);
    assert!(counts.leaves > 5_000 && counts.branches > 10, "{counts:?}");
    // Three levels, each a page of entries with their keys.
    assert!(held < 64 << 10, "held {held} bytes");
}
