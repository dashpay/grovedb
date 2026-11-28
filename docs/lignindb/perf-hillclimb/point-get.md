# Point get: performance hill-climb log

The target is the plan's point-get row (`PERF-05`): the median of 5,000 point gets, LigninDB's time over RocksDB's measured in the same call on the same host. The target ratio is 0.225 and the accept ratio 0.562. Every change logged here is a performance change only: the on-disk format, results, proofs, hashes and `OperationCost` stay the same.

## How each iteration is measured

- **Database.** One kept database per host: `lignin-bench run --keep --creates 0 --updates 0 --deletes 0` at the reference size (1,000,000 documents, 10,000 owners, seed 1), both engines, on tmpfs. A change in this log does not change the format, so later builds read the same kept database.
- **Get-only driver.** A scratch driver (`getbench`, not committed: it is a `lignin-testkit` example that opens the kept database with `Engine::open` and times `Engine::read` of `Read::Get` on the primary-key path) runs 2,000 untimed gets, then rounds of 20,000 gets on fresh random keys. It prints each round's median and the summed `OperationCost`, which is the same for every build and both engines (3 seeks and 1,298.8 bytes loaded a get). Counts per get come from `perf stat -e instructions:u,cycles:u` over a run of 3 rounds minus a run of 1 round, so the open and the warm-up drop out.
- **Harness.** `lignin-bench reads` over the same kept database, both engines in one call, gives the plan's rows (settled state) and the ratio.
- **Hosts.** Profiles (`perf record -g` with frame pointers, and with DWARF unwinding) are taken on strixbox (Ryzen AI Max+ 395, shared, load 30 to 110 during this work). Times there move by 30% between back-to-back runs, so the times and cycle counts in the table are from a Boat `large` sandbox (8 vCPU AMD EPYC, 96 MiB L3, kernel 6.8, load under 2), where each candidate runs interleaved with the base in one script.

## Baseline

At `42ef7f684`, sandbox, `run --keep` (the plan's warm state right after the load, and settled): point get 11.1 µs against RocksDB's 11.8 µs warm (0.940) and 10.1 µs against 14.1 µs settled (0.718). Point query with proof 0.832 warm, 0.586 settled; 100 references with proof 0.947 warm, 0.705 settled.

What a get does on LigninDB (profile of the driver on strixbox, share of the samples under `Engine::read`): the lookup of the key in the document Merk 65% (of which the `pread` of its value from the value log 18%), the load of that Merk's root node 13%, the read of the parent tree element 10%, the subtree prefixes 6%. The descents through tree pages (`Walk::find`) take 38% across the three lookups, and the reads of the found nodes' children's keys 6%. Per get the CPU runs about 39,500 cycles at an IPC near 1.9 and fills about 70 cache lines from DRAM (counted on strixbox), most of them one after another along the descents.

## Iterations

| # | Hypothesis | Change | LigninDB before → after (sandbox) | RocksDB (same runs) | Kept |
| --- | --- | --- | --- | --- | --- |
| 1 | The small accessors a descent calls at every node (`PinnedPage::view` and `id`, `NodePage::node`, `NodeRef::link` and `key`, `TreePage::cell`, `TreeCell::at_start` and the layout parse) are in other crates and not inlined without LTO, and a `NodeRef` carries the parsed cell layout (about 150 bytes) by value, so every step calls through and copies it with `memmove`. | `#[inline]` on 56 small accessors of `lignin-format`'s tree page and cell and `lignin-tree`'s node views; nothing else. | Driver: 73,388 → 66,721 instructions a get (−9.1%), 39,540 → 35,901 cycles (−9.2%); medians of 3 interleaved passes of 2 rounds 7.39 → 6.38 µs (−14%). Harness `reads`, first pass: 8.42 → 7.40 µs, ratio 0.848 → 0.673. Flat profile: libc `memmove` 10.9% → under 1.5% of the samples, `PinnedPage::view` 4.6% → inlined. | 115,050 → 115,083 instructions; 9.0 to 10.0 µs in both | yes |
