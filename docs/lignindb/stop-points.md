# Stop points and finalize

LigninDB task GROVE-11 ([plan](https://github.com/dashpay/grovedb/issues/1052), [task register 2](https://github.com/dashpay/grovedb/issues/1052#issuecomment-6960583128)).

On grove versions 1 to 5 a write carries every Merk it changed into the element that hosts it, and that Merk into its own host, up to the root of the grove, before it returns. From grove version 6 a write stops at a **stop point** and leaves the hosts above it behind, and `GroveDb::finalize` carries every stopped subtree to the root once. This document says what the two do and what a transaction keeps between them. What each is charged is [cost-model.md](cost-model.md), section 16, whose terms and rule names (SP1 to SP6, FZ1 to FZ4) are used here. The transaction rules are [transactions.md](transactions.md).

The code is `grovedb/src/propagation/`. Whether a write stops is decided by `merk_versions.cost_model.propagation` of the grove version, through `PropagationCostModel`, and by nothing else: no code of it names a version. The walk of one operation, the walk of a batch, the opens of a Merk that read its host and the end of the Merk cache each have one function for a write that carries to the root of the grove, which is the text the function had before, and one for a write that stops, behind a dispatcher that asks the rules how a write is carried (`propagation::carry`, `batch::apply_batch_structure`, `util::compat::open_merk`, the opens of a batch and of the Merk cache, `MerkCache::propagate_subtrees`; `cost-model.md`, section 16.6). A write of a tree that keeps its data flat, and a clear, ask whether they stop at the tree, and where they do not they go on with the code they had: under an indexed tree that is a write of grove version 6 too.

## 1. How a write is given its boundary, the tree types on its path and its root

Before grove version 6 a write learns everything from hosts. To open a Merk it reads the tree element in the Merk above, for the key of the root and the tree type; to carry, it opens every Merk on the way up. Two things end that.

- **A host is behind from a stop until the finalize.** The root key it names is the one of before the write. A Merk that was empty is named as empty.
- **Inside a write scope a read is a claim.** A read of the host is a read of the Merk above, and is refused beside a writer of that Merk (`transactions.md`, SC2 and SC3).

So:

1. **A write has a boundary for each subtree it changes**: the subtree it stops at, and for that subtree what its host names. The stop is `PropagationCostModel::stop_point` of the tree types on the path (SP5): the primary of the outermost indexed tree, and with none the changed subtree itself. The write opens, reads and writes nothing above it.
2. **The boundary is a record in the subtree's own unit**: its meta column, under one key (`propagation::record::BOUNDARY_KEY`). A subtree that has one is opened by it, and its host is not read.
3. **Whoever starts the write gives it, before a write scope is open.** `GroveDb::give_boundary` (crate-internal) reads the hosts on the path and puts the record. A read through a transaction outside a scope keeps no claim (SC3), and the read is charged nothing (SP2). A write of a subtree that was given its boundary reads no host and writes no unit but its own.
4. **A write that was given none works its boundary out itself**, by the same reads, through the transaction it was handed. With one writer, which is all this task has, that claims nothing that lasts. Through the view of a scope it is a claim on every Merk above, as on grove version 5, and is refused where another open scope writes one of them: never wrong, and not side by side.
5. **After a stop the record holds what the write left**: the key of the root, its hash and its aggregate; for an indexed tree the roots of its secondaries; for a tree that keeps its data flat its counts. The next write of the subtree, a read of it, and the finalize take them from there.
6. **A subtree that has a boundary has a mark**: a record in the meta column of the root subtree, under a key that names the subtree's path. The marks are how a finalize finds its work, how a root hash, a proof and a commit are refused, and what a write that removes a host takes with it (SP6). The column is one unit, so it is written outside scopes: by the write itself where no scope is open, each time it stops, and by whoever gave the boundary otherwise. A write of a subtree whose boundary was given leaves the marks alone. A subtree that a write stopped at before is given its boundary as that write left it.

Both kinds of record are the transaction's: a rollback to a savepoint, of a scope or of the transaction takes them back with the writes. Section 5 has their form and what they cost.

## 2. What a write does

**It opens a Merk by the Merk's own root** (SP2). The root Merk is opened by its root key record, as before. Any other is opened by its boundary where it has one. Where it has none, its host is exact, since no write stopped there since the last finalize, and the host is read: that read is passed through `PropagationCostModel::host_read_at_open`, which charges all of it on grove versions 1 to 5 and nothing on grove version 6. Every open of a Merk by its path is made so, a read's too: `util::compat::open_merk` (`open_merk_v1`), the open of a batch (`open_batch_transactional_merk_at_path`) and the open through a cached parent (`MerkCache`), which reads no element of the parent for a Merk that has a boundary (`a_merk_that_has_a_boundary_is_opened_through_a_cached_parent_with_no_read_of_its_host`).

**It carries up to its stop point and no further** (SP1, SP5). The three walks that carry a changed Merk each end at the stop point of the subtree they started from:

- the walk of one operation (`propagation::carry`, `propagate_changes_inner_v1`);
- the walk of a batch (`batch::apply_batch_structure`, `apply_batch_structure_v1`, which asks its tree cache, `batch::stop_points`);
- the end of the cache of the Merks that backward references touch (`MerkCache::stop_subtrees`, behind `propagate_subtrees`), which leaves each Merk a closure had to write, and none that was only read.

Under an indexed tree the stop point is the primary of the outermost one, and the write carries level by level up to it as on grove version 5, with the rows it writes on the way. Otherwise it is the changed subtree, and the write carries nothing.

**It leaves the stop point with its boundary** (SP3). The Merk is asked for its root, which the write is charged, and the record is staged with the write's batch: the root key, the root hash, the aggregate, the tree type, and for the primary of an indexed tree the root and the root key of each secondary as the write left them. Unless the boundary was given, the mark is staged with it, where one stands too: the two are applied together (`a_write_that_stops_stages_its_mark_where_a_boundary_is_and_no_mark`). The root Merk has no host, so it has neither, and a batch that changes it is not charged for its root.

**A batch carries a Merk itself where it has an operation at the element that hosts it, or at one that hosts a Merk above it.** A tree that the batch puts takes the root of what the batch put in it, and one that it removes is held to be empty, as on the grove versions before: the walk meets the operation there. Any other Merk is left at its stop point, and the batch has no operation for it at the level above. So the levels of a batch that stops can have gaps, and the walk goes on to the root Merk through levels it has nothing at. A Merk whose operations changed nothing, as an insert that is skipped because its element is there, is left at its stop point all the same, as the grove versions before carry it to the root all the same (`a_batch_that_changes_nothing_stops_as_it_carries_on_the_grove_versions_before`).

**A batch in two segments** (`apply_partial_batch`) stops in each of them: the Merks of the first segment are left at their stop points when it pauses, and the operations that the callback is shown, and the cost it is told, have no level above a stop point. One thing is refused that the grove versions before compose: an operation of the second segment at the element of a tree that the first segment wrote into. It would have to carry the Merk the first segment left into that element and take its mark back, which is not built.

The caller of such a batch is called between the two segments, when the first is not applied yet. A finalize there would carry the writes before the batch through the Merks above them as the transaction has them, and the batch would then put the nodes it changed in those Merks over what the finalize wrote: a host that is behind again, with no mark, and a root hash that is of no sequence of the writes. So a partial batch of grove version 6 reads the marks before it calls its caller and after, and is refused with `Error::InvalidBatchOperation`, and none of it applied, when a mark that stood is gone (`a_partial_batch_whose_caller_finalizes_between_its_segments_is_refused`). The mark of a boundary that was given counts as that of a write, and a finalize that found no mark took none (`a_partial_batch_is_refused_for_a_given_mark_its_caller_took_and_for_none_where_none_stood`). What the finalize carried stays, and the batch can be made again. The two reads are charged to nobody, and a grove version that carries to the root makes neither (`a_partial_batch_of_a_grove_version_that_carries_to_the_root_looks_for_no_mark`). The callbacks a batch asks for flags are not watched so: a write of the transaction from inside one, and a finalize is one, is on every grove version a write the batch does not see and may put its own nodes over.

**A tree that keeps its data flat stops at itself.** An append writes its records and leaves the tree with its new counts and state root in its boundary. The element of the tree is rewritten by the finalize. The counts an append starts from are those of the boundary where there is one, and otherwise those of the element, whose read is the open of the tree (SP2). In a batch the carry of such a tree (`ReplaceNonMerkTreeRoot`) is taken out of its level and the tree is left the same way. Under an indexed tree the append carries the tree into its element as before, and the walk stops at the primary.

**The target of a reference** is read in the Merk it is in, which is opened as any other. A target in a Merk whose host is behind is read through that Merk's boundary, at the charge of a target under a host that is exact.

**A write that removes a host, or puts another element in its place, takes the marks at and under it** (SP6), with their boundaries, once the write is applied (`propagation::take_marks_under`): a delete of a tree, an insert over one, a drop of a flat subtree, and in a batch every operation that displaces a tree element and is no carry into it. A clear of a Merk takes the marks under it and leaves its own (`take_marks_inside`). What was under the host is no part of the grove any more. The marks are taken in a step of their own, after the write: a failure in it leaves the write applied and the marks standing, the write returns it with what the engine charged the step, and such a transaction is rolled back, to a savepoint or as a whole (`a_removal_whose_marks_are_not_taken_returns_what_the_engine_charged_and_is_rolled_back`).

**What a host names is asked of the boundary while the host is behind**, wherever an operation decides by it: whether a Merk that is removed or written over holds a node, for the scan for elements that keep referrers; whether a tree that keeps its data flat is empty; the root of a secondary of an indexed tree, for the reads of its axes; and the root a page after a local offset enters its tree at.

**Refused while a mark stands at or under the subtree it names**, with `Error::NotSupported` that asks for a finalize first, because the operation writes a host from what the host names:

- a move of a subtree, for a mark at or under its source or its target (a batch with `GroveOp::Move`);
- `convert_to_big_sum_tree`, `replace_subtree_root`, `reconcile_indexed_tree_secondaries`;
- `load_subtree`, and `dump_subtree` through a transaction; a load also refuses a dump that holds a boundary;
- the insert of an indexed tree element that names its roots over the one that is stored;
- `insert_if_changed_value` of a tree over a tree: the element it would be held to is behind, in its root key and in what it counts or sums. Of an item it answers as before.

## 3. Finalize

`GroveDb::finalize(&transaction, grove_version)` carries every subtree that a write of the transaction stopped at into its host, and each Merk that holds such a host into its own, up to the root of the grove.

- **Order** (FZ2): the Merk with the longest path first, and among those of one length by the path. In a Merk the hosts are rewritten in key order, in one application, so a node above several of them is written once. A Merk that hosts k changed subtrees is opened once, and so is every Merk above it.
- **What a host is rewritten with** is what its subtree's boundary holds (FZ3): a tree of one Merk with its root key, root hash and aggregate, as a batch rewrites one (`update_tree_item_preserve_flag_into_batch_operations`); an indexed tree with the roots of its primary and of its secondaries; a tree that keeps its data flat with its counts, made again with the flags and the wrapper of the element that is there. No Merk is opened to learn its root. The flags and the wrapper of a host are read from the host.
- **It adds and removes no bytes** (FZ4), and calls no callback of a client. Its cost is added up in a `FinalizeCharge`, which refuses an event that does. So the flags of a host stay as they are: on grove version 5 the client of a batch (`apply_batch_with_element_flags_update`) is asked for the flags of every value the batch replaces, the element of each tree it carries into among them, and on grove version 6 of the values the batch itself replaces and of no host above a stop point. A client that sets flags by the bytes a write adds or removes changes no host either way, since a carry adds and removes none, and both grove versions end in one grove. A client that changes the flags of a host whose bytes did not change does so on grove version 5 and is not asked on grove version 6, and the two groves then have another root hash (`the_client_of_a_batch_is_asked_for_the_flags_of_no_host_above_a_stop_point`).
- **It removes the marks and the boundaries** once its batch is applied, also those of boundaries that were given and that no write stopped at, for which it carries nothing.
- **Its cost is the cost of the call** (FZ1), and nothing for a transaction with no mark. A finalize that fails returns the cost of what it did, with what the engine charged an application that it refused, and the marks stand: the call can be made again (`a_finalize_that_fails_returns_what_it_was_charged_and_is_made_again`).
- **It may be called at any point of a transaction**, any number of times. A subtree that is written again afterwards is marked again.
- **On a grove version whose writes carry to the root** it does nothing and costs nothing. Where a mark stands all the same, because the transaction was written on another grove version, it is refused.

**A sum that is too large is found against hosts that are behind.** A Merk adds up its sum and its count from its elements as they are stored, and the element of a tree that a write stopped at is as the last finalize left it. Two things follow, both where a sum comes within reach of the most it can be:

- a write can be refused that the grove versions before take: a tree with a sum was written down since the last finalize, its element still has the larger sum, and a write beside it adds up too much. After a finalize the write is taken (`a_sum_is_added_up_from_the_hosts_as_the_last_finalize_left_them_and_can_be_refused_as_too_large`);
- a write can be taken that the grove versions before refuse: a tree with a sum was written up, and a write beside it does not see that. The finalize that carries the tree is the one that finds the sum too large. It fails, its marks stand, and the transaction is put right by a write and finalized again, or rolled back (`a_sum_that_is_too_large_once_it_is_carried_is_found_by_the_finalize`).

**One grove version from a stop to its finalize.** A write on a grove version whose writes carry to the root does not look for marks: that would be a read on every write of grove versions 1 to 5. Made in a transaction in which a mark stands, it opens a Merk by its host, which is behind, and carries its own root to the root of the grove while the boundary keeps the root of the write that stopped; the finalize then writes the host from the boundary, and what that leaves is the grove of neither grove version. A transaction is written on one grove version between a write that stops and the finalize after it. A finalize looks for marks on every grove version, and so does a commit, which is given none. A root hash, a proof and a verification are given one, and on a grove version whose writes carry to the root they look for none: each answers as it did before there were stop points (`the_calls_of_a_grove_version_that_carries_to_the_root_look_for_no_mark`).

**A write with no transaction** starts one, and commits it before it returns. On grove version 6 it finalizes in between, and the cost it returns has the finalize's.

## 4. What needs a finalized tree

A transaction is finalized when it has no mark (`GroveDb::is_finalized`). The state that commits through `GroveDb::commit_transaction` left always is, and `is_finalized` with no transaction answers so without a read.

| Asked of a transaction that is not finalized | Answer |
| --- | --- |
| `root_hash` | `Error::NotFinalized("a root hash")` |
| `commit_transaction` | `Error::NotFinalized("a commit")`. The transaction is over, as after any commit that fails: `is_finalized` says beforehand whether a commit is taken. The refusal is of `GroveDb::commit_transaction`: see below for a commit that is made past it. |
| `get_proved_path_query` | `Error::NotFinalized("a proof")`. The other calls that prove read the committed state, which is finalized. |
| `verify_grovedb` | `Error::NotFinalized("a verification of the grove")` |

After a finalize each answers as on grove version 5 for the same contents.

**A commit that is made past GroveDB.** The transaction of an engine can be committed without `GroveDb::commit_transaction`: by the engine's own call (`Engine::commit_transaction`, through `GroveDb::engine`), and on RocksDB by the storage transaction's (`Tx::commit`). Neither is GroveDB's commit, and neither looks for marks. On LigninDB the engine refuses such a commit while the element of a Merk is marked pending (`transactions.md`, CM1; section 8), which a stop at a tree that keeps its data flat does not make it. On RocksDB nothing refuses it: the marks and the boundaries would be committed, with hosts that are behind. A caller commits through `GroveDb::commit_transaction`.

**What reads behind, and what does not.** A read of an element that hosts a marked subtree returns the element as the last finalize left it: its root key, and its sum or count, are those of before the writes. So does a query that returns such an element, or the count or sum it names, as a row. What is in the subtree is read as the writes left it: a Merk is opened by its boundary, and a tree that keeps its data flat is read by the counts of its boundary, by the typed reads too. A caller that needs an aggregate in the middle of a transaction finalizes first.

One read judges a row by the bytes of its element where GroveDB cannot ask the boundary: a page after a local offset, whose reader in Merk refuses a row that is a tree with something in it. A tree that got its first element in the transaction is refused, as on grove version 5, by a check of GroveDB that asks the tree's boundary. A tree that lost its last element in the transaction is still refused by the reader, where grove version 5 returns it, until a finalize (`a_page_after_a_local_offset_judges_a_row_that_is_a_tree_by_what_the_tree_holds`).

## 5. What a transaction keeps

Nothing in memory. Two kinds of record:

| Record | Where | Holds |
| --- | --- | --- |
| The boundary of a subtree | the subtree's own meta column, key `\0grovedb:boundary` | the number of segments of the path of the subtree a write of this one stops at; whether it was given, whether a write stopped at it, whether a finalize carried it; and for a subtree that a write stops at, what its host is to name |
| A mark | the meta column of the root subtree, key `\0grovedb:mark:` and then each segment of the subtree's path behind its length | nothing |

- **They are in no committed state** that GroveDB's commit made (section 4). A finalize removes every one, and a commit is refused while a mark stands.
- **The two keys are GroveDB's on every grove version.** No operation of GroveDB writes a record of a meta column under a key that a caller chooses, but for the load of a dump, and `load_subtree` refuses a dump with a record under the key of a boundary whatever the grove version: no dump of GroveDB holds one, since a dump is refused through a transaction in which a mark stands. That is the one thing this task changes on grove versions 1 to 5, where such a dump was loaded. A database that an earlier build loaded such a dump into holds the record, which grove version 6 would read as a boundary, and a dump of that subtree is not loaded again. Nothing looks for it: the change that lists grove version 6 is where a check of a database that is opened belongs.
- **They roll back with the writes**, being records of the transaction.
- **A path with a segment longer than a key names no subtree**, and has no boundary and no mark: nothing is looked up for it, and a write under it is refused as it was before, by the error it had (`a_write_of_a_flat_tree_under_a_path_that_names_no_subtree_is_refused_as_before`).
- **They are charged nothing**, by rules that are there. A put is staged in the write's batch with a prepaid cost (W4). A read and a removal go through an immediate handle (R2, M1). The boundaries that a write takes with a removed host are removed by a batch of their own, whose cost is dropped: the marks go for nothing (SP6). The prefix that is derived for such a handle is the lookup of a subtree's own entry (SP2).
- **A change of a boundary is staged through a handle that names the host**, in the batch of the write that makes it: put as stopped by a write that stops, put as carried by a finalize in the batch that rewrites the host, and removed where the host is. An engine that keeps something of its own for a host that is behind reads it there (section 8).

## 6. Between transactions

`transactions.md` left two things to this task.

- **The conflict rule reaches less far** (14.4). A write that stops rewrites nothing above its stop point, so a commit beside the transaction that changes another Merk writes no key the transaction wrote. The finalize that follows reads the hosts as that commit left them, and the transaction commits with both changes. On grove version 5 it is refused as a conflict, because both rewrote the root Merk. A finalize rewrites the hosts up to the root, so a commit that lands after it meets it as before.
- **Two transactions that each create the root of one empty Merk** (18.8, point 1) write no node of that Merk in common. Each stops at the Merk and writes its boundary and its mark, and those are the keys the two share: the second commit is a conflict, also where it is finalized after the first.

## 7. For GROVE-12

One thread writes in this task. What a second writer builds on:

- **Give each subtree a scope will change its boundary before the scope is open** (`GroveDb::give_boundary`). It puts the record and the mark, outside any scope, through a batch whose handle names the host: on LigninDB a tree that nothing was written into is entered with it. A subtree that a write of the transaction stopped at keeps what that write left, as a given boundary.
- **Inside the scope the write then claims the units of its own subtrees and no other.** It reads its boundary, writes its nodes and its boundary, and leaves the marks alone. A write of a child and a write of the Merk that holds the child's host, in two scopes that are open together, both end, and the grove then has the root hash of the two carried one by one.
- **A finalize, a root hash and a commit are made with no scope open**, as a savepoint and a commit are (SC8).

Where a write still reads above its stop point:

- **A subtree that was given no boundary** (section 1, point 4).
- **The Merk of a reference's target that has no boundary**: its host is read to open it.
- **In the LigninDB engine, where a group is applied** (`engine::lignin::enter`): the engine reads the element of a subtree that is not entered yet, to enter it under that element with its tree type, and the element of an indexed tree on every write of one of its Merks, for what it hosts. These are reads of the engine and not of GroveDB, and are left as they are. A subtree that was given its boundary is entered by then.
- **A batch in two segments**, which no scope takes on LigninDB: the engine applies its batches together, and the view of a scope refuses a group of more than one.
- **A write that removes a host, or puts another element in its place** (SP6): it looks for the marks at and under the host in the meta column of the root subtree, and removes those it finds. Inside a scope that is a claim on that unit, which two scopes that each remove a host both make.
- **In the LigninDB engine, where the tree pages have no room for the root of a Merk that a write stops at** (section 8): the group is applied once more, and puts the node of the element and the node above it again. Inside a scope that is a write into the Merk of the element, which the scope then claims, and it is refused as an overlap where another open scope holds that Merk.

## 8. The engines

**RocksDB** keeps nothing of a subtree beside its records, and a write that stops is a write of fewer records.

**LigninDB** keeps, in the cell of a host, the place of the root of each Merk it hosts (`tree-layout.md`, T3). A write that stops does not hold that cell, so the place is behind from the stop until the host is written with its roots named again, and the engine has a pending mark for that (`transactions.md`, SC9). The engine sets and takes it by the boundary that a group of batches puts (`engine::lignin::stopped`):

- a group that puts a boundary as stopped has its host marked before it is applied, and the mark taken back if the transaction refuses the group, or if the engine fails while it marks the hosts of the group (`a_group_that_is_not_applied_leaves_no_mark_of_the_engine`);
- a group that puts a boundary as carried also puts the node of the host, which then names every Merk its element hosts, and the mark is taken off once the group is applied. A finalize that failed after that group was applied left the record as carried, and the finalize that is made again puts it once more, with nothing carried, so that a mark which was not taken off then is taken off now (`a_finalize_that_is_made_again_has_the_engine_take_the_marks_off_that_it_kept`);
- a subtree whose boundary says it was carried has a host that is marked no more: a write that stops at it marks the host again (`a_write_after_a_record_that_says_it_was_carried_has_its_host_marked_again`);
- a group that removes a boundary has the mark taken off its host once it is applied;
- a Merk that a group stops at is handed to the transaction as one whose element a later write names it in (`LigninSettled::stop_at`): its root stays in its page, in a group of two batches as in a group of one, and a group of two batches is not refused because neither writes the element.

No call was added to the `Engine` trait for it: the engine reads what GroveDB stages, as it reads a pending-drop record. `LigninView::set_pending` hands the mark to the transaction. Without the mark, a removal beside hosts whose Merks a stopped write had emptied failed in the tree pages (`no node at`).

**Where the page of a root has no room.** The root of a Merk that a write stops at stays in its page, because the write does not hold the cell that points at it (T3). Where the cell of that root grows in a page that is full and holds nothing below the root that the write could send away, the tree pages refuse the write with nothing written (`lignin_tree::fragment::FragmentError::NoRoom`), and `lignindb::scope` leaves the answer to the caller. A grove that grove version 5 made has the root of every small Merk in the page of its element, so the first writes of grove version 6 into such a grove can meet it. The engine then applies the group once more, with each batch holding the elements of the Merks it stops at (`LigninSettled::hold_hosts`): the node of the element and the node above it are put again as the transaction holds them, the element's node names its Merks, and the root can leave its page, as it can in the first batch of a partial batch on grove version 5 (`node-store.md`, "A batch that stops below an element"). Of the second application:

- it writes no value and makes no hash. The element keeps its bytes, which are those of the last finalize, and its mark: a read of it answers as before, and the finalize rewrites it as after any write that stopped;
- it is charged nothing more. The cost of a batch is worked out before the batch is applied, and what the first application was charged is dropped with it;
- it says of each element on the way up to the root of the grove what the element hosts (`engine::lignin::stopped::above`). A batch that stops can write Merks of two levels with nothing of the Merk between them, and a node that it puts can then be the node that hosts a Merk whose root the holding keeps: that node names the Merk;
- it writes into the Merk of the element. That is a claim above the stop point, in the one case where the pages leave no other way (section 7).

What is not shown is that no write is refused for a full page after the second application. An element is held only where `node-store.md` says so, and a batch whose element is not held is refused as the first application was, with the error of the tree pages, and nothing is written.

**Where a small Merk is kept.** On grove version 5 a write holds the Merk it changes and the element above it, and the tree pages keep a small Merk in the page of its element (`tree-layout.md`, M1). A write that stops holds no element, and a finalize holds no node of the Merk below the element it rewrites, so no write brings the two together: a Merk that is first written on grove version 6 has its root in a page of its own and stays there. Measured once, 400 trees of two items under one tree, each made and filled by inserts of their own, are in 403 tree pages on grove version 6 and in 5 on grove version 5, with fewer bytes written to the log on grove version 6; where every write that stops holds its element from its first application they are in 67. Each grove reads the same, and the physical checker finds each store sound. `a_small_merk_that_is_first_written_by_a_write_that_stops_keeps_a_page_of_its_own` holds the three to each other for 100 trees. The rule is the engine's (T3, in `lignin-tree`), and this task does not change it: whether a finalize is to bring a small Merk to the page of its element, or a write with no scope open is to hold its element, is open.

**One difference of the engines on grove version 6.** RocksDB moves a subtree in the transaction that wrote under it, once that transaction is finalized. LigninDB lays a move out on its pages, which do not say where a mark stood among the writes, and refuses a move that names a subtree in which a host was behind at any point of the transaction (`lignindb::txn::BatchError::MoveBeside`), after the finalize too: there the move is made by the next transaction. The engine counts a host as one that was behind from the moment it is marked, which is before the group is applied, so a group that marked a host and was then refused counts too. `stop_point_batch_partial_and_move_tests` asserts each for the engine it runs on.

The call that makes the stale hashes of a Merk inside a transaction (`transactions.md`, 18.10) is not used. Merk states every hash of every node it writes, on grove version 6 as before, so a transaction of GroveDB has no stale hash, and a finalize rewrites hosts as a batch's carry does.

## 9. How it is held

Every test below runs on RocksDB and on LigninDB, but for those that say an engine.

| Where | What |
| --- | --- |
| `grovedb/src/estimated_costs/stop_point_tests/` | The cost rules SP1 to SP6, FZ1 to FZ4, OI1 and the estimates, on GroveDB's own write and finalize (`cost-model.md`, section 16.7). |
| `grovedb/src/propagation/tests.rs` | The stop, the finalize, the refusals, the marks and what a rollback makes of them, the scopes side by side, and what changes between transactions: the table below. |
| `grovedb/src/propagation/sequence_tests.rs` | Generated sequences of puts, removals of elements and of trees with what they hold, trees put over empty trees, references, finalizes, savepoints with their rollbacks and commits, for the trees of each of the twelve kinds that keep their elements in a Merk, three levels deep: made on grove version 5 and on grove version 6, each step is taken or refused alike, and the root hash is the same after every finalize and commit and at the end. On LigninDB the physical checker then reads both stores and finds them sound, and the sequences are made once more with every write that stops holding its element from its first application (section 8). |
| `grovedb/src/tests/stop_point_batch_tests.rs`, `stop_point_batch_tree_kinds_tests.rs`, `stop_point_batch_partial_and_move_tests.rs` | Batches: where a batch stops and what it is charged, a tree it puts and fills, removals and SP6, references, every aggregate kind, the five kinds of tree that keep their data flat, the five kinds of indexed tree and a write under an entry, two batches before one finalize, savepoints, partial batches, moves. |
| `grovedb/src/tests/stop_point_ops_merk_tests.rs`, `stop_point_ops_flat_tests.rs`, `stop_point_ops_reference_tests.rs`, `stop_point_ops_host_tests.rs` | The operations that are no batches: inserts and deletes for every aggregate kind, the five flat kinds with their typed reads, elements that keep referrers, hosts that are removed or written over, the operations that are refused while a mark stands, and each with no transaction. |
| `lignin-testkit/tests/stop_points.rs` | The streams that the golden corpus of grove version 5 was recorded from, generated again and applied to two fresh databases of one engine, one on each grove version, for each engine. Each step is taken on both or refused on both, the root hash is the same after every commit of a block and at the end, and on LigninDB the physical checker finds each store sound at the end of its stream. On grove version 6 the block is finalized before its commit, and an operation that is refused because it needs a finalized tree is made again after a finalize. |
| `grovedb/src/engine/lignin/tests/full_pages.rs`, the tests named `.._that_stops_..` (LigninDB, held call for call against RocksDB where both engines are built) | A page with no room (section 8). A grove that grove version 5 made, with a page filled until a write of a Merk alone is refused, is written on grove version 6 by an insert, a batch and a partial batch, for every kind of tree, with a second Merk one level up, with one two levels up, and with one whose element's node hangs under the node above. The tree pages refuse a group and it is applied all the same; every call answers and costs what it does on RocksDB; the physical checker finds the store sound. Each is made again with the elements held from the first application, where no group is refused. A partial batch whose pages have room hands the transaction fewer writes than one that holds its elements. |
| `merk/src/store/lignin/tests/held.rs` | The two statements of the node store that the engine makes (`node-store.md`, "A batch that stops below an element"): `a_batch_that_stops_at_a_merk_holds_its_element_only_where_it_is_said_to`, `a_batch_of_a_group_leaves_out_the_node_above_that_hosts_a_merk_it_hands_over_anchored`. |

`grovedb/src/propagation/tests.rs`:

| What | Test |
| --- | --- |
| Writes that stop and one finalize give the root hash of the same writes carried one by one; a root hash is refused in between; what was written is read back in between | `a_write_stops_and_a_finalize_gives_the_root_hash_of_the_writes_carried_one_by_one` |
| A commit of a transaction that is not finalized is refused, and the database is as it was | `a_commit_of_a_transaction_that_is_not_finalized_is_refused` |
| A proof and a verification are refused before the finalize, and the proofs after it are byte for byte those of grove version 5 | `a_proof_is_refused_before_the_finalize_and_is_that_of_grove_version_5_after_it` |
| A write with no transaction finalizes itself | `a_write_with_no_transaction_finalizes_itself` |
| A write leaves one mark, at the Merk it changed, and none for the root Merk; a second finalize costs nothing | `a_write_leaves_one_mark_at_the_merk_it_changed` |
| A write that stops stages its mark where the subtree has a boundary and no mark | `a_write_that_stops_stages_its_mark_where_a_boundary_is_and_no_mark` |
| An ancestor that eight writes share is handed to the engine eight times on grove version 5, and once, by the finalize, on grove version 6: a count of the nodes put through the handles of the test engine | `an_ancestor_that_many_writes_share_is_written_once_by_the_finalize` |
| A rollback to a savepoint takes the marks of the writes it undoes; a rollback of the transaction takes every one | `a_rollback_to_a_savepoint_takes_the_marks_of_the_writes_it_undoes`, `a_rollback_of_the_transaction_takes_every_mark` |
| A boundary that was given and not written is removed by a finalize, for nothing; one that says it was carried is removed and not carried again | `a_boundary_that_was_given_and_not_written_is_removed_by_a_finalize`, `a_boundary_that_says_it_was_carried_is_removed_and_not_carried_again` |
| A grove version with no finalize does nothing, and refuses where a mark stands | `a_grove_version_whose_writes_carry_to_the_root_finalizes_nothing` |
| A Merk that holds hosts is written after the Merks under them were emptied by writes that stopped (the pending mark of section 8) | `a_merk_that_holds_a_host_is_written_after_the_merk_under_the_host_was_emptied`, `a_host_is_rewritten_by_a_removal_beside_it_after_the_merks_under_it_were_emptied` |
| Two scopes side by side: both end with boundaries given; the child is refused as an overlap with none; a scope that is rolled back leaves no write that stopped (LigninDB) | `a_write_of_a_child_and_a_write_of_an_ancestor_end_side_by_side`, `a_write_that_was_given_no_boundary_reads_its_host_and_is_refused_beside_a_writer_of_it`, `a_write_scope_that_is_rolled_back_leaves_no_write_that_stopped` |
| Two roots of one empty Merk conflict | `two_transactions_that_each_create_the_root_of_one_empty_merk_conflict`, `a_finalize_after_a_commit_beside_it_does_not_hide_the_conflict_of_two_roots` |
| A commit to another Merk does not disturb a transaction that stopped | `a_commit_to_another_merk_does_not_disturb_a_transaction_that_stopped` |
| A page after a local offset is read from the root a write that stopped left, and judges a row that is a tree by the tree's boundary | `a_page_after_a_local_offset_is_read_from_the_root_a_write_that_stopped_left`, `a_page_after_a_local_offset_judges_a_row_that_is_a_tree_by_what_the_tree_holds` |
| A finalize whose batch the engine refuses, and a removal whose marks the engine does not take, return what the engine charged, leave the marks, and are put right by a second finalize or a rollback | `a_finalize_that_fails_returns_what_it_was_charged_and_is_made_again`, `a_removal_whose_marks_are_not_taken_returns_what_the_engine_charged_and_is_rolled_back` |
| A root hash, a proof and a verification look for no mark on a grove version that carries to the root, and a commit does | `the_calls_of_a_grove_version_that_carries_to_the_root_look_for_no_mark` |
| The engine's marks follow the boundaries where a step fails: a finalize made again, a group that is not applied, a write after a record that says it was carried (LigninDB) | `a_finalize_that_is_made_again_has_the_engine_take_the_marks_off_that_it_kept`, `a_group_that_is_not_applied_leaves_no_mark_of_the_engine`, `a_write_after_a_record_that_says_it_was_carried_has_its_host_marked_again` |
