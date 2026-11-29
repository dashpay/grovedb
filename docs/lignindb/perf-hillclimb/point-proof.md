# Hillclimb: point query with proof

The target is the plan's row "Point query with proof" (issue #1052): LigninDB's median over RocksDB's, target 0.136, accept 0.272. Each iteration makes one change of the engine's code that changes no result, proof, hash, cost or byte on disk, and keeps it only where it measures better.

## How each row is measured

All on strixbox (AMD Ryzen AI Max+ 395, shared with other work; its CPU weight is low, so wall times move with the box's load), over one reference state that `lignin-bench run --keep --creates 0 --updates 0 --deletes 0` made at the base commit `42ef7f684` on `/dev/shm` (both engines, 1M documents, the default pool).

- **Instructions a proof** (the column the decisions rest on): `lignin-bench reads --engine rocksdb --engine lignindb --creates 0 --updates 0 --deletes 0 --perf` over the kept state, user-space instructions a timed point proof as the report gives them, settled phase. The binaries under comparison run in turn, four rounds each; the rounds of one binary agree within 0.6%. RocksDB's column is the control: no change here touches RocksDB's path.
- **Wall time a proof**: the same calls' medians of 5,000. On this box they move by up to 30% between rounds of one binary, so they are reported beside the instructions and decide nothing alone.
- **Profile**: callgrind with collection inside `GroveDb::prove_query`, over two `reads` calls of LigninDB alone with 1,000 and 5,000 timed point proofs (2,000 warm-up reads each, as the benchmark makes them); the difference divided by 4,000 is the cost of one point proof in a warm pool, by function.

Ratios are LigninDB over RocksDB of the same call. Proof sizes were 2,227 B a point proof and 52,586 B a proof of 100 references on both engines in every call.

## Baseline (`42ef7f684`)

| | LigninDB | RocksDB | Ratio |
| --- | --- | --- | --- |
| Instructions a point proof | 605.3 k | 961.5 k | 0.630 |
| Wall, settled, median of 5,000 | 75.4 µs | 118 µs | 0.595 (0.56 to 0.67 over four rounds) |
| Wall, whole `run`, warm / settled | 78.5 / 75.0 µs | 83.3 / 135 µs | 0.942 / 0.556 |

Callgrind, a point proof on LigninDB, 637 k instructions: 33 node reads through `LigninNodeStore::read` (368 k with what they call), of which the snapshot's read of the node and its children's keys is 246 k and the handle's own bookkeeping by node key the rest; GroveDB and Merk above the seam about 240 k. SipHash alone, in the handle's maps, was 93 k.

## Iterations

| # | Hypothesis | Change | Instructions a proof, LigninDB (ratio) | Wall, settled median (ratio) | Profile evidence | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | The maps a node store handle keeps by node key are hashed with SipHash, about a seventh of a proof; they are only looked up, never iterated, so their order is no answer of any call | `LigninNodeStore`'s `hints`, `reads`, `trees` and the unlinked keys hash with `foldhash::fast::RandomState` | 605.3 k → 554.8 k, −8.3% (0.630 → 0.577) | 75.4 → 70.8 µs (0.595 → 0.565) | callgrind 637 k → 581 k; `DefaultHasher::write` 56.7 k → 17.1 k, the handle's `hash_one` and `reserve_rehash` hashing gone | yes |
| 2 | Every `PinnedNode::node` parses its cell again (218 calls a proof, 62 k), while the pinned page's bytes cannot change | `PinnedNode` keeps the node's handle and the cell's start and layout from the parse it was pinned with (`TreePage::shaped_cell`, `TreePage::cell_of_shape`); `node()` rebuilds the view from them | 554.8 k → 521.0 k, −6.1% (0.577 → 0.542) | 70.8 → 55.1 µs (0.565 → 0.579) | callgrind 581 k → 550 k; `TreeCell::at_start` 41.5 k → 16.4 k, `PinnedNode::node` 61.9 k → 8.6 k inclusive | yes |
| 3 | A read hands its node on by value through about eight calls, a struct of about 500 bytes, so a proof spends 79 k in `memcpy` | `StoredNode` is a box of what it held (`StoredParts`) | 520.5 k → 504.4 k, −3.1% (0.542 → 0.525) | 50.3 → 47.0 µs (0.638 → 0.581, load 7 to 13) | callgrind 550 k → 517 k; `memcpy` 79.0 k → 49.2 k | yes |
| 4 | Every node read looks its subtree up in the snapshot's map of opened subtrees, hashed with SipHash (10 k a proof) | that map hashes with the handle maps' hasher | 504.6 k → 497.8 k, −1.3% (0.525 → 0.518) | 49.5 → 51.4 µs (0.594 → 0.582) | callgrind 517 k → 508 k; `LigninSnapshot::open` 21.6 k → 14.6 k | yes |
| 5 | A Merk keeps the key of each node a walk fetched without its value in a set hashed with SipHash (25 k a proof); the set is only looked up, and it is empty on a store that returns whole nodes, as RocksDB's does | `PaidNodes` hashes with `foldhash::fast::RandomState` (`foldhash` becomes a dependency of Merk's feature `minimal`) | 497.7 k → 485.2 k, −2.5% (0.518 → 0.505) | 46.3 → 45.5 µs (0.576 → 0.576) | callgrind 508 k → 499 k; RocksDB's instructions unchanged (961 k) | yes |
| 6 | The keys of a node's children are read into new buffers (45 allocations a proof), while Merk keeps a thread's spare key buffers | a snapshot's node read hands `ChildKeys` two spare buffers of 32 bytes and gives back the ones not taken | 499.0 k → 508.3 k in callgrind, +1.9% | not measured | `_int_malloc` 19.0 k → 25.7 k: the spare lists seldom hold a buffer at that point, so each read made two new ones | no, reverted |
| 7 | A handle's map of where cells were seen grows from empty in every handle, 33 growths a proof (16.1 k with rehashing) | a handle's `hints` and `reads` maps start with room for 16 keys | 499.0 k → 501.8 k in callgrind, +0.6% | not measured | a proof opens 11 handles, most of which keep a few keys; two tables of 32 buckets for each cost more than the growths of the one large handle | no, reverted |
| 8 | A node load hashes its key twice in the map of first reads (`contains_key`, then `insert`) and once in the empty set of unlinked keys, to remove it | the first read is kept by one `entry` call, which copies the key each time (a copy on the heap for a key longer than 38 bytes, where the key was there already); a key is removed from the set of unlinked keys only where the set holds any | 484.4 k → 479.3 k, −1.1% (0.505 → 0.498) | 46.2 → 45.2 µs (0.575 → 0.554, load 4 to 7) | callgrind 499 k → 489 k | yes |

## Phase two: shared proof code, then the read path

The store side alone cannot reach the accept, and neither can the work above it: per point proof, LigninDB's store side was about 266 k instructions and RocksDB's about 740 k, and the proof code both engines run about 222 k. The ratio is (266 + S) / (740 + S) for what is left, S, of the shared code, 0.36 with none of it left. So phase two cuts the shared code first and then restructures LigninDB's read path.

Every iteration of phase two is checked by `proofcheck.sh` (in the scratch directory of this work): `lignin-golden replay` on RocksDB and on LigninDB against the corpus, which `42ef7f684` replays 430 of 430 on both, and a full `lignin-golden dump` of every trace from the candidate, compared line by line with the dump of `42ef7f684`: every step's results, root hash, `OperationCost`, proof bytes, proving cost and verification. A row's base is the head before it; the reference state was loaded again by the binary of `c913cfd4c`.

| # | Hypothesis | Change | Instructions a point proof, LigninDB / RocksDB (ratio) | Point get, 100 references | Proof check | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| S1 | `build_prefix` (11 calls a proof, 20 k on either engine) spends more on building the message, in a vector that grows by reallocation, than on hashing it | the segments and their lengths are fed to an incremental Blake3 hasher: the same bytes hashed, the same cost charged | 480.3 k → 476.2 k, −0.85% / 964.1 k → 957.0 k, −0.74% (0.498 → 0.498) | −1.8% / −1.7% LigninDB | replay 430/430 on both; dumps equal | yes |
| S2 | Every operation adds `OperationCost`s across a crate boundary, where the additions are not inlined, and the addition of `StorageRemovedBytes` is a large function though a read adds no removal | `#[inline]` on the additions of `OperationCost` and `StorageCost`; adding `NoStorageRemoval` returns at once, which every arm of the addition did with it | 476.0 k → 470.1 k, −1.24% / 957.5 k → 950.8 k, −0.70% (0.497 → 0.494) | −0.8% / −1.2% LigninDB | replay 430/430 on both; dumps equal | yes |
| R1 | A proof's handles cannot write (deferred with no batch), yet each load kept what only a write reads: the first read of the node, the key of a tree element, the key of an unlinked record | a handle that cannot write keeps none of these; every write through it is refused with the same error and cost whatever they held (`prepare` and `put_node` fail on nothing they choose) | 469.0 k → 447.4 k, −4.6% / 948.2 k → 949.1 k (0.495 → 0.472) | −2.9% / −2.9% LigninDB | replay 430/430 on both; dumps equal | yes |
| R2 | The box of each node a read hands on is allocated and freed once a read | a one-box spare of the thread takes the box back once the reader has taken the node apart | 447.7 k → 447.9 k, +0.0% | +0.5% / +0.4% LigninDB | not run | no, reverted: the allocator's thread cache already hands the same block back |
| R3 | A read of a snapshot reads each child's key from the child's cell, and asks the pool for the child's page though it is mostly the page of the node it has pinned | `NodeReader::node_near`: a child in the page of the node it was read from is read through that node's pin, the same page version, and the pool is not asked for it again | 448.2 k → 438.7 k, −2.1% / 950.6 k → 949.0 k (0.472 → 0.462) | −1.3% / −1.7% LigninDB | replay 430/430 on both; dumps equal | yes (R5 replaces `node_near` with `key_near`, which reads the same way); the pool's asks a point proof fall from 74.7 to 39.5 (`cache_hits` counts fewer asks), the pages read stay at 0.062 |
| R4 | A cell's layout, which every read view of a cell and every pinned node carries and moves, holds its offsets as `usize`: about 120 bytes, copied by `memcpy` (48 k a proof, the largest single cost) | the offsets but the end are `u16`, which a compile-time assertion shows they fit (every field before a cell's value has a one-byte length, so the value starts at most 2,706 bytes in) | 439.1 k → 426.7 k, −2.8% / 949.1 k → 947.5 k (0.462 → 0.450) | −2.4% / −2.5% LigninDB | replay 430/430 on both; dumps equal | yes |
| R5 | The read of a child's key parses the child's whole cell and pins a node for it, though only the key and the handle are kept | `NodeReader::key_near` reads the key alone (`TreePage::cell_key`) and makes the handle from the page: what the whole parse gives of them, since every cell of a frame was decoded at its load or written by `TreePageMut` | 427.2 k → 414.2 k, −3.0% / 949.2 k → 948.6 k (0.450 → 0.437) | −1.7% / −2.1% LigninDB | replay 430/430 on both; dumps equal | yes |
| R6 | A page's load asks after its base image and after each run whether any cell holds a pending value, which parsed every cell of the page each time (4.45 times a load, 35% of a load) | the load asks `TreePage::has_pending_value_in_cells`, which reads each cell's flags and the file of its value's location alone: the same answer of a page that was decoded or changed only through `TreePageMut`, which a test holds over random pages with and without pending values | 413.2 k → 410.2 k, −0.73% / 949.9 k → 948.7 k (0.437 → 0.432) | −4.8% / −3.3% LigninDB | replay 430/430 on both; dumps equal | yes |
| R7 | Where a load saw a node's cell is kept with a lookup and then, for a key the handle has not seen, an insert: two hashes of the key | one insert; the key is copied each time, which for a key longer than 38 bytes is a copy on the heap where the key was there already | 410.6 k → 407.8 k, −0.68% / 947.3 k → 948.4 k (0.433 → 0.430) | −0.1% / −0.2% LigninDB | replay 430/430 on both; dumps equal | yes |
| R8 | A proof makes the path of each layer below a key by cloning the path, with no room left, and pushing the key, which grows the vector again (17 places) | `path_with` makes the vector with room for the key: the same path | 407.8 k → 402.4 k, −1.3% / 947.3 k → 943.8 k, −0.4% (0.430 → 0.426) | ±0 / ±0 | replay 430/430 on both; dumps equal | yes |
| N1 | Each node read of a snapshot clones the kept entry of its subtree out of the snapshot's map, two reference counts up and down | the entry is resumed under the map's lock | 403.6 k → 402.7 k, −0.2% | ±0 / ±0 | not run | no, reverted: under 0.5% |
| N2 | The map of where a handle saw cells grows several times on a long walk | the map takes room for 8 keys at its first insert | 403.2 k → 404.9 k, +0.4% | +1.0% / +1.1% LigninDB | not run | no, reverted: handles that keep a few keys pay for the room |
| N3 | At every node of a walk the query's keys are split into a new set on each side, one allocation for each node | the keys are held in order as a slice, owned where they are gathered and a part of it below | 403.3 k → 401.0 k and 402.6 k → 400.7 k, −0.57% and −0.48% / 941.6 k → 925.5 k, −1.7% (0.428 → 0.433) | ±0 / ±0 | not run | no, reverted: under 0.5% in one of two runs, and RocksDB gains more, so the ratio grows; the change speeds RocksDB's proofs by 1.7% and is kept aside (`n3-proof-items.diff`) |

## Result of phase two

The binary of `1afd922d9` against that of `42ef7f684`, which phase one started from. `lignin-bench reads` over the kept state, the two binaries in turn, five rounds each, the same call measuring both engines, medians of the rounds (load 12 to 15):

| | Base | Final | Change |
| --- | --- | --- | --- |
| Instructions a point proof, LigninDB / RocksDB | 605.9 k / 961.4 k | 402.6 k / 938.3 k | LigninDB −33.6%, RocksDB −2.4%, ratio 0.630 → 0.429 |
| Point proof, settled median, LigninDB / RocksDB | 59.2 / 91.6 µs | 51.5 / 97.6 µs | ratio 0.646 → 0.528 |
| Point get, instructions LigninDB / RocksDB | 82.4 k / 108.9 k | 62.3 k / 108.2 k | LigninDB −24.5% |
| 100 references with proof, instructions LigninDB / RocksDB | 11.34 M / 16.93 M | 8.30 M / 16.58 M | LigninDB −26.8% |

Two whole `run`s of each binary over a fresh load, point proof, LigninDB over RocksDB of the same run. Instructions a sample: warm 0.808 and 0.825 → 0.566 and 0.567, settled 0.627 and 0.625 → 0.422 and 0.424. Wall medians: warm 0.942 and 1.034 → 0.512 and 0.564, settled 0.556 and 0.840 → 0.450 and 0.368; the wall rows of one run move with the load of the box and are not comparable between runs. Every count row is equal. The proof bytes are equal in every call, and no row's instructions a sample grew by more than 10% but the flushed reopen of LigninDB (+12.0% to +86.2%) and the checkpoint at size of RocksDB.

The flushed reopen is the mean of 15 reopens, and the first of them reads whatever log the close of the loading session left: log that the table checkpoint covers, in a file the close does not turn to the next because it holds no commit, which the recovery reads to its end and replays nothing of. How much there is depends on where the background checkpoints of the load and the flush fell. In two runs of `42ef7f684` that print what each open recovered, the close left 17 bytes. In two such runs of `1afd922d9` it left 721 KB and 115 KB, and in two more with a pause of 30 s after the warm reads 17 bytes and 16.8 MB. The first flushed reopen of the whole runs above took 10.5 and 7.5 ms at `42ef7f684` and 43.5 and 18.6 ms at `1afd922d9`, beside medians of 7.4, 6.7, 4.6 and 5.4 ms. The other 14 flushed reopens and the 90 cold ones take fewer instructions than at `42ef7f684` (cold 55.3 M and 57.0 M → 53.8 M and 54.8 M). None of the changes touches write-back, the log or checkpoints. The checkpoint at size of RocksDB takes 0.77 M or 0.89 M instructions in runs of either binary.

The target (0.136) and the accept (0.272) are not met. Phase two stopped after three iterations in a row (N1 to N3) that each gained under 0.5%.

## Result at `c913cfd4c`

`lignin-bench reads` over the kept state, the base binary and the final one in turn, five rounds each, the same call measuring both engines (load 12 to 22, a test run beside it):

| | Base | Final | Change |
| --- | --- | --- | --- |
| Instructions a point proof, LigninDB / RocksDB | 605.6 k / 960.5 k | 479.7 k / 961.1 k | LigninDB −20.8%, ratio 0.630 → 0.499 |
| Point proof, settled median, LigninDB / RocksDB | 56.3 / 88.7 µs | 48.1 / 86.0 µs | ratio 0.651 → 0.564 |
| Point get, instructions / ratio of medians | 82.1 k / 0.823 | 72.9 k / 0.707 | −11% |
| 100 references with proof, instructions / ratio of medians | 11.31 M / 0.811 | 9.72 M / 0.717 | −14% |

A whole `run` of each binary over a fresh load (the base at load 30 to 60, the final at 10 to 20, so their wall rows are not comparable with each other), point proof, LigninDB over RocksDB of the same run: warm 0.942 → 0.714 (78.5 / 83.3 µs → 50.5 / 70.7 µs), settled 0.556 → 0.536 (75.0 / 135 µs → 47.5 / 88.7 µs); instructions a sample warm 0.808 → 0.651, settled 0.627 → 0.495. No row's instructions a sample grew by more than 1.3% (the reopen); the counts of the load that do not depend on timing (logical bytes, records, seeks, hashes, loaded bytes, keyed lookups) are equal, and proof sizes are equal in every call.

The target (0.136) and the accept (0.272) are not met. A point proof on LigninDB is now about 489 k instructions in callgrind, of which about 255 k are GroveDB's and Merk's own work, the same on both engines: with no work below the seam at all the ratio of instructions would be about 0.26. The accept takes both the store's path below about 100 k and a cut of at least 120 k in the proof code the engines share.

## What the hasher changes trade

Iterations 1, 4 and 5 replace SipHash (keyed from the system's randomness) with foldhash's fast hasher, which seeds itself once a process from addresses and the time and which its authors describe as only minimally resistant to keys chosen to collide. The maps are those of one handle, one snapshot or one Merk: they hold the keys of the nodes one operation reads, and the operation's costs bound how many those are. Where the owners hold that node keys chosen by users need a keyed hash in these maps, iterations 1, 4 and 5 are reverted together (about 70 k instructions of a point proof, 12%) and the rest stand.
