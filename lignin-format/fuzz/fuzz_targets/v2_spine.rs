//! Spine pages of the new store (`v2-spine-page.md`): `SpinePage::{open,
//! from_opened, record, node, find, find_with, nodes, check}`, every
//! accessor of a `SpineRecord`, and `SpineBuilder` on pages that pass the
//! check.
//!
//! The bytes behind the image are the key the searches look for.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2::spine(data));
