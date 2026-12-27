//! What a read of a page of the new store costs, for a counter of
//! instructions.
//!
//! The measurement of LigninDB task PERF-12-U4. A run does one thing and
//! prints one line, and the instructions of a read are the difference of
//! two runs that differ in their count of reads, over that difference:
//! what opening the store and starting the threads costs is in both.
//!
//! ```text
//! v2_page_in make DIR PAGES            a store of PAGES pages in DIR
//! v2_page_in miss DIR READS            READS pages in turn through a pool
//!                                      of 64 frames: each is read from
//!                                      its file, held against its place
//!                                      and its number, and put into the
//!                                      pool in the place of another
//! v2_page_in hit DIR READS THREADS     READS reads a thread of pages that
//!                                      are in the pool
//! v2_page_in kept DIR READS THREADS    the same of pages that the view
//!                                      keeps as the top of the spine
//! v2_page_in background DIR READS      READS pages in turn through a view
//!                                      of the background: read and held,
//!                                      and not put into the pool
//! v2_page_in today PAGES READS THREADS READS reads a thread of a page
//!                                      version in the pool of the store
//!                                      before this one
//! v2_page_in turns DIR READS THREADS   the turns of `hit` with no read:
//!                                      what the loop itself costs
//! ```
//!
//! It is run as `perf stat -e instructions:u v2_page_in ...`.

use std::{
    hint::black_box,
    path::{Path, PathBuf},
    sync::Arc,
};

use lignin_format::{
    v2::{long_page, Counter, PageNumber},
    CommitVersion, PageId, PageSize,
};
use lignin_io::StdVfs;
use lignin_store::{
    cache::{BufferPool, Loaded, PoolConfig},
    v2::{First, Load, Options, Pages, Places, Store, View},
};

type Failure = Box<dyn std::error::Error + Send + Sync>;

fn page(number: u32) -> PageNumber {
    PageNumber::new(number).expect("a page number")
}

fn make(dir: &Path, pages: u32) -> Result<(), Failure> {
    let mut making = Store::make(Arc::new(StdVfs), dir, Options::default())?;
    for _ in 0..pages {
        let number = making.number()?;
        let place = making.place()?;
        let image = long_page(number, &number.get().to_le_bytes(), place)?;
        making.write(number, place, &image)?;
    }
    let first = First {
        covers: CommitVersion::EMPTY,
        counter: Counter::NONE,
        flat_root: None,
    };
    drop(making.finish(first)?);
    println!("made {pages} pages in {}", dir.display());
    Ok(())
}

/// Reads `reads` pages through `view`, the page of each read a stride
/// further on among the first `among`, and answers a sum of their bytes.
fn read(view: &View, among: u32, reads: u64, from: u64) -> Result<u64, Failure> {
    let mut sum = 0;
    for turn in 0..reads {
        let number = 1 + ((from + turn) * 7_919 % u64::from(among)) as u32;
        let pin = view.page(page(number))?;
        sum += u64::from(black_box(pin[7]));
    }
    Ok(sum)
}

fn threads(count: usize, run: impl Fn(u64) -> Result<u64, Failure> + Sync) -> Result<u64, Failure> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..count as u64)
            .map(|thread| {
                let run = &run;
                scope.spawn(move || run(thread))
            })
            .collect();
        let mut sum = 0;
        for handle in handles {
            sum += handle.join().expect("a reader")?;
        }
        Ok(sum)
    })
}

fn open(dir: &Path, frames: usize) -> Result<(Store, u32), Failure> {
    let options = Options {
        pool_bytes: frames * 4096,
        ..Options::default()
    };
    let store = Store::open(Arc::new(StdVfs), dir, options)?;
    let pages = store.view().table().len() as u32;
    Ok((store, pages))
}

fn today(pages: u32, reads: u64, count: usize) -> Result<u64, Failure> {
    let version = CommitVersion::new(1).expect("a version");
    let size = PageSize::DEFAULT;
    let pool = BufferPool::new(PoolConfig {
        page_size: size,
        capacity: 2 * pages as usize * (size.get() + 512),
    })?;
    for number in 1..=pages {
        let id = PageId::new(number).expect("a page id");
        let miss = pool.get(id, version).expect_err("an empty pool");
        let mut blank = pool.blank();
        blank.fill(number as u8);
        let Loaded::Page(_) = pool.install_loaded(blank, miss, version, None)? else {
            return Err("another reader loaded the page".into());
        };
    }
    threads(count, |thread| {
        let mut sum = 0;
        for turn in 0..reads {
            let number = 1 + (thread * 1_000 + turn) * 7_919 % u64::from(pages);
            let id = PageId::new(number as u32).expect("a page id");
            let Ok(pin) = pool.get(id, version) else {
                return Err("a page version left the pool".into());
            };
            sum += u64::from(black_box(pin[7]));
        }
        Ok(sum)
    })
}

/// Reads `reads` pages of the first `pages` in turn, so that no page is
/// asked for again before sixty-four others were.
fn in_turn<P: Pages>(view: &P, reads: u64, pages: u32) -> Result<u64, Failure> {
    let mut sum = 0;
    for turn in 0..reads {
        let pin = view.page(page(1 + (turn % u64::from(pages)) as u32))?;
        sum += u64::from(black_box(pin[7]));
    }
    Ok(sum)
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| -> Result<u64, Failure> {
        let text = args.get(at).ok_or("an argument is missing")?;
        Ok(text.parse()?)
    };
    let mode = args.first().map(String::as_str).unwrap_or("");
    let dir = PathBuf::from(args.get(1).cloned().unwrap_or_default());
    let (reads, sum, stats) = match mode {
        "make" => return make(&dir, number(2)? as u32),
        "miss" | "background" => {
            let (store, pages) = open(&dir, 64)?;
            let view = store.view();
            let reads = number(2)?;
            let sum = if mode == "miss" {
                in_turn(&view, reads, pages)?
            } else {
                in_turn(&view.for_background(), reads, pages)?
            };
            (reads, sum, store.stats())
        }
        "hit" | "kept" => {
            let (store, pages) = open(&dir, 4 * 65_536)?;
            let among = pages.min(256);
            let view = if mode == "kept" {
                let top: Vec<_> = (1..=among).map(|number| (page(number), 1)).collect();
                store.keep_top(&top)?
            } else {
                let view = store.view();
                for number in 1..=among {
                    view.page(page(number))?;
                }
                view
            };
            let (reads, count) = (number(2)?, number(3)? as usize);
            let sum = threads(count, |thread| read(&view, among, reads, thread * 1_000))?;
            (reads * count as u64, sum, store.stats())
        }
        "turns" => {
            let (store, pages) = open(&dir, 64)?;
            let among = pages.min(256);
            let (reads, count) = (number(2)?, number(3)? as usize);
            let sum = threads(count, |thread| {
                let mut sum = 0;
                for turn in 0..reads {
                    let number = 1 + ((thread * 1_000 + turn) * 7_919 % u64::from(among)) as u32;
                    sum += u64::from(black_box(page(number)).get() as u8);
                }
                Ok(sum)
            })?;
            (reads * count as u64, sum, store.stats())
        }
        "today" => {
            let (pages, reads, count) = (number(1)? as u32, number(2)?, number(3)? as usize);
            let sum = today(pages, reads, count)?;
            println!("today reads={} sum={sum}", reads * count as u64);
            return Ok(());
        }
        _ => {
            return Err("usage: v2_page_in make|miss|hit|kept|background|today|turns ...".into());
        }
    };
    println!(
        "{mode} reads={reads} sum={sum} brought_in={} inserted={} evicted={} frames={}",
        stats.brought_in, stats.pool.inserted, stats.pool.evicted, stats.pool.frames
    );
    Ok(())
}
