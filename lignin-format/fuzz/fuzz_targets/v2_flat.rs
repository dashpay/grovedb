//! The flat tree of the new store (`v2-flat-page.md`): `FlatLeaf::{open,
//! from_opened, entry, entries, search, get, check}` and `FlatBranch::{open,
//! from_opened, separator, child, child_index, child_for, check}`, their
//! builders on pages that pass the check, and on the bytes behind the image
//! the rows of the tree: `Row`, `NamespaceEntry`, `Dropped`, `Generations`,
//! `read_bound`, `check_row`.
//!
//! The bytes behind the image are also the key the searches look for.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2_files::flat(data));
