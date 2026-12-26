# LigninDB on-disk format of the new store: the flat tree and its rows

The new store keeps everything that is no node of a Merk tree in one B+tree
of pages of 4 KiB, the flat tree: the flat records of the four columns, and
the rows the store keeps of its own. This document defines, for the new
store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the leaf and the branch of the flat tree (section 2), with an example
  (section 3)
- the value of a leaf's entry, whole or long (section 4)
- the rules of the pages (section 5) and how they are read and written
  (section 6)
- the key of a row and what its first byte says (section 7)
- the rows of the store's own: the entries of namespaces, the marks of flat
  drops, the fringe and the drop records (section 8)

It builds on [`v2-format.md`](v2-format.md): the numbers (N1 to N6), the
page and its checksum (P1 to P5) and what a reader checks (R1 to R5). The
pages of a long value are those of [`v2-value-page.md`](v2-value-page.md).

It does not say when a page is split or joined, which rows a commit writes,
or how the fringe is kept: those are the store's. It says what the bytes
are.

The flat pages of today's store are in [`flat-page.md`](flat-page.md) and do
not change.

The code is `lignin_format::v2::flat` and `lignin_format::v2::rows`. Section
9 maps each rule to its code and its tests.

## 1. Terms

- **Flat tree.** One B+tree for the whole store. Its root's page number
  stands where the store keeps what it starts from.
- **Leaf.** A page that holds keys in ascending order, each with its value.
- **Branch.** A page that holds separators in ascending order between the
  numbers of its children. A branch with *n* separators has *n* + 1
  children. Its **level** is how far it is above the leaves, from 1.
- **Prefix.** Bytes that every key of a page begins with. The page holds
  them once. An entry holds the rest of its key, the **suffix**.
- **Row.** A key of the flat tree with its value.
- **Column.** The first byte of a key. It says what the row is.
- **Line.** The records of one of the four columns of records, in the order
  of their keys: by prefix, then generation, then the record's own key.

## 2. Layout

```
leaf                                    branch
 0  kind: 21                             0  kind: 22
 1  zero                                 1  level: 1 to 255
 2  count of entries (2)                 2  count of separators (2)
 4  the page's number (4)                4  the page's number (4)
 8  length of the prefix (2)             8  length of the prefix (2)
10  the prefix                          10  the first child's number (4)
    the directory, 2 bytes an entry     14  the prefix
    zeros                                   the directory, zeros
    the entries, the last one first         the entries, the last first
4092  checksum                          4092  checksum
```

The directory and the entries lie as `v2-format.md` has them (L1 to L4):
the first entry ends where the checksum begins, and each other one ends
where the entry before it in the directory begins.

A field of the directory:

```
bits 0 to 11   where the entry begins, from the start of the page
bits 12, 13    in a leaf, the form of the entry's value; zero in a branch
bits 14, 15    zero
```

An entry:

```
entry of a leaf     length of the suffix (2), the suffix, the value
entry of a branch   the suffix of the separator, the child's number (4)
```

A leaf with a prefix of *p* bytes has 4,082 - *p* bytes for its directory
and its entries, and a branch 4,078 - *p*.

## 3. Example

Page 9, a leaf with the prefix `user/`, read from place 9 of file 1. It
holds `user/alice` with the value `A1`, `user/bob` with a value of 70,000
bytes of which 30 lie in the entry, and `user/carol` with a value of no
bytes.

```
   0  15                kind: leaf
   1  00                zero
   2  03 00             three entries
   4  09 00 00 00       page 9
   8  05 00             a prefix of five bytes
  10  75 73 65 72 2F    "user/"
  15  F3 0F             alice begins at 4083; its value is whole
  17  82 1F             bob begins at 3970; its value is long, form 1
  19  7B 0F             carol begins at 3963
  21  zeros
3963  05 00 "carol"                          and no value
3970  03 00 "bob"  70 11 01 00  12 00        70,000 bytes, 18 page numbers,
      64 00 00 00 ... 75 00 00 00            the pages 100 to 117,
      7A ... (30 bytes)                      and the tail
4083  05 00 "alice" 41 31                    "A1"
4092  checksum
```

Page 3, a branch one level above the leaves with the same prefix. Keys below
`user/b` are under page 7, keys from `user/b` and below `user/carol` under
page 9, and the others under page 12.

```
   0  16                kind: branch
   1  01                level 1
   2  02 00             two separators
   4  03 00 00 00       page 3
   8  05 00             a prefix of five bytes
  10  07 00 00 00       the first child: page 7
  14  75 73 65 72 2F    "user/"
  19  F7 0F             "b" begins at 4087
  21  EE 0F             "carol" begins at 4078
  23  zeros
4078  "carol"  0C 00 00 00                   page 12
4087  "b"      09 00 00 00                   page 9
4092  checksum
```

## 4. The value of a leaf's entry

A value lies whole in its entry where the entry, counted with its whole
key, is at most 4,080 bytes: two bytes of the suffix's length, the key, the
value. That is the entry which alone fills a leaf with no prefix. Whether a
value is whole is decided by the whole key and not by the suffix, so it
does not change when a page takes another prefix.

A longer value is a **long value**. Its bytes lie in long pages of 4,085
bytes each, all full but the last, and the bytes that are left over, the
**tail**, lie in the entry:

```
the value's length (4)
the count of the list (2)
the list: page numbers (4 each)
the tail
```

The form in the directory is the level of the list plus one. A list of
level 0 names the long pages themselves. Where their numbers do not fit the
entry, the list is of level 1 and names index pages, each of which names up
to 1,021 long pages; where those do not fit, it is of level 2 and names
index pages of index pages. The long pages and the index pages are those of
`v2-value-page.md`, and the shape of a long value (how many pages, how many
index pages of each level) is its rule there.

## 5. Rules of the pages

- **F1. A page has at least one entry.** A page that would hold none is not
  written.
- **F2. The byte behind the kind is zero in a leaf and the level in a
  branch,** which is 1 to 255.
- **F3. A page names itself** in the four bytes at offset 4, and is refused
  under another number (P4).
- **F4. The keys of a page ascend, and none is there twice.** With one
  prefix that is the order of the suffixes.
- **F5. A key is at most 2,033 bytes,** counted with its prefix. Two such
  keys, as separators with their children, fit one branch, so a branch can
  always be split.
- **F6. A value has one form.** A value that 4.'s first paragraph makes
  whole is written whole, and a longer one long, with the list of the lowest
  level whose numbers fit the entry and a tail that leaves at least one byte
  for a long page. The list holds as many numbers as the value's shape has
  pages of that level, and none of them is zero.
- **F7. The first child of a branch and the child of every separator is a
  page number, and no branch names itself.**
- **F8. Every key under the first child of a branch is below the first
  separator. Every key under the child of a separator is that separator or
  above it, and below the next.** A page cannot check that: it is the
  tree's rule, and the store that walks the tree holds it.
- **F9. The two high bits of a directory field are zero, and in a branch the
  two bits of the form.**
- **F10. A prefix is free.** The format does not ask that it be the longest
  the keys share, and a page with a shorter one, or none, is valid. What it
  asks is that every key a builder is given begins with it.

## 6. Reading and writing

A reader opens a flat page as `v2-format.md` says (section 5), under the
page's number. Opening checks F1 to F3, that the prefix is no longer than
F5 allows, and that the directory lies in the page. A branch also has its
first child checked (F7).

- **A key is found by binary search** over the suffixes, after the key's
  first bytes were compared with the prefix once. A key that the prefix
  begins with, or that is below it, is below every key of the page; a key
  above the prefix is above every one.
- **A branch answers the child a key lies under** by the same search: the
  child of the last separator that is not above the key, or the first
  child.
- **An entry is checked when it is read** (R3): where it begins and ends,
  the bits of its directory field, the length of its key, the form of its
  value, the number of its child.
- **The whole check** (R4) reads every entry and holds the page to F4 to F9
  and to P5.

A builder is given the page's number and its prefix, then the entries in
ascending order, each as a whole key or as a suffix. It refuses a key that
does not begin with the prefix, one that is not above the last, a value
that is not in its one form, and an entry that the page has no room for.
After a refusal it is as it was.

Two helpers serve whoever splits a page: the length of what two keys share
at their front, and the shortest separator between two keys, which is above
the left key and not above the right one.

| Fault | Rule |
| --- | --- |
| `Empty` | F1 |
| `Level` | F2 |
| `NoPage` | the page's number is zero; F7 |
| `Order` | F4 |
| `KeyLength` | F5 |
| `ValueLength`, `LongList` | F6 |
| `SelfLink` | F7 |
| `Reserved` | F9 |
| `Prefix` | F10: a builder was given a key that does not begin with the prefix |
| `Offset`, `Cut` | a directory field names a place outside the entries, or an entry is shorter than its fixed fields |
| `Padding` | P5 |

A fault of an entry comes as `Entry { at, fault }` with the entry's position
in the directory.

## 7. The key of a row

The first byte of a key is its **column**.

| Code | Column | The key behind the code | The value |
| --- | --- | --- | --- |
| 1 | data | prefix (32), generation (5), the record's own key | the record's value |
| 2 | aux | the same | the same |
| 3 | roots | the same | the same |
| 4 | meta | the same | the same |
| 16 | namespaces | prefix (32), generation (5) | a namespace's entry (8.1) |
| 17 | marks | line (1), prefix (32) | no bytes (8.2) |
| 18 | fringe | line (1), end (1) | the bound: a prefix (32) (8.3) |
| 18 | fringe | line (1), end (1), prefix (32) | the generations above the prefix (5 each) (8.3) |
| 19 | drops | prefix (32), generation (5) | what was dropped (8.4) |

- **K1. A column is one of these eight codes.** A key with another first
  byte, and a key of no bytes, is no row's.
- **K2. A prefix is the 32 bytes that name a namespace's storage,** whole.
- **K3. A generation in a key has its highest byte first,** so that the
  keys of one prefix are in the order of their generations. Everywhere else
  a generation is little-endian (N1). A key with five zero bytes in its
  place is refused.
- **K4. The four columns of records keep the order of today's flat
  records:** column, prefix, then the record's own key, with the generation
  between. A record's own key may be of no bytes.
- **K5. A line is named by the code of its column of records, 1 to 4,** and
  an end by 0 for the low end of the line and 1 for the high end.
- **K6. A key has no byte behind its last field.** The key of a namespace's
  entry and of a drop record is 38 bytes, of a mark 34, of a bound 3, and of
  a prefix of the fringe 35.

## 8. The rows of the store's own

### 8.1 The entry of a namespace

A namespace has an entry where no element hosts its Merk (the base Merk, a
standalone one, one that is being restored, one entered under an element
that is no tree), and where it holds flat records. A Merk that an element
hosts and that holds no flat record has none: its host's record says all
there is to say of it.

```
0  the tree type, as the one byte its writer gives it
1  flags
2  the columns that hold records of the namespace: bit 0 data, bit 1 aux,
   bit 2 roots, bit 3 meta
3  the place of the Merk's root (5), where the flags say it has one
```

| Bit | Flag |
| --- | --- |
| 0 | no element hosts the Merk: what a host would say of it is here |
| 1 | the Merk has a root |
| 2 | the Merk holds a record that no node links |
| 3 | every value of the Merk lies in value pages of the Merk's own: the flag that a host's record has for its Merk (`v2-spine-page.md`, 2.5), which says what a writer keeps |

- **E1. The bits 1 and 3 are zero where bit 0 is.** Whether a Merk that an
  element hosts has a root, and where its values lie, is said by the host's
  record and nowhere else.
- **E2. An entry of a Merk that an element hosts names at least one
  column.** An entry that says nothing is not written.
- **E3. The root's place is there exactly where bit 1 is set,** and names a
  page and a slot.
- **E4. The bits 4 to 7 of the flags and of the columns are zero.**
- **E9. An entry whose bit 2 is set names the data column.** A record that
  no node links is a flat record of that column, so an entry that says its
  Merk holds one and does not name the column contradicts itself. That holds
  for a Merk that an element hosts, for one that none hosts, and for a drop
  record.

**Bit 2 is in two places for a Merk that an element hosts.** The host's
record has a flag for each Merk it hosts that says whether the Merk holds a
record that no node links, also while the Merk has no node. That flag is the
truth. Where such a Merk has an entry here, bit 2 of the entry says the
same, and the Merk has an entry wherever the host's flag is set, since its
unlinked records are records of the data column (E9). A reader that comes to
the Merk by its host asks the host's record. A reader that has nothing but
the prefix asks the entry. The format compares nothing, since it reads one
page at a time; the deep check of the store holds the two flags equal. For a
Merk that no element hosts the entry's flag is the only one.

**A set bit may be stale, a clear one may not.** That is the writer's rule
for bit 2 and for each bit of the columns. A bit may stay set after the last
record it speaks of is gone: a reader then looks and finds nothing. A bit
that is clear while such a record is there is damage. Bit 2 is stale no
longer than the data column's bit: whoever clears that bit clears bit 2 in
the same commit, in the host's record too, which is what keeps E9.

### 8.2 The mark of a flat drop

A flat drop leaves a mark on a line at the prefix it dropped, which a
cursor counts as one record of the line under that prefix until the drain
has removed it. The row is its key alone.

- **E5. A mark has a value of no bytes.**

The marks of a line are all in this column, in the order of their prefixes
from either end, since their key is the line and the prefix. A mark names
no generation: it is not removed with a tree above its prefix, and stays
until the drain removes it.

### 8.3 The fringe

For each line and each end the store keeps the outermost prefixes that have
a record. Two kinds of row hold them.

**A mark is no record here.** A prefix that has nothing but the mark of a
flat drop has no row in the fringe. A reader of a line's end reads the
marks of the line (8.2) beside the fringe and merges the two, so a prefix
that has both a record and a mark counts once for each, which one row of
the fringe could not say.

**The bound** of a line's end: the row whose key ends behind the end byte.
Its value is a prefix of 32 bytes. The fringe of that end holds every prefix
of the line that has a record from the bound outwards, the bound itself
counted: at the low end every such prefix that is not above the bound, at
the high end every one that is not below it. A fringe that holds every
prefix of its line has the bound at the far end: 32 bytes of `FF` at the low
end, 32 zero bytes at the high end. An end with no bound row has no fringe
yet.

**A prefix of the fringe:** the row whose key holds the prefix. Its value is
the generations of the namespaces above the prefix's own, five bytes each,
little-endian, from the top down. A namespace at the top has a value of no
bytes. A drop or a move of a tree finds by them, in its own commit, the
prefixes that hang below it.

- **E6. A bound is exactly 32 bytes.**
- **E7. The value of a prefix of the fringe is whole generations,** none of
  them zero.

The bound row stands in the tree directly before the prefixes of its line
and end.

### 8.4 The drop record

A dropped subtree becomes a tree that its drop record hosts until the
reclaimer has taken it apart. The key holds the prefix and the generation
of what was dropped. The value is the bytes of a namespace's entry (8.1):
the tree type, the flags, the columns that hold flat records of the
subtree's own namespace, and the root's place.

- **E8. Bit 0 of a drop record's flags is set.** A drop record hosts what it
  holds.

### 8.5 A root in a page and in the log

The entry of a namespace and a drop record name a root by its place, as
every record of a page names a node. The log names a node by its identity.
So the log does not state these two rows as a flat put: each has an entry of
its own there, with the root's identity and its place as a hint
([`v2-log.md`](v2-log.md), section 4.6), and whoever writes the page writes
the place. The flag of bit 3 belongs to the image and is not in the log.

The other rows of the store's own are the same bytes in a page and in the
log.

| Fault | Rule |
| --- | --- |
| `Column` | K1, K5: no column, or a line that is no column of records; E9 |
| `Cut` | a key or a value ends before its last field (K6, E3, E6, E7) |
| `Trailing` | bytes behind the last field (K6, E3, E5, E6) |
| `NoGeneration` | K3, E7 |
| `Reserved` | E4, or an end that is neither 0 nor 1 (K5) |
| `HostedFlags` | E1, E8 |
| `Empty` | E2 |
| `NoPage`, `NoSlot` | E3 |

## 9. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| Sections 2 and 3 | `FlatLeafBuilder`, `FlatBranchBuilder`, `FlatLeaf`, `FlatBranch` | `the_bytes_of_a_small_leaf_and_a_small_branch`, `a_leaf_gives_back_what_it_was_given`, `a_branch_gives_back_what_it_was_given` |
| Section 4, F5, F6 | `flat::{is_whole, list_level, MAX_KEY, MAX_ENTRY}`, `EntryValue` | `the_longest_keys_and_entries_fit_as_the_constants_say`, `the_builders_refuse_what_is_no_entry` |
| F1, F2, F4, F7, F9, P5 | `FlatLeaf::{from_opened, entry, check}`, `FlatBranch::{from_opened, separator, child, check}` | `a_page_that_is_not_in_its_form_is_refused_by_name`, `no_bytes_make_a_reader_panic_and_what_passes_the_check_has_one_form` |
| F3, P3 | `FlatLeaf::open`, `FlatBranch::open` | `a_page_is_refused_at_another_place_under_another_number_or_as_another_kind` |
| F10 | the builders' `push` and `push_suffix` | `the_builders_refuse_what_is_no_entry` |
| Section 6 | `FlatLeaf::{search, get}`, `FlatBranch::{child_index, child_for}`, `flat::{common_prefix_len, shortest_separator}` | `a_leaf_gives_back_what_it_was_given`, `a_branch_gives_back_what_it_was_given`, `a_separator_divides_the_keys_it_stands_between` |
| K1, K2, K5, K6 | `rows::{Column, End, Row}` | `the_columns_have_their_codes`, `a_key_is_its_rows_fields_byte_by_byte`, `a_key_that_is_no_rows_is_refused`, `a_row_of_a_column_without_records_where_one_with_records_is_asked_for_has_no_key` |
| K3, K4 | `flat::{name_head, split_name}`, `Row::of`, `Row::write` | `the_keys_of_flat_records_are_in_the_order_of_column_prefix_generation_and_key`, `keys_are_in_the_order_of_their_fields` |
| E1 to E4, E9 | `rows::{NamespaceEntry, Unhosted, Columns}` | `a_namespaces_entry_is_its_fields_byte_by_byte`, `an_entry_that_is_none_is_refused`, `every_entry_has_one_form`, `the_columns_of_a_namespace_are_one_bit_each` |
| E5 to E7 | `rows::{check_row, read_bound, Generations}` | `a_rows_value_is_checked_by_what_the_row_is`, `a_bound_is_a_prefix`, `the_generations_above_a_prefix_are_five_bytes_each` |
| E8 | `rows::Dropped` | `a_drop_record_hosts_what_it_holds` |
| 8.5 | `log::Entry::{Namespace, Dropped, FlatPut}` | `a_namespaces_entry_and_a_drop_record_name_the_root_by_its_identity`, `a_flat_put_names_no_row_that_has_an_entry_of_its_own` |
| The rows in a leaf | `check_row` over `FlatLeaf::entries` | `the_rows_lie_in_a_leaf_in_the_order_of_their_keys` |
| R1 | the readers | the fuzz target `v2_flat`; `random_rows_round_trip_and_random_bytes_never_panic`; `every_target_takes_the_pages_and_what_is_made_of_them` |
| R2 | `FlatLeaf`, `FlatBranch`, the readers of `rows` | `lignin-format/tests/v2_alloc.rs`, under a counting allocator |
| The golden files `flat_leaf`, `flat_rows` and `flat_branch` | `FlatLeafBuilder`, `FlatBranchBuilder`, the writers of the rows | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_flat_pages_read_to_their_contents` |
