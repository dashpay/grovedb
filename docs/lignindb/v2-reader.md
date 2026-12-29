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
- what was measured (section 8, and of the walk section 12)
- how every subtree of a state is walked, with its prefix (section 10)
- how it counts what lies beside a subtree (section 11)
- how a Merk is found by its prefix alone (section 13)
- what lies beside each subtree of two large states (section 14)

It builds on the formats ([`v2-spine-page.md`](v2-spine-page.md),
[`v2-value-page.md`](v2-value-page.md),
[`v2-flat-page.md`](v2-flat-page.md)), on the page store
([`v2-store.md`](v2-store.md)) and on the maker
([`v2-maker.md`](v2-maker.md)), and changes no format. Rules of those
documents are cited by their letters with the document's name.

The code is `grovedb_merk::store::lignin::reader::Spine`
(`merk/src/store/lignin/reader/spine.rs`), behind the trait of the seam
(`reader::Lower`, `seam.rs`). A walk of a Merk's values shows the upper
half rows (`seam::Row`): of each node its key, its value and the length of
Merk's record of it, and no record, on every lower half. The join is
`lignindb::epoch` and `LigninEngine::read_from_epoch`. Nothing uses either
but the tests and the bench: no view is joined to a new engine, and the
engine's own store is read as before. The walk of section 10 is the trait
`reader::Hosts` beside `Lower`, with the walk itself in `reader::hosts`
(`merk/src/store/lignin/reader/hosts.rs`); nothing calls it but its tests
and an example of the test kit.

## 1. Terms

- **State.** One state of the store's table: what `lignin_store::v2::Pages`
  reads (a view of the store, or a store in memory).
- **Place.** A page number and a slot: where the record of a node lies. A
  link and a host's record hold the places of the records they name.
- **Kept page.** The spine page of the last record that the lower half read
  by its place or by its key. It stays pinned until another takes its place.
- **Handed out.** A record that the upper half holds: the answer of a read
  by key or by place. A walk hands out no record: it shows rows.
- **Row.** What a walk shows of a node: its key, its value, and the length
  of Merk's record of it, by which the row is charged.
- **Pass.** One call of the walk of a Merk's values. The upper half reads a
  range in passes. It keeps at most 8 rows of the first, then 32, then 128;
  a pass after the first goes on for as long as the range takes each row
  where the pass shows it. It begins each pass at the key
  of the last row of the pass before.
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
- **Q7. A walk shows a row for each node of its span in their order, with
  its value and the length of Merk's record of the node, and then a row of
  the first node past the end, with no value and no length.** It stops at
  that row. It also ends where the upper half says so, and says whether it
  ended by itself. A walk through the spine enters no subtree whose keys
  all lie before the start of the span.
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
- **Q21. The rows of a Merk whose values all lie in value pages of its own
  are read from those pages.** The record of the Merk's host says so of
  the Merk, and for the root Merk the entry of its namespace
  (`v2-spine-page.md`, 2.5; `v2-flat-page.md`, 8.1); the lower half takes
  the word as it stands. A walk of such a Merk reads the spine for the way
  to its first row, whose record names the page of its value. From there
  it reads the entries of the Merk's value pages by their positions, one
  page behind the other (`v2-value-page.md`, V4, R13): an entry holds the
  key, the value and the length of Merk's record of its node (V2, V12).
  It reads the record of no other row. Forward, the next page is the one
  that the page names.

  The walk relies on the writer's rules for these pages, as a read by key
  relies on the links of the records: the next page of a page of a Merk
  is that Merk's next and no other page, and the keys of a page ascend
  (V4). A value page does not say which Merk it is of, and the page's own
  check is not the reader's (`v2-value-page.md`, R14). So the walk holds
  to its node the entry of its first row, which it finds by the identity
  that the node's record names, and an entry whose length it reads from
  the record (Q23), and no other. On a store that does not keep V4 it can
  show a row that the Merk does not hold; what it does see of such a
  store fails the read (Q14).
- **Q22. Backward, the page before is found as the value page's V5 says.**
  It is the page that the hint names, where the next page of that page is
  the one the walk is in. Where it is not, the next page of the hinted one
  is asked the same: after one split it is the page before. Where neither
  holds, the page before is the one that holds the value of the last node
  before the first key of the page, which is found through the spine. A
  hint that names a page of another kind, or a number that the state has
  no page of, leads nowhere and is no error. A page that states no page
  before it may have one, so a walk that comes to it reads the spine once
  to see that none lies before.
- **Q23. A length that an entry does not state is read from the record.**
  An entry states `FF FF` for a record of 65,535 bytes or more (V12). The
  node is then found by its key through the spine, and its record gives
  the length.
- **Q24. A walk keeps its place between the passes of one range.** A pass
  that the upper half ends at a row leaves the place of that row: its key,
  the value page of its entry, the position of the entry in the page, and
  the epoch of the state that the page was read of. The next pass goes on
  there, and reads no way through the spine, where it begins at that key,
  the pages are of that epoch, and the entry at the position still is that
  key's. In every other case the place is dropped and the pass begins with
  the read by key: a pass from another key, pages of another state, and a
  page that is another image than the one the place was left in. The place
  holds no pin. Where the lower half let go of the page meanwhile, it asks
  the store for it again. So a range of 100 rows reads the spine for the
  way to its first row and for nothing else.
- **Q25. No walk goes deeper than a Merk can be.** A way from the root of
  a Merk to a leaf passes at most 257 records
  (`lignin_format::v2::spine::DEEPEST`): a link states the heights of the
  two subtrees under its child in one byte each, so a child is at most 256
  levels and the root over it 257, and no deeper Merk can be written
  down, on any engine. The maker's walk over a store and the cursor over
  today's pages (`Cursor::MAX_DEPTH`) have the bound by the same name.
  Records that are each in their form, in pages under a right checksum,
  can still have links that lead in a round, and a walk that followed
  them would not end. So every walk is held to that depth, or to what
  takes its place:
  - a read by key and the search of a walk's first row come to at most
    257 pages on their way, and in a page they pass at most one record
    more than the page has slots before they fail the read; a read by
    key fails at once at a link that names its own record;
  - the walk through the spine carries how deep it is, and so do the walk
    of a proof and the walk of an aggregate's proof, on every lower half;
  - a walk from the value pages goes on to a page only where the keys go
    on (Q14), and backward it asks at most two pages by their hints
    before it asks the spine (Q22);
  - the descent of the flat tree goes from a branch only to a page below
    the level that the branch states;
  - the pages of a long value are read by their levels, which fall;
  - the search for the hosts of a Merk (Q27) carries how deep each record
    on its way is. It keeps that way in a list and calls itself for no
    record, so it takes no stack by the depth of a Merk.

  A walk that would go further fails the read (`Stop::Failed`, Q14), and
  the upper half passes it on. The three walks that call themselves go
  257 records deep on the stack of an ordinary thread (section 8).

## 4. What it answers from

- **Q10. The length of Merk's record of a node is the one its record
  states** (`v2-spine-page.md`, R9), read by one function (`merk_len_of`).
  A read of a node is charged by it, and so is a row of a walk through the
  spine. A row that is read from a value page is charged by the length
  that its entry states, which is the record's by the rule of the writer
  (`v2-value-page.md`, V12); the walk over the pages of a store holds each
  entry to its record (`v2-maker.md`, M31). Where the entry states none,
  the row is charged by the record's (Q23).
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
  length than its record says: the read fails (`Stop::Failed`). So does a
  walk from the value pages that meets a value in its record, a shared
  page among the Merk's own, a page that it comes to whose first key does
  not lie behind the last key of the page it left, or an entry that
  states no length under a key that the Merk has no node of. It is not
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
- **Q16. What lies beside the keys of a Merk is counted, and passed on by
  no rule.** A cursor that stands on no key of its Merk and steps asks how
  many records lie beside the Merk's keys on one side, up to a count
  (`Lower::beside`; `flat-store.md`, "A step from no key"). The subtrees
  lie in the order of their prefixes, and the keys of this lower half hold
  no prefix. So the upper half hands the question a maker of the
  subtree's prefix, which hashes the path when the lower half asks for it
  and for no other read. The question is of records, and the rows of the
  fringe are prefixes (`v2-flat-page.md`, 8.3), each of which has at
  least one record:
  - with at least as many rows of the fringe beyond the subtree as the
    count asks, the count is answered;
  - with no row beyond a subtree that is at the bound or further out,
    there is none, and that is final;
  - with rows beyond, but fewer than the count asks, the records are
    counted (Q35).

  A mark of a flat drop beyond the subtree is one record more in each of
  the three: the marks of a line are rows of their own, all of them, and
  in no fringe. A read of GroveDB asks for one record. Inside the bound
  the fringe has a prefix beyond the subtree, the bound's own, so that
  count is answered from the rows of the flat tree whatever the fringe
  keeps, and no record is counted for it. No map from prefix to place is
  part of an answer. Section 11 has where the fringe comes from and how
  records are counted.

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

Counts, on Linux on x86-64. The warm and the cold rows are of virtual
machines of 8 cores, with nothing beside the run but where a row says
otherwise. The stores were made by
`lignin-testkit`'s example `v2_bulk` at a fill of 90% from kept RocksDB
stores of two states of the reference workload of one million documents,
each aged by two million steps: the reference state (211,067 pages) and
the state with two indexed properties ("two-property", 254,134 pages;
`v2-maker.md`, section 9). The reads were made by a driver that is not in
this tree: the prototype's account of reads, put on this tree, with the
view of the store joined to the engine of a LigninDB store of the same
state, or for the cold rows of this document to an engine with an empty
grove. In every warm and cold row below no read was passed on, and the
answers and the costs of the reads were those of the same reads through
Merk's path on RocksDB, but for the proofs of the aged stores, of which
the cold rows say more.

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

The table is from before the rows of a range were read from the value
pages (Q21). With them `range` takes 269,182 instructions a read where it
took 344,458: two builds that differ in that change alone, in a later
sitting, two rounds each, the first of them beside another run; the
rounds differed by less than one instruction.
That is 0.78 of the figure before. The counted reads of the later build
brought in 1.9 spine pages a read from the system's cache, which are in
its figure: the driver's walk over the documents before the reads goes
through their value pages now, and brings in no spine page below the kept
top but those on the way of its first row. The cold range of the same two
builds on the fresh reference store is 20.945 pages (85,791 bytes) and
15.615 (63,959 bytes).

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
for the read, by kind, and the bytes are theirs. The process read for a
read what its images hold, to within 0.5%. Two rows of the aged
two-property store, the range and the proof, read 3.6% and 5.7% more in
their first run and what their images hold in a second one (74,711 and
13,148 bytes), whose read calls were traced: in a read they are the
reads of its images and no other. The bytes of RocksDB are what the
process read for the same read after an open of a RocksDB store of the
same state, at the point of its compaction cycle where that store stood.

"Fresh" is the store as `v2_bulk` made it. "Aged" is that store after two
million further steps of the workload, which `lignin-testkit`'s example
`v2_age` wrote in a hundred thousand commits and ten thousand write-backs.
Its value pages are 80.6% full in both states, after 94.8%, and its spine
pages 85.3% (two-property, 280,545 pages) and 87.1% (reference, 234,080
pages). The rows of an aged store are held to a RocksDB store that took
the same further steps. They were read on a copy of the aged store on
which one base had been made, which reads the same pages ("The open",
below).

The two-property state:

| | fresh: spine + value pages | bytes | RocksDB's bytes | aged: spine + value pages | bytes | RocksDB's bytes |
| --- | --- | --- | --- | --- | --- | --- |
| get | 2.010 + 1.000 | 12,329 | 53,084 | 2.220 + 1.000 | 13,189 | 39,219 |
| point, with proof | 2.010 + 1.000 | 12,329 | 161,792 | 2.220 + 1.000 | 13,189 | 149,770 |
| range of 100 | 2.010 + 13.575 | 63,836 | 119,419 | 2.220 + 16.040 | 74,793 | 103,322 |
| 100 keys | 202.370 + 99.970 | 1,238,385 | 3,579,986 | 223.415 + 99.960 | 1,324,544 | 2,237,112 |
| the open before each read | 588 spine pages and 1 flat leaf | 2,412,544 | | 564 and 1 | 2,314,240 | |

The reference state:

| | fresh: spine + value pages | bytes | RocksDB's bytes | aged: spine + value pages | bytes | RocksDB's bytes |
| --- | --- | --- | --- | --- | --- | --- |
| get | 2.040 + 1.000 | 12,452 | 26,030 | 2.180 + 1.000 | 13,025 | 33,198 |
| point, with proof | 2.040 + 1.000 | 12,452 | 154,460 | 2.180 + 1.000 | 13,025 | 135,741 |
| range of 100 | 2.040 + 13.575 | 63,959 | 102,113 | 2.180 + 16.040 | 74,629 | 105,615 |
| 100 keys | 204.745 + 99.970 | 1,248,113 | 1,365,729 | 211.975 + 99.960 | 1,277,686 | 2,028,728 |
| the open before each read | 532 spine pages and 1 flat leaf | 2,183,168 | | 529 and 1 | 2,170,880 | |

The proofs of the aged stores are not those of the RocksDB store, in
either state; their costs are. `v2_age` writes with the driver of
`lignin_testkit::maker::drive`, which keeps the trees in Merk's shape and
the values as GroveDB writes them, and makes no hash. A proof of an aged
store reads the pages and is charged the cost of a proof of a grove that
took the steps, and its hashes are not that grove's. The gets, the ranges
and the hundred keys of the aged stores answer as the RocksDB store does.

**A range.** A range of 100 documents reads the spine pages of its start
key's way and the value pages of its rows, and no record of a row: the
entry of a value page holds the key, the value and the length of Merk's
record (Q21). On the fresh store the hundred rows lie in 13.3 value pages,
eight documents a page between the first page and the last. Before the
rows were read from the value pages the same range read 7.3 spine pages,
5.3 of them for the records of its rows, and 85,688 bytes on the
two-property store.

On the aged stores the hundred rows lie in 15.7 value pages: 12.6 with
six or more of them, 2.5 with three to five, 0.3 with two and 0.3 with
one. The pages between the first and the last of a range hold three of
its rows or more each.

The range also reads the row behind its hundredth, which adds 0.260 value
pages a range on the fresh stores and 0.315 on the aged ones. That row is
read for the answer and not for the cost. The loop of Merk's path moves
its cursor from the last row it takes and fails the range where the
storage cannot make the move; the reader reads the row, so that such a
range is passed on and fails as through Merk
(`a_range_reads_the_row_behind_its_last_and_is_passed_on_where_that_row_cannot_be_read`,
in GroveDB's tests of the reader). The hundred rows alone are 15.325
pages on the fresh two-property store (62,771 bytes) and 17.945 on the
aged one (73,503 bytes).

**The open.** The open's bytes in the tables are those of the kept top
and of the leaf of the flat tree that holds the root Merk's entry. The
process read more for an open: 3.47 to 3.49 MB on the fresh two-property
store and 3.08 MB on the fresh reference store, 3.57 to 3.58 MB and
3.23 to 3.24 MB on the aged ones. The manifest, the table and the free
map are in that and not in the images.

An open also reads the journal of every write-back since the last base
(`v2-store.md`, RC1). The aging made ten thousand write-backs and no
base. The journal of the aged two-property store was 996 MB: an open of
that store read 999 MB and the process held 4.5 GB, where an open of the
copy with one base read 3.58 MB and the process held 42 MB. The base
moved no page of a node or of a value: the range of 100 read the same
18.260 pages on both, with the same answers. Nothing but the tests and
the crash campaign calls `Store::base` (W10); a caller that makes
write-backs bounds the journal by calling it.

### The stack of a walk

Three walks call themselves once for each record on their way: the walk
through the spine, the walk of a proof and the walk of an aggregate's
proof. Bytes of stack between the call of the walk and its lowest call,
257 records deep (Q25), on a thread with a stack of 2 MiB, on Linux on
x86-64:

| | a debug build | a release build |
| --- | --- | --- |
| the walk of a proof, in either order | 1,624,216 | 415,151 |
| the walk of an aggregate's proof | 791,992 | 267,487 |
| the walk through the spine | 1,098,552 | 308,935 |

The tests that print them hold that a release build leaves half of that
stack to the callers of a walk, and a debug build an eighth. The two
walks of proofs were measured on a lower half that is one way down and
keeps no page, so the frames are theirs and not those of a lower half.
The figures are of one build of each kind, by rustc 1.101.0. What a
compiler puts into a frame moves them: rustc 1.99.1 gives the same but
for the two walks of proofs in a release build, which take 468,574 and
222,286 bytes there. The tests hold the room that is left, not the
figures.

## 9. Code and tests

The tests are in `lignin-testkit/tests/v2_reader.rs` unless a file is
named. Those of Q1 to Q16 and of Q21 to Q24 read through the lower half
alone, on a store in memory that the bulk builder made from a grove on
RocksDB; the six of the join read through a grove on LigninDB with a view
joined.

| Rule | Code | Tests |
| --- | --- | --- |
| Q1 | `Spine::reads_one_state` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` |
| Q2 | `Spine::base`, `base_root_key`, `namespace`, `row_from` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`, `a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on`, `a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on` (prefixes on both sides of a namespace) |
| Q3 | `Spine::hosted` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (a Merk of many pages, a small one, one with no node, a tree that sums) |
| Q4, Q7 | `Spine::find`, `record`, `values`, `visit_from`, `seam::Row` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (by key, by place, walks in both orders and over parts; the length that each row states against its record's, and none for the row past the end); on today's lower halves `merk/src/store/lignin/tests/reader.rs` |
| Q5, Q6 | `Spine::turn_to`, `pin_of`, `visit_child` | `a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk` (the walk through the spine, of a Merk that holds one value in its record) |
| Q8 | `SpineNode` | `a_record_that_is_handed_out_keeps_its_size` |
| Q9, Q11 | `Spine::value_of`, `whole`, `gather` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (values in records, in value pages, in long pages) |
| Q10 | `merk_len_of`, the entry's length in `Spine::rows_of_value_pages` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`; the costs that the three tests of the reads against Merk's path hold equal (below) |
| Q12 | `Spine::hash`, `kv_hash` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (every key against Merk's function, keys of 127, 128 and 255 bytes, the grove's root hash) |
| Q13 | `SpineNode::feature`, `child_aggregate` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it`, `an_element_of_every_kind_is_read_from_the_pages_of_the_new_store_as_through_merk` |
| Q14 | `Spine::node`, `value_of`, `rows_of_value_pages` | `a_page_of_another_kind_and_a_value_page_of_other_nodes_fail_the_read`; `a_walk_from_the_value_pages_fails_at_what_a_merk_of_its_own_pages_cannot_hold` (a page out of the order of the keys; an entry with no length under a key with no node; with the host's record made to say so of a Merk that is none such, a value in its record and a value in a shared page) |
| Q15 | `Spine::base`, `none_at`, `find`, `keys` | `a_root_merk_with_no_node_is_read_and_a_store_with_none_is_passed_on`, `a_miss_and_a_walk_in_a_merk_with_a_record_that_no_node_links_are_passed_on`, `a_namespace_that_no_element_hosts_and_a_root_tree_of_flat_records_are_passed_on` |
| Q16 | `Spine::beside`, `Spine::beyond`, `lignin_tree::fringe::Beyond::answer` | in `lignin-testkit/tests/v2_fringe.rs`: `what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it`, `a_cursor_of_the_reader_is_answered_by_the_prefix_that_it_makes_when_asked` (the prefix is made once a question, and a maker that fails fails it), `the_marks_of_flat_drops_count_beside_a_subtree_each_as_one_record`; here `a_descending_range_from_past_the_last_key_answers_as_rocksdb_s_cursor_steps` (every tree of a grove, on every grove version: no row in the tree whose prefix is the last of its line and the rows of the range in every other, as RocksDB answers, with the answers and the costs of Merk's path; this holds the prefix that the upper half makes) and `the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk` (its reads of a cursor that left its keys are answered, with the answers and the costs of Merk's path; none of them is of a subtree at the end of its line, so they do not hold the prefix); in `lignin-tree`, `a_count_is_answered_from_the_rows_or_left_to_the_records` (the rule by its cases) |
| Q17, Q18 | `LigninEngine::read_from_epoch`, `joined_to` | `a_view_is_read_by_a_snapshot_of_the_commit_it_holds_and_by_no_other_read` (with no transaction, in a snapshot, in a write transaction and a scope of it, by a proof, with the reader off, after a later commit), `a_snapshot_on_the_writer_that_keeps_nothing_is_given_no_joined_view`, `reads_beside_a_view_that_is_joined_and_taken_away_are_each_of_one_store` (a run of reads beside a thread that joins a view and takes it away; how the two overlap is not held) |
| Q19, Q20 | `Joined`, `SpineBase` | `the_reads_of_the_corpus_are_answered_from_the_pages_of_the_new_store_as_through_merk` |
| Q21 | `SpineMerk::rows_from_value_pages`, `Spine::values`, `rows_of_value_pages`, `first_of`, `value_pin` | `a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk` (the spine pages of a walk are those of a read of its first key, each value page is asked for once, the same pages in both orders, a hundred rows), `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (a Merk with a value that is longer than a page among its own pages), `a_range_of_a_merk_with_value_pages_of_its_own_is_charged_as_through_merk`, `a_walk_from_the_value_pages_fails_at_what_a_merk_of_its_own_pages_cannot_hold` (a span with no node of the Merk, in both orders) |
| Q22 | `Spine::page_before` | `a_walk_goes_back_through_value_pages_whose_hints_do_not_hold` (a page that states none, the page before the page before, pages of the Merk further back and further on, a page of another kind, a number with no page); `a_page_is_asked_for_once_on_the_way_of_a_read_and_once_in_a_walk` (the read of the spine at the Merk's first page) |
| Q23 | `Spine::under` | `a_grove_is_read_through_the_lower_half_as_the_grove_on_rocksdb_has_it` (a value of 70,000 bytes among a Merk's own pages: the spine is asked for the way to it and for no other row), `a_range_of_a_merk_with_value_pages_of_its_own_is_charged_as_through_merk` |
| Q25 | `lignin_format::v2::spine::DEEPEST`; `Spine::under`, `first_of`, `visit_from`, `row_from`; `reader::prove`, `reader::prove_aggregate` | `no_walk_goes_deeper_than_a_merk_is_and_links_that_lead_in_a_round_fail_the_read` (a Merk built by hand, one way down, the link of its root stating 255 for what hangs under its child: 257 records deep by key and through the spine in both orders, on a thread of 2 MiB; 258 fail the walks; rounds of 2, 40 and 257 nodes, in one page and through several, fail the read by key, the walks and the search of a first row; a record that names its own slot, in an image made by hand, fails the read by key and the walks; each walk that fails went as deep as the sound one and no deeper; two branches of the flat tree that name each other fail the read); in `merk/src/store/lignin/tests/reader.rs` `the_walks_of_proofs_go_as_deep_as_a_merk_is_and_fail_the_read_on_a_round` (a proof in both orders and an aggregate's proof on a lower half that is one way down: 257 deep on a thread of 2 MiB; 258, and rounds of 1, 2, 7 and 257 nodes, fail the read, as deep as the sound walk and no deeper); in `lignin-format`, `a_search_ends_in_a_page_whose_links_go_round` (the search inside a page); in `lignin-tree`, `links_to_the_right_that_lead_deeper_than_a_merk_is_are_refused` (the maker's walk) and `a_way_that_is_longer_than_any_tree_is_refused` (the cursor) |
| Q24 | `LeftAt`, `SpineKeys`, `Spine::rows_of_value_pages` | `a_range_that_is_read_in_passes_goes_on_where_the_pass_before_ended` (passes of 8, 32 and 128 rows in both orders; a pass that ends on the last row of a value page and on the last row of the Merk, in both orders; the place dropped at another key, at another epoch and at another image of its page, and held where the lower half let go of the page) |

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
  way; the reader answered 227,074 reads and passed on 2,396 by seven
  rules. None of them is a rule of the lower half's own (`NO_BASE`,
  `NOT_HOSTED`, `UNLINKED`), and the reads of a cursor that left the keys
  of its Merk are among those it answered (Q16).
- `an_element_of_every_kind_is_read_from_the_pages_of_the_new_store_as_through_merk`:
  an element of every kind that a grove version takes, read and read
  through, and the keys of each tree in both orders, as stored, with
  references followed and with their proof, on every grove version. The
  reader on today's pages is held to the same answers.
- `a_range_of_a_merk_with_value_pages_of_its_own_is_charged_as_through_merk`:
  a Merk whose rows are read from its value pages, on every grove
  version: the whole of it in both orders, as stored, with references
  followed and with its proof, and five parts of it under limits and
  offsets. Among its values are one that is longer than a page, one of
  60,000 bytes whose entry states the length of Merk's record, and one of
  70,000 whose entry does not. No read is passed on.

**The store's side.** `lignin-store`: a view of the background
(`a_view_of_the_background_takes_no_frame_of_the_pool`,
`a_background_view_beside_a_reader_changes_nothing_of_a_small_pool`), the
count by kind (`a_small_pool_evicts_and_a_pin_keeps_its_image`,
`the_images_read_from_a_file_are_counted_under_every_kind_that_the_format_has`).
`lignin-io`: the hint changes no byte and no length through a handle of
each mode (`a_hint_of_a_read_changes_nothing`, in the conformance suite of
every file layer).

## 10. The walk over the namespaces

A state of the store has no list of its subtrees. What it has: each
record says what hangs from it (`v2-spine-page.md`, 2.5), and a namespace
that holds flat records, or whose Merk no element hosts, has an entry
among the namespaces (`v2-flat-page.md`, 8.1). Whoever needs every subtree
of a state with its prefix reads both, by the rules of this section.

The lower half's part is the trait `reader::Hosts` beside `Lower`
(`seam.rs`), which `Spine` has. The walk is `reader::hosts::Walk`. It is
said in the terms of the seam and names nothing of a store, so a lower
half can make it as well as an upper half. The one thing it cannot make
is handed to it (`reader::Names`): the prefixes of the subtrees of an
element that hosts more than one, which the engine of a grove alone
names (`grovedb::engine::lignin::reader::hosts::GroveNames`).

- **Q26. A record says what hangs from it, and no prefix**
  (`Hosts::hangs`): nothing; a subtree under an element that is no tree;
  or the Merks that its element hosts, by position, each with its
  generation, its tree type, whether it has a node and whether it holds a
  record that no node links. A prefix is the hash of a whole path, so the
  walk carries the path and makes each prefix where it comes to the host.
  The Merk at the first position has the prefix of its host's path. Where
  a record hosts more than one Merk, the walk reads the element, which
  names the others by their axes. It reads no other value.
- **Q27. The hosts of a Merk are found by reading its records**
  (`Hosts::next_host`): in the order of the keys, from behind a key on,
  with no value read. No record says which of the records below it are
  hosts, so a Merk is read whole: one of a million items with three trees
  among them costs the pages of a million records. The search ends at a
  host, at the end of the Merk, or behind the last of a count of records
  that its caller gives.
- **Q28. The entries among the namespaces are shown in the order of their
  prefixes** (`Hosts::entries`), each with its generation, the columns
  that hold flat records of it, the word on records that no node links,
  and its Merk where no element hosts it. One entry is read by its prefix
  (`Hosts::entry`). A pass ends behind a count of entries, never between
  two entries of one prefix, and the next goes on behind the last prefix
  that was shown.
- **Q29. The walk goes depth first, the hosts of a Merk in the order of
  their keys.** At a host it shows every Merk that hangs there, by
  position, with its prefix and the generations of the subtrees above it,
  the topmost first. Then it goes down into each that has a node, the
  first position first, before it goes on to the next host. A Merk at a
  later position is walked with the path of its host. A subtree under an
  element that is no tree is found by the entry of its namespace. The
  walk shows neither its root nor what no host leads to: a Merk that no
  element hosts and a namespace of flat records alone are among the
  entries (Q28).
- **Q30. A walk is made in pieces, and a piece ends at a place.** A piece
  reads at most a count of records. Its place is the keys of the hosts on
  the way down from the root of the walk, each with the position that was
  gone into, and the key that the walk is behind in the deepest Merk
  (`Walk::place`). A walk begins at a place under any lower half
  (`Walk::at`): it reads the way down by key, one read for each host.
  Where a key of the way holds no record, or nothing hangs at its
  position, the walk goes on behind that key in the Merk above. On one
  state the pieces show what one walk shows. What they show together
  where records changed between two of them is no rule of this document.
- **Q31. A walk begins at any Merk whose path is known** (`Root`), with
  the generations above it as its caller gives them. The path is needed
  for the prefixes and a prefix does not do instead: the prefixes below a
  Merk are hashes of paths that begin with its own. A walk from a root
  whose path is not known, as a drop record names one (`v2-flat-page.md`,
  8.4), still gives the generations of the Merks below it, and the
  prefixes are found by those: every namespace that holds a flat record
  has an entry among the namespaces (`v2-flat-page.md`, 8.1, E2, E9),
  whose key holds its prefix and its generation, so one pass over the
  entries finds the prefixes of the generations that the walk gave.
- **Q32. The walk has no bound of depth, and hosts that lead in a round
  fail it** (`hosts::ROUND`). A generation is given to one subtree and
  never to another, so no way down a grove holds one twice, however deep
  the grove is; a way that does is of hosts that lead in a round, and the
  walk fails there (`Stop::Failed`, as in Q14). So no store that a writer
  can make is refused for its depth. The generations that the root of a
  walk is given with (Q31) are of its way: a host below that names one of
  them fails the walk, and so does a root that is given with one twice.
  The way is kept in memory, a key and a few words for each tree on it.
  A record that hosts more Merks than its element has subtrees fails the
  walk too, and so does whatever fails the read of a record (Q14, Q25).

The tests are in `lignin-testkit/tests/v2_hosts.rs`, on a store in memory
that the bulk builder made from a grove on RocksDB. The test of the
corpus walks every grove of it and holds the walk against the grove on
RocksDB. What else the tables of this section and of sections 11 and 13
name it for, it holds of the groves that it holds whole: one in eight,
drawn from a seed, in a run that is told nothing, and every grove in the
night's run (`ci.md`, "Nightly").

| Rule | Code | Tests |
| --- | --- | --- |
| Q26 | `Spine::hangs`, `hosts::below` | `a_walk_shows_every_subtree_with_its_prefix_and_the_generations_above_it` (the subtrees, prefixes and order against the grove on RocksDB, read along the links of its Merks; the generations against the hosts' records as the maker's check walk reads them; trees four deep, a tree with no node, a tree of flat records, an indexed tree with three secondaries, a key of 255 bytes; the walk asks for every spine page of the store and for no other page), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` |
| Q27 | `Spine::next_host` | `a_walk_in_pieces_shows_what_a_walk_in_one_shows` (pieces of 0 to 301 records: the same Merks, and each record read once), `the_search_for_hosts_goes_as_deep_as_a_merk_is_and_keeps_its_way_off_the_stack` (a Merk built by hand, one way down: 257 deep whole and in pieces, on a thread of 512 KiB, with a host at its end; 258, and rounds of 2, 40 and 257 nodes, fail the walk, in one piece and in pieces) |
| Q28 | `Spine::entries`, `Spine::entry`, `lignin_tree::flat_rows::FlatRows` | `a_walk_shows_every_subtree_with_its_prefix_and_the_generations_above_it` (against the rows of the flat tree as the maker's check walk reads them; passes of 0 to one more than there are entries), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` |
| Q29 | `Walk::piece` | the two tests of Q26 |
| Q30 | `Walk::place`, `Walk::at` | `a_walk_in_pieces_shows_what_a_walk_in_one_shows` (each piece under a lower half of its own), `a_walk_from_a_place_whose_keys_are_gone_goes_on_behind_them` (a key with no record, a key of an item, a position with nothing at it or behind it, a later position of a host), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` (pieces of 1 and of 64, in the groves held whole) |
| Q31 | `Root`, `Root::base` | `a_walk_begins_at_a_merk_that_its_caller_names` (a Merk two trees down, whole, in pieces and from places; with its own generation alone; a Merk with no host in it, and one at a later position) |
| Q32 | `Walk::new`, `Walk::enter`, `Walk::leave`, `hosts::below` | `a_grove_of_any_depth_is_walked_and_hosts_that_lead_in_a_round_fail_by_their_generation` (a chain of 5,000 trees below one another, built by hand, walked whole and in pieces; with its last tree hosting its first, the walk fails when it comes to that one again), `hosts_that_lead_in_a_round_and_a_record_of_more_merks_than_its_element_fail_the_walk` (a round through the root Merk; a walk begun at a Merk below the base, given with a generation above it that a host below names; a root given with one generation twice, whole and from a place) |

## 11. What lies beside a subtree

The rule is Q16. This section says where the fringe that it reads comes
from, and how records are counted where the fringe does not answer. The
fringe and the rule that answers from it are `lignin_tree::fringe`; the
lower half's part is `Spine::beyond`, which takes any line that has a
fringe, and `reader::walked`.

- **Q33. The lines that have a fringe are data, aux and meta.** A node of
  a Merk and a flat record of the data column are records of the data
  line, and a record that no node links is such a flat record
  (`v2-flat-page.md`, 8.1). The roots column has no fringe: no reader of
  either engine steps along that line from no key, since neither engine
  has a cursor of the roots keyspace (`flat-store.md`, "A step from no
  key"). A count that is asked on it fails the read.
- **Q34. The fringe is read from the rows of the state. One in memory is
  for tests, and for a store that lost its rows.** A state keeps the
  fringe of an end where it has the bound of that end
  (`v2-flat-page.md`, 8.3), and then the rows are read, whatever their
  count. A store that a node runs on has them: whoever makes a store
  writes them (Q36). For a state with none, the lower half makes a fringe
  of the whole state at the first question (`walked::fringe`): from one
  pass over the entries among the namespaces, which gives the outermost
  prefixes of each line and end that the entries name, and no more of
  them than a fringe keeps, or one of each end where it keeps none; then
  from the walk over the hosts (section 10), which says each Merk with
  the generations above it and whether it has a node; and what no host
  led to, the root Merk and a Merk that no element hosts, with no
  generation above it. That first
  question costs a walk inside a read: every page of the spine, which was
  seconds on the states of section 12. The fringe is kept with what the
  lower halves of one state share (`SpineBase`), and nothing else of the
  walk is kept. A lower half that shares nothing keeps none and counts
  the records for each question (Q35), so the lower half itself holds
  nothing for a fringe, and a read that asks none pays nothing for one.
  How many prefixes an end keeps is said by whoever makes the store or
  joins the view: the fringe has no length of its own. Rows and a fringe
  in memory are asked by one rule (`Beyond::answer`).
- **Q35. Where the rows do not answer, the records are counted**
  (`Spine::records_beyond`), up to the count that is asked and no
  further: the marks; the flat records of each namespace beyond the
  subtree, under the generation that its entry names; the nodes of each
  Merk there that no element hosts; and on the data line the nodes of
  each Merk there that the walk over the hosts comes to. A flat record
  under another generation than the entry of its prefix names is not
  counted: the records of a namespace that was dropped stay until the
  drain removes them, and are one mark on the line. This is the slow way,
  and it is right: where the count is not reached before, it reads every
  record of every Merk.
- **Q36. The rows of a fringe are made by one function**
  (`Fringe::see`, `Fringe::rows`), for whoever makes a store: it is told
  each namespace once, with the generations of the namespaces above it
  from the top down and the lines that hold a record of it, keeps the
  outermost of each end, as many as its maker says, and gives the rows
  in the order of their keys.
  The bound of an end is among them also where the line has no record,
  since a state that keeps a fringe is known by its bounds. A fringe
  that keeps every prefix of its line has its bound at the far end. One
  that keeps none of a line that has records, a fringe of no length, has
  it at the end itself, where no prefix lies beyond: it answers for no
  other subtree, and every count there is left to the records (Q35).
  The feeder of the test kit says each subtree to it where it comes to
  it, and writes the rows with the other rows of the flat tree
  (`lignin_testkit::maker::feed`), with the length that its caller
  gives. The example `v2_bulk` gives 4,096 unless it is told otherwise,
  and a caller that gives none makes a store with no such rows. A
  migration into a store of pages says each subtree to it as well
  (`lignin-tools/src/migrate/page_store.rs`): a Merk with no row of its
  own where its walk of the source leaves it, and every other subtree
  with its rows, with the length that the command gives, which is 4,096.
  Its check holds the rows of the made store to those that a walk of
  the store's pages makes for that length (`page_check`).

What this lower half does not hold, since no store that it reads has
them yet: a mark that a drop wrote, and a fringe that commits kept. The
marks are held on rows that a test writes. A transaction's own writes
are no matter of a lower half on one state of the pages.

**What a read pays that asks no count.** No code on the way of a get, of
a point query or of a proof changed with this count; the rows of a range
keep the path of their subtree, for the maker of the prefix. Instructions
of user space a read, warm, on the store of the reference state of
section 8 (211,067 pages), by the driver of that section, on a virtual
machine with eight cores of a Xeon E5-2696 v4 (Linux 6.8, rustc 1.101.0):
two builds, of the commit before this count and of the one with it, three
rounds each, which differed by less than one instruction.

| row | reads before the counted ones, counted reads | before | after | |
| --- | --- | --- | --- | --- |
| get | 2,000, 3,000 | 26,132.6 | 26,240.1 | +107.5 |
| point | 2,000, 3,000 | 27,457.6 | 27,462.1 | +4.5 |
| point, with proof | 2,000, 3,000 | 171,433.8 | 171,454.7 | +20.9 |
| range | 300, 300 | 280,290.1 | 280,312.3 | +22.2 |
| range, with proof | 300, 300 | 799,179.3 | 797,766.9 | -1,412.4 |

The two builds differ in more than the lines of the commit: 117 functions
of the reader and of the store have another size in the one than in the
other, among them functions that the commit does not touch, since the
compiler lays a crate out anew when new code in it can be reached. And a
window of 3,000 reads can move by some hundred instructions a read with
the length of the name of a path. The get again, one run a line, on the
store of the rows and on copies of it:

| reads before the counted ones, counted reads | the store that is joined | before | after | |
| --- | --- | --- | --- | --- |
| 2,000, 3,000 | the store of the rows | 26,132.6 | 26,240.1 | +107.5 |
| 2,000, 3,000 | a copy under a name of the same length | 26,132.6 | 26,240.1 | +107.5 |
| 2,000, 3,000 | a copy under a name five characters longer | 26,235.5 | 26,239.6 | +4.1 |
| 2,000, 30,000 | the store of the rows | 24,007.2 | 24,004.4 | -2.8 |
| 2,000, 30,000 | the copy under the longer name | 24,004.4 | 24,007.4 | +3.0 |
| 2,000, 200,000 | the store of the rows | 22,361.8 | 22,361.9 | +0.1 |
| 2,000, 200,000 | the copy under the longer name | 22,361.9 | 22,361.4 | -0.5 |

So the 107.5 instructions of the get's short row go with the length of
a name and with the window, and not with the count: under the longer
name the same window differs by 4.1, and at 30,000 and at 200,000
counted reads the two builds differ by between -2.8 and +3.0
instructions a read, in either direction. The rows of the first table
are of their short windows, and a sitting with the windows of the
second makes the others.

**The counts are held to RocksDB in two ways.** The first is the
records that the cursor of each subtree passes under its own prefix,
summed by hand over the prefixes beyond. The second is RocksDB's own
cursor, stepped off the keys of a subtree. The cursor that the storage
gives a subtree is the iterator of the whole column, which shows a
record of another subtree as no record (`flat-store.md`, "A step from no
key"). Stepped off the keys of its subtree it passes whatever lies
there, the records under a prefix that no element leads to among them,
and once it has stepped past the end of its column it takes no further
step. So it comes back to the key it began at, after a number of steps
out and as many back, exactly where that many records lie beyond
(`v2_grove::stepped`). It has a key to begin at only where the subtree
has a record on the line.

The tests of the lower half are in `lignin-testkit/tests/v2_fringe.rs`,
on a store in memory that the bulk builder made from a grove on RocksDB;
those of the fringe itself are in `lignin-tree/src/fringe/tests.rs`.

| Rule | Code | Tests |
| --- | --- | --- |
| Q33 | `lignin_tree::fringe::LINES`, `OnLines::of` | `the_lines_of_a_namespace_are_those_of_its_columns_and_of_its_merk`; `what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it` (the data line and the aux line against RocksDB's cursors of the two columns; a count on the roots column fails) |
| Q34 | `fringe::beyond_in_rows`, `fringe::marks_beyond`, `walked::fringe`, `Spine::in_memory` | `what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it` (every subtree, the root Merk, prefixes beside each and prefixes of no subtree, both sides, counts from 0 to all; a fringe of 4,096, of 4 and of 1, in memory and as rows; the outermost prefixes of each end; a count of one asks for no page of the spine); `a_fringe_in_memory_is_made_once_for_the_lower_halves_that_share_a_state`; in `lignin-tree`: `a_fringe_keeps_the_outermost_prefixes_of_each_end_and_says_what_lies_beyond_one`, `a_namespace_said_again_is_kept_once_and_as_it_was_said_last`, `the_marks_of_a_line_are_counted_beyond_a_prefix_each_once`, `rows_with_no_bound_hold_no_fringe_and_a_bound_that_is_no_prefix_fails_the_read`; against RocksDB's own cursor: `rocksdb_s_own_cursor_stepped_off_a_subtree_passes_what_is_counted` (each end of every subtree with a record on a line: what the cursor passes is what was summed by hand, and the lower half answers it up to every count), `a_record_that_no_element_leads_to_is_passed_by_rocksdb_s_cursor_and_counted_by_no_page` (two records written beside the grove, each under a prefix of its own: RocksDB's cursor passes them with the grove's, the lower half counts the grove's, and the two differ exactly where one of the two records lies within the count; section 14), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` (each grove of the corpus that is held whole, with the rows of a fringe of four: both lines and both ends of every subtree up to counts of 1 and 2; of the root Merk, the first two subtrees and eight more that are drawn from the seed, or one in eight of all where every grove is held whole, also up to 5 and to all, which read the records, and with the cursor stepped off each end) |
| Q35 | `Spine::records_beyond`, `Spine::nodes_of` | `what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it` (a count past a fringe of 4 and of 1, which asks for pages of the spine), `the_marks_of_flat_drops_count_beside_a_subtree_each_as_one_record` (four marks on the data line and one on the aux line, among the records of three subtrees and the root Merk, each record by its name) |
| Q36 | `Fringe::see`, `Fringe::rows` | `a_fringe_keeps_the_outermost_prefixes_of_each_end_and_says_what_lies_beyond_one` (every row is a row of the format, each end has its bound, the generations read back); `what_lies_beside_a_subtree_is_counted_as_rocksdb_s_cursor_passes_it` (the rows that the feeder writes at the making are those that the walk makes of the store, for 4,096, four and one prefixes an end, and the counts are asked of the feeder's store too), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` (the same rows in each grove of the corpus that is held whole); the reads of the corpus (section 9) are answered from stores with the rows of a fringe of four; `a_migration_writes_the_rows_of_the_fringe_as_every_maker_of_a_store_does` (`lignin-testkit/tests/migrate_pages.rs`: a migration told 4,096, two and no prefixes an end writes the rows that a walk of its store makes, which are to the byte the rows that the feeder writes for the same grove, and the counts beside a subtree are those of the feeder's store; a store that a run left with another length is not named) |

## 12. The walk, measured

Counts and times of the walk over the hosts (section 10) on stores of
pages that the bulk builder made (`v2_bulk` at a fill of 90%) from kept
states of two chains, a smaller and a larger. They are of the test kit's
example `v2_hosts`, a release build by rustc 1.101.0, on a virtual
machine of 8 cores (Xeon E5-2696 v4, Linux 6.8 on x86-64, ext4) with
nothing beside the runs. Each state has three runs, each on a fresh copy
of its store, with the system's caches dropped and a pool of 256 MiB.

| | The smaller state | The larger state |
| --- | --- | --- |
| pages of the store; of them spine pages | 25,530; 19,771 | 175,140; 65,171 |
| records that the walk read: the nodes of every Merk | 780,962 | 2,318,719 |
| Merks shown; of them with a node; at a later position of a host | 452,345; 333,435; 0 | 728,008; 680,197; 875 |
| segments of the longest path | 15 | 15 |
| images brought in by the first walk | 19,771 | 65,173 |
| the first walk, seconds | 10.6, 10.0, 9.1 | 26.3, 22.6, 13.6 |
| the walk again in the same process, seconds | 1.5, 1.5, 1.5 | 2.5, 2.4, 2.8 |
| the walk in pieces of 4,096 records, each under a lower half of its own from the place of the piece before: pieces; seconds | 191; 1.46, 1.42, 1.48 | 567; 2.41, 2.53, 2.58 |
| entries among the namespaces, one pass | 4 | 3 |

The counts are exact and were equal in the three runs. The times are of
that machine and of three runs each, and no pair against anything.

- **The walk reads every spine page of the store once, and no value
  page:** 77% of the pages of the smaller store and 37% of the larger.
  The two images more of the larger state are value pages of elements
  that host more than one Merk. With a pool of 16 MiB the first walk
  brought in 19,822 and 65,306 images, 51 and 133 pages twice.
- **Read from its files, the walk takes what the device takes:** between
  1,900 and 4,800 pages a second in these runs. Walked again in the same
  process the smaller state had every page in the pool; on the larger
  the pool held fewer pages than the spine has, and 7,181 images came in
  again from the system's cache.
- **The walk has no index of hosts.** It read 780,962 records to find
  452,345 hosts, and 2,318,719 to find 728,008 (Q27).
- **Pieces from places** read the same records and the same pages as one
  walk, and asked the store for a page 0.3% and 0.4% more often: each
  piece goes down again from the root Merk by key.

## 13. The Merks of a state by their prefixes

A reader that has a path goes down by the hosts on it (section 2). One
that has a prefix and no path cannot: a prefix is the hash of a path, and
the pages hold a prefix nowhere but in the keys of the flat tree. An open
by prefix has nothing else, and so has whoever gives the pages of a
subtree back by its prefix.

- **Q37. The Merks of a state by their prefixes are made by one pass over
  the entries among the namespaces and one walk over every host**
  (`walked::by_prefix`): each Merk that no element hosts, as its entry
  names it, which the root Merk is, a subtree under an element that is
  no tree, and the namespace of the pending-drop records, which every
  store has and whose entry names a Merk with no node; and each that an
  element hosts, as the walk shows it with the prefix of its subtree
  (section 10). They are held in the order of
  the prefixes, and a Merk is found by a search among them. Of a Merk
  they hold what its host's record or its entry says: its name on the
  pages, its generation, its tree type, whether it has a node, and
  whether it holds a record that no node links. Two Merks under one
  prefix fail the making by name. A Merk that hangs below one which no
  host leads to and which is not the root Merk is not among them: no
  path is known that leads there. They are of one state and good for no
  other, since a commit moves the root of a Merk.
- **Q38. An open by prefix asks the entry of the namespace, and the Merks
  by their prefixes only where that names no Merk** (`Spine::by_prefix`).
  A Merk that no element hosts is named by its entry, which is one read
  by key (`v2-flat-page.md`, 8.1), and no walk is made for it. For any
  other the Merks by their prefixes are made at the first such question,
  at the cost of one walk (section 12), and kept with what the lower
  halves of the state share (`SpineBase`, Q20): they are held as long
  as the view of that state is, and let go with it. A lower half that
  shares nothing makes them for the one question and lets them go. No
  read that the reader answers asks by a prefix (section 2), so no read
  of a grove makes them.

**Their bytes.** On x86-64 a Merk takes 56 bytes: the 32 of its prefix,
and what its host's record or its entry says of it. On the stores of
section 12, by the same example:

| | The smaller state | The larger state |
| --- | --- | --- |
| Merks by their prefixes: the Merks that the walk shows, the root Merk and the namespace of the pending-drop records | 452,347 | 728,010 |
| bytes that they hold | 25,331,432 | 40,768,560 |

Making them costs the walk of section 12 and a sort. They are not
bounded as a fringe is: they grow with the subtrees of the state.

The tests are in `lignin-testkit/tests/v2_hosts.rs`.

| Rule | Code | Tests |
| --- | --- | --- |
| Q37 | `walked::by_prefix`, `ByPrefix::get` | `the_merks_of_a_state_are_found_by_their_prefixes` (every subtree of the grove, the root Merk and the namespace of the pending-drop records, each once and in the order of the prefixes; the nodes of each, with their values, against the Merk that RocksDB has under the prefix; no Merk under a prefix beside one; names that give two Merks one prefix fail the making), `the_groves_of_the_corpus_are_walked_as_rocksdb_has_them` (every Merk that the walk comes to, the root Merk and the namespace of the pending-drop records, in each grove that is held whole), `a_subtree_under_an_element_that_is_no_tree_is_walked_and_found_by_its_entry` (a record that says a subtree is under it and an entry that names the Merk: the walk shows it and goes down into it, and it is held once) |
| Q38 | `Spine::by_prefix` | `the_merks_of_a_state_are_found_by_their_prefixes` (the root Merk with no page of a Merk asked for; a Merk that an element hosts with every spine page asked for once, and every prefix after it under another lower half of the state with none; a lower half that shares nothing walks for each question), `a_subtree_under_an_element_that_is_no_tree_is_walked_and_found_by_its_entry` (found by its entry, with no walk) |

## 14. What lies beside a subtree, on two large states

The test kit's example `v2_beside` feeds a grove on RocksDB to the bulk
builder with the rows of a fringe, and holds what the lower half counts
beside every subtree to RocksDB in the two ways of section 11: to the
records that the cursor of each subtree passes under its own prefix,
summed over the prefixes beyond, and to RocksDB's own cursor stepped off
the keys of a subtree and back. The cursor has a key to begin at only
where the subtree has a record on the line. Of such a subtree, wherever
the pages hold fewer records beyond it than the largest count that is
asked, the count as RocksDB has it is searched, by round trips of the
cursor up to that count; for every 64th subtree otherwise the cursor is
stepped that count once. The counts of a subtree with no record on the
line are held to the records by their prefixes alone.

**Records that no element leads to.** A database on RocksDB can hold
records under a prefix that no element leads to: what is left of trees
that are gone. RocksDB's cursor passes them where it is stepped off a
subtree. A store of pages holds the records of the grove: a migration
leaves the others behind unless it is told to carry them, and its survey
names their prefixes (`operator/migration.md`, "Survey the source"). The
example takes those names (`--named`) and counts their records with the
others as RocksDB's. A count that differs by them is one that they
touch: it is counted apart and named on a line of its own, with the path
of its subtree, the line, the end, the count, the store's answer and
RocksDB's, and it is no failure. Any other difference fails the run.

It was run on the kept states of section 12 with every name that the
survey gives, each end of a line keeping 4,096 prefixes, for every
subtree and the root Merk, both lines, both ends, and counts of 1, 2, 3,
7, 50 and 400: a release build by rustc 1.101.0 on the machine of
section 12, with other work beside it.

| | The smaller state | The larger state |
| --- | --- | --- |
| subtrees, the root Merk among them | 452,346 | 728,009 |
| rows of the fringe; bytes of their keys and values | 8,200; 570,070 | 8,200; 595,060 |
| pages of the store with those rows; with none (section 12) | 25,689; 25,530 | 175,304; 175,140 |
| the data line: prefixes of the grove with a record; records | 333,438; 784,121 | 680,199; 2,322,819 |
| the aux line: prefixes of the grove with a record; records | 1; 3,029 | 1; 440 |
| prefixes that no element leads to; their records, all on the data line | 1,556; 1,556 | 2,119; 2,119 |
| counts asked on the data line; of them counted from the records; not the records under the grove's prefixes | 5,428,152; 1,213; 0 | 8,736,108; 977; 0 |
| counts asked on the aux line; not the records under the grove's prefixes | 5,428,152; 0 | 8,736,108; 0 |
| ends of subtrees on the data line at which RocksDB's count was searched; at which the cursor was stepped once | 292; 10,448 | 406; 21,339 |
| counts held to RocksDB's cursor on the data line; not the records under every prefix, the named ones with the others | 64,440; 0 | 130,470; 0 |
| counts that the named prefixes touch | 232 | 116 |

- **The rows are few.** Six bounds, 4,096 prefixes at each end of the
  data line, and the one prefix with aux records at both ends of its
  line: 159 and 164 pages more, 0.6% of the smaller store and 0.09% of
  the larger.
- **The rows answer all but the counts near an end.** A count is counted
  from the records where fewer prefixes than the count lie beyond the
  subtree and at least one does (Q16): 1,213 and 977 of the counts on
  the data line, those of subtrees that lie among the outermost 400
  prefixes of an end. Each of them reads the records of every Merk
  (Q35), which is the walk of section 12.
- **The store counts the records that it holds.** No count differs from
  the records under the prefixes of the grove, and none that was held to
  RocksDB's cursor differs from the records under every prefix. A
  database on RocksDB that kept records of trees that are gone counts
  those too, and so two databases on RocksDB differ, one of which was
  synced from a snapshot: a state sync finds a subtree by its element
  (`grovedb/src/replication`) and carries no record that no element
  leads to. The counts that such records touch here:

  | | The smaller state | The larger state |
  | --- | --- | --- |
  | touched counts; line; end; count | 232; data; behind the subtree; 400 | 116; data; before the subtree; 400 |
  | what the store answers there | 110 to 399 | 89 to 262 |
  | records more that lie there in RocksDB | 1 at 43 of them, 2 at 189 | 1 |
  | the prefixes that they are under | the two highest of the named | the lowest of the named |
  | of them at a subtree that has a record on the line, where the cursor passed that many | 171 | 110 |

  No count of 50 or fewer is touched on either state, at either end.
- **A read of a grove asks for one record, behind its subtree.** The one
  move of a query that asks is the step back of a descending range whose
  end is not included (`Range`, `RangeTo`, `RangeAfterTo`), where the
  seek to its end found no key of the subtree: it asks for one record
  behind the subtree (Q16; `grovedb-query`, `seek_for_iter`). Every
  other step of a query is from a key and asks nothing, so no call that
  GroveDB makes for a caller asks for a count above one: the counts of
  up to 400 here hold the rule of Q16, and are of no read. A read is
  touched where the grove has no record behind its subtree and RocksDB
  has one there that no element leads to. Neither of these states has
  such a subtree. A later state can have one. A store of pages then
  answers such a range as a database on RocksDB does that never had the
  record, with no row, where the database that kept it answers the rows
  of the range.
- **With a name left out, the run fails.** Run once more on the smaller
  state without the highest of its names, the example ended with a
  failure: 170 counts of RocksDB's cursor were not the records under the
  prefixes it was given.
- **A count past the rows of the aux line passes every entry beyond the
  subtree** (Q35). These states have four and three entries among the
  namespaces and one prefix with aux records: a count of two or more
  there passes those entries for each subtree that it is asked of. The
  pass is as long as the entries are many: each namespace that holds
  flat records has one, and so has each Merk that no element hosts.
