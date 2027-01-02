//! Value pages of the new store (`v2-value-page.md`), a Merk's own and
//! shared ones: `ValuePage::{open, from_opened, entry, find, entries,
//! check}` with the page's links, and `ValueBuilder` on pages that pass the
//! check.
//!
//! The bytes behind the image are the identity the search looks for.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2::value(data));
