# Perf hillclimb: 100 references to documents, with proof

The row of the plan's table (dashpay/grovedb #1052, "Performance targets"): the median of 500 proofs of 100 references to documents (the `$ownerId` index of a random owner, references followed). Target 0.357 of RocksDB's value, accept 0.594. Every change here is a change of performance only: the root hash, the proof bytes, the costs and the answers stay as they were.

## How it is measured

On a shared macOS machine (Apple M4 Max, 16 cores, 64 GB, macOS), beside other builds and benchmarks: the load average is given with each run, and numbers are compared only within one call of `lignin-bench`, which measures both engines, and between calls made back to back in turn.

- **The state.** `lignin-bench run --scratch A --engine rocksdb --engine lignindb --keep --creates 0 --updates 0 --deletes 0` of the base commit (the reference workload: a million documents, 10,000 owners, seed 1), on a RAM disk (`hdiutil` `ram://`, APFS): on the SSD the load of LigninDB is bound by `F_FULLFSYNC` under the other syncs and did not end in two hours. The reads are of memory either way once settled. Root hash after the load `f635ed0c…5fe90` on both engines; a proof of 100 references 52,586 B and a point proof 2,227 B on both.
- **A sample.** `lignin-bench reads --scratch A --engine rocksdb --engine lignindb --creates 0 --updates 0 --deletes 0` over that kept state (the settled rows: 5,000 point gets, 5,000 point proofs, 500 proofs of 100 references, 2,000 warm-up reads), the binaries of the base and of the change called in turn, two rounds.
- **The profiles.** `samply record` of `lignin-bench reads --engine lignindb` with `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`, over the kept state and over a smaller one (200,000 documents, 2,000 owners), self and inclusive time by symbol over the second half of the samples (after the warm-up).

## Where the time goes at the base

A proof of 100 references follows each reference with a read of its own (`rewrite_reference_row_v1` with no transaction): a new snapshot, then GroveDB opens the primary tree's Merk at its path, which reads the element `0` in the document type's Merk and the root node of the primary Merk, and then reads the document by its key. Of these three node reads per reference, the first two are the same nodes for all 100 references. On LigninDB the root node's value, a document, is a value-log read (`pread`) of its own.

Profile of the base (200,000 documents, settled, the reference rows): the node reads of `LigninNodeStore::read` 70% of a reference; the descent of the doc lookup (`Walk::find`, a cell of the binary tree a level, each a dependent load of memory) 27%; the opens of the Merks on the path 40%, of which the root's load 21% and the element's 13%; value-log `pread`s 15%; malloc 13%.

## Iterations

| # | Hypothesis | Change | Before (LigninDB / RocksDB, settled) | After | Profiler evidence | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Two of the three node reads of a followed reference read the same nodes at the same version for every reference, each through a snapshot of its own | A thread remembers the last 64 node reads it made through a snapshot (sets of two), each under the database, the version, the subtree, the key and whether the value was read, and answers a read under the same names with the node it found (`merk::store::lignin::view`, `LAST_READ`; `lignindb::snapshot::Snapshot::database`). The state of a version of a database does not change. Each place the node holds was issued under the lease of the snapshot that read it, and is issued anew under the reader's (`Opened::reissue`: the cell at the place's address, read at the version, with the same departures and the node's key); where one is not good the node is read by its key. Values over 2 KiB are not kept | 1,521 / 1,677 µs (0.907), 1,523 / 1,591 µs (0.957), 1,401 / 1,558 µs (0.899); point get 0.98, 0.82, 0.79; point proof 0.71, 0.71, 0.71 (load 22 to 82) | 1,268 / 1,548 µs (0.819), 1,361 / 1,633 µs (0.833), 1,296 / 1,472 µs (0.880); point get 0.75, 0.74, 0.81; point proof 0.69, 0.70, 0.72 (load 22 to 123) | The opens of the Merks on the path: 40% of a reference before, 20% after (200,000 documents); pages asked a proof 1,468 before, 961 after, pages missed 5.2 both | yes |
| 2 | A handle hashes a node key with SipHash for each of its maps (where it saw cells, what it read, which keys hold trees or unlinked records) on every node it loads, and the maps grow from nothing in every handle | The handle's maps by node key hash a word at a time from a seed the process draws once (`merk::store::lignin::access::KeyHashing`), and the set of keys that hold unlinked records with it | 10 calls in turn with iteration 1: 1,187 / 1,339 µs min (0.886), 1,528 / 1,481 µs median (1.032); point get 0.818 / 0.794; point proof 0.760 / 0.733 (min / median ratio, load 20 to 28) | 1,061 / 1,273 µs min (0.833), 1,287 / 1,457 µs median (0.883); point get 0.726 / 0.744; point proof 0.667 / 0.666 | SipHash (`DefaultHasher::write` and the `hash_one` of the maps) 4.1% of a reference before, 1.2% after (200,000 documents) | yes |
| 3 | A lookup's cursor starts its way down with no room, and grows it four times on a way of 20 to 30 nodes | The cursor opens with room for a way of 32 nodes (`lignin_tree::cursor::Cursor::open`) | 16 calls in turn with iteration 2: 1,075 µs min, 1,184 first quartile, 1,329 median; RocksDB 1,259 min, 1,412 median (ratio of mins 0.854, of medians 0.941); point get 0.751 / 0.773; point proof 0.683 / 0.675 | 1,048 µs min, 1,139 first quartile, 1,244 median; RocksDB 1,253 min, 1,488 median (0.836, 0.836); point get 0.738 / 0.765; point proof 0.674 / 0.678 | `RawVec<Above>::grow_one` 2.3% of a reference before (1M documents) | yes |

Iterations 2 and 3 are small and mechanical; the full suites were run once on their stacked head, not on iteration 2 alone: the LigninDB crates (2,143, 863 and 617 tests), Merk's suite on LigninDB (1,180), GroveDB's suite on LigninDB (4,433) and the golden corpus on LigninDB (430 of 430 traces as recorded), all passed.

**Noise.** The host is shared with other builds and test suites (load 5 to 380 over the day). One binary's median of 500 proofs moved between 1,268 and 1,929 µs from one call to the next with the state unchanged (the same pages asked and missed every call), so from iteration 2 on each comparison is of many calls in turn, by the smallest and the middle of their medians: what the host adds is only ever added. RocksDB's code is the same in every binary compared, so its row shows how noisy each set of calls was.

## The Linux check

The macOS machine's ratios are not those of the reference hosts: at the base the macOS machine's settled ratio was 0.89 to 0.99, the DigitalOcean scoring run's 0.70. So from iteration 3 on each change is also measured on Linux: a boat.dev sandbox (`large`, 8 vCPU of an AMD EPYC, 16 GB, Ubuntu, kernel 6.8), with the state of the same `run` loaded there by the base binary (root hash and proof sizes as above; settled ratio of the load's own run 0.776, warm 0.903) and `reads` of the binaries compared in turn, 8 calls each, by the medians of the calls.

| Binaries | LigninDB, min / median of medians | RocksDB | Ratio of the medians | Point get | Point proof |
| --- | --- | --- | --- | --- | --- |
| base | 1,450 / 1,501 µs | 1,845 / 1,956 µs | 0.767 | 0.787 | 0.630 |
| iterations 1 to 3 | 1,425 / 1,486 µs | 1,845 / 1,914 µs | 0.776 | 0.680 | 0.625 |

On Linux the first three iterations leave the proof of 100 references where it was, and improve the point get. Iteration 1 saves the read of the root's value from the value log and the node's making, which on macOS cost far more than on Linux, while the cells it reads again to give its places under the reader's lease take about the pages it saves (1,458 pages asked a proof against 1,468).

## Iterations on Linux

From iteration 4 the changes are judged on the sandbox, 8 calls of each binary in turn.

| # | Hypothesis | Change | Before (LigninDB / RocksDB, min / median of the calls' medians) | After | Profiler evidence (`perf`, Linux) | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 4 | The release build has no LTO, so the accessors of a cell that `lignin-tree` calls in `lignin-format` and `lignindb` calls in `lignin-tree` are not inlined across the crates, and each returns its view of a cell (an `Option<TreeCell>` of about 150 bytes) by a call to `memcpy` | `#[inline]` on the accessors of a cell and of a page that every read of a node goes through: `TreePage::cell`, `cell_at`, `from_validated`, `with_header`, the header's `read`, `slot_offset`, `u16_at`; `TreeCell::at_start`, the layout's `parse`, `key`, `feature`, `value`, `hash`, `value_hash`, `kv_hash`, `link`; `NodePage::node`, `resolve`, `view`, and `NodeRef`'s accessors; `PinnedPage::view`, `into_node`, `PinnedNode::new`, `node`, `handle` | 1,338 / 1,380 µs; RocksDB 1,798 / 1,830 µs (per-call ratio 0.749); point get 0.659; point proof 0.634 | 1,231 / 1,279 µs; RocksDB 1,783 / 1,809 µs (0.702); point get 0.609; point proof 0.622. On the macOS machine, 6 calls: 1,071 / 1,111 µs before, 1,029 / 1,073 µs after (ratio 0.843 to 0.816) | `memcpy` called from `NodePage::node`, `PinnedNode::node`, `Walk::find` and `PinnedNode::new` 9.6% of the run before; the three `memcpy` addresses 6.8% after, the rest from moves of `StoredNode` | yes |
| 5 | A snapshot's read of a node pins the page of each child again to read the child's key, though the child is most often in the node's own page, which the read holds pinned | `child_keys` reads a child in the node's page from that page | 1,288 / 1,362 µs; RocksDB 1,852 / 1,900 µs (0.711) | 1,306 / 1,352 µs; RocksDB 1,822 / 1,886 µs (0.717): pages asked a proof 1,458 before, 1,138 after, point proof 0.632 to 0.600, the proof of 100 references the same | `BufferPool::get` and `unpin` 5.5% before | no: the target row did not move |
| 6 | Every read through a snapshot opens its subtree from the snapshot's map of kept entries, under SipHash, and clones the entry it found (two `Arc`s) to resume from it | The map hashes its prefixes with `KeyHashing`, and the read resumes from the entry under the lock instead of from a clone | 1,214 / 1,241 µs; RocksDB 1,751 / 1,770 µs (0.702) | 1,206 / 1,236 µs; RocksDB 1,747 / 1,765 µs (0.698) | `LigninSnapshot::open` 3.0% self and `Operation::resume` 0.6% before | no: within noise |
| 7 | The `StoredNode` of a read (about 500 bytes) is moved by `memcpy` through each function of the read that returns it by value | `#[inline]` on the functions it passes through in the store (`node_of`, `reissued`, `stored_node`, `with_child_keys`, `load`, `read`, `charged`, `node_inner`, `node_without_value`) | 1,274 / 1,361 µs; RocksDB 1,800 / 1,910 µs (0.714) | 1,307 / 1,364 µs; RocksDB 1,817 / 1,885 µs (0.721) | `memcpy` called from `LigninNodeStore::read`, `node_of`, `get_node_for_read`, `fetch_node_without_value` and `LigninSnapshot::node` 5.6% before | no |

Iteration 4 passed the full suites: the LigninDB crates (2,143, 863 and 617 tests), Merk's suite on LigninDB (1,180), GroveDB's suite on LigninDB (4,433) and the golden corpus on LigninDB (430 of 430 traces as recorded). Iterations 5 to 7 are three in a row with no gain on the target row, which is where the hillclimb stops.

## Where it stands

The base and the head (iterations 1 to 4) on the sandbox, 8 calls each in turn, the settled proof of 100 references:

| | LigninDB, min / median | RocksDB, min / median | Ratio (median of the calls' ratios) | Point get | Point proof |
| --- | --- | --- | --- | --- | --- |
| base, `42ef7f68` | 1,364 / 1,406 µs | 1,774 / 1,829 µs | 0.764 | 0.767 | 0.646 |
| head | 1,239 / 1,278 µs | 1,759 / 1,785 µs | 0.708 | 0.645 | 0.630 |

The target is 0.357 and the accept 0.594: neither is met. Proof bytes (52,586 B and 2,227 B), pages missed (5.2 a proof) and the root hash are the base's.

**Why the hillclimb is stuck.** On Linux at the head, LigninDB's own share of a proof of 100 references (`perf`, the reference rows) is:

- the descent of the read of each document by its key, a cell of the binary tree a level, about 20 levels, each a dependent load of memory (`Walk::find` with the cell parse inlined, `TreePage::cell_at`): about 15%;
- the pages a proof misses in the pool of 256 MiB, 5.2 a proof, each a chain of blocks read, decompressed, applied and checked (`PageLoader::load`): 12.8%. The reads of the blocks and the copies of their payloads are about half; the checks of the page (`TreePage::decode`, `has_pending_value`) are what the format requires of a page read;
- the read of each document's value from the value log, one `pread` each: about 7%;
- moves of `StoredNode` and `TreeNode` between the functions of a read, and allocation: about 7% and 8%, the allocation mostly above the seam (GroveDB's paths and elements).

Of the changes that cost no behavior, iterations 5 to 7 took the three largest that are left and none moved the row. The descent and the misses are what the layout and the pool's size make them.

**What could still be taken, with a decision first.**

1. The values of closed value-log files read through a read-only memory map instead of `pread`: the values in the cells, the costs and the answers are the same, but a read that fails on the device would end the process with `SIGBUS` instead of returning an error. About 7% of the row on Linux, more on macOS.
2. The read advice of a chain's first block left out (`SegmentStore::will_read`): the first block is read right after the advice, so the advice for it overlaps nothing. `lignin-store`'s test `load/tests/chains.rs` holds that every block of a chain is advised, so its expectation would change. About 1% on Linux, 3% on macOS.
