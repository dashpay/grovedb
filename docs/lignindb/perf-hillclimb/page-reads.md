# Hillclimb: page reads per transition, state far larger than the cache

The row of the plan (dashpay/grovedb#1052): page reads per transition with
the state far larger than the cache, target 2 pages, accept 3. The update
phase is the miss. A page read is a page version read from its segments
for a load into the buffer pool (`PoolStats::loads`, counted at
`BufferPool::install_loaded`).

## How it is measured

Every number here is from the development machine (AMD Ryzen AI Max+ 395, 28 threads, a
shared machine, its load named with each run), with the kept state of
`docs/lignindb/scoring-run.md` section 11, host B, built once by the base
binary on `/dev/shm`:

```sh
W="--churn 100000 --creates 200000 --updates 200000 --deletes 200000"
lignin-bench run --scratch REF --engine rocksdb --engine lignindb --keep --creates 0 --updates 0 --deletes 0 --set pace=block
lignin-bench writes --scratch REF --engine rocksdb --engine lignindb $W --set pace=block --set cache_mb=162
```

Both engines run in one call, and the rows to watch are read as
LigninDB over RocksDB. RocksDB counts no page reads, so that row is read by
its value. The page reads count the pool's loads, which no memory limit
of the process changes, so these runs take no `MemoryMax` beyond a guard.
Paced at 162 MiB the count repeats to about 0.01 page between two calls
(below), so a change of 0.02 is read as a change.

The split of the loads by caller comes from a build with counters that is
not committed: a thread-local tag set around the value cleaner's
`ValueOwners::find` and `rewrite`, around write-back's regrouping, and a
count at `install_loaded` by thread and tag; and, in a second build, a
census of the pool's frames every 8,192 loads and the distance, in loads,
from a page's eviction to its next load.

## The base: 42ef7f684

| | create | update | delete |
| --- | --- | --- | --- |
| pages a transition, call 1 (load 54 → 65) | 2.869 | 3.104 | 2.822 |
| pages a transition, call 2 (load 14 → 30) | 2.878 | 3.083 | 2.813 |
| values the value cleaner moved a transition, call 1 | 4.75 | 7.21 | 4.39 |

The scoring run's figures were 2.87 / 3.09 / 2.82. Where the loads come
from, over the whole call (the counting build, 700,000 transitions and the
warm-up reads):

| | loads |
| --- | --- |
| the transactions (the thread that commits) | 1,573,813 |
| the value cleaner, in `find` | 487,671 |
| the value cleaner, in `rewrite` | 125 |
| write-back and its regrouping | 0 |

The cleaner's `find` was called 8.91 million times, 5.16 million of them
for values that were dead. Those dead lookups loaded 416,257 pages, 85% of
the cleaner's loads: the page a dead value's back pointer names is mostly
not in the pool, and the look loads it only to find no cell holding the
pointer. About 0.6 of the 0.7 page a transition above the transactions'
own 2.2 is that.

## Iterations

| # | Hypothesis | Change | Pages a transition, create / update / delete (before → after) | Profiler evidence | Kept |
| --- | --- | --- | --- | --- | --- |
| 1 | Most of the cleaner's loads are lookups of dead values (above). A commit, and every page step, hands the value log the exact pointers its cells stopped holding (`ValueChange::released`), after the pages that no longer hold them are installed or freed. A pointer that was released and never acquired again is held by no cell of the current version, so `find` is bound to answer `None` for it. | The value log's counts keep, for each file, the offsets released in this session and not acquired again, as a list of `u32` (emptied when the file's count reaches zero; at most 2^20 offsets in a store, 4 MiB, past which a release is not listed). `copy_live` takes a copy of the file's list with the place it begins at, sorts it once the lock on the counts is given back, and counts a walked value whose offset is in it as unowned without asking the owners. On every path that does not fail no value is copied, moved or left that was not before: the answer is the one `find` gives. A dead value's owner page is no longer read, so an error reading that page is no longer reported by the cleaner. | 2.869 / 3.104 / 2.822, 2.878 / 3.083 / 2.813 and 2.872 / 3.084 / 2.812 (three calls) → 2.314 / 2.348 / 2.368 and 2.314 / 2.349 / 2.361 (a first version that kept a hash set), 2.308 / 2.345 / 2.358 (the list) | `find` calls 8.91 M → 3.93 M, of which dead 5.16 M → 0.22 M; the cleaner's loads 487,671 → 125,836 (dead lookups 416,257 → 49,179); the transactions' loads 1,573,813 → 1,563,094; block reads 19.9 / 21.4 / 20.8 → 17.1 / 17.5 / 18.3 a transition; write-back's chain reads 0.129 / 0.235 / 0.194 → 0.088 / 0.146 / 0.138 a transition | yes |

### Iteration 1 against the other rows

Two calls of each binary, both engines in each call. The pair at the
bottom ran at once with `--perf`, so its time rows are of one sitting.

| | base | iteration 1 |
| --- | --- | --- |
| root hash at the end, both engines, every call | `54baa6fff298…` | `54baa6fff298…` |
| bytes logged a transition, LigninDB / RocksDB | 0.173 / 0.155 / 0.110 | 0.173 / 0.155 / 0.110 |
| physical bytes written, ratio | 0.650–0.655 / 0.729–0.732 / 0.666–0.673 | 0.649–0.656 / 0.720–0.733 / 0.670 |
| size at each phase's end, ratio | 0.946–0.950 / 0.965–0.972 / 0.867–0.868 | 0.942–0.949 / 0.967–0.968 / 0.863–0.869 |
| values the value cleaner moved a transition | 4.69–4.77 / 7.14–7.21 / 4.32–4.39 | 4.64–4.83 / 7.17–7.24 / 4.26–4.42 |
| instructions a transition, LigninDB (`--perf`) | 4.704 / 4.544 / 4.919 M and 4.704 / 4.549 / 4.921 M | 4.706 / 4.545 / 4.921 M (hash set), 4.714 / 4.554 / 4.928 M (the list) |
| instructions of a block's commit, LigninDB (`--perf`) | 6.443 / 5.917 / 5.350 M and 6.439 / 5.907 / 5.348 M | 6.449 / 5.923 / 5.361 M (hash set), 6.436 / 5.907 / 5.342 M (the list) |
| wall time a transition, LigninDB (`--perf` pair) | 593 / 760 / 605 µs | 592 / 737 / 598 µs |
| wall time ratio (`--perf` pair) | 1.92 / 2.78 / 2.27 | 1.91 / 2.72 / 2.25 |
| commit of a block, LigninDB (`--perf` pair) | 0.931 / 1.158 / 0.706 ms | 0.959 / 1.153 / 0.694 ms |

Wall times on this machine move with its load (the first calls ran at a
load of 54 to 73 and of 13 to 26), and they are read only as a pair run
at once; the instruction counts are the measure of the CPU the change
costs: the transition's are 0.1 to 0.2% above the base's with the list
(two base calls differ by up to 0.13%), and the commit's are equal.

The value cleaner held off (`--set cleaner_value_target=100`, iteration
1's binary, one call): 2.183 / 2.211 / 2.234 pages a transition, the
cache's own row. Iteration 1 is 0.13 above it in each phase.

A review of the first version (Opus) found no path on which the
skip answers otherwise than `find` and none that loses a value; its
points that were taken: the set's memory had no bound (now the list and
its 4 MiB bound), the copy was made under the lock a commit takes (now a
copy of `u32`s, sorted after the lock), the module's description of a
pass, and tests of a release made while a pass runs, of two files, and of
the list emptied with its file.

Tests after iteration 1 (both versions): `.github/scripts/lignin-ci.sh test` (every
LigninDB crate, Merk's node store on LigninDB and GroveDB's LigninDB
engine) passed; `cargo clippy -p lignin-store -p lignin-tree -p lignindb
--all-targets --all-features -- -D warnings` is clean; the golden corpus,
`lignin-ci.sh corpus --engine lignindb`: 430 traces replayed on LigninDB,
430 as recorded (235,858 steps).

## Where the rest of the pages come from

After iteration 1, over a whole call of the counting build:

| | loads |
| --- | --- |
| the transactions | 1,563,094 |
| the value cleaner, `find` of live values | 76,657 |
| the value cleaner, `find` of dead values not listed (they died before the session) | 49,179 |
| the value cleaner, `rewrite` | 0 |

A census of the pool's 5,130 frames (32 KiB pages in 162 MiB), every
8,192 loads, mean of 27 readings: 3,453 current page versions that a
segment holds, 668 page versions write-back owes (current ones, which
readers read), 769 superseded page versions that a segment holds, 163
free, 52 private copies, 25 held for readers. The superseded ones are,
nearly one for one, the version below a page that waits: write-back
applies the run it writes to that version to check it (`run_for`), and
reads the page's chain from its segments when the version is not in the
pool. Taking them out first would trade a counted page load for an
uncounted chain read of the same blocks, and was not tried.

The distance from a page's eviction to its next load, in loads: 25% of
the reloads come within 4,096 loads, the most between 8,192 and 16,384;
the clock goes round the pool in about 2,500 loads. A page that is loaded
again had, as a rule, not been asked for over more than a turn of the
clock, which a pool of this many frames does not keep under any order of
eviction.

The value cleaner held off, iteration 1 gives 2.183 / 2.211 / 2.234: the
cache's own row is above the target of 2 in every phase, so no change to
the value cleaner reaches the target. Iteration 1 is 0.13 above that row,
less than the cleaner's own 0.18 loads a transition, which I read as some
of the owners it loads being pages the transactions read next.

| # | Hypothesis | Change | Pages a transition | Profiler evidence | Kept |
| --- | --- | --- | --- | --- | --- |
| 2 | A pass loads an owner page again after the clock took it, for another value of the same page further on in the file; looking the values up in the order of their pages, and appending the copies in the order of the file, would spare those loads. | none built | | Over a call, 524 passes walked 3,953,512 values and loaded 126,481 pages, none of them twice in one pass | no |
| 3 | The pages the cleaner loads only to find a value dead displace pages the transactions need; installing them without the clock's mark would let the clock take them first. | none built | | The cleaner held off, the pages a transition are 0.13 below iteration 1's, against the cleaner's own 0.18 loads: its loads give the transactions about 0.05 a transition, and the dead lookups that are left are 0.07 a transition | no |
| 4 | The 769 superseded frames (15% of the pool) could leave before the current ones. | none built | | Each is read again once, by write-back's check of a run, which otherwise reads the chain's blocks from the segments: the same I/O, not counted as a page read | no |

## Where this stops

Best result: iteration 1, 2.308 / 2.345 / 2.358 pages a transition
(create / update / delete), the accept of 3 met in every phase, the target
of 2 not. The cache's own row, with no value cleaner at all, is 2.18 to
2.23 at this pool, and the census and the reuse distances say that row is
the pool's size against the pages a transition touches. What would lower
it is outside a change that only makes the engine faster: fewer pages
waiting for write-back (`max_deferred`, which writes more bytes: PERF-06
measured 58 against 30 KB a transition at 0 waiting), a page check that
needs no older version in the pool, or pages that hold more cells.
