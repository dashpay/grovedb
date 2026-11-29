# Perf hillclimb: 100 references to documents, with proof

The row of the plan's table (dashpay/grovedb #1052, "Performance targets"): the median of 500 proofs of 100 references to documents (the `$ownerId` index of a random owner, references followed). Target 0.357 of RocksDB's value, accept 0.594. Every change here is a change of performance only: the root hash, the proof bytes, the costs and the answers stay as they were.

## How it is measured

On the Mac Studio (Apple M4 Max, 16 cores, 64 GB, macOS), shared with other agents' builds and benchmarks: the load average is given with each run, and numbers are compared only within one call of `lignin-bench`, which measures both engines, and between calls made back to back in turn.

- **The state.** `lignin-bench run --scratch A --engine rocksdb --engine lignindb --keep --creates 0 --updates 0 --deletes 0` of the base commit (the reference workload: a million documents, 10,000 owners, seed 1), on a RAM disk (`hdiutil` `ram://`, APFS): on the SSD the load of LigninDB is bound by `F_FULLFSYNC` under the other agents' syncs and did not end in two hours. The reads are of memory either way once settled. Root hash after the load `f635ed0c…5fe90` on both engines; a proof of 100 references 52,586 B and a point proof 2,227 B on both.
- **A sample.** `lignin-bench reads --scratch A --engine rocksdb --engine lignindb --creates 0 --updates 0 --deletes 0` over that kept state (the settled rows: 5,000 point gets, 5,000 point proofs, 500 proofs of 100 references, 2,000 warm-up reads), the binaries of the base and of the change called in turn, two rounds.
- **The profiles.** `samply record` of `lignin-bench reads --engine lignindb` with `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`, over the kept state and over a smaller one (200,000 documents, 2,000 owners), self and inclusive time by symbol over the second half of the samples (after the warm-up).

## Where the time goes at the base

A proof of 100 references follows each reference with a read of its own (`rewrite_reference_row_v1` with no transaction): a new snapshot, then GroveDB opens the primary tree's Merk at its path, which reads the element `0` in the document type's Merk and the root node of the primary Merk, and then reads the document by its key. Of these three node reads per reference, the first two are the same nodes for all 100 references. On LigninDB the root node's value, a document, is a value-log read (`pread`) of its own.

Profile of the base (200,000 documents, settled, the reference rows): the node reads of `LigninNodeStore::read` 70% of a reference; the descent of the doc lookup (`Walk::find`, a cell of the binary tree a level, each a dependent load of memory) 27%; the opens of the Merks on the path 40%, of which the root's load 21% and the element's 13%; value-log `pread`s 15%; malloc 13%.

## Iterations

| # | Hypothesis | Change | Before (LigninDB / RocksDB, settled) | After | Profiler evidence | Kept |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Two of the three node reads of a followed reference read the same nodes at the same version for every reference, each through a snapshot of its own | A thread remembers the last 64 node reads it made through a snapshot (sets of two), each under the database, the version, the subtree, the key and whether the value was read, and answers a read under the same names with the node it found (`merk::store::lignin::view`, `LAST_READ`; `lignindb::snapshot::Snapshot::database`). The state of a version of a database does not change. Each place the node holds was issued under the lease of the snapshot that read it, and is issued anew under the reader's (`Opened::reissue`: the cell at the place's address, read at the version, with the same departures and the node's key); where one is not good the node is read by its key. Values over 2 KiB are not kept | 1,521 / 1,677 µs (0.907), 1,523 / 1,591 µs (0.957), 1,401 / 1,558 µs (0.899); point get 0.98, 0.82, 0.79; point proof 0.71, 0.71, 0.71 (load 22 to 82) | 1,268 / 1,548 µs (0.819), 1,361 / 1,633 µs (0.833), 1,296 / 1,472 µs (0.880); point get 0.75, 0.74, 0.81; point proof 0.69, 0.70, 0.72 (load 22 to 123) | The opens of the Merks on the path: 40% of a reference before, 20% after (200,000 documents); pages asked a proof 1,468 before, 961 after, pages missed 5.2 both | yes |
