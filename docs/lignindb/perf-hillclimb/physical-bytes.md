# Perf hillclimb: physical bytes written per transition

Target row of the plan ([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052)), PERF-04 / PERF-08: physical bytes written per transition at steady state, paced, as LigninDB over RocksDB in one call on one host. Target 0.089, accept 0.143.

## How it is measured here

Not on the reference hosts. Every number below is from a Boat.dev `large` sandbox (8 vCPU AMD EPYC, 16 GB, Linux 6.8, `fdatasync` of a 4 KiB append 2.0 ms median), because a paced run on the macOS machine waits on `F_FULLFSYNC` (20 ms median there, shared host) and a load plus one `writes` call would take most of a day.

- Reference state: `lignin-bench run --scratch REF --engine rocksdb --engine lignindb --keep --creates 0 --updates 0 --deletes 0 --set pace=block` at `42ef7f684`, once (87 min).
- Each measurement: `lignin-bench writes` over a copy of that state, `--churn 100000 --creates 200000 --updates 200000 --deletes 200000 --set pace=block --set cache_mb=162`. The baseline call has both engines. RocksDB's bytes are the same in every call to within 0.01% (`scoring-run.md` section 3), so the sweeps run LigninDB alone and are read against the baseline's RocksDB.
- Several calls ran at once on the sandbox. That moves the time rows and not the byte counts: write-back has a turn for every block under `pace=block`, and the cleaner works towards its target whatever the pace. No time row below is read.
- The profiler for bytes is the engine's own accounting: the `writes` details (`benchmarks.md`), with a local build that also reports `CleanerStats::segment_bytes_by_dead` and `value_bytes_by_dead`, and traces of the cleaner's checkpoint requests, of the age of each chain a consolidation ends, and of the age of each block the cleaner copies. None of that instrumentation is committed.

## Baseline at `42ef7f684`

Create / update / delete, bytes a transition.

| | create | update | delete |
| --- | --- | --- | --- |
| LigninDB physical | 44,739 | 42,989 | 40,909 |
| RocksDB physical | 66,056 | 58,558 | 60,348 |
| **ratio** | **0.677** | **0.734** | **0.678** |
| log | 3,940 | 3,263 | 2,428 |
| new blocks (`segment_bytes`) | 8,356 | 7,711 | 7,675 |
| new values (`value_log_bytes`) | 713 | 459 | 17 |
| regrouped values | 2,657 | 2,762 | 1,008 |
| table checkpoints | 5,378 | 5,221 | 5,863 |
| cleaner, blocks | 21,573 | 20,205 | 21,915 |
| cleaner, values | 2,122 | 3,369 | 2,002 |
| size at the phase's end, LigninDB / RocksDB | 1,261 / 1,331 MB | 1,252 / 1,289 MB | 1,075 / 1,259 MB |

What the profile says:

- **The floor.** The log, the new blocks and the new values alone are 13.0 / 11.4 / 10.1 KB, over the accept of 9.4 / 8.4 / 8.6 KB (0.143 of this run's RocksDB). With no cleaner, no table checkpoint and no regrouping at all the row would still miss. The new blocks are mostly base images: 0.33 consolidations a transition (chains reach the 8-delta threshold, the byte threshold of half a 32 KiB page is never what ends them), each a page image of about 22 KB before compression.
- **The cleaner copies 2.6 bytes of live blocks for every byte of new block**, 85% of them out of segments 20 to 40% dead (`segment_bytes_by_dead`). A trace of its choices: every victim is 27 to 30% dead while the segments as a whole are 16% dead. The dead bytes are spread evenly over the segments, and greedy cleaning at a target of 14% has to take segments that are mostly live.
- **The table checkpoints are the cleaner's.** Every one of them is asked for by the cleaner (`cleaner_checkpoints` = `table_checkpoints`), one each 550 transitions, about 3 MB each (the whole page table). A trace of the requests: each is the "no room" request. What waits to be deleted is 12 to 15 MB, 2.9 to 3.5% of the 420 MB of blocks, and the next victim, 4 to 7 MB (write-back seals its segments at 1% of the blocks), does not fit under the 4% of `checkpoint_dead_percent`.
- **Ages.** Of the dead bytes a consolidation leaves, about a quarter are of chains under 512 versions old and about 70% of chains 2,048 to 16,383 versions old. Of the bytes the cleaner copies, about 30% are of blocks under 512 versions old.

## Iterations

| # | Hypothesis | Change | Before → after, physical B a transition (c / u / d) | Profile | Kept |
| --- | --- | --- | --- | --- | --- |
| 1 | The cleaner copies young blocks (30% of its copies are under 512 versions old) that would die if it waited. An LFS cost-benefit order, dead share over the bytes read and written times the age of the segment's newest live block, should let young segments die further before they are copied | `victims` ordered by `dead × age / (block + live)`, with the age the versions since the newest live link into the segment (same order as before among segments of one age); `lignin-store` cleaner tests pass | 44,739 / 42,989 / 40,909 → 53,450 / 54,780 / 50,374 (+19 to +27%) | The cleaner's block copies rose to 29.0 / 30.2 / 29.8 KB, 14 KB of them now out of segments 0 to 20% dead: the cleaner's own segments hold copies with old versions, so they look old and are taken while they are nearly all live. Checkpoints rose with them (6.6 / 6.8 / 7.2 KB) | no, reverted |

### Settings that trade space for bytes (measured, not taken)

Existing settings, the engine unchanged (`--set`), LigninDB alone against the baseline above. The size is each phase's at its end. None of them is space-neutral, which the size row (accept met at 0.948 in the scoring run) does not leave room for, so none is proposed.

| Setting | Physical (c / u / d) | Size at end against the baseline |
| --- | --- | --- |
| `chain_deltas=16` | 34,215 / 33,123 / 32,107 | +2.9 / +2.9 / +4.0% |
| `chain_deltas=12` | 38,324 / 36,032 / 34,024 | +2.0 / +1.5 / +2.8% |
| `cleaner_checkpoint_dead=8` | 39,802 / 39,049 / 35,490 | +1.2 / +0.6 / +0.8% |
| `chain_deltas=16`, `cleaner_target=12` | 38,163 / 37,675 / 35,986 | +2.4 / +2.2 / +4.7% |
| `cleaner_checkpoint_dead=8`, `cleaner_target=12` | 44,898 / 43,855 / 40,480 | +1.1 / −1.0 / +1.4% |
| `chain_deltas=16`, `cleaner_checkpoint_dead=8`, `cleaner_target=11` | 34,364 / 33,679 / 31,528 | +2.6 / +2.2 / +3.8% |

Longer chains add live bytes (deltas a reader still needs), which a lower cleaner target does not give back; a lower target buys its space with copies.

### Iterations, continued

| # | Hypothesis | Change | Before → after, physical B a transition (c / u / d) | Profile | Kept |
| --- | --- | --- | --- | --- | --- |
| 2 | The cleaner takes segments 27 to 30% dead because the blocks of pages that commits change often (a quarter of the dead bytes, of chains under 512 versions old) die among the blocks of pages that live for thousands of versions, in the one segment write-back fills: once the young blocks have died the segment is mostly live, and the cleaner copies the rest to give back their dead bytes. Two write-back segments, one for the blocks of young chains, should leave segments that are nearly all dead and segments that are nearly all live | Write-back fills a second segment with the blocks of pages whose newest base image is under 1,024 versions old (`HOT_CHAIN_VERSIONS`), deltas and images alike | 44,739 / 42,989 / 40,909 → 36,411 / 34,777 / 31,399 (−19 / −19 / −23%), size at the phase's end +0.4 / −0.2 / +0.3% | Cleaner block copies 21.6 / 20.2 / 21.9 → 14.8 / 13.7 / 14.2 KB, checkpoints 5.4 / 5.2 / 5.9 → 4.1 / 3.9 / 4.3 KB; new blocks, log, regrouping and page reads unchanged | no: 10 tests of `flush` fail. A test store is young, so every second write of a page went to the other segment, where those tests look for it in the first (a fault planted in the segment of the page's first block, a sync counted on it) |
| 3 | As 2, with "young" read against the store instead of a fixed number of versions, so that a store whose chains last about alike (a young one, every test's) keeps one segment | A chain is young when it is less than a quarter of the mean lifetime of the chains write-back ended lately (`Lifetimes`: a running mean over the chains that a new base image ended, the latest weighing a 64th) | 44,739 / 42,989 / 40,909 and 44,698 / 43,734 / 41,864 (two runs) → 36,961 / 35,263 / 31,700 and 37,005 / 35,347 / 31,790 (two runs): −17 / −18 / −23%. Ratio to RocksDB 0.677 / 0.734 / 0.678 → **0.560 / 0.602 / 0.525**. Size at the phase's end 1,261 / 1,247 / 1,075 and 1,261 / 1,249 / 1,084 MB against 1,261 / 1,252 / 1,075 and 1,263 / 1,256 / 1,079 MB | Cleaner block copies → 15.2 / 14.1 / 14.5 KB, checkpoints → 4.2 / 3.9 / 4.3 KB; bytes logged, new blocks, regrouping, the value cleaner and page reads a transition as before, within the two baselines | yes |
| 4 | The quarter of the mean that makes a chain young is a guess: a looser or a tighter cut might sort the blocks better | The cut at a half and at an eighth of the mean, by a local build that reads it from the environment (not committed) | 3: 36,961 / 35,263 / 31,700 and 37,005 / 35,347 / 31,790 → a half: 36,997 / 35,735 / 32,051; an eighth: 40,246 / 37,581 / 35,166 | A half sends more of the blocks of chains of middling age to the young segment, where they are not young enough to die together; an eighth leaves more of the young blocks among the others (cleaner block copies 17.8 / 15.8 / 17.0 KB) | no: a quarter stays |
| 5 | The value log mixes as the segments did: a regrouping of a page whose chain is young appends values that the next regrouping of the page, a few hundred versions later, leaves dead, beside values that live for thousands | Write-back fills a second value-log file with the copies of the regroupings of young chains | 3 (as above) → 38,589 / 36,074 / 32,133 and 38,298 / 36,213 / 31,834 (+1 to +4%) | The value cleaner moved as much as before (2.1 / 3.4 / 2.0 KB, 4.7 / 7.3 / 4.4 values a transition, out of files 40 to 60% dead): the values it moves die by the updates and deletes of their documents, spread evenly, and not by regroupings. The block copies were also up, 16.0 to 16.1 / 14.5 / 14.5 to 14.7 KB, for a reason this profile does not show | no, reverted |
| 6 | With 3, a trace of where the cleaner's copies come from (a local build that names each victim's writer) says 70% of them are out of the cleaner's own segments, 20% out of the segments of the load, 10% out of write-back's segment of young chains and none out of its other one. The cleaner copies chains whose page is about to get a new base image: a chain ends whole once it has its 8 runs, so a copy of a chain with most of its runs, or behind a newer image, dies soon after the copy, among copies of chains with their life before them, and the cleaner copies the survivors again | The cleaner fills a second segment with the copies of the blocks of chains with at least half the runs `max_chain_deltas` allows, and of the blocks behind a newer base image | 3: 36,961 / 35,263 / 31,700 and 37,005 / 35,347 / 31,790 → 36,110 / 33,259 / 30,648 and 35,758 / 33,252 / 30,701 (two runs): −2.8 / −5.8 / −3.4%. Ratio to RocksDB **0.544 / 0.568 / 0.508**. Size at the phase's end 1,266 / 1,246 / 1,076 and 1,265 / 1,246 / 1,077 MB against 1,261 / 1,247 / 1,075 and 1,261 / 1,249 / 1,084 MB | Cleaner block copies 15.2 / 14.1 / 14.5 → 14.6 / 12.6 / 13.8 KB, checkpoints 4.2 / 3.9 / 4.3 → 3.9 / 3.5 / 4.1 KB; page reads as before. Measured on a fork of the sandbox (the same machine type), the runs of 3 on the sandbox itself | yes |
| 7 | With 6 the copies come out of the cleaner's segment of chains soon to end (65%), the segments of the load (25%) and write-back's segment of young chains (10%), and none out of its other segment: a tighter cut, three quarters of the runs, might leave a segment that dies more completely | The cut at three quarters of `max_chain_deltas` (6 of 8) instead of half | 6: 36,110 / 33,259 / 30,648 and 35,758 / 33,252 / 30,701 → 35,148 / 33,897 / 30,563 and 35,247 / 33,866 / 30,689: −2.0 / +1.9 / −0.1% | Fewer copies in create (14.0 against 14.6 KB), more in update (13.1 against 12.6 KB): what the tighter cut sends to the other segment dies there instead | no: half stays |

A code review of the whole diff (Claude Opus, `code-review-validator`) found no blocker against the constraints: the on-disk format, what readers are given, root hashes, proofs and `OperationCost` are unchanged; every segment, write-back's two and the cleaner's two, is synced by `SegmentStore::sync` before a table checkpoint that names it is installed; a sync that fails on either writer is handled as before; nothing assumes a single writer; recovery adopts any number of open segments. Its should-fix (a stale sentence of the cleaner's module documentation) and its notes on doc comments that still named one segment are fixed, and the running mean of chain lifetimes is now taken only from blocks that were written.

## Where it stops, and why

Kept: 3 and 6. Same host, paced, 162 MiB, create / update / delete:

| | Physical, B a transition | LigninDB / RocksDB | Size at the phase's end |
| --- | --- | --- | --- |
| baseline `42ef7f684` (two runs) | 44,739 / 42,989 / 40,909; 44,698 / 43,734 / 41,864 | 0.677 / 0.734 / 0.678 | 1,261 / 1,252 / 1,075 MB; 1,263 / 1,256 / 1,079 MB |
| 3 + 6 (two runs) | 36,110 / 33,259 / 30,648; 35,758 / 33,252 / 30,701 | **0.544 / 0.568 / 0.508** | 1,266 / 1,246 / 1,076 MB; 1,265 / 1,246 / 1,077 MB |
| accept / target | 9,446 / 8,374 / 8,630; 5,879 / 5,212 / 5,371 | 0.143 / 0.089 | |

**The accept is out of reach without a change of format or behavior.** After 3 and 6 the parts are, create / update / delete in KB a transition:

| Part | KB |
| --- | --- |
| log (commit groups, page steps) | 3.9 / 3.3 / 2.4 |
| new blocks | 7.9 / 7.3 / 7.3 |
| new values | 0.7 / 0.5 / 0.0 |
| regrouped values | 2.7 / 2.8 / 1.0 |
| value cleaner | 2.2 / 3.3 / 2.0 |
| table checkpoints | 3.9 / 3.5 / 4.1 |
| block cleaner | 14.6 / 12.6 / 13.8 |

The first five alone are 17.4 / 17.2 / 12.7 KB, about 0.26 / 0.29 / 0.21 of RocksDB: with a block cleaner and table checkpoints that wrote nothing at all, the row would still be at about twice the accept. Each of those five is set by something this hillclimb may not change:

- **The new blocks** are mostly base images: a page of 32 KiB gets a new image every 8 delta runs (0.32 consolidations a transition), an image of about 23 KB that LZ4 brings to about 18 KB (Merkle hashes do not compress). Fewer images means longer chains, which the settings measured above show costs 2 to 4% of size on disk (the size row) and more blocks a cold read; smaller images means another page size or another compression, which are the format.
- **The log** is the commit groups, the cells and hashes each transition changes (`log-format.md`), already 0.17 / 0.16 / 0.11 of RocksDB's log: its encoding is the format.
- **The values** are written twice by design, once in the commit's group and once in the value log (`value-log-format.md`), and regrouped before a new base image for the locality of the reads of the proofs and scans: fewer regroupings is a trade with the read rows, which this target does not own.
- **The block cleaner and the table checkpoints** are what holding the segments to 14% dead costs (`CleanerConfig::target_dead_percent`), and a table checkpoint is the whole page table (3 MB at this size) by format. A looser target buys bytes with the size row.

What is left within the rules is small: the last iteration that moved the row moved it 3 to 6%, and the three around it moved it not at all.

**The other rows.** In every run above, kept or not, bytes logged and page reads a transition stayed within the baselines' spread, and so did the size at each phase's end. The time rows could not be measured on the sandbox. Four calls alone, base and 3 + 6 in turn, both engines, paced, 256 MiB, 50,000 + 3 × 100,000 transitions, gave LigninDB 560 to 721 µs a transition for the baseline and 597 to 801 µs for 3 + 6. RocksDB took 222 to 508 µs for the same work across those four calls, and its measuring thread 227 to 545 µs of CPU, which is a shared virtual machine and not either engine. Nothing in 3 or 6 runs on a committer's thread: they choose the file that write-back and the cleaner append a block to, on their own threads, and the cleaner copies about a third fewer bytes. The time rows are for the reference run to settle.

Every kept commit passed, on its own tree: `lignin-ci.sh test` (the LigninDB crates with every feature, and Merk's node store on LigninDB), `lignin-golden replay --engine lignindb` (430 traces, 430 as recorded, 235,858 steps), GroveDB's and Merk's suites on the engine `lignin`, `lignin-tools`' `operator_docs` and `lignin-testkit`'s `runbook_rehearsal`: 9,933 tests, none failed.
