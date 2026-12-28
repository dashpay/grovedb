use std::{
    env,
    io::{BufRead, BufReader},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use tempfile::TempDir;

use super::*;

fn setup() -> (StdVfs, PathBuf, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (StdVfs, dir.path().to_path_buf(), dir)
}

mod conformance {
    use super::setup;

    crate::conformance::conformance_tests!(setup(), host_files);
}

mod device_probe;
mod together;

/// The error that `std` makes of the system's `errno`.
fn system(errno: rustix::io::Errno) -> io::Error {
    io::Error::from_raw_os_error(errno.raw_os_error())
}

/// On Linux a hole gives back the blocks that lie whole in it, where the
/// file system of the test directory has holes.
#[cfg(all(target_os = "linux", not(miri)))]
#[test]
fn a_hole_frees_the_blocks_that_lie_whole_in_it() {
    use std::os::unix::fs::MetadataExt;

    let (vfs, root, _dir) = setup();
    let path = root.join("file");
    let file = vfs.open(&path, OpenMode::Write(Create::New)).unwrap();
    file.write_at(&vec![0xA5; 1 << 20], 0).unwrap();
    file.sync_all().unwrap();
    let before = std::fs::metadata(&path).unwrap().blocks();
    match file.punch_hole(1 << 18, 1 << 19) {
        Ok(()) => {
            file.sync_all().unwrap();
            let after = std::fs::metadata(&path).unwrap();
            eprintln!(
                "a hole of 512 KiB in a file of 1 MiB: {before} blocks of 512 bytes before, {} \
                 after",
                after.blocks()
            );
            // The hole is 1,024 such blocks.
            assert!(
                after.blocks() + 1_000 <= before,
                "{before} {}",
                after.blocks()
            );
            assert_eq!(after.len(), 1 << 20);
            let mut read = vec![0xFF; 1 << 20];
            file.read_exact_at(&mut read, 0).unwrap();
            let hole = (1 << 18)..(1 << 18) + (1 << 19);
            assert!(read[hole.clone()].iter().all(|byte| *byte == 0));
            assert!(read[..hole.start].iter().all(|byte| *byte == 0xA5));
            assert!(read[hole.end..].iter().all(|byte| *byte == 0xA5));
        }
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::Unsupported, "{error}");
            eprintln!("the file system of the test directory has no holes");
        }
    }
}

#[test]
fn a_directory_with_entries_has_the_contracts_kind_whichever_error_the_system_has() {
    use rustix::io::Errno;
    let (from, to) = (Path::new("from"), Path::new("to"));
    // Each of the two calls, with what the system answers given in the
    // system's place: no file system has to be the one that says `EEXIST`.
    let rename = |errno: Errno| {
        rename_using(from, to, |old, new| {
            assert_eq!((old, new), (from, to));
            Err(system(errno))
        })
    };
    let remove_dir = |errno: Errno| {
        remove_dir_using(to, |path| {
            assert_eq!(path, to);
            Err(system(errno))
        })
    };
    type Call<'a> = (&'a str, &'a dyn Fn(Errno) -> io::Result<()>);
    let calls: [Call<'_>; 2] = [("rename", &rename), ("remove_dir", &remove_dir)];
    for (name, call) in calls {
        // `EEXIST`, as XFS answers a rename onto a directory with entries.
        let error = call(Errno::EXIST).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DirectoryNotEmpty, "{name}");
        assert_eq!(error.raw_os_error(), None, "{name}");
        // The system's own error is in what is answered: its text with its
        // number, and the error itself.
        let said = system(Errno::EXIST);
        assert_eq!(said.kind(), ErrorKind::AlreadyExists);
        let text = error.to_string();
        assert_eq!(
            text,
            format!("the directory has entries ({said})"),
            "{name}"
        );
        let number = format!("os error {}", Errno::EXIST.raw_os_error());
        assert!(text.contains(&number), "{name}: {text}");
        let kept = (error.get_ref())
            .and_then(|inner| inner.source())
            .and_then(|source| source.downcast_ref::<io::Error>())
            .expect("the system's error");
        assert_eq!(
            (kept.kind(), kept.raw_os_error()),
            (said.kind(), said.raw_os_error()),
            "{name}"
        );
        // `ENOTEMPTY`, as most file systems answer, has the contract's kind
        // as `std` gives it and comes as it is.
        let error = call(Errno::NOTEMPTY).unwrap_err();
        assert_eq!(
            (error.kind(), error.raw_os_error()),
            (
                ErrorKind::DirectoryNotEmpty,
                Some(Errno::NOTEMPTY.raw_os_error())
            ),
            "{name}"
        );
        // Every other error of the system comes as it is.
        for errno in [
            Errno::NOENT,
            Errno::NOTDIR,
            Errno::ISDIR,
            Errno::INVAL,
            Errno::XDEV,
            Errno::NOSPC,
            Errno::ACCESS,
            Errno::BUSY,
            Errno::IO,
        ] {
            let error = call(errno).unwrap_err();
            assert_eq!(
                (error.kind(), error.raw_os_error()),
                (system(errno).kind(), Some(errno.raw_os_error())),
                "{name}: {errno:?}"
            );
        }
    }
    // What the system does is answered with `Ok`.
    assert!(rename_using(from, to, |_, _| Ok(())).is_ok());
    assert!(remove_dir_using(to, |_| Ok(())).is_ok());
}

#[test]
#[cfg_attr(miri, ignore = "Miri has no hard links")]
fn only_rename_and_remove_dir_answer_a_name_that_is_there_as_entries() {
    let (vfs, root, _dir) = setup();
    let (from, full, file) = (root.join("from"), root.join("full"), root.join("file"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&full).unwrap();
    fs::write(full.join("inside"), b"content").unwrap();
    fs::write(&file, b"content").unwrap();
    // The two calls on this machine's files, whatever its file system
    // says for a directory with entries.
    let error = vfs.rename(&from, &full).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DirectoryNotEmpty, "{error}");
    let error = vfs.remove_dir(&full).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DirectoryNotEmpty, "{error}");
    assert_eq!(fs::read(full.join("inside")).unwrap(), b"content");
    assert!(fs::metadata(&from).unwrap().is_dir());
    // The calls whose `EEXIST` is the contract's `AlreadyExists` keep it,
    // with the system's number: a directory, a link and a new file at a
    // name that is taken.
    let taken = [
        vfs.create_dir(&full).unwrap_err(),
        vfs.hard_link(&file, &full.join("inside")).unwrap_err(),
        (vfs.open(&file, OpenMode::Write(Create::New)).map(drop)).expect_err("the name is taken"),
    ];
    for error in taken {
        assert_eq!(
            (error.kind(), error.raw_os_error()),
            (
                ErrorKind::AlreadyExists,
                Some(rustix::io::Errno::EXIST.raw_os_error())
            ),
            "{error}"
        );
    }
}

fn append_file(path: &Path) -> StdFile {
    StdFile::open(path, OpenMode::Append(Create::New)).unwrap()
}

#[test]
fn append_is_continued_after_short_and_interrupted_writes() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = append_file(&path);
    file.append(b"start ").unwrap();

    let mut calls = 0;
    let offset = file
        .append_using(b"in three pieces", |mut file, bytes| {
            calls += 1;
            if calls % 2 == 0 {
                return Err(ErrorKind::Interrupted.into());
            }
            file.write(&bytes[..bytes.len().min(6)])
        })
        .unwrap();

    assert_eq!(offset, 6);
    assert!(calls >= 5);
    assert_eq!(file.append(b"!").unwrap(), 21);
    assert_eq!(fs::read(&path).unwrap(), b"start in three pieces!");
}

#[test]
fn a_failed_append_is_undone() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = append_file(&path);
    file.append(b"committed").unwrap();

    let mut calls = 0;
    let error = file
        .append_using(&[7; 100], |mut file, bytes| {
            calls += 1;
            if calls == 1 {
                file.write(&bytes[..40])
            } else {
                Err(ErrorKind::StorageFull.into())
            }
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull);
    assert_eq!(fs::read(&path).unwrap(), b"committed");

    let error = file.append_using(&[7; 100], |_, _| Ok(0)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WriteZero);

    assert_eq!(file.append(b" next").unwrap(), 9);
    assert_eq!(fs::read(&path).unwrap(), b"committed next");
}

#[test]
fn an_append_that_cannot_be_undone_breaks_the_handle() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = append_file(&path);
    file.append(b"committed").unwrap();

    let mut torn = None;
    let error = file
        .append_using(&[7; 100], |mut file, bytes| {
            if torn.is_some() {
                return Err(ErrorKind::StorageFull.into());
            }
            let mut other = OpenOptions::new().append(true).open(&path)?;
            other.write_all(b" foreign ")?;
            let written = file.write(&bytes[..40])?;
            torn = Some(written);
            Ok(written)
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull);

    let mut untouched = b"committed foreign ".to_vec();
    untouched.extend_from_slice(&[7; 100][..torn.unwrap()]);
    assert_eq!(fs::read(&path).unwrap(), untouched);

    for _ in 0..2 {
        let error = file.append(b"x").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Other);
        assert!(error.to_string().contains("could not be undone"));
    }
    assert_eq!(fs::read(&path).unwrap(), untouched);
    assert_eq!(file.len().unwrap(), untouched.len() as u64);
    file.sync_data().unwrap();
}

#[test]
fn append_never_overwrites_what_was_appended_behind_its_back() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = append_file(&path);
    file.append(b"first ").unwrap();

    assert_eq!(
        StdVfs
            .open(&path, OpenMode::Append(Create::Never))
            .unwrap_err()
            .kind(),
        ErrorKind::ResourceBusy
    );
    let mut outsider = OpenOptions::new().append(true).open(&path).unwrap();
    outsider.write_all(b"behind its back ").unwrap();
    file.append(b"last").unwrap();

    assert_eq!(fs::read(&path).unwrap(), b"first behind its back last");
}

#[test]
fn a_failed_sync_sticks() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = StdFile::open(&path, OpenMode::Write(Create::New)).unwrap();
    file.write_at(b"content", 0).unwrap();
    file.sync_data().unwrap();

    let error = file
        .sync_using(|_| Err(ErrorKind::StorageFull.into()))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull);

    for sync in [StdFile::sync_data, StdFile::sync_all] {
        let error = sync(&file).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Other);
        assert!(error.to_string().contains("an earlier sync"));
    }

    file.write_at(b"CONTENT", 0).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"CONTENT");
    StdVfs
        .open(&path, OpenMode::Read)
        .unwrap()
        .sync_all()
        .unwrap();
}

#[test]
fn a_panic_inside_an_append_or_a_sync_breaks_the_handle() {
    let (_, root, _dir) = setup();
    let path = root.join("file");
    let file = append_file(&path);
    file.append(b"committed").unwrap();

    let append = catch_unwind(AssertUnwindSafe(|| {
        file.append_using(b"x", |_, _| panic!("injected"))
    }));
    assert!(append.is_err());
    assert_eq!(file.append(b"x").unwrap_err().kind(), ErrorKind::Other);
    assert_eq!(file.set_len(0).unwrap_err().kind(), ErrorKind::Other);

    let sync = catch_unwind(AssertUnwindSafe(|| file.sync_using(|_| panic!("injected"))));
    assert!(sync.is_err());
    assert_eq!(file.sync_data().unwrap_err().kind(), ErrorKind::Other);

    assert_eq!(fs::read(&path).unwrap(), b"committed");
}

#[test]
#[cfg_attr(miri, ignore = "Miri has no inode numbers")]
fn lock_follows_a_lock_file_replaced_while_it_was_being_locked() {
    let (vfs, root, _dir) = setup();
    let path = root.join("LOCK");

    let mut attempts = 0;
    let lock = StdLock::acquire(&path, true, false, || {
        attempts += 1;
        match attempts {
            1 => fs::remove_file(&path).unwrap(),
            2 => {
                fs::rename(&path, root.join("moved")).unwrap();
                fs::write(&path, b"").unwrap();
            }
            _ => {}
        }
    })
    .unwrap();

    assert_eq!(attempts, 3);
    assert!(lock.is_named(&path).unwrap());
    assert_eq!(vfs.lock(&path).unwrap_err().kind(), ErrorKind::WouldBlock);
    drop(vfs.lock(&root.join("moved")).unwrap());
}

/// A lock that makes no file follows a replaced lock file as the other
/// does, and gives up with nothing made when the file is gone.
#[test]
#[cfg_attr(miri, ignore = "Miri has no inode numbers")]
fn lock_existing_makes_no_file_when_the_lock_file_goes_while_it_is_locked() {
    let (vfs, root, _dir) = setup();
    let path = root.join("LOCK");
    fs::write(&path, b"").unwrap();

    let mut attempts = 0;
    let gone = StdLock::acquire(&path, false, false, || {
        attempts += 1;
        // A second time here would be a file that was made again.
        assert_eq!(attempts, 1, "the lock file was made");
        fs::remove_file(&path).unwrap();
    });
    assert_eq!(gone.unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(attempts, 1);
    assert_eq!(vfs.read_dir(&root).unwrap(), []);

    // Another file under the name is the one that is locked.
    fs::write(&path, b"first").unwrap();
    let mut attempts = 0;
    let lock = StdLock::acquire(&path, false, false, || {
        attempts += 1;
        if attempts == 1 {
            fs::rename(&path, root.join("moved")).unwrap();
            fs::write(&path, b"second").unwrap();
        }
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert!(lock.is_named(&path).unwrap());
    assert_eq!(fs::read(&path).unwrap(), b"second");
    assert_eq!(
        vfs.lock_existing(&path).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    drop(vfs.lock_existing(&root.join("moved")).unwrap());
}

/// A shared guard follows a replaced lock file as a lone one does: it is
/// on the file that has the name, whose bytes its file reads, and it
/// gives up with nothing made when the file is gone.
#[test]
#[cfg_attr(miri, ignore = "Miri has no inode numbers")]
fn a_shared_guard_is_on_the_file_that_has_the_name_once_it_is_locked() {
    let (vfs, root, _dir) = setup();
    let path = root.join("MARK");
    fs::write(&path, b"first").unwrap();

    let mut attempts = 0;
    let shared = StdLock::acquire(&path, false, true, || {
        attempts += 1;
        if attempts == 1 {
            fs::rename(&path, root.join("moved")).unwrap();
            fs::write(&path, b"second").unwrap();
        }
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert!(shared.is_named(&path).unwrap());
    let mut content = [0; 6];
    let file = shared.file().expect("its file");
    file.read_exact_at(&mut content, 0).unwrap();
    assert_eq!(&content, b"second");
    assert_eq!(
        vfs.lock_existing(&path).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    // The file it let go of is free.
    drop(vfs.lock_existing(&root.join("moved")).unwrap());
    drop(shared);

    let mut attempts = 0;
    let gone = StdLock::acquire(&path, false, true, || {
        attempts += 1;
        assert_eq!(attempts, 1, "the lock file was made");
        fs::remove_file(&path).unwrap();
    });
    assert_eq!(gone.unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(
        vfs.read_dir(&root).unwrap().len(),
        1,
        "the file that was moved away, and no other"
    );
}

/// A shared guard asks for no more than to read its file: it is taken of
/// a file that this process may not write, where a lone one is refused.
/// And the guard is one descriptor with the file it gives: no second one
/// is opened for it.
#[test]
#[cfg_attr(miri, ignore = "Miri has neither permissions nor processes")]
fn a_shared_guard_needs_no_right_to_write_and_no_second_descriptor() {
    use std::os::unix::fs::PermissionsExt;

    // As a process of its own, in which no other test opens or closes a
    // file: how many descriptors it has before it takes two shared
    // guards, and with them.
    if env::var(ROLE).as_deref() == Ok("count") {
        let path = PathBuf::from(env::var_os(LOCK_PATH).unwrap());
        let open_descriptors = || {
            let listed = fs::read_dir("/dev/fd").expect("the list of this process's descriptors");
            listed.count()
        };
        let before = open_descriptors();
        let shared = StdVfs.lock_shared_existing(&path).unwrap();
        let beside = StdVfs.lock_shared_existing(&path).unwrap();
        assert!(shared.file().is_some() && beside.file().is_some());
        println!("{CHILD_SAYS}{before} {}", open_descriptors());
        return;
    }

    let (vfs, root, _dir) = setup();
    let path = root.join("MARK");
    fs::write(&path, b"held").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    // Whoever may write every file is refused nothing, and shows nothing.
    let may_write = OpenOptions::new().write(true).open(&path).is_ok();

    let shared = vfs.lock_shared_existing(&path).unwrap();
    let beside = vfs.lock_shared_existing(&path).unwrap();
    let mut content = [0; 4];
    let file = shared.file().expect("its file");
    file.read_exact_at(&mut content, 0).unwrap();
    assert_eq!(&content, b"held");
    assert!(beside.file().is_some());
    drop((shared, beside));

    // A descriptor for each guard, and none more.
    let test = concat!(
        module_path!(),
        "::a_shared_guard_needs_no_right_to_write_and_no_second_descriptor"
    );
    let mut child = test_child(test, "count", &path);
    let report = child_report(&mut child);
    assert!(child.wait().unwrap().success());
    let (before, with) = report.split_once(' ').expect("two counts");
    let (before, with): (usize, usize) = (before.parse().unwrap(), with.parse().unwrap());
    assert_eq!(with, before + 2, "a descriptor for each guard");

    if !may_write {
        let refused = vfs.lock_existing(&path).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
        drop(vfs.lock_shared_existing(&path).unwrap());
    }
}

#[test]
#[cfg_attr(miri, ignore = "Miri has no hard links")]
fn hard_link_shares_the_inode() {
    let (vfs, root, _dir) = setup();
    let (original, link) = (root.join("original"), root.join("link"));
    fs::write(&original, b"content").unwrap();
    vfs.hard_link(&original, &link).unwrap();

    let (original_meta, link_meta) = (
        fs::metadata(&original).unwrap(),
        fs::metadata(&link).unwrap(),
    );
    assert_eq!(
        (original_meta.dev(), original_meta.ino()),
        (link_meta.dev(), link_meta.ino())
    );
    assert_eq!(original_meta.nlink(), 2);
}

#[test]
fn read_dir_does_not_follow_symbolic_links() {
    let (vfs, root, _dir) = setup();
    fs::create_dir(root.join("dir")).unwrap();
    std::os::unix::fs::symlink(root.join("dir"), root.join("link")).unwrap();

    let entries = vfs.read_dir(&root).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].kind, EntryKind::Dir);
    assert_eq!(entries[1].kind, EntryKind::Other);
}

/// Whether the system is one on which a directory is opened with
/// `O_DIRECTORY`, so that the system itself refuses what is none.
const THE_SYSTEM_REFUSES: bool = cfg!(all(
    not(miri),
    any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )
));

#[test]
#[cfg_attr(miri, ignore = "spawns processes")]
fn a_directory_sync_refuses_a_fifo_without_waiting_for_a_writer() {
    if !THE_SYSTEM_REFUSES {
        eprintln!("skipped: on this system the open of a FIFO waits for a writer");
        return;
    }
    let (vfs, root, _dir) = setup();
    let fifo = root.join("fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());

    let (done, results) = mpsc::channel();
    let syncing = thread::spawn(move || {
        let alone = vfs.sync_dir(&fifo);
        let in_a_set = vfs.sync_together(&[SyncItem::Dir(&fifo)]);
        done.send([alone, in_a_set]).unwrap();
    });
    let Ok(results) = results.recv_timeout(Duration::from_secs(60)) else {
        panic!("the open of a FIFO that has no writer has not returned in a minute");
    };
    syncing.join().unwrap();
    for result in results {
        let error = result.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotADirectory);
        assert!(error.raw_os_error().is_some(), "{error}");
    }
}

#[test]
fn a_file_is_not_opened_as_a_directory() {
    let (vfs, root, _dir) = setup();
    let file = root.join("file");
    fs::write(&file, b"content").unwrap();

    for result in [
        vfs.sync_dir(&file),
        vfs.sync_together(&[SyncItem::Dir(&file)]),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotADirectory);
        assert_eq!(
            error.raw_os_error().is_some(),
            THE_SYSTEM_REFUSES,
            "{error}"
        );
    }
    drop(open_dir(&root).unwrap());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(miri, ignore = "needs /dev/full")]
fn append_to_a_full_device_is_storage_full() {
    let file = loop {
        match StdVfs.open(Path::new("/dev/full"), OpenMode::Append(Create::Never)) {
            Err(error) if error.kind() == ErrorKind::ResourceBusy => std::thread::yield_now(),
            opened => break opened.unwrap(),
        }
    };
    for _ in 0..2 {
        assert_eq!(
            file.append(b"x").unwrap_err().kind(),
            ErrorKind::StorageFull
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(miri, ignore = "needs a second filesystem")]
fn hard_link_to_another_filesystem_crosses_devices() {
    let (vfs, root, _dir) = setup();
    let Some(other) = second_filesystem(&root) else {
        return;
    };
    fs::write(root.join("file"), b"content").unwrap();
    fs::create_dir(root.join("dir")).unwrap();

    let error = vfs
        .hard_link(&root.join("file"), &other.path().join("link"))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CrossesDevices);
    let error = vfs
        .rename(&root.join("file"), &other.path().join("moved"))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CrossesDevices);
    let error = vfs
        .rename(&root.join("dir"), &other.path().join("moved dir"))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CrossesDevices);
    assert_eq!(fs::read(root.join("file")).unwrap(), b"content");
    assert!(fs::metadata(root.join("dir")).unwrap().is_dir());
}

/// A directory on another file system than `root`, or none where the
/// machine has no second one for a test.
#[cfg(target_os = "linux")]
fn second_filesystem(root: &Path) -> Option<TempDir> {
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("skipped: /dev/shm is not usable");
        return None;
    };
    if fs::metadata(root).unwrap().dev() == fs::metadata(other.path()).unwrap().dev() {
        eprintln!("skipped: /dev/shm is on the filesystem of the temporary directory");
        return None;
    }
    Some(other)
}

const ROLE: &str = "LIGNIN_IO_TEST_ROLE";
const LOCK_PATH: &str = "LIGNIN_IO_TEST_LOCK_PATH";
const CHILD_SAYS: &str = "lock child: ";

fn lock_child(role: &str, path: &Path) -> Child {
    let test = concat!(module_path!(), "::lock_excludes_other_processes");
    test_child(test, role, path)
}

/// This test binary as a process of its own that runs the one test
/// `test`, named with its whole path, in the role `role` and with `path`
/// as its lock file.
fn test_child(test: &str, role: &str, path: &Path) -> Child {
    let test = test.split_once("::").unwrap().1;
    Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(ROLE, role)
        .env(LOCK_PATH, path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

fn child_report(child: &mut Child) -> String {
    let stdout = BufReader::new(child.stdout.as_mut().unwrap());
    stdout
        .lines()
        .map(Result::unwrap)
        .find_map(|line| Some(line.split_once(CHILD_SAYS)?.1.to_owned()))
        .expect("the child process reports before it ends")
}

fn try_lock_in_child(path: &Path) -> String {
    let mut child = lock_child("try", path);
    let report = child_report(&mut child);
    assert!(child.wait().unwrap().success());
    report
}

#[test]
#[cfg_attr(miri, ignore = "spawns processes")]
fn lock_excludes_other_processes() {
    if let Ok(role) = env::var(ROLE) {
        let path = PathBuf::from(env::var_os(LOCK_PATH).unwrap());
        let attempt = StdVfs.lock(&path);
        match (role.as_str(), &attempt) {
            ("try", Ok(_)) => println!("{CHILD_SAYS}locked"),
            ("try", Err(error)) => println!("{CHILD_SAYS}{:?}", error.kind()),
            ("hold", Ok(_)) => {
                println!("{CHILD_SAYS}locked");
                io::stdin().read_line(&mut String::new()).unwrap();
            }
            _ => panic!("{role}: {attempt:?}"),
        }
        return;
    }

    let (vfs, root, _dir) = setup();
    let path = root.join("LOCK");

    let guard = vfs.lock(&path).unwrap();
    assert_eq!(try_lock_in_child(&path), "WouldBlock");
    drop(guard);
    assert_eq!(try_lock_in_child(&path), "locked");

    let mut holder = lock_child("hold", &path);
    assert_eq!(child_report(&mut holder), "locked");
    assert_eq!(vfs.lock(&path).unwrap_err().kind(), ErrorKind::WouldBlock);
    holder.kill().unwrap();
    holder.wait().unwrap();
    drop(vfs.lock(&path).unwrap());
}
