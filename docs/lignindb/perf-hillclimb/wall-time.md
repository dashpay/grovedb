# Hillclimb: wall time per transition (PERF-03)

The target row of issue #1052: wall time per transition of the write path (create, update, delete), at steady state, paced, as LigninDB's time over RocksDB's in the same call. Target 0.168, accept 0.268. The row is the harness's `wall_per_transition`: `Instant` around each operation's apply in the block's transaction. The commit of the block is a row of its own (`block_commit`, accept 0.5) and is not in it.

Only changes that leave every result as it was are made: the same pages and bytes on disk, the same answers, root hashes, proofs and `OperationCost`.

## How each iteration is measured

- Host: one Boat `large` sandbox (8 vCPU AMD EPYC, 16 GB, Ubuntu, kernel 6.8), nothing else running on it. Rust 1.99.1, `cargo build --release --locked -p lignin-testkit --bin lignin-bench`.
- State: the reference state of `benchmarks.md` (1M documents, 10,000 owners, seed 1), loaded paced (`run --keep --creates 0 --updates 0 --deletes 0 --set pace=block`) once on a shared development machine and copied to the sandbox's `/dev/shm`.
- Call: `lignin-bench writes --engine rocksdb --engine lignindb --churn 40000 --creates 40000 --updates 40000 --deletes 40000 --set pace=block --perf`, with `LIGNIN_BENCH_PERF_EVENTS=cycles:u,cycles:k,task-clock`, the 256 MiB default pool. Both engines in one call; the candidate and the base binary run one after the other on the same state.
- Read: per phase, the wall time a transition of each engine, the user instructions a transition of the measuring thread (`instr`), and its cycles a transition (user and kernel, `cyc`), with LigninDB over RocksDB beside each.
- Why cycles beside wall time: on the sandbox LigninDB's measuring thread gets about 1.6 G cycles a second of task-clock against RocksDB's 2.9 G (same IPC, 1.6 to 1.8), so its wall ratio there is about 3.9 where its cycle ratio is about 2.0, the ratio of the development machine and of the scoring host C (2.07). A change is kept when it lowers LigninDB's cycles and instructions a transition beyond the spread of two runs of one binary, and its wall time does not rise.
- Spread of two runs of the base binary (`base1`, `base2`): instructions a transition within 0.002%, wall time within 1.5%.

## Baseline at 42ef7f684

Sandbox, `base2`, create / update / delete:

| | RocksDB | LigninDB | LigninDB / RocksDB |
| --- | --- | --- | --- |
| wall a transition | 482 / 468 / 494 µs | 1,908 / 1,835 / 1,931 µs | 3.96 / 3.92 / 3.91 |
| instructions a transition | 2.68 / 2.54 / 2.75 M | 4.71 / 4.54 / 4.95 M | 1.75 / 1.79 / 1.80 |
| cycles a transition, create (diagnostic run) | 1.51 M | 3.05 M | 2.02 |

The development machine (load 70 to 130, so wall is rough), same call: wall 2.26 / 1.92 / 2.14, instructions 1.84 / 1.88 / 1.89.

Where LigninDB's apply goes (frame-pointer build, `perf record -g` of the measuring thread, 67,403 samples over all phases):

| Part | Share of the thread | Cycles a transition (create) |
| --- | --- | --- |
| `apply_write_group`: the batch's change sets applied to the transaction's pages (`Frames::apply_merks`, fragment plan 10.2%, fragment apply 6.5%) | 36 to 40% | about 1.2 M, against RocksDB's 0.13 M for its write batch |
| `LigninNodeStore::read`: node reads | 27% | about 0.8 M, against RocksDB's 0.66 M |
| GroveDB's back-reference expansion (`committed_at`), shared code, mostly node reads | 23% | |
| libc: `memmove` 12%, malloc and free 6% | 28.7% | |

## Iterations

| # | Hypothesis | Change | Before → after (create / update / delete) | Profiler evidence | Kept |
| --- | --- | --- | --- | --- | --- |
| 1 | `TreePage::cell` has `TreeCell::at_start` build a 136-byte `Result<TreeCell>` in a temporary and copies it with `memcpy` into the `Option` it returns. The profile put 3.8% of the thread in that copy, just after its first 64-byte load, which reads bytes stored a field at a time (a store-forwarding stall), and 2.8% in `at_start` itself. | `#[inline]` on `TreeCell::at_start` and `Layout::parse`, so the cell is built in the caller's slot. | LigninDB instructions a transition 4.708 / 4.545 / 4.944 M → 4.695 / 4.532 / 4.934 M (−0.2 to −0.3%); wall 1,890 / 1,859 / 1,968 → 1,909 / 1,878 / 1,986 µs (+1%, RocksDB was also slower in that run: 568 against 488 µs in create); LigninDB / RocksDB in wall 3.87 / 3.84 / 4.02 (base) against 3.36 / 3.34 / 3.84 (candidate, whose RocksDB rows were slow). | `memmove` with `TreePage::cell` as its caller (dwarf unwinding, 13.5% of the thread's libc samples); `objdump` of `TreePage::cell` shows the `memcpy` of 0x88 bytes after the call of `at_start`. | No: −0.25% in instructions is below what wall time can show here (1 to 4% between runs), and the wall time did not fall. Reverted. |
| 2 | `PageLoader::load` asks `TreePage::has_pending_value` of every page it loads, which reads each cell whole (`TreeCell::at_start`): 2.5% of LigninDB's apply instructions (`perf record -e instructions:u -g`, frame pointers). A cell has a pending value only where its first byte has the out-of-line flag. | `has_pending_value` reads each cell's flag byte and reads whole only a cell that has the flag; the answer is the same for any page bytes (a cell without the flag has no place, whether its read would succeed or not). | LigninDB alone, two runs each against the base binary, instructions a transition create / update / delete: 4.707 / 4.542 / 4.943 M → 4.656 / 4.492 / 4.888 M and 4.654 / 4.490 / 4.886 M (−1.1%). Wall 1,882 / 1,836 / 1,959 → 1,860 / 1,821 / 1,910 µs and 1,867 / 1,714 / 1,944 µs; cycles move ±5% between runs here and are not read. | `at_start` under `has_pending_value` under `PageLoader::load`: 1.9% of the thread's instructions, `has_pending_value` 2.5% with its callees. Golden corpus: 430 of 430 traces as recorded. | Yes |
| 3 | `TreePages::read`, the planner's and the fragment apply's read of a page, makes the transaction's copy of the page (`copy`, which checks that the page is live and looks the copy up) and then reads it through `shown`, which checks the page again and looks the copy up again: seven `BTreeMap` lookups where three do. | `read` reads the copy that `copy` returns. | LigninDB alone, against the binary of iteration 2, two runs each: 4.657 / 4.491 / 4.890 M → 4.631 / 4.464 / 4.865 M and 4.633 / 4.467 / 4.866 M instructions a transition (−0.5 to −0.6%). | `TreePages::read` under the planner's `fragment_bytes` and `stored`: 7.4% of the thread with the closures it runs. | Yes |
| 4 | The fragment apply's `sync` asks the node it writes for its cell (`NodeMut::node`, which reads the cell whole) once for each part it compares: the feature, the two hashes, each link and the hosted roots, before each change. Each change it makes is of one field, so one read before the first change says what every part was. | `sync` reads the cell once, decides each change from that read, and makes the same changes in the same order with the same arguments. | LigninDB alone, against the binary of iteration 3, two runs each: 4.628 / 4.470 / 4.868 M → 4.574 / 4.414 / 4.809 M and 4.573 / 4.414 / 4.809 M instructions a transition (−1.2%). | `NodePage::node` under `sync`: 1.6% of the thread's instructions, with the `memcpy` of each cell it returns. `lignin-tree` tests pass. | Yes |
| 5 | The fragment apply's `shrink` reads the cell of the node it writes once for each link, then for its feature, its hosted roots and its value, and `put_value` reads it twice, for the page and for the value; every change there is of one field. | `shrink` reads the cell once for the lengths and addresses it compares; `put_value` reads it once. | LigninDB alone, against the binary of iteration 4, two runs each: 4.576 / 4.416 / 4.808 M → 4.547 / 4.388 / 4.784 M and 4.551 / 4.388 / 4.785 M instructions a transition (−0.62 / −0.64 / −0.51% and −0.56 / −0.61 / −0.48%). | `NodePage::node` under `shrink`: 0.8% of the thread's instructions. `lignin-tree` tests pass. | Yes (−0.57% over the six rows; delete's second run is −0.48%) |
| 6 | std `SipHash` was 7% of LigninDB's apply instructions. Two of its maps hash keys that need none of it: the table of places (`Places`) keys a map by its own seeded hash of a subtree and a key, which `SipHash` hashed again, and the planner keeps the cells the removed nodes pointed at (`former`) in a set with std's hasher, where every other map of the planner keys cell addresses with its own mixer. | `Places` takes its own hash as the key's hash; `former` uses the planner's mixer. Neither map is walked, so no order of either is seen. | LigninDB alone, against the binary of iteration 5, two runs each: 4.546 / 4.384 / 4.781 M → 4.502 / 4.342 / 4.738 M and 4.504 / 4.343 / 4.737 M instructions a transition (−0.9 to −1.0%). | `hash_one` of a `CellAddress` under `plan` (0.38%), `Places::entry` and `Places::hash` (0.4%). `lignindb` and `lignin-tree` tests pass. | Yes |
| 7 | A Merk's handle on LigninDB (`LigninNodeStore`) begins with empty maps of where it saw each node's cell (`hints`) and of the read each node's value is of (`reads`). A batch loads some tens of nodes through one handle, and each growth of those maps hashes every key in them again with `SipHash`: their `reserve_rehash` was 1.2% of the thread's instructions. | Both maps begin sized for 32 nodes (`NODES_A_HANDLE_READS`). Neither is walked; both are only asked for a key. | LigninDB alone, against the binary of iteration 6, two runs each: 4.505 / 4.345 / 4.739 M → 4.468 / 4.310 / 4.699 M and 4.465 / 4.308 / 4.700 M instructions a transition (−0.8%). | `reserve_rehash` of the two maps under `LigninNodeStore::read`: 0.79% and 0.40%. `grovedb-merk` tests pass, and its `store::lignin` tests with `lignin_storage` (189). | Yes |
| 8 | The check of a batch (`lignindb::txn::check::check`) puts each key the batch writes into a set, to refuse one written twice, and begins the set empty: its growth hashed every key again (`reserve_rehash` under `check`, 0.54% of the thread's instructions). | The set begins sized for the batch's writes (its nodes, removals and records). The keys go in in the same order, so the same key is found twice first. | LigninDB alone, against the binary of iteration 7, two runs each: 4.467 / 4.309 / 4.702 M → 4.437 / 4.278 / 4.669 M and 4.439 / 4.283 / 4.671 M instructions a transition (−0.56 to −0.70%). | `reserve_rehash` of the set of `(Unit, &[u8])` under `check`. `lignindb` tests pass. | Yes |

## What engine changes alone can reach

The two profiles split each engine's apply into the engine's own work and GroveDB's and Merk's, which both engines run (create, cycles a transition):

| | RocksDB | LigninDB |
| --- | --- | --- |
| The engine's own: its store's node reads, its apply of the batch's writes, settling and staging | about 56%, 0.85 M | about 77%, 2.35 M |
| GroveDB and Merk above the store seam | about 0.66 M | about 0.70 M |
| All | 1.51 M | 3.05 M |

The accept is 0.268 × 1.51 M = 0.40 M cycles a transition, the target 0.168 × 1.51 M = 0.25 M. LigninDB's share of GroveDB's and Merk's work alone, 0.70 M, is above both: with an engine that took no time at all the ratio would be 0.70 / 1.51 = 0.46. A change to GroveDB or Merk lowers both engines by the same work, so with S the shared work and E the engine's own, the ratio (S + E_LigninDB) / (S + E_RocksDB) reaches 0.268 only where S ≤ 0.37 × E_RocksDB and E_LigninDB is close to nothing. Strictly performance changes cannot reach the accept of this row; they can lower LigninDB's own 2.35 M.
