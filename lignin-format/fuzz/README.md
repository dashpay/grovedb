# Fuzzing `lignin-format`

Rule B10 of `docs/lignindb/format.md`: a decoder never panics, overflows or
reads out of bounds, whatever its input. These targets check it with
libFuzzer (FMT-08 of the plan), and check on the way that what a decoder
accepts is what the writers write: decoding and then encoding gives the same
bytes back (B8), and the readers of one format agree with each other.

## Targets

| Target | Decoders |
| --- | --- |
| `frame` | `FileHeader::decode`, `RecordHeader::decode`, `read_record`, `FormatVersion::new`, `FileKind::from_code`, the fixed-width ids and `Checksum` |
| `manifest` | `Manifest::decode` |
| `segment` | `segment::decode_file_header`, `BlockTag::decode`, `Block::{read, decode, payload, copy_payload_to}`, `SegmentTrailer::decode`, `SegmentIndex::{decode_tail, blocks}` |
| `table` | `table::{decode, decode_file_header}`, `Decoder::{read, record}`, also on payloads without their frame and on checkpoints of thousands of links |
| `value_log` | `value_log::{scan, read_value, record_len}`, `ValueRecord::decode`, `ValuePointer::{decode, read}`, `ValuePlace::decode`, `PendingValue::new` |
| `flat_page` | `FlatPage::{decode, from_validated}` and every accessor of a leaf and a branch, checked or not |
| `tree_page` | `TreePage::{decode, from_validated, check, check_fragments}`, `TreeCell::decode`, every accessor, and `TreePageMut` on pages that decode (W5) |
| `delta` | `DeltaRun::decode` with `deltas` and `created`; `DeltaRun::apply`, `apply_chain` and `consolidate` on valid pages (A4) |
| `flat_run` | `FlatRun::decode` with `changes`; `FlatRun::apply` on valid pages |
| `wal` | `wal::{read_file_start, scan}`, the group readers, and `LogCursor::step` driven by `record_len`, which must end the valid part where `scan` does |
| `wal_record` | `wal::Record::decode`, `wal::record_len`, `read_logged_value`, `read_pending_value`, and a background change on the page it names |
| `v2_spine` | `v2::SpinePage::{open, from_opened, record, node, find, find_with, nodes, check}`, every accessor of a `SpineRecord`, and `SpineBuilder` on pages that pass the check |
| `v2_value` | `v2::ValuePage::{open, from_opened, entry, find, entries, check}` on a Merk's own pages and on shared ones, and `ValueBuilder` on pages that pass the check |
| `v2_long` | `v2::LongPage` and `v2::LongIndexPage` with `{open, from_opened, check}`, `PageList`, `LongShape`, and `long_page` and `long_index_page` on pages that pass the check |
| `v2_table` | `v2::TablePage` and `v2::TableDirectoryPage` with `{open, from_opened, place, check}`, `TablePosition`, `kind_at`, the numbers of `v2-format.md`, and `table_page` and `table_directory_page` on pages that pass the check; `v2::FreeMapPage::{open, from_opened, is_free, free, places, check}` and `FreeMapBuilder` on pages that pass the check |
| `v2_flat` | `v2::FlatLeaf::{open, from_opened, entry, entries, search, get, check}`, `v2::FlatBranch::{open, from_opened, separator, child, child_index, child_for, check}`, their builders on pages that pass the check, and the rows of the flat tree on the bytes behind the image: `Row`, `NamespaceEntry`, `Dropped`, `Generations`, `read_bound`, `check_row` |
| `v2_journal` | `v2::journal::scan` over a file, each record it gives written again and read as the one it was, `journal::Record::decode` on the bytes with no frame, and `v2::FileHeader` |
| `v2_manifest` | `v2::manifest::Manifest::decode`, and `encode` on what was read, which gives the file again |
| `v2_log` | `v2::log::scan` over a file, every entry of every group it gives, and each group written again with `GroupWriter` from what it says, which then says the same |

Every input is a control byte and the bytes under test. Bit 0 of the control
byte keeps the checksums as they are. When it is clear, the target writes the
right checksum into every frame it finds before it decodes, so the fuzzer
reaches the decoders behind the checksums. The other bits are each target's
own: a page size, a limit, or which reader runs.

An input of a target of a page of the new store (`v2_spine`, `v2_value`,
`v2_long`, `v2_table`, `v2_flat`) is the control byte, one page of 4,096
bytes, filled with zeros where the input is shorter, and the bytes the target
searches the page with. With bit 0 clear the page gets the checksum of the
place it lies at. Bit 1 reads it from another place and bit 2 asks for it
under another number than it names: the target holds the readers to refusing
both. A page that passes its whole check must come out of its writer again as
the same bytes.

An input of a target of a file of the new store (`v2_journal`, `v2_manifest`,
`v2_log`) is the control byte and the file. With bit 0 clear the file header
and every frame behind it get their checksums. What a scan gives is written
again with the crate's writers and must read as what it was; a manifest that
reads must be written again as the same file.

## Running

The targets need a nightly toolchain and `cargo-fuzz`. Overflow checks come
with `--debug-assertions`. The format crate has no unsafe code, so the
sanitizer is not needed for bounds; run with AddressSanitizer as well to cover
the dependencies.

```sh
cd lignin-format/fuzz
./seed.sh corpus-seeds
cargo +nightly fuzz build -s none --debug-assertions
cargo +nightly fuzz run -s none --debug-assertions tree_page corpus/tree_page corpus-seeds/tree_page \
    -- -fork=8 -rss_limit_mb=1024 -max_len=16384
```

## Golden files

`golden/v<N>/` holds a file of each kind, page and run of format version
*N*, written by `lignin-format/tests/golden_files.rs` from fixed contents.
That test holds every committed file to its contents and, except a segment,
whose LZ4 stream is not part of the format, to the bytes the writers write.
`seed.sh` builds the seed corpus of every target from them.

While version 1 is open (U10 of `format.md`), a deliberate change of a layout
rewrites the files with
`LIGNIN_WRITE_GOLDEN=1 cargo test -p lignin-format --test golden_files`; run the
test again without the variable to check them. Once a version is released its
files never change, and a new version adds its own directory next to them
(U9).

`golden/v2/` holds one page of each kind of the new store, a journal, a
manifest and a log, written by `lignin-format/tests/v2_golden_files.rs` from
the fixed contents of `tests/v2_pages`, and held by that test to their
contents, to the bytes the writers write and to checksums computed bit by
bit. Format version 2 is frozen (`docs/lignindb/v2-format.md`, section 7):
these files never change, and the test writes no file that is there. The
two files of the value pages are pages of the kinds 26 and 27, whose
entries state the length of Merk's record.
`LIGNIN_WRITE_GOLDEN=1 cargo test -p lignin-format --test v2_golden_files`
writes a file of the test's fixtures that is not there, and with every file
committed it writes nothing. It is how the file of a kind comes to be that
a later version adds to the fixtures.

## Found inputs

`found/<target>/` holds inputs that fuzzing found and that reach what the
seeds made of the golden files do not reach. For each target of the new
store they are chosen from the corpus of one hour of libFuzzer: again and
again the input that adds the most, for its size, to what the seeds and the
inputs chosen before it reach, until 64 KiB a target are spent or no input
adds anything. What an input reaches is the features that libFuzzer writes
for it into the control file of a merge
(`-set_cover_merge=1 -merge_control_file=<file>`); an input counts with 256
bytes more than it has, so that a few bytes that add one feature do not
crowd out an input that adds many.

`seed.sh` puts them beside the seeds of their target, and the test
`every_target_takes_what_fuzzing_found` of this crate runs each target on
its own without a fuzzer. It also holds that, of a target of pages, at
least one input is an image of a kind that the target reads.

They are inputs and no golden files: a byte of them says nothing of the
format, and a later run may add to them or replace them.

## What the fuzzer cannot reach

A value of the value log or of the log is cut into records of at most
2^27 - 14 bytes, and a commit group into parts of at most 2^27 - 4 bytes, and
every record but the last must be full. An input of 128 MiB is far beyond
what a fuzzer builds, so the paths that read a second record of a value or a
second part of a group are fuzzed only up to the check that refuses a short
first one. The unit tests of `value_log` and `wal` run those paths with small
limits.
