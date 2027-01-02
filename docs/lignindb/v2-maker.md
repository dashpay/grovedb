# LigninDB, the new store: the maker of its pages

The maker decides which records share a page. It is given nodes and gives
the page store images. This document defines, for the new store of the
LigninDB plan
([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052),
section "The redesign"):

- what the bulk builder is given (section 2)
- which records it puts into one spine page (section 3)
- where it puts values (section 4)
- the flat tree it builds from rows (section 5)
- what it holds in memory, and what a budget costs (section 6)
- what it asks of the page store (section 7)
- the walk that holds pages to what a reader relies on (section 8)
- the maker of one group, which makes of the changes of some commits and
  the pages below them the pages that changed: what it is given, how it
  restores the layout of the spine, where it puts values, how it changes
  the flat tree, what it hands the store, and the relayout that it goes
  on with beside the groups (section 9)
- what was measured (section 10)

It builds on the formats: [`v2-format.md`](v2-format.md),
[`v2-spine-page.md`](v2-spine-page.md),
[`v2-value-page.md`](v2-value-page.md) and
[`v2-flat-page.md`](v2-flat-page.md). It changes none of them. Rules of
those documents are cited by their letters with the document's name.

The code is `lignin_tree::maker`. It knows no file, no rule of Merk's
hashes and no cost: a hash is 32 bytes that were given. The feeder that
reads a grove of the RocksDB engine, the measurement, and the runs that
drive the maker of one group over a store (section 9.7) are in
`lignin_testkit::maker`.

## 1. Terms

- **Held record.** The record of a node that the builder was given and
  whose page is not made yet.
- **Layout.** The step that gives held records their pages and makes those
  pages, all but the last (M11).
- **Way.** The spine pages that a read passes from the page of the root of
  the root Merk to the page of a node's record, both counted.
- **Early layout.** A layout of a subtree that is made before the node above
  the subtree was given (section 6).
- **Group.** The changes of the commits that one write-back covers: an
  entry for each node that changed, the roots of the Merks that no record
  hosts, and the flat rows that changed (section 9).
- **At hand.** A record is at hand where the group changed it or made it.

## 2. What the bulk builder is given

A load, a migration and a restore hold a Merk whole before its first page is
written. `Bulk` lays their pages out once.

- **M1. The nodes of a Merk are given in the order of their keys.** A Merk
  is begun, given its nodes and ended. A node whose key is not above the key
  of the node before it is refused (`KeyOrder`), in every build.
- **M2. The shape is the one the nodes state.** A node says on which sides
  it has a child, the heights of that child's two subtrees and the length
  of its key, as Merk's link does. Its left child is the subtree that ends
  right before it. Its right child is the first subtree behind it whose
  root has the heights the link states. No key is compared to find a
  child. Nodes that state no tree are refused by name (`ShapeError`): a
  left child where no subtree ends right before the node, a subtree that
  ends before a node which names no left child, a left child of other
  heights than stated, a child whose key has another length than stated,
  and a Merk that ends while nodes wait for their right children.
- **M3. A node names the Merks it hosts, one to four, by position** (the
  spine page's S11). Each is empty, or one that this builder was given and
  that is ended, or one whose root has a place already. So a Merk that the
  builder is given is ended before the node that hosts it is given. More
  than four are refused (`TooManyHosted`).
- **M4. An ended Merk is taken once:** by the node that hosts it, or by
  `Bulk::place`, which lays out a Merk that no node of the load hosts and
  says where its root went. A second taking is refused (`NoSuchMerk`).
- **M5. `Bulk::finish` refuses while a Merk is not ended or not taken**
  (`Unfinished`).
- **M6. The builder makes no hash and compares none.** A record goes without
  its value hash exactly where the record holds its value and its node says
  that the hash is the one a reader makes from the value
  (`NodeIn::value_hash_made`; the spine page's S10). Whoever gives the nodes
  answers for that statement.
- **M7. An error ends the builder.** After `push`, `end` or `place` has
  returned an error, those three and `finish` are refused (`Stopped`); so
  are `push` and `finish` of `FlatBulk` after its `push` has. The store may
  hold pages of what was given, which nothing names.

## 3. The spine

- **M8. A spine page is filled to a share of its room.** `BulkParams::fill`
  is that share in percent, held to 50 to 100; the default is 90. The room is
  that of the spine page's records and slots (4,086 bytes).
- **M9. A layout goes from the top down.** A page takes a record, then the
  records that one names, its children first and then the roots of the Merks
  it hosts, then theirs, level by level, until one does not fit. What is
  left over begins later pages, in the order it was met. A page that has
  taken all of one subtree goes on with the next that waits. So a page holds
  the top of a subtree as far down as it has room for, a small Merk lies in
  the page of its host, and small subtrees beside each other share a page.
- **M10. Where no layout was early (section 6), `Bulk::place` lays out the
  spine of its Merk in one layout,** with the spines of the Merks that the
  builder was given and that are hosted under it.
- **M11. The last page of a layout is not made by that layout.** It is as
  full as what was left over. The next layout goes on in it, with each
  subtree that fits it whole; a subtree with more than the room left begins
  a page of its own. `Bulk::finish` makes the page.
- **M12. A record names a child and a hosted root in its own page by the
  slot, and one in another page by page number and slot.** The builder
  counts a record's length accordingly when it fills a page.
- **M13. The same nodes give the same pages.** Given the same calls, and a
  store that gives the same numbers and places, the builder writes the same
  images in the same order.

## 4. Values

A value of at most 128 bytes lies in its record (the spine page's S9). The
rules here are for the longer ones.

- **M14. A Merk gets value pages of its own once the entries of its values
  reach half the room of such a page** (2,039 bytes). Its values go into
  them in the order of the keys. A page names the one behind it and the one
  before it (the value page's V4 and V5), and is made when the next entry
  does not fit it.
- **M15. A Merk that ends with fewer entries, and has not been given pages
  of its own by M17, is a small Merk. Its values go together into a shared
  page.** They get it when the record of the Merk's root, or of a node with
  one of those values, first comes into a spine page that is made: the
  first page with room for them among the shared pages that were begun at
  that spine page or at the one made before it, and a new one where there
  is none.
- **M16. A value longer than a value page's entry is a long value** (the
  value page's section 5): whole long pages, written when the node is given,
  and a tail in the entry. A tail that does not fit the entry goes into one
  more long page.
- **M17. An early layout (section 6) gives every Merk that is being given
  value pages of its own at once,** whatever its entries come to: a record
  that leaves memory names the page of its value.
- **M18. The builder says that every value of a Merk lies in the Merk's own
  value pages only where that is so:** where the Merk has such pages and
  every node of it has its value in one. A Merk with one value in its
  record, a small Merk and a Merk with no node are not said to. The
  statement is `Placed::own_value_pages` for a placed Merk and bit 3 of the
  hosted Merk's flags in its host's record.
- **M75. The entry of a value states the length of Merk's record of its
  node** (the value page's V12), in the two bytes in which the node's
  record states it. The builder makes it from what the node is given: its
  links with the lengths of their children's keys and their aggregates,
  its feature and its value. A link states the length of the child's key
  (M2), so the length is whole when the node is given, though its right
  child comes behind it, and no page waits for a child.

## 5. The flat tree

`FlatBulk` builds a whole flat tree from its rows.

- **M19. The rows are given in the order of their keys.** A row whose key
  is not above the one before is refused (`RowOrder`), and the builder
  stops.
- **M20. Leaves and branches are filled to a share of their room,** which
  `FlatBulk::new` takes in percent and holds to 50 to 100. A page's entries
  share the prefix that its keys have in common, and a branch divides two
  pages by the shortest key that does.
- **M21. A value that is longer than a leaf's entry holds lies in long
  pages,** as M16 says.
- **M22. A flat tree is built in bulk only for a store that does not count
  as made before the root of that tree is durably named.** The rows of a
  bulk-built tree are in no order of commits. This rule is the caller's to
  keep; `FlatBulk` cannot see it.

## 6. Memory

- **M23. `BulkParams::budget` is the memory that the builder is to hold of
  the nodes it was given,** in bytes; the default is 512 MiB. `Bulk::held`
  counts held records with their keys, inline values and hosting, plus
  value entries awaiting encoding. `BulkReport::held_peak` tracks the
  maximum sampled after each node. The account leaves out the builder's
  tables of the Merks that are open or ended and the lists that a layout
  makes while it runs.
- **M24. Above seven eighths of the budget the builder makes early
  layouts** until it holds five eighths or nothing is left that is worth
  one (less than 32 KiB). Of what waits for a node that was not given yet,
  it takes the largest subtree of which no record has a page. The top of
  that subtree stays held, one to five levels of it, and is laid out later
  with what comes above; the records of the level under the top begin pages
  (M9). Only where no such subtree is left does it lay out one that has
  pages under it already. The eighth above is for what the account of M23
  leaves out. The builder accepts every budget. Records that an early
  layout leaves held and value entries awaiting encoding can keep the
  account above budget.
- **M25. A budget changes no record and no value. It can make ways
  longer.** The pages above a subtree that was laid out early end where the
  pages of that subtree begin, wherever that is, so a way can pass a page
  more for each early layout it goes through than in a spine that was laid
  out in one piece. Section 10
  has what was measured: the same count of pages and the same fill to a
  tenth of a percent, and ways longer by up to 0.55 of a page in the mean.
  Where the builder never comes to seven eighths of its budget, no layout is
  early.
- **M26. Nothing in this module makes such ways short again:** it lays no
  spine out a second time. Nor does it plan the pages from the lengths of
  the records in a first pass over the source and fill them in a second,
  which would give the layout of one piece within the budget. That is left
  to a migration into the new store on a host with little memory (LigninDB
  task PERF-12-U8).
- **M27. `FlatBulk` holds one page of each level of its tree** and the
  entries of that page.

## 7. What the builder asks of the page store

The builder writes through `lignin_store::v2::Load`.

- **M28. A page has its number before any record names it, and its place
  before it is finished.** The builder takes a number for each page of a
  layout, a place when it makes the page, finishes the image for that place
  (the format's P3) and writes it once. Value pages of a Merk's own are made
  when the page behind them has its number (M14).
- **M29. Every number and every place the builder took is written when
  `Bulk::finish` and `FlatBulk::finish` have returned without an error.**
- **M30. An error of the store ends the builder** (M7), at whichever call it
  comes.

The pages lie under numbers that nothing names until a commit adopts them:
the root that `Bulk::place` returned, and the root of the flat tree.

**Over the load of an open store the builder lays out Merks alone.** Such
a load takes no page of the flat tree, whose pages a write-back writes:
the store refuses one by name (`Refusal::FlatInLoad`). So when a commit
has adopted the pages (`v2-store.md`, W3), they are in
the table and nothing names the Merk that `Bulk::place` placed: a group
that covers that commit names it, as a root that no element hosts, with
its row (G7), or in the record of the node that hosts it, and states the
place of every record of it that it names as the pages have it (G1, G2).
The epoch below has no row of the Merk, so nothing in it says whether
every value of the Merk lies in value pages of its own. A group that
names the Merk by its entry can state what the builder said
(`Placed::own_value_pages`, M18) as what its root stated. From there M55
holds as for any Merk: what was stated stays set or is cleared as M55
says, and where it is clear only a Merk that is read whole (M46) is asked
anew. So where the Merk is larger and its first group stated nothing,
the entry does not say it, also where the builder laid every value into
pages of the Merk's own. For a node that comes to host the Merk it is clear whatever
the entry said, since no record said it at that position, and the
record of the host says it only where the Merk is asked anew.

## 8. The walk

`check::Walk` reads the pages of one state of the table through
`lignin_store::v2::Pages`, from a root down, and refuses what a reader may
not rely on. It is what the tests and the measurement hold a built store
to.

- **M31. A Merk is walked in the order of its keys, with every Merk hosted
  under it.** The walk refuses: a link or a hosted root that names no page
  or a slot with no record; a page that is not in its form or is of another
  kind than what names it says; a node with two records; keys that do not
  ascend from a record's left to its right; a link that states another
  length of its child's key than the child's key has; links that lead deeper
  than any Merk is, through more than 257 records from a root; a value
  page that has no entry of the record's node, or one with another key
  or of another length; an entry that states another
  length of Merk's record than the record of its node states (the value
  page's V12): another length, `FF FF` where the record states a length, or
  a length where the record states `FF FF`; a node with entries in two
  value pages.
- **M32. Value pages of a Merk's own are held to their chain:** the values
  are met entry by entry and from a page to its next. A Merk that is said to
  have every value in pages of its own (M18) is refused at the first record
  whose value is not in one.
- **M33. A long value is held to its entry:** the pages its list names, at
  each level, and the bytes they hold.
- **M34. `Walk::flat` reads a flat tree in the order of its rows.** It
  refuses a page whose keys do not ascend or lie outside what the branch
  above says, a page that is not at the level the branch above says, and a
  page that it comes to a second time.
- **M35. After the walks, `Walk::lost` names the pages of the store that no
  walk reached, and `Walk::unnamed_values` counts the entries of value pages
  that no record named.**
- **M36. `check::top` names the pages of the top of the spine by level:**
  the page of the root as level 1, and as each further level the pages that
  the records of the level above name and that are in no level above.

## 9. The maker of one group

A store that is open takes commits. The changes of some two hundred
commits are a group, and `lay_out` makes of a group and the pages below
it the pages of the next epoch: each page that changes, once.

```
lay_out(pages, flat_root, group) -> Layout      reads, decides, takes nothing
Layout::write(places)            -> Written     takes numbers and places, makes the images
Written::name_top(pages)         -> Made        names the top of the spine
Made::back()                     -> WriteBack   what the store carries out

lay_out_relaying(pages, flat_root, group, pass, count) -> Layout
                                                the same, and the next pages of a pass (9.6)
Pass::taken(made)                               when the write-back is carried out
```

### 9.1 What it is given

- **M37. The maker reads the pages of one epoch, the root of that epoch's
  flat tree, and a group.** It reads no layer and no log. Whoever has a
  group gives it as a `group::Group`, in the new store's terms and
  borrowed: for each node that changed an entry by the node's identity,
  with the generation of its Merk, the place of its record in the epoch
  below or that it has none, and what became of it (a whole record, other
  hashes, or that it is removed); the roots of the Merks that no record
  hosts; and the flat rows that changed. The rules of a group are G1 to G8
  in `maker::group`.
- **M38. A group that breaks a rule where the maker sees it is refused by
  the rule's name** (`GroupFault`), by `lay_out`, which takes no number
  and no place. The maker sees a breach in what it is given and in the
  pages it reads to lay the group out. It reads one kind of page to
  look for one, before it lays anything out: the page of a place that
  a stated record names of a node with no entry, where no page that it
  has read holds a record at the place and the place is not taken at
  the word of the epoch below. A record that is in memory at such a
  place has to be the node's, and a place whose page is read for it
  has to hold the node's record (`GroupFault::NoRecord`). A place is
  taken at the word of the epoch below, with no read, where a record
  that the group states anew or removes named it before by the same
  link, or as the root of the same Merk, and for one node: a second
  node that is said at the same place has the page read. When all such
  places are looked at, a node that was taken at that word is held
  once more to a record that is in memory at its place by then. A page
  that is read later, to lay the group out, is not looked at for this.
  `MakeReport::places_read` counts the names of such nodes for which a
  page is read for the place, and `MakeReport::places_known` the names
  for which none is: two names of one node are two.
  `maker::group` lists what it sees and what it takes as it is given:
  that a node stated as new has no record, the identity that is said of
  a node with no entry at a place that is taken at that word and shows
  no record by then, and the Merk of a removed node that was the root
  of a Merk no record hosted, among them. What the maker
  makes of a group that breaks a rule where it does not see it need not
  be a store. Whoever makes groups holds them to the rules.
- **M86. A record that two records in memory name ends the layout, in
  every build, until every record lies where it stays**
  (`GroupFault::ReachedTwice`). The Merks that a group leaves are trees,
  as those of the epoch below are: a root of the group or one record
  names a node, and nothing names it a second time. Whoever makes
  groups holds them to that (M38). So the record that named a node
  before the group and does not after it has an entry (G1). The walk
  from the roots holds an entry to one name, and it passes no record
  that the group does not state. So a layout looks at the records too:
  it tells every record in memory which record in memory names it, once
  it has read what the group states, and tells the records of each page
  that it reads after that (`Layout::name_above`). Where it tells a
  record of a second record, another than the first, the layout ends
  when that pass, or the read of that page, is over.
  A record is told of one record: when it moves, the page of that one
  is written anew, and a second one in a page that nothing else changes
  would keep naming the place that the record left. It is the same
  whether the record that is named is of a node with an entry or of one
  without, and whether the second name is one that the group stated or
  one that a page holds which no builder made: over such a page a group
  that keeps its rules is refused by this name too. A place that two
  records name while no record of it is in memory is remembered, and
  the layout ends when it reads a record at that place. All of this
  holds until every record lies where it stays (`Layout::settle`): no
  record moves after that, and a second name that shows at the read of
  a page for the values is not refused, so that links which lead in a
  round there end the layout by their own name (M82). The maker reads
  no page to look for a second name: it refuses none of a record whose
  page it does not read, and none that is held by a page it does not
  read. The place of a node with no entry that a stated record names
  is held to the pages before every record is told which record names
  it (M38). Where the record at that place is in memory then, read for
  the group or for the place, a second record in memory that names it
  is seen, with a relayout or without one. Where it is not in memory
  then, a second name of it is seen only if its page is read before
  every record lies where it stays. A root of the group is no
  record: a node that a root and one
  record name is not refused by this rule. Neither is a record that one
  record names by two of its links. The walk from the roots refuses
  that where it passes the record that names and the node that is named
  has an entry; and where the two are links within one page that is
  cut, the page is cut by walks (M84).
- **M39. A Merk that no record hosts has its root named by the group**
  where the group changed a node of it or its root, **and the root Merk
  by every group** (G8). There are three kinds: the root Merk, a Merk
  that no element hosts, and a subtree that was dropped, which stays a
  tree like any other until its nodes are removed. An entry that is
  reached from no root, through the links and the hosted roots of
  entries, is a fault, except one that says "removed". A root that the
  group does not name stays where it lies (M43). A Merk that ended, one
  that has no node and that nothing names after the group, is named as a
  root with no node and no row where a node it lost had its value
  outside its record (G5): the page of that value is found by its Merk.

### 9.2 The spine

- **M40. A record is written as its entry states it, and one that stays
  in its page keeps its slot.** The Merks it hosts with their generations,
  a Merk with no root, a Merk that holds a record no node links, and
  something that hangs under a node whose element is no tree are in the
  page as the entry has them. The maker makes no hash. A new record goes
  into the page of the record that names it, and the root of a Merk that
  no record hosts into a new page. A record that comes into a page takes
  the lowest free slot.
- **M41. A page that holds too much gives a subtree away.** The subtrees
  of the page that may leave (M43) are tried from the smallest, each
  counted by what its records take in the page they lie in: the first
  that is no less than what the page holds too much, and that a page
  near it takes by that count, goes to the fullest such page. Where none
  does, the subtree that is nearest to half of what the page holds goes
  to a new page. The page is looked at again while it holds too much.
- **M42. A page that lost a record and is under half goes into the fullest
  page near it** that takes all of it, by what its records take where
  they lie, and is then no more than nineteen twentieths full, where
  every record of the page that no record of the page names may leave
  (M43).
- **Near** a subtree are: the page of the record that names its top, the
  pages of the records that the subtree's own records name, and the pages
  that hold what the records of that first page name. The maker reads the
  ones it has not read.
- **M43. Only what hangs from a record at hand is moved.** A subtree may
  leave its page where a root of the group names its top, or where the
  record that names its top is in memory and lies in the same page, or
  that record or the top itself is one the group changed. So what names
  a record that moves is written with it: the record above it, or for a
  root its row, which a root that has a node states (M59), and the answer
  to the group (M62). A root that the group does not name never moves.
- **M44. So no spine page is made for nothing but a subtree that moved
  from under a record of it,** and the spine pages that are made are no
  more than the pages that held a record of an entry, the subtrees that
  went to a page near them, the pages that were joined, the new pages,
  and the pages that are made for nothing but a value whose entry went
  to another page (M52), together.
- **M45. Every record that has another place than it had, and every new
  record, is in the moved list** of the write-back with its place.

### 9.3 Values

A value page names no Merk, and a record that hosts a Merk says of its
values only whether all of them lie in pages of the Merk's own. No page
holds how many bytes of values a Merk has, which shared page is its, or
whether it has pages of its own. So the maker finds the value pages of a
Merk from its records, each of which names the page of its value.

- **M46. A Merk of at most 64 nodes is read whole when a value of it needs
  a place,** and so is one of which at most 64 nodes have a record in
  the epoch below (M83). A Merk is known to be larger when the walk of
  its records comes to a 65th such record, which is not read. The place
  of a value of a larger Merk is decided by two nodes: on each side of
  the value's key the nearest that is not itself waiting for a place,
  found from the root by the key.
- **M47. A value goes into a page of its Merk's own.** Of a Merk that is
  read whole it is the page that holds the nearest key below the
  value's, and where no value below it lies in such a page, the one that
  holds the nearest above. Of a larger Merk the two nodes of M46 are
  asked: the page of the one below where it is a page of the Merk's own,
  else that of the one above where that is one. The keys of the pages
  stay in their order (the value page's V4).
- **M48. A page of a Merk's own that holds too much shares with the pages
  around it.** The pages from it to the nearest page, among the two
  before it and the two behind it, share out what they hold where they
  together keep 256 bytes to spare for each of them and their entries
  fit so; of two such runs of pages that are as long, the one that holds
  less. Where there is none, the pages around it that hold the least, up
  to three, become one more, the new one in the middle, or as many more
  as their entries need in their order. The entries are shared out to
  about the same fill, in their order, and none is cut.
- **M49. Pages of a Merk's own become one fewer around a page that lost
  a value, where they then hold little:** the pages around it that hold
  the least, up to three, where their entries fit so and fill no more
  than nine tenths of those pages together. **A page that lost its last
  value leaves its Merk's pages, and the page before it, where there is
  one, is written again** with the next page it then has (V4). The page
  before is found by the hint (V5): the page the hint names, and up to
  three pages on from it, each held to naming this page as its next.
  Where that does not lead back, the page before is found through the
  records of the Merk: the page of the Merk's own that holds the nearest
  value below, and the pages on from it.
- **M50. A value that takes the place of the value of the same node in a
  page of its Merk's own lies where that one lay.** The page then shares
  as M48 has it where it holds too much, and as M49 has it only where it
  holds less than before.
- **M51. The values of a Merk that is read whole and has no page of its
  own lie together in one shared page** while their entries are less than
  half the room of a page of a Merk's own (2,039 bytes) and the page has
  room. **With half a page of them the Merk gets pages of its own:** the
  entries go into new pages in the order of the keys, each as far as it
  takes them. Otherwise they go together to the first shared page with
  room for all of them among those that the records in the spine page of
  the Merk's root name, then those in the page of its host, of which the
  first eight value pages that those records name are asked, and to a
  new shared page where there is none. All this is done when a value
  comes to such a Merk: values that it has in several shared pages stay
  there until one does. A value of a larger Merk whose two neighbours
  lie in no page of the Merk's own goes alone into a shared page: the
  one it lay in, a neighbour's, one found as above, or a new one. A
  Merk of more than 64 nodes that is read whole and has no page of its
  own is laid whole instead (M83).
- **M52. Whenever an entry goes to another page, the record of its node
  is written again,** so a record always names the page of its value. The
  record is the one at hand, or it is found by its key from the root of
  its Merk.
- **M53. A value that is longer than a value page's entry is a long
  value** (M16). Its pages are images of the write-back. The pages of one
  that is replaced or removed are given up, the index pages that list
  them too.
- **M54. A shared page that holds no value after the group is given
  up.**
- **M55. Whether every value of a Merk lies in pages of its own is said
  anew** (bit 3 of the hosted Merk's flags, and `RootMade` for a Merk
  that no record hosts). **It is clear of a Merk with no node.** What
  was said of a Merk before the group is what its root stated, or what
  its host's record said at the same position of a Merk of the same
  generation, and is clear otherwise. It stays set while the Merk has a
  node and no value that the group stated lies in its record or in a
  shared page, and no value page is read for it. Where it is clear and a
  value of the Merk came into a value page or left one, a Merk that is
  read whole (M46) is asked anew: it is set where the Merk has a node,
  no node has its value in its record, and every value page that its
  records name is one of its own (M18). Of a larger Merk it is not set
  anew, nor of one whose values M83 places as a larger Merk's. A flag
  that is clear costs a range its shorter way and no more.
- **M76. An entry whose value stays is made again when the record of its
  node states another length of Merk's record** (M75). A group can change
  that length and keep the value: the node gains or loses a child, a
  rotation or a delete that lifts a node gives it other children, a
  child's key or a link's aggregate is of another length, or the feature
  is. Where an entry of the group keeps a value that lies outside the
  record, the maker compares the two bytes that the record below states
  with those of the record as the group states it. Where they are
  others, the entry states the new ones in the page it lies in, and the
  page is made. Two lengths of 65,535 bytes or more are the same two
  bytes: no page is made for them. A page is not read solely for a
  record whose two bytes stay. The entries are made again when every
  other change of the value pages is made, and the pages that are made
  for nothing else are counted (`MakeReport::value_for_length`). A value that the group
  states gets its entry when every record is as the group states it, so
  that entry states the length at once.
- **M83. A Merk is read whole while at most 64 of its nodes have a
  record in the epoch below, and one of more than 64 nodes that is read
  whole and has no page of its own is laid whole.** The nodes that the
  group made are in memory, however many they are, so no more records
  are read for such a Merk than for one of 64 nodes (M46). Where it has
  more than 64 nodes and no page of its own, its values that wait for a
  place get it at once, together with the values that the Merk has in
  shared pages, as M51 has it for a Merk that is read whole. Where their
  entries are half the room of a page of a Merk's own or more, all of
  them go into new pages of the Merk's own, in the order of the keys,
  each page as far as it takes them. Where they are less, they lie
  together in one shared page. At most 64 values move for it, those of
  the nodes that were there, and it is asked anew whether every value of
  the Merk lies in pages of its own (M55). Where the Merk has a page of
  its own, each value goes by its two neighbours (M47), as of any larger
  Merk, and as of a larger Merk what is said of its pages is not set
  anew in that group. **A Merk of which more than 64 nodes have a record
  in the epoch below is not read whole, and it gets no first page of its
  own:** a value of it whose two neighbours lie in no page of the Merk's
  own goes alone into a shared page (M51), whatever the Merk holds in
  shared pages. No page says how much a Merk holds outside its records
  or whether it has pages of its own, and a new page of a Merk's own
  needs the page before it by key (the value page's V4): to find either,
  the Merk would have to be read.

M46 to M51 and M83 are the rules that the layouts of section 10 were
measured with. On a Merk whose every value lies outside its record and
that was read whole when its first values came, the nearest key below
is then always in a page of the Merk's own, or the Merk has none. Shared
pages can stay beside a Merk's own pages, or in their stead: of a Merk
of more than 64 nodes that mixes values in its records with longer
ones, and of a Merk of which more than 64 nodes were there before its
values came to half a page, which this maker gives no page of its own
(M83). Where the hint of such a Merk's page fails, the page before it is
found by reading the Merk's keys back to the nearest value in a page of
its own.

### 9.4 The flat tree

- **M56. Each row that the group changed is put into the leaf that its key
  leads to, or taken out of it.** A row that is put with the bytes it has
  changes no page; a row whose value is a long value is made again.
- **M57. A page that holds too much becomes two, divided where the
  fuller of the two is least full,** and three where two do not hold it.
  The branch above is told what divides them: for leaves the shortest key
  that does. A root that is shared out gets a branch above it.
- **M58. A page that lost an entry and is under half takes in the page
  behind it under the same branch,** or goes into the one before it where
  it is the branch's last, if the two then fill no more than nine tenths.
  A leaf with no row and a branch with no separator always do, and two
  branches that one page does not hold share out what they have: the
  branch above them then has another key between them, and is held to
  its room as M57 has it. A root that is a branch with one child gives
  way to the child. A root that is a leaf and loses its last row is
  given up, and the tree has no page until a row comes: within a group
  that is at the latest the row of the root Merk (M59), so the tree that
  a group leaves has a page.
- **M59. The row that names a root is the maker's to write.** A root of
  the group states the key of its row and what the row holds beside the
  root: a root that has a node states them, and the root Merk's always.
  The key is that of an entry among the namespaces for the root Merk and
  for a Merk that no element hosts, and of a drop record for a subtree
  that was dropped, each of the Merk's generation. The maker puts the
  row with the place that the root's record has after the group, and
  with what M55 says of the Merk. Where nothing of the row changes, no
  flat page is made for it. No row that the group gives among its rows
  with a value names a root. Of a Merk that ended (M39) the maker writes
  no row: the group removes the row that named it, where one did, among
  its rows.

### 9.5 What the store is handed

- **M60. `Layout::write` takes a number for each new page, then a place
  for each image, the image with the lowest number first.** The numbers
  are taken for the new spine pages, the new value pages, the new flat
  pages and the pages of long values, in that order. A page that holds
  nothing any more has its number given up.
- **M61. The write-back names the root of the flat tree, and
  `Written::name_top` the pages of the top of the spine** (M36), from the
  root of the root Merk, which every group names, through the images
  that were made and the pages that stay. `Layout::write` gives a
  `Written`, and `name_top` makes of it the `Made` that holds the
  write-back: no write-back is had without its top.
- **M62. `Made::roots` gives each root that the group named, in the
  group's order:** the place of its record, or that its Merk has no node,
  and what M55 says of the Merk.
- **M63. The same pages, the same root of the flat tree, the same group
  and the same numbers and places to take give the same write-back,**
  byte for byte.
- **M64. `MemStore::carry_out` holds a write-back to what can be said of
  it alone and to its table before it changes anything, and changes
  nothing where it refuses.** It then takes each image under its number
  and place, frees the numbers given up, ends the reservation of every
  number and every place that was given and not used, and keeps the
  moved list, the top and the root of the flat tree for the epoch it
  makes. It has one state of the table, the newest.

`MakeReport` counts what a layout read, made, gave up and moved, by kind
of page.

An order of images that lets the store write several at once is no rule
of the maker. `Layout::write` gives its images lowest number first, each
at the next place that the store gives, and the page store writes the
images whose places lie one behind the other with one call.

### 9.6 The relayout

Groups put a new record beside the record that names it and share out
pages that hold too much. Over many groups a way from the root then
passes more pages than it has to, and the pages are less full. A *pass*
takes that back: it puts the records of the tree into new pages from the
top, level by level. `lay_out_relaying` lays a group out as `lay_out`
does and goes on with a pass, by as many pages as its caller states.

- **M65. Where a pass stands is a `Pass`, which the caller keeps between
  the groups** and gives to `lay_out_relaying` with the number of pages
  to make. The layout does not change it. When the write-back is carried
  out, the caller tells the pass with `Pass::taken`: of every write-back,
  also one that `lay_out` made. A pass holds page numbers and no record:
  the pages it made that are still there, *the pages of the pass*, and
  those of them whose records may still name records that wait, the one
  made first at the front. It is never written to a file. A number can
  wait twice: one that a write-back gives up leaves the pages of the pass
  and not the pages that wait, and the store gives the lowest number that
  is not in use to a new page, so a page that the pass makes later can
  have that number and wait under it a second time; each turn reads the
  page that has the number then and takes what waits under its records,
  so nothing is lost by it and nothing is taken twice.
- **M66. A pass begins with the record of the root Merk's root, which
  goes into a new page. From then on a record waits** where a record in
  a page of the pass names it, as its left child, its right child or the
  root of a Merk it hosts, and it lies in no page of the pass itself.
  That is decided from the place that the link states: no page is read
  for it.
- **M67. A new page takes first what waits under its own records,** those
  in the order they came into the page, and under each the left child,
  the right child and the hosted roots in their order; **then what waits
  under the records of the page at the front of the pages that wait,**
  its records in the order the page holds them. The page of a record
  that is taken is read when it is not in memory.
- **M68. A page of a pass is filled to nine tenths.** A record goes in
  while the page then holds no more than nine tenths of what the records
  of a page may take with their slots, counted as M41 counts, and no more
  than 255 records. The first record of a page goes in: no record is as
  long as nine tenths of a page. The record that does not fit ends the
  page and waits on. A page that ends with records waiting under its own
  goes behind the pages that wait, and a page at the front under which
  nothing waits any more is done with.
- **M69. A layout makes no more pages of a pass than it is given.** When
  nothing waits, the pass is at its end and the next begins with the
  root, at most one in a layout; the pages of the pass before are then
  pages like any other. A root Merk with no node begins no pass, and
  neither does a root that lies in a page of more than 2,040 records
  (M85).
- **M70. The record that names a record the pass took is written again,**
  with the new place. Where its page was made again for nothing else,
  that page is made for this alone, and counted (M74). A record that a
  pass took is at hand in the sense of M43, and what hangs from the
  record that names it may leave its page as if the group had changed
  that record: both are written anyway.
- **M71. A page that lost records to the pass goes whole into one that
  lost records before it,** once the pages of the layout are made: each
  such page that still holds records, in the order they lost their
  first, goes into the first of the last sixteen before it that stayed
  and that then holds no more than nine tenths, counted as M41 counts,
  and no more than 255 records; where every record of it that no record
  of it names may leave (M43). Its records are then at hand. A page that
  goes nowhere stays, and is one that the pages after it may go into.
  M41 and M42 apply after that: a page that the pass left under half
  goes into a page near it, which may be a page of the pass, to nineteen
  twentieths.
- **M72. The pages are ones a reader may rely on whatever the pass was
  told.** What waits is found through the links of the records that the
  pages hold when their turn comes, and a number of the pass that is no
  spine page of the epoch is passed over. A pass that was not told of a
  write-back, or that is of another store, takes records that need not
  move, or leaves records to the pass after it.
- **M73. The same pages, group, pass and count, with the same numbers
  and places to take, give the same write-back and the same pass after
  it** (M63).
- **M74. `MakeReport` counts a pass apart:** the pages it made, the
  records it gave another page, the spine pages it read, the pages made
  for nothing but a record that names what it took, the pages that
  went whole into another, and that it stood still (M85). With a pass
  the spine pages that are made are no more than those of M44, the
  records that the pass moved, and the pages made for a record that
  names one of them, together.
- **M85. A pass takes no record out of a page that holds more than
  2,040 records.** A group that makes a long layer puts every record of
  it into one page (M40), and the layout cuts that page once the pass
  has made its pages (M41, M84). A record that the pass took out of it
  would leave what hangs from it there as a tree of its own, and the
  page may then be cut tree by tree, with a look at all its records for
  each cut (section 10). So when the record that a pass would take next
  lies in a page of more than 2,040 records, the pass ends the page
  that it fills, where it fills one, and makes no further page in that
  layout; and a pass that would begin with a root in such a page does
  not begin. The layout then cuts every page that holds too much (M41,
  M84), so that no page of the write-back holds more than a page may,
  and the layout after asks the same again as the pass goes on or
  begins. The layout counts once that its pass stood still
  (`MakeReport::relay_stood`).

  The number is eight times the 255 records that a page may hold. A
  page holds more only between the group that filled it and the cut.
  It is above what the runs of section 10 meet. The fullest page that a
  pass took a record out of held 854 records in the state grown in key
  order by 800 nodes a write-back, 818 in the state grown in a random
  order, 42 in the aging run, and 48 in the tests of the maker that
  were there before M85.

What a pass does not do, and what it leaves owed:

- **A pass does not reach a Merk that no element hosts, or a subtree
  that was dropped.** No record names their roots. Their records stay
  where the groups put them.
- **A store with fewer spine pages than a layout is given is relaid
  whole with every group in which the pass does not stand still
  (M85):** a pass begins when none goes on and its root may be taken.
- **A pass makes no page after the record at which it stands still
  (M85).** It keeps the pages that it made before in that layout. A
  load in groups that each bring more than 2,040 records into one page
  stops the pass in every layout in which it comes to such a page, and
  the pass goes on in the first layout in which it meets none. A page
  of some thousands of records, which a pass with pages enough might
  take whole, is cut by the layout first.
- **A pass is in memory alone. After an open the caller has none, and
  the first begins at the root.** A pass over a spine of *P* pages at one
  page for a state transition takes *P* transitions, so a node that
  restarts more often than a pass takes never has the low levels of its
  spine relaid. This is owed. It can be paid with no byte in a file: by
  a pass that begins, after an open, at another place than the root, one
  that differs from open to open. The rules need no root: a pass whose
  lists name one spine page goes on under the records of that page.
  `Pass` has no call that makes such a pass.

### 9.7 What drives the maker

Nothing in the engine gives the maker groups yet. Three pieces stand in
for it, for the tests and for the measurements:

- **`maker::forest::Forest`** is a forest in memory: nodes by their
  identities, each with its key, its links, the Merks it hosts and the
  place of its record, and a value only from when it is given until the
  group that states it is taken. It keeps each Merk in Merk's shape (the
  same rotations on a put and on a removal), makes hashes of its own,
  since the maker makes none, and gives what changed since the last
  group as a `group::Group`. `Forest::from_pages` reads a forest from
  the pages of a store.
- **`lignin_testkit::maker::drive::Driver`** puts the writes of a
  workload into a forest: an insert or a delete at a path and a key. An
  element that hosts is given its Merks, and when a write gives a Merk
  another root, the element that hosts the Merk is written again with
  the key of that root, as GroveDB writes it.
- **`lignin_testkit::maker::run::Run`** writes the groups of a forest
  back: twenty state transitions are a commit and two hundred a
  write-back, with the pages of a pass beside it, to a store in memory
  or to a store of pages in a directory, where each commit is a group of
  the log, each write-back is carried out and handed over, and the log
  is cut behind it. A state is aged by the steps of the run that ages
  the reference workload, or grown: its nodes, read from the pages of a
  store that holds it, are put one by one into a forest with no node,
  in the order of their keys or in a random order in which no node
  comes before its host. A node has the feature it has in the state and
  the aggregate that the link to it states there; the root of a Merk,
  which no link names, takes the longer of the aggregates that its own
  links state.

A run counts what each layout counted (`MakeReport`), with the value
pages that were made for a length alone, the images of each write-back,
and the runs they make where their places lie one behind the other. The ways to the records and what a get, a hundred separate
keys and a range of a hundred pass are measured from the forest, which
knows the place of every record; how full the spine and value pages are,
and by Merk the values that lie outside their records, from the pages.

What the driver does not carry: a Merk that no element hosts, a subtree
that is dropped, flat rows other than the root Merk's, and a tree
element other than the plain one whose root changes. The reference
workload and its aging run need none of them.

### 9.8 What a layout keeps of a page, and what a page is held to

A group changes a few records of each page that it touches. So a layout
works on the bytes of the pages that it reads and takes a record apart
only where it must.

- **M77. A layout holds no pin, and keeps a copy of each page that it
  reads.** Of a record of a spine page it takes the node, the places of
  the records that the record names (its two children, and the roots of
  the Merks it hosts), and how long the record is. Of an entry of a value
  page it takes the node, the length of Merk's record that the entry
  states, how long the entry is, and where its key lies. Everything else
  stays in the copy and is read there when it is asked for: the key of a
  record on the way to the place of a value, the page of a value. A
  record is taken apart, which reads all of it and holds it to the one
  form that a record has, when the group states it or removes it, when
  its value goes to another value page, when what it says of a Merk that
  it hosts changes, and when an entry states the hash of a value of which
  the record kept none. An entry that states other hashes and nothing
  else takes no record apart: the hashes wait for the image.
- **M78. A record goes into the image of its page in one of three ways,
  and the image is the one that its parts would make.** A record that the
  group left as it is, that keeps its slot, and of which every record
  that it names has the place it had, goes by its bytes: all such records
  that lie one behind another in the page, with no slot between them
  whose record left the page or changed, go in one copy. A record that
  was taken apart is made from its parts. Every other record goes by the
  bytes it was read with, with the places that the records it names have
  now and the hashes that an entry stated. A place in the record's own
  page takes one byte and a place in another page five, so such a record
  may be longer or shorter than it was read. The format crate holds that
  what is written so is what a builder writes for the node with those
  places and hashes (`SpineBuilder::push_patched`), and a build that
  checks takes every record of each page that it made apart and holds
  the record in the image to what the parts make.
- **M79. A release build holds a page that it reads to its checksum, its
  kind and its number, and not to the form of its records.** The store
  holds each image that comes from a page file to the checksum with its
  place, to its kind and to the number it was asked by (`v2-store.md`,
  3.3), and reads no record. A layout reads of a record that stays no
  more than M77 says, and of a record that it patches where its fields
  lie, the places it names and the Merks it hosts. Neither goes through
  the check of a record's form, which holds the stored length of Merk's
  record, the form of the heights and of the features, and the form of
  the value and of its hash. None of these says where a layout goes
  next: what a layout follows from record to record are the places, and
  those it holds as before. A page with a right checksum and a wrong
  record comes from no builder, so what stands against one is this:
  - a build that checks reads every record of every page that a layout
    takes, whole, and holds what the layout took of it to that; it holds
    every image to its parts (M78) and every sum that is kept to the sum
    (M80);
  - the walk (section 8) reads every record of a store whole, holds each
    page to its form (`SpinePage::check`), and each record to its Merk
    and to what names it;
  - a wrong record ends in a refusal or goes into the new image byte for
    byte: no input makes a layout write bytes that the record did not
    hold, or read past it. The places of a record refuse a length that
    leads past the record's end, a link or a root that names no page or
    no slot, one in the form for another page that names the record's own
    page, a hosting of no form, and a record that names its own slot. A
    patch refuses the same of the record, and a place that it is given
    for the slot it writes. A copy looks at nothing of a record, in a
    release build, and takes its bytes.

  Records that are each in their form and whose links lead in a round
  through records that the group does not state come from no builder
  either. The walk refuses such a store (M31), and a layout that follows
  such links ends with an error (M82).
- **M80. What a layout works out twice it keeps, and no page depends on
  it.** The record in memory that a name of a record stands for is
  looked up once, since the record of a place and that of a new node
  stay the same while the layout lives. The bytes that the records of a
  page take are summed once and kept until a record comes into the page,
  leaves it or is stated. The tables of a layout hash their keys, which
  are numbers that the store and the engine give out one after the
  other, by a multiplication, and the pages that may hold too much or
  too little are bits by the page's index. The images, the moved list
  and the counts of a layout are what they are without any of this.
- **M81. The boxes of the images that a layout keeps go to the next
  layout of its thread.** A layout of a group of two hundred state
  transitions keeps some megabytes of copies and gives them back at its
  end. A thread keeps up to 4,096 such boxes, 16 MiB, for its next
  layout, so that this memory does not go back to the system and come
  from it again each time. A box is written over whole when it is taken.
- **M82. A way that a layout follows by key through what it read ends,
  and one that leads in a round ends in an error by its name.** A layout
  follows the links of records by key from the root of a Merk in two
  walks: to the record of a value that went to another value page (M52),
  and to the nearest record on one side of a key, for the place of a
  value of a Merk that is not read whole (M46) and for the page before a
  value page where the hint does not lead back (M49). Each counts the
  records that it passes and passes no more than 257, the bound that
  the walk has for a way from a root (M31, `check::DEEPEST`). The bound
  comes from the heights: a link states the heights of the two sides of
  its child in one byte each, so a child has 256 levels at most, and the
  Merk from its root 257. A way that passes more records ends the
  layout with `MakeError::TooDeep`, which names the generation of the
  Merk. The way of a row down the flat tree (M56) is held to the
  levels: a page that a branch names by its number lies one level under
  the branch, and a leaf under a branch of the first level, as the walk
  holds it (M34). A page at another level ends the layout with
  `MakeError::FlatLevel`, which names the page. A level is one byte and
  every step down takes one off it, so no way down the flat tree passes
  more than 255 branches or comes to a page twice.

  The count is an addition and a comparison for each record on a way,
  and the level a comparison for each page of the flat tree that is
  read. A layout takes no number and no place and writes nothing before
  `Layout::write` (M60), so one that ends with either error leaves the
  store and the pass of the relayout as they were, and the next layout
  of its thread makes what it would have made. A build that checks may
  end a layout over such pages earlier, at one of its checks (M79).

  Every other walk of a layout from a record or a page to one that it
  names is counted by something else. A Merk is read whole up to 64
  records of the epoch below and is a larger one beyond them (M46,
  M83); the records on that walk that the group made are each passed
  once, since the group is followed from its roots through its entries
  and an entry that is reached a second time is refused
  (`GroupFault::ReachedTwice`). The records of a subtree in a page are
  taken once each (M41, M84). The relayout makes no more pages than it is
  given (M69), each of no more records than a page has slots. Where the
  nearest record beside a key is asked again from the key that was
  found (M46, M49), each ask is for a lower key than the one before, or
  each for a higher one. The pages of a Merk's own are followed from a
  page to its next for 2^24 steps, and the step after them ends the
  layout with `MakeError::Broken`.
- **M84. A page that is cut is looked at record by record, a fixed
  number of times a cut.** What the records of a page take at and under
  each of them (M41) is summed in one pass over the page, from the
  records that name none in the page upwards: a record is summed when
  every record that it names in the page is. Of the subtrees that may
  leave, those that make the room are put in order and tried; the
  others are looked at only for the one nearest to half of the page.
  A subtree that makes the room holds all but a page or less of what
  the page's records take, so a page that holds much more than it may
  has few of them. Each subtree that is tried is walked, with a mark for
  each record that the walk met, and the subtree that leaves is walked
  when it leaves, a second time where it was tried; its records leave
  the page in one pass over the page's records, which keep their order.
  The pages near a subtree are listed once each, and a list of more
  than 32 keeps a set beside it. A page that is joined to another (M42)
  holds less than half of what a page may, and each of its subtrees
  leaves it so, one after the other. So where one group makes a long
  layer, a Merk of many thousands of nodes, the layout looks at each
  record a few times for each
  halving of a page: every record of such a Merk begins in the page of
  the record that names the first of them, and that page is cut in
  halves until none holds more than it may. The layout counts the looks
  (`MakeReport::looked`): each record of a page whose subtrees are
  summed, each record that a walk meets, and each record of a page that
  a subtree leaves.

  The sums are those of a walk from each record where the records of
  the page hang from one another as trees: each is named by one record
  of the page at most, once, and none names itself through others.
  They hang so in every page, one that is read or one that a layout
  makes, while the Merks of the epoch and those that the group leaves
  are trees: the pages of an epoch that its makers wrote hold nothing
  else, and a group that keeps its rules states nothing else (M86).
  Of what is stated or held against that, a layout refuses an entry
  that is reached a second time (`GroupFault::ReachedTwice`) and, until
  every record lies where it stays, a record that two records in memory
  name (M86). Where the records of a page that is cut
  do not hang so, each record of the page is walked from, and a
  walk takes each record once (M41): the pages are what the walks give,
  at the cost of the walks. A build that checks holds the sums of every
  page of up to 1,020 records to the walks.

  A pass of the relayout in the same layout leaves a long layer to the
  cuts: it takes no record out of a page of more than 2,040 records
  (M85).

### 9.9 The calls, for whoever gives the maker its groups

This section says in one place what a caller of the maker of one group
does: the calls in their order, what it gives, what it keeps from one
group to the next, what it never does, and the errors it can meet. The
rules behind each line are named. `lignin_testkit::maker::run` makes
these calls against a store of pages and against a store in memory.

**The calls, for each group in this order:**

1. `lay_out(pages, flat_root, group)`, or `lay_out_relaying(pages,
   flat_root, group, pass, count)` to go on with the relayout by `count`
   pages (M65). It gives a `Layout`. It reads pages and takes no number
   and no place (M38). Every refusal of a group and both errors of M82
   come from this call.
2. `Layout::write(places)` gives a `Written`. It takes a number for each
   new page and a place for each image (M60) and makes the images. It
   reads no page.
3. `Written::name_top(pages)` gives the `Made`, which holds the
   write-back (M61).
4. The store carries out the write-back, `Made::back()`. The maker has no
   part in that.
5. `Pass::taken(&made)`, once the write-back is carried out: of every
   write-back, also of one that `lay_out` made (M65).

Each call takes what the call before it gave, by value: a `Layout`, a
`Written` or a `Made` that a call ended with an error over is gone.

**What the caller gives:**

- The pages of one epoch as `lignin_store::v2::Pages`, the same to the
  first call and to the third, and the root of that epoch's flat tree
  (M37). It is the epoch that the group's changes were made over: every
  place that the group states is the place of a record in it (G1, G2).
- A group that keeps G1 to G8 (`maker::group`). Of these the maker sees
  G4, G6 and G8 whole and the others where the pages that it reads show
  them (M38). Five things it takes as they are given, and a group that
  is wrong in one of them is laid out into pages that need not be a
  store: that a node stated with no record in the epoch below has none
  there; what is said of a node with no entry whose page is not read;
  that the record which named a removed node has an entry, where that
  record's page is not read; the generation of a removed node that was
  the root of a Merk no record hosted; and that the row of a Merk that
  ended is removed, and that a root stated with no node has none.
- Of G5 to G8, what a caller has to make sure of itself:
  - **G5.** An entry states the generation of the Merk it is reached in.
    Where a removed node had its value outside its record, its Merk is
    one that the group reaches or names as a root, also a Merk that has
    no node left: it is then a root with no node (M39).
  - **G6.** The flat rows that changed, in the order of their keys, each
    once.
  - **G7.** No row that names a root. The maker writes the row of every
    root that the group names, with the place that the root's record has
    after the group and with what M55 says of its Merk (M59). The root
    says the key of its row and what the row holds beside the root. A
    root with no node and no row is of a Merk that ended, and the group
    removes the row that named it among the rows of G6.
  - **G8.** The root Merk among the roots, once, in every group, also in
    one that changed nothing of it.
- **A Merk of one generation is named once in a group:** by one record
  that hosts it, or as one root. Two records with an entry that host a
  Merk of the same generation, or such a record and a root of the
  group, are refused (`GroupFault::MerkTwice`): an entry that states
  hashes alone hosts what its record in the epoch below hosts. A record
  that no longer hosts a Merk is stated without it.
- To `Layout::write`, the `Places` of the store's session whose
  write-back this is to be.
- To `lay_out_relaying`, the `Pass` and the count of pages. The layout
  does not change the pass (M65), and makes no further page of the
  pass once the pass stands still (M85).

**What the caller keeps from a write-back that was carried out:**

- The place of every node that the moved list of the write-back names
  (M45): the next group states it (G1, G2). A node that the list does
  not name has the place it had.
- Of each root that the group named, what `Made::roots` gives in the
  group's order (M62): the place of its record, and whether every value
  of its Merk lies in value pages of the Merk's own. The next group
  that names the root states both (`RootBy`).
- The `Pass`, told of the write-back with `Pass::taken`. A pass that was
  not told makes pages as good and moves records that need not move
  (M72).

**What the caller never does:**

- It gives no group over other pages than those of the epoch that the
  group's places are of, and no other pages to `name_top` than to the
  layout.
- It carries out no write-back of a layout once another write-back was
  carried out over the same epoch: the layout is made anew over the new
  epoch, with the places of that epoch.
- It writes no row that names a root (G7), and gives no row twice (G6).
- It gives no group again as it is that was refused by a rule's name:
  the group is wrong, not the call.

**The errors that a caller can meet, and what to do:**

| Error | From | What it says | What the caller does |
|---|---|---|---|
| `MakeError::Group(fault)` | `lay_out` | The group breaks the rule that `fault` names (`GroupFault`, G1 to G8; `MerkTwice`). | Nothing was taken. The fault is in what made the group: the group is not given again as it is. |
| `MakeError::TooManyHosted` | `lay_out` | An entry states the Merks that its node hosts and gives none, or more than four. | The same. |
| `MakeError::Store(error)` | every call | The store answered a read of a page, or a call for a number or a place, with this error. | What the store's document says of that error (`v2-store.md`). After `lay_out` nothing was taken. After `Layout::write` the numbers and places that were taken are the session's, and the session ends without a write-back. |
| `MakeError::Format(error)` | every call | A page that was read is not of the kind or the form that its use needs, or a record or a page cannot be built from what the group states: a value of 4 GiB or more, among them. | Where the group states it, the fault is in what made the group. Otherwise the pages are ones that no builder made: as the next line. |
| `MakeError::TooDeep`, `MakeError::FlatLevel` | `lay_out` | A way by key passed more than 257 records, or a page of the flat tree is not one level under its branch (M82): the links lead in a round, or the pages are ones that no builder made. | Nothing was taken, and the next layout is not touched by it. The caller cannot mend it and gives the group no second time: the store is one that the walk refuses (section 8), and it is the walk that says where. |
| `MakeError::Broken(what)` | every call | The maker's own account of what it holds is not what it has to be: a fault of its code, a group that is wrong in one of the five things above, or pages that no builder made. | No write-back is carried out. After `Layout::write` the session ends without one. |

`MakeError::{Shape, NoSuchMerk, Unfinished, Stopped, KeyOrder, RowOrder}`
are the bulk builder's. A caller of the maker of one group does not meet
them.

## 10. Measured

One run each of `lignin-testkit`'s example `v2_bulk` on a kept RocksDB store
of each state, into a store in memory, on Linux on x86-64. The figures are
counts. The states: the reference workload of one million documents with
two indexed properties, aged by two million steps ("two-property"), and one
state each of testnet's and of mainnet's chain.

Every run walked its pages whole (section 8), found no lost page and no
unnamed value, remade Merk's record of every node from the pages and held it
to the record in RocksDB byte for byte, and held Merk's hash of the remade
root record to GroveDB's root hash. The runs under a budget on testnet's
state and the run at 128 MiB on the two-property state were walked and not
held to RocksDB.

In one piece:

| | mainnet | testnet | two-property |
| --- | --- | --- | --- |
| nodes | 780,962 | 2,318,719 | 4,020,007 |
| at 100%: spine pages; their fill | 17,760; 98.72% | 58,526; 98.59% | 116,020; 98.50% |
| at 100%: pages of the store; a way, mean and longest | 23,409; 5.365 and 10 | 168,326; 5.889 and 14 | 241,022; 5.270 and 9 |
| at 90%: spine pages; their fill | 19,771; 88.69% | 65,171; 88.58% | 129,132; 88.50% |
| at 90%: pages of the store; a way, mean and longest | 25,480; 5.508 and 10 | 175,045; 6.125 and 15 | 254,134; 5.391 and 10 |
| the builder held at most, by its account (M23) | 225.8 MiB | 677.0 MiB | 1,233.7 MiB |

A way is counted for each record that hosts nothing, once. The pages of a
value that lies outside its record are not counted.

Under a budget, at 90% (M25):

| | budget | early layouts | spine pages; their fill | a way, mean and longest |
| --- | --- | --- | --- | --- |
| mainnet | 512 MiB | 0 | 19,771; 88.69% | 5.508 and 10 |
| | 128 MiB | 2 | 19,774; 88.69% | 5.874 and 11 |
| testnet | 512 MiB | 1 | 65,180; 88.59% | 6.129 and 14 |
| | 128 MiB | 12 | 65,181; 88.53% | 6.615 and 15 |
| two-property | 512 MiB | 3 | 129,185; 88.49% | 5.810 and 10 |
| | 128 MiB | 14 | 129,116; 88.47% | 5.936 and 11 |

So the default budget costs mainnet's state nothing and testnet's 0.004 of a
page, and it costs the two-property state 0.42 of a page on a way in the
mean.

### The reference load beside today's loader

The grove of the reference workload as GroveDB builds it on RocksDB, before
any aging: a million documents in 2,020,007 nodes of 20,007 Merks, with
1,000,001 values outside their records. It was given to today's bulk loader
(`lignin_tree::bulk::Loader`, by `lignin-testkit`'s test
`the_reference_workload_loads_within_the_time_and_fill`, into pages of
32 KiB) and to the bulk builder (by the example `v2_bulk`), on one virtual
machine, Linux on x86-64. The directory of the grove on RocksDB had 1,022.7
to 1,024.1 MB over the runs, each of which opens it.

| | today's loader | the bulk builder at 90% | at 100% |
| --- | --- | --- | --- |
| pages of nodes; their fill | 12,525; 95.69% | 86,063; 88.08% | 77,285; 98.09% |
| pages of values | a value log | 125,000 and one shared | 125,000 and one shared |
| bytes | 771.3 MB: 312.3 of segments, 459.0 of value log | 864.5 MB | 828.6 MB |
| a way, mean and longest | | 5.228 and 10 | 5.095 and 10 |
| instructions of the load, in 10⁹, of two turns | 42.96 and 42.94 | 12.45 and 12.46 | 12.34 and 12.35 |

The builder's columns are in one piece, under a budget of 2 GiB: it held
653.4 MiB at most by its account. Under the default budget it laid out early
once, held 448.0 MiB at most, made 86,132 spine pages and 125,001 value
pages, and took 13.46 × 10⁹ instructions in each of two turns. Its bytes
are those of its pages; the page store's table, manifest and journal are
not in them.

The instructions are those of user space of the whole process
(`perf stat -e instructions:u`), each as the difference of two runs on the
same grove: for today's loader a run that reads the grove and loads it less
a run that only reads it, for the builder a feed less the feeder's walk
alone (`lignin_testkit::maker::feed::walk_only`). The second turn of each
run gave the count of its first within 0.03%, and each difference within
0.09%. The two differences are not of the same work: today's loader made
5,060,021 hashes and wrote and synced its files, and the builder was given
every hash and wrote its pages to a store in memory.

Of the 57.2 MB that the builder at 100% has above today's loader, 53.0 MB
are value pages. A document of this workload is a value of 441 bytes and
its entry in a value page has 483, with the identity, the length of Merk's
record and the key of its node, so a page with 4,078 bytes of room holds
eight and is 94.75% full; today's value log keeps such a value in 459
bytes.

### Into a store of pages on a disk

The three feeds at 90% under a budget of 2 GiB once more, with their pages
given to the making of a store of pages in a directory on a disk
(`lignin_store::v2::Store::make`, by the example's `--store`). The store
was then opened again, and what is said above of a run was held through
what that open reads: the walk, every record against RocksDB, the root
hash. The making refused nothing, and the store verified itself.

| | mainnet | testnet | two-property |
| --- | --- | --- | --- |
| pages of the feed | 25,480 | 175,045 | 254,134 |
| pages of the top, by level | 1, 25 and 293 | 1, 29 and 434 | 1, 26 and 561 |
| bytes of the directory | 104,481,010 | 717,721,862 | 1,041,993,998 |
| of them in pages of the store's own | 114,688 | 737,280 | 1,060,864 |

The pages of the feed, their fill and the ways are those of the tables
above, to the page. The example prints the bytes of the directory. How
they are split is from a listing of the directory's files after each run:
the page file holds the pages of the feed and the pages of the store's
own, which are its table and its free map, 28, 180 and 259 pages; beside
the page file the directory holds a manifest, a journal and a log of 242
to 270 bytes together.

### A state grown node by node

The nodes of each chain's state, read from the store that the bulk
builder made of it at 90%, were put one by one into a forest with no
node and written back through the maker of one group (the example
`v2_age grow`): four nodes a step, two hundred steps a write-back, one
page of the relayout a step, into a store in memory. Once in the order
of the keys, a hosted Merk's nodes behind their host, and once in a
random order in which no node comes before its host. Every run walked
its pages at the end and held each record to the place the forest has
it at, with no value without a record and no page that nothing names.
One run each, on a virtual machine, Linux on x86-64; the figures are
counts. The grown store holds no flat row but the root Merk's, which the
bulk builder's store holds (4.5 MB on mainnet's state, 4.0 MB on
testnet's). The tables of the kept RocksDB store of the state have
115.8 MB (mainnet, in 9 files) and 759.6 MB (testnet, in 24).

| | mainnet, key order | mainnet, random | testnet, key order | testnet, random |
| --- | --- | --- | --- | --- |
| steps; images written | 195,241; 435,012 | 195,241; 811,889 | 579,680; 1,366,497 | 579,680; 2,005,689 |
| MB of pages at the end | 104.4 | 102.0 | 733.0 | 727.5 |
| of the bytes of RocksDB's tables | 0.902 | 0.881 | 0.965 | 0.958 |
| spine pages; their fill | 20,177; 86.9% | 19,772; 88.7% | 67,062; 86.1% | 65,277; 88.5% |
| value pages of Merks' own: Merks with a value in one; pages; fill | 122; 4,317; 73.9% | 122; 4,145; 77.0% | 969; 49,217; 72.6% | 969; 49,151; 72.7% |
| shared value pages: Merks with a value in one; pages; fill | 1,038; 299; 72.2% | 1,038; 292; 73.9% | 19,018; 5,031; 64.3% | 19,018; 5,538; 58.1% |
| pages of long values | 691 | 691 | 57,640 | 57,640 |
| a way, mean and longest | 6.016 and 15 | 5.942 and 17 | 6.774 and 18 | 6.467 and 18 |
| the same in the bulk builder's store | 5.508 and 10 | 5.508 and 10 | 6.125 and 15 | 6.125 and 15 |
| written a step, the mean of the run: spine pages; value pages; pages of long values; bytes | 2.200; 0.024; 0.004; 9,126 | 4.090; 0.064; 0.004; 17,033 | 2.162; 0.096; 0.099; 9,656 | 3.222; 0.139; 0.099; 14,172 |
| bytes a step by tenth of the run, the least and the most | 7,503 and 10,385 | 10,142 and 22,923 | 8,328 and 13,473 | 8,623 and 25,527 |
| of the spine pages: new for the relayout; made for a record that names what it took | 0.996; 0.819 | 0.996; 0.708 | 0.998; 0.782 | 0.999; 0.774 |
| one read of 100 separate keys: spine and value pages; bytes | 314 and 10; 1,327,104 | 312 and 9; 1,314,816 | 341 and 9; 1,433,600 | 345 and 9; 1,449,984 |

A way is counted as in the tables above, for each record that hosts
nothing.

What the table shows of the rules:

- **A grown spine is 86.1 to 88.7% full where the bulk builder's at 90%
  is 88.6 to 88.7%, and a way in it is 0.34 to 0.65 of a page longer.**
  The relayout (section 9.6) keeps the fill within three points of the
  builder's, and within a tenth of a point in the random orders; it does
  not lay the levels out as the builder does in one piece.
- **A Merk that comes in one piece with half a page of values gets pages
  of its own** (M83). In both orders of these runs a Merk comes in one
  piece: in key order whole behind its host, 800 nodes a write-back, and
  in random order every node that was drawn before its host comes with
  the host. A Merk whose first values come with such a piece is read
  whole, however many nodes the piece has, since they are the group's:
  122 Merks of mainnet's state and 969 of testnet's have pages of their
  own, as many in either order. No Merk of more than 64 nodes on
  mainnet's state has half a page of entries in shared pages; on
  testnet's 5 to 7 have, 0.24 to 0.32 MB together, of which the one with
  the most has 541 nodes, 409 of them with a value in a shared page. A
  count of the driver gives these Merks, by the kind of the page that
  holds each entry, and the end of section 9.3 names the Merks that the
  rules leave so. The bulk builder gives a Merk with half a page of
  values pages of its own whatever its nodes come to (M14).
- **A Merk's own pages are 73 to 77% full, and in key order 73 to 74%.**
  In key order each new value goes into its Merk's last page, and a
  page that holds too much shares with the pages around it or becomes
  one more with them (M48). A rule for an append, under which a value
  above every key of its Merk's last page begins a new page where the
  last is full and leaves that one as it is, is open. It changes a
  rule that every layout here was measured with, and no run here has
  it.

The random order of the table is one draw. The same run under eight
seeds on mainnet's state and under four on testnet's, the table's
among them, each walked and held to the forest as above:

| | mainnet, eight seeds | testnet, four seeds |
| --- | --- | --- |
| MB of pages at the end | 101.5, 101.6, 101.8, 102.0, 102.6, 102.7, 103.4, 107.7 | 725.0, 726.4, 726.9, 727.5 |
| bytes written a step, the mean of the run | 11,221 to 19,859 | 14,172 to 22,346 |
| spine pages; their fill | 19,772 to 20,239 and once 21,166; 86.7 to 88.7% and once 82.9% | 65,277 to 65,975; 87.5 to 88.5% |
| value pages of Merks' own; shared value pages | 3,995 to 4,256; 283 to 292 | 48,796 to 49,151; 5,043 to 5,538 |
| Merks of more than 64 nodes with half a page or more of entries in shared pages | none | 5 to 8, with 0.17 to 0.26 MB |

The eight stores of mainnet's state have 4,284 to 4,545 value pages and
19,772 to 21,166 spine pages, the four of testnet's 53,839 to 54,689 and
65,277 to 65,975. The seed with 107.7 MB ends with 1,602 of its 21,166
spine pages under half full, where the other seven end with 228 to 362.
That count rises and falls within a run: the same seed has 1,217 such
pages at three tenths of its run and 88 a tenth later, and the seed of
the table above has 1,400 at nine tenths and 228 at its end. A pass of
the relayout goes on by one page a step (section 9.6), and a page that
the groups left under half full stays so until the pass takes its
records. The same seed wrote the fewest images of the eight, 534,847
where the others wrote 682,136 to 946,596.

### A store that ages through the maker

The reference workload of one million documents, with one indexed
property ("one-property") and with two, each aged by two million steps
on RocksDB and fed to the bulk builder at 90% into a store of pages in a
directory, was aged by two million further steps of the same run through
the maker of one group (the example `v2_age age`). A step is one state
transition, a create, a delete or a replacement of a document of 441
bytes, two creates and two deletes in five; twenty steps are a commit
and two hundred a write-back, with one page of the relayout a step. One
run each, on a virtual machine, Linux on x86-64, the directory in a file
system in memory. The figures are counts.

| | one-property | two-property |
| --- | --- | --- |
| nodes | 2,020,007 | 4,020,007 |
| write-backs; images written | 10,000; 19,209,693 | 10,000; 20,538,360 |
| spine pages and their fill: before | 86,065; 88.1% | 129,132; 88.5% |
| after 200,000 steps | 86,951; 87.2% | 134,186; 85.2% |
| after 2,000,000 | 87,075; 87.1% | 133,540; 85.3% |
| value pages of the root Merk's own and their fill: before | 125,000; 94.8% | 125,000; 94.8% |
| after 200,000 steps | 144,747; 81.8% | 144,747; 81.8% |
| after 2,000,000 | 147,003; 80.6% | 147,003; 80.6% |
| MB of pages: before; from 600,000 steps on; the most | 864.5; 958 to 959; 960.5 | 1,040.9; 1,142 to 1,152; 1,152.5 |
| written a step over the last 200,000 steps: spine pages; value pages; bytes | 8.281; 1.310; 39,285 | 8.955; 1.310; 42,043 |
| of the spine pages: new for the relayout; made for a record that names what it took | 1.000; 0.773 | 1.000; 0.762 |
| a way after the first 20,000 steps, mean and longest | 5.315 and 13 | 5.485 and 13 |
| a way after 2,000,000 steps | 5.344 and 12 | 5.709 and 13 |
| one read of 100 separate keys at the end: spine and value pages; bytes | 323 and 44; 1,503,232 | 355 and 44; 1,634,304 |
| a range of 100 at the end: spine and value pages; bytes | 11 and 16; 110,592 | 12 and 16; 114,688 |

The value pages made a step, by 200,000 steps, the same on both states,
which have the same documents: 1.579, 1.339, 1.320, 1.314, 1.314, 1.310,
1.313, 1.311, 1.312, 1.310. Of them 0.102 to 0.106 were made for nothing
but the length that an entry states (M76).

- **The store stops growing.** The value pages go from 94.8% full, as
  the builder made them, to 80.6%, and stay there: from 600,000 steps on
  they are between 146,900 and 147,073. The spine stays where it was
  after the first 200,000 steps, 87.1 to 87.3% full on the one-property
  state and 85.1 to 86.4% on the two-property state.
- **A way grows by 0.03 of a page on the one-property state and by 0.22
  on the two-property state** over two million steps, with the relayout
  at one page a step.

The rule for a Merk that is read whole (M83) changes no count of these
two runs: with it each prints the counts that it prints without it,
line by line. Twenty thousand steps more on each of the two aged
stores make the same images with it as without it, 188,879 and
195,897, and the process runs 0.06% and 0.03% fewer instructions with
it. The rows of the next two sections were taken without it.

### The maker's share of a step beside RocksDB's

The two aged stores of the table above, and RocksDB's store of each
state aged by the same two million further steps (`lignin-bench age`),
were each aged by 200,000 steps more: on one virtual machine with eight
processors, Linux on x86-64, every store in a file system in memory,
where no write and no sync waits. The machine is shared and its times
move from one run to the next, so the sides were taken in turn: three
rounds, in each of them one run of every side, and each run of the
maker is held against RocksDB's run of the same round. A row gives the
middle run with the least and the most. Instructions are those of user
space and of the kernel together.

- **The maker's side** is taken from the call graphs of every thread of
  the example's process, sampled by the processor's clock 2.5 ms apart
  and, apart from that, by instructions. It is the samples in the
  maker's calls (`lay_out_relaying`, or `lay_out` without the relayout,
  then `Layout::write` and `Written::name_top`), those in the store's
  calls (the pages it reads for a layout, a write-back with its session
  and the threads that write its runs, the hand-over, its record of a
  commit and the cut of its log), and those in what the run does around
  these calls for a write-back. The steps themselves are not in it: the
  driver applies them to a forest in memory, which answers for the
  layer, and that work stands where a writer's would. Nor are the
  example's reading of the store at its start and its counts at its
  end. So no state transition is in it: no GroveDB and no hash of Merk.
  The store had four writes in flight (`Options::writes_in_flight`,
  the example's `--writes-in-flight 4`).
- **RocksDB's side** is the whole process of the bench, every thread,
  those of its flushes and compactions among them, to the end of its
  background work, less the same process over twenty steps: GroveDB
  applies the same steps to RocksDB, one transaction a block of twenty.

So a ratio below is the maker's share of a step beside all that RocksDB
does for one. It is not a row of writes: what a transition itself costs
on the new store is the work of a writer's thread, which is not in the
maker's side.

| | one-property | two-property |
| --- | --- | --- |
| RocksDB: flushes; compactions of the run | 73; 28 | 88; 32 |
| ms of processor time a step: middle; least and most | 0.446; 0.443 and 0.544 | 0.848; 0.751 and 0.851 |
| million instructions a step | 4.577 | 6.836 |
| the maker with the relayout, written a step: spine pages; value pages; bytes | 8.177; 1.310; 38,860 | 8.758; 1.310; 41,239 |
| ms a step: middle; least and most | 0.190; 0.186 and 0.193 | 0.345; 0.265 and 0.411 |
| of the middle: user; kernel | 0.158; 0.032 | 0.281; 0.064 |
| of RocksDB's run of the same round, by round | 0.435, 0.416, 0.349 | 0.405, 0.547, 0.313 |
| million instructions a step; of RocksDB's | 0.761; 0.166 | 0.978; 0.143 |
| a page made: thousand instructions; µs of processor time | 80.2; 20.0 | 97.2; 34.2 |
| the maker without the relayout, written a step: spine pages; value pages; bytes | 6.503; 1.310; 32,002 | 7.087; 1.310; 34,397 |
| ms a step: middle; least and most | 0.154; 0.126 and 0.218 | 0.282; 0.261 and 0.297 |
| of RocksDB's run of the same round, by round | 0.346, 0.282, 0.400 | 0.349, 0.347, 0.332 |
| million instructions a step; of RocksDB's | 0.606; 0.132 | 0.775; 0.113 |

RocksDB's own log of its two million further steps names 725 flushes
and 278 compactions on the one-property state, 97 of them into its last
level, and 878 and 319, 99 of them, on the two-property state. A run of
200,000 steps has a tenth of each, within one.

The middle run with the relayout by part, ms of processor time a step,
user and kernel:

| | one-property | two-property |
| --- | --- | --- |
| laying out (`lay_out_relaying`) | 0.077 and 0.010 | 0.143 and 0.013 |
| of it: pages read from the store and taken into records | 0.028 and 0.010 | 0.046 and 0.013 |
| of it: the layer's answers | 0.016 and 0.000 | 0.029 and 0.000 |
| of it: planning and layout | 0.033 and 0.000 | 0.069 and 0.000 |
| the images with their checksums (`Layout::write`) | 0.043 and 0.001 | 0.079 and 0.000 |
| the store's write-back: the calling thread | 0.021 and 0.000 | 0.029 and 0.000 |
| the store's write-back: the threads that write the runs | 0.001 and 0.021 | 0.001 and 0.051 |
| what the run does around the calls | 0.013 and 0.000 | 0.023 and 0.000 |

- **The maker's share is 0.17 and 0.14 of RocksDB's step in instructions
  on the two states, and 0.42 and 0.41 in processor time** in the middle
  round, with the relayout at one page a step. Its share of the time is
  2.5 and 2.8 times its share of the instructions. The kernel has 0.17
  and 0.19 of the maker's side's time, in the reads of pages and in the
  threads that write.
- **The relayout adds a quarter to the maker's work.** On the
  one-property state it adds 1.674 spine pages a step to 6.503: the new
  page, and 0.675 pages that are made for a record that names what the
  relayout took; 0.470 pages a step that lost records to it went whole
  into another. It adds 0.155 million instructions a step to 0.606, and
  the run with it took 1.257 of the time of the run without it in the
  middle round (0.871 to 1.475). On the two-property state it adds 1.671
  spine pages to 7.087, 0.552 of them for such records, with 0.515
  pages a step gone whole into another, and 0.203 million instructions
  to 0.775; in time 1.161 (0.941 to 1.575).
- **A run of 20,000 steps after a start is not this row.** It begins its
  pass of the relayout at the top, where the records that name what the
  pass takes lie in pages that the pass makes anyway, so it writes 0.10
  to 0.11 pages a step for them, and 0.77 and 0.57 of a page a step
  fewer in all on the two states; and it begins with no page in memory,
  so a page costs it 90.0 thousand instructions on the one-property
  state, where the longer run has 80.2, and 99.1 on the two-property
  state, where that has 97.2.
- **A run on the aged store took 1.045 (two-property) and 0.952
  (one-property) of the time of a run on the fresh one in the middle
  round, and 1.005 and 0.932 of its instructions.** Over 20,000 steps,
  the sides in turn, against the store as the bulk builder made it: on
  the two-property state four rounds, from 0.815 to 1.065 of the fresh
  store's time; on the one-property state five rounds, from 0.878 to
  1.240. The builder's value pages are 94.8% full and split under the
  first steps: the fresh store writes 2.104 value pages a step where the
  aged one writes 1.308, on both states, and on the two-property state
  7.691 spine pages where the aged one writes 8.187.

### The ways of writing a write-back

The store writes the images of a write-back in runs of pages that lie
one behind the other, at most `Options::writes_in_flight` writes at once
(`v2-store.md`, W12). The example sets that number
(`--writes-in-flight`) and can cut every run into writes of one page
(`--write-by page`). On the aged two-property store a write-back of 200
steps has 2,014 images in 1,985 runs, 1.01 pages a run; on the store as
the bulk builder made it a run has 1.24 pages.

In memory, where no write waits, three ways within the sitting above
(200,000 steps, three rounds):

| | in runs, 4 in flight | one write a page, 1 in flight | in runs, 8 in flight |
| --- | --- | --- | --- |
| ms of processor time a step: middle; least and most | 0.345; 0.265 and 0.411 | 0.272; 0.265 and 0.306 | 0.335; 0.295 and 0.355 |
| of the middle: user; kernel | 0.281; 0.064 | 0.249; 0.024 | 0.253; 0.082 |
| the kernel's time for the writes of the runs, in the middle run | 0.051 | 0.012 | 0.069 |
| of RocksDB's run of the same round, by round | 0.405, 0.547, 0.313 | 0.312, 0.363, 0.361 | 0.417, 0.446, 0.347 |
| million instructions a step | 0.978 | 0.953 | 0.982 |

On a disk: the same store with its directory on ext4 on the virtual
machine's own disk, where a synced write of 4 KiB took 0.23 to 0.28 ms
and the store's pages were in the page cache. 20,000 steps a run, which
are 100 write-backs of 1,899 images in 1,872 runs; six rounds of the
three ways, the order moved on by one from round to round. The time on
the wall is the example's own, taken around its calls; every run was
sampled as above, 0.25 ms apart.

| in runs, writes in flight | 1 | 2 | 4 |
| --- | --- | --- | --- |
| a write-back on the wall, ms: middle; least and most | 69.3; 61.2 and 74.1 | 66.1; 50.2 and 75.1 | 67.4; 55.2 and 80.4 |
| of it the store's calls | 28.2; 25.3 and 30.4 | 25.9; 20.8 and 30.0 | 27.7; 22.9 and 35.0 |
| the store's calls over the maker's of the same run | 0.69; 0.68 and 0.71 | 0.66; 0.64 and 0.71 | 0.70; 0.67 and 0.77 |
| ms of processor time a step, all threads | 0.305; 0.272 and 0.324 | 0.323; 0.250 and 0.363 | 0.388; 0.326 and 0.438 |
| of the middle run, the store's write-back: user; kernel | 0.025; 0.081 | 0.024; 0.103 | 0.025; 0.170 |
| of that kernel time, the writes of the runs | 0.033 | 0.057 | 0.121 |
| million instructions a step | 1.137 | 1.147 | 1.187 |

- **With two or four writes in flight the middle write-back took less
  time on the wall than with one, by less than the rounds of one way
  differ, and more processor time.** In the middle a write-back took
  69.3 ms with one write in flight, 66.1 with two and 67.4 with four,
  and the six runs of one way lie 13 to 25 ms apart. The writes are
  buffered, so what waits on this disk is the sync, which is one call
  whatever is in flight. The store's part of a write-back with four in
  flight was 0.95, 0.93, 1.05, 0.91, 0.85 and 1.15 of its part with one,
  round by round. The run with four took 1.08 to 1.35 of the processor
  time of the run with one, 1.24 in the middle, and the difference is
  the kernel's time in the threads that write: the same 1,872 writes
  cost 0.033 ms a step from one thread and 0.121 from four. In a sitting
  of three rounds in one order, eight in flight cost 0.31 ms a step in
  the store's calls where one cost 0.12. A disk on which the writes
  themselves wait was not measured.
- **Runs save 29 calls in 2,014 a write-back on the aged store,** where a
  run is 1.01 pages. In the sitting of three rounds on the disk one
  write a page cost 0.116 ms a step in the store's calls and runs with
  one in flight 0.124.
- **A write-back is done in about half the time of its steps.** With one
  write in flight it took 61 to 74 ms on the wall for 200 steps: in the
  middle run 27 ms to lay out, 14 for the images and 28 in the store's
  calls. RocksDB took 140 to 170 ms of processor time for 200 steps of
  this state on that machine.
- **On the disk a step takes 1.14 million instructions where it takes
  0.93 in memory,** with one write in flight over 20,000 steps: the
  difference is the kernel's, in the store's write-back.

### One group that makes a long layer

A root Merk with one node that hosts a Merk, written back; then nodes
that come into the hosted Merk in one group, in the order of their keys
or in an order that goes through them by a stride, and are written back
by one layout into a store in memory (the run
`a_long_layer_as_the_variable_asks_is_written_back` of the tests of the
forest, in a release build of one codegen unit). A key has four bytes
and a value twenty, in its record. The instructions are those of user
space of the whole process (`perf stat -e instructions:u`), a run that
puts the nodes and writes them back less a run that only puts them: the
group, its layout, the images, the store in memory and the forest's
taking of the places. One run each, Linux on x86-64; the figures are
counts. "Before" is the maker without M84, at the commit before it,
with the same run.

| nodes in the group | 1,000 | 4,000 | 16,000 | 65,536 |
| --- | --- | --- | --- | --- |
| spine pages made, key order; shuffled | 32; 37 | 125; 148 | 500; 505 | 2,048; 2,160 |
| million instructions, key order: before; with M84 | 37.4; 12.4 | 361.9; 56.1 | 4,520.8; 255.1 | 63,328.2; 1,182.7 |
| shuffled: before; with M84 | 38.1; 12.8 | 363.4; 59.2 | 4,251.1; 260.2 | 64,222.6; 1,172.7 |
| thousand instructions a node with M84, key order; shuffled | 12.4; 12.8 | 14.0; 14.8 | 15.9; 16.3 | 18.0; 17.9 |
| records looked at, key order; a node | 18,322; 18.3 | 100,101; 25.0 | 512,353; 32.0 | 2,584,953; 39.4 |

- **With M84 a node of a long layer costs 12.4 to 18.0 thousand
  instructions, and 1.5 to 2.1 more for each time the layer is four
  times as long.** Before, the cost grew with the square of the nodes:
  37.4 thousand instructions a node at 1,000 nodes and 966 at 65,536,
  where the whole group took 63.3 thousand million.
- **The pages are the same.** Every write-back of the maker's tests,
  4,109 of 46 tests with the random groups of the model test among
  them, was written with a digest of everything it states,
  by the maker before M84 and with it, in a build that checks and in a
  release build: the same digests, line by line. So were the
  write-backs of the grown and aged runs below. The digests were
  written by a change of the stores of the tests and of the example
  that is not kept. They find a layout that differs: with the subtrees
  that make the room tried in the order of the page's records (the
  sixth line of "The cut of a page, taken out" in section 11), which
  one test fails, 3,167 of the 4,109 digests are not the old maker's,
  in 10 tests.
- **Nodes that host Merks with no node, and values outside the
  records.** 65,536 nodes that each host a Merk with no node, in one
  group: 1,323.7 and 1,304.2 million instructions in key order and
  shuffled, where the maker before took 63.5 and 64.3 thousand
  million. 16,000 nodes with a value of 441 bytes each, which the
  layout gives value pages of the Merk's own (M83): 325.7 and 336.2
  million, before 4,591.1 and 4,333.6.
- **With M85 a pass that would begin with one of these groups stands
  still, and the layout is the one with no pass.** With M84 alone the
  pass takes records at the top of the new Merk out of the one page.
  What the page keeps then hangs from them as many small trees, and
  while the page holds much more than it may none of them makes the
  room: a cut moves the one nearest to half of the page, a small one,
  to a new page, and the page's records are looked at again for the
  next. In key order the group of 65,536 nodes with a pass of 200 pages
  gives the pass 5,200 records, is looked at 112.8 million times and
  makes 6,059 spine pages. The table below has the group with a pass
  that begins with it, with M84 alone and with M85. With M85 the pass
  makes no page, and the spine pages, the cuts and the looks of each
  group are those of the same group with no pass; so are the
  instructions, to the million.
- **The runs of this section do not meet the rule.** In the grown and
  aged runs below, the fullest page that a pass took a record out of
  held 854 records where the state is grown in key order, 818 where it
  is grown in a random order, and 42 in the aging run; in the tests of
  the maker that were there before M85 it held 48. In none of them does
  a pass stand still, and every write-back has the digest that it has
  with M84 alone: 977, 977 and 100 of the three runs, and 4,122 of
  those tests in each build. A full write-back of the growth in key
  order brings 800 nodes and gives the pass 200 pages. In key order a
  group of 4,000 nodes with a pass of 200 pages is relaid into 113
  spine pages with M84 alone; with M85 the pass stands still and the
  layout makes 125. What a pass leaves so it can take in the layouts
  after: the tests of M85 hold a pass that stood still to every record
  afterwards (section 11). A pass asks of each record that it takes how
  many records its page holds. The aging run takes 58,935 and 58,936
  million instructions of user space in two runs with M84 alone and
  58,939 in both with M85, 5 to 6 parts in a hundred thousand more. The
  state grown in key order takes 111,774 million with M84 alone and
  111,841 million with M85, and in a random order 146,880 and 146,834;
  a second measurement with M85 gave 111,825 and 146,903.

| nodes in the group; pages of the pass | key order, million instructions: M84 alone; with M85 | spine pages made: M84 alone; with M85 | shuffled, million instructions | spine pages made |
| --- | --- | --- | --- | --- |
| 16,000; 20 | 1,267; 255 | 669; 500 | 1,125; 260 | 689; 505 |
| 65,536; 20 | 5,482; 1,183 | 2,068; 2,048 | 3,877; 1,173 | 2,214; 2,160 |
| 16,000; 200 | 2,141; 255 | 1,911; 500 | 1,658; 260 | 1,620; 505 |
| 65,536; 200 | 26,509; 1,183 | 6,059; 2,048 | 25,835; 1,173 | 5,531; 2,160 |

The groups of the runs above, with and without M84, by the example
`v2_age` in a release build of one codegen unit on a virtual machine,
Linux on x86-64: million instructions of user space of the whole
process, one run each and two of the aging.

| | before | with M84 |
| --- | --- | --- |
| mainnet's state grown in key order, 977 write-backs | 127,056 | 111,603 |
| grown in a random order, 977 write-backs | 152,931 | 146,670 |
| 20,000 steps of the aging run on the one-property store as the bulk builder made it, 100 write-backs | 58,937 | 58,930 |
| the same again | 58,937 | 58,930 |

The kernel's instructions are left out: in the aging runs they are
8.2 to 8.8 thousand million a run and move from run to run by more
than the two makers differ. Every write-back of the three runs has the
same digest before and with M84 (977, 977 and 100 of them), and the
files of the aged store are the same byte for byte.

## 11. Code and tests

The tests are in `lignin-tree/src/maker/tests` unless a file is named.

| Rule | Code | Tests |
| --- | --- | --- |
| M1 | `Bulk::push` | `nodes_out_of_the_order_of_their_keys_are_refused_by_name` |
| M2 | `Bulk::push`, `Bulk::end`, `ShapeError` | `nodes_that_form_no_tree_are_refused_by_name`, `groves_of_every_shape_read_back_as_they_were_given` |
| M3, M4 | `Bulk::push`, `Bulk::place`, `MerkIn` | `a_node_hosts_one_to_four_merks`, `a_merk_is_ended_hosted_and_placed_once`, `a_merk_that_was_placed_is_hosted_by_its_place`, `a_merk_with_no_node_has_no_root_and_no_page` |
| M5 | `Bulk::finish` | `a_builder_that_holds_a_merk_does_not_finish` |
| M6 | `Bulk::push` | `groves_of_every_shape_read_back_as_they_were_given` |
| M7, M30 | `Bulk`, `FlatBulk` | `a_refusal_of_the_store_at_any_call_ends_the_builder` (of each builder), `a_node_that_is_no_record_is_refused_by_the_formats_name` |
| M8, M9, M12 | `pack::plan`, `pack::image` | `a_page_holds_the_top_of_a_tree_level_by_level_as_far_as_it_has_room`, `a_path_passes_about_a_page_for_each_five_levels`, `a_small_merk_lies_in_the_page_of_its_host`, `a_small_merk_is_one_page_that_reads_back` |
| M10, M11 | `Bulk::place`, `Bulk::finish` | `groves_of_every_shape_read_back_as_they_were_given`, `a_grove_of_many_merks_under_a_small_budget_reads_back` |
| M13 | `Bulk` | `the_same_nodes_give_the_same_pages` |
| M14 | `values::OwnPages` | `a_merk_with_half_a_page_of_values_has_pages_of_its_own_in_a_chain`, `half_a_page_of_values_is_where_a_merk_gets_pages_of_its_own` |
| M15 | `values::SharedPages` | `small_merks_whose_roots_are_neighbours_share_a_value_page` |
| M16, M21 | `values::{long_plan, write_long}` | `a_value_longer_than_a_page_is_whole_pages_and_a_tail`, `a_tail_that_does_not_fit_its_entry_goes_into_a_last_page`, `index_pages_of_two_levels_list_what_one_level_cannot`, `a_value_that_is_longer_than_a_leafs_entry_lies_in_pages_of_its_own` |
| M17 | `Bulk::relieve` | `a_large_merk_under_a_small_budget_keeps_its_chains_and_its_fill` |
| M18 | `Bulk::end` | `the_flag_is_set_only_where_every_value_lies_in_the_merks_own_pages`, `one_short_value_in_a_large_merk_is_read_by_a_range_of_its_records`, `a_merk_with_no_node_that_is_open_at_an_early_layout_has_no_flag` |
| M19 | `FlatBulk::push` | `rows_out_of_their_order_are_refused_and_end_the_builder` |
| M20 | `FlatBulk` | `rows_come_back_in_their_order_from_trees_of_one_to_three_levels`, `the_keys_of_a_page_share_its_prefix`, `the_longest_keys_divide_branches_of_two_separators`, `a_key_that_is_longer_than_a_branch_can_divide_is_refused`, `a_tree_with_no_row_has_no_page_and_one_with_one_row_is_a_leaf` |
| M23, M24 | `Bulk::held`, `Bulk::relieve`, `Bulk::stretch` | `a_merk_of_150_000_nodes_is_built_within_its_budget` (`lignin-tree/tests/maker_alloc.rs`, under a counting allocator), `above_its_budget_the_builder_lays_out_what_waits_and_holds_little` |
| M25 | `Bulk::stretch` | `above_its_budget_the_builder_lays_out_what_waits_and_holds_little`, `a_large_merk_under_a_small_budget_keeps_its_chains_and_its_fill`, `a_grove_of_many_merks_under_a_small_budget_reads_back` |
| M27 | `FlatBulk` | `the_builder_of_a_flat_tree_holds_a_page_of_each_level` (`lignin-tree/tests/maker_alloc.rs`) |
| M28, M29 | `Bulk::make`, `values`, `FlatBulk` | `a_small_merk_is_one_page_that_reads_back`, `groves_of_every_shape_read_back_as_they_were_given`, `the_store_in_memory_gives_each_number_and_place_once_and_holds_an_image_to_both` |
| M31 | `check::Walk::merk` | `a_link_that_names_no_record_or_no_page_is_refused`, `a_page_of_another_kind_than_its_link_says_is_refused`, `a_node_with_two_records_and_links_that_go_round_are_refused`, `links_to_the_right_that_lead_deeper_than_a_merk_is_are_refused`, `keys_out_of_order_and_a_wrong_length_of_a_childs_key_are_refused`, `a_value_that_is_not_where_its_record_says_is_refused`, `an_entry_that_states_another_length_of_merks_record_than_its_record_is_refused`, `an_entry_is_held_to_its_record_on_both_sides_of_what_two_bytes_hold`, `a_node_with_two_values_and_a_value_that_nothing_names_are_found` |
| M32 | `check::Walk::merk` | `value_pages_of_a_merks_own_are_held_to_their_chain`, `the_flag_of_a_merks_own_pages_is_held_to_every_value` |
| M33 | `check::Walk` | `the_pages_of_a_long_value_are_held_to_what_its_entry_says` |
| M34 | `check::Walk::flat` | `a_walk_refuses_a_tree_whose_pages_are_not_in_their_order_or_at_their_level` |
| M35 | `check::Walk::{lost, unnamed_values}` | `a_page_that_nothing_names_is_lost`, `a_node_with_two_values_and_a_value_that_nothing_names_are_found` |
| M36 | `check::top` | `the_top_of_the_spine_is_the_pages_from_the_root_level_by_level`, `the_top_names_the_pages_of_the_roots_that_records_host`, `the_walk_of_the_top_refuses_what_is_no_spine` |
| M37, M38 | `group::Group`, `lay_out`, `GroupFault` | `a_group_that_breaks_a_rule_is_refused_by_the_rules_name`: each fault by a group made for it |
| M39 | `lay_out`, `group::RootKind` | `a_forest_that_groups_change_reads_back_after_every_write_back`: roots of each kind, Merks that are gone, a Merk that gets a host later, and subtrees that were dropped and lost nodes in more than one group before their last went are counted |
| M40, M41, M42, M45 | `Layout::{state, split, join, settle, write}` (`make.rs`) | `a_forest_that_groups_change_reads_back_after_every_write_back`: every record at the place the model has from the moved list, with what its entry stated, and the counts of subtrees shared and pages joined; `a_record_that_stays_in_its_page_keeps_its_slot_and_one_that_comes_takes_the_lowest_free`, `a_node_with_something_under_it_though_its_element_is_no_tree_comes_through` |
| M43, M44 | `Layout::movable` | the same test: the bound of each group, its count of pages made for nothing but a subtree that moved, which is zero in every group, and the subtrees that stayed. Two of its runs are ones in which that count is not zero where the rule is taken out: about one group in some thousands is such a group |
| M46, M47 | `Layout::{whole, beside, enter_small, enter_large}` (`make/outside.rs`) | `a_value_goes_into_the_page_of_its_merks_own_that_holds_the_nearest_key_below_it`, `a_value_of_a_large_merk_between_values_in_their_records_goes_to_a_shared_page`, `a_forest_that_groups_change_reads_back_after_every_write_back` |
| M48 | `Layout::{after_insert, spread}` | `a_forest_that_groups_change_reads_back_after_every_write_back`: the walk holds every chain, and pages shared out and became one more |
| M49 | `Layout::{after_delete, vbefore}` | `a_page_that_loses_its_last_value_leaves_and_the_page_before_it_names_the_next`, `a_forest_that_groups_change_reads_back_after_every_write_back` |
| M50 | `Layout::lay_merk` | `a_value_that_replaces_one_in_a_page_of_its_merks_own_takes_its_place` |
| M51 | `Layout::{enter_small, enter_large, shared_with_room}` | `half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own`, `a_value_of_a_large_merk_between_values_in_their_records_goes_to_a_shared_page` |
| M52 | `Layout::repoint` | `half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own`, `a_forest_that_groups_change_reads_back_after_every_write_back` |
| M53, M54 | `Layout::{ventry, give_up_body, lay_values}`, `long_jobs` | `the_pages_of_a_value_longer_than_a_page_are_made_and_given_up_with_it` |
| M55 | `Layout::{lay_merk, lay_values}`, `RootMade` | `a_forest_that_groups_change_reads_back_after_every_write_back` (the walk holds every flag of a Merk with a node, and no Merk without one is said to have its values so), `half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own`, `a_value_that_replaces_one_in_a_page_of_its_merks_own_takes_its_place`, `a_merk_that_loses_every_node_is_not_said_to_have_its_values_in_pages_of_its_own`, `values_that_come_into_a_shared_page_end_what_was_said_of_pages_of_the_merks_own` |
| M56 | `Layout::row` (`make/rows.rs`) | `rows_that_groups_change_read_back_from_the_flat_tree_after_every_write_back`, `a_row_put_as_it_is_changes_no_page_and_rows_that_go_leave_the_row_of_the_root_merk` |
| M57 | `Layout::split_flat` | `rows_that_groups_change_read_back_from_the_flat_tree_after_every_write_back` |
| M58 | `Layout::{settle_flat, join_flat}` | `leaves_that_lost_rows_and_are_under_half_join_the_leaf_beside_them`, `two_leaves_that_fill_more_than_nine_tenths_together_stay_two`, `branches_that_share_out_give_the_branch_above_a_key_that_it_is_held_to`, `a_tree_that_loses_its_last_row_gives_its_page_up` |
| M59 | `lay_out`, `Layout::{root_row, root_value}` | `the_row_of_a_root_follows_the_roots_place_and_a_row_that_stays_as_it_is_is_not_made`, `a_group_that_breaks_a_rule_is_refused_by_the_rules_name`, `a_forest_that_groups_change_reads_back_after_every_write_back` |
| M60, M61, M62 | `Layout::write`, `Written::name_top`, `Made::roots` | `a_forest_that_groups_change_reads_back_after_every_write_back`: the images of every write-back ascend by number and by place, the top that was named is the top of the table that came of it, and each root is said at the place of its node; `a_group_that_changes_rows_alone_names_the_top_of_the_spine_as_it_is` |
| M63 | `lay_out`, `Layout::write` | `a_forest_that_groups_change_reads_back_after_every_write_back`: every group is made twice, and the images, the moved list, the numbers given up, the top and the root of the flat tree are the same |
| M64 | `mem::MemStore::carry_out` | `the_store_in_memory_carries_a_write_back_out_or_changes_nothing` |
| M65 | `Pass`, `Pass::taken`, `lay_out_relaying` (`make/relay.rs`) | `a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again`: a pass beside the groups of a forest, none to six pages with each, and after every group the pages hold what the forest holds; `a_layout_without_the_pass_tells_it_the_pages_that_are_given_up` |
| M66, M67 | `Layout::{relay, of_pass, waits_under}` | `a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once`: after one pass every record of the root Merk and of the Merks that nodes host lies in a page of the pass, each moved once; the first page holds the top of the tree, and a way passes fewer pages than before |
| M68 | `Layout::relay` | `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`, `a_page_under_which_nothing_waits_any_more_is_done_with` |
| M69 | `Layout::relay` | the first test of M68 and the test of M66; `a_forest_with_no_node_begins_no_pass_and_one_node_makes_one_page` |
| M70, M71 | `Layout::{take_for_pass, join_lost, movable}` | `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`: a page that took records is no more than nine tenths full, or nineteen twentieths by M42; every page that was there before the pass is given up; the pages that went into another, the records that moved and the subtrees that stayed are counted on two forests |
| M72 | `Layout::front`, `Pass::taken` | `a_pass_that_was_told_nothing_or_is_of_another_store_makes_pages_as_good` |
| M73 | `lay_out_relaying`, `Pass::taken` | `a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again`: every group is made twice, and the write-backs and the passes after them are the same |
| M74 | `MakeReport` | the same test: the bound of each group; the test of M66: one layout that makes a whole pass reads every spine page once |
| M85 | `Layout::{relay, in_long_page}`, `LONG` (`make/relay.rs`), `MakeReport::relay_stood` | in `tests/forest.rs`: `a_pass_stands_still_before_a_page_that_one_group_filled_and_the_layout_is_the_one_with_no_pass`: the write-back of a long layer with a pass is the one with no pass, image for image, at its count of looks, and the layout after takes every record; `a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after`: a pass that goes on stands still three layouts running, holds no page that is not there and none twice among those that wait, and then goes on and ends; `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more`; `a_pass_that_stood_still_through_several_layouts_takes_every_record_after_them_as_one_that_never_stood`: the same pages and the same pass as a twin that was laid out with no pass; `a_pass_that_stands_still_makes_no_page_more_though_records_wait_under_the_page_before`: the record that stopped the pass hangs from the page that was ended, the first page still names a record that waits, and the twin with no long layer makes pages of them |
| M75 | `Bulk::push`, `LinkIn`, `values::entry` | `groves_of_every_shape_read_back_as_they_were_given`, `a_large_merk_under_a_small_budget_keeps_its_chains_and_its_fill`: the walk holds every entry to the length that its record states (M31); `nodes_that_form_no_tree_are_refused_by_name` |
| M76 | `Layout::{state, restate}` (`make.rs`, `make/outside.rs`) | `a_value_that_stays_under_a_record_of_another_length_has_its_page_made_again`, `an_entry_states_what_its_record_states_on_both_sides_of_the_longest_length_two_bytes_hold`; `a_forest_that_groups_change_reads_back_after_every_write_back` and `what_a_forest_holds_is_what_the_pages_hold_after_every_group`: the walk holds every entry to its record after every group |
| M77 | `Layout::{load, apart, read_of, key, outside, hosted_of}`, `Rec`, `Parts`, `outside::{Ve, Vb}` (`make.rs`, `make/outside.rs`) | every test of the maker of one group, in a build that checks: each record of a page that is read is read whole and what was taken of it held to that; `the_hash_of_a_value_that_an_entry_states_of_a_record_that_keeps_none_makes_the_record_longer` |
| M78 | `Layout::write`, `Way`, `Hashes`; `SpineBuilder::{push_records, push_patched}`, `Patch`, `SpineRecord::{bytes, places}` (`lignin-format/src/v2/spine.rs`) | the format crate: `the_records_of_a_page_go_into_another_image_of_it_in_runs_by_their_bytes`, `a_record_goes_into_an_image_by_its_bytes_with_other_places_and_hashes`; `a_forest_that_groups_change_reads_back_after_every_write_back` and `a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again`: after every group the pages hold what the model holds, hashes and places among it, and in a build that checks every image is held to its parts |
| M79 | `SpineRecord::places`, `SpineBuilder::{push_records, push_patched}`; `check::Walk` | the format crate: `a_wrong_record_under_a_right_checksum_is_refused_or_goes_byte_for_byte`, in a debug and in a release build; its fuzz target `v2_spine`, which puts every record of every page that opens through the copy and the patch |
| M80 | `Layout::{below, used, sum}`, `make/fast.rs` | `the_lowest_page_of_a_set_is_the_one_an_ordered_set_gives`, `numbers_in_a_row_have_places_of_their_own_in_a_table`; every test of the maker of one group, in a build that checks: a sum that is kept is held to the sum |
| M81 | `make/spare.rs` | `a_box_that_was_given_back_holds_the_next_image_and_nothing_of_the_one_before` |
| M86 | `Layout::{name_above, name, named_by, told_before, named_once}`, and `Layout::load` for a page that is read behind the pass | `a_record_that_two_records_read_for_the_group_name_ends_the_layout_by_name`, `a_place_that_two_records_name_ends_the_layout_when_its_record_is_read` (with no relayout no record at the place is read, and the group is laid out), `a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name`, `a_record_that_a_record_of_its_page_and_one_read_before_name_ends_the_layout_by_name`, `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`, in a build with debug assertions and in one without; in the writer's tests (`lignindb/src/writer/tests`), three rules of a hand-over that are taken out each give a group in which two records name one record, and the hand-over ends by the words of this refusal in both builds: `the_histories_that_showed_a_rule_missing_are_held`, `a_host_in_a_dropped_merk_is_given_with_what_the_commits_said_it_hosts` |
| M82 | `Layout::{seek, beside, deeper}` (`make/outside.rs`), `Layout::fchild` (`make/rows.rs`), `check::DEEPEST`, `MakeError::{TooDeep, FlatLevel}` | `links_in_a_round_below_a_record_whose_value_asks_its_neighbours_end_the_layout_by_name`, `links_in_a_round_above_a_value_that_goes_to_another_page_end_the_layout_by_name`, `a_way_by_key_passes_as_many_records_as_the_walk_allows_and_no_more` and `a_flat_page_that_is_not_one_level_under_its_branch_ends_the_layout_by_name`, in a build that checks and in a release build: the first two lay a group out over pages with a round of two records and of three and then over the pages as a builder made them, the third over a Merk with a way of 257 records and one of 258, with no round, and the fourth over a tree with a branch where a leaf has to lie, over one with a round of two pages, and over the tree as a builder makes it; `links_to_the_right_that_lead_deeper_than_a_merk_is_are_refused` holds the walk to the same count |
| M83 | `Layout::{whole, enter_whole, together, own_pages}` (`make/outside.rs`) | `a_merk_that_a_group_makes_with_more_nodes_than_are_read_whole_gets_pages_of_its_own`, `half_a_page_of_values_is_where_a_merk_that_a_group_makes_gets_pages_of_its_own`, `a_merk_with_a_node_that_gets_more_than_are_read_whole_in_one_group_is_laid_whole`, `a_merk_is_read_whole_while_at_most_64_of_its_nodes_were_there_before_the_group`, `a_merk_that_is_laid_whole_with_less_than_half_a_page_keeps_its_values_in_one_shared_page`, `a_merk_with_pages_of_its_own_that_gets_many_nodes_in_one_group_keeps_them_in_its_pages`, `a_merk_of_more_nodes_than_are_read_whole_that_was_there_gets_no_page_of_its_own`; `a_forest_that_groups_change_reads_back_after_every_write_back` (the first group of a run makes Merks of more than 64 nodes: what the rule lays out reads back) |
| M84 | `Layout::{under_each, walked_each, in_page, move_subtree, split, near, read_near}`, `make/fast.rs` (`Met`, `Once`), `MakeReport::looked` | `a_group_that_makes_a_long_layer_looks_at_a_record_a_few_times_for_each_halving_of_its_page` (`tests/forest.rs`), `a_page_in_which_a_record_is_named_twice_is_cut_as_by_a_walk_from_each_record`, `the_records_that_a_walk_met_are_those_of_its_list`, `values_that_come_again_are_taken_once_in_the_order_they_first_came`; `a_forest_that_groups_change_reads_back_after_every_write_back` lays every group out a second time with the sums made by walks and holds the two write-backs to one another byte for byte; every test of the maker of one group, in a build that checks: the sums of a page that is cut are held to the walks |
| The forest in memory | `maker::forest` | `what_a_forest_holds_is_what_the_pages_hold_after_every_group`, `a_merk_that_loses_its_last_node_and_then_its_host_in_one_group_has_ended`, `a_host_that_goes_takes_the_merks_under_its_merk_with_it`, `a_forest_says_where_each_node_hangs_and_gives_a_new_node_the_shape_it_is_told` |
| The runs | `lignin_testkit::maker::{drive, run}` | `the_aging_run_through_the_maker_gives_the_grove_that_grovedb_makes_of_it`, `a_state_that_is_grown_node_by_node_holds_the_state`, `a_tree_that_goes_and_comes_again_is_another_merk_for_the_driver` (`lignin-testkit/tests/v2_drive.rs`) |
| The feeder and the measurement | `lignin_testkit::maker::{feed, measure}` | `the_groves_of_the_corpus_are_fed_and_read_back_as_rocksdb_has_them`, `the_measurement_refuses_pages_that_are_not_the_grove_each_by_its_name`, `the_measurement_refuses_a_grove_that_lost_or_gained_its_only_node`, `a_feed_says_whether_the_builder_or_the_source_stopped_it`, `moves_swaps_and_deletes_leave_a_secondary_no_root_by_its_record_and_a_tree_put_over_a_tree_does`, and of pages that are given, which are measured from the entry of their root Merk (`measure::measure_at`), `pages_that_are_given_are_measured_from_the_entry_of_their_root_merk` (`lignin-testkit/tests/v2_bulk.rs`); a fed store held to the checks of the migrator, as it is and with one thing changed, and read as a migrated one is read: `a_store_that_another_maker_left_is_held_to_what_the_engine_reads_of_it`, `what_reads_a_fed_store_for_a_measurement_reads_a_migrated_one` (`lignin-testkit/tests/migrate_pages.rs`) |
| The builder over the load of an open store, and groups over a Merk in adopted pages | `maker::{bulk, make}` | `a_merk_that_the_bulk_builder_lays_out_over_a_load_of_an_open_store_is_adopted_whole`, `groups_over_a_merk_in_adopted_pages_name_it_by_its_entry_and_then_by_a_host` (`lignin-tree/src/maker/tests/make/adopted.rs`) |
| The migrator into a store of pages, which gives a RocksDB grove at rest to the two builders | `lignin-tools/src/migrate/{page_store, page_run, page_check}` | `lignin-testkit/tests/migrate_pages.rs`: `a_grove_becomes_a_store_of_pages_under_the_name_of_the_target`, `every_grove_of_the_corpus_becomes_a_store_of_pages_that_is_its_source`, `a_power_cut_at_every_change_of_the_run_leaves_no_store_or_a_whole_one`, `a_migration_writes_the_rows_of_the_fringe_as_every_maker_of_a_store_does`, `a_store_with_another_word_in_the_entry_of_a_hosted_merk_or_of_a_carried_prefix_is_not_named` |

M22 and M26 state what the builder does not do; no test holds them.

### Each rule of section 9 taken out

Each line is one change of the code, made alone, with the tests of the
maker of one group run over it, and for M64 the test of the store in
memory. Every one makes a test fail. "The model test" is
`a_forest_that_groups_change_reads_back_after_every_write_back`, and "the
refusal test" is `a_group_that_breaks_a_rule_is_refused_by_the_rules_name`.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M38 | the node that a record states at the place of a child that has an entry is not asked | the refusal test: the group is laid out |
| M38 | a node with no entry is not held to the record in memory at its place | the refusal test: the group is laid out |
| M38 | a removed node is not held to the Merk that the epoch below named it in | the refusal test: the group is laid out |
| M38 | a record that stays and names a removed node is taken | the refusal test: the group is laid out |
| M38 | a place in no page, or in a page that is no spine page, is left to the error of the store or of the format | the refusal test: the store's error and no fault of a group |
| M38 | the rows are not held to their order | the refusal test: the group is laid out |
| M39 | an entry that no root reaches is taken | the refusal test: the group is laid out |
| M39 | the group need not name the root Merk once | the refusal test: a group without it is refused under another name |
| M39 | the record of a removed node stays in its page | the model test and four more: a page that nothing names |
| M40 | a record that stays in its page is given a slot anew | `a_record_that_stays_in_its_page_keeps_its_slot_and_one_that_comes_takes_the_lowest_free` and ten more |
| M40 | a record that comes takes the highest free slot | the same test, and three more: in the model test a page has no room for its records |
| M41 | no subtree goes to a page near it | the model test: its count of subtrees that did is zero |
| M42 | no page is joined | the model test: its count of joined pages is zero |
| M42, M60 | a page with no record keeps its number | the model test and three more: a page that nothing names |
| M43 | a subtree may leave wherever the record that names its top is in memory | the model test, at a group of one of its two runs for this rule: a page is made for nothing but a subtree that moved from under a record of it |
| M45 | a new record is not in the moved list | twelve tests: the model has no place for the node |
| M47 | an entry is put into its page one place behind where its key belongs | the format refuses the page: its entries are out of their order |
| M47 | a value goes into the page of the nearest key above it, and into that of the nearest below only where there is none | `a_value_goes_into_the_page_of_its_merks_own_that_holds_the_nearest_key_below_it` |
| M48 | pages do not share out: a page that holds too much always becomes one more | the model test: its count of pages that shared out is zero |
| M48 | the last of the pages that shared out does not name the page behind them | the model test: the maker stops at a value page that is named and has no number |
| M49 | pages that lost a value do not become one fewer | the model test: its count is zero |
| M49 | the page before a page that left is not written again | the walk: a page is out of its Merk's chain |
| M49 | the page before a page that left keeps naming it | the walk: a page is out of its Merk's chain |
| M49 | the page that the hint names is taken for the page before, unasked | the walk: a page is out of its Merk's chain |
| M50 | a page shares as after a loss whenever a value took another's place | `a_value_that_replaces_one_in_a_page_of_its_merks_own_takes_its_place`: more than one value page is read for one |
| M51 | a Merk gets pages of its own only with more than a whole page of values | `half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own` and two more |
| M52 | the record of a value that went to another page is not written again | the walk: the page that the record names has no entry of its node |
| M53 | the pages of a long value that goes are kept | the model test and three more: pages that nothing names |
| M53 | the value of a removed node stays in its page | the model test and four more: a value that no record names |
| M54 | a shared page with no value keeps its number | the format refuses a page with no entry |
| M55 | the flag stays set when a value of the Merk goes into its record | the walk: a value that is not in a page of its Merk's own |
| M55 | the flag stays set when the values of the Merk come into a shared page | `values_that_come_into_a_shared_page_end_what_was_said_of_pages_of_the_merks_own`: the walk finds a value that is not in a page of its Merk's own |
| M55 | a Merk with no node that is asked anew is said to have every value in pages of its own | the model test and two more: a root with no node is said to have them so |
| M55 | what was said of a Merk that lost every node stays | `a_merk_that_loses_every_node_is_not_said_to_have_its_values_in_pages_of_its_own`, the model test |
| M56 | a row that is put with the bytes it has is written | `a_row_put_as_it_is_changes_no_page_and_rows_that_go_leave_the_row_of_the_root_merk`, `the_row_of_a_root_follows_the_roots_place_and_a_row_that_stays_as_it_is_is_not_made` |
| M56, M53 | the pages of a long row that goes are kept | the first of those two, and the two model tests: pages that nothing names |
| M57 | the branch above is not told of the pages that came of one | five tests: the rows read back are not the model's |
| M58 | only a page with no entry joins | `leaves_that_lost_rows_and_are_under_half_join_the_leaf_beside_them`, `two_leaves_that_fill_more_than_nine_tenths_together_stay_two`, `branches_that_share_out_give_the_branch_above_a_key_that_it_is_held_to` |
| M58 | two pages join where one page holds them | `two_leaves_that_fill_more_than_nine_tenths_together_stay_two` |
| M86 | a second record in memory that names a record is taken like the first | `a_record_that_two_records_read_for_the_group_name_ends_the_layout_by_name`, `a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name`, `a_record_that_a_record_of_its_page_and_one_read_before_name_ends_the_layout_by_name`, `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`: a build without debug assertions lays the group out, and one with them stops at its assertion behind the settling (in `a_record_that_two_records_read_for_the_group_name_ends_the_layout_by_name` and in `a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name`) or at an assertion of the relayout (in the other two); in the second case of the last test a build without debug assertions ends the layout by the other of the two records |
| M86 | a place that two records name is not remembered for the read of its record | `a_place_that_two_records_name_ends_the_layout_when_its_record_is_read`: a build without debug assertions lays the group out, and one with them stops at an assertion of the relayout |
| M86 | a record that is read is told of the record that waited for it with no look at what names it already | `a_record_that_a_record_of_its_page_and_one_read_before_name_ends_the_layout_by_name`, where the record that is read is told of the record of its page first, and `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`: a build without debug assertions lays the group out, and one with them stops at an assertion of the relayout; in the second case of the last test a build without debug assertions ends the layout by the other of the two records |
| M86 | the pass ends with no look at the record that it kept | `a_record_that_two_records_read_for_the_group_name_ends_the_layout_by_name`: a build without debug assertions lays the group out, and one with them stops at its assertion behind the settling |
| M86 | the read of a page ends with no look at the record that was kept | `a_place_that_two_records_name_ends_the_layout_when_its_record_is_read`, `a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name`, `a_record_that_a_record_of_its_page_and_one_read_before_name_ends_the_layout_by_name`, `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`: a build without debug assertions lays the group out, and one with them stops at its assertion behind the settling (in `a_record_of_a_page_read_behind_the_group_that_names_a_record_in_memory_ends_the_layout_by_name`) or at an assertion of the relayout (in the other three) |
| M86 | of two records that are found when each is told of the record that waited, the one found last is kept | `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`: the layout ends by the other of the two records, in both builds |
| M86 | a record that is found by its place is kept though one is kept already | `of_two_records_that_are_named_twice_the_one_found_first_ends_the_layout`, its second case: the layout ends by the other of the two records, in both builds |
| M86 | a second name is refused behind the settling too | `links_in_a_round_below_a_record_whose_value_asks_its_neighbours_end_the_layout_by_name`, `links_in_a_round_above_a_value_that_goes_to_another_page_end_the_layout_by_name`: the layout ends by the name of this rule, in both builds |
| M58 | the branch above two branches that shared out is not looked at | `branches_that_share_out_give_the_branch_above_a_key_that_it_is_held_to`: the format refuses a page that holds too much |
| M59 | the rows of the roots are not written | seventeen tests: the rows read back are not the model's |
| M59 | the row of a root keeps the place it waited with | the model test: the rows read back are not the model's |
| M59 | a root with a node, and the root Merk's, may state no row | the refusal test: the group is laid out |
| M59 | the key of a root's row is not held to its kind and its generation | the refusal test: the group is laid out |
| M59 | a row of the group may name a root | the refusal test: the group is laid out |
| M61 | the write-back names no root of the flat tree | every test of the maker of one group that was run: no row is read back |
| M61 | the top of the spine is not named | twelve tests: the top that the store was given is not the top of its table |
| M64 | a place that was given and not written is kept when a write-back is carried out | `the_store_in_memory_carries_a_write_back_out_or_changes_nothing` |

### Each rule of section 9.6 taken out

Each line is one change of the code, made alone, with the tests of the
relayout run over it. Every one makes a test fail. Two parts of M68 and
M71 have no line. The first record of a page goes in by how the page is
made. And the bound of 255 records was not reached: most records lie
beside the records that name them, which are longer, and in one pass
over a Merk of 59,904 records as short as records are (a key of two
bytes, a value of one) the fullest of its 820 pages held 144. A page
that held more than 255 would be shared out by M41 like any other.
The tests, by what they hold: *beside the groups*
(`a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again`),
*the fill*
(`a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`),
*one pass*
(`a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once`),
*the queue* (`a_page_under_which_nothing_waits_any_more_is_done_with`),
*no node* (`a_forest_with_no_node_begins_no_pass_and_one_node_makes_one_page`),
*told nothing*
(`a_pass_that_was_told_nothing_or_is_of_another_store_makes_pages_as_good`)
and *given up*
(`a_layout_without_the_pass_tells_it_the_pages_that_are_given_up`).

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M65 | the pages that a layout made for the pass are not taken into it | all seven |
| M65 | the pages that are given up are not taken out of the pass | given up |
| M66 | a page that the pass made in a layout before is not known as one of its pages | beside the groups, the fill, the queue, told nothing |
| M67 | a new page takes what waits under the pages before it first, and under its own records after | the fill, one pass, the queue |
| M68 | a page is filled to the whole of what it may hold | the fill |
| M68 | a page is filled to half | beside the groups, the fill, one pass, the queue |
| M68 | the record that names a record that comes into its page is not counted as shorter | all but no node: the layout holds its count of the page to the page, in a build that checks |
| M68 | a page that ends with records waiting under it is not put behind the pages that wait | all but no node |
| M68 | a page under which nothing waits stays at the front | the queue |
| M69 | a page that is made is not counted against what the layout was given | beside the groups, the fill, the queue, told nothing, given up |
| M69 | another pass begins whenever nothing waits | one pass, no node |
| M70 | the record that names a record the pass took is not written | beside the groups, the fill, the queue, told nothing, given up |
| M70 | a record that the pass took is not at hand | the fill: its counts of two forests |
| M70 | what hangs from a record that names a taken one may not leave | the fill: its counts |
| M71 | the pages that lost records are not put into one another | beside the groups, the fill |
| M71 | a page goes into another whatever names its records | beside the groups, the fill, the queue, told nothing, given up |
| M71 | a page goes into another up to the whole of what it may hold | the fill |
| M71 | the records of a page that went into another are not at hand | the fill: its counts |
| M71 | one page stays open for the pages after it, not sixteen | the fill: its counts |
| M72 | a number of the pass that is no spine page of the epoch is a fault | told nothing |
| M74 | the pages that the pass read are not counted | one pass |
| M43 | a page that is read is not told which records in memory name its records | all but no node: the layout holds that after every layout, in a build that checks |

### Each rule of section 9.8 taken out

Each line is one change of the code, made alone. Over a change of the
format crate its tests of the spine page were run; over a change of the
maker its tests, in a build that checks and in a release build; and
over the change of the sets of pages their own tests alone, since with
it a layout that looks at a page which lost a record does not end; and
over a change of M82 the four tests of its row and the walk's test of
its count, in both builds. A test of M82 takes a layout that has not
ended after a minute for one that does not end, and fails.
Every one makes a test fail, and where the two builds differ the line
says how. "The model test" is
`a_forest_that_groups_change_reads_back_after_every_write_back`. "The
six of the relayout" are its tests that lay groups out:
`a_layout_without_the_pass_tells_it_the_pages_that_are_given_up`,
`a_page_under_which_nothing_waits_any_more_is_done_with`,
`a_pass_beside_the_groups_leaves_what_the_pages_hold_and_ends_and_begins_again`,
`a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`,
`a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once`
and
`a_pass_that_was_told_nothing_or_is_of_another_store_makes_pages_as_good`.
"The eight" are the model test,
`what_a_forest_holds_is_what_the_pages_hold_after_every_group` and those
six: after a group the pages do not hold what the model holds.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M78 | a slot of a run is not told where its record lies in the new image | the format crate: `the_records_of_a_page_go_into_another_image_of_it_in_runs_by_their_bytes` |
| M78 | a patch does not write the hash of a link | the format crate: `a_record_goes_into_an_image_by_its_bytes_with_other_places_and_hashes` |
| M78 | a run of records goes on over a slot whose record left the page | the eight, in both builds |
| M78 | a record goes by its bytes as it was though a record that it names has another place | the eight, in both builds |
| M78 | the hash that an entry states of a left link does not reach the image | twelve tests in a build that checks; in a release build the model test, `a_node_with_something_under_it_though_its_element_is_no_tree_comes_through` and `a_record_that_stays_in_its_page_keeps_its_slot_and_one_that_comes_takes_the_lowest_free` |
| M77 | a record that is taken apart after an entry stated its hashes has the hashes it was read with | fifteen tests in a build that checks; the model test in a release build |
| M77 | a record that is read is as long as its bytes, whatever it names in its page | 24 tests in a build that checks, which holds what it took of a record to the record read whole; the eight in a release build |
| M77 | an entry of a value page that was read goes with the length of Merk's record that it was read with | fourteen tests in both builds, the two tests of the length (the next section) among them |
| M77 | the hash of a value of which the record keeps none waits for the image like any other | `the_hash_of_a_value_that_an_entry_states_of_a_record_that_keeps_none_makes_the_record_longer`, in both builds |
| M79 | a patch takes a link in the form for another page that names the record's own page | the format crate: `a_wrong_record_under_a_right_checksum_is_refused_or_goes_byte_for_byte` |
| M79 | the places of a record whose link names its own slot are given | the same test |
| M79 | the places of a record that hosts a root in its own slot are given | the same test |
| M80 | the bytes of a page are not summed anew when a record came into it | nine tests in a build that checks, seven in a release build: the model test and the six of the relayout |
| M80 | the bytes of a page are not summed anew when a record left it | the eight, in both builds |
| M80 | the lowest page of a set stays in it when it is taken | `the_lowest_page_of_a_set_is_the_one_an_ordered_set_gives` |
| M81 | a box that a layout gave back is taken with what it held | 21 tests in both builds, `a_box_that_was_given_back_holds_the_next_image_and_nothing_of_the_one_before` among them |
| M82 | the way to the record under a key is not held to the count | `links_in_a_round_above_a_value_that_goes_to_another_page_end_the_layout_by_name`, in both builds: the layout does not end, and the test says so after a minute |
| M82 | the way to the nearest record beside a key is not held to the count | `links_in_a_round_below_a_record_whose_value_asks_its_neighbours_end_the_layout_by_name`, in both builds, in the same way; and `a_way_by_key_passes_as_many_records_as_the_walk_allows_and_no_more`, in both builds: the way of one record more is followed |
| M82 | a way by key may pass one record more than the walk allows | `a_way_by_key_passes_as_many_records_as_the_walk_allows_and_no_more`, in both builds |
| M82 | a page of the flat tree that a branch names is held to no level | `a_flat_page_that_is_not_one_level_under_its_branch_ends_the_layout_by_name`, in both builds: the tree with a branch where a leaf has to lie is laid out |

### The length that an entry states, taken out

Each line is one change of the code, made alone. Over a change of the
bulk builder its tests and those of its values were run, over a change
of the maker of one group the model test and the tests of the forest.
Every one makes a test fail. "The two tests of the length" are
`a_value_that_stays_under_a_record_of_another_length_has_its_page_made_again`
and
`an_entry_states_what_its_record_states_on_both_sides_of_the_longest_length_two_bytes_hold`.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M2 | the left child is not held to the length of its key | `nodes_that_form_no_tree_are_refused_by_name`: the node is taken |
| M2 | the right child is not held to the length of its key | the same test: the child is taken |
| M75 | the builder counts no key of a child | nine tests of the builder and of its values: the walk finds an entry that states another length than its record |
| M76 | an entry whose value stays is not made again | the two tests of the length, the model test and `what_a_forest_holds_is_what_the_pages_hold_after_every_group`: the walk finds an entry that states another length than its record |
| M76 | the entry is made again and its page is not | the same four |
| M76 | the page is made again with the length that the entry had | the same four |
| M76 | every entry whose value stays is made again | the second test of the length: a value page is made where the two bytes stay |
| M76 | a page that is made for a length alone is not counted | the two tests of the length: their counts |
| M76 | the entries are made again before the other changes of the value pages | the first test of the length: a page that is made for more than a length is counted |

### The Merk that is read whole, taken out

Each line is one change of the code of M83, made alone, with the seven
tests of its row,
`a_value_of_a_large_merk_between_values_in_their_records_goes_to_a_shared_page`,
`a_merk_that_loses_every_node_is_not_said_to_have_its_values_in_pages_of_its_own`,
`half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own`
and
`values_that_come_into_a_shared_page_end_what_was_said_of_pages_of_the_merks_own`
run over it in a build that checks and in a release build. Every one
makes a test fail, in both builds alike.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M83 | a Merk is read whole only while it has at most 64 nodes | `a_merk_that_a_group_makes_with_more_nodes_than_are_read_whole_gets_pages_of_its_own`, `half_a_page_of_values_is_where_a_merk_that_a_group_makes_gets_pages_of_its_own`, `a_merk_with_a_node_that_gets_more_than_are_read_whole_in_one_group_is_laid_whole`, `a_merk_is_read_whole_while_at_most_64_of_its_nodes_were_there_before_the_group` |
| M83 | a Merk with 65 records in the epoch below is still read whole | `a_merk_is_read_whole_while_at_most_64_of_its_nodes_were_there_before_the_group` |
| M51, M83 | exactly half a page of entries goes into a shared page | `half_a_page_of_values_is_where_a_group_gives_a_merk_pages_of_its_own`, `half_a_page_of_values_is_where_a_merk_that_a_group_makes_gets_pages_of_its_own` |
| M83 | what the Merk has in shared pages does not go with the values that are laid whole | `a_merk_with_a_node_that_gets_more_than_are_read_whole_in_one_group_is_laid_whole`, `a_merk_is_read_whole_while_at_most_64_of_its_nodes_were_there_before_the_group` |
| M83 | a Merk that has pages of its own is laid whole again | `a_merk_with_pages_of_its_own_that_gets_many_nodes_in_one_group_keeps_them_in_its_pages`: the layout ends with `MakeError::Broken`, a page of a Merk's own that holds nothing and stays |
| M55, M83 | of a Merk of more than 64 nodes that is read whole it is not asked anew whether every value lies in pages of its own | `a_merk_that_a_group_makes_with_more_nodes_than_are_read_whole_gets_pages_of_its_own`, `a_merk_with_a_node_that_gets_more_than_are_read_whole_in_one_group_is_laid_whole` |
| M83 | several values that wait do not go into the one shared page that holds the Merk's values | `a_merk_that_is_laid_whole_with_less_than_half_a_page_keeps_its_values_in_one_shared_page` |
| M83 | of several values that go into a shared page together only the first is named to its record | the same test: the layout ends with `MakeError::Broken`, a value that got no page |

### The cut of a page, taken out

Each line is one change of the code of M84, made alone, with the
maker's tests run over it in a build that checks and in a release
build. Every one makes a test fail in both builds. "The count" is
`a_group_that_makes_a_long_layer_looks_at_a_record_a_few_times_for_each_halving_of_its_page`.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M84 | what lies under each record of a page that is cut is summed by a walk from each record | the count, `a_page_in_which_a_record_is_named_twice_is_cut_as_by_a_walk_from_each_record` |
| M84 | each record of a subtree that leaves is taken out of the page by a pass of its own over the page's records | the count |
| M84 | a walk looks each record that it meets up in the list of those it met, and counts them | the count |
| M84 | the records of a subtree come into their new page in the reverse of the order in which the walk met them | `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`, `a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once` |
| M41 | a subtree makes the room only where it takes more than what the page holds too much | `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given`, `a_pass_puts_every_record_into_its_pages_level_by_level_and_the_next_begins_once` |
| M41 | the subtrees that make the room are tried in the order of the page's records | `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given` |
| M84 | the sum of a record does not hold the count of the records under it | 23 tests in a build that checks, where the sums are held to the walks; in a release build the count, `a_forest_that_groups_change_reads_back_after_every_write_back` and `a_pass_fills_its_pages_to_nine_tenths_and_makes_as_many_as_it_is_given` |
| M84 | the sum of a record does not hold the bytes of the records under it | 23 tests in a build that checks; in a release build the count, `a_forest_that_groups_change_reads_back_after_every_write_back` and `a_page_in_which_a_record_is_named_twice_is_cut_as_by_a_walk_from_each_record`, and three tests of the relayout do not end within five minutes |
| M84 | a walk that begins keeps the marks of the walk before it | 24 tests in both builds, `the_records_that_a_walk_met_are_those_of_its_list` among them |
| M84 | a list that keeps a set takes a value again that it holds | `values_that_come_again_are_taken_once_in_the_order_they_first_came` |
| M84 | a list that begins to keep a set leaves the values that it holds out of the set | `values_that_come_again_are_taken_once_in_the_order_they_first_came` |

### A pass before a page that one group filled, taken out

Each line is one change of the code of M85, made alone, with the
maker's tests run over it in a build that checks and in a release
build. Every one makes a test fail, the same tests in both builds.

| Rule | What was taken out | What fails |
| --- | --- | --- |
| M85 | a pass takes a record out of a page however many records it holds | `a_pass_stands_still_before_a_page_that_one_group_filled_and_the_layout_is_the_one_with_no_pass`, `a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after`, `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more`, `a_pass_that_stood_still_through_several_layouts_takes_every_record_after_them_as_one_that_never_stood`, `a_pass_that_stands_still_makes_no_page_more_though_records_wait_under_the_page_before` |
| M85 | a page of exactly 2,040 records is one that a pass takes none out of | `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more` |
| M85 | the bound is 2,041 records | `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more` |
| M85 | a pass begins though its root lies in such a page | `a_pass_stands_still_before_a_page_that_one_group_filled_and_the_layout_is_the_one_with_no_pass`, `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more`, `a_pass_that_stood_still_through_several_layouts_takes_every_record_after_them_as_one_that_never_stood` |
| M85 | a pass that ended the page it filled for such a record goes on with what waits under the pages before | `a_pass_that_stands_still_makes_no_page_more_though_records_wait_under_the_page_before` |
| M85 | the layout does not count that its pass stood still | `a_pass_stands_still_before_a_page_that_one_group_filled_and_the_layout_is_the_one_with_no_pass`, `a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after`, `a_pass_takes_a_record_out_of_a_page_of_eight_times_the_records_of_a_page_and_of_none_that_holds_more`, `a_pass_that_stood_still_through_several_layouts_takes_every_record_after_them_as_one_that_never_stood`, `a_pass_that_stands_still_makes_no_page_more_though_records_wait_under_the_page_before` |
| M85 | the sum of what layouts counted leaves out that a pass stood still | `a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after` |
| M85 | a pass that stood still with no page begun can be taken to be at its end, so that another begins where its root may be taken | `a_pass_that_meets_such_a_page_ends_the_page_it_fills_and_goes_on_from_there_in_the_layout_after` |
