# Hillclimb: bytes logged per transition (PERF-04)

Target 0.100 of RocksDB's bytes logged per transition, accept 0.134, at steady state (create / update / delete), paced. Strictly performance changes: the on-disk format, root hashes, proofs and `OperationCost` stay as they are.

## Setup

- Base: `perf/lignindb-hillclimb` at `42ef7f684`. Branch: `perf/lignindb-hillclimb-bytes-logged`.
- Host: a boat.dev `large` sandbox (8 vCPU, 16 GB, Ubuntu 24.04, kernel 6.8, `fdatasync` of a 4 KiB append 0.47 ms median of 100), rustc 1.97.1. The Mac Studio's `F_FULLFSYNC` (14 ms a sync under the shared load) made a paced load take hours there, so it ran only builds and tests.
- Both engines in every call. A baseline binary and a candidate binary each run over their own copy of one kept reference state (`lignin-bench run --keep --creates 0 --updates 0 --deletes 0 --set pace=block`).

## Iterations

| # | Hypothesis | Change | Bytes logged, LigninDB / RocksDB, create / update / delete: before | After | Evidence | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | A commit's group logs every hash a cell is given, also one that a later transition of the block gives the same field again: the nodes on the paths to the roots of the grove and of each Merk take a hash record for each transition that passes them. A decode of a sample of commit groups (a scratch WAL reader over `lignin_format::wal::scan`) found 28% of the bytes of the tree runs in hash records whose field a later record of the same run set again. | `RunSink` (`lignindb/src/txn/pages.rs`) writes a hash record over the bytes of the earlier record of the same cell and field, while no record in between set the link of that side or put, replaced or removed the cell. Hashes are 32 bytes in place, so every record between applies to a page of the same bytes, and the run takes the page to the same image. | 3,977 / 3,198 / 2,483 B against 22,611 / 20,674 / 21,804 B: 0.176 / 0.155 / 0.114 | 3,291 / 2,495 / 1,788 B: 0.146 / 0.121 / 0.082. Group bytes 3,381 → 2,681 / 2,551 → 1,851 / 2,096 → 1,396 B. Physical bytes 42.9 → 41.6 / 40.9 → 40.6 / 39.1 → 38.1 KB. Wall time and commit of a block within noise (three calls at once) | `runs_refused` stays 0: write-back applies every run to the page before it and compares the result with the frame, so a merge that changed a page would be counted there. `lignindb` tests 989 passed. Golden corpus 430 of 430 (with iteration 2) | yes |
| 2 | Every value out of line that a commit logs takes a record 21 (19 B) after the record that put the cell or its value into the run: `TreeValues::log_values` names the value by the group's address only when the group is written (LG22), and stamps the cell then. The same decode found one such record after the insert of its cell for each value of the group. | `RunSink` writes the place of a record 21 over the place of the cell's value in the earlier insert, replace or record 21 of the same cell (the 12 bytes at the end of the cell and its value length, or the 16 bytes of the record), while no record in between gave the cell a value in line or put, replaced or removed it. Both places are of the same length, so the page has the same bytes between them. | 3,291 / 2,495 / 1,788 B (iteration 1) | 3,260 / 2,476 / 1,794 B: 0.144 / 0.120 / 0.082. Group bytes 2,681 → 2,651 / 1,851 → 1,832 / 1,396 → 1,396 B, 19 B for each value appended (1.6 / 1.0 / 0 a transition); the page steps move by ±10 B between calls | `runs_refused` stays 0. `lignindb` tests 989 passed. Golden corpus 430 of 430 | yes |
| 3 | A commit that carries a tree cell with a placed value to another page repeats the value in its group (0.6 values and 255 B a create). The format names such a value instead, 33 B (`log-format.md` LG23), if whoever keeps the value log holds the file the name points into (LG24). Approved by Grok Bot Dob on the condition that it is crash-safe and uses LG23 and LG24 as they stand. | `TreeValues::log_values` names a value whose cell held a pointer, where the value log has the file, and takes a hold on it under the commit's lock on the counts. The commit keeps the holds once its group is in the log (`ValueStore::keep_named`). A hold ends when the change of the page step that places the value is durable (`placed_named`, `mark_durable`), or when a table checkpoint in force covers the commit (`release_named`). Recovery reads a named value from its file with the owner the record names and holds the file again. The frame keeps the bytes as for every pending value, so no read of a session goes through a name. | 3,213 / 2,537 / 1,728 B (iteration 2, the full workload) | 2,981 / 2,539 / 1,712 B: 0.131 / 0.121 / 0.078 (the full workload). Group bytes 2,636 → 2,400 B in create; value-log dead share 17.6 to 18.0%, physical bytes 42.8 / 41.3 / 39.3 KB, page reads 2.88 / 3.10 / 2.81 and value reads 28.1 / 27.7 / 24.9 a transition as before; root hashes equal on both engines | A decode of the steady state's groups: 11.4 named values a block in place of their bytes. Power-cut sweeps (`lignindb/src/db/tests/named.rs`): 354 cuts × 4 crash plans of a session whose commit names values while the cleaner empties their file, and 207 × 4 of a session that recovers such a commit and goes on; every value read back each time. Five mutants of the retention code (no hold kept; a checkpoint ending every hold; no hold after recovery; a hold ended at the placing; one ended at any durable mark) each fail a test. Workspace suite, golden corpus 430 of 430, `runs_refused` 0. Opus review: approved with suggestions, all taken | yes |

## The full workload

The scoring run's call (`--churn 100000 --creates 200000 --updates 200000 --deletes 200000 --set pace=block --set cache_mb=162`), base and iteration 2 at once over their own copies of the kept state:

| | Bytes logged, create / update / delete | Ratio to RocksDB (22,828 / 21,004 / 22,022 B) | Physical bytes | Wall time a transition | Commit of a block |
| --- | --- | --- | --- | --- | --- |
| base `42ef7f684` | 3,951 / 3,254 / 2,430 B | 0.173 / 0.155 / 0.110 | 44.1 / 42.8 / 40.9 KB | 780 / 969 / 1,064 µs | 1.17 / 1.50 / 1.50 ms |
| iteration 2 | 3,213 / 2,537 / 1,728 B | 0.141 / 0.121 / 0.078 | 42.0 / 41.5 / 39.7 KB | 795 / 982 / 1,066 µs | 1.18 / 1.52 / 1.50 ms |

The base agrees with the scoring run's host B (3,944 / 3,253 / 2,431 B) to 7 B. Both engines end on the same root hash in both calls, and `runs_refused` is 0. Update is within the accept and delete within the target; create is 154 B above its accept of 3,059 B. The time rows of the two calls, run at once, differ by +0.2 to +1.9%; four calls one after the other (churn 20,000, then 40,000 of each phase) moved LigninDB's wall time by up to 70% between calls of one binary on this host, so its time rows show no more than that the change is not a large regression.

## What is left in create

A decode of the steady state's groups (iteration 2, 6,000 creates), per transition: 860 B of child hashes (24.5 records, the paths of the two Merks a create writes into and of their hosts), 498 B of cells put into pages (the new node, the reference and 1.6 carried cells), 325 B of links, 160 B of value and key-value hashes, 706 B of values, of which 255 B are the values of carried cells repeated, and 577 B of page steps (1.6 placings, about 6 regrouped and 4.6 cleaned values, 48 B each). No two records of a run give one field of one cell its bytes any more but where a link, an insert or a removal comes between.

What would take create under its accept without a change of the format:

- **Name the carried values** (`log-format.md` LG23, the record of kind 3, 33 B in place of 19 B and the value): about −246 B a create. It needs LG24, the holds on value-log files that a named value keeps until its end is durable, in write-back, the value log's files and recovery; the format leaves this to PERF-04 and says that until then a writer repeats.
- **Regroup less** (`RegroupPolicy::DEFAULT`, a page whose scan jumps to a quarter of its values is regrouped whole): each value it moves is a 48 B record. A setting of the value log's layout, which the page reads and the reads of PERF-05 and PERF-06 rest on.

## Iteration 3 on the full workload

| | Bytes logged, create / update / delete | Ratio to RocksDB (22,828 / 21,004 / 22,022 B) |
| --- | --- | --- |
| base `42ef7f684` | 3,951 / 3,254 / 2,430 B | 0.173 / 0.155 / 0.110 |
| iteration 2 | 3,213 / 2,537 / 1,728 B | 0.141 / 0.121 / 0.078 |
| iteration 3 | 2,981 / 2,539 / 1,712 B | 0.131 / 0.121 / 0.078 |

Create and update are within the accept of 0.134, delete within the target of 0.100. The time rows of this call are not read: it ran beside the build and the tests of the workspace, and RocksDB's own wall time a create was twice that of the calls before.
