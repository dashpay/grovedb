//! What the store answers when it does not answer with what was asked for.

use std::{fmt, io};

use lignin_format::{
    v2::{Identity, PageNumber, Place},
    CommitVersion,
};

use super::{image::ImageFault, space::Misplaced};

/// Why a call of the store failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The table has no place for the page number: the state of the table
    /// that was read through holds no such page.
    NoPage {
        /// The number that was asked for.
        page: PageNumber,
    },
    /// What lies at a place is not the image of the page that was asked
    /// for there: it is torn or damaged, or it is the image of another
    /// place or of another page.
    Image {
        /// The number that was asked for.
        page: PageNumber,
        /// The place that was read.
        place: Place,
        /// What the bytes failed.
        fault: ImageFault,
    },
    /// The file layer answered an error.
    Io {
        /// What the store was doing.
        doing: &'static str,
        /// The file layer's error.
        error: io::Error,
    },
    /// Every page number is in use.
    NoNumber,
    /// No place is left for the session that asked: every place above the
    /// last it was given is in use, in every page file the store has or
    /// may make. The format has numbers for 63 page files and no more.
    NoPlace,
    /// The store does not carry out what it was given. Nothing was written.
    Refused(Refusal),
    /// Another process, or another handle of this one, has the store open.
    Locked,
    /// The directory holds no store: there is no manifest in it.
    NoStore,
    /// The directory holds what a making left that did not end. It is no
    /// store, and a making makes it again.
    Unfinished,
    /// A making was asked for where a store is: a manifest is there,
    /// whether or not it reads.
    Exists,
    /// The directory holds a store and lists no lock file: it was left out
    /// of a copy, or removed. An open makes none, so that a directory which
    /// was put in the place of a store is given nothing; an empty file of
    /// the lock file's name is all the store lacks.
    NoLockFile,
    /// A making was asked for in a directory that holds something which
    /// no unfinished making wrote. Nothing in it was removed or written.
    /// A directory that listed no lock file when the making looked at it,
    /// and was filled before the making had its lock, has an empty lock
    /// file now (MK6 of [`make`](super::make)).
    NotAMaking {
        /// The first name found that is not a making's.
        name: String,
    },
    /// The manifest does not read: it is damaged, or it is of another
    /// version of the format, which the error names.
    Manifest(lignin_format::v2::Error),
    /// A file or a page of the store's own does not read or cannot be
    /// written in its format.
    File(lignin_format::v2::Error),
    /// The store is not what its manifest says.
    Damaged {
        /// What was found.
        what: &'static str,
    },
    /// The session is none of the store's: it was carried out, adopted or
    /// dropped before, or there is no write-back to hand over.
    NoSession,
    /// The store has no pin of this id: none was made under it, or it was
    /// released.
    NoPin {
        /// The id.
        id: u64,
    },
    /// The bytes that were given for a commit are not the one whole group
    /// of the commit after the last, as the log reads groups: what the
    /// scan failed, or `None` where the bytes hold more or less than one
    /// group. Nothing was written.
    Group(Option<lignin_format::v2::Error>),
    /// The commit has not happened and never will: its group did not
    /// reach the log. The session goes on, and takes the next commit once
    /// the log has turned to another file.
    CommitFailed {
        /// The file layer's error.
        error: io::Error,
    },
    /// Nothing was taken, and the call can be made again: the store has
    /// something to settle first, which needs room on the device.
    NotReady {
        /// What it waits for.
        why: &'static str,
    },
    /// A commit was not taken, and nothing has changed: the file of the
    /// log takes no group any more, since an append to it failed, and no
    /// file is ready for the log to turn to. It is no damage, and the
    /// session goes on: a cut of the log makes that file and turns to
    /// it, and the commit can then be made again.
    NoFileReady,
    /// Whether what was asked for happened is not known, now or after a
    /// crash. The session takes no write any more; the next open settles
    /// it.
    Unsettled {
        /// The file layer's error.
        error: io::Error,
    },
    /// The session takes no write any more, since a sync failed or
    /// something was left unsettled: the store is to be opened again.
    /// Reads go on.
    Ended {
        /// What ended it.
        why: &'static str,
    },
    /// The store holds something that this version does not give, in
    /// frames whose checksums hold: a later version wrote it. Nothing was
    /// cut or changed.
    LaterVersion {
        /// What it is.
        what: &'static str,
    },
    /// The store is the store of a checkpoint, and a marker of a pin it
    /// stands on does not hold that pin for it: the marker `marker` of
    /// its directory `stands`, counted from 1, for the reason `why`
    /// ([`mark`](super::mark), MR6). Nothing was changed. The store reads
    /// page files of the store it was made of, which is free to write
    /// them once the pin is released: the directory is to be removed.
    NotHeld {
        /// Which of its markers.
        marker: usize,
        /// What is wrong with it.
        why: &'static str,
    },
    /// The pin is a checkpoint's: it has a marker, and the store releases
    /// it by itself once the checkpoint is gone. Nothing was changed.
    CheckpointsPin {
        /// The pin's id.
        id: u64,
    },
    /// The store is no longer at its path: its directory was removed,
    /// renamed or replaced while it was open. A checkpoint links the
    /// files of the store by their names, so none was made, and nothing
    /// was changed.
    Moved,
    /// The store's own account of its places does not hold: a place is in
    /// another state than the step that changes it requires. The step was
    /// not made. This is a defect of the store and no answer to its caller.
    Misplaced(Misplaced),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPage { page } => write!(f, "the table has no place for page {page}"),
            Self::Image { page, place, fault } => write!(
                f,
                "what lies at place {place} is not the image of page {page}: {fault}"
            ),
            Self::Io { doing, error } => write!(f, "{doing}: {error}"),
            Self::NoNumber => write!(f, "no page number is left"),
            Self::NoPlace => write!(
                f,
                "no place is left above the last one the session was given"
            ),
            Self::Refused(refusal) => write!(f, "refused: {refusal}"),
            Self::Locked => write!(f, "the store is open elsewhere"),
            Self::NoStore => write!(f, "the directory holds no store"),
            Self::Unfinished => write!(
                f,
                "the directory holds a store whose making did not end: it is to be made again"
            ),
            Self::Exists => write!(f, "a store is there already"),
            Self::NoLockFile => write!(
                f,
                "the store has no lock file, and an open makes none: it was left out of a copy \
                 or removed"
            ),
            Self::NotAMaking { name } => write!(
                f,
                "the directory holds {name:?}, which no unfinished making wrote: no store is made in it"
            ),
            Self::Manifest(error) => write!(f, "the manifest does not read: {error}"),
            Self::File(error) => write!(f, "a file of the store is not in its format: {error}"),
            Self::Damaged { what } => write!(f, "the store is damaged: {what}"),
            Self::NoSession => write!(f, "the session has ended, or there is none"),
            Self::NoPin { id } => write!(f, "the store has no pin {id}"),
            Self::Group(Some(error)) => write!(
                f,
                "the bytes of the commit are not the group of the commit after the last: {error}"
            ),
            Self::Group(None) => write!(
                f,
                "the bytes of the commit are not the group of the commit after the last: they \
                 hold more or less than one group"
            ),
            Self::CommitFailed { error } => {
                write!(f, "the commit has not happened and never will: {error}")
            }
            Self::NotReady { why } => write!(f, "not ready, and nothing was taken: {why}"),
            Self::NoFileReady => write!(
                f,
                "the commit was not taken: the log has to turn to another file, and none is \
                 ready; a cut of the log makes one"
            ),
            Self::Unsettled { error } => write!(
                f,
                "whether it happened is not known, and the session takes no write any more: \
                 {error}"
            ),
            Self::Ended { why } => write!(f, "the session takes no write any more: {why}"),
            Self::LaterVersion { what } => write!(
                f,
                "the store holds {what} of a kind that this version does not give: a later \
                 version wrote it, and nothing was cut"
            ),
            Self::NotHeld { marker, why } => write!(
                f,
                "the store of a checkpoint does not open: marker {marker} of the pins it stands \
                 on does not hold its pin: {why}"
            ),
            Self::CheckpointsPin { id } => write!(
                f,
                "pin {id} is a checkpoint's: the store releases it once the checkpoint is gone"
            ),
            Self::Moved => write!(
                f,
                "the store is no longer at its path, so no checkpoint is made of it"
            ),
            Self::Misplaced(misplaced) => {
                write!(f, "the account of the places does not hold: {misplaced}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Image { fault, .. } => Some(fault),
            Self::Io { error, .. } => Some(error),
            Self::Refused(refusal) => Some(refusal),
            Self::Misplaced(misplaced) => Some(misplaced),
            Self::Manifest(error) | Self::File(error) | Self::Group(Some(error)) => Some(error),
            Self::CommitFailed { error } | Self::Unsettled { error } => Some(error),
            Self::NoPage { .. }
            | Self::NoNumber
            | Self::NoPlace
            | Self::NoSession
            | Self::NoPin { .. }
            | Self::Locked
            | Self::NoStore
            | Self::Unfinished
            | Self::Exists
            | Self::NoLockFile
            | Self::NotAMaking { .. }
            | Self::Group(None)
            | Self::NotReady { .. }
            | Self::NoFileReady
            | Self::Ended { .. }
            | Self::LaterVersion { .. }
            | Self::NotHeld { .. }
            | Self::CheckpointsPin { .. }
            | Self::Moved
            | Self::Damaged { .. } => None,
        }
    }
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// Why the store does not carry out a write-back or a load it was given.
/// The rule that was broken is one of [`crate::v2::seam`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// A page number is in the value twice: as two images, as given up
    /// twice, or as an image and as given up.
    PageTwice {
        /// The number.
        page: PageNumber,
    },
    /// Two images are for one place.
    PlaceTwice {
        /// The place.
        place: Place,
    },
    /// An image is not that of its page at its place: it was sealed for
    /// another place, it names itself by another number, or it is no page.
    Image {
        /// The number the image was given under.
        page: PageNumber,
        /// The place it was given for.
        place: Place,
        /// What the bytes failed.
        fault: ImageFault,
    },
    /// A page number that the session may not write: for a write-back, one
    /// that the table has no place for and that it was not given; for a
    /// load, one that it was not given.
    ForeignPage {
        /// The number.
        page: PageNumber,
    },
    /// A place that the session was not given.
    ForeignPlace {
        /// The place.
        place: Place,
    },
    /// A node is in the moved list twice.
    IdentityTwice {
        /// The node.
        identity: Identity,
    },
    /// A node was given a place in a page of which the value has no image.
    MovedOutside {
        /// The node.
        identity: Identity,
        /// The page its place names.
        page: PageNumber,
    },
    /// A page of the top was named at a level that is none of
    /// [`TOP_LEVELS`](crate::v2::seam::TOP_LEVELS).
    TopLevel {
        /// The page.
        page: PageNumber,
        /// The level it was named at.
        level: u8,
    },
    /// A page is in the top twice.
    TopTwice {
        /// The page.
        page: PageNumber,
    },
    /// A page of the top, or the root of the flat tree, is a number that
    /// the value gives up.
    GivenUp {
        /// The page.
        page: PageNumber,
    },
    /// A page of the top, or the root of the flat tree, is no page of the
    /// epoch that the write-back makes: its table has no place for the
    /// number, or a commit above the covered one adopted it.
    NoSuchPage {
        /// The page.
        page: PageNumber,
    },
    /// The write-back covers a commit below the one that the newest epoch
    /// covers.
    Covers {
        /// The commit the write-back covers.
        covers: CommitVersion,
        /// The commit the newest epoch covers.
        covered: CommitVersion,
    },
    /// The identity counter of the write-back is below the one of the
    /// newest epoch: a counter never goes back.
    Counter,
    /// The epochs are used up.
    Epoch,
    /// The write-back covers a commit that has not happened.
    Ahead {
        /// The commit the write-back covers.
        covers: CommitVersion,
        /// The last commit.
        last: CommitVersion,
    },
    /// The group of a commit adopts other pages than the load that was
    /// given with it wrote, or adopts pages and no load was given.
    Adopted,
    /// A load into a store that is open was given a page of the flat
    /// tree: its pages are written by a write-back.
    FlatInLoad {
        /// The page.
        page: PageNumber,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageTwice { page } => write!(f, "page {page} is in the write-back twice"),
            Self::PlaceTwice { place } => write!(f, "two images are for place {place}"),
            Self::Image { page, place, fault } => write!(
                f,
                "the image given for page {page} at place {place} is not that: {fault}"
            ),
            Self::ForeignPage { page } => {
                write!(f, "page {page} is no number the session may write")
            }
            Self::ForeignPlace { place } => {
                write!(f, "place {place} was not given to the session")
            }
            Self::IdentityTwice { identity } => {
                write!(f, "node {identity} is in the moved list twice")
            }
            Self::MovedOutside { identity, page } => write!(
                f,
                "node {identity} was given a place in page {page}, of which there is no image"
            ),
            Self::TopLevel { page, level } => {
                write!(f, "page {page} is named at level {level} of the top")
            }
            Self::TopTwice { page } => write!(f, "page {page} is in the top twice"),
            Self::GivenUp { page } => {
                write!(f, "page {page} is given up and named as a page that stays")
            }
            Self::NoSuchPage { page } => {
                write!(
                    f,
                    "page {page} is no page of the epoch the write-back makes"
                )
            }
            Self::Covers { covers, covered } => write!(
                f,
                "the write-back covers commit {covers}, below commit {covered}, which is covered"
            ),
            Self::Counter => write!(f, "the identity counter of the write-back went back"),
            Self::Epoch => write!(f, "no epoch is left"),
            Self::Ahead { covers, last } => write!(
                f,
                "the write-back covers commit {covers}, and the last commit is {last}"
            ),
            Self::Adopted => write!(
                f,
                "the group adopts other pages than the load that was given with it wrote"
            ),
            Self::FlatInLoad { page } => {
                write!(
                    f,
                    "page {page} is a page of the flat tree, which no load writes"
                )
            }
        }
    }
}

impl std::error::Error for Refusal {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Image { fault, .. } => Some(fault),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use lignin_format::v2::{Identity, PageNumber, Place};

    use lignin_format::CommitVersion;

    use super::{Error, Refusal};
    use crate::v2::{
        image::ImageFault,
        space::{Misplaced, PlaceState},
    };

    fn page(number: u32) -> PageNumber {
        PageNumber::new(number).expect("a page number")
    }

    fn place(index: u32) -> Place {
        Place::new(1, index).expect("a place")
    }

    fn version(raw: u64) -> CommitVersion {
        CommitVersion::new(raw).expect("a version")
    }

    fn misplaced() -> Misplaced {
        Misplaced {
            place: place(40),
            state: PlaceState::Free,
            expected: PlaceState::Held,
        }
    }

    fn no_page() -> ImageFault {
        ImageFault::Format(lignin_format::v2::Error::PageLength { len: 3 })
    }

    #[test]
    fn every_error_says_in_one_line_what_failed() {
        let node = Identity::new(77).expect("an identity");
        let io = || std::io::Error::other("the device said no");
        let errors = [
            (
                Error::NoPage { page: page(7) },
                "the table has no place for page 7",
            ),
            (
                Error::Image {
                    page: page(7),
                    place: place(40),
                    fault: no_page(),
                },
                "is not the image of page 7: ",
            ),
            (
                Error::Io {
                    doing: "writing a page",
                    error: io(),
                },
                "writing a page: the device said no",
            ),
            (Error::NoNumber, "no page number is left"),
            (
                Error::NoPlace,
                "no place is left above the last one the session was given",
            ),
            (
                Error::Refused(Refusal::PageTwice { page: page(7) }),
                "refused: page 7 is in the write-back twice",
            ),
            (Error::NoSession, "the session has ended, or there is none"),
            (Error::NoPin { id: 7 }, "the store has no pin 7"),
            (Error::Locked, "the store is open elsewhere"),
            (Error::NoStore, "the directory holds no store"),
            (Error::Unfinished, "a store whose making did not end"),
            (Error::Exists, "a store is there already"),
            (Error::NoLockFile, "the store has no lock file"),
            (
                Error::NotAMaking {
                    name: "notes.txt".to_owned(),
                },
                "the directory holds \"notes.txt\", which no unfinished making wrote",
            ),
            (
                Error::Manifest(lignin_format::v2::Error::OldStore),
                "the manifest does not read: ",
            ),
            (
                Error::File(lignin_format::v2::Error::PageLength { len: 3 }),
                "a file of the store is not in its format: ",
            ),
            (
                Error::Damaged {
                    what: "a page file is shorter than the manifest says",
                },
                "the store is damaged: a page file is shorter than the manifest says",
            ),
            (
                Error::Misplaced(misplaced()),
                "the account of the places does not hold: place 1@40 is free, not held",
            ),
            (
                Error::Group(Some(lignin_format::v2::Error::OldStore)),
                "the bytes of the commit are not the group of the commit after the last: ",
            ),
            (Error::Group(None), "they hold more or less than one group"),
            (
                Error::CommitFailed {
                    error: std::io::Error::other("no room"),
                },
                "the commit has not happened and never will: no room",
            ),
            (
                Error::NotReady {
                    why: "the log has to turn to another file",
                },
                "not ready, and nothing was taken: the log has to turn to another file",
            ),
            (
                Error::NoFileReady,
                "the log has to turn to another file, and none is ready; a cut of the log makes one",
            ),
            (
                Error::Unsettled {
                    error: std::io::Error::other("no answer"),
                },
                "the session takes no write any more: no answer",
            ),
            (
                Error::Ended {
                    why: "a sync of the log failed",
                },
                "the session takes no write any more: a sync of the log failed",
            ),
            (
                Error::LaterVersion {
                    what: "a record of the journal",
                },
                "the store holds a record of the journal of a kind that this version does not give",
            ),
        ];
        for (error, text) in errors {
            let line = error.to_string();
            assert!(line.contains(text), "{line:?} lacks {text:?}");
            assert!(!line.contains('\n'), "{line:?}");
        }
        let refusals = [
            (
                Refusal::PageTwice { page: page(7) },
                "page 7 is in the write-back twice",
            ),
            (
                Refusal::PlaceTwice { place: place(40) },
                "two images are for place ",
            ),
            (
                Refusal::Image {
                    page: page(7),
                    place: place(40),
                    fault: no_page(),
                },
                "the image given for page 7 at place ",
            ),
            (
                Refusal::ForeignPage { page: page(7) },
                "page 7 is no number the session may write",
            ),
            (
                Refusal::ForeignPlace { place: place(40) },
                "was not given to the session",
            ),
            (
                Refusal::IdentityTwice { identity: node },
                "node 77 is in the moved list twice",
            ),
            (
                Refusal::MovedOutside {
                    identity: node,
                    page: page(9),
                },
                "node 77 was given a place in page 9",
            ),
            (
                Refusal::TopLevel {
                    page: page(9),
                    level: 4,
                },
                "page 9 is named at level 4 of the top",
            ),
            (
                Refusal::TopTwice { page: page(9) },
                "page 9 is in the top twice",
            ),
            (Refusal::GivenUp { page: page(9) }, "page 9 is given up"),
            (
                Refusal::NoSuchPage { page: page(9) },
                "page 9 is no page of the epoch the write-back makes",
            ),
            (
                Refusal::Covers {
                    covers: version(3),
                    covered: version(5),
                },
                "the write-back covers commit 3, below commit 5, which is covered",
            ),
            (
                Refusal::Counter,
                "the identity counter of the write-back went back",
            ),
            (Refusal::Epoch, "no epoch is left"),
            (
                Refusal::Ahead {
                    covers: version(9),
                    last: version(7),
                },
                "the write-back covers commit 9, and the last commit is 7",
            ),
            (
                Refusal::Adopted,
                "the group adopts other pages than the load that was given with it wrote",
            ),
            (
                Refusal::FlatInLoad { page: page(4) },
                "page 4 is a page of the flat tree, which no load writes",
            ),
        ];
        for (refusal, text) in refusals {
            let line = refusal.to_string();
            assert!(line.contains(text), "{line:?} lacks {text:?}");
            assert!(!line.contains('\n'), "{line:?}");
        }
    }

    #[test]
    fn an_error_names_what_caused_it() {
        let image = Error::Image {
            page: page(7),
            place: place(40),
            fault: no_page(),
        };
        assert_eq!(
            image.source().map(ToString::to_string),
            Some(no_page().to_string())
        );
        let io = Error::Io {
            doing: "syncing a page file",
            error: std::io::Error::other("the device said no"),
        };
        assert_eq!(
            io.source().map(ToString::to_string).as_deref(),
            Some("the device said no")
        );
        for error in [
            Error::NoPage { page: page(1) },
            Error::NoNumber,
            Error::NoPlace,
            Error::NoSession,
            Error::Locked,
            Error::NoStore,
            Error::Unfinished,
            Error::Exists,
            Error::NoLockFile,
            Error::NotAMaking {
                name: String::new(),
            },
            Error::Damaged { what: "" },
            Error::Group(None),
            Error::NotReady { why: "" },
            Error::NoFileReady,
            Error::Ended { why: "" },
            Error::LaterVersion { what: "" },
        ] {
            assert!(error.source().is_none(), "{error}");
        }
        for error in [
            Error::CommitFailed {
                error: std::io::Error::other("the device said no"),
            },
            Error::Unsettled {
                error: std::io::Error::other("the device said no"),
            },
        ] {
            assert_eq!(
                error.source().map(ToString::to_string).as_deref(),
                Some("the device said no")
            );
        }
        for error in [
            Error::Manifest(lignin_format::v2::Error::OldStore),
            Error::File(lignin_format::v2::Error::OldStore),
            Error::Group(Some(lignin_format::v2::Error::OldStore)),
        ] {
            assert_eq!(
                error.source().map(ToString::to_string),
                Some(lignin_format::v2::Error::OldStore.to_string())
            );
        }
        assert_eq!(
            Error::Misplaced(misplaced())
                .source()
                .map(ToString::to_string),
            Some(misplaced().to_string())
        );
        // A refusal is the cause of the error that carries it, and what
        // the bytes failed is the cause of the refusal.
        let twice = Refusal::TopTwice { page: page(1) };
        assert_eq!(
            Error::from(twice).source().map(ToString::to_string),
            Some(twice.to_string())
        );
        let refused = Refusal::Image {
            page: page(7),
            place: place(40),
            fault: no_page(),
        };
        assert!(refused.source().is_some());
        assert!(Refusal::PageTwice { page: page(7) }.source().is_none());
        let error = Error::from(refused);
        assert!(matches!(error, Error::Refused(Refusal::Image { .. })));
        let cause = error.source().expect("the refusal");
        assert_eq!(
            cause.source().map(ToString::to_string),
            Some(no_page().to_string())
        );
    }
}
