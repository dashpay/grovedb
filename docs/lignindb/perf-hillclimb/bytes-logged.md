# Hillclimb: bytes logged per transition (PERF-04)

Target 0.100 of RocksDB's bytes logged per transition, accept 0.134, at steady state (create / update / delete), paced. Strictly performance changes: the on-disk format, root hashes, proofs and `OperationCost` stay as they are.

## Setup

- Base: `perf/lignindb-hillclimb` at `42ef7f684`. Branch: `perf/lignindb-hillclimb-bytes-logged`.
- Host: a boat.dev `large` sandbox (8 vCPU, 16 GB, Ubuntu 24.04, kernel 6.8, `fdatasync` of a 4 KiB append 0.47 ms median of 100), rustc 1.97.1. The macOS machine's `F_FULLFSYNC` (14 ms a sync under the shared load) made a paced load take hours there, so it ran only builds and tests.
- Both engines in every call. A baseline binary and a candidate binary each run over their own copy of one kept reference state (`lignin-bench run --keep --creates 0 --updates 0 --deletes 0 --set pace=block`).

## Iterations

| # | Hypothesis | Change | Bytes logged, LigninDB / RocksDB, create / update / delete: before | After | Evidence | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | A commit's group logs every hash a cell is given, also one that a later transition of the block gives the same field again: the nodes on the paths to the roots of the grove and of each Merk take a hash record for each transition that passes them. A decode of a sample of commit groups (a scratch WAL reader over `lignin_format::wal::scan`) found 28% of the bytes of the tree runs in hash records whose field a later record of the same run set again. | `RunSink` (`lignindb/src/txn/pages.rs`) writes a hash record over the bytes of the earlier record of the same cell and field, while no record in between set the link of that side or put, replaced or removed the cell. Hashes are 32 bytes in place, so every record between applies to a page of the same bytes, and the run takes the page to the same image. | 3,977 / 3,198 / 2,483 B against 22,611 / 20,674 / 21,804 B: 0.176 / 0.155 / 0.114 | 3,291 / 2,495 / 1,788 B: 0.146 / 0.121 / 0.082. Group bytes 3,381 → 2,681 / 2,551 → 1,851 / 2,096 → 1,396 B. Physical bytes 42.9 → 41.6 / 40.9 → 40.6 / 39.1 → 38.1 KB. Wall time and commit of a block within noise (three calls at once) | `runs_refused` stays 0: write-back applies every run to the page before it and compares the result with the frame, so a merge that changed a page would be counted there. `lignindb` tests 989 passed. Golden corpus 430 of 430 (with iteration 2) | yes |
