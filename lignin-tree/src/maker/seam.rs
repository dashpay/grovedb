//! What the maker asks of the page store.
//!
//! The store knows places, page numbers, images and epochs, and no tree.
//! The maker knows trees and no file. Between the two lie the traits of
//! this module: a reader of the images of one state of the table
//! ([`Pages`]), a giver of page numbers and of places ([`Places`]), and
//! what takes the pages of a load ([`Load`]).
//!
//! A page's checksum covers the place its image lies at
//! (`docs/lignindb/v2-format.md`, P3). So the store gives a place out
//! before the image is finished, and the maker finishes each image for the
//! place it was given: a place is four bytes to it and nothing else.
//!
//! The traits are the page store's, and are written here as it has them
//! until its module is in this crate's reach.

use std::{fmt, ops::Deref};

use lignin_format::v2::{
    Epoch, Error as FormatError, Identity, Image, NodePlace, PageNumber, Place,
};

/// Why a call of the store failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum StoreError {
    /// The table has no place for the page number.
    NoPage {
        /// The number that was asked for.
        page: PageNumber,
    },
    /// What lies at a place, or was given for it, is not the image of
    /// that place.
    Image {
        /// The place.
        place: Place,
        /// What the bytes failed.
        error: FormatError,
    },
    /// Every page number is in use.
    NoNumber,
    /// Every place is in use.
    NoPlace,
    /// The store does not carry out what it was given.
    Refused(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPage { page } => write!(f, "the table has no place for page {page}"),
            Self::Image { place, error } => {
                write!(f, "what lies at place {place} is not its image: {error}")
            }
            Self::NoNumber => f.write_str("no page number is left"),
            Self::NoPlace => f.write_str("no place is left"),
            Self::Refused(why) => write!(f, "refused: {why}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// The images of the pages of one state of the table.
pub trait Pages {
    /// What holds an image in memory: while it is held the image stays as
    /// it is.
    type Pin<'a>: Deref<Target = Image>
    where
        Self: 'a;

    /// The epoch of this state of the table: the number of the hand-over
    /// that made it.
    fn epoch(&self) -> Epoch;

    /// The image of `page`. It was held against its place when it came
    /// into memory, so a reader takes it as an image that was opened
    /// before.
    fn page(&self, page: PageNumber) -> Result<Self::Pin<'_>, StoreError>;

    /// The place that the hand-over which made this epoch gave the node
    /// `identity`, or `None` where it gave it none.
    fn moved(&self, identity: Identity) -> Option<NodePlace>;

    /// The page numbers that this state of the table has a place for, in
    /// ascending order.
    fn numbers(&self) -> impl Iterator<Item = PageNumber> + '_;
}

/// Gives out page numbers that nothing names and places that nothing lies
/// at, for one write-back or one load.
pub trait Places {
    /// A page number nothing names: the lowest one that was given up, or
    /// the next of the store's counter. So what a maker writes is a
    /// function of what it read.
    fn number(&mut self) -> Result<PageNumber, StoreError>;

    /// The lowest free place. It is kept for the write-back or the load
    /// it was given to until that is carried out or dropped.
    fn place(&mut self) -> Result<Place, StoreError>;

    /// The `count` lowest free places, ascending.
    fn places(&mut self, count: usize) -> Result<Vec<Place>, StoreError> {
        (0..count).map(|_| self.place()).collect()
    }
}

/// What takes the pages of a load: images under numbers that nothing
/// names until a commit adopts them.
pub trait Load: Places {
    /// Writes `image`, which is the page `page` finished for `place`. Both
    /// were given by this load. The images of a load are written in any
    /// order.
    fn write(&mut self, page: PageNumber, place: Place, image: &Image) -> Result<(), StoreError>;
}
