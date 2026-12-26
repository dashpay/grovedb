//! The page store of the new design: pages of 4 KiB at places of page
//! files, and a table from page number to place.
//!
//! It stands beside the store of the modules next to it and shares no state
//! with it. It knows places, page numbers, images, epochs and the records of
//! its journal, and no tree, key or hash. The bytes are those of
//! `lignin_format::v2`.
//!
//! - [`seam`] is what the store and the maker of its pages say to each
//!   other: how a page is read, who gives out page numbers and places, the
//!   value of a write-back, and the writes of a load.
//! - [`image`] holds an image against the place it lies at and the number
//!   it is asked for by, which is the store's to do once for every image.
//! - [`error`] is what the store answers when it does not answer with what
//!   was asked for.

pub mod error;
pub mod image;
pub mod seam;

pub use error::{Error, Refusal};
pub use image::ImageFault;
pub use lignin_format::{
    v2::{Counter, Epoch, Identity, Image, Moved, NodePlace, PageNumber, Place, PAGE_SIZE},
    CommitVersion,
};
pub use seam::{Images, Load, Pages, Places, WriteBack, TOP_LEVELS};
