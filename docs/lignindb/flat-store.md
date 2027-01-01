# FlatStore seam

LigninDB task SEAM-03 ([plan](https://github.com/dashpay/grovedb/issues/1052), [task register 1](https://github.com/dashpay/grovedb/issues/1052#issuecomment-6960582299)).

This document is the contract of the flat key-value seam: what `FlatStore` and `PendingPrefixDrops` promise, what is atomic with what, and what holds after a crash. The RocksDB engine meets it today. LigninDB has to meet the same contract (TREE-07, TXN-08, GROVE-04, GROVE-05). The code is in `storage/src/flat.rs` (`grovedb_storage::flat`), and the RocksDB implementation in `storage/src/rocksdb_storage/storage_context/flat.rs`.

It builds on the [storage surface inventory](storage-surface.md) (BASE-04). Cost codes such as `R-tx` and `B-commit` are the ones defined there.

## What the seam covers

GroveDB keeps two kinds of data: Merk nodes, and ordered key-value records that are not Merk nodes. `NodeStore` (SEAM-01) covers the first. `FlatStore` covers the second:

| Records | Keyspace | Written by |
| --- | --- | --- |
| MMR nodes, the bulk-append tree's cached MMR root, dense-tree values and hash records, the commitment frontier. A bulk-append tree is a dense tree and an MMR in one keyspace, and a commitment tree or a private-document store is a bulk-append tree with one more record or none. | the data keyspace of the tree's subtree | the append-only tree crates, and GroveDB for the frontier and one dense read |
| Auxiliary records (Platform state, protocol version, the state-sync restore marker) | the aux keyspace of the root subtree | `GroveDb::put_aux`, `delete_aux`, `get_aux`, `get_aux_by_key_prefix` |
| Auxiliary records of a Merk | the aux keyspace of the Merk's subtree | `Merk::commit` with aux operations, `Merk::get_aux` |
| Merk metadata | the meta keyspace of a Merk's subtree | `Merk::put_meta`, `get_meta`, `delete_meta` |
| Pending-prefix-drop redo records | the meta keyspace of the reserved subtree prefix `pending_prefix_drops_namespace()` | `GroveDb::drop_flat_subtree`, batch `DeleteTree` with a flat drop |

A subtree is identified by its 32-byte prefix. It has four keyspaces: data, aux, meta and roots. The roots keyspace holds the Merk root-key pointer and belongs to `NodeStore`. The data keyspace holds either Merk nodes or flat records, never both, and which one is decided by the element that owns the subtree.

The four keyspaces of one subtree are disjoint, and so are the keyspaces of different subtrees. The same key may hold a different value in each.

On RocksDB a keyspace is one column family restricted to the subtree prefix:

| Keyspace | Column family | Stored key |
| --- | --- | --- |
| data | default | `prefix ‖ key` |
| aux | `aux` | `prefix ‖ key` |
| meta | `meta` | `prefix ‖ key` |
| roots | `roots` | `prefix ‖ key` |

## The trait

```rust
pub trait FlatStore {
    type Cursor<'a>: RawIterator where Self: 'a;

    fn get<K: AsRef<[u8]>>(&self, key: K) -> CostResult<Option<Vec<u8>>, Error>;
    fn put<K: AsRef<[u8]>>(&self, key: K, value: &[u8],
        cost_info: Option<KeyValueStorageCost>) -> CostResult<(), Error>;
    fn delete<K: AsRef<[u8]>>(&self, key: K,
        cost_info: Option<KeyValueStorageCost>) -> CostResult<(), Error>;
    fn cursor(&self) -> Self::Cursor<'_>;
    fn clear(&self) -> CostResult<(), Error>; // provided
}
```

A value of a type that implements `FlatStore` is a handle to one keyspace inside one transaction. The trait has no lifetime parameter and names no engine type. It is used through generics only, so every call is dispatched statically.

Rules that hold for every implementation:

1. **Keys.** A key is the caller's bytes. The handle never shows the subtree prefix, in `get`, in `put` or through the cursor. Keys order as byte strings (`memcmp` order, a shorter key before any key it is a prefix of). The empty key is a valid key.
2. **Sizes.** The seam sets no limit on key or value length. Keys are short today: a few bytes for a position in an append-only tree, 32 bytes for a pending-drop record, and whatever the caller chooses in aux. Aux values can be large: Platform stores its serialized state in one aux record ([P-26](platform-requirements.md)).
3. **`get`** returns the value under the key, or `None`. A read failure is an `Err`, never `None`.
4. **`put`** stores the value, replacing any value under the key.
5. **`delete`** removes the record. Deleting a key with no record succeeds.
6. **`cursor`** returns a cursor that is not positioned: `valid()` is false until the first seek. It walks the records that were visible to the handle when the cursor was opened, in key order, and never shows a record outside the keyspace. `seek(k)` goes to the first key `>= k`, `seek_for_prev(k)` to the last key `<= k`. Stepping past either end makes the cursor invalid. `status()` tells an error from the end of the keyspace. **A step from an invalid cursor is defined**, and it is part of the answer of a query: [A step from no key](#a-step-from-no-key) says where it leads.
7. **Cursor and writes.** One pattern of writing under an open cursor is defined: deleting the record the cursor stands on and then calling `next()`. `clear` uses it. Any other write to the keyspace while a cursor is open leaves that cursor's later results unspecified.
8. **`clear`** is the range delete: it removes every record of the keyspace, and only of that keyspace. The aux, meta and roots records of the subtree stay when its data keyspace is cleared (inventory finding 6).
9. **Refused writes.** A deferred handle opened with no batch is read-only: `put` and `delete` return `Err` and change nothing, and so does `clear` unless the keyspace is already empty. A snapshot read transaction is read-only as well. An immediate handle on it refuses each write, and a batch staged through deferred handles on it is refused when it is applied (`Error::SnapshotReadOnlyTransaction`).

The cursor is the existing `RawIterator` trait. `FlatStore` does not define a second cursor trait, so code that walks a keyspace is the same for a flat keyspace and for Merk records.

**The data keyspace of a subtree and the nodes of its Merk.** On RocksDB a node of a Merk is a record of the data keyspace of its subtree, under the node's key and with the bytes Merk encodes of it. So `get`, `delete` and the cursor of a handle of the data keyspace come to a node as to any record, and a key holds one record whoever wrote it. Today's LigninDB engine keeps the nodes in the Merk's own tree, and a handle of this trait reads the flat records ([engine.md](engine.md#what-differs-on-grove-versions-1-to-3-under-a-tree-that-keeps-flat-records)).

**The writer that keeps nothing** (`lignindb::writer`, [test-engines.md](test-engines.md)) keeps one record under a key of the data keyspace:

| Call | The writer |
| --- | --- |
| `get` under a key | The flat record under the key. Where there is none and the subtree may hold a node, the node under the key as the record Merk makes of it. |
| the cursor | Where the subtree may hold a node, the nodes and the flat records in the order of their keys (`Txn::data_step`), a node as the record Merk makes of it. Otherwise the flat records. |
| `put` and `delete` under a key | The flat record is written or removed, and a node under the key is removed with it: one that the pages hold, one that the transaction wrote, or one that a change set of the same batch puts. |
| a node that is put, and a key that a change set removes | Under a tree that keeps flat records, the flat record under the key is removed. |
| the cursor of the nodes, and the read of a node by its key | Under a tree that keeps flat records, the flat records among the nodes in the order of their keys, each as its bytes. |

A batch applies its records after its change sets ([transactions.md](transactions.md), MV4), so of a node and a flat record that one batch names under one key the flat record stands. A batch that the engine stages for GroveDB names one of them: the staged batch holds one write under a key of the data keyspace, the later one (`lignindb::batch`, "put, of a record or a node"), as a batch of RocksDB does. So where one batch of GroveDB puts a keyed child under the key that its append writes, the child's node stands, on the writer and on RocksDB: GroveDB writes the node after the records of the append.

Whether a subtree may hold a node is asked once while a transaction stands as it is (`Txn::holds_nodes`): of what the transaction and its view note of the Merk, and of the root that the pages have for it. The pages find a node by its key from the root of its Merk, so a Merk for which they name no root holds no node there. A tree with no node beneath it is read and walked as flat records alone. A node that is put or removed looks for a flat record under its key by the tree type of the subtree, and under no other tree: a flat record in the data keyspace of a tree whose data is a Merk is one that GroveDB does not write. A removal of a range of flat records removes flat records and looks for no node: its one caller empties the keyspaces of the namespace of the pending-drop records (`delete_prefix_ranges`), under which no Merk is written.

**The root of the Merk.** The root of a Merk is said by the Merk itself: the writer keeps one statement of the root for each Merk whose root a write moved, a Merk of the pages for which none was made has the root that the pages have, and the record of the element's node that hosts the Merk names the Merk and no root. A write that takes the node under the key of the root leaves the Merk with no root: a flat record that is put or removed under that key, and a change set that removes that key and puts no node there. A node that comes under that key later is not the root for having the key, and the nodes that stay are found by their keys.

**The mark of the Merk.** Whether a Merk may hold a record that its tree does not reach is said by the Merk itself as well. The writer marks a Merk, by its generation, where a batch that puts or removes a node of it is applied to it by key or is not tight, and the record of the element's node that hosts the Merk names the Merk and no mark. Merk's store stages a change set of a Merk only where the change set puts or removes a node (`LigninChangeSet::writes_nodes`, `merk/src/store/lignin/change_set.rs`), and the writer relies on it: a change set that does neither marks nothing, since a commit looks for the Merks it has to state among the prefixes under which its transaction wrote a key (`a_change_set_that_writes_no_node_marks_nothing`, `lignindb/src/writer/tests/looks.rs`). It relies on it once more where a commit lets go of a Merk that its host names no more and that has no root: the pages are asked for a node of such a Merk only where it has the mark, and a debug build holds one with no mark to having no node there (`State::a_key_finds_a_node`, `lignindb/src/writer/txn.rs`; `a_merk_with_no_root_and_no_mark_that_is_let_go_is_held_to_no_node_in_the_pages`, `lignindb/src/writer/tests/hand_over.rs`). A read asks the mark of the generation, and a move takes the mark along with the Merk. The mark says "may": it stays where the last such record went.

**The group of a commit that states a root or a mark.** The writer states each commit as a group of the log of the new store (`lignindb::writer::group`). Over pages in memory it keeps none; over a page store on a file the group is appended to the log of that store before the commit is kept or published (`Session::logging_to`). That log has the root of a Merk under an element, and its mark, in the whole record of the element's node, and nowhere else. So a commit that states such a root, or is the first to mark such a Merk, states that node whole, and where its transaction wrote no key of the node it brings the node as it is committed: the clear of grove versions 1 to 3 writes none. The node that is brought is no write of the transaction: nothing of it is written, and a transaction that writes that key beside it commits before it or after it. A Merk at a place that the element of its host has not is hosted by no element, and a commit that marks it brings no node for it.

Over today's pages a node names the Merks under it through its element alone, which a group cannot state. Where the node that hosts the Merk is held by the pages alone, or its record in the layer keeps what its cell hosts, the group is stated in part and says so (`Session::group_leaves_rows_out`), and the commit is counted (`groups_without_hosts`). This is a rule of this writer over today's pages and not of the format. Over the pages of the new store a cell names the Merks it hosts, so no group is stated in part for this reason, and the count is an error there.

**A value stated over a node that hosts.** A batch states the value of a node from what its handles read. Where a commit beside the transaction wrote the node between that read and the application of the batch, and the node then hosts a Merk or holds the element of a tree whose data is a Merk, the writer dates the stated value at the read, as it dates a kept value, and the commit of the transaction fails with `Conflict` ([transactions.md](transactions.md), CF9, the last row). It asks in this order: whether a commit from outside the transaction was applied since the handles read, once for the batch (`Outside::of`, `lignindb/src/writer/txn.rs`); whether one of those commits wrote the key (`Session::written_since`); and what stands under the key, by the Merks that the record names and by the element, whose value is read from its cell where the record does not hold it (`Session::with_merk_trees`). A value that is stated again as it stands, and one over a key that the transaction wrote before, are not asked. An item meets nothing by this rule, whatever its size. Neither does a tree that keeps flat records and has no keyed child, whose record names no Merk: where a commit since the look made such a tree under the key, the element that the batch states stands over it and the subtree stays entered beneath it.

The read of a batch is the stamp that its handles were opened under: the one they share, and where they differ the oldest among them (`HeldBeside::oldest`, `merk/src/store/lignin/access.rs`), which can refuse a batch whose younger handle read the node after the other commit. A write that a handle makes at once tells the stamp of that handle (`Access::apply_read_at`). A handle does not outlive the end of its transaction for this purpose: a stamp from before the transaction last ended dates no read, after a rollback and after a commit alike, and a value that is stated under it over such a node is taken as met. The engine takes a transaction by value where it commits it, so no handle of GroveDB lives over a commit. The writes that tell no stamp put no node: the drop of the records under a prefix and the removal of a pending-drop record (`LigninUnkept::write`).

So the record of a node names a Merk only at a place that its element has, with the root that the element names. A debug build holds every record that a commit states whole to the place (`lignindb::writer::group`), and `hosts_name_what_their_elements_have` (`grovedb/src/engine/lignin/tests/stale_looks.rs`) walks a grove on this writer and holds the record of each host to its element: any test of GroveDB's library can call it at the close of a history.

`a_key_removed_under_a_tree_that_keeps_flat_records_takes_the_flat_record_under_it`, `a_flat_record_written_under_the_key_of_a_node_takes_the_node`, `a_flat_record_takes_the_node_that_its_own_batch_puts`, `a_flat_record_takes_a_node_that_the_pages_alone_hold` and `the_data_column_may_hold_a_node_from_the_first_write_of_one_on` (`lignindb/src/writer/tests.rs`) hold the writes and the question, each with the rule taken out. `the_flat_cursor_and_the_flat_read_show_a_node_as_the_record_merk_makes_of_it` (`merk/src/store/lignin/unkept_tests.rs`) holds the read and the cursor over the nodes of a Merk. In `lignin-testkit/tests/keeps_nothing.rs`, `the_cursors_under_flat_records_seek_and_step_every_way_as_on_rocksdb` holds both cursors of the writer to RocksDB's one cursor, `a_tree_of_flat_records_with_keyed_children_is_acted_on_as_on_rocksdb` holds a drop, a clear, an element written over the tree, a delete and a move by a batch and a dump of such a tree to RocksDB's answers and costs on every grove version, `a_tree_of_flat_records_with_a_keyed_child_is_moved_as_on_rocksdb_by_every_call_that_moves` holds the calls that move such a tree, `a_child_under_the_key_that_an_append_writes_stands_as_on_rocksdb_in_one_batch_and_in_two` holds a child and the append under its key in one batch and in two calls, and `keyed_children_are_dumped_and_loaded_in_their_transaction_as_on_rocksdb` holds the dump and the load.

`a_flat_record_that_takes_the_node_of_the_root_leaves_its_merk_with_no_root` (`lignindb/src/writer/tests.rs`) and, in `lignindb/src/writer/tests/looks.rs`, `a_removal_of_the_node_of_the_root_leaves_its_merk_with_no_root`, `a_commit_that_states_a_root_and_no_host_brings_the_host_into_its_group`, `a_host_that_is_brought_is_no_write_of_its_commit` and `a_commit_that_states_a_root_under_a_host_of_the_pages_says_that_its_group_is_in_part` hold the statement of the root and the group, each rule with the rule taken out. In `lignin-testkit/tests/keeps_nothing.rs`, `the_root_of_a_merk_under_a_tree_of_flat_records_is_what_its_statement_says` asks the layer through eighty histories of a tree with keyed children (a clear, a clear and a write beside the tree's element, the children deleted one by one and by a batch, a flat record over the node of the root alone, before a clear and beside a child that stays, and a flat record over a child beside the root; on every grove version, with the tree committed before and not), holds every call to RocksDB's answer and cost, and holds the group of every commit to the rules of a group as far as the writer states one. `a_clear_and_a_put_of_the_tree_s_neighbour_commit_in_either_order_as_on_rocksdb` holds the clear beside a transaction that writes the node of the tree's element, and `a_record_over_the_root_under_an_element_of_the_pages_is_stated_in_part` the group that is stated in part.

`a_first_mark_of_a_merk_under_an_element_is_stated_by_its_commit` and `the_group_of_a_commit_states_the_mark_of_the_merk_under_a_host` (`lignindb/src/writer/tests/looks.rs`), `a_mark_under_an_element_that_has_the_place_is_not_passed_over` (`tests/left_out.rs`) and `a_mark_goes_with_its_merk_across_a_move_and_its_commit_states_it` (`tests/moves.rs`) hold the mark and the group that states it: the node that is brought, the node that is stated whole and the place of the Merk each with the rule taken out. In `lignin-testkit/tests/keeps_nothing.rs`, `a_clear_of_a_tree_of_flat_records_whose_children_the_pages_hold_commits_as_on_rocksdb` holds the clear of such a tree over pages that hold its keyed children to RocksDB's answers and costs, with the group of its commit stated in part.

`a_value_stated_over_a_node_that_hosts_is_dated_at_the_read_of_its_batch` and `a_value_stated_over_a_node_is_dated_by_the_element_that_stands_there` (`lignindb/src/writer/tests/looks.rs`) hold the three questions and the stamps, the first with the rule taken out. In `merk/src/store/lignin/unkept_tests.rs`, `a_value_stated_over_a_host_is_dated_at_the_oldest_handle_of_its_group` holds the oldest stamp of a group, `a_value_that_a_handle_states_at_once_over_a_host_is_dated_at_its_opening` the stamp of a handle that writes at once, `a_handle_that_writes_at_once_again_meets_no_write_of_its_own_transaction` several writes of one such handle in one transaction, and `a_handle_that_lives_over_the_end_of_its_transaction_is_not_dated` the handle of an earlier life. In `grovedb/src/engine/lignin/tests/stale_looks.rs`, with another writer's commit between the look of a group and its application: `a_put_over_a_child_tree_that_a_commit_made_since_the_look_is_a_conflict_and_is_put_again` holds twenty-four histories of a put under a tree that keeps flat records (grove versions 1 to 3, an item and a tree, the dedicated insert and a batch, alone and in a caller's transaction), each refused as a conflict and, applied again, equal in every answer, cost and root hash to the history in which the child tree stood before the look; `a_tree_that_a_commit_wrote_since_the_look` a tree that the other commit wrote into, removed and made again, and replaced by an item, which is no conflict; `a_tree_over_a_tree_that_a_commit_wrote_into_between_the_looks_is_put_again` a tree written over a tree into which the other commit wrote between the two looks of the group, which drops what it finds there and is refused all the same, held once it is applied again to RocksDB's answers and costs but for the read of the other writer's element; `a_transaction_opened_before_a_commit_whose_batch_reads_after_it_is_no_conflict` and `two_writers_of_an_item_do_not_meet_by_the_date_of_a_host_whatever_its_size` what the rule leaves alone; and `an_empty_indexed_tree_over_a_tree_that_a_commit_wrote_into_since_the_look_is_put_again` holds an indexed tree to RocksDB's element, child and root hash once the refused batch is applied again. Each of them walks the grove at its closes. In `lignin-testkit/tests/keeps_nothing.rs`, `a_put_at_the_key_of_a_child_tree_is_stated_in_its_group` holds ninety histories of an element put at the key of a child tree, with one writer, to RocksDB's answers and costs but for the item under the child tree, which leaves with its tree on this writer ([engine.md](engine.md#an-element-written-over-a-tree)), and holds the group of each commit to the Merk that stood under the key and to the one that stands there.

## A step from no key

Rule 6 once said that from an invalid cursor only a seek gives a defined position. GroveDB relies on more (D-189): a descending read of an exclusive range seeks to the end of the range and steps back (`QueryItem::Range`, `RangeTo` and `RangeAfterTo` in `grovedb-query/src/query_item/mod.rs`: `iter.seek(end)`, then `iter.prev()`). Where the end is past the last key of the subtree, that step is made from an invalid cursor, and the rows of the read depend on where it leads. So what RocksDB does is the contract on every existing GroveVersion, for the cursor of a flat keyspace and for the cursor of a Merk's nodes ([node-store.md](node-store.md#cursor)) alike.

**The line of a column.** RocksDB keeps the records of one keyspace of every subtree in one column family, under `prefix ‖ key`, and its iterator walks them all in that order: the *line* of the column. A cursor of a subtree is such an iterator, which shows a record of another subtree as no record (`valid()` is false, `key()` and `value()` are `None`). The iterator still stands on that record.

| Cursor | Column family | What its line holds |
| --- | --- | --- |
| the nodes of a Merk (`NodeStore::cursor`), the flat data of a tree (`FlatStore::cursor` of a handle) | default | the nodes of every Merk and the flat records of every tree that keeps its data flat |
| aux (`aux().cursor()`) | `aux` | the aux records of every subtree |
| meta (`meta().cursor()`) | `meta` | the meta records of every subtree, and the pending-prefix-drop records under their reserved prefix |

The `roots` column family has no cursor.

**The moves.** A cursor stands on a record of its line, or nowhere.

- `seek(k)` goes to the first record of the line at or after `prefix ‖ k`, and `seek_to_first()` to the first at or after `prefix`. `seek_for_prev(k)` goes to the last record at or before `prefix ‖ k`, and `seek_to_last()` to the last record at or before the prefix's *bound*: the 32 bytes of the prefix as a number plus one, which for the prefix of all `0xFF` bytes wraps to 32 zero bytes. Where the line has no such record the cursor stands nowhere.
- `next()` and `prev()` go one record along the line from the record the cursor stands on, whichever subtree that record is of, and off the end of the line to nowhere. **From nowhere a step does nothing.** A cursor that was never sought stands nowhere.

So a cursor that has left the keys of its subtree is on the nearest record of another subtree that way, if the line has one, and nowhere if it has none. For a subtree that has records:

| The cursor left its subtree's keys by | The line has a record of another subtree on that side | It has none |
| --- | --- | --- |
| `seek(k)` with every key of the subtree before `k`; `next()` from the last key | It stands on the first record after the subtree. `prev()` goes to the subtree's last key. `next()` goes one record further from the subtree, from where `prev()` comes back by one, or off the end of the line to nowhere. | It stands nowhere: `prev()` and `next()` do nothing. |
| `seek_for_prev(k)` with every key of the subtree after `k`; `prev()` from the first key | It stands on the last record before the subtree. `next()` goes to the subtree's first key. `prev()` goes one record further from the subtree, from where `next()` comes back by one, or off the end of the line to nowhere. | It stands nowhere: `next()` and `prev()` do nothing. |

**A subtree with no record** has no key to come back to, and the line runs straight over the place where its records would be. `seek` and `seek_to_first` leave the cursor on the first record after that place, and `seek_for_prev` on the last record before it, or nowhere where the line has none that way. `seek_to_last` leaves it on the last record at or before the prefix's bound: that is the last record before the place too, unless a record lies at the bound itself, and for the prefix of all `0xFF` bytes, whose bound is 32 zero bytes, it is a record under those bytes or nowhere. `prev()` from the first record after the place goes to the last record before it, and `next()` from that one to the first after it. The cursor is valid after no move.

Which subtree is before or after another is the order of their prefixes, which are hashes of their paths. So the same read of the same tree answers its rows in one grove and nothing in another: a descending read of `..end` with `end` past the last key, of a tree that has rows, answers nothing exactly when the tree's subtree is the last of its column family that holds a record. LigninDB reproduces this on the existing GroveVersions.

**Costs.** Every move is charged as a move (`cost-model.md` C1), also a step that does nothing. `valid()`, `key()` and `value()` of a cursor that is on no record of its subtree are charged the fixed charge of C2, whether it stands on a record of another subtree or nowhere.

**What counts as a record on the line.** A record that a cursor of its own subtree shows: the committed records of the state the cursor reads, with the transaction's applied writes. A staged write is not on it. A record whose delete the transaction has applied is not on it, and a record it has put is.

**On LigninDB** the records of a column are not one keyspace: the nodes of a Merk are in the Merk's own tree. The store's cursors keep the place a cursor of RocksDB has, and ask the engine what lies beside the subtree when a step is made from no key ([node-store.md](node-store.md#the-cursor)). That question is a read of the subtrees beside, so inside a transaction with open write scopes it can be refused as any read can (`transactions.md` SC3), which RocksDB has no word for; the cursor's `status()` gives the refusal.

**On the writer that keeps nothing** (`lignindb::writer`, [test-engines.md](test-engines.md)) the question is answered by `Txn::beside`. It counts what the column family of RocksDB holds beside the subtree, whoever wrote a record and wherever it stands: in the pages the writer was opened over, in a commit of its session, or among the transaction's own writes. The kinds of record on the line, and how the writer comes to each:

| Kind of record | The writer |
| --- | --- |
| A node of a Merk, in the data column | Counted. `Txn::step`: what the layer notes of the Merk, over the pages' cursor. |
| A flat record, in every column | Counted. `Txn::flat_step`: the layer's flat records over the pages'. In the data column the nodes and the flat records of a subtree are one line, in the order of their keys (`Txn::data_step`). A flat record of the pages that the layer removed is no record, although the pages' cursor still comes to it. |
| A mark of a flat drop | Counted as one record. The store's cursor passes the keys that stand for records (`StandIns`), and they are counted after the subtrees. |
| What a drop took out | Not counted, as on RocksDB once the records are deleted: nothing stands under a dropped prefix for the transaction, whatever the pages still hold under it. |
| What a plain delete of a batch leaves behind on RocksDB: the records under the prefix of a tree that it removed with what the tree held | Not counted. The engine drops that subtree, here as on today's pages, and RocksDB keeps the records: the stated difference of [engine.md](engine.md#a-subtree-leaves-with-its-element), "A plain delete of a batch removes a tree with what it holds". |

`each_kind_of_record_is_counted_beside_a_subtree_on_each_side`, `what_a_drop_takes_out_is_not_counted_beside_a_subtree` and `keys_that_stand_for_records_are_counted_beside_a_subtree` (`lignindb/src/writer/tests/cursors.rs`) hold a kind at a time on each side of a subtree, and `the_count_beside_a_subtree_is_that_of_a_map_of_the_column` holds the count to a map of the column in random histories. `a_cursor_that_leaves_its_subtree_stands_as_on_rocksdb_whatever_lies_beside` (`lignin-testkit/tests/keeps_nothing.rs`) holds the place of a cursor and the rows and the cost of a descending read to RocksDB and to today's engine, and to today's engine alone after a plain delete of a batch.

Of the line itself, these are not reproduced:

- `seek_to_last()` on RocksDB seeks back from the prefix's bound. If another subtree has exactly the bound as its prefix and a record under the empty key, the iterator stands on that record, and the cursor is invalid although its subtree has records. For the prefix of all `0xFF` bytes the bound has wrapped, and the iterator stands on no record of the subtree either. On LigninDB `seek_to_last()` stands on the subtree's last key in both cases, and in a subtree with no record on the last record before its place. Prefixes are Blake3 hashes: two of them are consecutive, and one is all `0xFF` bytes, with probability 2^-256 each, which is the case the RocksDB engine's own `seek_to_last` leaves out.
- A cursor that is pointed at another subtree (`Engine::retarget_cursor`, [engine.md](engine.md)) keeps its place on the line on RocksDB. On LigninDB it stands nowhere. Every caller seeks such a cursor before it reads or steps it.
- A flat drop leaves the records of the dropped subtree in their column families until its ranges are deleted ([Pending prefix drops](#pending-prefix-drops)), and until then they are records of the line on RocksDB. On LigninDB the records of a subtree that is dropped through the store (`LigninBatch::drop_subtree`, `LigninSettled::drop_subtree`) are off the line from the drop on, in the transaction that drops it and at every version from its commit, whatever its pages still hold; a subtree that is entered again under the prefix puts its own records on the line. That is what RocksDB shows for a delete that removes the subtree's records with its element. For a flat drop, whoever applies the batch states what the drop leaves on the line (`LigninSettled::leave_behind`): a *mark* for a prefix and one of the data, the aux and the meta keyspace, which a cursor of a handle that was told where the marks are kept (`LigninNodeStore::left_behind_in`) counts as one record of the line under that prefix, until the mark is removed. The LigninDB engine states the marks of a flat drop and removes them in the range deletes of the drain ([engine.md](engine.md#flat-drops-and-their-drain)). So the first step from no key goes where it goes on RocksDB. What is not reproduced is the number of the records: a mark stands for one, whatever the subtree held, so the line has fewer records on that side than on RocksDB where a dropped subtree held more than one. Further steps away from the subtree can come to the end of the line, and stand nowhere, where the cursor of RocksDB still stands on a record, and the steps back from there differ.

## Transactions and visibility

A handle lives inside one transaction. The engine hands it out in one of two write modes. Which mode is used at each call site is part of what must stay the same, because trees are written against it and costs depend on it.

**Deferred.** `put`, `delete` and `clear` stage their writes in the multi-context batch (`StorageBatch`) the handle was opened with.

- A staged write is not visible to `get` or to the cursor, through this handle or any other. The append-only trees are written for this: they keep in memory what they have to read again before the batch is applied.
- The batch is applied to the transaction as one unit (`commit_multi_context_batch`). Every write staged through any handle of that batch becomes visible at that moment, to every handle of the transaction.
- The batch keeps one outcome per key, not a log. Within one operation a put wins over a delete of the same key. Across operation boundaries (`StorageBatch::next_operation`) the later operation wins. This rule is the batch's (TXN-08), not the handle's.
- If the batch is dropped without being applied, none of its writes happen.

**Immediate.** `put` and `delete` write to the transaction at once and the handle's own reads see them. GroveDB uses immediate handles only in state-sync restore.

In both modes a read sees the transaction's applied writes and, under them, the state the transaction reads from. For a plain write transaction that is the latest committed state at the moment of the read, not a snapshot taken when the transaction started ([P-08](platform-requirements.md)). For a snapshot read transaction it is the state pinned when it started.

What is atomic with what:

| Unit | Atomic |
| --- | --- |
| The writes staged in one batch | They are applied to the transaction together or not at all. |
| The writes applied to one transaction | They commit together or not at all, with every Merk write of the same transaction. A flat record and the Merk element that commits to it can therefore never disagree after a commit or a crash. |
| A rollback to a savepoint | It undoes the applied flat writes made since the savepoint, together with the Merk writes. |

After a crash the database is at some committed transaction (DEC-04). No flat keyspace is ever ahead of or behind the trees.

## Costs

Every method returns its `OperationCost` with its result. The trait does not say what a call costs. The cost model of the GroveVersion in force does (BASE-06 specifies it; since SEAM-05 it is the functions of `grovedb_costs::cost_model`, which both engines call). The seam only fixes where a cost is reported, because callers drop some costs and keep others (inventory finding 10):

| Call | Deferred handle | Immediate handle |
| --- | --- | --- |
| `get` | reported by the call (`R-tx`: one seek, the value's length as loaded bytes) | zero (`R-imm`) |
| `put`, `delete` | zero at the call (`W-tx`); reported when the batch is applied (`B-commit`) | zero (`W-imm`) |
| cursor moves and reads | reported by each call (`I-move`, `I-key`, `I-value`) | the same |
| `clear` | the cursor walk at the call, the deletes when the batch is applied (`CLR`) | the cursor walk only |

`cost_info` is the caller's own account of a write. When it is given, the model charges from it and not from the record. These rules of today's model are visible through the seam and have to survive SEAM-05 unchanged:

- A `put` of a new record (`cost_info.new_node`) into a **data** keyspace gives the key's cost without the subtree prefix. The engine adds the cost of the full stored key, `32 + key length` plus the length of that number as a varint. The aux and meta keyspaces take `cost_info` as it is given.
- A `put` with `KeyValueStorageCost::prepaid()` is charged nothing when the batch is applied, not even a seek.
- A `delete` with no `cost_info` is charged from the **committed** state, not from the transaction: two seeks, the committed value's length as loaded bytes, and the stored key and value with their length varints as removed bytes. For a record that is not in the committed state, such as one the same transaction wrote, the value counts as empty: two seeks, no loaded bytes, and the stored key with its length varint plus one byte as removed bytes.
- An immediate handle ignores `cost_info`.

`clear` is defined in terms of the other operations so that its cost is too: one seek to the first record, then for each record `valid` and `key` on the cursor, one `delete` with no `cost_info`, and one `next`. An engine may remove the range in one step. It must still report this cost on every existing GroveVersion.

Nothing in the signature is RocksDB's. `CostResult` is how a call reports what the model computed, and `cost_info` is an input to the model. `ChildrenSizesWithIsSumTree`, which `StorageContext::put` takes, is a Merk node property and is not part of `FlatStore`: a flat record has no children.

## Pending prefix drops

A flat drop removes a subtree in O(1): it deletes the subtree's element from the parent Merk and leaves the subtree's records where they are. They are reclaimed later, outside consensus. The link between the two steps is a redo record.

```rust
pub struct PendingPrefixDropRecord {
    pub primary_prefix: SubtreePrefix,     // key of the record
    pub path: Vec<Vec<u8>>,                // for the liveness guard
    pub doomed_prefixes: Vec<SubtreePrefix>,
}

pub fn stage_pending_prefix_drop<S: FlatStore>(
    meta: &S, record: &PendingPrefixDropRecord) -> CostResult<(), Error>;

pub trait PendingPrefixDrops {
    fn pending_prefix_drop_records(&self) -> Result<Vec<PendingPrefixDropRecord>, Error>;
    fn delete_prefix_ranges(&self, prefixes: &[SubtreePrefix]) -> Result<(), Error>;
    fn remove_pending_prefix_drop_record(&self, primary_prefix: &SubtreePrefix)
        -> Result<(), Error>;
}
```

**The record.** It lives in the meta keyspace of the reserved subtree prefix `pending_prefix_drops_namespace()`, which is `Blake3("grovedb_pending_prefix_drops_v0")`. Its key is the primary prefix of the dropped subtree. Its value is `[version = 0] [doomed count] [doomed prefixes, 32 bytes each] [segment count] ([segment length] [segment])*`, with every count and length one byte. Both engines store these bytes: the record is charged as an ordinary meta `put` with no `cost_info`, so its length is part of the drop's `OperationCost`.

**Staging.** `stage_pending_prefix_drop` writes the record through a deferred meta handle of the batch that also carries the parent-Merk delete. So the record and the delete are applied together and commit together. There is no committed state in which the element is gone and the record is missing, or the reverse.

**The drain.** `GroveDb::flush_pending_prefix_drops` runs after a commit that contained drops and at startup. For each record it checks that the dropped path does not resolve to a live element (that guard is GroveDB's, above the seam), then calls `delete_prefix_ranges` and `remove_pending_prefix_drop_record`. The three operations of `PendingPrefixDrops` follow these rules:

1. **Outside the transaction.** None of them takes a transaction. Each takes effect on its own as soon as it returns, as a commit of its own. None returns or adds to an `OperationCost`.
2. **`pending_prefix_drop_records`** lists the records of the latest committed state, in ascending order of primary prefix. A record that is staged, or applied to a transaction that has not committed, is not listed. So a drop that can still roll back is never reclaimed. The order is part of the contract because the drain reports the first record it could not resolve.
3. **`delete_prefix_ranges`** removes every record under each given prefix in all four keyspaces of that subtree, Merk nodes and root pointer included. It refuses the all-`0xFF` prefix. Calling it on a prefix with no records changes nothing.
4. **`remove_pending_prefix_drop_record`** removes one record. Removing a record that is not there succeeds.
5. **Readers.** A reader that pinned a committed state before a range was deleted still sees the records: snapshot read transactions, state-sync sessions and checkpoints taken earlier. A checkpoint taken between the drop and the drain carries both the record and the data, and can be drained itself.
6. **Caller's side.** The caller passes only prefixes that no live element refers to, and nothing writes under them. What an open write transaction that wrote under such a prefix observes is not specified.
7. **Order after a crash.** The steps are durable in the order they were made. If a later step survives a crash, every earlier step did. A record can therefore never be gone while its ranges are still there.

Because every step is idempotent and they are ordered, a drain interrupted anywhere is finished by running it again:

| Crash after | On restart | The next drain |
| --- | --- | --- |
| the drop committed, no drain step yet | element gone, record listed, records of the subtree present | deletes the ranges, removes the record |
| some of the record's ranges deleted | record listed, those ranges empty | deletes all its ranges again (no change for the empty ones), removes the record |
| all ranges deleted, record still there | record listed, ranges empty | deletes nothing, removes the record |
| record removed | nothing left | nothing to do |

If a step fails, the drain returns the error and the record stays for the next run. Records reclaimed earlier in the same run stay reclaimed.

On RocksDB the range delete is one range tombstone per prefix and column family, written directly to the database, because an optimistic transaction cannot carry a range delete. On LigninDB it is the engine's subtree drop (TREE-09, GROVE-05): unlink in O(1), reclaim pages later. A flat drop through the LigninDB engine drops the subtree with its element, in the drop's own commit, so the range delete of its record, which the drain makes once the dropped path leads to no element, finds nothing entered unless a write that no element leads to entered a subtree there since, and removes the marks that the drop left for the prefixes that held a record ([engine.md](engine.md#flat-drops-and-their-drain)): one commit for each such prefix, and one for the removal of the record; the reads that differ until then are row D3 of `transactions.md` 14.5. The contract above holds on both engines, with the report counts and the record left in place after a step that failed (`engine.md`, "Flat drops and their drain").

## Other paths that bypass the transaction

Inventory finding 7 lists three paths that write to the database directly. The drain is described above. The other two are engine operations (`Engine`, SEAM-04), not `FlatStore` methods, but they act on flat keyspaces, so their contract is recorded here.

**`wipe`.** Removes every record of every keyspace of every subtree: tree data, roots, aux and meta, the pending-drop records with them. It takes no transaction and is not charged. On RocksDB it clears one column family after another (default, roots, aux, meta), each with one range tombstone, so it is not atomic: a crash part-way leaves some keyspaces empty and others full. The database must open after such a crash, and a second `wipe` completes the first. Platform relies on exactly that: it guards a wipe with a marker file and wipes again at the next start ([P-23](platform-requirements.md)). LigninDB may make `wipe` atomic. It may not leave a state that fails to open. What a transaction that is open during a wipe observes is not specified.

**`ingest_subtree_sst`** (feature `unsafe-dump-load`). Loads records prepared outside the database into one keyspace, bypassing any open transaction. The caller guarantees that the target subtree is empty and recovers from a failure by wiping, as the documentation of `GroveDb::ingest_subtree_sst` requires. Platform's use of it is [P-30](platform-requirements.md). It is a hatch of the RocksDB engine alone. GROVE-09 put beside it a load that every engine has and that bypasses nothing: `GroveDb::load_subtree` writes the records of a dumped subtree, flat records among them, through the handles of this seam as writes of a transaction ([engine.md](engine.md#dump-and-load)).

## What changed in the code

- `grovedb_storage::flat` holds `FlatStore`, `PendingPrefixDrops`, `stage_pending_prefix_drop`, `PendingPrefixDropRecord`, `pending_prefix_drops_namespace` and `SubtreePrefix`. It compiles without the `rocksdb_storage` feature. The record type and the namespace moved there from `rocksdb_storage`, which still re-exports them. The namespace is now a constant, checked against the Blake3 hash by a test.
- Both RocksDB contexts implement `FlatStore` for their data keyspace. `aux()` and `meta()` on a context return the handles of the other two keyspaces (`AuxKeyspace`, `MetaKeyspace`). Each method forwards to the `StorageContext` method of the matching column family and is `#[inline]`, so no call allocates, copies or dispatches more than before.
- `RocksDbStorage` implements `PendingPrefixDrops` by forwarding to its inherent methods.
- `PrefixedRocksDbTransactionContext::clear` is now `FlatStore::clear`, the same loop as before.
- `raw_iter_meta` was added to both contexts, for the meta cursor.
- The append-only tree crates (`grovedb-merkle-mountain-range`, `grovedb-bulk-append-tree`, `grovedb-dense-fixed-sized-merkle-tree`, `grovedb-commitment-tree`, `grovedb-private-document-store`) are generic over `S: FlatStore` where they were generic over `S: StorageContext<'db>`. Their eleven storage calls (finding 4) are `FlatStore::get` and `FlatStore::put`. Their mock contexts (finding 13) implement `FlatStore`.
- GroveDB's own flat call sites go through the seam: the aux operations and the state-sync restore marker through `aux()`, the pending-drop record through `stage_pending_prefix_drop`, and its direct reads and writes of flat records (the dense value read, the commitment frontier) through `FlatStore`. The drain still calls the `RocksDbStorage` methods by name; they are the ones `PendingPrefixDrops` forwards to. `GroveDb` holds a concrete `RocksDbStorage` until SEAM-04, so nothing in GroveDB is generic over these traits yet.

`StorageContext` is unchanged. Merk still reaches its aux and meta records through it; SEAM-01 owns that code and SEAM-04 joins the two seams.

## Left to later tasks

- **SEAM-04.** The RocksDB contexts expose the aux and meta handles as inherent methods. A handle type that is generic over the engine needs a trait for "the flat keyspaces of a subtree handle"; that belongs with the `Engine` trait, which decides what a subtree handle is. `PendingPrefixDrops` is meant to become a supertrait or a part of `Engine`, next to `wipe`.
- **SEAM-04, GROVE-12.** `FlatStore` does not require `Send`. The RocksDB deferred handle holds a reference to a `StorageBatch`, which is not `Sync`. Parallel writers need a decision on that for flat handles as for Merk handles.
- **SEAM-05.** Done: the formulas in "Costs" are functions of the versioned cost model (`grovedb_costs::cost_model`; [cost-model.md](cost-model.md), section 14). The table of where each cost is reported stays.
- **TREE-07, GROVE-01, GROVE-04.** `FlatStore` reports costs, and `lignin-tree` must not know cost rules. So LigninDB's implementation of `FlatStore` is an adapter above the engine: it wraps the engine's flat keyspace handle and cursor, and gets every cost from the model. The engine's own flat keyspace (TREE-07) needs the same operations and the same ordering, without costs.
- **MERK-05.** Merk's aux and meta records can use `aux()` and `meta()` once Merk holds a handle that offers them.
- **A cursor error inside `clear`.** `clear` stops when the cursor becomes invalid and does not look at `status()`, as before this task. A cursor that fails part-way therefore ends the walk without an error. Changing that changes behaviour and was left alone.
