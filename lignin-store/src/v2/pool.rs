//! The pool: images in memory, asked by place.
//!
//! With a table for every state, one page number names several images at
//! once, so the pool is asked by the place an image lies at and never by
//! the page number alone. An image comes into the pool once it was held
//! against its place and its number ([`held`](super::image::held)), and
//! the bytes of a frame never change: a place that is written again gets
//! another frame, and whoever holds the old one keeps it.
//!
//! A frame is evicted only when the pool alone holds it. What holds a
//! frame beside the pool is a [`Pin`] of a reader, or the top of the
//! spine of a view, which the store keeps for as long as the view lives.
//!
//! A frame comes in by a read, and at the hand-over of a write-back,
//! which brings in what it wrote with no read (`write`, W16). It leaves
//! when the hand evicts it, and when its place is free or is written
//! again (`Pool::forget`).

use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    ops::Deref,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
    },
};

use lignin_format::v2::{Image, PageNumber, Place, PAGE_SIZE};

use super::{error::Error, image::ImageFault};

/// One image in memory, with the place it lies at and the page number it
/// names itself by.
pub(crate) struct Frame {
    image: Image,
    page: PageNumber,
    place: Place,
}

impl Frame {
    /// A frame for the image of `page` at `place`, to be filled.
    pub(crate) fn blank(page: PageNumber, place: Place) -> Arc<Self> {
        Arc::new(Self {
            image: [0; PAGE_SIZE],
            page,
            place,
        })
    }

    /// A frame of the image `image` of `page` at `place`.
    pub(crate) fn of(image: &Image, page: PageNumber, place: Place) -> Arc<Self> {
        Arc::new(Self {
            image: *image,
            page,
            place,
        })
    }

    /// The bytes of a frame that nobody else holds yet, to fill them.
    pub(crate) fn fill(frame: &mut Arc<Self>) -> Option<&mut Image> {
        Arc::get_mut(frame).map(|frame| &mut frame.image)
    }

    pub(crate) fn image(&self) -> &Image {
        &self.image
    }
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Frame({:?} at {:?})", self.page, self.place)
    }
}

/// An image, held in memory for as long as this is. A clone holds it as
/// long as the pin it was made from does.
#[derive(Clone)]
pub struct Pin<'a>(Held<'a>);

#[derive(Clone)]
enum Held<'a> {
    /// A page of the top of the spine: the view keeps it, and the pin
    /// borrows it from the view.
    Kept(&'a Image),
    /// A frame of the pool, or one that was read for this pin alone.
    Frame(Arc<Frame>),
}

impl<'a> Pin<'a> {
    pub(crate) fn kept(image: &'a Image) -> Self {
        Self(Held::Kept(image))
    }

    pub(crate) fn frame(frame: Arc<Frame>) -> Self {
        Self(Held::Frame(frame))
    }
}

impl Deref for Pin<'_> {
    type Target = Image;

    #[inline]
    fn deref(&self) -> &Image {
        match &self.0 {
            Held::Kept(image) => image,
            Held::Frame(frame) => &frame.image,
        }
    }
}

impl std::fmt::Debug for Pin<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Held::Kept(_) => "Pin(kept by the view)",
            Held::Frame(_) => "Pin(a frame)",
        })
    }
}

/// A hasher for the four bytes of a place: one multiplication. A place is
/// no bytes of a user.
#[derive(Default)]
struct Mix(u64);

impl Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u32(u32::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = (self.0 ^ u64::from(value))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(26);
    }
}

fn key(place: Place) -> u32 {
    u32::from_le_bytes(place.encode())
}

fn mixed(key: u32) -> u64 {
    let mut mix = Mix::default();
    mix.write_u32(key);
    mix.finish()
}

struct Entry {
    frame: Arc<Frame>,
    /// Whether the frame was asked for since the hand last came by.
    asked: AtomicBool,
    /// Where the ring has the frame's place: a frame that leaves the pool
    /// is taken out of the ring with no search for it.
    at: usize,
}

#[derive(Default)]
struct Shard {
    frames: HashMap<u32, Entry, BuildHasherDefault<Mix>>,
    /// The places of the frames, in the order the hand goes round them.
    ring: Vec<u32>,
    hand: usize,
}

/// What the pool counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Frames that came into the pool.
    pub inserted: u64,
    /// Frames that were evicted to make room.
    pub evicted: u64,
    /// Frames that came in while every frame of their part of the pool was
    /// held: the pool is then larger than it was made.
    pub overflowed: u64,
    /// The frames in the pool now.
    pub frames: u64,
}

/// The pool.
pub(crate) struct Pool {
    shards: Box<[RwLock<Shard>]>,
    /// How many frames a shard has room for.
    room: usize,
    inserted: AtomicU64,
    evicted: AtomicU64,
    overflowed: AtomicU64,
}

fn read(shard: &RwLock<Shard>) -> RwLockReadGuard<'_, Shard> {
    shard
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write(shard: &RwLock<Shard>) -> RwLockWriteGuard<'_, Shard> {
    shard
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Pool {
    /// The most shards a pool has.
    const SHARDS: usize = 64;

    /// A pool with room for `frames` frames, and at least one.
    pub(crate) fn new(frames: usize) -> Self {
        let frames = frames.max(1);
        // A shard has room for at least eight frames where the pool has.
        let most = (frames / 8).clamp(1, Self::SHARDS);
        let shards = 1 << (usize::BITS - 1 - most.leading_zeros());
        Self {
            shards: (0..shards).map(|_| RwLock::default()).collect(),
            room: frames.div_ceil(shards),
            inserted: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            overflowed: AtomicU64::new(0),
        }
    }

    fn shard(&self, key: u32) -> &RwLock<Shard> {
        &self.shards[(mixed(key) >> 40) as usize & (self.shards.len() - 1)]
    }

    /// The frame of the image at `place`, if the pool has it. It is the
    /// image of `page`, or the table that named the place is wrong.
    #[cfg(test)]
    pub(crate) fn get(&self, page: PageNumber, place: Place) -> Result<Option<Arc<Frame>>, Error> {
        self.find(page, place)
    }

    /// The frame of the image at `place`, if the pool has it. It is the
    /// image of `page`, or the table that named the place is wrong. The
    /// frame counts as asked for, which keeps it a turn of the hand
    /// longer.
    #[inline]
    pub(crate) fn find(&self, page: PageNumber, place: Place) -> Result<Option<Arc<Frame>>, Error> {
        let key = key(place);
        let shard = read(self.shard(key));
        let Some(entry) = shard.frames.get(&key) else {
            return Ok(None);
        };
        if entry.frame.page != page {
            return Err(another_page(page, place, entry.frame.page));
        }
        if !entry.asked.load(Ordering::Relaxed) {
            entry.asked.store(true, Ordering::Relaxed);
        }
        Ok(Some(Arc::clone(&entry.frame)))
    }

    /// As [`Self::find`], and the frame does not count as asked for. A
    /// reader of the background asks so: the pool then evicts what it
    /// would evict with no such reader.
    pub(crate) fn peek(&self, page: PageNumber, place: Place) -> Result<Option<Arc<Frame>>, Error> {
        let key = key(place);
        let shard = read(self.shard(key));
        let Some(entry) = shard.frames.get(&key) else {
            return Ok(None);
        };
        if entry.frame.page != page {
            return Err(another_page(page, place, entry.frame.page));
        }
        Ok(Some(Arc::clone(&entry.frame)))
    }

    /// How many frames the pool was made for.
    pub(crate) fn room(&self) -> usize {
        self.room * self.shards.len()
    }

    /// Whether the pool has a frame for `place`. The frame does not count
    /// as asked for.
    pub(crate) fn holds(&self, place: Place) -> bool {
        let key = key(place);
        read(self.shard(key)).frames.contains_key(&key)
    }

    /// Brings `frame` into the pool and answers the frame that the pool
    /// has for its place from now on: `frame`, or the one that another
    /// reader brought in first.
    pub(crate) fn insert(&self, frame: Arc<Frame>) -> Result<Arc<Frame>, Error> {
        let key = key(frame.place);
        let mut shard = write(self.shard(key));
        if let Some(entry) = shard.frames.get(&key) {
            if entry.frame.page != frame.page {
                return Err(another_page(frame.page, frame.place, entry.frame.page));
            }
            return Ok(Arc::clone(&entry.frame));
        }
        self.put(&mut shard, key, Arc::clone(&frame));
        Ok(frame)
    }

    /// Puts `frame` into the pool in the place of what the pool had for
    /// its place: the image of a place that was written again.
    pub(crate) fn replace(&self, frame: Arc<Frame>) {
        let key = key(frame.place);
        let mut shard = write(self.shard(key));
        match shard.frames.get_mut(&key) {
            Some(entry) => {
                entry.frame = frame;
                *entry.asked.get_mut() = true;
            }
            None => self.put(&mut shard, key, frame),
        }
    }

    /// Takes the frame of `place` out of the pool, if it has one: the
    /// place holds no image any more. Whoever holds the frame keeps it.
    pub(crate) fn forget(&self, place: Place) {
        let key = key(place);
        let mut shard = write(self.shard(key));
        let Some(entry) = shard.frames.remove(&key) else {
            return;
        };
        debug_assert_eq!(shard.ring.get(entry.at), Some(&key));
        // The last place of the ring takes the place of the one that
        // leaves, and its entry is told so.
        shard.ring.swap_remove(entry.at);
        if let Some(moved) = shard.ring.get(entry.at).copied()
            && let Some(there) = shard.frames.get_mut(&moved)
        {
            there.at = entry.at;
        }
    }

    /// The places of the frames in the order the hand goes round them,
    /// shard by shard, each entry held to the place the ring has it at.
    #[cfg(test)]
    pub(crate) fn rings(&self) -> Vec<Vec<u32>> {
        (self.shards.iter())
            .map(|shard| {
                let shard = read(shard);
                assert_eq!(shard.ring.len(), shard.frames.len());
                for (at, key) in shard.ring.iter().enumerate() {
                    assert_eq!(shard.frames.get(key).map(|entry| entry.at), Some(at));
                }
                shard.ring.clone()
            })
            .collect()
    }

    /// Says that the frame of `place` need not stay: the hand takes it the
    /// next time it comes by, unless it is asked for before.
    #[cfg(test)]
    pub(crate) fn retire(&self, place: Place) {
        let key = key(place);
        if let Some(entry) = read(self.shard(key)).frames.get(&key) {
            entry.asked.store(false, Ordering::Relaxed);
        }
    }

    fn put(&self, shard: &mut Shard, key: u32, frame: Arc<Frame>) {
        // The frame comes in at the end of the ring, unless it takes the
        // place of one that is evicted.
        let mut entry = Entry {
            frame,
            asked: AtomicBool::new(true),
            at: shard.ring.len(),
        };
        self.inserted.fetch_add(1, Ordering::Relaxed);
        if shard.frames.len() < self.room {
            shard.frames.insert(key, entry);
            shard.ring.push(key);
            return;
        }
        // The hand goes round at most twice: once to clear what was asked
        // for, once to find what was not asked for since.
        for _ in 0..2 * shard.ring.len() {
            let at = shard.hand % shard.ring.len();
            shard.hand = at + 1;
            let candidate = shard.ring[at];
            let evict = (shard.frames.get(&candidate)).is_some_and(|there| {
                Arc::strong_count(&there.frame) == 1 && !there.asked.swap(false, Ordering::Relaxed)
            });
            if evict {
                shard.frames.remove(&candidate);
                self.evicted.fetch_add(1, Ordering::Relaxed);
                shard.ring[at] = key;
                entry.at = at;
                shard.frames.insert(key, entry);
                return;
            }
        }
        // Every frame is held: the shard grows.
        self.overflowed.fetch_add(1, Ordering::Relaxed);
        shard.frames.insert(key, entry);
        shard.ring.push(key);
    }

    /// What the pool counted.
    pub(crate) fn stats(&self) -> PoolStats {
        PoolStats {
            inserted: self.inserted.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
            overflowed: self.overflowed.load(Ordering::Relaxed),
            frames: self
                .shards
                .iter()
                .map(|shard| read(shard).frames.len() as u64)
                .sum(),
        }
    }
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("shards", &self.shards.len())
            .field("room", &self.room)
            .field("stats", &self.stats())
            .finish()
    }
}

#[cold]
fn another_page(page: PageNumber, place: Place, found: PageNumber) -> Error {
    Error::Image {
        page,
        place,
        fault: ImageFault::Format(lignin_format::v2::Error::WrongNumber {
            found: found.get(),
            expected: page.get(),
        }),
    }
}

/// The pages of the top of the spine of one view, kept in memory for as
/// long as the view is: found by page number, with no lock and no count
/// to change.
#[derive(Default, Clone)]
pub(crate) struct Top {
    /// Open addressing by the page number, at most half full.
    slots: Box<[Option<Arc<Frame>>]>,
    len: usize,
}

impl Top {
    /// The top that keeps `frames`.
    pub(crate) fn of(frames: Vec<Arc<Frame>>) -> Self {
        if frames.is_empty() {
            return Self::default();
        }
        let size = (2 * frames.len()).next_power_of_two();
        let mut slots: Box<[Option<Arc<Frame>>]> = (0..size).map(|_| None).collect();
        let mut len = 0;
        for frame in frames {
            let mut at = mixed(frame.page.get()) as usize & (size - 1);
            loop {
                match &slots[at] {
                    Some(there) if there.page == frame.page => break,
                    Some(_) => at = (at + 1) & (size - 1),
                    None => {
                        slots[at] = Some(frame);
                        len += 1;
                        break;
                    }
                }
            }
        }
        Self { slots, len }
    }

    /// The frame of `page`, if the top keeps it.
    #[inline]
    pub(crate) fn get(&self, page: PageNumber) -> Option<&Arc<Frame>> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut at = mixed(page.get()) as usize & mask;
        loop {
            match &self.slots[at] {
                Some(frame) if frame.page == page => return Some(frame),
                Some(_) => at = (at + 1) & mask,
                None => return None,
            }
        }
    }

    /// How many pages the top keeps.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The frames the top keeps.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> impl Iterator<Item = &Arc<Frame>> + '_ {
        self.slots.iter().flatten()
    }
}

impl std::fmt::Debug for Top {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Top({} pages)", self.len)
    }
}

#[cfg(test)]
mod tests;
