//! The journal of the new store (`v2-files.md`): `journal::scan` over a
//! file, every record it gives written again and read as the one it was,
//! `journal::Record::decode` on the bytes with no frame, and `FileHeader`.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2_files::journal(data));
