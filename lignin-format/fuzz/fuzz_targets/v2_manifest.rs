//! The manifest of the new store (`v2-files.md`): `Manifest::decode`, and
//! `Manifest::encode` on what was read, which gives the file again.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2_files::manifest(data));
