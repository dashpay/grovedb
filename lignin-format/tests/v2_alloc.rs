//! Reading a page of the new store allocates nothing: not opening it, not
//! a record or an entry and any of its fields, not a search, and not the
//! check of the whole page.
//!
//! The test binary runs under an allocator that counts every allocation made
//! on the calling thread.

mod v2_pages;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
};

use lignin_format::v2::{
    kind_at, EntryValue, Found, LongIndexPage, LongPage, SpinePage, TableDirectoryPage, TablePage,
    Value, ValuePage,
};
use v2_pages::*;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

struct CountingAllocator;

impl CountingAllocator {
    fn count() {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
    }
}

// SAFETY: every method counts and then hands its arguments, unchanged, to
// the same method of `System`, so the memory is what `System` gives and takes
// back under the contract the caller keeps. Counting adds to thread-local
// cells that are constants at first and have no destructor, so it allocates
// nothing, and it cannot unwind short of a count that overflows 64 bits.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::count();
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc`, which
        // is the contract of `System.alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::count();
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc_zeroed`, which
        // is the contract of `System.alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::count();
        // SAFETY: the caller keeps the contract of `GlobalAlloc::realloc`, which
        // is the contract of `System.realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller keeps the contract of `GlobalAlloc::dealloc`, which
        // is the contract of `System.dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn allocations_during<T>(work: impl FnOnce() -> T) -> (T, u64) {
    let before = ALLOCATIONS.get();
    let result = work();
    (result, ALLOCATIONS.get() - before)
}

#[test]
fn reading_a_page_of_the_new_store_allocates_nothing() {
    let (spine, own, shared) = (spine_page(), value_page_own(), value_page_shared());
    let (long, index) = (long_page_of(0), long_index());
    let (table, directory) = (table(), table_directory());
    let places = table_places();
    let value = outside_value();
    let (sum, allocations) = allocations_during(|| {
        let mut sum = 0u64;
        // A spine page: opened with its checksum and taken again as a pool
        // holds it, every record with each of its fields, the searches,
        // and the whole check.
        let spine_number = number(SPINE);
        let page = SpinePage::open(black_box(&spine), spine_number, place_of(spine_number))
            .expect("the page opens");
        let again = SpinePage::from_opened(black_box(&spine)).expect("an image that opened");
        sum += again.slots() as u64;
        for index in 0..page.slots() {
            let Some(record) = page.record(slot(index)).expect("a slot reads") else {
                continue;
            };
            sum += record.identity().expect("an identity").get();
            sum += record.key().expect("a key").len() as u64;
            for link in [record.left(), record.right()] {
                if let Some(link) = link.expect("a link") {
                    sum += u64::from(link.hash[0]) + link.aggregate.len() as u64;
                }
            }
            for child in [record.left_child(), record.right_child()] {
                sum += child
                    .expect("a link")
                    .map_or(0, |child| child.slot().index() as u64);
            }
            sum += record.feature().expect("a feature").len() as u64;
            sum += record
                .value_hash()
                .expect("a value hash")
                .map_or(0, |hash| u64::from(hash[0]));
            if let lignin_format::v2::Hosting::Merks(merks) = record.hosting().expect("a hosting") {
                sum += merks.iter().count() as u64 + merks.len() as u64;
            }
            sum += match record.value().expect("a value") {
                Value::Inline(value) => value.len() as u64,
                Value::Outside { len, .. } => u64::from(len),
            };
            sum += record.lengths().expect("the lengths").value as u64;
            sum += record.merk_record_len().expect("a length");
            sum += record.node().expect("a node").key.len() as u64;
        }
        for key in [&b"f"[..], b"m", b"z", b"a"] {
            sum += match page.find(slot(0), key).expect("a way") {
                Found::Here(slot) | Found::Nowhere(slot) => slot.index() as u64,
                Found::Elsewhere(place) => u64::from(place.page().get()),
            };
            let found = page.find_with(slot(0), key, |record| {
                sum += record.merk_record_len()?;
                Ok(())
            });
            found.expect("a way");
        }
        sum += page.nodes().count() as u64;
        page.check().expect("in its one form");

        // The value pages: an entry by its position and by its identity, a
        // long value's list, the links of the page, and the whole check.
        for (image, raw, wanted) in [(&own, VALUES_OWN, 9), (&shared, VALUES_SHARED, 5)] {
            let page = ValuePage::open(black_box(image), number(raw), place_of(number(raw)))
                .expect("the page opens");
            let again = ValuePage::from_opened(black_box(image)).expect("an image that opened");
            sum += u64::from(again.is_own()) + again.count() as u64;
            sum += page.next().map_or(0, |next| u64::from(next.get()));
            sum += page.before().map_or(0, |before| u64::from(before.get()));
            for position in 0..page.count() {
                let entry = page.entry(position).expect("reads").expect("an entry");
                sum += entry.identity.get() + entry.key.len() as u64 + entry.value.len() as u64;
            }
            let (position, entry) = (page.find(identity(wanted)))
                .expect("reads")
                .expect("found");
            sum += position as u64;
            if let EntryValue::Long { list, tail, .. } = entry.value {
                for listed in list.iter() {
                    sum += u64::from(listed.expect("a number").get());
                }
                sum += tail.len() as u64 + list.get(1).expect("reads").map_or(0, |_| 1);
            }
            sum += page.entries().count() as u64;
            page.check().expect("in its one form");
        }

        // The pages of a long value.
        let long_number = number(LONG[0]);
        let page = LongPage::open(black_box(&long), long_number, place_of(long_number))
            .expect("the page opens");
        sum += page.bytes().len() as u64;
        sum += (LongPage::from_opened(black_box(&long))
            .expect("opened")
            .bytes())
        .len() as u64;
        page.check().expect("in its one form");
        let index_number = number(LONG_INDEX);
        let page = LongIndexPage::open(black_box(&index), index_number, place_of(index_number))
            .expect("the page opens");
        sum += u64::from(page.level()) + page.pages().len() as u64;
        for listed in page.pages().iter() {
            sum += u64::from(listed.expect("a number").get());
        }
        sum += u64::from(
            LongIndexPage::from_opened(black_box(&index))
                .expect("opened")
                .level(),
        );
        page.check().expect("in its one form");

        // The pages of the table.
        let page = TablePage::open(black_box(&table), 0, table_place(0)).expect("the page opens");
        for position in 0..=page.count() {
            sum +=
                (page.place(position).expect("reads")).map_or(0, |place| u64::from(place.index()));
        }
        sum += TablePage::from_opened(black_box(&table))
            .expect("opened")
            .count() as u64;
        page.check().expect("in its one form");
        let page = TableDirectoryPage::open(black_box(&directory), 0, table_place(1))
            .expect("the page opens");
        sum += (page.place(0).expect("reads")).map_or(0, |place| u64::from(place.index()));
        sum += (TableDirectoryPage::from_opened(black_box(&directory)).expect("opened")).count()
            as u64;
        page.check().expect("in its one form");
        sum += u64::from(
            kind_at(black_box(&table), table_place(0))
                .expect("a kind")
                .code(),
        );
        sum
    });
    assert_eq!(allocations, 0);
    // The loops read what the pages hold.
    assert!(sum > value.len() as u64 + places.len() as u64);
}
