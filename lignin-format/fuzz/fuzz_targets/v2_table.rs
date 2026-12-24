//! The table of the new store (`v2-table-page.md`): `TablePage` and
//! `TableDirectoryPage` with `{open, from_opened, place, check}`,
//! `table_page` and `table_directory_page` on pages that pass the check,
//! `TablePosition`, `kind_at`, and the numbers of `v2-format.md` on the
//! bytes behind the image.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| lignin_format_fuzz::v2::table(data));
