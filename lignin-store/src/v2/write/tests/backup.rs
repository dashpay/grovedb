//! Backup and restore: a store that shares no file with the one it is
//! of, made while that one is in use, and what is restored of it.

use super::{
    copied::stands_on_nothing,
    inherit::{covered_store, open_at, reads_pages},
    marks::{copy_tree, remove_tree},
    *,
};
use crate::v2::files::{page_file_name, PAGES_DIR};

/// How many names the first page file of the store at `dir` has.
fn names_of_the_pages(vfs: &SimVfs, dir: &Path) -> u64 {
    (vfs.links(&dir.join(PAGES_DIR).join(page_file_name(1)))).expect("a page file")
}

#[test]
fn a_backup_is_made_of_copies_where_a_checkpoint_is_made_of_links() {
    let vfs = sim(87);
    let (store, pages) = covered_store(&vfs, in_order());
    let (linked, copied) = (PathBuf::from("/linked"), PathBuf::from("/backup"));
    drop(store.checkpoint(&linked).expect("a checkpoint"));
    assert_eq!(names_of_the_pages(&vfs, &dir()), 2);
    assert_eq!(store.epoch_pins().len(), 1);

    // On the same file system, where a checkpoint is made of links.
    let backup = store.backup(&copied).expect("a backup");
    assert_eq!(names_of_the_pages(&vfs, &dir()), 2);
    stands_on_nothing(&vfs, &copied);
    assert_eq!(backup.versions(), store.versions());
    assert_eq!(reads_pages(&backup, &pages), Ok(()));
    backup.verify().expect("the backup verifies");
    drop(backup);
    // Its pin is gone with the call or with the next look: the store
    // holds the pin of the checkpoint and no other.
    store.give_back(0).expect("a look");
    assert_eq!(store.epoch_pins().len(), 1);

    // The store and its checkpoint go, and the backup is a store still.
    drop(store);
    remove_tree(&vfs, &linked);
    remove_tree(&vfs, &dir());
    let backup = open_at(&vfs, &copied).expect("the backup");
    assert_eq!(reads_pages(&backup, &pages), Ok(()));
    assert!(backup.epoch_pins().is_empty());
}

#[test]
fn a_backup_of_a_store_in_use_and_its_restore_are_whole() {
    let sim = sim(85);
    let gate = Arc::new(Gate::default());
    let store = made_through(Holding::new(&sim, &gate), &sim, in_order());
    (store.commit(&group(MADE_AT + 1, &[]), None)).expect("a commit");
    let (made, new) = write_back(&store, MADE_AT + 1, &[2, 5], 1, &[7], 1).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    let mut pages = made_pages();
    pages.remove(&7);
    pages.extend([(2, 1), (5, 1), (new[0], 1)]);
    let at_the_backup = pages.clone();

    // The backup is made on a thread of its own, and at each of its
    // syncs the store is used from here: a commit is taken at every
    // one, and a write-back wherever the making does not hold the turn,
    // which it holds for its pin alone.
    let backup = PathBuf::from("/backup");
    let (mut last, mut salt, mut backs, mut waited) = (MADE_AT + 1, 20, 0, 0);
    let (made, held) = at_each_sync(
        &gate,
        || store.backup(&backup),
        |_| {
            last += 1;
            (store.commit(&group(last, &[]), None)).expect("a commit");
            assert!(store.view().page(page(2)).is_ok());
            salt += 1;
            match write_back(&store, last, &[3, 4], 0, &[], salt) {
                Ok((made, _)) => {
                    drop(made.hand_over().expect("a hand-over"));
                    pages.extend([(3, salt), (4, salt)]);
                    backs += 1;
                }
                Err(Error::NotReady { .. }) => waited += 1,
                Err(other) => panic!("{other}"),
            }
        },
    );
    let made = made.expect("a backup");
    eprintln!(
        "a backup beside a store in use: {held} syncs of its making, a commit at each, {backs} \
         write-backs beside it, {waited} that waited for its pin"
    );
    assert!(
        held >= 8 && backs >= 4 && waited >= 1,
        "{held} {backs} {waited}"
    );

    // It is at the commit that was the last when the call took its
    // state, with the pages of that state, and shares no file with the
    // store, which has gone on.
    assert_eq!(made.versions().0, version(MADE_AT + 1));
    assert_eq!(reads_pages(&made, &at_the_backup), Ok(()));
    made.verify().expect("the backup verifies");
    drop(made);
    stands_on_nothing(&sim, &backup);
    store.give_back(usize::MAX).expect("a look, and holes");
    assert!(store.epoch_pins().is_empty());
    assert_eq!(reads_pages(&store, &pages), Ok(()));
    assert_eq!(store.versions().0, version(last));

    // The restore: the backup is copied into a directory that is not
    // there, as the directory of a closed store is copied by any tool,
    // and opened. It is a store like any other, at the backup's commit,
    // and whole.
    let restored = PathBuf::from("/restored");
    copy_tree(&sim, &backup, &restored);
    let again = open_at(&sim, &restored).expect("the restored store");
    assert_eq!(again.versions().0, version(MADE_AT + 1));
    assert_eq!(reads_pages(&again, &at_the_backup), Ok(()));
    again.verify().expect("the restored store verifies");
    assert!(again.epoch_pins().is_empty());
    // It takes commits and write-backs of its own, and neither the
    // backup nor the store it was made of sees them.
    (again.commit(&group(MADE_AT + 2, &[]), None)).expect("a commit");
    let (made, _) = write_back(&again, MADE_AT + 2, &[1, 2, 3], 2, &[], 77).expect("a write-back");
    drop(made.hand_over().expect("a hand-over"));
    again.verify().expect("the restored store verifies");
    drop(again);
    let kept = open_at(&sim, &backup).expect("the backup");
    assert_eq!(reads_pages(&kept, &at_the_backup), Ok(()));
    assert_eq!(reads_pages(&store, &pages), Ok(()));
}
