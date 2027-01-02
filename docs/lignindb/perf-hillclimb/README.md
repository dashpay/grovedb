# The climbs of November: what landed

Eight branches of November 2026 each climbed one row of the plan's table ([dashpay/grovedb#1052](https://github.com/dashpay/grovedb/issues/1052)), alone and from one base (`42ef7f684`). Their logs are in this directory, as they were written. `PERF-09-F3` brought what they still added to `f91ba8b94` into the integration branch, one climb at a time. This page says what of each landed. Where a log says that an iteration was kept, it was kept on that log's branch: this page says whether it is in the engine.

| Climb | In the engine | Not in the engine, and why |
| --- | --- | --- |
| [physical-bytes](physical-bytes.md) | All of it: a second segment for the blocks of young chains, and one for the cleaner's copies of chains soon to end | |
| [bytes-logged](bytes-logged.md) | All of it: repeated hash records and the places of values are merged into the earlier record of a run, and the placed values of carried tree cells are named (`log-format.md` LG23, LG24); a value carried while pending, and those of flat entries, are still repeated | |
| [wall-time](wall-time.md) | Iterations 3 to 5, 7, 8, 10 and 11, and of iteration 6 the planner's set | Iteration 2: `TreePage::pending_values` had passed over such cells since (`PERF-03-F4`). Of iteration 6, the table of places' own hash as the key's hash: see [the hashers](#the-hashers) |
| [page-reads](page-reads.md) | All of it: the value cleaner does not look up a value that a change of the session released and its bounded list has | |
| [point-proof](point-proof.md) | Iterations 2, 3 and 8, S1, S2, R1, R3 to R5, R7 and R8 | Iterations 1, 4 and 5: `foldhash` on maps keyed by users' bytes. R6: `PERF-03-F4` had done it |
| [keyed-lookups](keyed-lookups.md) | All of it, with the maps it adds on the planner's mixer: with SipHash there it took 2% more instructions a transition | |
| [point-get](point-get.md) | Row 1 where another climb had not inlined the same accessor, and row 4 | Row 2, the early load of a cell's lines: 0.24% more instructions, and cycles that the measurement did not tell from none (below) |
| [refs-proof](refs-proof.md) | Iterations 3 and 4, which are point-get's rows 4 and 1 | Iteration 1, a thread's cache of node reads: nothing on the row it was made for (+0.05%) nor on the point proof, 3.7% on the point get, and it chose an entry by an unkeyed hash of a prefix and a node's key. Iteration 2: a hasher of its own, with one seed a process, in place of SipHash on maps of node keys |

Two things were changed where the climbs met. wall-time had inlined the read of a cell, and point-proof put that read behind functions of its own that were calls: they are inlined too, which took back 1.7 to 1.9% of a transition's instructions. And wall-time gave the maps of every node handle room for a batch's reads, where a handle that cannot write keeps nothing in one of the two: that one has no room there.

## The rows

Every figure is LigninDB's, of 23 December 2026, on a shared development machine under a load of 35 to 131, from one kept state of the reference workload, with the base run a second time as the control. Each write row is create / update / delete. There are two workloads:

- **Counts** (bytes, pages, lookups, size): the full one of `scoring-run.md` section 11, 100,000 churn and then 200,000 of each write, paced, with a pool of 162 MiB. One run of each binary, three at once at most.
- **Instructions:** a short one, 5,000 churn and then 5,000 of each write, paced, and the settled reads of `lignin-bench reads`, both with the default pool of 256 MiB. User instructions of the measuring thread, medians of two runs of each binary, in two lanes at once, one in the reverse order of the other.

Within each workload every run of both engines ends on one root hash. In the settled reads of the first table the kernel counted at most 0.4 reads from storage a timed read, as the mean of a run, on either engine.

| | Base `f91ba8b94` | Base again | The stack |
| --- | --- | --- | --- |
| Physical bytes a transition | 45,866 / 43,560 / 41,320 | 45,005 / 44,260 / 41,067 | 35,373 / 32,842 / 30,341 |
| Bytes logged a transition | 3,945 / 3,268 / 2,431 | 3,941 / 3,256 / 2,427 | 2,978 / 2,545 / 1,711 |
| Pages read a transition | 2.89 / 3.10 / 2.81 | 2.87 / 3.11 / 2.80 | 2.32 / 2.36 / 2.37 |
| Keyed lookups a transition | 3.10 / 1.10 / 1.10 | 3.10 / 1.10 / 1.10 | 0.08 / 0.00 / 0.07 |
| Size on disk at each phase's end, MB | 1,269 / 1,247 / 1,079 | 1,265 / 1,256 / 1,076 | 1,260 / 1,250 / 1,085 |
| Instructions a transition, thousands | 4,426 / 4,281 / 4,686 | 4,426 / 4,283 / 4,685 | 3,914 / 3,776 / 4,181 |
| Instructions of a block's commit, thousands | 4,049 / 3,456 / 3,382 | 4,055 / 3,456 / 3,385 | 3,658 / 3,071 / 3,034 |
| Instructions a point get, settled, thousands | 79.5 | 79.7 | 59.5 |
| Instructions a point query with proof, settled, thousands | 602.9 | 603.4 | 418.5 |
| Instructions a proof of 100 references, settled, thousands | 11,074 | 11,077 | 8,145 |

Against RocksDB's instructions in the same runs, a transition goes from 1.84 / 1.74 / 1.98 to 1.66 / 1.56 / 1.80, a block of 20 with its commit from 1.60 / 1.53 / 1.70 to 1.44 / 1.37 / 1.54, a point get from 0.70 to 0.54, a point query with proof from 0.60 to 0.43 and the 100 references from 0.63 to 0.47. **Applying a transition still takes more than RocksDB, and so does the whole block;** the commit alone takes 0.38 / 0.34 / 0.30 of RocksDB's. RocksDB's own reads and transitions take about 2% fewer instructions too, by the parts of point-proof that both engines share.

What each climb moved, each binary against the one before it, on the row it was made for (the instructions are of the sittings in which each step was judged, not of the table above):

| Climb | Its row | Before | After |
| --- | --- | --- | --- |
| physical-bytes | physical bytes | 45,866 / 43,560 / 41,320 | 37,316 / 33,910 / 31,231 |
| bytes-logged | bytes logged | 3,949 / 3,258 / 2,428 | 2,981 / 2,533 / 1,716 |
| wall-time | instructions a transition, thousands | 4,443 / 4,299 / 4,704 | 3,978 / 3,848 / 4,231 |
| page-reads | pages read | 2.87 / 3.12 / 2.82 | 2.32 / 2.35 / 2.37 |
| point-proof | instructions a point query with proof, thousands | 557 | 431 |
| keyed-lookups | keyed lookups | 3.10 / 1.10 / 1.10 | 0.08 / 0.00 / 0.07 |
| point-get's rows 1 and 4 | instructions a point get, thousands | 61.2 | 59.2 |

**The warm reads, a note and no score.** page-reads alone had made the point get right after a back-to-back load about 5% slower. With the read climbs beside it, 4 whole loads of the stack and 6 of the base, in turn on one machine under load, LigninDB alone, each time the median of its run:

| Right after the load, µs | Base | The stack | Instructions, thousands (medians) |
| --- | --- | --- | --- |
| Point get | 13.9, 14.9, 15.8, 16.4, 16.7, 17.1 | 9.6, 14.2, 14.5, 14.7 | 79.6 to 60.7 |
| Point query with proof | 79.0, 83.5, 85.2, 86.2, 86.7, 90.6 | 43.0, 67.9, 69.3, 69.8 | 606.0 to 424.1 |
| 100 references with proof | 2,073, 2,134, 2,158, 2,200, 2,430, 2,522 | 1,244, 1,775, 1,837, 2,245 | 11,252 to 8,475 |

The kernel counted no read from storage during the reads of any of these runs. The times show no slower point get. They are too few, and the load too uneven, to establish an improvement.

The early load of a cell's lines was judged on the cycles of 40,000 point gets, 23 pairs in turn: 0.969 of those without it, 95% interval 0.927 to 1.009, where the binary without it against itself gave 0.957, 0.933 to 1.001.

## The hashers

A map whose key holds a subtree's prefix, a user's key, or a hash of either is hashed with SipHash under a random key, as before the climbs. Maps whose key is made of ids that the engine gives out (a page id, a slot, a cell's address) may have the mixer of `lignin_tree::mixing`, which has no secret. Four collections of the planner had it before the climbs: the cells and the pages it knows, and the cells that are removed and dropped. Six more have it now: the cells walked in a transaction, the two maps of what a run may still overwrite, the pages that cells left, the places by page, and the planner's set of the cells that removed nodes pointed to.

- **What a user can do to them.** No key, value or order of writes names an id: a page id is the lowest free one of the store, a slot the lowest free one of its page. Both are small and follow from the history of the store, so somebody who runs a node can work out where nodes are and choose which of them a transaction touches. In a store with no freed page and no free slot in between, writes in order give ids in a row; where there are gaps, they fill those first.
- **How long a search gets.** Measured on sets of keys of the real types in a table built as std builds one, not in the engine. With ids in a row, of every kind of key, one group of 16 places is looked at, against 1 to 4 with SipHash under 50 random keys. At the worst of 4,111 strides, 4,096 page ids take up to 23 groups and 16,384 cell addresses up to 13, against 3 with SipHash. Of 200 million addresses, 6,105 have the first place of a table of 32,768, which is an even share: addresses picked for it could be put into one chain.
- **What bounds a map.** The cells walked: 16,384, then it is emptied. The two maps of a run: one page's slots, with up to four hashes a slot in one of them. The pages that cells left: the pages one transaction writes. The places by page: two rows for each entry of the table of places and 1,024 more, before it is made again; the table takes 65,536 keys at most, and is handed from one transaction to the next. The planner's set: what the removed nodes of one write point to.
