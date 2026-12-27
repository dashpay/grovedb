# LigninDB on-disk format of the new store: spine pages

This document defines the page that holds the nodes of Merk trees in the new
store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the bytes of a page and of a record (section 2), with an example (section 3)
- the rules they follow (section 4)
- how a page is read, and what is made from a record that the record does
  not hold (section 5)
- how a page is written (section 6)
- the sizes (section 7)

It builds on [`v2-format.md`](v2-format.md): the numbers (N1 to N6), the
page and its checksum (P1 to P5), how records lie in a page (L1 to L4) and
what a reader checks (R1 to R5). A value of more than 128 bytes lies in a
value page, which [`v2-value-page.md`](v2-value-page.md) defines.

It does not say which page a node's record goes into, when a page is written
again, or how a reader finds a page: those belong to the maker and to the
page store. The page does not interpret Merk's feature types, aggregates,
tree types or elements. It keeps them as the bytes their writer gives it.

The layout is frozen (`v2-format.md`, section 7). `INLINE_VALUE_MAX`,
`KIND_LEN`, `MERK_LEN` and `MAX_HOSTED` name its sizes in the code: 128, 2,
2 and 4.

The code is `lignin_format::v2::spine`. Section 8 maps each rule to its code
and its tests.

## 1. Terms

- **Node.** A node of a Merk tree: a key, a value, a feature, the hashes and
  the links to its children.
- **Record.** What a spine page holds of one node.
- **Slot.** A position in a page's directory, 0 to 254. A record is named by
  its page's number and its slot: its **place**.
- **Link.** What a record holds of one child: the child's place and what
  Merk's own link holds of it, but for the child's key.
- **Host.** A node whose element is a tree. It **hosts** the Merk of that
  tree, or several for an indexed tree.
- **Merk's record.** The bytes Merk itself writes for a node. Their length
  is what reading the node is charged.

## 2. Layout

### 2.1 Page

```
0     kind = 16
1     slots: how many slots the directory has, 1 to 255
2     number: the page's number (4 bytes)
6     directory: one field of 2 bytes a slot
      zeros
      records
4092  checksum
```

A directory field is the offset of the slot's record, or zero for a slot
that holds none.

### 2.2 Record

```
0   flags
1   key length
2   identity (5 bytes)
7   the length of Merk's record of the node (2 bytes)
9   key
    forms             1 byte, only in a record whose heights are written out
    left link         where the node has a left child
    right link        where the node has a right child
    feature length    1 byte } only where the feature and the aggregates
    feature                  } are written out
    value hash        32 bytes, unless the flags say that it is not kept
    hosting           only where the flags say so
    value
```

The flags:

| Bits | Meaning |
| --- | --- |
| 0 and 1 | the form of the left link: 0 none, 1 a record of this page, 2 a record of another page |
| 2 and 3 | the form of the right link, as bits 0 and 1 |
| 4 | the value lies outside the record |
| 5 | the value hash is not kept |
| 6 | the feature and the aggregates are written out |
| 7 | a hosting follows the value hash |

The bits 0 to 3 are `0011` in a record whose heights are written out, and in
no other. Such a record holds its two forms in the byte behind the key: the
left form in its bits 0 and 1, the right form in its bits 2 and 3, the other
bits zero.

### 2.3 Link

```
place     1 byte, the slot, for a record of this page;
          5 bytes, the page number and the slot, for a record of another page
heights   1 byte; 2 bytes in a record whose heights are written out
child key length   1 byte
child hash         32 bytes
aggregate length   1 byte } only where the feature and the aggregates
aggregate                 } are written out
```

The heights of a link are the two that Merk's link holds: those of the
child's own left and right subtrees. One byte holds the larger of the two in
its bits 2 to 7 and says in its bits 0 and 1 how the other stands to it: 0
they are equal, 1 the left is larger by one, 2 the right is larger by one.
Written out they are two bytes, the left height and the right height.

### 2.4 Feature and aggregates

A node's feature and the aggregate of each of its links are Merk's own
bytes, of 1 to 255 bytes each. Where the feature and every aggregate are the
one byte `00`, as they are in a tree that counts and sums nothing, none of
them is written (bit 6 clear). Otherwise each is written behind a byte with
its length.

### 2.5 Hosting

```
0   bits 0 to 2: how many Merks the node hosts, 1 to 4
    bits 3 to 6: the flags of the first Merk
    bit 7: something hangs under the node though its element is no tree
then, for each Merk:
    flags              1 byte, for every Merk but the first
    tree type          1 byte, as its writer gives it
    generation         5 bytes
    root               the place of the Merk's root, where it has one: 1 byte
                       for a record of this page, 5 bytes for another page
```

The flags of a Merk, in the bits 3 to 6 of the first byte for the first
Merk and in the bits 0 to 3 of a byte of its own for every other:

| Bit | Meaning |
| --- | --- |
| 0 | the Merk has a root |
| 1 | the root lies in another page |
| 2 | the Merk holds a record that no node links |
| 3 | every value of the Merk lies in value pages of the Merk's own |

**Bit 3 speaks of every value of the Merk.** It is set only where every
node of the Merk has its value in a value page of the Merk's own. One value
that lies in its record clears it: where the bit is set, a reader takes a
range of the Merk from its value pages alone. And a writer leaves it clear
for a Merk without a root. Both are rules for the writer. The page keeps
the bit as its builder is given it, and a reader of the page takes it as it
stands, also for a Merk without a root.

A hosting with bit 7 set is that one byte, `80`, and counts no Merk: a
subtree was entered under an element that is no tree, and is found without
this node's help. A node without that byte and without a tree for its
element has nothing below it.

### 2.6 Value

A value of at most 128 bytes is the rest of the record. A longer one lies in
a value page, and the rest of the record is:

```
page     the number of the value page (4 bytes)
length   the value's length (N6)
kind     2 bytes
```

The value is found in that page by the node's identity. The kind is its
writer's: for an element it is the value's first two bytes, which say what
kind of element the value is without the value page being read.

## 3. Example

The page 7 as it lies at the place of file 1, index 7. It holds five records
in six slots; slot 2 is free. It is the golden file `spine_page`, and
`the_examples_of_the_documents_are_the_golden_pages` holds that file to the
bytes written here. The offsets in front of a line are hexadecimal.

```
0000  10 06 07 00 00 00                  kind 16, 6 slots, page 7
0006  80 0f 6f 0f 00 00 07 0f d4 0e 5a 0e
                                         records at 3968, 3951, none, 3847, 3796, 3674
0012  zeros up to 3674
```

Slot 0, at 3968, 124 bytes: a node with a child in this page and one in
another, nothing written out, its value hash and its value.

```
09                 flags: left link here, right link in another page
01                 key length
01 00 00 00 00     identity 1
98 00              Merk's record of the node has 152 bytes
6d                 key "m"
01                 left: slot 1
00                   heights 0 and 0
01                   the child's key has 1 byte
a1 (32 times)        the child's hash
09 00 00 00 03     right: page 9, slot 3
09                   heights 2 and 1
04                   the child's key has 4 bytes
b2 (32 times)        the child's hash
c3 (32 times)      value hash
00 05 76 61 6c 75 65 00   value, 8 bytes
```

Merk's record of this node has 2 + (35 + 1 + 1) + (35 + 4 + 1) + 1 + 64 + 8
= 152 bytes (R9), which is what the record stores.

Slot 1, at 3951, 17 bytes: a leaf whose value hash is not kept.

```
20                 flags: the value hash is not kept
01                 key length
02 00 00 00 00     identity 2
4a 00              Merk's record has 74 bytes
66                 key "f"
00 04 6c 65 61 66 00   value, 7 bytes
```

Slot 3, at 3847, 104 bytes: a host, with its feature and the aggregate of
its link written out.

```
c2                 flags: left link in another page, written out, a hosting
04                 key length
03 00 00 00 00     identity 3
71 00              Merk's record has 113 bytes
74 72 65 65        key "tree"
09 00 00 00 00     left: page 9, slot 0
04                   heights 1 and 1
02                   the child's key has 2 bytes
a1 (32 times)        the child's hash
02 01 2a             aggregate, 2 bytes
02 01 54           feature, 2 bytes
c3 (32 times)      value hash
49                 hosting: 1 Merk; it has a root, in this page; every
                   value of it lies in value pages of its own
01                   tree type
06 00 00 00 00       generation 6
04                   root: slot 4
04 01 01 72 54 00  value, 6 bytes
```

Slot 4, at 3796, 51 bytes: the root of that Merk, with its value in a value
page and something below it that no element names.

```
90                 flags: the value lies outside, a hosting
01                 key length
04 00 00 00 00     identity 4
6f 01              Merk's record has 367 bytes
72                 key "r"
c3 (32 times)      value hash
80                 hosting: something hangs under the node
14 00 00 00        the value lies in page 20
ac 02              and has 300 bytes
04 0b              its kind: the value's first two bytes
```

Slot 5, at 3674, 122 bytes: a record whose heights are written out.

```
03                 flags: the heights are written out
04                 key length
05 00 00 00 00     identity 5
8f 00              Merk's record has 143 bytes
64 65 65 70        key "deep"
09                 forms: left link here, right link in another page
01                 left: slot 1
05 03                heights 5 and 3
01                   the child's key has 1 byte
a1 (32 times)        the child's hash
09 00 00 00 04     right: page 9, slot 4
00 00                heights 0 and 0
03                   the child's key has 3 bytes
b2 (32 times)        the child's hash
c3 (32 times)      value hash
                   a value of no byte
```

The checksum of the page at its place is `09 f6 7d 66`.

## 4. Rules

### 4.1 The page

- **S1. A page has 1 to 255 slots, and its last slot holds a record.** A
  directory does not end with free slots.
- **S2. A slot keeps its record's place.** A record that leaves its slot
  leaves it free, and the records in the slots above it keep theirs. A free
  slot costs its two bytes of the directory.
- **S3. The records lie in the order of their slots** (L2): the record of
  the lowest slot that holds one ends at byte 4,092, and each later record
  ends where the one before it begins. Free slots take no room between them.
- **S4. A link or a root that stays in the page names a slot that holds
  another record.** No record names its own slot. A search that follows the
  links of a page from record to record passes each record once at most.
  On a page that breaks this, a search by key (`SpinePage::find`) whose
  way follows such a link ends with `Cycle`: at once at a link that names
  its own record, and otherwise when it has passed one record more than
  the page has slots.

### 4.2 The record

- **S5. A key has at most 255 bytes,** and so has the key of a child.
- **S6. A link to a record of the page it stands in has the form "this
  page".** The form "another page" names another page. The same holds for
  the root of a hosted Merk.
- **S7. Heights are one byte wherever one byte can say them:** where the two
  differ by one at most and the larger is at most 63. A record is written
  out, with both of its links, only where one of its links has a pair that
  one byte cannot say. Merk keeps the heights of a balanced tree within one
  of each other, so that a tree of fewer than 2^44 nodes has no such record.
- **S8. The feature and the aggregates are written out only where one of
  them is not the byte `00`.**
- **S9. A value of at most 128 bytes lies in the record, a longer one
  outside it.** The length of a value outside is above 128 and has its one
  form (N6).
- **S10. The value hash is left out only of a record that holds its value.**
  It is left out for an element whose value hash Merk makes from the value
  alone; a reader makes it from the value (R8). Which elements those are is
  the writer's to know, by the kind of the element. The format compares
  nothing, and the flag lets any record keep its hash. Whoever takes nodes
  over from another store compares the value hash of each with the hash of
  its value and keeps the hash where the two differ. A writer of the store's
  own commits may rely on the kind of the element, with an assertion where
  assertions are compiled in.
- **S11. A hosting is never the zero byte.** It counts 1 to 4 Merks, or it
  is the byte `80` and counts none. A Merk without a root has no flag for
  where the root lies.
- **S12. Nothing follows the value.** A record whose value lies outside ends
  with the two bytes of the kind.
- **S13. The length of Merk's record that a record stores is the one its own
  lengths give** (R9). The builder alone fills the field, from the finished
  record. A length of 65,535 bytes or more is not stored: the field then
  holds 65,535.

## 5. Reading

A reader opens a page as `v2-format.md` says (section 5), under the page's
number.

- **R6. A record is found by its slot** from the directory alone: where it
  begins is its field, and where it ends is the field of the nearest slot
  below it that holds a record, or byte 4,092.
- **R7. A field is found from the flags and the lengths that stand before
  it,** and reading it reads no other field (R3). The key and the place of
  either child are found from the record's first two bytes; in a record
  whose aggregates are written out, the right child's place also needs the
  length of the left aggregate.
- **R8. What a record does not hold is made from what it holds.**

  | Of Merk's node | Comes from |
  | --- | --- |
  | the keys of the children | the children's own records |
  | the kv hash | the key and the value hash |
  | a value hash that is not kept | the value |
  | a value outside the record | the value page the record names, by the node's identity |

  With these, Merk's own record of a node is made again byte for byte. A
  test holds that for every kind of element on every `GroveVersion`
  (section 8).
- **R9. The length of Merk's record is read from the record,** with no
  value page read and no other field of the record: the two bytes behind
  the identity. It is what a fetch of the node is charged. The builder makes
  it from the record's own lengths:

  ```
  2 + for each link (35 + the child's key length + the aggregate's length)
    + the feature's length + 64 + the value's length
  ```

  where an aggregate and a feature that are not written out have one byte.
  A reader makes it the same way where the field holds 65,535 (S13), and
  reading the whole record holds the stored length to it. The entry of a
  value that lies in a value page states the same two bytes
  (`v2-value-page.md`, V12).
- **R10. A search goes from a record towards a key by the links that stay
  in the page.** It reads of each record it passes the key and the place of
  the child on the key's side, and ends at the record with the key, at a
  record with no child on that side, or at the place of a child in another
  page. It can show each record it passes to its caller, which a read that
  is charged for every node uses for R9.
- **R11. The whole check** (R4) holds a page to S1 to S13, P5 and L1 to L4.
  A page that passes it comes out of a builder that is given its nodes as
  the same bytes.
- **R12. The places that a record names are read in one pass:** of its two
  children, and behind them of the root of each Merk that its node hosts
  (`SpineRecord::places`). Of the record's other fields only the lengths
  are read that say where these lie. A link in the form for another page
  that names the record's own page is refused (`OwnPage`), and so is a
  record that names its own slot (`NoRecord`).

The faults by rule:

| Fault | Rule |
| --- | --- |
| `Empty`, `TooMany`, `FreeLastSlot` | S1 |
| `Offset`, `Padding` | S3, L1 to L4, P5 |
| `NoRecord`, `Cycle` | S4 |
| `Cut`, `Trailing` | a record that ends before its fields do, or has bytes behind them (S12) |
| `KeyLength` | S5 |
| `LinkForm`, `OwnPage`, `NoPage`, `NoSlot` | 2.2, S6, N1 |
| `Heights` | S7 |
| `Features` | S8 |
| `ValueLength`, `Varint` | S9, N6 |
| `ValueHash` | S10 |
| `Hosting`, `HostedFlags`, `NoGeneration` | 2.5, S11 |
| `NoIdentity` | N1 |
| `MerkLength` | S13 |
| `Order` | a builder was given a slot that is not above the last (W1) |

## 6. Writing

A page is written whole by a builder.

- **W1. Records are given in the order of their slots,** each with the slot
  it is to have. A slot that is passed over is free.
- **W2. The builder says when the page is full.** A record that does not fit
  is refused with `PageFull`, and the builder is as it was before. The
  builder says how many bytes a record may have that is given a slot next.
- **W3. A record of any node fits an empty page.** The longest record has
  1,321 bytes: a key of 255 bytes, two links to other pages with their
  heights written out and aggregates of 255 bytes, a feature of 255 bytes,
  the value hash, four hosted Merks with their roots in other pages, and a
  value of 128 bytes.
- **W4. A page is finished for the place it will lie at** (P3). A page with
  no record is refused, and so is one in which a link or a root names a slot
  of the page that was given no record (S4).
- **W5. The records of another image of the same page are taken by their
  bytes.** A record names a record of its own page by the slot alone (2.3),
  so its bytes are the same record in every image of the page in which the
  records that it names keep their slots. A builder takes the records that
  such an image holds between two slots, into the same slots, in one piece
  (`SpineBuilder::push_records`). Whoever gives them says that each slot of
  the page that one of them names holds a record in this image too. The
  builder reads nothing of a record that it takes so, and W4 is not held to
  the slots that such a record names; a build that checks reads those slots
  and holds W4 to them.
- **W6. A record is taken by its bytes with other places and other hashes**
  (`SpineBuilder::push_patched`): the places of the records that it names,
  the hashes of its links and the hash of its value. What is written is
  what the builder writes for the node that the record reads as, with those
  in their stead: a place in the page takes one byte and one in another
  page five. A record whose lengths lead past its end, that names no page
  or no slot, that names its own page in the form for another, or whose
  hosting has no form is refused. Its other bytes go as they are and are
  not held to their form.

## 7. Sizes

| Part | Bytes |
| --- | --- |
| Page header | 6 |
| Slot | 2 |
| Record without its key, links, value hash, hosting and value | 9 |
| Link to a record of the same page | 35, and the aggregate with its length where written out |
| Link to a record of another page | 39, and the same |
| Value hash, where kept | 32 |
| Hosting of one Merk with its root in the page | 8 |
| Hosting of one Merk with its root in another page | 12 |
| Value outside the record | 8 for a value of under 16 KiB |

A leaf of a tree that counts nothing, with a key of 32 bytes and a value of
60 bytes that keeps its value hash, takes 2 + 9 + 32 + 32 + 60 = 135 bytes; a
node with two children in the same page takes 70 bytes more. Merk's own
records of the two have 127 and 263 bytes, since they name the keys of the
children.

## 8. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| 2.1 to 2.6 | `Node::write`, `SpineRecord` | `the_bytes_of_a_small_page`, `a_record_is_as_long_as_its_fields_say` |
| S1 to S4 | `SpinePage::check`, `SpineBuilder::{push, finish}` | `a_directory_that_lies_is_refused`, `links_inside_a_page_that_name_no_record_are_found_by_the_whole_check`, `a_search_ends_in_a_page_whose_links_go_round`, `a_page_holds_255_records_and_no_more` |
| S5 to S13 | `Node::encoded_len`, `SpineRecord::{node, check}` | `each_field_that_is_not_in_its_form_is_refused_by_name`, `a_hosting_byte_that_is_not_in_its_form_is_refused_by_name`, `every_flag_of_a_hosted_merk_comes_back`, `the_builder_refuses_what_is_no_record` |
| S7 | `Heights::{short, of_short}` | `heights_that_differ_by_at_most_one_are_one_byte`, `heights_that_one_byte_cannot_say_are_written_out_for_the_whole_record` |
| R6, R7 | `SpinePage::record`, the accessors of `SpineRecord` | `a_record_gives_each_field_where_it_lies`, `a_record_that_is_cut_anywhere_is_refused` |
| R8 | the readers of the pages | `nothing_is_missing_from_a_record_on_any_grove_version` in `lignin-testkit/tests/v2_record.rs` |
| R9, S13 | `SpineRecord::{merk_record_len, merk_record_len_by_arithmetic, lengths}` | the same, `the_length_of_merks_record_holds_at_each_border_of_a_varint` and `the_length_of_merks_record_is_stored_by_the_builder_and_held_by_the_reader` |
| R10 | `SpinePage::{find, find_with}` | `a_key_is_found_by_the_links_that_stay_in_the_page`, `a_search_agrees_with_the_keys_in_order` |
| R11, R1 | `SpinePage::check` | `no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form`, `random_bytes_are_no_page_and_random_records_never_panic`; the fuzz target `v2_spine` |
| R12 | `SpineRecord::places` | `a_record_goes_into_an_image_by_its_bytes_with_other_places_and_hashes`, `a_wrong_record_under_a_right_checksum_is_refused_or_goes_byte_for_byte`; the fuzz target `v2_spine` |
| W5, W6 | `SpineBuilder::{push_records, push_patched}`, `Patch`, `SpineRecord::bytes` | `the_records_of_a_page_go_into_another_image_of_it_in_runs_by_their_bytes`, `a_record_goes_into_an_image_by_its_bytes_with_other_places_and_hashes`, `a_wrong_record_under_a_right_checksum_is_refused_or_goes_byte_for_byte`; the fuzz target `v2_spine`: a page that passes the whole check comes out of a builder that is given its records by their bytes, in one run or each with the places it names, as the same bytes |
| W1 to W4 | `SpineBuilder` | `a_page_gives_back_every_node_it_was_given`, `what_was_read_writes_back_to_the_same_bytes`, `a_full_page_says_so_and_stays_as_it_was`, `a_record_always_fits_an_empty_page` |
| P3, P4 | `SpinePage::{open, from_opened}` | `a_page_is_refused_at_another_place_under_another_number_or_as_another_kind`, `an_image_that_was_opened_is_taken_again_without_its_checksum` |
| The golden file `spine_page`, which is the example of section 3 | `SpineBuilder` | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_spine_page_reads_to_its_contents`, `the_examples_of_the_documents_are_the_golden_pages` |
