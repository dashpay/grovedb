//! What the store answers when it does not answer with what was asked for.

use std::{fmt, io};

use lignin_format::v2::{Identity, PageNumber, Place};

use super::image::ImageFault;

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
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Image { fault, .. } => Some(fault),
            Self::Io { error, .. } => Some(error),
            Self::Refused(refusal) => Some(refusal),
            Self::NoPage { .. } | Self::NoNumber | Self::NoPlace => None,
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

    use super::{Error, Refusal};
    use crate::v2::image::ImageFault;

    fn page(number: u32) -> PageNumber {
        PageNumber::new(number).expect("a page number")
    }

    fn place(index: u32) -> Place {
        Place::new(1, index).expect("a place")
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
        ] {
            assert!(error.source().is_none(), "{error}");
        }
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
