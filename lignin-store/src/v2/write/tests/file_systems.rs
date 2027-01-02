//! The store through the file layer of the system, on a file system that
//! whoever runs the tests names: the links of a checkpoint and their
//! counts, the guard of an open checkpoint, the release, the holes by
//! the blocks that the system says the files hold, the directory of a
//! checkpoint that is removed under its handle, and a device that takes
//! no more.
//!
//! They are run by hand, one file system at a time, and print what each
//! step answered (`docs/lignindb/v2-store.md`, section 14, has what they
//! answered where they were run):
//!
//! ```text
//! LIGNIN_FS_DIR=/mnt/tried cargo test -p lignin-store --lib -- --ignored --nocapture \
//!     --exact v2::write::tests::file_systems::on_a_given_file_system_a_checkpoint_holds_its_pin_and_its_room_comes_back
//! LIGNIN_FULL_FS=/mnt/own cargo test -p lignin-store --lib -- --ignored --nocapture \
//!     --exact v2::write::tests::file_systems::on_a_given_device_that_is_full_the_steps_bring_room_back
//! ```
//!
//! **The second fills the file system of its directory.** It is given a
//! file system of its own: one that was made for it, in a loop file or
//! on a device that holds nothing else, and that nothing else uses
//! while it runs. A directory of a file system that is shared is not
//! enough, since nothing else can write there until the test has ended.
//! The test does not find out whose the file system is. It stops
//! where its filler has taken 2 GiB and the device still takes more,
//! removes the filler and fails. Where the test is killed, its files
//! stay in a directory of its own under the one that was named
//! (`.tmp…`) and are removed by hand.
//!
//! What the tests write to fill a device does not pack and no two
//! pieces of it are alike. On a file system that packs or shares what
//! is written all the same, their counts of bytes are no measure of
//! room.

use std::{io, os::unix::fs::MetadataExt};

use super::{
    full::of_a_full_device,
    inherit::{one_pin, reads_pages},
    marks::taken,
    *,
};
use crate::v2::{
    files::page_file_name,
    mark::{pin_mark_name, stand_mark_name, PINS_DIR, STANDS_DIR},
    write::GivenBack,
};

/// The pages a store of these tests is made with, and how many of them
/// its write-backs write again.
const MANY: u32 = 4_096;
const AGAIN: u32 = 1_024;
/// The bytes of a place, and the 512-byte blocks of one, as the system
/// counts what a file holds.
const PLACE: u64 = lignin_format::v2::PAGE_SIZE as u64;
const BLOCKS_OF_A_PLACE: u64 = PLACE / 512;
/// The bytes of the file that the caller of a store keeps for a full
/// device.
const RESERVE: usize = 1 << 20;
/// The most that the filler of a device takes: a file system that takes
/// this and more is not one that was made for the test.
const MOST: u64 = 2 << 30;

/// The directory that the variable `name` gives.
fn given(name: &str) -> PathBuf {
    match std::env::var_os(name) {
        Some(dir) => PathBuf::from(dir),
        None => panic!("{name} names a directory"),
    }
}

/// A store of `count` long pages in `dir`, made through `vfs`, with a
/// commit above its making, and what its state says.
fn a_store_of(vfs: &Arc<dyn Vfs>, dir: &Path, count: u32) -> (Store, Expected, u64) {
    let mut making = Store::make(Arc::clone(vfs), dir, in_order()).expect("a making");
    for _ in 0..count {
        let number = making.number().expect("a number");
        let place = making.place().expect("a place");
        let image = long_page(number, &payload(number.get(), 0), place).expect("a long page");
        making.write(number, place, &image).expect("a write");
    }
    let store = (making.finish(First {
        covers: version(MADE_AT),
        counter: Counter::at(Identity::new(COUNTER).expect("an identity")),
        flat_root: None,
    }))
    .expect("a store");
    (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");
    let pages = (1..=count).map(|number| (number, 0)).collect();
    (store, pages, MADE_AT + 1)
}

/// Two write-backs of `store`, each behind a commit, that write its
/// first `AGAIN` pages again. The places of the first are free behind
/// the second. Those that the pages had before are free where no pin
/// holds them.
fn goes_on(store: &Store, pages: &mut Expected, last: &mut u64) {
    let again: Vec<u32> = (1..=AGAIN).collect();
    for salt in [1, 2] {
        *last += 1;
        (store.commit(&group(*last, &[]), None)).expect("a commit");
        let (made, _) = write_back(store, *last, &again, 0, &[], salt).expect("a write-back");
        drop(made.hand_over().expect("a hand-over"));
    }
    pages.extend(again.iter().map(|number| (*number, 2)));
}

/// Whether the file system of `dir` makes a second name for a file in
/// it, asked through the file layer and apart from any store.
fn makes_links(vfs: &Arc<dyn Vfs>, dir: &Path) -> bool {
    let (one, two) = (dir.join("one"), dir.join("two"));
    drop((vfs.open(&one, OpenMode::Write(Create::New))).expect("a file"));
    let made = match vfs.hard_link(&one, &two) {
        Ok(()) => {
            assert_eq!(vfs.links(&one).expect("the names of a file"), 2);
            std::fs::remove_file(&two).expect("the second name goes");
            assert_eq!(vfs.links(&one).expect("the names of a file"), 1);
            true
        }
        Err(error) => {
            eprintln!("fs: asked by itself, the file system refuses a link: {error}");
            false
        }
    };
    std::fs::remove_file(&one).expect("the file goes");
    made
}

/// Whether the file layer makes a hole in a file of `dir`, asked apart
/// from any store: two places are written and synced, and a hole is
/// asked for of the first. `Unsupported` is the file layer's word for a
/// file system, or a system, with no holes.
fn makes_holes(vfs: &Arc<dyn Vfs>, dir: &Path) -> bool {
    let path = dir.join("holes");
    let file = (vfs.open(&path, OpenMode::Write(Create::New))).expect("a file");
    (file.write_at(&vec![0xC3; 2 * PLACE as usize], 0)).expect("a write");
    file.sync_all().expect("a sync");
    let made = match file.punch_hole(0, PLACE) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::Unsupported => false,
        Err(error) => panic!("a hole: {error}"),
    };
    drop(file);
    std::fs::remove_file(&path).expect("the file goes");
    made
}

/// The 512-byte blocks that the system says the page files of the store
/// in `dir` hold, and the blocks that their lengths come to. The system
/// is asked by the names of the files: none is opened, so what a file
/// system does when a file is closed is not in the answer. The store
/// has synced what it wrote there.
fn blocks_of_the_pages(dir: &Path) -> (u64, u64) {
    let (mut blocks, mut of_the_lengths) = (0, 0);
    for entry in std::fs::read_dir(dir.join(PAGES_DIR)).expect("the page files") {
        let said = std::fs::metadata(entry.expect("a name").path()).expect("a page file");
        blocks += said.blocks();
        of_the_lengths += said.len().div_ceil(512);
    }
    (blocks, of_the_lengths)
}

/// Whether `one` and `other` are names of one file.
fn one_file(one: &Path, other: &Path) -> bool {
    let (first, second) = (
        std::fs::metadata(one).expect("the first name"),
        std::fs::metadata(other).expect("the second name"),
    );
    (first.dev(), first.ino()) == (second.dev(), second.ino())
}

/// How many names the file has that `one` and `other` both name: the two
/// are names of one file, and the system counts the same names from
/// either.
fn names_of_one_file(vfs: &Arc<dyn Vfs>, one: &Path, other: &Path) -> u64 {
    assert!(
        one_file(one, other),
        "{} and {} are two files",
        one.display(),
        other.display()
    );
    let names = vfs.links(one).expect("the names of a file");
    assert_eq!(vfs.links(other).expect("the names of a file"), names);
    names
}

/// The page files of the checkpoint in `to`, each by the name that the
/// store in `dir` has for a file of that number and by its own, and
/// whether the checkpoint inherited it.
fn page_files_of(vfs: &Arc<dyn Vfs>, dir: &Path, to: &Path) -> Vec<(PathBuf, PathBuf, bool)> {
    let manifest = (read_manifest(&**vfs, to).expect("a manifest that reads")).expect("a manifest");
    (manifest.files.iter())
        .filter(|file| file.kind() == FileKind::Pages)
        .map(|file| {
            let name = page_file_name(file.number() as u8);
            (
                dir.join(PAGES_DIR).join(&name),
                to.join(PAGES_DIR).join(&name),
                file.state() == FileState::Inherited,
            )
        })
        .collect()
}

/// Holds what a call of `give_back` says to what it was to punch and to
/// what the system says of the page files: where the file layer makes
/// holes, the call punches the `expected` places, leaves none, and the
/// system counts a place's blocks fewer for each; where it makes none,
/// the call says so and the blocks are as they were.
fn holes_are_blocks(
    what: &str,
    given: GivenBack,
    (holes, expected): (bool, u64),
    (before, of_the_lengths): (u64, u64),
    (after, _): (u64, u64),
) {
    eprintln!(
        "fs: {what}: {} places in {} calls, {} left, holes {}; the page files held {before} \
         blocks and hold {after}",
        given.places, given.calls, given.left, given.holes
    );
    if before > of_the_lengths {
        eprintln!(
            "fs: {what}: the system counted {} blocks more than the lengths of the page files \
             come to",
            before - of_the_lengths
        );
    }
    if holes {
        assert!(given.holes, "{what}: the file layer makes holes here");
        assert_eq!((given.places, given.left), (expected, 0), "{what}");
        assert_eq!(
            before - after,
            given.places * BLOCKS_OF_A_PLACE,
            "{what}: the blocks that the system counts fewer are not those of the places"
        );
    } else {
        assert!(
            !given.holes || expected == 0,
            "{what}: the file layer makes no holes here"
        );
        assert_eq!((given.places, given.calls, before), (0, 0, after), "{what}");
        assert!(given.left >= expected, "{what}");
    }
}

/// Holds the checkpoint in `to` of the store in `dir` to what one is
/// that was made where no link is made: a copy, which stands on no pin
/// and shares no file.
fn a_copy_stands_on_nothing(vfs: &Arc<dyn Vfs>, store: &Store, dir: &Path, to: &Path) {
    assert!(store.epoch_pins().is_empty());
    let manifest = (read_manifest(&**vfs, to).expect("a manifest that reads")).expect("a manifest");
    assert_eq!(manifest.stands_on, None);
    let files = page_files_of(vfs, dir, to);
    assert!(!files.is_empty());
    for (own, copied, inherited) in &files {
        assert!(!inherited);
        assert_eq!(vfs.links(copied).expect("the names of a copy"), 1);
        assert!(!own.exists() || !one_file(own, copied));
    }
    match std::fs::read_dir(dir.join(PINS_DIR)) {
        Ok(markers) => assert_eq!(markers.count(), 0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => panic!("the markers of the store: {error}"),
    }
    eprintln!("fs: no link is made here: the checkpoint is made of copies, with no pin");
}

#[test]
#[ignore = "needs LIGNIN_FS_DIR: a directory on the file system that is to be tried"]
fn on_a_given_file_system_a_checkpoint_holds_its_pin_and_its_room_comes_back() {
    let home = tempfile::tempdir_in(given("LIGNIN_FS_DIR")).expect("a directory");
    let vfs: Arc<dyn Vfs> = Arc::new(lignin_io::StdVfs);
    // What the file system makes is asked of it first, apart from the
    // store: the store is then held to that, and cannot pass by taking
    // the other way.
    let (links, holes) = (
        makes_links(&vfs, home.path()),
        makes_holes(&vfs, home.path()),
    );
    eprintln!(
        "fs: asked by itself, the file system makes {} and the file layer {}",
        if links { "links" } else { "no link" },
        if holes { "holes" } else { "no holes" }
    );
    let dir = home.path().join("db");
    let (store, mut pages, mut last) = a_store_of(&vfs, &dir, MANY);
    vfs.sync_dir(&dir).expect("the sync of a directory");
    vfs.sync_dir(home.path()).expect("the sync of a directory");

    // The checkpoint lies where a node makes it: in a directory of the
    // caller's inside the store's own.
    let parent = dir.join("checkpoints");
    std::fs::create_dir(&parent).expect("the caller's directory");
    let to = parent.join("1");
    let checkpoint = store.checkpoint(&to).expect("a checkpoint");
    vfs.sync_dir(&to).expect("the sync of a directory");
    let (at_the_checkpoint, made_at) = (pages.clone(), last);
    assert_eq!(checkpoint.versions().0, version(made_at));
    assert_eq!(reads_pages(&checkpoint, &at_the_checkpoint), Ok(()));
    if !links {
        a_copy_stands_on_nothing(&vfs, &store, &dir, &to);
        return;
    }

    // Its page files and its marker are the store's, under a second
    // name each.
    let pin = one_pin(&store);
    assert_eq!(pin.marker, Some(to.clone()));
    let marker = dir.join(PINS_DIR).join(pin_mark_name(pin.id));
    let second = to.join(STANDS_DIR).join(stand_mark_name(1));
    assert_eq!(names_of_one_file(&vfs, &marker, &second), 2);
    let files = page_files_of(&vfs, &dir, &to);
    assert!(!files.is_empty());
    for (own, linked, inherited) in &files {
        assert!(inherited);
        assert_eq!(names_of_one_file(&vfs, own, linked), 2);
    }
    eprintln!(
        "fs: the checkpoint is made of links: its marker and its {} page files have two names",
        files.len()
    );

    // The open checkpoint holds its marker with a guard that it shares:
    // nobody takes the marker alone, by either name, and whoever asks
    // for a shared guard is given one.
    for name in [&marker, &second] {
        let alone = (vfs.lock_existing(name).map(drop)).expect_err("a marker that is held");
        assert_eq!(alone.kind(), io::ErrorKind::WouldBlock, "{alone}");
    }
    drop(
        vfs.lock_shared_existing(&marker)
            .expect("a second shared guard"),
    );

    // Closed, it holds no guard: the marker is taken alone. The marker
    // has its two names still, and they alone keep the pin through a
    // look: the count of the names is a gate of its own.
    drop(checkpoint);
    drop(
        vfs.lock_existing(&marker)
            .expect("a marker that nobody holds"),
    );
    assert_eq!(vfs.links(&marker).expect("the names of the marker"), 2);
    store.give_back(0).expect("a look");
    assert_eq!(one_pin(&store), pin);
    eprintln!(
        "fs: the open checkpoint holds its marker; closed, its second name alone keeps the pin"
    );

    // It is opened with a pool of one image, so that whatever it reads
    // from here on it reads from its files.
    let cold = Options {
        checkpoint_pool_bytes: PLACE as usize,
        ..in_order()
    };
    let checkpoint = Store::open(Arc::clone(&vfs), &to, cold).expect("the checkpoint");
    assert_eq!(checkpoint.versions().0, version(made_at));

    // The store goes on. What is free and held by no pin is given back:
    // every place that the store counts as free and no hole yet, and
    // the system counts the blocks of exactly those places fewer.
    goes_on(&store, &mut pages, &mut last);
    let unpunched = store.state().ledger.unpunched().expect("a count");
    assert_eq!(unpunched, u64::from(AGAIN));
    let before = blocks_of_the_pages(&dir);
    let given = store.give_back(usize::MAX).expect("holes");
    holes_are_blocks(
        "beside the checkpoint",
        given,
        (holes, unpunched),
        before,
        blocks_of_the_pages(&dir),
    );
    assert_eq!(one_pin(&store), pin);
    assert_eq!(reads_pages(&checkpoint, &at_the_checkpoint), Ok(()));

    // The directory of the checkpoint is removed under its open handle:
    // every file has one name, the open checkpoint has its guard, and
    // the pin stands through a look, which has nothing to punch.
    std::fs::remove_dir_all(&to).expect("the checkpoint is removed");
    assert_eq!(vfs.links(&marker).expect("the names of the marker"), 1);
    for (own, ..) in &files {
        assert_eq!(vfs.links(own).expect("the names of a page file"), 1);
    }
    let before = blocks_of_the_pages(&dir);
    let given = store.give_back(usize::MAX).expect("a look");
    holes_are_blocks(
        "with the checkpoint's directory gone",
        given,
        (holes, 0),
        before,
        blocks_of_the_pages(&dir),
    );
    assert_eq!(one_pin(&store), pin);

    // The checkpoint reads on, from files that have no name in its
    // directory any more: its pool holds one image, and it brings in
    // each page that it reads.
    let brought_in = checkpoint.stats().brought_in;
    assert_eq!(reads_pages(&checkpoint, &at_the_checkpoint), Ok(()));
    assert!(checkpoint.stats().brought_in - brought_in >= u64::from(MANY));

    // Its close makes nothing again and leaves the caller's directory.
    drop(checkpoint);
    assert!(!to.exists());
    assert_eq!(
        std::fs::read_dir(&parent)
            .expect("the caller's directory")
            .count(),
        0
    );
    eprintln!("fs: removed under its handle, the checkpoint held its pin until it was closed");

    // The next look releases the pin, and what the pin alone held is
    // given back in the same call: the places that the pages had when
    // the checkpoint was made, and those of the pin's table.
    let (was_taken, before) = (taken(&store), blocks_of_the_pages(&dir));
    let given = store.give_back(usize::MAX).expect("a look, and holes");
    assert!(store.epoch_pins().is_empty());
    assert!(matches!(
        vfs.links(&marker),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    ));
    let freed = (was_taken - taken(&store)) as u64;
    assert!(freed > u64::from(AGAIN));
    holes_are_blocks(
        "behind the release",
        given,
        (holes, freed),
        before,
        blocks_of_the_pages(&dir),
    );

    // The release is in the journal: an open finds no pin, the last
    // commit and the store's state.
    drop(store);
    let store = Store::open(Arc::clone(&vfs), &dir, in_order()).expect("the store");
    assert!(store.epoch_pins().is_empty());
    assert_eq!(store.versions().0, version(last));
    assert_eq!(reads_pages(&store, &pages), Ok(()));
    eprintln!("fs: the pin is released, and the store opens with its state");
}

/// Bytes that do not pack and of which no two pieces are alike: a
/// generator that goes on from one piece to the next.
struct Bytes(u64);

impl Bytes {
    fn fill(&mut self, piece: &mut [u8]) {
        for eight in piece.chunks_mut(8) {
            self.0 = (self.0)
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bytes = (self.0 ^ (self.0 >> 29)).to_le_bytes();
            eight.copy_from_slice(&bytes[..eight.len()]);
        }
    }
}

/// What a file took that was written until the device took no more.
struct Filled {
    /// The bytes that its writes were answered for. They went through
    /// the cache of the system: it is the writes that the device, asked
    /// for room, took.
    bytes: u64,
    /// Whether the device took the name of the file. A device can
    /// refuse the name of one more file while a file that is there
    /// could still grow, and the other way round.
    named: bool,
}

/// Writes a file at `path`, in pieces of 1 MiB, then of a place, then
/// of one byte, until a write is refused for room or the file has
/// `MOST` bytes, and syncs it. A sync that is refused for room is said:
/// the device is full then all the same.
fn fill(path: &Path, bytes: &mut Bytes) -> Filled {
    use io::Write;
    let mut file = match std::fs::File::create(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            return Filled {
                bytes: 0,
                named: false,
            }
        }
        Err(error) => panic!("a file: {error}"),
    };
    let mut taken = 0;
    'pieces: for len in [1usize << 20, PLACE as usize, 1] {
        let mut piece = vec![0; len];
        loop {
            if taken >= MOST {
                break 'pieces;
            }
            bytes.fill(&mut piece);
            match file.write(&piece) {
                Ok(0) => break,
                Ok(written) => taken += written as u64,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::StorageFull => break,
                Err(error) => panic!("filling the device: {error}"),
            }
        }
    }
    match file.sync_all() {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            eprintln!(
                "fs: the sync of {} is refused, the device is full",
                path.display()
            );
        }
        Err(error) => panic!("the sync of {}: {error}", path.display()),
    }
    Filled {
        bytes: taken,
        named: true,
    }
}

/// What the device of `dir` takes now: a file is written there until a
/// write is refused, and removed. The directory is synced behind the
/// removal, so that what the probe took is the device's again before
/// the store goes on: a file system may hold what a removed file had
/// until it has written the removal down. It is a probe of what writes
/// through the cache are answered for, and no count of the device's
/// free blocks.
fn room(dir: &Path, bytes: &mut Bytes) -> Filled {
    let probe = dir.join("PROBE");
    let took = fill(&probe, bytes);
    assert!(took.bytes < MOST, "the device takes {MOST} bytes and more");
    if took.named {
        std::fs::remove_file(&probe).expect("the probe goes");
    }
    match std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::StorageFull => {
            eprintln!("fs: the sync behind the probe is refused, the device is full");
        }
        Err(error) => panic!("the sync behind the probe: {error}"),
    }
    took
}

/// The bytes that the files of the checkpoint in `to` hold that are its
/// own: those with one name, by the blocks that the system counts.
fn own_bytes_of(to: &Path) -> u64 {
    let mut bytes = 0;
    for entry in std::fs::read_dir(to).expect("a directory of the checkpoint") {
        let path = entry.expect("a name").path();
        let said = std::fs::symlink_metadata(&path).expect("what the system says of it");
        if said.is_dir() {
            bytes += own_bytes_of(&path);
        } else if said.nlink() == 1 {
            bytes += said.blocks() * 512;
        }
    }
    bytes
}

/// The caller lets its reserve go, once.
fn let_go(reserve: &Path, gone: &mut bool) {
    assert!(!*gone, "no room, and the reserve is gone already");
    std::fs::remove_file(reserve).expect("the reserve goes");
    *gone = true;
    eprintln!("fs: the caller lets its reserve go");
}

/// The store in `dir`, opened by a caller that lets its reserve go where
/// the open has no room.
fn opened(vfs: &Arc<dyn Vfs>, dir: &Path, reserve: &Path, gone: &mut bool) -> Store {
    match Store::open(Arc::clone(vfs), dir, in_order()) {
        Ok(store) => store,
        Err(error) if of_a_full_device(&error) => {
            eprintln!("fs: the open is refused, the device is full: {error}");
            let_go(reserve, gone);
            Store::open(Arc::clone(vfs), dir, in_order()).expect("the store")
        }
        Err(error) => panic!("the open: {error}"),
    }
}

#[test]
#[ignore = "needs LIGNIN_FULL_FS: a directory on a file system of its own, which the test fills"]
fn on_a_given_device_that_is_full_the_steps_bring_room_back() {
    let home = tempfile::tempdir_in(given("LIGNIN_FULL_FS")).expect("a directory");
    let vfs: Arc<dyn Vfs> = Arc::new(lignin_io::StdVfs);
    assert!(
        makes_links(&vfs, home.path()) && makes_holes(&vfs, home.path()),
        "the test is for a file system with links, on which the file layer makes holes"
    );
    let mut bytes = Bytes(0x9E37_79B9_7F4A_7C15);
    let dir = home.path().join("db");
    let (store, mut pages, mut last) = a_store_of(&vfs, &dir, MANY);
    // The reserve of whoever calls the store, in the store's directory.
    let reserve = dir.join("RESERVE");
    let mut kept = vec![0; RESERVE];
    bytes.fill(&mut kept);
    std::fs::write(&reserve, kept).expect("the reserve");
    (std::fs::File::open(&reserve).and_then(|file| file.sync_all())).expect("a sync");
    let mut reserve_gone = false;

    let parent = dir.join("checkpoints");
    std::fs::create_dir(&parent).expect("the caller's directory");
    let to = parent.join("1");
    drop(store.checkpoint(&to).expect("a checkpoint"));
    goes_on(&store, &mut pages, &mut last);
    let pin = one_pin(&store);
    let own = own_bytes_of(&to);

    // The device is filled until no write is taken: neither a file that
    // is there nor a new one takes a byte more. A file system that
    // takes `MOST` bytes is not the test's own.
    let filler = home.path().join("FILLER");
    let filled = fill(&filler, &mut bytes);
    if filled.bytes >= MOST {
        std::fs::remove_file(&filler).expect("the filler goes");
        panic!("the file system took {MOST} bytes and is not full: it is not the test's own");
    }
    let left = room(home.path(), &mut bytes);
    eprintln!(
        "fs: the device is full: the filler took {} bytes; a new file then is {} and takes {} \
         bytes",
        filled.bytes,
        if left.named {
            "named"
        } else {
            "refused its name"
        },
        left.bytes
    );
    assert!(filled.named && filled.bytes > 0 && left.bytes == 0);
    let full = blocks_of_the_pages(&dir);

    // Step 1: the checkpoint is removed. That takes the second name of
    // each file that it shared, which frees no block of them, and the
    // files of its own.
    if let Err(error) = std::fs::remove_dir_all(&to) {
        assert_eq!(error.kind(), io::ErrorKind::StorageFull, "{error}");
        eprintln!("fs: the removal of the checkpoint is refused, the device is full: {error}");
        let_go(&reserve, &mut reserve_gone);
        std::fs::remove_dir_all(&to).expect("the checkpoint is removed");
    }
    eprintln!("fs: the checkpoint is removed; the files of its own had held {own} bytes");

    // Steps 2 to 5, by a caller that goes on as the store answers: a
    // look, which gives back what is free where it has no room for the
    // release; the reserve where that gave no room; a base where the
    // journal asks for one; an open where the session has ended. It
    // ends with a look that went through in the session that is open.
    let mut store = store;
    let (mut round, mut punched) = (0, 0);
    loop {
        round += 1;
        assert!(round <= 8, "no look goes through behind the steps");
        let holes = store.stats().holes;
        let answer = store.give_back(usize::MAX);
        let now = store.stats().holes - holes;
        punched += now;
        match answer {
            Ok(given) => {
                eprintln!("fs: look {round}: went through: {given:?}");
                assert!(store.epoch_pins().is_empty(), "a look that left the pin");
                break;
            }
            Err(Error::NotReady { why }) => {
                eprintln!("fs: look {round}: not ready: {why}");
                match store.base() {
                    Ok(()) => eprintln!("fs: a base is made"),
                    Err(error) if of_a_full_device(&error) => {
                        eprintln!("fs: a base is refused, the device is full: {error}");
                        let_go(&reserve, &mut reserve_gone);
                    }
                    Err(error) => panic!("a base: {error}"),
                }
            }
            Err(error) if of_a_full_device(&error) && store.ended().is_none() => {
                let left = room(home.path(), &mut bytes);
                eprintln!(
                    "fs: look {round}: refused, the device is full: {error}; {} pins stand; it \
                     punched {now} places all the same, and a probe then writes {} bytes",
                    store.epoch_pins().len(),
                    left.bytes
                );
                if left.bytes == 0 {
                    let_go(&reserve, &mut reserve_gone);
                }
            }
            Err(error) => {
                let Some(why) = store.ended() else {
                    panic!("look {round}: {error}");
                };
                eprintln!("fs: look {round}: the session has ended ({why}): {error}");
                assert_eq!(now, 0, "nothing is punched then");
                drop(store);
                store = opened(&vfs, &dir, &reserve, &mut reserve_gone);
            }
        }
    }

    // The pin is released and its marker is gone. The places that were
    // punched are more than those of the pages, the pin's table among
    // them, and where the system counted no block beyond the lengths of
    // the page files, it counts a place's blocks fewer for each.
    assert!(!dir
        .join(PINS_DIR)
        .join(pin_mark_name(pin.id))
        .try_exists()
        .expect("a look at the marker"));
    assert!(punched > 2 * u64::from(AGAIN), "{punched}");
    let behind = blocks_of_the_pages(&dir);
    if full.0 <= full.1 {
        assert_eq!(full.0 - behind.0, punched * BLOCKS_OF_A_PLACE);
    }

    // What a probe writes now is room of three kinds that the probe
    // does not tell apart: that of the places, that of the removed
    // checkpoint's own files, and the reserve's where it was let go;
    // less what the release wrote.
    let left = room(home.path(), &mut bytes);
    eprintln!(
        "fs: behind {round} looks {punched} places are punched, {} bytes at {PLACE} a place, \
         and the page files hold {} blocks fewer; the reserve is {}; a probe now writes {} bytes",
        punched * PLACE,
        full.0.saturating_sub(behind.0),
        if reserve_gone { "let go" } else { "kept" },
        left.bytes
    );
    if left.bytes < punched * PLACE / 10 * 9 {
        eprintln!(
            "fs: THE PROBE WRITES FEWER THAN NINE TENTHS OF THE BYTES THAT THE PUNCHED PLACES \
             COME TO"
        );
    }
    assert!(left.bytes > 0, "no room behind the steps");
    assert_eq!(reads_pages(&store, &pages), Ok(()));

    // The store goes on in that room, beside the filler: a commit, and
    // a write-back of a few pages. It opens, in what room is left.
    last += 1;
    (store.commit(&group(last, &[]), None)).expect("a commit");
    let (made, _) = write_back(&store, last, &[1, 2, 3, 4], 0, &[], 3).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    pages.extend([(1, 3), (2, 3), (3, 3), (4, 3)]);
    drop(store);
    let store = opened(&vfs, &dir, &reserve, &mut reserve_gone);
    assert!(store.epoch_pins().is_empty());
    assert_eq!(store.versions().0, version(last));
    assert_eq!(reads_pages(&store, &pages), Ok(()));
    eprintln!(
        "fs: the store goes on beside the filler and opens with its state; the reserve is {}",
        if reserve_gone { "let go" } else { "kept" }
    );
}
