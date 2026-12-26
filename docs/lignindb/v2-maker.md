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
- what was measured (section 9)

It builds on the formats: [`v2-format.md`](v2-format.md),
[`v2-spine-page.md`](v2-spine-page.md),
[`v2-value-page.md`](v2-value-page.md) and
[`v2-flat-page.md`](v2-flat-page.md). It changes none of them. Rules of
those documents are cited by their letters with the document's name.

The code is `lignin_tree::maker`. It knows no file, no rule of Merk's
hashes and no cost: a hash is 32 bytes that were given. The feeder that
reads a grove of the RocksDB engine and the measurement are in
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

## 2. What the bulk builder is given

A load, a migration and a restore hold a Merk whole before its first page is
written. `Bulk` lays their pages out once.

- **M1. The nodes of a Merk are given in the order of their keys.** A Merk
  is begun, given its nodes and ended. A node whose key is not above the key
  of the node before it is refused (`KeyOrder`), in every build.
- **M2. The shape is the one the nodes state.** A node says on which sides
  it has a child, and the heights of that child's two subtrees, as Merk's
  link does. Its left child is the subtree that ends right before it. Its
  right child is the first subtree behind it whose root has the heights the
  link states. No key is compared to find a child. Nodes that state no
  tree are refused by name (`ShapeError`): a left child where no subtree ends
  right before the node, a subtree that ends before a node which names no
  left child, a left child of other heights than stated, and a Merk that
  ends while nodes wait for their right children.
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
  out in one piece. Section 9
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
  than any Merk is; a value page that has no entry of the record's node, or
  one with another key or of another length; a node with entries in two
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

## 9. Measured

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
its entry in a value page has 481, with the identity and the key of its
node, so a page with 4,078 bytes of room holds eight and is 94.36% full;
today's value log keeps such a value in 459 bytes.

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
above, to the page. The pages of the store's own are its table and its
free map, 28, 180 and 259 pages; beside the page file the directory holds a
manifest, a journal and a log of 242 to 270 bytes together.

## 10. Code and tests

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
| M31 | `check::Walk::merk` | `a_link_that_names_no_record_or_no_page_is_refused`, `a_page_of_another_kind_than_its_link_says_is_refused`, `a_node_with_two_records_and_links_that_go_round_are_refused`, `links_to_the_right_that_lead_deeper_than_a_merk_is_are_refused`, `keys_out_of_order_and_a_wrong_length_of_a_childs_key_are_refused`, `a_value_that_is_not_where_its_record_says_is_refused`, `a_node_with_two_values_and_a_value_that_nothing_names_are_found` |
| M32 | `check::Walk::merk` | `value_pages_of_a_merks_own_are_held_to_their_chain`, `the_flag_of_a_merks_own_pages_is_held_to_every_value` |
| M33 | `check::Walk` | `the_pages_of_a_long_value_are_held_to_what_its_entry_says` |
| M34 | `check::Walk::flat` | `a_walk_refuses_a_tree_whose_pages_are_not_in_their_order_or_at_their_level` |
| M35 | `check::Walk::{lost, unnamed_values}` | `a_page_that_nothing_names_is_lost`, `a_node_with_two_values_and_a_value_that_nothing_names_are_found` |
| M36 | `check::top` | `the_top_of_the_spine_is_the_pages_from_the_root_level_by_level`, `the_top_names_the_pages_of_the_roots_that_records_host`, `the_walk_of_the_top_refuses_what_is_no_spine` |
| The feeder and the measurement | `lignin_testkit::maker::{feed, measure}` | `the_groves_of_the_corpus_are_fed_and_read_back_as_rocksdb_has_them`, `the_measurement_refuses_pages_that_are_not_the_grove_each_by_its_name`, `the_measurement_refuses_a_grove_that_lost_or_gained_its_only_node`, `a_feed_says_whether_the_builder_or_the_source_stopped_it` (`lignin-testkit/tests/v2_bulk.rs`) |

M22 and M26 state what the builder does not do; no test holds them.
