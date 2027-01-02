//! The pages of a long value of the new store (`v2-value-page.md`):
//! `LongPage` and `LongIndexPage` with `{open, from_opened, check}`, the
//! list of an index page, `long_page` and `long_index_page` on pages that
//! pass the check, and `PageList` and `LongShape` on the bytes behind the
//! image.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2::long(data));
