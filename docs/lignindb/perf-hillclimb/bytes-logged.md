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

## The gate

One fresh DigitalOcean `so-16vcpu-128gb-intel` droplet in `nyc1` (Intel Xeon Platinum 8358 at 2.6 GHz, 16 dedicated vCPUs, 128 GB, local NVMe, ext4 with `discard`, kernel 6.8.0-149, Ubuntu 24.04), the class and region of the hosts of `scoring-run.md` section 12, running nothing but these calls, one at a time, on 29 November 2026. Base `42ef7f684` and `90559e49` were each built from `git archive` at `/root/src/x` with rustc 1.99.1, `--locked`, an empty target directory and one lock file generated for both (the repository has none): base's `lignin-store` test binary is `299482c6…`, the scored one of sections 2, 7 and 12. The sittings of section 11, the two binaries alternating: each binary's whole run back to back (`run --perf`) twice; a paced load of each, then `writes` of the full workload (`--churn 100000 --creates 200000 --updates 200000 --deletes 200000 --set pace=block --set cache_mb=162`) twice over it, alone; the bulk-load test and the crash-recovery test twice each; the golden corpus. The `fdatasync` of a 4 KiB append, median of 200, before each call: 0.59 to 1.23 ms. Every report of both binaries ends on one root hash on both engines (`f635ed0c…` after the load, `54baa6ff…` after the writes). Ratios are LigninDB / RocksDB of the same run, base's two calls and then the candidate's:

| Measure | Target / accept | Base `42ef7f684` | `90559e49` |
| --- | --- | --- | --- |
| Bytes logged a transition, create / update / delete | 0.100 / 0.134 | 0.173 / 0.155 / 0.110 and 0.173 / 0.155 / 0.110 (3,942 / 3,258 / 2,429 B) | **0.131 / 0.121 / 0.078 and 0.131 / 0.121 / 0.077** (2,983 / 2,544 / 1,707 B) |
| Physical bytes a transition | 0.089 / 0.143 | 0.650 / 0.746 / 0.672 and 0.654 / 0.757 / 0.670 | 0.651 / 0.708 / 0.658 and 0.645 / 0.713 / 0.657 |
| Wall time a transition | 0.168 / 0.268 | 2.06 / 2.07 / 2.08 and 2.10 / 2.10 / 2.08 (1,172 / 1,153 / 1,236 µs) | 2.08 / 2.10 / 2.11 and 2.09 / 2.11 / 2.10 (1,181 / 1,157 / 1,236 µs) |
| Keyed lookups a transition | 0 | 0.054 load; 0.051 / 0.019 / 0.018 | 0.054 load; 0.051 / 0.019 / 0.018 |
| Hashes a transition, iteration two | 0.500 / 0.574 | not measured (iteration two) | not measured (iteration two) |
| Commit of a block | 0.2 / 0.5 | 0.483 / 0.481 / 0.424 and 0.496 / 0.484 / 0.422 | 0.487 / 0.482 / 0.427 and 0.487 / 0.484 / 0.427 |
| Write throughput, 8 threads, iteration two | 5× / 3× | not measured (iteration two) | not measured (iteration two) |
| Bulk load of 1M transitions | 0.173 / 0.346 | 13.88 / 13.50 s against more than 616 / 625 s: under 0.0226 | 13.68 / 13.37 s against more than 627 / 620 s: under 0.0218 |
| Point get, warm / settled | 0.225 / 0.562 | 0.852 / 0.756 and 0.799 / 0.770 | 0.821 / 0.745 and 0.820 / 0.710 |
| Point query with proof, warm / settled | 0.136 / 0.272 | 0.692 / 0.538 and 0.621 / 0.611 | 0.679 / 0.540 and 0.677 / 0.555 |
| 100 references with proof, warm / settled | 0.357 / 0.594 | 0.827 / 0.743 and 0.801 / 0.727 | 0.860 / 0.722 and 0.794 / 0.708 |
| Page reads a transition | 2 / 3 pages | 2.87 / 3.09 / 2.82 and 2.86 / 3.10 / 2.82 | 2.87 / 3.12 / 2.80 and 2.87 / 3.10 / 2.80 |
| Size after 1M transitions | 0.842 / 0.990 | 0.941 and 0.945 back to back; 0.952 paced | 0.933 and 0.870 back to back; 0.943 paced |
| Checkpoint, flushed | 1.5 / 4.0 | 1.01 and 1.01 (3.37 / 3.29 ms); 1.20 paced (4.57 ms) | 1.26 and 0.868 (3.79 / 3.86 ms); 1.07 paced (4.42 ms) |
| Reopen, flushed | 0.645 / 1.935 | 0.591 and 0.555; 0.701 paced | 0.624 and 0.355; 0.673 paced |
| Crash recovery, 256 MB of log | 1 s / 5 s | 0.78 / 0.73 / 0.85 s and 0.77 / 0.71 / 0.82 s | 0.81 / 0.71 / 0.84 s and 0.78 / 0.76 / 0.84 s |
| Root hash, proof bytes, `OperationCost` | identical | 430 of 430 traces as recorded | 430 of 430 traces as recorded |

Bytes logged is within the accept in all three phases with the candidate, in both calls. No other row moves beyond what the base's own two calls differ by: LigninDB's wall time a transition is the same to within 0.8% (1,236 and 1,240 µs a delete with both binaries), and the ratio's moves of 0.01 to 0.03 are RocksDB's, whose calls beside the candidate were 1 to 1.5% faster; the commit of a block is the same or less; the checkpoint of the back-to-back runs took 0.4 to 0.5 ms more with the candidate, where the `fdatasync` probe before those calls was 0.2 ms slower (0.90 and 0.80 ms against 0.68 and 0.62 ms), and the paced loads' checkpoint took less with the candidate (4.42 against 4.57 ms).
