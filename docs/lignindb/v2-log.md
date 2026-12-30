# LigninDB on-disk format of the new store: the log

A commit of the new store is durable when its group is in the log. The
group states what the commit changed: the records of nodes, by their
identity, and the rows of the flat tree. No page is written by a commit.
This document defines, for the new store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- the log file, its start record and the group of a commit (sections 2
  and 3)
- the entries of a group (section 4), with an example (section 5)
- the rules (section 6)
- what an entry of a node means to whoever keeps the changes in memory
  (section 7)
- reading and writing (section 8)

It builds on [`v2-format.md`](v2-format.md) for the numbers (N1 to N6), on
[`v2-files.md`](v2-files.md) for the file header, and on
[`v2-flat-page.md`](v2-flat-page.md) for the keys of the flat tree. The
frame, the start record and the group part are those of today's log
([`log-format.md`](log-format.md), sections 4.1 and 4.4), byte for byte; the
entries are the new store's. Today's log is in `log-format.md` and does not
change.

It does not say when a group is synced, how a commit is acknowledged, or
when a log file is closed and removed: append, failure and sync follow the
rules today's log has.

The code is `lignin_format::v2::log`. Section 9 maps each rule to its code
and its tests.

## 1. Terms

- **Group.** What one commit wrote to the log. It has the commit's version.
- **Part.** One framed record of a group. A group is one part, or several
  where its entries are longer than one part holds.
- **Entry.** One thing a group says the commit did.
- **Hint.** The place a node's record lay at when the entry was written. A
  reader that finds the node there is spared a search; one that does not
  finds the node by its identity. Five zero bytes are no hint.
- **Merk.** A Merk tree. Its namespace has a prefix and a generation. A
  generation is never given twice, and a move keeps it, so the generation
  alone names one Merk for as long as the store exists.

## 2. The file

```
file header    20 bytes: kind 2 (log), the file's id as its sequence
start record   in the default frame
groups         back to back, each one or more parts in the default frame
```

The default frame is that of `format.md`: the payload's length (4), the
checksum of those four bytes and the payload (4), the payload.

The payload of the start record:

```
0  kind: 1
1  base: the address in the log of the file's first byte (8)
9  after: the version of the last commit before the file (8)
```

The first group of a file has the version after `after`, and each group the
version after the group before it.

## 3. The group

The payload of a part:

```
 0  kind: 4
 1  flags: bit 0 is set in the last part of its group, the others zero
 2  the version of the commit (8)
10  the part's number in its group, from zero (4)
14  the length of the entries (4)
18  the entries
```

The entries of a group are the entries of its parts, in order. An entry
lies whole in one part. A value that its entry has no room for goes on in
entries of value bytes (4.8), which may lie in the parts behind.

## 4. The entries

An entry is one byte, its kind, and then:

| Code | Entry | After the kind byte |
| --- | --- | --- |
| 16 | counter | the identity counter (5) |
| 17 | Merk that an element or a drop record hosts | generation (5) |
| 18 | record | identity (5), hint (5), flags (1), the record |
| 19 | change | identity (5), hint (5), mask (1), what it names |
| 20 | removed | identity (5), hint (5), the key's length (1), the key |
| 21 | value bytes | length (4), bytes |
| 22 | flat put | flags (1), the key's length (2), the key, the value |
| 23 | flat remove | the key's length (2), the key |
| 24 | adopted | page number (4), place (4) |
| 25 | namespace | tree type (1), flags (1), columns (1), prefix (32), generation (5), and where the flags say so the root: identity (5), hint (5) |
| 26 | drop record | as a namespace |
| 27 | base Merk | generation (5) |
| 28 | another Merk that nothing hosts | generation (5), prefix (32) |

### 4.1 The counter

The identity counter after the commit: the last identity that was given, or
five zero bytes where none was. It is the first entry of every group.

### 4.2 The Merk

Names the Merk of the entries of nodes that follow, up to the next Merk
entry, by its generation. The entry's kind says which of three the Merk is,
and with that where its root is stated:

| Code | The Merk | Its root is stated by |
| --- | --- | --- |
| 17 | one that an element hosts, or a drop record | the host's record, or the drop record |
| 27 | the base Merk | the base Merk's entry, which the view of the store has |
| 28 | another that nothing hosts | its entry among the namespaces, which is kept by prefix and generation |

Only the third holds the prefix, since only there does a reader of the log
need it: to find the namespace's entry. The base Merk's prefix is the same
in every store and is not written.

**The kind says what the Merk is after the commit of its group.** That is
the writer's rule. Where a later commit changes what a Merk is and touches
none of its nodes, that commit's entry 25 or 26, or the record of the host,
says so, and at replay the newest statement holds. The format reads one
entry at a time and holds an entry to its form alone: that a Merk is named
as what it is, and that an entry 28 does not name the base Merk, whose
prefix the format does not know, is for the store to keep and to check.

Nothing at open or at replay reads the prefix of a Merk of the kinds 17 and
27. A tool that prints a log gets it from the entries 25 and 26 of the log,
or by the walk over the hosts from the base Merk.

### 4.3 The record

The whole record of a node that is new, or that changed in more than a
change entry can say.

```
identity (5)
hint (5)
flags (1)
the key: its length (1), its bytes
the left link, where the flags say so
the right link, where the flags say so
the feature: its length (1), its bytes     where the flags say "written out"
the value hash (32)                        unless the flags say it is left out
the hosting                                where the flags say so
the value
```

| Bit | Flag |
| --- | --- |
| 0 | a left link follows the key |
| 1 | a right link follows |
| 2 | the value is kept: the entry states its length and kind and not its bytes |
| 3 | the value hash is left out |
| 4 | the feature and the aggregates are written out |
| 5 | a hosting follows the value hash |
| 6 | the value goes on behind the entry, in entries of value bytes |
| 7 | zero |

A link names the child by its identity, with its place as a hint, and holds
the child's key:

```
the child's identity (5)
hint (5)
the child's key: its length (1), its bytes
the child's hash (32)
the heights of the child's two subtrees (1 each)
the aggregate: its length (1), its bytes   where the flags say "written out"
```

The feature and the aggregates are Merk's own bytes. Where the feature and
every aggregate are the one byte zero, none is written and bit 4 is clear.

The hosting is one byte and what it counts:

```
the count of the Merks the node hosts, 1 to 4; or 128: something hangs
under the node though its element is no tree
for each Merk:
    flags (1): bit 0 the Merk has a root, bit 1 it holds a record that no
               node links, the others zero
    tree type (1)
    generation (5)
    the root, where bit 0 is set: identity (5), hint (5)
```

The value:

```
stated   its length, as a length of N6
         where bit 6 is set: how many of its bytes are here (4)
         the bytes that are here
kept     its length, as a length of N6
         the kind of the element, in the two bytes its writer gives it
```

A kept value is the one that the next older entry of the node states, or
that the node's record in its page has.

### 4.4 The change

What the commit changed of a node whose record it did not write whole. The
mask says which fields follow, in the order of its bits:

| Bit | Field | Bytes |
| --- | --- | --- |
| 0 | the left child's hash | 32 |
| 1 | the right child's hash | 32 |
| 2 | the node's value hash | 32 |
| 3 | the heights of the left child's subtrees | 2 |
| 4 | the heights of the right child's subtrees | 2 |
| 5 | the aggregate under the left child | its length (1), its bytes |
| 6 | the aggregate under the right child | its length (1), its bytes |
| 7 | the node's feature | its length (1), its bytes |

A change of one hash is 44 bytes.

### 4.5 Removed

A node was removed. The entry holds its key: whoever keeps the changed nodes
of a Merk in the order of their keys, removed ones among them, has the key
without a read of the page the record lay in.

### 4.6 The entry of a namespace and the drop record

The rows of the flat tree that name a root
([`v2-flat-page.md`](v2-flat-page.md), sections 8.1 and 8.4). A page names
the root by its place. The log names it by its identity, with the place as a
hint, as it names every node.

```
tree type (1)
flags (1): bit 0 no element hosts the Merk, bit 1 the Merk has a root,
           bit 2 it holds a record that no node links, the others zero
the columns that hold records of the namespace (1)
prefix (32)
generation (5)
the root, where bit 1 is set: identity (5), hint (5)
```

The tree type, the flags and the columns are the first three bytes of the
row's value in a page, without the flag for value pages of the Merk's own,
which belongs to the image. The rules E1, E2, E4, E8 and E9 of
`v2-flat-page.md` hold here too: of the flags, an entry of a Merk that an
element hosts can have bit 2 alone, and an entry with bit 2 names the data
column.

A row of these two columns is removed by a flat remove of its key.

### 4.7 Flat put and flat remove

A row of the flat tree was written, or removed. The key is the row's key as
the flat tree has it, whole, with its column. The value of a flat put is
always stated, in the form of 4.3; bit 0 of the entry's flags says that it
goes on behind the entry.

A flat put names a flat record, a mark, a bound or a prefix of the fringe.
A flat remove names any row.

### 4.8 Value bytes

The next bytes of the value that the entry before states, and that it had no
room for. As many entries of value bytes follow a value as it takes to hold
it, each in a part of its own or behind the other.

### 4.9 Adopted

The commit adopted a page that a load wrote: the page's number, and the
place its image lies at.

## 5. Example

The group of the commit with version 9. It leaves the identity counter at
2,571, changes the left child's hash of node 5 in the Merk with the
generation 3, which an element hosts, removes node 6 with the key `gone`
there, writes the aux record `key` of the namespace `08…08` with the
generation 4 and removes it again, and adopts page 10 at index 11 of file 3.
One part of 176 bytes of entries; the frame's eight bytes stand before it.

```
  0  04                       kind: group part
  1  01                       the last part
  2  09 00 00 00 00 00 00 00  version 9
 10  00 00 00 00              part 0
 14  B0 00 00 00              176 bytes of entries
 18  10  0B 0A 00 00 00       counter: 2,571
 24  11  03 00 00 00 00       Merk that an element hosts: generation 3
 30  13  05 00 00 00 00       change of node 5,
         02 01 00 00 06       which lay in slot 6 of page 258:
         01                   the left child's hash
         11 (32 times)
 74  14  06 00 00 00 00       removed: node 6,
         00 00 00 00 00       no hint,
         04 "gone"            its key
 90  16  00                   flat put, the value does not go on
         29 00                a key of 41 bytes:
         02                   the aux column,
         08 (32 times)        the prefix,
         00 00 00 00 04       the generation, its highest byte first,
         "key"                the record's own key
         05 "value"           the value: 5 bytes
141  17  29 00                flat remove: the same key
         02  08 (32 times)  00 00 00 00 04  "key"
185  18  0A 00 00 00          adopted: page 10
         0B 00 00 0C          at index 11 of file 3
```

## 6. Rules

- **G1. The versions of the groups of a file ascend by one,** from the
  version after the start record's.
- **G2. The parts of a group have one version and are numbered from zero.**
  The last, and no other, has bit 0 of its flags set. A part has at least
  one entry.
- **G3. A group counts whole or not at all.** A log ends where the first
  group begins that is not whole or not valid; what lies behind is no part
  of the log. One case is kept apart: a group that holds an entry, or is a
  record, of a kind that this version does not give (`v2-format.md`, Z4).
  The frame that holds the kind passed its checksum, so a writer wrote that
  kind, and a reader that does not know it refuses the file and drops no
  commit.
- **G4. The counter is the first entry of a group and stands nowhere
  else.**
- **G5. A record, a change and a removed entry stand behind a Merk entry of
  their group:** one of the kinds 17, 27 and 28.
- **G6. The bytes of a value follow the entry that states it:** as many as
  it says are missing, with no other entry between, and none where nothing
  is missing. A group does not end inside a value.
- **G7. An entry has one form.** A flag or a mask bit that means nothing is
  zero; a length is in its shortest form; a feature and aggregates that are
  all the one byte zero are not written out; a change names at least one
  field; an entry of value bytes holds at least one.
- **G8. A value hash is left out only of a record that states its value,**
  and a value that goes on is not a kept one.
- **G9. A key of a node is at most 255 bytes, and so are a feature and an
  aggregate. A key of the flat tree is at most 65,535 bytes.**
- **G10. The key of a flat put and of a flat remove is the key of a row**
  (`v2-flat-page.md`, K1 to K6). **A flat put does not name the entry of a
  namespace or a drop record:** those are put by the entries 25 and 26.
- **G11. An identity, a generation and a page number are none of the "no"
  values** (N1). A hint is five zero bytes or a place.
- **G12. A node hosts one to four Merks.**

## 7. What an entry of a node means

A change entry that names nothing but hashes (the bits 0 to 2 of its mask)
is **hash-only**: the node's record is as it was but for those hashes. One
that names heights, an aggregate or the feature is an **edit of the
record**. An aggregate is a number of varying length in Merk's own record of
the node, so an edit can change the length that a fetch of the node is
charged.

Whoever keeps the outstanding changes in memory keeps the two apart. A
hash-only entry goes with the hashes, which a proof reads and no other read
needs. An edit goes with the records, where every read of the node finds it:
a read that is charged for the node, or that walks its links, must not see
the record without it.

An entry states what its own commit changed and no more. In memory the
newest entry of a node answers alone. So whoever publishes a commit, and
whoever replays the log, merges a change with the older entry of the same
identity: a record with the fields the change names replaced, or a change
that names what both name.

The writer also states, as it is committed, the record of a node that hosts
a Merk which the group names.

A whole record replaces everything older of its node. Its value is stated
where the commit wrote it, and kept where the commit did not: the value is
then that of the next older entry, or of the page.

## 8. Reading and writing

A scan reads the file header and the start record, and then gives the
groups in order, each with the offset it begins at. A group is given after
all its parts were read and held to G1 to G12, so its entries are read
without a second check of their checksums. The scan ends at the first group
that is not whole or not valid, and says how long the valid part of the
file is and, where the file goes on behind it, why the scan ended: with
`Frame` at a frame that is cut or damaged, which is what a crash leaves,
and with `Body` where the fault lies in frames whose checksums hold. Of the
parts of the group behind those the scan says nothing: it has not read
them. An entry of a kind that this version does not give ends the scan
with `RecordKind` (G3), and so does a record behind the start record that
is no part of a group.

The first record of a file is read as the start record, under the limit of
its 17 bytes of payload. A longer frame there is refused as a frame, before
its first byte is read; one that fits and does not begin with 1 is
`RecordKind`.

A reader never panics, copies nothing and allocates nothing (R1, R2): an
entry it gives is the bytes of the file.

The writer of a group is given the commit's version and the counter, then
the entries, and cuts them into parts. It writes a value that does not fit
the part into entries of value bytes. An entry that is refused, and a
writer that is dropped before it has finished, take the group's bytes off
the end of the bytes again.

Every fault comes as `Body(fault)`, and a fault of a frame or of the file
header as `v2-files.md` has it.

| Fault | Rule |
| --- | --- |
| `Version` | G1 |
| `Order`, `Empty`, `TooMany`, `Reserved` | G2 |
| `EntryOrder` | G4, G5, G6 |
| `ValueLength` | G6: a group ends inside a value; a stated value with more bytes than its length; G8: a value that goes on and is kept |
| `RecordKind` | the first byte of an entry is no kind of entry; a record behind the start record does not begin with 4; the first record, in a frame of at most 17 bytes of payload, does not begin with 1 |
| `Reserved`, `Varint`, `Features`, `Empty` | G7 |
| `ValueHash` | G8 |
| `KeyLength`, `Features` | G9 |
| `Column`, `Cut`, `Trailing`, `NoGeneration` | G10; `Column` also for a namespace or a drop record that says its Merk holds an unlinked record and does not name the data column |
| `NoIdentity`, `NoGeneration`, `NoPage`, `NoSlot`, `Place` | G11 |
| `Hosting`, `HostedFlags` | G12; a flag of a hosted Merk, of a namespace or of a drop record |
| `Cut` | an entry ends before its last field |
| `NoVersion`, `Position` | the start record |

## 9. Code and tests

| Rule | Code | Tests |
| --- | --- | --- |
| Section 2 | `log::{write_file_start, scan, LogStart}` | `the_start_of_a_log_file_is_the_start_record_of_the_store_before`, `a_file_that_is_no_log_is_refused` |
| Sections 3 and 5 | `log::{GroupWriter, Group, Entries}` | `the_bytes_of_a_small_group`, `groups_give_back_what_they_were_given` |
| Section 4.2 | `log::MerkEntry` | `a_merk_entry_says_which_of_three_the_merk_is` |
| Section 4.3 | `log::{LogRecord, LogLink, LogHosting, LogMerks, LogValue}` | `the_bytes_of_a_record` |
| Sections 4.4 and 7 | `log::Change`, `Change::hash_only` | `an_entry_that_names_more_than_hashes_is_an_edit_of_the_record` |
| Section 4.6 | `log::{LogNamespace, LogUnhosted}` | `a_namespaces_entry_and_a_drop_record_name_the_root_by_its_identity` |
| Sections 4.7, G10 | `Entry::{FlatPut, FlatRemove}` | `a_flat_put_names_no_row_that_has_an_entry_of_its_own` |
| Section 4.8, G6 | `GroupWriter::{record, flat_put}`, `Entry::ValueBytes` | `a_value_longer_than_a_part_goes_on_in_the_parts_behind` |
| G1 to G6 | `log::scan` | `a_group_keeps_the_rules_of_its_parts_and_entries`, `a_log_is_its_groups_up_to_the_first_that_is_not_whole` |
| G7 to G12 | `Entry::write`, the reader of an entry | `an_entry_that_is_not_in_its_form_is_refused_by_name`, `the_writer_refuses_what_is_no_group`, `what_is_read_is_written_in_one_form` |
| R1 | the readers | the fuzz target `v2_log`; `no_bytes_make_the_reader_panic`; `every_target_takes_the_files_and_what_is_made_of_them` |
| R2 | `log::scan`, `Group::entries` | `lignin-format/tests/v2_alloc.rs`, under a counting allocator |
| A code that is not given (`v2-format.md`, Z4) | `log::scan`, the reader of an entry | `lignin-format/tests/v2_later_version.rs`: `an_entry_of_the_log_of_a_kind_that_is_not_given_is_refused_by_name`, `a_record_of_a_log_file_of_a_kind_that_is_not_given_is_refused_by_name` |
| The golden file `log` | `log::write_file_start`, `GroupWriter` | `lignin-format/tests/v2_golden_files.rs`: `the_writers_write_the_golden_files`, `the_files_read_to_their_contents` |
