# LigninDB on-disk format of the new store: the table and its directory

A record of the new store names a page by its number. The table turns the
number into the place where the page's image lies. This document defines
the pages the table is kept in, for the new store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the table page and the directory page (section 2), with an example
  (section 3)
- where the place of a page number stands (section 4)
- the rules (section 5)
- reading and writing (section 6)

It builds on [`v2-format.md`](v2-format.md): the numbers (N1 to N3), the
page and its checksum (P1 to P5) and what a reader checks (R1 to R5).

It does not say when a table page is written, which view sees which table,
or where the places of the directory pages are kept: a view of the store has
its own table, and the page store hands a new one over with the pages it
changes.

The code is `lignin_format::v2::table`. Section 7 maps each rule to its code
and its tests.

## 1. Terms

- **Table.** For every page number in use, the place of the page's image.
  Four bytes a page.
- **Table page.** A page that holds the places of up to 1,021 page numbers
  that follow one another.
- **Directory page.** A page that holds the places of up to 1,021 table
  pages whose indexes follow one another.
- **Index.** A table page and a directory page have no page number: the
  table does not hold its own pages. Each is named by its index, which
  counts the pages of its kind from 0.

## 2. Layout

```
0     kind: 23 for a table page, 24 for a directory page
1     zero
2     count: how many places follow, 1 to 1,021 (2 bytes)
4     index (4 bytes)
8     places (4 bytes each)
      zeros
4092  checksum
```

A place is written as N3 of `v2-format.md` says. Four zero bytes are no
place: the page number is not in use, or the table page does not exist.

## 3. Example

The table page 0 as it lies at the place of file 2, index 1. It holds the
places of the pages 1, 3 and 7; the numbers 2, 4, 5 and 6 are not in use.
It and the directory page below are the golden files `table_page` and
`table_directory_page`, and
`the_examples_of_the_documents_are_the_golden_pages` holds both files to the
bytes written here. The offsets in front of a line are hexadecimal.

```
0000  17 00 07 00 00 00 00 00    kind 23, 7 places, index 0
0008  01 00 00 04                page 1: file 1, index 1
000c  00 00 00 00                page 2: no place
0010  03 00 00 04                page 3: file 1, index 3
0014  00 00 00 00 00 00 00 00 00 00 00 00
                                 pages 4, 5 and 6: no place
0020  07 00 00 04                page 7: file 1, index 7
0024  zeros up to 4092
0ffc  a1 46 2f d5                checksum, at 4092
```

The directory page 0, at the place of file 2, index 2, names that table
page:

```
0000  18 00 01 00 00 00 00 00    kind 24, 1 place, index 0
0008  01 00 00 08                table page 0: file 2, index 1
000c  zeros up to 4092
0ffc  88 74 81 6d                checksum, at 4092
```

## 4. Where a place stands

For the page number `n`, counted from 1:

```
table page       t = (n - 1) / 1021
position in it   (n - 1) mod 1021
directory page   t / 1021
position in it   t mod 1021
```

So the table page `t` holds, at its position `p`, the place of the page
number `1021 * t + p + 1`, and the directory page `d` holds at its position
`p` the place of the table page `1021 * d + p`.

A store of 2^28 pages, which is 1 TiB, has 262,915 table pages, of 1 GiB
together, and 258 directory pages. The largest page number, 2^32 - 1, stands
in the table page 4,206,628.

## 5. Rules

- **T1. A table page and a directory page have 1 to 1,021 places,** and the
  last is a place. A page does not end with fields of no place, and a page
  that would hold no place is not written.
- **T2. A field is a place or four zero bytes.** A field that names a file
  without an index, or an index without a file, is refused.
- **T3. The byte behind the kind is zero.**
- **T4. A table page and a directory page are asked for by their index** and
  refused under another (P4).
- **T5. A table page is never changed where it lies.** A view of the store
  keeps the table pages it was given. A hand-over writes new table pages for
  the places it changes, and new directory pages for those.
- **T6. The pages of the table are in no table.** The place of a table page
  stands in a directory page, and the places of the directory pages stand
  where the store keeps what it starts from.

## 6. Reading and writing

A reader opens a page of the table as `v2-format.md` says (section 5), under
the page's index, and asks for the place at a position. A position behind
the page's count has no place, as a field of zero bytes has none.

The whole check (R4) holds a page to T1 to T3 and to P5.

Each page is written by one call from its index, its places and the place it
will lie at.

| Fault | Rule |
| --- | --- |
| `Empty`, `TooMany`, `FreeLastSlot` | T1 |
| `Place` | T2 |
| `Reserved` | T3 |
| `Padding` | P5 |

## 7. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| Section 2 | `table_page`, `table_directory_page`, `TablePage`, `TableDirectoryPage` | `the_bytes_of_a_small_table_page`, `a_table_page_gives_back_the_places_it_was_given` |
| Section 4 | `TablePosition::{of, number}` | `a_page_number_has_one_position_in_the_table` |
| T1 to T3 | `TablePage::{from_opened, place, check}` | `the_builder_refuses_what_is_no_table_page`, `no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form` |
| T4, P3 | `TablePage::open`, `TableDirectoryPage::open` | `a_table_page_is_refused_where_it_is_not_itself`, `an_image_that_was_opened_is_taken_again_without_its_checksum` |
| R1 | the readers | the fuzz target `v2_table` |
| The golden files `table_page` and `table_directory_page`, which are the example of section 3 | `table_page`, `table_directory_page` | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_pages_of_the_table_read_to_their_contents`, `the_examples_of_the_documents_are_the_golden_pages` |
