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
//! - [`table`] is the table from page number to place: one immutable state
//!   for every epoch, which shares what did not change with those before it.
//! - [`space`] is the account of the places of the page files: which are
//!   taken, which are held, and which are free.
//! - [`store`] is the store itself: [`Store`] opens one, and a [`View`] reads
//!   one state of it.
//! - [`make`] makes a store from pages alone.
//! - [`mark`] is the markers of the pins that checkpoints stand on: the
//!   files by which a store finds out that a checkpoint is gone.
//! - [`pool`] is the images in memory, asked by place.
//! - [`files`] is the files of a store and what a directory holds.
//! - [`rules`] names the rules of the store that a test can take out, one
//!   at a time, to show that a run fails without it.
//! - [`image`] holds an image against the place it lies at and the number
//!   it is asked for by, which is the store's to do once for every image.
//! - [`error`] is what the store answers when it does not answer with what
//!   was asked for.

pub(crate) mod base;
pub mod error;
pub mod files;
pub mod image;
pub(crate) mod journal;
pub(crate) mod ledger;
pub(crate) mod log;
pub mod make;
pub mod mark;
pub mod pool;
pub(crate) mod recover;
pub mod rules;
pub mod seam;
pub mod space;
pub mod store;
pub mod table;
pub mod write;

pub use error::{Error, Refusal};
pub use image::ImageFault;
pub use lignin_format::{
    v2::{Counter, Epoch, Identity, Image, Moved, NodePlace, PageNumber, Place, PAGE_SIZE},
    CommitVersion,
};
pub use make::{First, Making};
pub use pool::{Pin, PoolStats};
pub use seam::{Images, Load, Pages, Places, WriteBack, TOP_LEVELS};
pub use store::{Background, BaseFigures, Options, Store, StoreStats, View};
pub use table::{Head, Table};
pub use write::{
    Committed, EpochPin, GivenBack, LoadSession, Loaded, Made, PinnedPages, WriteSession,
};
