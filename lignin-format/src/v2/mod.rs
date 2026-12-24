//! The formats of the new store, format version 2: pages of 4 KiB that are
//! used as they were read.
//!
//! The layout of format version 2 is not final: no store is to be kept in
//! it, and its golden files follow with the freeze.
//!
//! Every format here is a pure function over bytes and knows no file, pool,
//! transaction or Merk. They stand beside the formats of the store before,
//! which the modules above this one hold and which do not change. The rules
//! they share are in `docs/lignindb/v2-format.md`.

pub mod error;
pub mod file;
pub mod flat;
pub mod free;
pub mod ids;
pub mod journal;
pub mod list;
pub mod log;
pub mod long;
pub mod manifest;
pub mod page;
pub mod rows;
pub mod spine;
pub mod table;
pub mod value;

pub use error::{Error, Fault};
pub use file::{FileHeader, FileKind, FORMAT_VERSION};
pub use flat::{FlatBranch, FlatBranchBuilder, FlatEntry, FlatLeaf, FlatLeafBuilder};
pub use free::{FreeMapBuilder, FreeMapPage, FREE_MAP_PLACES};
pub use ids::{Counter, Epoch, Generation, Identity, NodePlace, PageNumber, Place, Slot};
pub use list::{Adopted, List, Moved, PagePlace};
pub use long::{long_index_page, long_page, LongIndexPage, LongPage, LongShape, PageList};
pub use page::{kind_at, Hash, Image, PageKind, PAGE_SIZE};
pub use rows::{
    check_row, read_bound, Column, Columns, Dropped, End, Generations, NamespaceEntry, Prefix, Row,
    Unhosted,
};
pub use spine::{
    Found, Heights, HostedMerk, HostedMerks, Hosting, Lengths, Link, Node, SpineBuilder, SpinePage,
    SpineRecord, Value, ValueKind,
};
pub use table::{
    table_directory_page, table_page, TableDirectoryPage, TablePage, TablePosition, TABLE_ENTRIES,
};
pub use value::{EntryValue, ValueBuilder, ValueEntry, ValuePage};
