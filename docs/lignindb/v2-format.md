# LigninDB on-disk format of the new store: numbers, pages and checksums

**Format version 2 is frozen.** Under its format version and its kind code,
a byte of these formats never changes again. A change comes as another
format version or as a kind code that is not given yet, and a build that
does not know a code refuses it by name (section 7). The golden files hold
that. It holds for every document of the table below.

This is the first of the documents of the formats of the new store, which
the section "The redesign" of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052))
describes: a store of pages of 4 KiB, each whole and used as it was read. It
defines what the pages share:

- the numbers a page holds and how each is written (section 2)
- the page, its kinds and its checksum (section 3)
- how the records of a page lie in it (section 4)
- what reading a page checks, and what it leaves to a whole check (section 5)
- the errors (section 6)
- what the freeze fixes, and the room a later version has (section 7)

The pages themselves, and the files that are no pages, are in documents of
their own:

| Document | What it defines |
| --- | --- |
| [`v2-spine-page.md`](v2-spine-page.md) | the spine page, which holds the nodes of Merk trees |
| [`v2-value-page.md`](v2-value-page.md) | the value pages, and the pages of a value that is longer than a page |
| [`v2-flat-page.md`](v2-flat-page.md) | the leaf and the branch of the flat tree, the keys of its rows, and the rows the store keeps of its own |
| [`v2-table-page.md`](v2-table-page.md) | the table from page number to place, and its directory |
| [`v2-log.md`](v2-log.md) | the log: the group of a commit and its entries |
| [`v2-files.md`](v2-files.md) | the file header, the journal with the records of the write-backs and of the pins, the manifest, and the page of the free map |

The formats of today's store are a different set and do not change:
[`format.md`](format.md), [`tree-page.md`](tree-page.md),
[`flat-page.md`](flat-page.md), [`page-delta.md`](page-delta.md),
[`page-table.md`](page-table.md), [`segment-manifest.md`](segment-manifest.md),
[`log-format.md`](log-format.md) and
[`value-log-format.md`](value-log-format.md). The new store takes from them
the byte conventions B1 to B4 of `format.md` (little-endian, fixed-width
fields, no padding for alignment) and the checksum function of its rules C1
and C2. No page of one store is a page of the other (N4).

The code is `lignin_format::v2`: the numbers in `ids`, the page in `page`,
the errors in `error`. It encodes, checks and reads bytes, and knows no file
of a file system, no pool of pages, no transaction and no Merk. Section 8
maps each rule to its code and its tests.

## 1. Terms

- **Page.** 4,096 bytes that are written, checked and read as one. An
  **image** is the bytes of one page.
- **Page number.** The name by which records name a page. It stays with the
  page's contents when the page is written to another place.
- **Place.** Where an image lies: a file of the store and an index in that
  file. The table turns a page number into a place.
- **Node.** A node of a Merk tree. Its **identity** is a number it is given
  once and keeps for as long as it exists, whatever page its record lies in.
- **Record.** What a page holds of one node. A record lies in a **slot** of
  its page.

## 2. Numbers

Every number is little-endian and has a fixed width.

| Number | Bytes | Values | The zero bytes |
| --- | --- | --- | --- |
| Page number | 4 | 1 to 2^32 - 1 | no page |
| Slot | 1 | 0 to 254 | a slot; the byte 255 is no slot |
| Node place | 5 | a page number, then a slot | no place |
| Place | 4 | a file, 1 to 63, in the six high bits; an index, 1 to 2^26 - 1, in the 26 low bits | no place |
| Identity | 5 | 1 to 2^40 - 1 | no identity |
| Generation | 5 | 1 to 2^40 - 1 | no generation |
| Epoch | 8 | 0 to 2^64 - 1 | the first epoch |

- **N1. A number that has a "no" value is refused where a value is
  required.** A decoder answers `None` for the zero bytes of a page number,
  a node place, an identity and a generation, and for the byte 255 of a slot.
  A place decodes to `None` for four zero bytes and to an error for bytes
  that name a file without an index or an index without a file.
- **N2. A page has at most 255 slots,** so a slot is one byte and a node
  place five.
- **N3. A place is a file and an index.** The index counts the pages of the
  file from 1; a file's first 4,096 bytes are its header and no page. A file
  of the largest index is 256 GiB. Two rules follow from a place being under
  the checksum of the page that lies there (P3):
  - A file keeps its number in every checkpoint that inherits it. Under
    another number its pages fail their checksum.
  - A store has at most 63 files that hold pages. The format has no number
    for a 64th, and a store that would need one refuses by name.
- **N4. Nothing of today's store is a page here.** The first byte of an
  image is its kind (P2). The codes 1, 2 and 3, which are the page kinds of
  today's store, are refused by a name of their own.
- **N5. An identity and a generation are 40 bits.** At one thousand new
  nodes a second, every second, the identities last for 34 years.

A **length** that has no fixed width is written as an unsigned LEB128 number
of at most 32 bits: seven bits a byte, the low ones first, the high bit of a
byte set where another byte follows.

- **N6. A length has one form,** the shortest. A length whose last byte is
  zero behind another byte, one of more than five bytes, and one of more than
  32 bits are refused.

## 3. The page

```
0       kind (1 byte)
1       header and contents of the kind
4092    checksum (4 bytes)
4096
```

- **P1. A page is 4,096 bytes.** Bytes of another length are no page.
- **P2. The first byte is the kind.**

  | Code | Kind | Document |
  | --- | --- | --- |
  | 16 | spine page | `v2-spine-page.md` |
  | 19 | page of a long value | `v2-value-page.md` |
  | 20 | index page of a long value | `v2-value-page.md` |
  | 21 | leaf of the flat tree | `v2-flat-page.md` |
  | 22 | branch of the flat tree | `v2-flat-page.md` |
  | 23 | table page | `v2-table-page.md` |
  | 24 | directory page of the table | `v2-table-page.md` |
  | 25 | page of the free map | `v2-files.md` |
  | 26 | value page of a Merk's own | `v2-value-page.md` |
  | 27 | shared value page | `v2-value-page.md` |

  Any other code is refused: 1, 2 and 3 as a page of today's store, 17 and
  18 as codes that are withdrawn (section 7), the rest as no kind.
- **P3. The last four bytes are the checksum of the place and the page.** It
  is the masked CRC32C of `format.md` (C1, C2) over the four bytes of the
  place the image lies at, as N3 writes them, and then the first 4,092 bytes
  of the image. The place itself is not in the page.

  So an image that is torn or damaged is refused, and so is a whole image
  that was written to, or read from, another place than the one it was made
  for.
- **P4. A page names itself.** Each kind's header holds the page's number,
  or for a page of the table its index. A reader asks for a page by that
  number and is refused an image that holds another: a table entry that
  names the image of another page is found at the first read.
- **P5. Every byte a page does not use is zero.**

## 4. Records in a page

A spine page, a value page and a page of the flat tree hold records of
different lengths. All lay them out the same way. A flat page calls its
records entries, puts its prefix between the header and the directory, and
keeps the high bits of a directory field for the form of a value
(`v2-flat-page.md`).

```
header | directory, one field a record -->      zeros      <-- records | checksum
```

- **L1. The directory follows the header** and has one field of two bytes
  for each record: the offset of the record's first byte from the start of
  the page.
- **L2. The records lie against the checksum, in the order of the
  directory.** The first record ends at byte 4,092. Each later one ends
  where the one before it in the directory begins.
- **L3. A record has no length field.** It ends where L2 says, and its last
  field takes what is left of it.
- **L4. The bytes between the directory and the lowest record are zero**
  (P5).

## 5. Reading

A reader takes an image in one of two ways.

- **Opened from bytes** that were read from a place, with the number the
  reader asked for. This checks, in this order, the length (P1), the
  checksum with the place (P3), the kind (P2) and the number (P4).
- **Taken as it was opened before,** as a pool of pages hands it out. The
  checksum is not made again.

After that:

- **R1. A reader never panics, whatever the bytes are.** Every accessor
  checks the bounds of what it reads and answers with a value or an error.
- **R2. A reader copies nothing and allocates nothing.** What it answers
  with are the bytes of the image.
- **R3. A field is checked when it is read.** Reading one record does not
  read the others, and reading one field of a spine page's record does not
  read the record's other fields.
- **R4. The whole check is a call of its own.** It reads every record and
  holds the page to its one form: every rule of the page's document, P5 and
  L1 to L4. A page that passes it comes out of its writer again as the same
  bytes.
- **R5. A page has one form.** For what a page holds there is one sequence
  of bytes, the one its writer writes. A reader that did not run the whole
  check has not been told that the page is in it.

## 6. Errors

Every decoder and builder answers with `Error`, whose `Display` text is one
line.

| Error | When |
| --- | --- |
| `PageLength` | the bytes are not 4,096 (P1) |
| `Checksum` | the stored checksum is not that of the bytes at this place (P3) |
| `OldPageKind` | the kind is 1, 2 or 3 (N4) |
| `WithdrawnPageKind` | the kind is 17 or 18, which are withdrawn (section 7) |
| `UnknownPageKind` | the kind is no code of P2 |
| `WrongPageKind` | the image is a page of another kind than the reader asked for |
| `WrongNumber` | the image names another page than the reader asked for (P4) |
| `Page(fault)` | the header or the layout of the page is not valid |
| `Record { at, fault }` | the record in the slot `at`, or the entry of a value page at the position `at`, is not valid or cannot be written |
| `Entry { at, fault }` | the entry of a flat page at the position `at` is not valid or cannot be written |
| `PageFull` | a builder was given more than the page holds; the builder is as it was |
| `Body(fault)` | a record of a file, an entry of the log, or the manifest is not valid (`v2-log.md`, `v2-files.md`) |

The errors of a file's header and of its frames are in `v2-files.md`.

A `Fault` names the rule that was broken. Each page's document names the
faults of its rules.

## 7. The freeze, and a later version

Format version 2 is frozen: it is the format a store is kept in. The rules
below say what that fixes and where a later version of the format finds its
room. No byte is spent on that room. It is the codes that this version does
not give.

- **Z1. Under its format version and its kind code a byte never changes.**
  The format version in a file's header, and the kind code in front of a
  page, a record or an entry, fix every byte behind them and what each
  means. A byte or a bit that is reserved stays zero, and a value that a
  field does not have stays refused.
- **Z2. A change comes as another format version or as a code that is not
  given.** A later version may add a kind of file, of page, of record of the
  journal and of entry of the log, and a column of the flat tree, each under
  a code of the table below that this version does not give. What it changes
  of a kind that exists it writes under a new code beside the old one, or in
  a file whose header has the later format version.
- **Z3. A code once given is never given another meaning,** also after its
  kind has gone out of use. So a build of any later version reads a page, a
  record or an entry of a code of this version as this version wrote it,
  whichever store it lies in. The one exception are the page kinds 17 and
  18, which are withdrawn (below): they are given no other meaning either,
  and every build refuses them.
- **Z4. A build that does not know a code refuses it by name, and does not
  guess.** It does not skip what stands under the code, does not read it as
  a kind it knows, and does not take it for the torn end of a file. For each
  place a code lies, the table names the error. `RecordKind` is given for a
  kind byte and for nothing else: for a code that is not given, and for a
  code that is given where another stands (below). `Column` is also the
  fault of other rules of the rows (`v2-flat-page.md`, sections 7 and 8).
- **Z5. A store says in its manifest what it holds.** The format version in
  the header of the manifest is the store's. A later version that writes
  into a store what this version does not know writes that manifest with the
  later format version first. A build of this version then refuses the
  store when it opens it, by the manifest's header, before it has read a
  page or written a byte. Z4 is what it falls back on at every other read.

| Code | Where it lies | Given in version 2 | A code that is not given |
| --- | --- | --- | --- |
| format version | bytes 10 and 11 of every file's header | 2; 1 is the store before | `UnknownVersion`, read before the file's kind; for 1 `OldStore` |
| file kind | bytes 8 and 9 of the header | 1, 2, 6, 7 (`v2-files.md`, section 2) | `UnknownFileKind` |
| page kind | the first byte of a page | 16 and 19 to 27 (P2); 17 and 18 are withdrawn; 1 to 3 are the store before | `UnknownPageKind`; for 17 and 18 `WithdrawnPageKind`; for 1 to 3 `OldPageKind` |
| record of a log file behind its start record | the first byte of a frame's payload | 4, a part of a group | `Body(RecordKind)` |
| entry of the log | the first byte of an entry | 16 to 28 (`v2-log.md`, section 4) | `Body(RecordKind)` |
| record of the journal | the first byte of each part's payload | 1 to 3 (`v2-files.md`, section 3) | `Body(RecordKind)` |
| column of the flat tree | the first byte of a row's key | 1 to 4 and 16 to 19 (`v2-flat-page.md`, section 7) | the fault `Column` |

**The layout was opened once, before any store was kept in it, for one
thing: an entry of a value page states the length of Merk's record of its
node** (`v2-value-page.md`, V12). The two kinds of value page were written
under the codes 17 and 18 with entries that held no such length. They are
written under 26 and 27 now, and nothing else of the layout changed with
them: no byte of another page, of a record or of a file.

The codes 17 and 18 are withdrawn. No build writes a page under them. Every
build refuses a page that it reads under one of them, by a name of its own
(`WithdrawnPageKind`), so a store that was made before is refused and never
read as if its entries held the length. And neither code is given again
(Z3). There is no second opening: from here on a change comes as Z2 says.

**The manifest has no code of its own.** Its layout is that of its file's
format version. Under version 2 its one record has no room for a field
more: a byte behind its last list is refused (`Trailing`), and so is a file
of a kind or in a state that this version does not give (`File`). A later
layout of the manifest is a later format version, and Z5 makes that the
first thing an older build reads of the store.

**The start record of a log file changes only with the format version
too.** It is the first record of every log file: kind 1, in a frame whose
payload is 17 bytes. The first record is read under that limit. A first
record that is longer, as a part of a group is, is refused as a frame
(`Frame`: too long) before its first byte is read, and one that fits and
begins with another byte than 1 is `Body(RecordKind)`. A later layout of
the start record is a later format version, in the header of the log file.

**In a file of records, a kind that is not known is no torn end.** A scan of
a log file or of a journal file ends at the first record it does not take
and says why (`v2-log.md`, section 8; `v2-files.md`, section 6).

- Where a frame is cut, or its checksum does not hold, the scan ends with
  `Frame`. That is what a crash leaves at the end of a file.
- Where the scan reads, in a frame whose checksum holds, a kind byte that
  this version does not have in that place, it ends with
  `Body(RecordKind)`, and stands at the first byte of the record or the
  group that the frame is a part of.

The checksum says that the frame with the kind byte was written as it is
read. Of the frames behind it, of the same record or group, the scan says
nothing: it has not read them, and they may be missing. A store may take the
first for the end of the file. It never takes the second for it: a writer
wrote there what this build does not read, so the store refuses the file
and cuts nothing.

`RecordKind` is also given for a code of this version that stands where
another does: for a record behind the start record of a log file that is no
part of a group, the start record among them, and for a part of a record of
the journal whose kind is not that of the record's first part (J1). A store
refuses the file for these as well.

**The golden files** are `lignin-format/fuzz/golden/v2`: a page of each
kind, a journal, a manifest and a log, written once from fixed contents.
Each is a page or a file by itself. Together they are no store: a place, an
identity or a flag in one of them is not held to what another holds.
`lignin-format/tests/v2_golden_files.rs` holds every one of them to the
bytes that the writers write today and to its contents as the readers read
it, and never writes a file again that is there. That is how Z1 is held: a
change of a byte under a code of this version fails that test. A later
version adds the files of what it adds beside them. The two files of the
value pages are pages of the codes 26 and 27. No golden file is a page of a
code that is withdrawn: the test makes one of each of the two files and
holds it to its refusal.

## 8. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| N1, N2, N5 | `ids::{PageNumber, Slot, NodePlace, Identity, Generation, Epoch}` | `a_page_number_round_trips_and_zero_is_none`, `a_slot_is_one_byte_below_255`, `a_node_place_is_a_page_number_and_a_slot`, `an_identity_and_a_generation_are_forty_bits_from_one`, `an_epoch_counts_up_from_zero` |
| N3 | `ids::Place` | `a_place_is_six_bits_of_file_and_twenty_six_of_index`, `every_four_bytes_are_a_place_no_place_or_refused` |
| N4, P2 | `page::PageKind`, `page::kind_at` | `a_kind_has_one_code_and_no_code_of_the_store_before`, `an_image_of_another_kind_or_of_the_store_before_is_refused_by_name` |
| N6 | `page::Fields::varint` | `a_length_has_one_form_and_every_other_is_refused` |
| P1 | `page::verified` | `an_image_that_is_cut_or_too_long_is_refused_by_its_length` |
| P3 | `page::{seal, verified}` | `a_sealed_image_verifies_at_its_place_and_at_no_other`, `every_flipped_bit_of_an_image_is_refused`, `a_torn_image_is_refused`, `a_place_that_reads_as_zeros_is_no_page_even_where_its_checksum_fits` |
| P4 | each page's `open` | `a_page_is_refused_at_another_place_under_another_number_or_as_another_kind` and its like in each page's tests |
| R1 | every reader | the fuzz targets `v2_spine`, `v2_value`, `v2_long`, `v2_table`, `v2_flat`, `v2_journal`, `v2_manifest`, `v2_log`; `every_target_takes_the_pages_and_what_is_made_of_them`, `every_target_takes_the_files_and_what_is_made_of_them` |
| R2 | every reader | `lignin-format/tests/v2_alloc.rs`, under a counting allocator |
| R4, R5 | each page's `check` | the fuzz targets; `no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form` |
| Z1 | the writers of every page and file | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, which writes no file that is there; `every_stored_checksum_is_the_reference_crc32c_of_the_place_and_the_page`, `the_checksums_of_a_file_are_the_reference_crc32c_of_its_header_and_its_frames`, and a test of each file's contents; `the_examples_of_the_documents_are_the_golden_pages` |
| Z2 to Z4, the format version | `file::FileHeader::decode` | `lignin-format/tests/v2_later_version.rs`: `a_file_of_a_format_version_that_is_not_given_is_refused_by_name` |
| Z2 to Z4, a kind of file | `file::FileKind::from_code` | `a_file_of_a_kind_that_is_not_given_is_refused_by_name` |
| Z2 to Z4, a kind of page | `page::PageKind::from_code`, `page::kind_at`, each page's `open` | `a_page_of_a_kind_that_is_not_given_is_refused_by_name`; `a_kind_has_one_code_and_no_code_of_the_store_before` |
| Z3, the codes that are withdrawn | `page::PageKind::{from_code, WITHDRAWN}`, `Error::WithdrawnPageKind` | `a_kind_has_one_code_and_no_code_of_the_store_before`, `an_image_of_another_kind_or_of_the_store_before_is_refused_by_name`, `a_page_of_a_kind_that_is_not_given_is_refused_by_name`; `lignin-format/tests/v2_golden_files.rs`: `a_value_page_under_a_code_that_is_withdrawn_is_refused_by_name` |
| Z2 to Z4, the log | `log::scan`, the reader of an entry | `an_entry_of_the_log_of_a_kind_that_is_not_given_is_refused_by_name`, `a_record_of_a_log_file_of_a_kind_that_is_not_given_is_refused_by_name` |
| Z2 to Z4, the journal | `journal::scan`, `journal::Record::decode` | `a_record_of_the_journal_of_a_kind_that_is_not_given_is_refused_by_name` |
| Z2 to Z4, a column | `rows::Row::of`, `rows::check_row` | `a_row_of_a_column_that_is_not_given_is_refused_by_name` |
| Z5, the manifest | `manifest::Manifest::decode` | `the_manifest_changes_only_with_the_format_version` |
