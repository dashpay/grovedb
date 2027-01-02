//! The log of the new store (`v2-log.md`): `log::scan` over a file, every
//! entry of every group it gives, and each group written again from what
//! it says with `GroupWriter`, which then says the same.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2_files::log(data));
