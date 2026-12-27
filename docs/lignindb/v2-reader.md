# LigninDB, the new store: the reader's lower half on its pages

The reader of the LigninDB engine has two halves
([`engine.md`](engine.md), "The reader of the LigninDB engine"). The upper
half says what Merk's path does with a Merk and names nothing of a store.
The lower half knows where a record is. This document defines a lower half
on the pages of the new store of the LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- how it finds a Merk and a node (section 2)
- what it holds while it reads, and what it asks the store for (section 3)
- what it answers a record, a value and a hash from (section 4)
- which reads it passes on to Merk's path (section 5)
- how a view of the new store is joined to an engine (section 6)
- what the store does for it (section 7)
- what was measured (section 8)

It builds on the formats ([`v2-spine-page.md`](v2-spine-page.md),
[`v2-value-page.md`](v2-value-page.md),
[`v2-flat-page.md`](v2-flat-page.md)), on the page store
([`v2-store.md`](v2-store.md)) and on the maker
([`v2-maker.md`](v2-maker.md)), and changes no format. Rules of those
documents are cited by their letters with the document's name.

The code is `grovedb_merk::store::lignin::reader::Spine`
(`merk/src/store/lignin/reader/spine.rs`), behind the trait of the seam
(`reader::Lower`, `seam.rs`), which it leaves as it is. The join is
`lignindb::epoch` and `LigninEngine::read_from_epoch`. Nothing uses either
but the tests and the bench: no view is joined to a new engine, and the
engine's own store is read as before.

## 1. Terms

- **State.** One state of the store's table: what `lignin_store::v2::Pages`
  reads (a view of the store, or a store in memory).
- **Place.** A page number and a slot: where the record of a node lies. A
  link and a host's record hold the places of the records they name.
- **Kept page.** The spine page of the last record that the lower half read
  by its place or by its key. It stays pinned until another takes its place.
- **Handed out.** A record that the upper half holds: the answer of a read
  by key or by place, and what a walk shows for each of its rows.
- **Root Merk.** The Merk that no element hosts.

## 2. Where a Merk and a node are

- **Q1. Every read is of one state.** A lower half is made on one `Pages`,
  and that is one state of the table (the store's S8, O3). It says so to the
  upper half (`reads_one_state`), which then reads the rows of a range ahead
  and keeps a Merk open from key to key.
- **Q2. The root Merk is named by the entry of its namespace** in the flat
  tree (`v2-flat-page.md`, 8.1), under the prefix of 32 zero bytes: the
  first row at or above the head of that prefix among the namespaces. The
  entry says where the root lies and whether the Merk holds a record that no
  node links. The key of the root, which a proof asks for, is the row of the
  root key under the same prefix and generation. A lower half reads the
  entry once, and the key when a proof asks for it.
- **Q3. A Merk that an element hosts is named by the record of its host**
  (`v2-spine-page.md`, 2.5): the hosting at the position that is asked for
  gives the place of the root and the word on records that no node links.
  No page of the flat tree is read for it and no prefix is hashed. A host
  that hosts nothing at the position names a Merk with no node.
- **Q4. A node is named by the place of its record and read in its page.**
  No node of Merk is built and no record is copied.

## 3. What it holds, and what it asks the store for

- **Q5. A read by key asks the store for each page of its way once.** The
  search goes through the records of a page in that page
  (`v2-spine-page.md`, R10) and asks for another page only where the way
  leaves the page. A read by the place of a record asks for a page only
  where the record lies in another page than the kept one.
- **Q6. A walk of keys holds a page for as long as it is in it or below
  it,** and asks the store for a page when it enters it. Where the page it
  enters is the kept one, it asks nothing. So no page is asked for twice in
  a row, and a page is asked for again only where the walk comes back to it
  from another page: subtrees that share a page hang under records of
  different pages (the maker's M9). The pins a walk holds are those of the
  pages on its way down.
- **Q7. A walk shows the records of its span in their order, each with its
  value, and then the first record past the end with no value.** It enters
  no subtree whose keys all lie before the start of the span, and stops at
  that first record past the end. It also ends where the upper half says
  so, and says whether it ended by itself.
- **Q8. A record that is handed out holds a pin of its page and what one
  reading of the record gave:** where its key lies, the places of its two
  children, the length of Merk's record of the node, and where its value
  is. That is 56 bytes on a view of the store. What a proof or an aggregate
  asks beside it (the feature, the aggregates of the links, the hashes, the
  hosting) is read from the record in its pinned page when it is asked for.
  A record that is held keeps its page in memory; nothing else is kept for
  it.
- **Q9. One value page stays pinned beside the kept page:** that of the
  last value that was read outside its record. The rows of a range in a
  Merk with value pages of its own (the maker's M14) follow each other in
  one such page.

## 4. What it answers from

- **Q10. The length of Merk's record of a node comes from one function**
  (`merk_len_of`), which reads it as the record states it
  (`v2-spine-page.md`, R9). A read of a node and a row of a range are
  charged by it, so every charge of a length goes through that function.
- **Q11. A value in its record is the bytes of the page.** A value outside
  it is found in its value page by the identity of its node
  (`v2-value-page.md`, V2), and one that is longer than a page is put
  together from its long pages, through their index pages where it has
  them, into a buffer of the lower half. Its length is held to what the
  record says.
- **Q12. A hash is Merk's.** The hash of a value is the one the record
  keeps; where the record keeps none (the spine page's S10), it is made
  from the value in the record as Merk makes it. A record keeps no hash of
  its key and value: the lower half makes it, as Merk does, from the length
  of the key, the key and the hash of the value, in one call. The hash of a
  child is the one its link holds.
- **Q13. A feature and an aggregate are Merk's own bytes** and are read by
  Merk's decoders. A record with the short feature is a plain node.
- **Q14. What does not read is an error of the read.** A link that names a
  slot with no record, a page of another kind than the read is of, a value
  page that holds no value of the node that names it, a value of another
  length than its record says: the read fails (`Stop::Failed`). It is not
  passed on, and nothing is answered from such a page. That an image is
  the one of its number is the store's to hold (the store's S1).

## 5. What it passes on

A read that the lower half does not answer as Merk's path does is passed
on by a rule with a name (`Stop::Passed`): the reader then makes the read
through Merk from its beginning, and counts it under that name.

- **Q15. The rules of today's lower half on pages, under their names:** a
  store with no root Merk (`NO_BASE`); a root tree that keeps flat records
  (`FLAT_RECORDS`); a namespace that no element hosts, under a path that
  no element leads down (`NOT_HOSTED`), which Merk's path opens by its
  prefix; and a miss by key or a walk in a Merk that holds a record which
  no node links (`UNLINKED`), since Merk's path shows that record. A read
  by key that finds its node in such a Merk is answered.
- **Q16. What lies beside the keys of a Merk is passed on** (`BESIDE`): a
  cursor that stands on no key of its Merk and steps asks how many records
  lie beside the Merk's keys. A store that the bulk builder made holds no
  row that answers it.

The rules of the upper half are the same on every lower half
(`engine.md`, "What it passes on").

## 6. The join

- **Q17. Nothing is joined to a new engine.** A caller makes a view of one
  epoch of the new store with the commit whose state its pages hold
  (`lignindb::epoch::EpochView`) and hands it to the engine
  (`LigninEngine::read_from_epoch`); `None` takes it away.
- **Q18. A joined view is read by a read of a snapshot of the commit that
  the view holds, with the reader on, and by no other read.** A snapshot of
  another commit, a write transaction and a write scope read the engine's
  own store, and so does every read with the reader off. So does a
  snapshot that is none of the pages: an engine on the writer that keeps
  nothing reads its state by key, and is given no view. One function
  chooses (`joined_to`); a single read and a loop that follows the
  references of a query's rows both ask it. The reads of such a loop are
  made on one lower half, and the Merks it opened stay open for the loop as
  on today's pages. A walk of the reader and such a loop keep the view
  they chose to their end: one that is joined or taken away meanwhile is
  seen by what chooses after it. A query whose rows are references so
  chooses twice, for its rows and for the loop that follows them, and a
  proof that follows a reference chooses for each read it makes.
- **Q19. A read that is passed on is made through Merk on the engine's own
  store.** Nothing compares the two stores: whoever joins a view answers
  for the two holding one state.
- **Q20. What is read of the root Merk is read once for a joined view:**
  the entry of its namespace and its root key are kept with the view
  (`SpineBase`), and every lower half that is made on it finds them there.

## 7. What the store does for it

- **A pin can be cloned,** as a record that is handed out holds one. A
  clone holds the same image and asks the pool nothing.
- **A reader's view marks nothing for the background.** A view that the
  background reads through is a type of its own (`View::for_background`,
  `Background`): it takes no frame of the pool and counts none as asked
  for (the store's O3). A reader's path has no branch for it, and its read
  of a page that is there builds no error.
- **The page files are read with nothing ahead.** A page is read where the
  table says it lies, and the page next to it in its file is as a rule no
  page the read needs. Each page file is told so when it is opened or made
  (`lignin_io::VfsFile::reads_at_random`, which on Linux is
  `posix_fadvise(POSIX_FADV_RANDOM)` and elsewhere nothing). With it the
  process read from its files what the images of a cold read hold: for a
  range of 100 documents 85.7 kB, the 20.9 pages of section 8. Before it,
  the same range read 187.6 kB.
- **The images read from a file are counted by the kind of their page**
  (`StoreStats::brought_in_of`).

Section 3.6 of [`background-and-readers.md`](background-and-readers.md) is
about today's store: a step of the value cleaner that was retried, and the
versions of a page in the pool's fixed frames. The new store has neither;
a page has one image in a state, and a view reads its own. What a held
state makes the store keep is the question that stays, and it is the
store's (S9).

## 8. Measured

Counts, on Linux on x86-64. The warm and the cold rows are of one virtual
machine of 8 cores with nothing beside the run. The stores were made by
`lignin-testkit`'s example `v2_bulk` at a fill of 90% from kept RocksDB
stores of two states of the reference workload of one million documents,
each aged by two million steps: the reference state (211,067 pages) and
the state with two indexed properties ("two-property", 254,134 pages;
`v2-maker.md`, section 9). The reads were made by a driver that is not in
this tree: the prototype's account of reads, put on this tree, with the
view of the store joined to the engine of a LigninDB store of the same
state. In every warm and cold row below the answers and the costs of the
reads were those of the same reads through Merk's path, and no read was
passed on.

### A page of the pool

Instructions of user space for one read of a page, by `lignin-store`'s
example `v2_page_in` on a store of 20,000 pages, each row the difference
of two runs that differ in the count of reads, built with one codegen unit
a crate, on another machine, beside other load:

| | instructions a read |
| --- | --- |
| a page that is brought in from its file, into a pool of 64 frames | 3,461.3 |
| a page that is in the pool, one reader | 148.0 |
| the same, eight readers at once | 149.1 |
| a page of the kept top | 72.7 |
| today's pool, a page that is in it, one reader | 192.0 |

The prototype read through today's pool.

### Warm rows

Instructions of user space a read on the reference state, after reads of
the same shape that are not counted, the mean of two rounds; the two
rounds of a row differed by at most 15 instructions on the new pages and
by at most 9 on today's. "Today's reader" is the reader on today's pages
of the same engine, measured in the same sitting with no commit between
the load and the reads, as the joined store has none. On the new pages
the counted reads of nine rows brought no page in from a file. Those of
`index` and `refs` brought in 7.1 pages a read, and those of `opens` 2.5,
from the system's cache: they are in the rows.

| row | the new pages | today's reader | ratio |
| --- | --- | --- | --- |
| get | 21,466 | 32,648 | 0.66 |
| point | 22,605 | 33,460 | 0.68 |
| point, with proof | 160,439 | 154,085 | 1.04 |
| absent | 19,745 | 37,285 | 0.53 |
| absent, with proof | 160,752 | 153,069 | 1.05 |
| many | 649,914 | 1,492,590 | 0.44 |
| many, with proof | 5,663,041 | 4,924,310 | 1.15 |
| range | 344,221 | 549,101 | 0.63 |
| range, with proof | 744,318 | 865,656 | 0.86 |
| index | 1,488,782 | 3,526,740 | 0.42 |
| index, with proof | 3,384,381 | 5,379,275 | 0.63 |
| refs | 1,471,044 | 3,506,181 | 0.42 |
| refs, with proof | 3,389,952 | 5,373,912 | 0.63 |
| opens | 3,235,771 | 8,409,212 | 0.38 |
| opens, with proof | 9,091,305 | 12,622,695 | 0.72 |

The prototype of the redesign's reads took 429,983 instructions for
`range` and 7,360,596 for `opens` in the same sitting: the new pages are
at 0.80 and 0.44 of it.

The three proofs of single keys are above today's reader. A record of the
new pages keeps no hash of its key and value (Q12), and a proof asks for
one of every node on its way: by a profile of the same binary, 22,767 of
the instructions of a point proof make those hashes. Today's pages keep
them.

### Cold rows

200 reads a row. Before each, the files of the store left the system's
cache, and the store was opened anew with an empty pool and the top of its
spine kept (three levels of pages from the root Merk's root:
`v2-maker.md`, M36). Images are the pages the store read from its file
for the read, by kind. The bytes of RocksDB are what the process read for
the same read after an open of the same state.

| | two-property: spine + value pages | bytes | RocksDB's bytes | reference: spine + value pages | bytes | RocksDB's bytes |
| --- | --- | --- | --- | --- | --- | --- |
| get | 2.010 + 1.000 | 12,329 | 54,948 | 2.040 + 1.000 | 12,452 | 26,010 |
| point, with proof | 2.010 + 1.000 | 12,329 | 163,430 | 2.040 + 1.000 | 12,452 | 154,460 |
| range of 100 | 7.345 + 13.575 | 85,688 | 119,501 | 7.370 + 13.575 | 85,791 | 102,113 |
| 100 keys | 202.370 + 99.970 | 1,238,385 | 3,579,986 | 204.745 + 99.970 | 1,248,113 | 1,365,729 |
| the open before each read | 588 spine pages and 1 flat leaf | 2,412,544 | | 532 and 1 | 2,183,168 | |

The open's bytes are those of the kept top and of the leaf of the flat
tree that holds the root Merk's entry. The process read 3.47 to 3.49 MB
for an open of the two-property store and 3.07 to 3.08 MB for one of the
reference store: the manifest, the table and the free map are in that and
not in the images.

A range of 100 documents reads 13.6 value pages and 7.3 spine pages. The
values lie in value pages of the Merk's own, eight documents a page. The
spine pages are those of the start key's way, 2.0, and 5.3 that hold the
records of the hundred rows: a row of a range is charged by the length of
Merk's record of its node (Q10), which the node's record holds and the
entry of a value page does not, so the walk reads the record of every row.

## 9. Code and tests

The tests are in `lignin-testkit/tests/v2_reader.rs` unless a file is
named. Those of Q1 to Q16 read through the lower half alone, on a store
in memory that the bulk builder made from a grove on RocksDB; the five
of the join read through a grove on LigninDB with a view joined.

| Rule | Code | Tests |
| --- | --- | --- |
| Q1 | `Spine::reads_one_state` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` |
| Q2 | `Spine::base`, `base_root_key`, `namespace`, `row_from` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`, `a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on`, `a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on` (prefixes on both sides of a namespace) |
| Q3 | `Spine::hosted` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (a Merk of many pages, a small one, one with no node, a tree that sums) |
| Q4, Q7 | `Spine::find`, `record`, `values`, `visit_from` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (by key, by place, walks in both orders and over parts) |
| Q5, Q6 | `Spine::turn_to`, `pin_of`, `visit_child` | `a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk` |
| Q8 | `SpineNode` | `a_record_that_is_handed_out_keeps_its_size` |
| Q9, Q11 | `Spine::value_of`, `whole`, `gather` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (values in records, in value pages, in long pages) |
| Q10 | `merk_len_of` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`; the costs that the two tests of the reads against Merk's path hold equal (below) |
| Q12 | `Spine::hash`, `kv_hash` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (every key against Merk's function, keys of 127, 128 and 255 bytes, the grove's root hash) |
| Q13 | `SpineNode::feature`, `child_aggregate` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`, `an_element_of_every_kind_is_read_from_the_pages_of_the_new_store_as_through_merk` |
| Q14 | `Spine::node`, `value_of` | `a_page_of_another_kind_and_a_value_page_of_other_nodes_fail_the_read` |
| Q15 | `Spine::base`, `none_at`, `find`, `keys` | `a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on`, `a_miss_and_a_walk_in_a_merk_with_a_record_that_no_node_links_are_passed_on`, `a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on` |
| Q16 | `Spine::beside` | `a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on`, `the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk` (20 of its reads meet it) |
| Q17, Q18 | `LigninEngine::read_from_epoch`, `joined_to` | `a_view_is_read_by_a_snapshot_of_the_commit_it_holds_and_by_no_other_read` (with no transaction, in a snapshot, in a write transaction and a scope of it, by a proof, with the reader off, after a later commit), `a_snapshot_on_the_writer_that_keeps_nothing_is_given_no_joined_view`, `reads_beside_a_view_that_is_joined_and_taken_away_are_each_of_one_store` (a run of reads beside a thread that joins a view and takes it away; how the two overlap is not held) |
| Q19, Q20 | `Joined`, `SpineBase` | `the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk` |

**The reads against Merk's path.** A grove on RocksDB and one on LigninDB
take the same operations. The first is fed to the making of a store of
pages, and a view of that store is joined to the engine of the second.
Each read is then made through Merk's path and through the reader on the
pages of the new store, and the answers as they print, the proofs as they
are encoded and the costs are held equal:

- `the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk`:
  every read of the 430 traces of the golden corpus, with no transaction
  and in a snapshot, and with its proof where GroveDB proves the read, on
  the grove version of each trace. 33,441 reads and 13,302 proofs each
  way; the reader answered 227,062 reads and passed on 2,416 by eight
  rules. Of the lower half's own rules `BESIDE` is among them, and
  `NO_BASE`, `NOT_HOSTED` and `UNLINKED` are not.
- `an_element_of_every_kind_is_read_from_the_pages_of_the_new_store_as_through_merk`:
  an element of every kind that a grove version takes, read and read
  through, and the keys of each tree in both orders, as stored, with
  references followed and with their proof, on every grove version. The
  reader on today's pages is held to the same answers.

**The store's side.** `lignin-store`: a view of the background
(`a_view_of_the_background_takes_no_frame_of_the_pool`,
`a_background_view_beside_a_reader_changes_nothing_of_a_small_pool`), the
count by kind (`a_small_pool_evicts_and_a_pin_keeps_its_image`,
`the_images_read_from_a_file_are_counted_under_every_kind_that_the_format_has`).
`lignin-io`: the hint changes no byte and no length through a handle of
each mode (`a_hint_of_a_read_changes_nothing`, in the conformance suite of
every file layer).
