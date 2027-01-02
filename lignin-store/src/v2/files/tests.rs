//! The names of a store's files, its page files, what a directory holds,
//! and the manifest's replacement.

use std::path::{Path, PathBuf};

use lignin_format::{
    v2::{
        file::FileKind,
        long_page,
        manifest::{Base, FileState, LiveFile, Manifest, Position},
        Counter, Epoch, PageNumber, Place, PAGE_SIZE,
    },
    CommitVersion, FileId,
};
use lignin_io::{
    sim::{Fault, FaultRule, OpKind, SimConfig},
    Create, OpenMode, SimVfs, Vfs,
};

use super::{
    install_manifest, lock, numbered_id, numbered_name, page_file_name, page_file_number,
    page_file_path, read_manifest, remove_if_present, survey, Found, Install, LockName, Own,
    Readable, CHANGED, JOURNAL_DIR, LOCK, LOG_DIR, MANIFEST, MANIFEST_TMP, MARKER, PAGES_DIR,
};
use crate::v2::error::Error;

fn sim() -> SimVfs {
    SimVfs::new(SimConfig::new(11))
}

fn dir() -> PathBuf {
    PathBuf::from("/db")
}

/// A file system with the directory of a store and its three directories.
fn laid_out() -> SimVfs {
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    for name in [PAGES_DIR, LOG_DIR, JOURNAL_DIR] {
        vfs.create_dir(&dir().join(name)).expect("a directory");
    }
    vfs
}

fn put(vfs: &SimVfs, name: &str, bytes: &[u8]) {
    let path = dir().join(name);
    let file = (vfs.open(&path, OpenMode::Write(Create::IfMissing))).expect("a file");
    file.write_at(bytes, 0).expect("a write");
}

fn place(file: u8, index: u32) -> Place {
    Place::new(file, index).expect("a place")
}

fn id(raw: u32) -> FileId {
    FileId::new(raw).expect("a file id")
}

#[test]
fn a_page_file_has_one_name() {
    assert_eq!(page_file_name(1), "01.pg");
    assert_eq!(page_file_name(63), "63.pg");
    for file in 1..=Place::MAX_FILE {
        assert_eq!(page_file_number(page_file_name(file).as_ref()), Some(file));
    }
    for name in [
        "00.pg",
        "64.pg",
        "1.pg",
        "001.pg",
        "01.PG",
        "aa.pg",
        "01.pg.tmp",
        "01",
        ".pg",
        "+1.pg",
    ] {
        assert_eq!(page_file_number(name.as_ref()), None, "{name}");
    }
    assert_eq!(page_file_path(&dir(), 7), Path::new("/db/pages/07.pg"));
}

#[test]
fn a_file_of_the_log_or_of_the_journal_has_one_name() {
    assert_eq!(numbered_name(id(1), "log"), "00000001.log");
    assert_eq!(numbered_name(id(123_456_789), "jnl"), "123456789.jnl");
    for raw in [1, 99_999_999, 100_000_000, u32::MAX - 1] {
        assert_eq!(
            numbered_id(numbered_name(id(raw), "log").as_ref(), "log"),
            Some(id(raw))
        );
    }
    for name in [
        "1.log",
        "0000001.log",
        "000000001.log",
        "00000000.log",
        "00000001.jnl",
        "00000001log",
        "0000000a.log",
        "4294967295.log",
        "99999999999.log",
    ] {
        assert_eq!(numbered_id(name.as_ref(), "log"), None, "{name}");
    }
}

#[test]
fn a_page_file_is_written_and_read_by_its_places() {
    let vfs = laid_out();
    let own = Own::create(&vfs, &dir(), 2).expect("a page file");
    assert_eq!(
        own.readable().len().expect("its length"),
        PAGE_SIZE as u64,
        "the header is the first page"
    );

    // Two images that follow one another, in one write, and one further
    // on.
    let page = |number: u32| PageNumber::new(number).expect("a page number");
    let images = [
        long_page(page(1), b"one", place(2, 1)).expect("a long page"),
        long_page(page(2), b"two", place(2, 2)).expect("a long page"),
        long_page(page(3), b"three", place(2, 5)).expect("a long page"),
    ];
    let run: Vec<u8> = images[..2].concat();
    own.write(place(2, 1), &run).expect("a write");
    own.write(place(2, 5), &images[2]).expect("a write");
    own.sync().expect("a sync");
    assert_eq!(
        own.readable().len().expect("its length"),
        6 * PAGE_SIZE as u64
    );

    let mut read = [0xFF; PAGE_SIZE];
    for (index, image) in [(1, &images[0]), (2, &images[1]), (5, &images[2])] {
        own.readable()
            .read(place(2, index), &mut read)
            .expect("a read");
        assert_eq!(&read, image, "place {index}");
    }
    // A place that was never written, and one behind the end of the file,
    // read as zeros.
    for index in [3, 4, 6, 1_000] {
        read.fill(0xFF);
        own.readable()
            .read(place(2, index), &mut read)
            .expect("a read");
        assert_eq!(read, [0; PAGE_SIZE], "place {index}");
    }

    // The same file through the type that only reads, and opened again to
    // be written.
    let reader = Readable::open(&vfs, &dir(), 2).expect("the page file");
    reader.read(place(2, 5), &mut read).expect("a read");
    assert_eq!(read, images[2]);
    drop(own);
    let own = Own::open(&vfs, &dir(), 2).expect("the page file");
    own.readable().read(place(2, 2), &mut read).expect("a read");
    assert_eq!(read, images[1]);
    assert!(std::ptr::addr_eq(own.handle(), own.handle()));
    assert!(format!("{own:?} {reader:?}").contains("Readable"));
}

#[test]
fn a_file_that_is_no_page_file_of_its_number_is_refused() {
    let vfs = laid_out();
    // No such file.
    assert!(matches!(
        Readable::open(&vfs, &dir(), 1),
        Err(Error::Io { .. })
    ));
    assert!(matches!(Own::open(&vfs, &dir(), 1), Err(Error::Io { .. })));
    // A file that exists cannot be made.
    drop(Own::create(&vfs, &dir(), 1).expect("a page file"));
    assert!(matches!(
        Own::create(&vfs, &dir(), 1),
        Err(Error::Io { .. })
    ));
    // A number that no page file has.
    assert!(matches!(Own::create(&vfs, &dir(), 64), Err(Error::File(_))));

    // The page file 1 under the name of the page file 3.
    vfs.rename(&page_file_path(&dir(), 1), &page_file_path(&dir(), 3))
        .expect("a rename");
    assert!(matches!(
        Readable::open(&vfs, &dir(), 3),
        Err(Error::Damaged { .. })
    ));
    // Bytes that are no header, and a file that is shorter than one.
    put(&vfs, "pages/04.pg", &[7; 64]);
    assert!(matches!(
        Readable::open(&vfs, &dir(), 4),
        Err(Error::File(_))
    ));
    put(&vfs, "pages/05.pg", &[7; 3]);
    assert!(matches!(
        Readable::open(&vfs, &dir(), 5),
        Err(Error::Io { .. })
    ));

    // A header that cannot be written leaves no file.
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::Write).times(1));
    assert!(matches!(
        Own::create(&vfs, &dir(), 6),
        Err(Error::Io { .. })
    ));
    assert!(vfs
        .open(&page_file_path(&dir(), 6), OpenMode::Read)
        .is_err());
}

#[test]
fn a_directory_holds_nothing_a_store_what_a_making_left_or_something_else() {
    let vfs = sim();
    assert_eq!(survey(&vfs, &dir()).expect("a look").0, Found::Nothing);
    vfs.create_dir(&dir()).expect("a directory");
    assert_eq!(survey(&vfs, &dir()).expect("a look").0, Found::Empty);
    put(&vfs, LOCK, b"");
    assert_eq!(survey(&vfs, &dir()).expect("a look").0, Found::Empty);

    // What a making writes, with its marker.
    put(&vfs, MARKER, b"");
    for name in [PAGES_DIR, LOG_DIR, JOURNAL_DIR] {
        vfs.create_dir(&dir().join(name)).expect("a directory");
    }
    put(&vfs, "pages/01.pg", b"");
    put(&vfs, "log/00000001.log", b"");
    put(&vfs, "journal/00000001.jnl", b"");
    put(&vfs, MANIFEST_TMP, b"");
    let Found::Unfinished { files, dirs } = survey(&vfs, &dir()).expect("a look").0 else {
        panic!("a making left it");
    };
    let names = |paths: &[PathBuf]| -> Vec<String> {
        (paths.iter())
            .map(|path| {
                path.strip_prefix(dir())
                    .expect("in the directory")
                    .display()
                    .to_string()
            })
            .collect()
    };
    assert_eq!(
        names(&files),
        [
            "MANIFEST.tmp",
            "journal/00000001.jnl",
            "log/00000001.log",
            "pages/01.pg"
        ]
    );
    assert_eq!(names(&dirs), ["journal", "log", "pages"]);

    // With a manifest it is a store, whatever the manifest is.
    put(&vfs, MANIFEST, b"");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Store {
            marker: true,
            file: true
        }
    );
    vfs.remove_file(&dir().join(MARKER)).expect("the marker");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Store {
            marker: false,
            file: true
        }
    );
    put(&vfs, "notes.txt", b"");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Store {
            marker: false,
            file: true
        }
    );

    // What has the manifest's name and is no file is no unfinished making
    // either.
    vfs.remove_file(&dir().join(MANIFEST))
        .expect("the manifest");
    vfs.create_dir(&dir().join(MANIFEST)).expect("a directory");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Store {
            marker: false,
            file: false
        }
    );
    vfs.remove_dir(&dir().join(MANIFEST))
        .expect("the directory");
    put(&vfs, MANIFEST, b"");

    // Without its marker, what a making writes is nobody's.
    vfs.remove_file(&dir().join(MANIFEST))
        .expect("the manifest");
    vfs.remove_file(&dir().join("notes.txt"))
        .expect("the notes");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Foreign("MANIFEST.tmp".to_owned())
    );
    vfs.remove_file(&dir().join(MANIFEST_TMP))
        .expect("the file");
    assert_eq!(
        survey(&vfs, &dir()).expect("a look").0,
        Found::Foreign("journal/00000001.jnl".to_owned())
    );
}

#[test]
fn what_no_making_writes_is_named() {
    // A name that no file of a store has, in the directory and in each of
    // its directories; a file where a directory belongs and a directory
    // where a file belongs.
    for (name, is_dir, found) in [
        ("notes.txt", false, "notes.txt"),
        ("pages/notes.txt", false, "pages/notes.txt"),
        ("pages/00.pg", false, "pages/00.pg"),
        ("log/00000001.jnl", false, "log/00000001.jnl"),
        ("journal/00000001.log", false, "journal/00000001.log"),
        ("pages/01.pg", true, "pages/01.pg"),
        ("other", true, "other"),
    ] {
        let vfs = laid_out();
        put(&vfs, MARKER, b"");
        if is_dir {
            vfs.create_dir(&dir().join(name)).expect("a directory");
        } else {
            put(&vfs, name, b"");
        }
        assert_eq!(
            survey(&vfs, &dir()).expect("a look").0,
            Found::Foreign(found.to_owned()),
            "{name}"
        );
    }
    for name in [PAGES_DIR, MARKER, LOCK] {
        let vfs = sim();
        vfs.create_dir(&dir()).expect("a directory");
        if name == PAGES_DIR {
            put(&vfs, name, b"");
        } else {
            vfs.create_dir(&dir().join(name)).expect("a directory");
        }
        assert_eq!(
            survey(&vfs, &dir()).expect("a look").0,
            Found::Foreign(name.to_owned()),
            "{name}"
        );
    }
    // A directory that cannot be listed is an error and no answer.
    let vfs = laid_out();
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::ReadDir).times(1));
    assert!(matches!(survey(&vfs, &dir()), Err(Error::Io { .. })));
    vfs.add_rule(
        FaultRule::new(Fault::Eio)
            .on(OpKind::ReadDir)
            .skip(1)
            .times(1),
    );
    assert!(matches!(survey(&vfs, &dir()), Err(Error::Io { .. })));
}

#[test]
fn the_lock_of_a_store_is_held_once() {
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    assert_eq!(survey(&vfs, &dir()).expect("a look").1, LockName::Missing);
    let held = lock(&vfs, &dir(), LockName::Missing).expect("the lock");
    assert!(
        vfs.open(&dir().join(LOCK), OpenMode::Read).is_ok(),
        "the lock file was made"
    );
    assert_eq!(survey(&vfs, &dir()).expect("a look").1, LockName::File);
    for listed in [LockName::Missing, LockName::File] {
        assert!(matches!(lock(&vfs, &dir(), listed), Err(Error::Locked)));
    }
    drop(held);
    lock(&vfs, &dir(), LockName::File).expect("the lock");
    // A directory that is not there has no lock to take.
    assert!(matches!(
        lock(&vfs, Path::new("/nowhere"), LockName::Missing),
        Err(Error::Io { .. })
    ));
}

#[test]
fn a_lock_file_that_was_listed_and_went_is_not_made_again() {
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    put(&vfs, LOCK, b"");
    let (found, listed) = survey(&vfs, &dir()).expect("a look");
    assert_eq!((found, listed), (Found::Empty, LockName::File));
    vfs.remove_file(&dir().join(LOCK)).expect("the lock file");
    let before = vfs.fingerprint();
    match lock(&vfs, &dir(), listed) {
        Err(Error::Damaged { what }) => assert_eq!(what, CHANGED),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before, "no file was made");
}

#[test]
fn what_has_the_name_of_the_lock_file_and_is_no_file_is_not_locked() {
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    vfs.create_dir(&dir().join(LOCK)).expect("a directory");
    let (found, listed) = survey(&vfs, &dir()).expect("a look");
    assert_eq!(found, Found::Foreign(LOCK.to_owned()));
    assert_eq!(listed, LockName::Other);
    // Beside a manifest it is still said.
    put(&vfs, MANIFEST, b"");
    let (found, listed) = survey(&vfs, &dir()).expect("a look");
    assert_eq!(
        found,
        Found::Store {
            marker: false,
            file: true
        }
    );
    let before = vfs.fingerprint();
    match lock(&vfs, &dir(), listed) {
        Err(Error::Damaged { what }) => assert!(what.contains("lock file"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(vfs.fingerprint(), before);
}

fn manifest(epoch: u64) -> Manifest {
    let position = |offset| Position {
        file: id(1),
        offset,
    };
    Manifest {
        last_log: Some(id(1)),
        last_journal: Some(id(1)),
        base: Base {
            epoch: Epoch::new(epoch),
            covers: CommitVersion::new(5).expect("a version"),
            counter: Counter::NONE,
            flat_root: None,
            pages: None,
            log: position(64),
            journal: position(20),
            directory: Vec::new(),
            free_map: Vec::new(),
            moved: Vec::new(),
        },
        stands_on: None,
        pins: Vec::new(),
        files: vec![
            LiveFile::new(FileKind::Log, FileState::Open, 1, 64).expect("a log file"),
            LiveFile::new(FileKind::Journal, FileState::Open, 1, 20).expect("a journal file"),
        ],
    }
}

#[test]
fn a_manifest_is_replaced_whole() {
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    assert_eq!(read_manifest(&vfs, &dir()).expect("a look"), None);

    install_manifest(&vfs, &dir(), &manifest(1)).expect("the first manifest");
    assert_eq!(
        read_manifest(&vfs, &dir()).expect("the manifest"),
        Some(manifest(1))
    );
    // What an earlier replacement left under the other name is in no
    // one's way.
    put(&vfs, MANIFEST_TMP, b"half a manifest");
    install_manifest(&vfs, &dir(), &manifest(2)).expect("the second manifest");
    assert_eq!(
        read_manifest(&vfs, &dir()).expect("the manifest"),
        Some(manifest(2))
    );
    assert!(vfs.open(&dir().join(MANIFEST_TMP), OpenMode::Read).is_err());

    // A manifest that does not read.
    put(&vfs, MANIFEST, b"no manifest");
    assert!(matches!(
        read_manifest(&vfs, &dir()),
        Err(Error::Manifest(_))
    ));
    remove_if_present(&vfs, &dir().join(MANIFEST)).expect("the manifest");
    remove_if_present(&vfs, &dir().join(MANIFEST)).expect("removing what is not there");
    assert_eq!(read_manifest(&vfs, &dir()).expect("a look"), None);
}

#[test]
fn a_replacement_that_fails_says_how_far_it_got() {
    // A manifest that is none is not written.
    let vfs = sim();
    vfs.create_dir(&dir()).expect("a directory");
    install_manifest(&vfs, &dir(), &manifest(1)).expect("the first manifest");
    let mut none = manifest(2);
    none.files.clear();
    assert!(matches!(
        install_manifest(&vfs, &dir(), &none),
        Err(Install::NotMade(Error::Manifest(_)))
    ));

    // Each step before the new manifest has its name: the old one is in
    // force, and nothing is left under the other name but what could not
    // be taken away.
    for op in [
        OpKind::RemoveFile,
        OpKind::Open,
        OpKind::Write,
        OpKind::SyncAll,
        OpKind::Rename,
    ] {
        put(
            &vfs,
            MANIFEST_TMP,
            b"what a replacement before this one left",
        );
        vfs.add_rule(FaultRule::new(Fault::Eio).on(op).times(1));
        let failed = install_manifest(&vfs, &dir(), &manifest(2));
        // A rename that was refused is in doubt, like the sync of the
        // name: the file layer does not say that nothing was renamed.
        let said = match op {
            OpKind::Rename => matches!(failed, Err(Install::InDoubt(Error::Io { .. }))),
            _ => matches!(failed, Err(Install::NotMade(Error::Io { .. }))),
        };
        assert!(said, "{op}: {failed:?}");
        assert_eq!(
            read_manifest(&vfs, &dir()).expect("the manifest"),
            Some(manifest(1)),
            "{op}"
        );
        vfs.clear_rules();
        if op != OpKind::Rename && op != OpKind::RemoveFile {
            assert!(
                vfs.open(&dir().join(MANIFEST_TMP), OpenMode::Read).is_err(),
                "{op}"
            );
        }
    }

    // The name was given and its sync failed: the new manifest is read,
    // and a crash may keep either.
    vfs.add_rule(FaultRule::new(Fault::Eio).on(OpKind::SyncDir).times(1));
    let failed = install_manifest(&vfs, &dir(), &manifest(3));
    assert!(
        matches!(failed, Err(Install::InDoubt(Error::Io { .. }))),
        "{failed:?}"
    );
    assert_eq!(
        read_manifest(&vfs, &dir()).expect("the manifest"),
        Some(manifest(3))
    );
    let image = vfs.crash_image();
    let epochs: Vec<u64> = [image.lose_all(), image.keep_all()]
        .iter()
        .map(|plan| {
            let after = image.recover(plan).expect("a plan of the image");
            let manifest = read_manifest(&after, &dir())
                .expect("a manifest")
                .expect("there");
            manifest.base.epoch.get()
        })
        .collect();
    assert_eq!(epochs, [1, 3]);
}
