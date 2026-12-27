# LigninDB on-disk format of the new store: value pages and long values

This document defines the pages that hold the values a spine page does not
hold, in the new store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the value page, of a Merk's own or shared (sections 2 to 4)
- the pages of a value that is longer than a page (section 5)
- how they are read and written (sections 6 and 7)

It builds on [`v2-format.md`](v2-format.md): the numbers (N1 to N6), the
page and its checksum (P1 to P5), how records lie in a page (L1 to L4) and
what a reader checks (R1 to R5). The record that names a value's page is in
[`v2-spine-page.md`](v2-spine-page.md) (2.6).

It does not say which values share a page, when a Merk is given pages of its
own, or when a page is split or joined: those are the maker's. It says what
a reader may rely on (V4, V5).

The layout is frozen (`v2-format.md`, section 7).

The code is `lignin_format::v2::value` and `lignin_format::v2::long`.
Section 8 maps each rule to its code and its tests.

## 1. Terms

- **Value.** The value of a Merk node: a serialized element. One of more
  than 128 bytes lies outside its node's record.
- **Entry.** What a value page holds of one value: the node's identity, the
  length of Merk's record of the node, its key, and the value or where the
  value's bytes are.
- **A Merk's own value pages.** Value pages that hold values of one Merk and
  of no other, in the order of the keys. They are linked in that order.
- **Shared value page.** A value page that holds values of several Merks.
- **Long value.** A value whose entry does not fit a value page. Its bytes
  lie in **long pages**, whose numbers its entry lists, or which **index
  pages** list.

## 2. Layout of a value page

```
A Merk's own                         Shared
0   kind = 26                        0   kind = 27
1   count: entries, 1 to 255         1   count: entries, 1 to 255
2   number (4 bytes)                 2   number (4 bytes)
6   next (4 bytes)                   6   directory
10  before (4 bytes)
14  directory
    zeros                                zeros
    entries                              entries
4092  checksum                       4092  checksum
```

`next` is the number of the Merk's next value page in the order of the
keys, or zero for the Merk's last page. `before` is a hint at the page
before, or zero (V5).

A directory field is two bytes: the offset of the entry in its bits 0 to 11,
the form of the entry in its bits 12 and 13, and zero in its bits 14 and 15.

| Form | The entry holds |
| --- | --- |
| 0 | the whole value |
| 1 | the numbers of the value's long pages, and its tail |
| 2 | the numbers of index pages of level 1, and its tail |
| 3 | the numbers of index pages of level 2, and its tail |

An entry:

```
0   identity (5 bytes)
5   the length of Merk's record of the node (2 bytes)
7   key length
8   key
    form 0:        the value, which is the rest of the entry
    forms 1 to 3:  the value's length (4 bytes)
                   how many page numbers follow (2 bytes)
                   the page numbers (4 bytes each)
                   the tail: the value's last bytes, the rest of the entry
```

The length of Merk's record stands in every form, in the two bytes that the
node's record stores it in (`v2-spine-page.md`, S13): the length itself, or
`FF FF` for every length of 65,535 bytes or more (V12).

## 3. Example

The shared page 22 as it lies at the place of file 1, index 22: two values
of two Merks. It is the golden file `value_page_shared`, and the two entries
of long values below are of the golden file `value_page_own`;
`the_examples_of_the_documents_are_the_golden_pages` holds both files to the
bytes written here. The offsets in front of a line are hexadecimal.

```
0000  1b 02 16 00 00 00      kind 27, 2 entries, page 22
0006  28 0f 9a 0e            entries at 3880 and 3738, both whole
000a  zeros up to 3738
```

The first entry, at 3880, 212 bytes:

```
06 00 00 00 00     identity 6
0b 01              Merk's record of the node has 267 bytes
04                 key length
7a 65 74 61        key "zeta"
05 0c 13 ...       the value, 200 bytes
```

The second, at 3738, 142 bytes, of the node 5 with the key "alpha", holds a
value of 129 bytes. Merk's record of that node, which links two children,
has 277 bytes (`15 01`). The page's checksum is `dc d2 48 b3`.

An entry of a long value, from a page of a Merk's own, at 2930: the node 9
with the key "s" and a value of 9,000 bytes, of which two long pages hold
8,170 and the entry the last 830.

```
09 00 00 00 00     identity 9
90 23              Merk's record of the node has 9,104 bytes
01                 key length
73                 key "s"
28 23 00 00        the value has 9,000 bytes
02 00              two page numbers
1e 00 00 00        page 30
1f 00 00 00        page 31
de e5 ec ...       the tail, 830 bytes
```

The entry behind it in the order of the keys, at 2292: the node 10 with the
key "t" and a value of 70,000 bytes. Merk's record of the node has more than
65,535 bytes, so the entry states `FF FF` and a reader takes the length
from the node's record.

```
0a 00 00 00 00     identity 10
ff ff              Merk's record has 65,535 bytes or more
01                 key length
74                 key "t"
70 11 01 00        the value has 70,000 bytes
11 00              17 page numbers
32 00 00 00 ...    the pages 50 to 66, then the tail of 555 bytes
```

## 4. Rules of a value page

- **V1. A value page has 1 to 255 entries.** No entry of the directory is
  free.
- **V2. An entry is found by the identity of its node.** No two entries of a
  page have one identity. The key and the length of Merk's record are in
  the entry so that a range of a Merk's values is read, and each of its rows
  charged, from its value pages alone.
- **V3. A value in a value page has more than 128 bytes.** A shorter one
  lies in its record. An entry of at most 4,076 bytes holds its value whole
  (form 0); that is a value of at most 4,068 bytes less the length of its
  key. A longer value is a long value (section 5).
- **V4. In a Merk's own pages the keys ascend,** within a page and from a
  page to its next. **`next` is always true.** Whenever a page leaves the
  pages of its Merk, an emptied one too, the page before it is written again
  with the next page it then has. A reader may rely on it: following `next`
  from a page passes every later value page of the Merk, in the order of the
  keys, and no other page.
- **V5. `before` is a hint.** It is true only if the page it names is a page
  of a Merk's own whose `next` is the page the reader came from, and a
  reader holds it to that before it uses it. No page is written again for
  its `before` alone, so three cases leave a hint that does not hold:
  - *After a split* the page above the two halves still names the page that
    was split, which is now the lower half. Its `next` is the upper half,
    not the page the reader came from. Following `next` from there leads to
    the page before, in one step for one split.
  - *After a join* the page a hint names may hold other values or be no
    value page. The test fails.
  - *Where the number was given to another page* the test fails as well.

  Where the test fails and `next` does not lead back, the reader finds the
  page before through the spine.
- **V6. A page does not name itself** as its next page or as the page
  before.
- **V7. A shared page has no order of keys and no links.** Its entries are
  found by their identities alone.
- **V12. An entry states the length of Merk's record of its node, as the
  node's record states it.** It is what a row of a range is charged. The
  two bytes are those of the record (the spine page's S13 and R9): the
  length itself, or `FF FF` for every length of 65,535 bytes or more, and a
  reader that finds `FF FF` takes the length from the node's record.

  Merk's record holds the value and 66 bytes more at the least: two bytes
  and two hashes, of a node that links no child and whose feature has no
  byte. So an entry whose length is less than its value's and 66 is no
  entry, and where the value alone has 65,469 bytes or more, only `FF FF`
  is one.

  That the length is the one its node's record states, no page can check by
  itself. It is a rule for the writer: an entry is written again whenever
  the length of its node's record changes, also where the value stays as it
  is. The walk over the pages of a store holds each entry to its record
  (`v2-maker.md`, M31).

## 5. Long values

```
A long page                          An index page
0   kind = 19                        0   kind = 20
1   length: bytes held (2 bytes)     1   level: 1 or 2
3   number (4 bytes)                 2   count: page numbers (2 bytes)
7   bytes                            4   number (4 bytes)
    zeros                            8   page numbers (4 bytes each)
4092  checksum                           zeros
                                     4092  checksum
```

A long page holds 1 to 4,085 bytes of one value. An index page holds 1 to
1,021 page numbers: of long pages at level 1, of index pages of level 1 at
level 2.

- **V8. A long value is its long pages in the order they are listed, and
  then its tail.** Every long page but the last is full. The tail is the
  rest of the value and lies in the entry; it may have no byte, and it never
  is the whole value.
- **V9. The entry lists at the lowest level whose numbers fit it.** An entry
  with a key of `k` bytes has room for (4,076 - 14 - k) / 4 page numbers,
  1,007 for a key of 32 bytes. Where the long pages of the value are no more
  than that, the entry lists them (form 1): values of up to 4.1 MB for such
  a key.
  Where the index pages that list them are no more than that, the entry
  lists those (form 2), and else index pages of level 2 (form 3). A value
  has at most 2^32 - 1 bytes.
- **V10. Every index page but the last of its level is full,** and each
  lists what follows what the one before it lists.
- **V11. A page of a long value belongs to that value alone.** It holds no
  identity: it is reached from the value's entry and from nowhere else.

A long page says how many bytes it holds, and an index page how many
numbers. That a page other than the last is full (V8, V10) is checked by the
reader of the value, which knows the value's length; a page by itself does
not know where in its value it stands.

## 6. Reading

A reader opens a value page as `v2-format.md` says (section 5), under the
page's number, and is told whether the page is a Merk's own or shared.

- **R12. An entry is found by its identity** from the directory and the
  first bytes of each entry before it. Of the entries it passes the reader
  checks where they lie, and it reads the whole of the one it answers with.
- **R13. An entry is read by its position** for a range: the entries of a
  Merk's own page in the order of the directory are in the order of the
  keys. Each gives its key, its value and the length of Merk's record of
  its node; where that is `FF FF`, the node's record gives it (V12).
- **R14. The whole check** (R4) holds a page to V1 to V3, V6, the order of
  the keys within a page of a Merk's own, the bound of V12, P5 and L1 to
  L4. What V4 and V5 say of other pages, and that a length is the one its
  node's record states (V12), no page can check by itself.

The faults by rule:

| Fault | Rule |
| --- | --- |
| `Empty`, `Reserved`, `Offset`, `Padding` | V1, the directory field, L1 to L4, P5 |
| `Duplicate` | V2 |
| `ValueLength` | V3 |
| `MerkLength` | V12: a length that is less than the value's and 66 bytes |
| `Order` | V4, within a page |
| `SelfLink`, `NoPage` | V6, N1 |
| `Cut`, `NoIdentity`, `KeyLength` | an entry that ends before its fields do; N1; a key of more than 255 bytes |
| `LongList` | V8, V9: a list that is empty, is not whole numbers, does not agree with the value's length, or is of another level than V9 says |
| `Empty`, `TooMany`, `Level` | a long page of no byte or of more than 4,085; an index page of no number or of more than 1,021, or of a level that is neither 1 nor 2 |

## 7. Writing

- **W5. A value page is written whole by a builder,** which is given the
  entries in the order they have in the page: in a page of a Merk's own,
  the order of the keys. It refuses an entry out of that order, a second
  entry of one identity, and an entry that is not in its form (V3, V9, the
  bound of V12).
- **W6. The builder says when the page is full** (`PageFull`), and is then
  as it was. It says how many bytes are left.
- **W7. A long page and an index page are each written by one call** from
  the bytes or the numbers they hold.
- **W8. The builder is given the length of Merk's record with the entry**
  and writes its two bytes. That the length is the record's (V12) is the
  caller's to hold.

  The bulk builder and the maker of one group (`v2-maker.md`) state the
  length that the node's record has at the moment they make the entry. The
  bulk builder makes it before the node's right child has come, without
  the length of that child's key. The maker does not write an entry again
  where a later change of the group, or a later group, changes the length
  of the record and leaves the value. Until they hold V12, a store they
  write is not to be kept: a row of a range would be charged a length that
  its record does not have.

## 8. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| Section 2 | `ValueEntry::{write, read}`, `ValuePage` | `the_bytes_of_a_small_page`, `a_page_gives_back_every_entry_and_finds_each_by_its_identity` |
| V1, V2, V6 | `ValuePage::{from_opened, check}`, `ValueBuilder` | `a_directory_that_lies_is_refused`, `the_builder_keeps_the_order_and_says_when_the_page_is_full` |
| V3, V9 | `value::{is_whole, list_level}`, `ValueEntry::encoded_len` | `where_a_value_is_whole_and_where_its_list_goes_to_index_pages`, `an_entry_that_is_not_in_its_form_is_refused_by_name` |
| V12, W8 | `spine::MerkLen`, the field `ValueEntry::merk_len`, `ValueEntry::{encoded_len, read}` | `the_length_of_merks_record_stands_behind_the_identity_in_every_form`, `a_length_of_65535_bytes_or_more_is_ff_ff`, `a_length_that_no_record_of_the_value_has_is_refused`, `values_of_16_kib_to_64_kib_are_long_values_with_the_length_of_their_records`; against Merk's own bytes `lignin-testkit/tests/v2_record.rs`: `nothing_is_missing_from_a_record_on_any_grove_version` |
| V4, V5 | `ValuePage::{next, before, is_before}` | `the_page_before_is_a_hint_that_is_held_to_the_next_page`, `after_a_split_the_hint_names_the_lower_half_and_the_next_pages_lead_back`, `after_a_join_the_hint_fails_and_nothing_wrong_is_read`, `where_the_number_is_used_again_the_hint_fails` |
| V8, V10 | `long::LongShape` | `the_shape_of_a_long_value` |
| Section 5 | `long::{LongPage, LongIndexPage, PageList, long_page, long_index_page}` | `a_long_page_is_refused_where_it_is_not_itself`, `an_index_page_is_refused_where_it_is_not_itself`, `a_list_of_page_numbers_is_whole_numbers` |
| R12, R13 | `ValuePage::{find, entry, entries}` | `a_page_gives_back_every_entry_and_finds_each_by_its_identity`, `an_entry_that_is_cut_or_changed_is_refused` |
| R14, R1 | `ValuePage::check` | `no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form`, `random_entries_never_panic_and_what_reads_writes_back`; the fuzz targets `v2_value` and `v2_long` |
| W5, W6 | `ValueBuilder` | `the_builder_keeps_the_order_and_says_when_the_page_is_full` |
| P3, P4 | `ValuePage::{open, from_opened}` | `a_page_is_refused_at_another_place_under_another_number_or_as_another_kind`, `an_image_that_was_opened_is_taken_again_without_its_checksum` |
| The golden files `value_page_own`, `value_page_shared`, `long_page` and `long_index_page`; the example of section 3 | `ValueBuilder`, `long_page`, `long_index_page` | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_value_pages_read_to_their_contents`, `the_pages_of_a_long_value_read_to_their_contents`, `the_examples_of_the_documents_are_the_golden_pages` |
