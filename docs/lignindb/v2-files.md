# LigninDB on-disk format of the new store: the files, the journal, the manifest and the free map

The new store is a manifest, page files, log files and journal files. This
document defines, for the new store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the header that every file starts with (section 2)
- the journal, which holds the records of the write-backs and of the pins
  (section 3)
- the manifest, which holds what an open starts from (section 4)
- the page of the free map (section 5)
- reading, writing and the errors (section 6)

It builds on [`v2-format.md`](v2-format.md): the numbers (N1 to N3), the
page and its checksum (P1 to P5). The log is in [`v2-log.md`](v2-log.md),
the table and its directory in [`v2-table-page.md`](v2-table-page.md).

It does not say when a write-back runs, in which order its writes are
synced, or how an open replays the journal and the log. It says what the
bytes are and what each record states.

The files of today's store are in [`format.md`](format.md),
[`segment-manifest.md`](segment-manifest.md) and
[`log-format.md`](log-format.md) and do not change.

The code is `lignin_format::v2::{file, journal, list, manifest, free}`.
Section 7 maps each rule to its code and its tests.

## 1. Terms

- **Write-back.** The work that makes the pages which the commits since the
  last one changed, each as a whole image at a free place. It makes an
  **epoch**: a state of the table from page number to place.
- **Base.** The epoch that the manifest names, with all an open needs to
  start from it.
- **Pin.** A hold on an epoch: the places its table names are not free while
  the pin stands. A checkpoint stands on a pin of the store it was made of.
- **Free.** A place is free where nothing names it: not the base's table,
  not what the base itself lies in (the pages of its table, of its directory
  and of its free map), and no pin's table or pages.
- **Frame.** The default frame of `format.md`: the payload's length (4),
  the checksum of those four bytes and the payload (4), the payload.

## 2. The file header

Every file starts with the header of today's store with another format
version, so that each store refuses the files of the other by name.

```
offset  size  field
     0     8  magic "LIGNINDB"
     8     2  file kind
    10     2  format version: 2
    12     4  sequence
    16     4  checksum of bytes 0..16
```

| Code | Kind | Sequence |
| --- | --- | --- |
| 1 | manifest | zero |
| 2 | log file | the file's id |
| 6 | page file | the file's number, 1 to 63: the file of every place in it |
| 7 | journal file | the file's id |

- **H1. The checks run in this order:** length, magic, checksum, format
  version, kind, sequence.
- **H2. A file of today's store is refused by name,** before its kind is
  looked at: its format version is 1. Any other version is unknown, and is
  refused by its number before the kind is looked at too: a later version
  may have kinds of file that this one has not (`v2-format.md`, section 7).
- **H3. A sequence is one its kind has.** A file id is a number from 1 that
  is not the reserved one of `format.md`.
- **H4. The first 4,096 bytes of a page file are its header and no page.**
  The page with the index *i* lies at the offset 4,096 *i* (N3).

## 3. The journal

A write-back and the making and the release of a pin change which places
are in use. Each writes one record to the journal when its pages are
durable, so that an open reads the journal behind its base and not the log
between the write-backs.

### 3.1 The file and the record

```
file header   20 bytes: kind 7 (journal), the file's id as its sequence
records       back to back
```

A record is one or more **parts**, each in a frame. The payload of a part:

```
0  the record's kind
1  flags: bit 0 is set in the last part of its record, the others zero
2  the part's number in its record, from zero (4)
6  the next bytes of the record's body, at least one
```

The body of a record is the bytes of its parts, joined.

| Code | Record |
| --- | --- |
| 1 | write-back |
| 2 | pin made |
| 3 | pin released |

### 3.2 The write-back record

```
 0  the epoch it makes (8)
 8  the commit it covers: a version (8)
16  the identity counter (5)
21  the root of the flat tree: a page number, or zero (4)
25  the count of the pages (4)
29  the count of the freed places (4)
33  the count of the adopted pages (4)
37  the count of the moved nodes (4)
41  the four lists
```

| List | An item | What it states |
| --- | --- | --- |
| pages | page number (4), place (4) | the place the page's image has from this epoch on; four zero bytes where the page number is given up |
| freed | place (4) | a place that is free from this epoch on |
| adopted | page number (4), place (4) | a page that a commit it covers adopted from a load |
| moved | identity (5), node place (5) | a node it gave a place: its first, or a new one |

- **A page that is joined into another or emptied leaves the table.** Its
  number stands in the list of pages with a place of zero, and the place its
  image had stands in the freed list, as the old place of every page that
  was written again does.
- **The freed list leaves out what a pin holds.** A place that the table of
  a pin still names is not free, whatever this epoch's table says.
- **The record lists no page of the table.** Table and directory pages are
  written where a base is made and where a pin is made.

### 3.3 The records of a pin

```
pin made       the pin's id (8)
               its epoch (8)
               the count of its directory's places (2)
               the places of its directory pages, in the directory's
               order (4 each)
               the count of the places it takes back (4)
               those places (4 each)

pin released   the pin's id (8)
               the count of the places it frees (4)
               those places (4 each)
```

- **A pin that is made takes places back:** those that a write-back after
  its epoch has recorded as freed and that its table still names. Without
  the list a reader of the journal would hold them for free.
- **A pin that is released frees places:** those that it alone held.
- The pins that stand at a base are in the manifest (section 4), and no
  record of a write-back names a pin.

### 3.4 Example

A write-back record of one part, as its payload:

```
 0  01                       kind: write-back
 1  01                       the last part
 2  00 00 00 00              part 0
 6  09 00 00 00 00 00 00 00  it makes epoch 9
14  08 07 00 00 00 00 00 00  and covers the commit 1,800
22  05 04 03 02 01           the identity counter
27  01 00 00 00              the flat tree's root is page 1
31  02 00 00 00              two pages
35  02 00 00 00              two freed places
39  01 00 00 00              one adopted page
43  01 00 00 00              one moved node
47  07 00 00 00  28 00 00 04   page 7 lies at index 40 of file 1
55  08 00 00 00  00 00 00 00   the number 8 is given up
63  0C 00 00 04              freed: index 12 of file 1
67  03 00 00 08              and index 3 of file 2
71  84 03 00 00  05 00 00 0C   adopted: page 900 at index 5 of file 3
79  4D 00 00 00 00  07 00 00 00 02
                             node 77 lies in slot 2 of page 7
```

### 3.5 Rules

- **J1. The parts of a record have one kind and are numbered from zero.**
  The last, and no other, has bit 0 of its flags set. A part holds at least
  one byte of the body.
- **J2. A record counts only when all its parts are there.** A journal ends
  where the first record begins that is not whole or not valid; what lies
  behind is no part of the journal. One case is kept apart: a record of a
  kind that this version does not give (`v2-format.md`, Z4). The frame
  that holds its kind passed its checksum, so a writer wrote that kind, and
  a reader that does not know it refuses the file and drops nothing.
- **J3. Each list ascends by its first field, and holds none of them
  twice:** the pages by their numbers, the places by file and index, the
  adopted pages by their numbers, the moved nodes by their identities. So a
  reader finds an item by binary search in the bytes of the record. The
  places of a pin's directory are in the directory's order and are no such
  list.
- **J4. The id of a pin is not zero.**
- **J5. A body has no byte behind its last list.**
- **J6. A page number, an identity and a place are none of the "no"
  values** (N1), but for the place of a page in the list of pages (3.2).

## 4. The manifest

The manifest is one file that is replaced whole. An open reads it before it
reads a page.

```
file header   20 bytes: kind 1 (manifest), sequence 0
one record    in a frame; its payload is the body
```

```
offset  size  field of the body
     0     4  page size in bytes: 4,096
     4     4  last file id used for a log file, or 0
     8     4  last file id used for a journal file, or 0
    12     8  the base: its epoch
    20     8  the commit it covers
    28     5  the identity counter
    33     4  the root of the flat tree: a page number, or 0
    37     4  the highest page number in use, or 0
    41    12  where the log goes on: file id (4), offset (8)
    53    12  where the journal goes on: file id (4), offset (8)
    65    20  the counts of the five lists (4 each)
    85     8  the pin this store stands on, or 0
    93        the lists
```

| List | An item | What it holds |
| --- | --- | --- |
| directory | place (4) | the directory pages of the base's table, by their indexes |
| free map | place (4) | the pages of the free map |
| moved | identity (5), node place (5) | the nodes that the base's epoch gave a place |
| pins | id (8), epoch (8), count (2), places (4 each) | the pins that stand, each with the places of its directory pages |
| files | kind (2), state (1), zero (1), id or number (4), valid length (8) | the files of the store |

| Code | State of a file | |
| --- | --- | --- |
| 1 | open | the store writes the file. A file of the log or of the journal ends where a reader finds its first record that is not whole, at or behind its valid length |
| 2 | closed | a file of the log or of the journal that ends at its valid length |
| 3 | inherited | a page file that the store took over from the store its checkpoint was made of. It is read, and never written, truncated or punched |

- **M1. The page size is 4,096.**
- **M2. The files ascend by kind and then by id or number,** and none is
  there twice. The manifest itself is not among them.
- **M3. A file of the log or of the journal is open or closed, has a file
  id and is at least its header long.** No such file has an id above the
  last one used for its kind.
- **M4. A page file is open or inherited, has a number from 1 to 63, and is
  whole pages long,** its header counted as the first.
- **M5. The base goes on in files the manifest lists,** at offsets behind
  their headers.
- **M6. Every place the manifest names lies in a page file it lists.**
- **M7. The directory has as many places as the table of the highest page
  number needs,** and none where no page number is in use.
- **M8. The pins ascend by their ids, and no id is zero.**
- **M9. A manifest that stands on a pin names it by its id.** A checkpoint
  is made on a pin of the store it was made of, and its manifest says which,
  so that an open can tell a checkpoint whose pin was lost from files that
  were copied and need none. A store that stands on no pin has zero there.
- **M10. The valid length of an inherited file is a lower bound.** The
  store it was inherited from may still write behind it, so a longer file is
  no damage.
- **M11. The file is its header and one record, and nothing behind it.**

## 5. The free map

For each place of a page file, whether it is free (section 1). The free map
is pages of its own kind, whose places stand in the manifest.

```
0     kind: 25
1     file: the page file, 1 to 63
2     zero (2)
4     first: the index of the first place the page has a bit for (4)
8     bits, one a place: the place first + 8j + i is bit i of byte j,
      and is free where the bit is set
4092  checksum
```

A page has bits for 32,672 places. The page *n* of a file's free map,
counted from zero, begins at the index 1 + 32,672 *n*.

- **U1. A page of the free map is asked for by its file and by the index it
  begins at** and refused under another (P4).
- **U2. The index a page begins at is one a page begins at,** and no index
  above the largest.
- **U3. A place behind the largest index of a file has its bit clear** (P5).
- A bit says nothing of whether the file is long enough to hold the place:
  a file ends where its length in the manifest says.

## 6. Reading and writing

The header is read from the first 20 bytes of a file, alone or as the header
of a kind the reader asks for.

A scan of a journal file reads its header and gives the records in order,
each with the offset it begins at, after all its parts were read and its
body held to J3 to J6. A record of one part is read where it lies, and
reading it allocates nothing; one of several parts is joined first. The scan
ends at the first record that is not whole or not valid, and says how long
the valid part of the file is and why it ended: with `Frame` at a frame
that is cut or damaged, which is what a crash leaves, and with `Body` where
the fault lies in frames whose checksums hold. Of the frames of the record
behind those the scan says nothing: it has not read them. A record of a kind
that this version does not give ends the scan with `RecordKind` (J2), and
so does a part whose kind is not that of its record's first part (J1).

The writers of the three records are given the record's fields and lists
and append its parts. A list that does not ascend is refused, and nothing
is appended then.

The manifest is written from its fields in one call and read in one call,
which holds it to M1 to M9 and M11. A manifest that reads is written again
as the same bytes.

The pages of the free map are read and written as `v2-format.md` says
(section 5).

| Error | When |
| --- | --- |
| `Frame(error)` | the header or a frame is cut or damaged, or the file does not begin with the magic |
| `OldStore` | the file is of today's store (H2) |
| `UnknownVersion` | another format version than 1 and 2 |
| `UnknownFileKind` | the kind is no code of section 2 |
| `WrongFileKind` | the file is of another kind than the reader asked for |
| `FileNumber` | H3 |
| `Body(fault)` | a record, a body or the manifest is not valid |

| Fault | Rule |
| --- | --- |
| `Cut`, `Reserved`, `Order`, `Empty`, `RecordKind`, `TooMany` | J1 |
| `RecordKind` | a record's kind is none of section 3.1 |
| `Order` | J3, M2, M8 |
| `NoPin` | J4, M8; a writer was given zero as the pin a store stands on (M9) |
| `Trailing` | J5, M11 |
| `NoPage`, `NoSlot`, `NoIdentity`, `Place` | J6, and the same fields of the manifest |
| `PageSize` | M1 |
| `File` | M3, M4 |
| `Position` | M5 |
| `Place` | M6 |
| `TooMany` | M7 |
| `NoVersion` | the commit a record or the manifest covers is no version |
| `Place`, `Reserved` | the second byte of a page of the free map is no file, or the two bytes behind it are not zero |
| `Offset` | U2 |
| `Padding` | U3 |

## 7. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| Section 2, H1 to H3 | `file::{FileHeader, FileKind}` | `the_bytes_of_a_header`, `a_header_round_trips_for_every_kind`, `a_sequence_that_its_kind_does_not_have_is_refused`, `a_header_that_is_cut_damaged_or_of_another_kind_is_refused`, `each_store_refuses_the_files_of_the_other_by_name` |
| H4 | `file::place_in` | `a_header_round_trips_for_every_kind` |
| Sections 3.1 to 3.4 | `journal::{WriteBackParts, PinMadeParts, write_pin_released, Record, WriteBack, PinMade, PinReleased}` | `the_bytes_of_a_small_write_back_record`, `the_bytes_of_the_records_of_a_pin`, `a_record_gives_back_what_it_was_given` |
| J1, J2 | `journal::scan`, `journal::Framed` | `a_record_counts_only_when_all_its_parts_are_there`, `a_journal_is_its_records_up_to_the_first_that_is_not_whole`, `a_file_that_is_no_journal_is_refused` |
| J3 | `list::{List, PagePlace, Adopted, Moved}` | `the_writers_refuse_lists_that_do_not_ascend`, `a_record_that_is_not_in_its_form_is_refused_by_name` |
| J4 to J6 | `Record::decode` | `a_record_that_is_not_in_its_form_is_refused_by_name` |
| Section 4 | `manifest::{Manifest, Base, ManifestPin, LiveFile, FileState, Position}` | `the_bytes_of_a_small_manifest`, `a_manifest_gives_back_what_it_was_given` |
| M1 to M9 | `Manifest::{encode, decode}`, `LiveFile::new`, `Base::directory_pages` | `a_manifest_that_is_not_one_is_refused_by_the_writer`, `a_body_that_is_not_in_its_form_is_refused_by_name`, `a_file_that_its_kind_does_not_have_is_refused`, `how_many_directory_pages_a_table_has` |
| M11, H2 | `Manifest::decode` | `a_manifest_file_that_is_torn_or_has_bytes_behind_it_is_refused`, `each_store_refuses_the_manifest_of_the_other_by_name` |
| Section 5, U1 to U3 | `free::{FreeMapPage, FreeMapBuilder, first_index, FREE_MAP_PLACES}` | `the_bytes_of_a_small_free_map_page`, `a_page_says_which_of_its_places_are_free`, `a_page_is_refused_where_it_is_not_itself`, `the_builder_refuses_a_place_that_is_not_the_pages` |
| R1 | the readers | the fuzz targets `v2_journal`, `v2_manifest` and `v2_table`; `no_bytes_make_the_reader_panic`, `no_body_makes_the_reader_panic`; `every_target_takes_the_files_and_what_is_made_of_them` |
| R2 | `FreeMapPage`, `journal::scan` over records of one part | `lignin-format/tests/v2_alloc.rs`, under a counting allocator |
| A code that is not given (`v2-format.md`, Z4) | `FileHeader::decode`, `journal::scan`, `Record::decode`, `Manifest::decode` | `lignin-format/tests/v2_later_version.rs`: `a_file_of_a_format_version_that_is_not_given_is_refused_by_name`, `a_file_of_a_kind_that_is_not_given_is_refused_by_name`, `a_record_of_the_journal_of_a_kind_that_is_not_given_is_refused_by_name`, `the_manifest_changes_only_with_the_format_version` |
| The golden files | the writers of section 6 | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_files_read_to_their_contents`, `the_page_of_the_free_map_reads_to_its_contents`, `the_checksums_of_a_file_are_the_reference_crc32c_of_its_header_and_its_frames` |
