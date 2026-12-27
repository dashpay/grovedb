//! The maker of the new store's pages (`lignin_tree::maker`), fed from a
//! grove and measured.
//!
//! - [`feed`] walks a grove of the RocksDB engine and gives every Merk of
//!   it to the bulk builder, and its flat records to the builder of the
//!   flat tree.
//! - [`measure`] holds the pages that were built to the grove they were
//!   built from, record by record, and counts what a read of them passes.
//! - [`drive`] puts the writes of a workload into a forest in memory,
//!   which gives each group of them to the maker of one group.

pub mod drive;
pub mod feed;
pub mod measure;
