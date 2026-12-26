# The scorecard against RocksDB

LigninDB task PERF-09-F2 ([plan](https://github.com/dashpay/grovedb/issues/1052)): every performance row, LigninDB over RocksDB, like with like, against a bar. It is the ruler of the work on the engine, so it is fixed before that work begins. The [queries](#the-queries-scored), the [writes](#the-writes-scored) and the [baseline](#the-baseline) stand at the end; what stands before them says how a row is measured and judged.

## How a time row is measured

The machines are shared with other work, so no row divides a time of one sitting by a time of another. `lignin-bench pair` (`lignin-testkit::bench::pair`) measures both engines in one sitting:

- **Each engine has a process of its own**, in a cgroup of its own with the same memory limit, on the same cores, over a copy of the same state, which is read into memory before the engine opens it.
- **The engines take short turns**, one at a time: RocksDB, LigninDB, LigninDB, RocksDB, then the other way about. Four turns are a group.
- **A turn ends when its own engine's background work is idle**, by what the engine tells of it. That wait is in no time row. The CPU of the engine's other threads is in the row of the CPU of every thread up to the moment that work ended, for both engines alike; the passes after it, which find nothing to do, are in no row. What a process used between its turns is printed.
- **What is idle.** For LigninDB: fifty readings of its counts, 20 ms apart or more, that met no turn of write-back, with no count changed since the first of them. A reading that meets a turn is not of the fifty and does not begin them anew, since write-back takes a turn every 50 ms also where nothing is left to do; a changed count does, and nothing else is work. For RocksDB: fifty looks at its log, 20 ms apart, with no flush and no compaction running, begun or ended. **The rule for LigninDB is that of the harness from commit `ac411fc4d` on.** Every row in this document was sat before it, [with a wait that also took a turn without work for work](#idle-turns-in-the-cpu-of-every-thread). A card therefore names the commit of the harness it was sat with.
- **A row is the median of the ratios** of turns side by side. Work that comes seldom and much at once (the CPU of every thread, the bytes logged and written) is the ratio of the sums instead. The 95% interval is from drawing whole groups again.
- **The controls** are each engine against itself in the same rotation: the ratio of its two turns in a group, the later over the earlier in half of the groups and the other way about in the rest. Which half is drawn and no pattern: RocksDB flushes about every fifth of its turns of a write phase, and a control that was swapped in a fixed cycle could fall in step with that.
- **The drop rule** is given before the sitting. It reads the machine's load and steal and never a result, drops a group whole, and the table says how many it dropped.

## Where the state is

A machine that is short of memory takes file cache back from every process, also from one far below its own limit. RocksDB reads its files through that cache, and LigninDB has its pool in memory of its own, which cannot be taken where no swap is allowed. So the same shortage slows one engine and hardly the other, and a "warm" row can be won by it: in a sitting that is not scored, a proof of 100 references made 498 reads of storage on RocksDB and 1 on LigninDB. Every sitting therefore prints each engine's reads of storage by phase, and each row says where its state was.

- **The warm reads** (point get, point proof, 100 references) are measured with the state in tmpfs and are labelled **state in memory (tmpfs)**. Each engine's copy is charged to that engine's own memory limit, without swap, so neither can lose it. The limit is the same for both and holds the copy, the process and room to spare, and the table prints the most each engine held.
- **What tmpfs leaves out.** It is not the file system of a node. A read of a file there passes no file system on disk and no cache that could miss, and a sync costs nothing. So these rows say what the engines do with a state that is in memory, and not how well either keeps it there.
- **The check against disk.** The point get, the point proof and the proof of 100 references are measured once with the state on disk, by the drop rule below, however few groups it leaves. Where the two ratios differ by more than their two floors together, nothing is scored until that is explained. Where no group is left, this document says that the check could not be made. **It could not be made** on 23 December 2026: of 20 groups of each read none was left, on either engine. RocksDB made 3.6 reads of storage a point get, 12.6 a point proof and 648 a proof of 100 references, LigninDB 0.36, 1.3 and 188. Other runs of this task began just before that sitting and may have added to the shortage; an earlier sitting without them had read storage too, on RocksDB. So nothing here shows that the ratios in tmpfs are those of a warm state on disk.
- **A transition, the whole block and the load** are measured on both. Their instructions and cycles may be those of tmpfs. A win in wall time has to hold on disk and on tmpfs; where the two verdicts differ, the row is not resolved. tmpfs alone wins none of them, since it hides what write-back and compaction do to a device.
- **The commit's wall time, the checkpoint, the reopen, the cold reads and the state larger than memory** are measured on disk. For the last the shortage is part of the row: both engines have the same limit, the reads of storage and their bytes are printed, and a control shows what the machine took back by itself, so that the limit is the cause and not the neighbours.

**The drop rule of a warm row.** A group is dropped whole where a turn of either engine

- read storage more often than 0.001 times a point get, 0.01 times a point proof, 0.3 times a proof of 100 references or 0.05 times a transition; of the queries, 0.001 times one for a single id, 0.01 times its proof, 0.05 times a range with or without a proof, 0.1 times 100 ids or an owner's documents, 0.2 times the proof of either, and 0.4 times an owner's documents by time. A read of storage takes some 0.1 ms, so at these counts it adds about a hundredth to the operation's time; or
- has no count of its reads; or
- had an engine that held more than 0.9 of its memory limit. On tmpfs that is the peak of its cgroup. On disk it is the memory that cannot be taken back, since the peak there has file cache in it, and a loss of that cache shows as reads of storage.

The state itself lies in memory there, so neither a page that LigninDB loads into its pool nor a compaction of RocksDB's reads storage, and neither can drop a group. What does is a page of the program that the machine took out of its file cache; the card runs the program from memory for that. In the pilots both engines were past the rule about equally often, at every count of files in level 0.

It is a rule of counts, and never of a ratio. The table gives the groups dropped for each engine.

## The queries

A node answers queries, and a point get is none. So beside the three reads above, which stay as they were, the card has the queries for documents that Dash Platform's Drive makes, each without a proof (`GroveDb::query_item_value`) and with one (`GroveDb::prove_query`), on the committed state and with no transaction:

| Phase (`_query`, `_proof`) | Asks for | Made as |
| --- | --- | --- |
| `document` | one document by its id | a key in the primary tree, limit 1 |
| `absent` | an id that no document has | the same |
| `keys` | 100 documents by their ids, the most Drive takes | 100 keys in the primary tree, limit 100 |
| `range` | the 100 documents behind an id | the keys after it, limit 100 |
| `owner` | 100 documents of an owner, by an index of the owner | the owner's key in the index; below it all references under the key 0, and the conditional subquery that Drive adds for documents without the property; limit 100 |
| `dated` | 100 documents of an owner in the order of their creation, by an index of the owner and that time | all times of the owner; below each the same two subqueries; limit 100 |

100 is Drive's limit where a client names none. `dated` has a state of its own (`--index owner-created`), modelled on DashPay's contact requests: every time has a tree of its own with another for its references, so 100 results open 200 small trees more. "100 references", one of the three older reads, asks one tree of references for everything; it leaves out a level and the conditional subquery, so `owner` is what a client of a node sends.

**Both engines have to answer alike.** Before a kind of read is timed, each engine answers the same 16 reads of it, every proof is verified against the root hash and has to show what the query without a proof found, and a sitting is refused where the two differ in a value, a proof, the root hash or an `OperationCost`. Where the state is aged between the groups, or written beside the reads, they answer 16 again after the last one. A point get is checked as the query for its key. The timed reads themselves are drawn from another part of the same seed and only have to succeed. After the last turn of every phase, of writes too, both have to be on one root hash again.

**What is asked for is drawn from a seed of its own** (`--read-seed`), so that a scored sitting reads other documents and owners than the sittings a change was made on.

The seed of the scored sittings is held back from the work on the engine, which may use every other. Its decimal digits, without a line break, have the SHA-256 `2778edf9e34c5dcd3944b320daa1c4c7b01a9e3a1385ac33c2c1d59821651b0a`. It was drawn and this line committed before the first of them.

### An aged state, and the files in level 0

Two things make a state that was only loaded a poor one to read from. No node has it: LigninDB's pages were never split or moved by later writes. And what a read costs RocksDB depends on how many files lie in its level 0. A flush adds one there, and the fourth sets off the compaction that takes them all. GroveDB sets no filter, so a lookup searches each of them. A warm query cost RocksDB about 1.5 times as many instructions just before that compaction as just after it, and a cold point get about twice the bytes. A loaded state stands at one of those counts by chance.

So every row of a read, warm and cold, is measured like this:

- **Both engines are aged by the same run** (`lignin-bench age`): 2,000,000 transitions behind the load, of every five two creates, two deletes and one replacement, so the state keeps its million documents. Both end on one root hash. Nothing is compacted by hand.
- **RocksDB is read at 0, 1, 2 and 3 files in level 0.** Before each group both engines take 1,500 steps more of that run (`--between 1500`). Where the row is of a state in memory each engine then makes untimed reads.
- **Who flushes.** For the rows of an engine that runs, the engines flush by themselves (`--unflushed`), about every other time, and a group counts under the number of files there were as its turns began. Where a flush came between RocksDB's two turns of a group, beside commits, each of them and the turn of LigninDB beside it count under their own number. A forced flush would empty RocksDB's memtable, where the nodes near every root lie, since each write makes them anew: with level 0 empty a proof of one document cost it 715,000 instructions right behind a flush, and 623,000 after one block more. A node never reads from an empty memtable. A database that was just opened does, so for the cold rows a flush follows the steps.
- **A row is LigninDB's mean over the four counts by RocksDB's**, each count's value the median of its groups. The interval comes from drawing the groups of each count again. A row needs at least six groups at each count. The best and the worst count stand beside it.
- **Every turn's record has the number of files of each level.**

**The size** of both states is a row too, with the bar of 1.10: after the load, from three loads of each, and aged, from every sitting over an aged state. There it is read at the end of every turn, so over whole cycles of what flushes add to RocksDB's files and compactions take from them. The state of `dated` matters most: each document has two small trees of its own in it, and in a pilot it took LigninDB 1.39 times RocksDB's bytes after the load, where the reference state takes it 0.95 times.

### The states of a query

| State | Phase | How |
| --- | --- | --- |
| warm | the name alone | the state in tmpfs, as [above](#where-the-state-is) |
| cold | `cold_` before it | on disk; before every read the database is closed, its files are dropped from the page cache, and it is opened again |
| larger than memory | the name alone | on disk, with a limit of 512 MiB for each engine, half of it LigninDB's pool as GroveDB ships it |
| right after writes | the name alone | as warm, but the first reads after the creates are timed |
| beside commits | `beside_` before it | the state in tmpfs; a writer in the same process commits a block of 20 creates every 250 ms while the reads go on |

- **Right after writes** is the warm sitting without the untimed reads behind the ageing steps (`--rewarm 0`), and scored as a row of its own: a node reads like that after every block. A read costs LigninDB less from one to the next there, as its pool fills again, so how many there are is part of the row: the two turns that each engine makes behind the steps have 2,000 queries for one document between them, or 800 of its proofs, 200 ranges, and 80 or 40 of the others.
- **The pool.** Both engines have the same memory limit. RocksDB reads its whole state from memory through its files, about 1 GB of them; LigninDB searches what fits into its pool and loads the rest page by page. The rows in memory are scored with the pool as GroveDB ships it, **256 MiB**, and shown with 512 MiB beside, not scored. The difference is large right after writes: a query for one document then loaded 0.3 to 0.4 pages with 256 MiB, which the writes had evicted, and took twice its instructions; with 512 MiB it loaded none and took what it takes at rest.
- **What each engine held** is printed beside its rows: the memory of its process that is no file, the most its own cache may take of that (LigninDB's pool, RocksDB's block cache), and how much of its files was in memory. The row that holds both engines to the same memory strictly is that of the state larger than memory. Its limit is 512 MiB for the queries, so the state is about twice as large. Less was not possible: as GroveDB opens it, RocksDB keeps 128 MiB of writes it has already flushed, for its transactions, beside the 64 MiB it is filling. In the sittings in memory its process came to 330 MiB most of the time and to 398 at most, it was killed at 256, and at 384 after ten groups. The writes on a state larger than memory have a limit of 384 MiB, as in the baseline, and both leave the pool at 256 MiB.
- **Cold.** Both engines have a limit of 1 GiB: a cold read finds nothing in memory whatever the limit is, and RocksDB's process grows by some 0.7 MB with every opening. Only the read is in the rows. What the opening took, in time, bytes and instructions, is printed beside them and scored nowhere. The bytes of the row are those that the reading thread read from storage; what the engine's other threads read meanwhile is printed too. Whole runs count the bytes of the whole process instead, so a cleaner at work is in their cold rows.
- **Beside commits.** A turn is a number of blocks, and each engine makes as many reads as it can meanwhile, all of the committed state. Of more than 1,000 reads in a turn, 1,000 are kept that stand at even distances in the order of their times, and the 99th percentile of a turn is the 991st of them. The rows are the median and the 99th percentile of the reads, their instructions and cycles, and the time of the commits and of whole blocks. An engine that starts more than one block in twenty late did not hold the pace; the table says so, and the phase gives no verdict. The CPU of the whole process is printed and is no row, since the engine that makes more reads uses more.

## The rows of whole runs

The load, the bytes of long write phases, the size, the checkpoint, the reopen and the cold reads cannot be taken in short turns: a compaction that comes once in some dozens of turns decides the bytes of the turn it falls in. They are measured in three whole runs of both engines, each a run of `lignin-bench` with one engine behind the other, and read with `lignin-bench repeats`:

- the row is the mean of the three ratios, with Student's 95% interval of that mean;
- the noise floor is the most that two runs of one engine are apart, as a share of the smaller, the wider engine's;
- the verdict is that of the rule below. There is no drift to void a row by, since a run is not in turns with another: what drifts between the runs is in the floor.

The runs are refused as repeats where they differ in the workload or the method, or where the two engines of one do not end on the same root hash. Their times are of a loaded machine with the engines one behind the other, so the quick card does not show them.

## The sittings, and their numbers

`lignin-testkit/bench/card.sh` sits a card: `quick` for the cycles, the instructions, the bytes, the pages, the reads of storage and the CPU of every row with the wall time of the warm reads, `full` for the other times. The numbers below were fixed from sittings that are not scored, before the first that is. A row that is not resolved may be sat once more at the same size; the two are then printed and read as one (`pair-table --pool`), and what is not resolved then stays so.

**The numbers of the queries**, fixed from sittings that are not scored, before the first that is. A turn has as many units as the third column gives, in the order document, absent, keys, range, owner, dated, the queries and then their proofs:

| Sitting | Memory limit | Groups, and the units of a turn |
| --- | --- | --- |
| warm, and the same with a pool of 512 MiB (not scored) | 6 GiB | 48 of 2,000, 2,000, 40, 100, 40, 20; 400, 400, 20, 40, 40, 20 |
| right after writes, and the same with 512 MiB (not scored) | 6 GiB | 48 of 1,000, 1,000, 40, 100, 40, 20; 400, 400, 20, 40, 40, 20 |
| cold | 1 GiB | 24 of 6, 6, 4, 6, 4, 4; the same |
| larger than memory | 512 MiB | 48 of 100, 100, 5, 20, 5, 5; the same |
| its control, `document` and `owner` alone | 4 GiB | the same |
| beside commits | 6 GiB | 48 of 8 blocks |

- **48 groups** gave RocksDB 11 to 13 groups at each count of files, and the instructions of a row an interval of about 1% either way.
- **What is judged on time.** The warm queries (the median of the wall time) and the reads beside commits (the median, the 99th percentile, the commit and the whole block), which are to be sat while no other long run of this project is on the machine; [the scored rows](#the-queries-scored) say what was there. Right after writes, cold and larger than memory are judged on instructions, cycles and bytes; their times are printed. A time that does not resolve is reported as that.

**The numbers of the baseline**, as the card sat it on 23 December 2026. Its reads were of the state as it was loaded; `quick` now sits them on the aged state, with 48 groups of each and 6 GiB:

| Sitting | State | Memory limit | Groups of four turns, and the size of a turn |
| --- | --- | --- | --- |
| warm reads, pool of 256 MiB | tmpfs | 4 GiB | point get 48 of 1,000 reads; point proof 48 of 400; 100 references 152 of 40 |
| warm reads, pool of 162 MiB (counts only) | tmpfs | 4 GiB | the same, with 48 for 100 references |
| writes paced by the block, and back to back (counts only) | tmpfs | 6 GiB | 100,000 creates an engine first, not scored; then create 96, update 48, delete 48, each of 600 transitions |
| state larger than memory (counts only) | disk | 384 MiB | create, update and delete 24 each, of 600 transitions |
| its control | disk | 4 GiB | the same |
| whole runs back to back: the load, then 100,000 creates of churn and 200,000 of each write | disk | 8 GiB | 3 runs |
| whole write phases paced by the block, of the same length | tmpfs | 8 GiB | 3 runs |
| full card: writes paced by the block, their times | tmpfs, and disk | 6 GiB | after the same churn create 96, update 48, delete 48 |

- **Why these numbers.** At them the noise of the pilots left room to tell a ratio of 0.80 from the bar in the cycles, and to show the loss of a transition that takes 1.4 to 2 times as long. They are too few to tell 0.80 from the bar in the wall time of a transition, which matters only once one comes near it.
- **6 GiB for the writes.** RocksDB keeps the old files of a compaction beside the new ones, on tmpfs in memory, and came to 2.7 GiB in a short pilot.
- **384 MiB** is the smallest limit that was tried, and both engines ran in it. The state is about 1 GB, so 2.6 to 2.8 times as large. RocksDB held 319 MiB of it in memory that cannot be taken back and LigninDB 269 MiB, which leaves both little for file cache.

## When a block begins

The writes are measured twice, and both are scored:

- **Back to back:** the next block begins as soon as the last has committed, on both engines. A node that syncs runs so.
- **On a schedule:** both engines start each block at the same fixed times (`--every-ms`), whatever their background work is doing. Neither waits for it, as an engine under `pace=block` did. The interval is **250 ms** where the state is in memory and **500 ms** where it is larger than memory. They were chosen from the blocks of the baseline: put on such a schedule, at most 2.5% of either engine's blocks in memory and 1.0% of those of the larger state would have begun late, on a machine that was loaded.

**The writes on the state by time** are the next steps of the run that aged it: of five, two create a document, two delete one and one replaces one, in blocks of 20 as before. Each is a few direct writes, where a transition of the reference state is a batch. So these rows are held against RocksDB's and not against the reference state's. They are sat back to back, and on a schedule of **500 ms** for both engines, 96 groups of 600 steps each: at 250 ms LigninDB did not hold the pace on this state. **Physical bytes** are scored from runs in one go, with one wait for the background work at the end that is counted, and not from these turns, since a wait behind every 600 steps makes LigninDB write more. For this state that is `bytes-by-time`, 6 groups of 36,000 steps; for the reference state it is the whole runs.

A block is late where its time came before the block before it had ended. An engine that is late with more than one block in twenty did not hold the pace. The table says so, and gives the phase no verdict.

A thread that sleeps between its blocks finds its caches cold, so a schedule costs cycles on both engines and hardly an instruction. So no row on a schedule is held against one back to back.

## To sit the rows of the queries again

The same rows can be sat on another build of the engine without a change to the harness, the numbers or the seed:

1. **Take the harness as it is** into the tree of that engine: `lignin-testkit/`, with `bench/card.sh`, and write its commit on the card. Build `lignin-bench` once, for release; one binary holds both engines.
2. **Load both states with that binary** where the format on disk has changed, or copy the kept ones where it has not. `run --keep --creates 0 --updates 0 --deletes 0` loads the reference state, and with `--index owner-created` the state by time. RocksDB's databases can be copied in any case, with the note `rocksdb.aged` beside them.
3. **Age them by the same run:** `age --engine lignindb --steps 2000000`, with the options of the load. Its root hash has to be that of RocksDB's aged database, `327e16d7…` for the reference state and `d1e3ba2f…` for the state by time.
4. **Sit:** `card.sh queries BIN STATE OUT` with `AGED`, `STATE_BY_TIME` and `READ_SEED`. The seed is the one whose digest stands [above](#the-queries); it is given out for the sitting and to nobody who works on the engine. `STEPS` names the sittings, so several can run side by side on `CORES` of their own; those judged on time run alone.
5. **Read:** `card.sh table OUT`. A row that is not resolved, or void, may be sat once more, and `pair-table --pool` reads the two as one.

A sitting refuses to run where the two engines differ in an answer, a proof, a cost or a root hash. It needs Linux with cgroup v2, `systemd` and `perf`, some 12 GiB of memory for the two copies in tmpfs, and took 13 to 71 minutes on the machine of the scored rows; all 30 of them one behind the other would be about 14 hours.

## Whether the ruler shows what is there

A build of the engine was given a loop of 500,000 instructions (125,000 rounds of four, counted apart) once in the application of every batch, which is once a transition. That one binary sat the same turns with the loop off and with it on. The engine of the branch has no such loop. From the first sitting to the second, in instructions:

| | RocksDB | LigninDB |
| --- | --- | --- |
| a create / an update | -1,876 / +3,501 | **+498,819 / +498,771** |
| a whole block, create / update | +56,013 / +219,553 | **+9,978,210 / +9,976,819** |
| a commit, create / update | +0.97 / +1.67% | +0.05 / +0.04% |
| a point get / a proof of 100 references | +213 / -20,338 (+0.2 / -0.1%) | +7 / -9,787 (0.0 / -0.1%) |

So a cost that is put into the application of a batch shows in the transition and in the whole block, at its size to within 0.3%, and neither in the commit nor in a read.

**The cycles did not show it.** The loop is some 11% of LigninDB's instructions in a create, and its cycles a create came out 63,132 lower in the second sitting; an update's came out 377,962 higher. Between two sittings on a loaded machine the cycles move by more than such a change. So a change of the engine by a few percent is judged on instructions, or on both builds in one sitting; a card says where a row stands against RocksDB, and two cards do not show a small change in cycles.

## Held out of the tuning

A change can fit the inputs it was made on. So these are named before the tuning begins, and a unit that tunes the engine neither profiles them nor reads their rows; they are run at checkpoints only, on the head a round of work ends on, and a gain that they do not show is not a gain of the card:

- **the workload of seed 7 with bodies of mixed sizes** (`--seed 7 --sizes mixed`): a million documents over 10,000 owners as in the reference, whose bodies have 32 to 127 bytes in eight of twenty, 128 to 1,023 in nine and 1,024 to 6,143 in three. The quick card is sat on it with `WORKLOAD="--seed 7 --sizes mixed" card.sh quick`, over a state that was loaded so;
- **one stretch of each chain** in the replays: blocks 300,001 to 400,000 of mainnet and 500,001 to 600,000 of testnet. A replay goes through them, and what is held out is profiling them and reading their share of its time.

## How a row is judged

1. **The noise floor** of a row is the largest distance from 1.0 of any bound of its controls' 95% intervals, both engines' controls, in that sitting. In a row over the counts of files in level 0 each count weighs the same in the controls as in the ratio. For a row of whole runs it is the most that two runs of one engine are apart.
2. **Each row has a bar and an upper bound:**

   | Row | Bar | Upper bound |
   | --- | --- | --- |
   | a point query with proof (point proof, `document_proof`) | 0.272 | 0.326 |
   | every other read and query, and the bytes a cold read reads | 0.50 | 0.60 |
   | everything else: a transition, a whole block, a commit, the load, the bytes, the size, and the CPU of every thread over a transition; over a warm read that CPU is a row of the read, and over cold ones it is not measured | 1.10 | 1.10 |

   **Met:** the ratio is at most the bar, and the upper end of its interval plus the floor at most the upper bound. **Missed:** the lower end less the floor is above the bar. **Everything else is not resolved**; so is a row of fewer than six groups. Only a row that is met counts for the engine.
3. **A row is void in a sitting** where the whole interval of a control lies more than 0.03 from 1.0. That is a drift or an effect of the order, not noise: its cause is looked for and the row is measured again, and nothing is widened for it.
4. The table prints the floor and both controls beside every ratio, also where the row is met.
5. **A row in the bytes of a cold read whose verdict would turn with 15% more or less is sat twice**, each time over a new copy of the database, and both figures are given. LigninDB's cold bytes differ between two sittings by more than their intervals say: a proof of one document read 332 KB in one and 379 in another, and RocksDB's 152 KB in both. In every group the two sittings loaded the same number of pages, 11.5 for a proof on average, and what a page read differed, 29 and 34 KB. Both copies were of the same files; what makes the same pages dearer to read in one of them is not known.

**The bars were changed after the baseline had been measured.** Until then one rule held for every row, fixed before the first scored sitting: **win** where the upper end plus the floor is at most 0.90, **ahead, not clearly** where the two are below 1.0, **loss** where the lower end less the floor is above 1.0. The aim then became an engine whose reads and queries take half of what RocksDB's take, whose writes may take a little more. The baseline's ratios, intervals and floors are untouched by that, and it gives the verdict of the first rule beside that of the new.

A ratio that was measured under load is not the ratio of an idle machine and need not favour either engine, so the cycles and the instructions of the measuring thread, the load, the pressure and the steal stand beside every time row.

## The queries, scored

Sat on 24 December 2026 from 01:53 to 13:27 UTC on a shared Linux machine of 32 threads (x86-64), with the engine of `63b1cd72`, over the two states aged by 2,000,000 steps. LigninDB over RocksDB; the fifth column gives the least and the most of the ratios at 0, 1, 2 and 3 files in level 0, and the ratio is against their mean. The bars are those of [How a row is judged](#how-a-row-is-judged). **174 rows are missed, 33 not resolved, 5 void and 18 met.** As first given it was 178, 29, 5 and 18: four rows, marked ‡, went from missed to not resolved [after the sitting](#idle-turns-in-the-cpu-of-every-thread). Losses first.

**What stood beside the sittings.** The timed ones (warm, beside commits) were to be sat while no other long run of this project was on the machine. **The times were not taken alone although that was the rule:** from about 06:10 to 10:17 UTC runs of another task were there on and off and used one to two CPUs most of that time, some builds and tests of a few minutes came besides, and work of other projects went on all day. The load for a CPU was 0.4 to 6.3 in the turns, and its median over a sitting 0.6 to 2.8. In the half of a sitting's groups with more CPU pressure, at equal counts of files, RocksDB took 14% longer and LigninDB 12%, on average over the sittings. So the ratios of times hold as far as the paired turns can make them hold, and the instructions, which load does not move, stand beside them.

**100 keys beside commits** were sat twice, since rows of the first sitting were not resolved. The two sittings agree, to within 0.03 in the medians and the instructions, and are read as one by the rule fixed before; neither was thrown out. No other row was sat again.

**The state larger than memory** has a limit of 512 MiB for each engine. RocksDB's database is 2.21 times that and LigninDB's 1.82 times; by time 3.18 and 3.23 times. Of the limit RocksDB's process held at most 322 to 400 MiB and LigninDB's 281 to 291, and at most 178 to 369 and 211 to 231 MiB of the files were in memory. At 384 MiB RocksDB was killed on the aged state after ten groups, needing up to 398. On the state as loaded it had run there: over 24 groups, with a pool of 192 MiB, a query for one document took 1.57 times RocksDB's instructions and 1.09 times its bytes, and one for an owner's 100 took 1.53 and 0.94 times. Those are no rows.

**In memory** RocksDB's process held at most 322 to 451 MiB besides its files, and LigninDB's 280 to 349 MiB with its pool of 256 in it.

**The CPU of every thread right after writes**, marked †, counts too little for RocksDB in the way the baseline's does. The other sittings have the corrected count.

### Idle turns in the CPU of every thread

**This was found after the sittings, and the change it leads to is in LigninDB's favour.** So every ratio, interval and floor in the tables stands as it was sat, and no row is given a verdict by a reckoning: four rows only lose the one they had.

- **What the wait did**, by the harness's code. The CPU of the engine's other threads is counted up to the last work that the wait at the end of a turn saw. The wait took a turn of LigninDB's write-back that a reading met for work, also where the turn found nothing to do, and began its quiet second again. The CPU that LigninDB's threads use at rest until then went into the row. In the 24 phases of queries, warm and right after writes, none of LigninDB's 2,304 turns wrote a byte, and 824 of them waited longer than 1.10 s all the same.
- **It can only have made LigninDB's CPU look higher, never lower.** RocksDB's wait looks at flushes and compactions alone and has nothing of the kind.
- **What it touches.** The 35 rows of the CPU of every thread in the tables of the [queries](#the-queries-scored) and the [writes](#the-writes-scored), 24 and 11, and no row of a time, of cycles, instructions, bytes or size. Of LigninDB's CPU in a row 16.5 to 75.8% are idle turns for the queries and 2.8 to 14.8% for the writes by a high reckoning, and 5.5 to 71.4% and 2.0 to 5.0% by a middle one. In the [baseline](#the-baseline), whose wait took five readings in place of fifty, it is no more than 4.6% by the high one and changes no verdict.
- **How that was worked out**, from the raw turns. *The high reckoning:* the time that a turn waited beyond the quiet second, times the highest rate at which LigninDB's process used CPU between two turns of that phase, and never more than its other threads used in the turn. It is the most only if those threads use CPU in the wait no faster than that, which the sittings do not prove; over a whole turn of the queries they were faster in 1 of the 2,304. *The middle one:* the time beyond the first quartile of the phase's waits, times the median of those rates. That CPU was taken off each turn, and the harness computed the rows, their intervals and their floors again.
- **What stands.** 31 of the 35 rows have the same verdict, or none, as sat and by both reckonings. The other four are marked ‡ and count as **not resolved** until they are sat again; what they come to stands [under their table](#not-resolved-and-void). No row that is met is one of the 35.
- **Later cards.** One that is sat with the harness from `ac411fc4d` on can read lower in these rows with the same engine. They are never compared across that commit as if the engine had gained.

### Missed

| Row | State | Ratio [interval] | Floor | At the four counts of files | Groups | Bar |
| --- | --- | --- | --- | --- | --- | --- |
| an absent key, query: instructions | cold | 8.435 [7.837, 8.821] | 0.030 | 7.21 to 9.32 | 24 | 0.5 |
| one document, query: instructions | cold | 8.143 [7.688, 8.684] | 0.076 | 7.44 to 9.14 | 24 | 0.5 |
| a range of 100, query: bytes read | cold | 5.597 [5.422, 5.838] | 0.069 | 5.07 to 6.18 | 24 | 0.5 |
| one document, query: bytes read | cold | 4.875 [4.610, 5.431] | 0.063 | 3.93 to 6.95 | 24 | 0.5 |
| an absent key, query: bytes read | cold | 4.663 [4.434, 4.974] | 0.062 | 3.61 to 5.98 | 24 | 0.5 |
| one document, query with proof: instructions | cold | 2.192 [2.133, 2.267] | 0.028 | 1.90 to 2.60 | 24 | 0.272 |
| 100 keys, query: instructions | cold | 3.913 [3.858, 3.951] | 0.009 | 3.31 to 4.71 | 24 | 0.5 |
| a range of 100, query: bytes read | larger than memory | 3.885 [3.790, 4.060] | 0.061 | 3.74 to 4.11 | 48 | 0.5 |
| an owner's 100, query: instructions | cold | 3.633 [3.593, 3.678] | 0.012 | 3.09 to 4.24 | 24 | 0.5 |
| a range of 100, query with proof: bytes read | larger than memory | 3.518 [3.368, 3.631] | 0.064 | 3.40 to 3.63 | 48 | 0.5 |
| a range of 100, query with proof: bytes read | cold | 3.282 [3.175, 3.417] | 0.056 | 3.10 to 3.47 | 24 | 0.5 |
| a range of 100, query: wall 99th percentile | beside commits | 3.157 [1.870, 4.266] | 0.512 | 2.05 to 4.80 | 48 | 0.5 |
| 100 keys, query: bytes read | cold | 3.106 [3.082, 3.210] | 0.013 | 2.13 to 5.68 | 24 | 0.5 |
| an owner's 100, query: bytes read | cold | 3.099 [3.058, 3.189] | 0.014 | 2.14 to 5.60 | 24 | 0.5 |
| an owner's 100, query with proof: bytes read | cold | 3.041 [2.995, 3.126] | 0.027 | 2.10 to 5.38 | 24 | 0.5 |
| an owner's 100, query with proof: instructions | cold | 2.771 [2.731, 2.794] | 0.020 | 2.29 to 3.44 | 24 | 0.5 |
| a range of 100, query: CPU of every thread | warm | 2.568 [2.086, 4.166] | 0.302 | 2.47 to 2.69 | 45, 3 dropped | 0.5 |
| an owner's 100 by time, query: instructions | cold | 2.519 [2.507, 2.540] | 0.009 | 2.11 to 3.12 | 24 | 0.5 |
| an absent key, query with proof: instructions | cold | 2.191 [2.103, 2.286] | 0.044 | 1.99 to 2.55 | 24 | 0.5 |
| an absent key, query with proof: bytes read | cold | 2.157 [2.067, 2.274] | 0.054 | 2.11 to 2.25 | 24 | 0.5 |
| one document, query with proof: bytes read | cold | 2.151 [2.095, 2.254] | 0.055 | 2.01 to 2.37 | 24 | 0.5 |
| a range of 100, query: CPU of every thread † | right after writes | 2.134 [1.966, 2.760] | 0.149 | 1.88 to 2.46 | 48 | 0.5 |
| one document, query: CPU of every thread † | right after writes | 2.101 [1.683, 2.479] | 0.226 | 1.50 to 3.34 | 44, 4 dropped | 0.5 |
| a range of 100, query: instructions | cold | 2.071 [2.005, 2.114] | 0.025 | 2.00 to 2.18 | 24 | 0.5 |
| one document, query with proof: CPU of every thread † | right after writes | 1.110 [1.010, 1.349] | 0.220 | 0.95 to 1.36 | 47, 1 dropped | 0.272 |
| one document, query with proof: cycles | cold | 1.049 [0.917, 1.118] | 0.173 | 0.94 to 1.14 | 24 | 0.272 |
| an owner's 100 by time, query: bytes read | cold | 1.901 [1.889, 1.934] | 0.009 | 1.34 to 3.27 | 24 | 0.5 |
| 100 keys, query: cycles | cold | 1.791 [1.579, 1.918] | 0.130 | 1.34 to 2.76 | 24 | 0.5 |
| one document, query with proof: CPU of every thread | warm | 0.951 [0.837, 1.366] | 0.182 | 0.81 to 1.06 | 48 | 0.272 |
| one document, query with proof: wall 99th percentile | beside commits | 0.943 [0.659, 1.632] | 0.282 | 0.59 to 1.49 | 48 | 0.272 |
| an owner's 100 by time, query: bytes read | larger than memory | 1.641 [1.456, 1.764] | 0.021 | 1.36 to 1.85 | 48 | 0.5 |
| an owner's 100 by time, query with proof: bytes read | cold | 1.641 [1.633, 1.684] | 0.007 | 1.18 to 2.70 | 24 | 0.5 |
| an owner's 100 by time, query with proof: instructions | cold | 1.618 [1.612, 1.647] | 0.008 | 1.26 to 2.25 | 24 | 0.5 |
| an owner's 100 by time, query: instructions | right after writes | 1.563 [1.540, 1.576] | 0.086 | 1.29 to 1.97 | 48 | 0.5 |
| an owner's 100 by time, query with proof: bytes read | larger than memory | 1.551 [1.423, 1.691] | 0.028 | 1.23 to 2.00 | 48 | 0.5 |
| a range of 100, query: cycles | right after writes | 1.513 [1.444, 1.585] | 0.056 | 1.46 to 1.57 | 48 | 0.5 |
| an owner's 100 by time, query: instructions | larger than memory | 1.511 [1.492, 1.523] | 0.015 | 1.24 to 1.92 | 48 | 0.5 |
| an owner's 100 by time, query: whole block wall median | beside commits | 3.273 [2.850, 3.739] | 0.172 | 2.78 to 3.47 | 48 | 1.1 |
| 100 keys, query with proof: bytes read | cold | 1.468 [1.452, 1.483] | 0.020 | 1.36 to 1.64 | 24 | 0.5 |
| an owner's 100, query: cycles | cold | 1.466 [1.315, 1.621] | 0.248 | 1.04 to 2.37 | 24 | 0.5 |
| an owner's 100 by time, query: CPU of every thread | right after writes | 1.441 [1.336, 1.508] | 0.076 | 1.18 to 1.73 | 48 | 0.5 |
| an owner's 100 by time, query: instructions | beside commits | 1.435 [1.425, 1.444] | 0.004 | 1.19 to 1.82 | 48 | 0.5 |
| a range of 100, query: wall median | beside commits | 1.429 [1.387, 1.513] | 0.035 | 1.36 to 1.50 | 48 | 0.5 |
| an owner's 100 by time, query: instructions | warm | 1.425 [1.417, 1.436] | 0.025 | 1.18 to 1.80 | 47, 1 dropped | 0.5 |
| 100 keys, query: CPU of every thread † | right after writes | 1.420 [1.297, 1.574] | 0.150 | 1.23 to 1.68 | 48 | 0.5 |
| a range of 100, query: cycles | beside commits | 1.413 [1.384, 1.486] | 0.032 | 1.35 to 1.49 | 48 | 0.5 |
| one document, query: instructions | right after writes | 1.410 [1.382, 1.434] | 0.058 | 1.21 to 1.70 | 44, 4 dropped | 0.5 |
| one document, query with proof: instructions | right after writes | 0.758 [0.750, 0.765] | 0.007 | 0.67 to 0.88 | 47, 1 dropped | 0.272 |
| one document, query with proof: cycles | right after writes | 0.753 [0.721, 0.796] | 0.108 | 0.68 to 0.84 | 47, 1 dropped | 0.272 |
| an owner's 100 by time, query with proof: whole block wall median | beside commits | 2.979 [2.712, 3.433] | 0.241 | 2.49 to 3.48 | 48 | 1.1 |
| a range of 100, query: wall median | warm | 1.354 [1.294, 1.414] | 0.053 | 1.24 to 1.45 | 45, 3 dropped | 0.5 |
| a range of 100, query: cycles | warm | 1.350 [1.271, 1.407] | 0.066 | 1.29 to 1.39 | 45, 3 dropped | 0.5 |
| an absent key, query: cycles | cold | 1.338 [1.175, 1.454] | 0.139 | 1.25 to 1.55 | 24 | 0.5 |
| a range of 100, query: instructions | right after writes | 1.337 [1.323, 1.362] | 0.008 | 1.29 to 1.39 | 48 | 0.5 |
| one document, query with proof: instructions | larger than memory | 0.726 [0.718, 0.735] | 0.015 | 0.65 to 0.85 | 48 | 0.272 |
| one document, query: instructions | larger than memory | 1.325 [1.266, 1.352] | 0.061 | 1.14 to 1.52 | 48 | 0.5 |
| an owner's 100 by time, query: wall 99th percentile | beside commits | 1.325 [1.168, 1.664] | 0.192 | 1.20 to 1.41 | 48 | 0.5 |
| an absent key, query: instructions | right after writes | 1.316 [1.288, 1.338] | 0.054 | 1.13 to 1.60 | 47, 1 dropped | 0.5 |
| 100 keys, query with proof: instructions | cold | 1.301 [1.289, 1.312] | 0.015 | 1.05 to 1.72 | 24 | 0.5 |
| 100 keys, query: instructions | larger than memory | 1.300 [1.262, 1.334] | 0.025 | 1.11 to 1.63 | 48 | 0.5 |
| an owner's 100 by time, query: CPU of every thread | warm | 1.291 [1.231, 1.406] | 0.060 | 1.09 to 1.62 | 47, 1 dropped | 0.5 |
| an owner's 100, query: CPU of every thread † | right after writes | 1.288 [1.205, 1.425] | 0.139 | 1.05 to 1.55 | 48 | 0.5 |
| a range of 100, query: instructions | larger than memory | 1.273 [1.261, 1.280] | 0.009 | 1.23 to 1.32 | 48 | 0.5 |
| an owner's 100, query with proof: cycles | cold | 1.268 [1.086, 1.365] | 0.176 | 0.96 to 1.72 | 24 | 0.5 |
| a range of 100, query: cycles | cold | 1.260 [1.117, 1.472] | 0.169 | 1.21 to 1.33 | 24 | 0.5 |
| an owner's 100, query: instructions | larger than memory | 1.257 [1.226, 1.297] | 0.016 | 1.06 to 1.54 | 48 | 0.5 |
| an owner's 100, query: bytes read | larger than memory | 1.257 [1.170, 1.333] | 0.030 | 1.16 to 1.37 | 48 | 0.5 |
| 100 keys, query: instructions | right after writes | 1.245 [1.201, 1.275] | 0.115 | 0.99 to 1.59 | 48 | 0.5 |
| an owner's 100, query with proof: CPU of every thread † | right after writes | 1.232 [1.095, 1.380] | 0.074 | 1.02 to 1.53 | 48 | 0.5 |
| an owner's 100, query: instructions | right after writes | 1.218 [1.197, 1.258] | 0.084 | 1.03 to 1.51 | 48 | 0.5 |
| a range of 100, query: instructions | warm | 1.209 [1.204, 1.221] | 0.008 | 1.17 to 1.25 | 45, 3 dropped | 0.5 |
| an absent key, query: instructions | larger than memory | 1.199 [1.159, 1.235] | 0.034 | 0.98 to 1.48 | 48 | 0.5 |
| 100 keys, query: bytes read | larger than memory | 1.197 [1.112, 1.259] | 0.056 | 1.13 to 1.24 | 48 | 0.5 |
| one document, query with proof: cycles | warm | 0.650 [0.631, 0.691] | 0.068 | 0.61 to 0.73 | 48 | 0.272 |
| a range of 100, query: instructions | beside commits | 1.190 [1.186, 1.196] | 0.013 | 1.16 to 1.23 | 48 | 0.5 |
| one document, query: cycles | cold | 1.187 [1.021, 1.314] | 0.184 | 1.02 to 1.36 | 24 | 0.5 |
| an owner's 100, query with proof: bytes read | larger than memory | 1.187 [1.113, 1.239] | 0.021 | 1.08 to 1.31 | 48 | 0.5 |
| one document, query with proof: instructions | warm | 0.645 [0.638, 0.649] | 0.006 | 0.57 to 0.75 | 48 | 0.272 |
| one document, query: cycles | right after writes | 1.182 [1.140, 1.241] | 0.075 | 1.06 to 1.33 | 44, 4 dropped | 0.5 |
| one document, query: bytes read | larger than memory | 1.181 [1.122, 1.275] | 0.065 | 0.96 to 1.31 | 48 | 0.5 |
| an owner's 100 by time, query with proof: CPU of every thread | right after writes | 1.179 [1.101, 1.238] | 0.107 | 0.88 to 1.47 | 48 | 0.5 |
| an owner's 100 by time, query: cycles | right after writes | 1.168 [1.108, 1.228] | 0.069 | 0.92 to 1.40 | 48 | 0.5 |
| one document, query: CPU of every thread | warm | 1.159 [1.001, 1.650] | 0.206 | 0.95 to 1.68 | 47, 1 dropped | 0.5 |
| one document, query with proof: cycles | beside commits | 0.630 [0.619, 0.644] | 0.038 | 0.56 to 0.71 | 48 | 0.272 |
| one document, query with proof: wall median | warm | 0.626 [0.588, 0.651] | 0.048 | 0.56 to 0.72 | 48 | 0.272 |
| an owner's 100 by time, query with proof: CPU of every thread | warm | 1.142 [1.070, 1.212] | 0.123 | 0.91 to 1.46 | 48 | 0.5 |
| a range of 100, query: cycles | larger than memory | 1.140 [0.979, 1.236] | 0.148 | 1.00 to 1.37 | 48 | 0.5 |
| one document, query with proof: wall median | beside commits | 0.619 [0.605, 0.639] | 0.020 | 0.55 to 0.71 | 48 | 0.272 |
| one document, query with proof: instructions | beside commits | 0.616 [0.609, 0.623] | 0.006 | 0.55 to 0.72 | 48 | 0.272 |
| an owner's 100 by time, query: wall median | beside commits | 1.117 [1.079, 1.233] | 0.050 | 0.94 to 1.41 | 48 | 0.5 |
| 100 keys, query: cycles | right after writes | 1.098 [1.047, 1.174] | 0.124 | 0.90 to 1.38 | 48 | 0.5 |
| an absent key, query: cycles | right after writes | 1.097 [0.984, 1.157] | 0.090 | 1.03 to 1.19 | 47, 1 dropped | 0.5 |
| an owner's 100 by time, query: wall median | warm | 1.087 [0.992, 1.185] | 0.067 | 0.87 to 1.38 | 47, 1 dropped | 0.5 |
| an owner's 100 by time, query: cycles | beside commits | 1.086 [1.059, 1.132] | 0.043 | 0.88 to 1.40 | 48 | 0.5 |
| an absent key, query with proof: cycles | cold | 1.081 [0.998, 1.158] | 0.092 | 0.95 to 1.22 | 24 | 0.5 |
| an absent key, query with proof: CPU of every thread † | right after writes | 1.074 [0.946, 1.488] | 0.179 | 0.98 to 1.16 | 48 | 0.5 |
| an owner's 100 by time, query: cycles | warm | 1.045 [1.021, 1.117] | 0.073 | 0.83 to 1.34 | 47, 1 dropped | 0.5 |
| an owner's 100, query: cycles | right after writes | 1.035 [0.972, 1.117] | 0.136 | 0.84 to 1.28 | 48 | 0.5 |
| an owner's 100 by time, query with proof: instructions | right after writes | 1.033 [1.029, 1.040] | 0.064 | 0.81 to 1.42 | 48 | 0.5 |
| an owner's 100 by time, query with proof: instructions | beside commits | 1.009 [1.005, 1.015] | 0.003 | 0.80 to 1.38 | 48 | 0.5 |
| an owner's 100, query: CPU of every thread | warm | 1.008 [0.909, 1.189] | 0.153 | 0.92 to 1.21 | 45, 3 dropped | 0.5 |
| an owner's 100 by time, query with proof: instructions | larger than memory | 1.005 [0.999, 1.012] | 0.013 | 0.79 to 1.37 | 48 | 0.5 |
| 100 keys, query: CPU of every thread | warm | 0.992 [0.921, 1.189] | 0.106 | 0.78 to 1.24 | 47, 1 dropped | 0.5 |
| an owner's 100, query with proof: instructions | larger than memory | 0.990 [0.976, 1.004] | 0.020 | 0.81 to 1.25 | 48 | 0.5 |
| an owner's 100 by time, query with proof: instructions | warm | 0.989 [0.982, 0.993] | 0.004 | 0.78 to 1.36 | 48 | 0.5 |
| an owner's 100, query with proof: CPU of every thread | warm | 0.985 [0.871, 1.170] | 0.166 | 0.93 to 1.04 | 48 | 0.5 |
| an owner's 100, query with proof: cycles | right after writes | 0.974 [0.888, 1.057] | 0.074 | 0.78 to 1.22 | 48 | 0.5 |
| an owner's 100, query with proof: instructions | right after writes | 0.954 [0.930, 0.975] | 0.073 | 0.81 to 1.23 | 48 | 0.5 |
| 100 keys, query with proof: cycles | cold | 0.940 [0.882, 1.032] | 0.106 | 0.87 to 1.08 | 24 | 0.5 |
| 100 keys, query: wall 99th percentile | beside commits | 0.930 [0.820, 1.031] | 0.176 | 0.83 to 1.03 | 96 | 0.5 |
| an absent key, query: CPU of every thread | warm | 0.928 [0.839, 1.369] | 0.107 | 0.69 to 1.28 | 45, 3 dropped | 0.5 |
| an owner's 100 by time, query with proof: cycles | right after writes | 0.922 [0.874, 0.975] | 0.118 | 0.72 to 1.12 | 48 | 0.5 |
| an owner's 100 by time, query with proof: wall median | warm | 0.905 [0.858, 0.961] | 0.080 | 0.75 to 1.24 | 48 | 0.5 |
| an owner's 100 by time, query with proof: wall median | beside commits | 0.899 [0.877, 0.994] | 0.052 | 0.74 to 1.15 | 48 | 0.5 |
| an owner's 100 by time, query with proof: cycles | warm | 0.888 [0.850, 0.937] | 0.097 | 0.74 to 1.16 | 48 | 0.5 |
| a range of 100, query with proof: cycles | cold | 0.888 [0.818, 1.016] | 0.120 | 0.80 to 1.01 | 24 | 0.5 |
| an owner's 100 by time, query with proof: cycles | beside commits | 0.877 [0.853, 0.909] | 0.057 | 0.70 to 1.18 | 48 | 0.5 |
| one document, query with proof: bytes read | larger than memory | 0.835 [0.772, 0.892] | 0.081 | 0.72 to 0.95 | 48 | 0.5 |
| an owner's 100, query: cycles | beside commits | 0.819 [0.791, 0.853] | 0.076 | 0.68 to 1.07 | 48 | 0.5 |
| an owner's 100, query: wall median | beside commits | 0.810 [0.782, 0.862] | 0.107 | 0.67 to 1.06 | 48 | 0.5 |
| an owner's 100, query: instructions | beside commits | 0.809 [0.801, 0.814] | 0.011 | 0.69 to 0.98 | 48 | 0.5 |
| an owner's 100, query: instructions | warm | 0.807 [0.799, 0.817] | 0.020 | 0.69 to 0.99 | 45, 3 dropped | 0.5 |
| one document, query with proof: whole block wall median | beside commits | 1.756 [1.585, 1.920] | 0.184 | 1.69 to 1.89 | 48 | 1.1 |
| one document, query: cycles | warm | 0.788 [0.753, 0.829] | 0.047 | 0.65 to 1.06 | 47, 1 dropped | 0.5 |
| an owner's 100 by time, query with proof: cycles | cold | 0.780 [0.730, 0.838] | 0.158 | 0.55 to 1.07 | 24 | 0.5 |
| 100 keys, query with proof: whole block wall median | beside commits | 1.706 [1.509, 1.906] | 0.094 | 1.54 to 2.03 | 96 | 1.1 |
| one document, query: instructions | warm | 0.773 [0.765, 0.783] | 0.019 | 0.64 to 0.96 | 47, 1 dropped | 0.5 |
| an owner's 100, query: cycles | larger than memory | 0.773 [0.706, 0.851] | 0.083 | 0.65 to 0.90 | 48 | 0.5 |
| 100 keys, query: instructions | warm | 0.773 [0.758, 0.781] | 0.030 | 0.65 to 0.97 | 47, 1 dropped | 0.5 |
| one document, query: wall 99th percentile | beside commits | 0.772 [0.680, 0.863] | 0.125 | 0.64 to 0.89 | 47, 1 dropped | 0.5 |
| 100 keys, query: cycles | larger than memory | 0.771 [0.710, 0.870] | 0.129 | 0.64 to 0.93 | 48 | 0.5 |
| 100 keys, query with proof: bytes read | larger than memory | 0.765 [0.718, 0.816] | 0.046 | 0.73 to 0.79 | 48 | 0.5 |
| 100 keys, query: cycles | beside commits | 0.764 [0.743, 0.788] | 0.040 | 0.65 to 0.96 | 96 | 0.5 |
| a range of 100, query with proof: whole block wall median | beside commits | 1.665 [1.454, 1.956] | 0.294 | 1.37 to 2.05 | 48 | 1.1 |
| 100 keys, query: wall median | beside commits | 0.750 [0.724, 0.785] | 0.038 | 0.64 to 0.96 | 96 | 0.5 |
| 100 keys, query: wall median | warm | 0.746 [0.710, 0.780] | 0.040 | 0.60 to 0.96 | 47, 1 dropped | 0.5 |
| an owner's 100 by time, query: commit wall median | beside commits | 1.635 [1.411, 1.907] | 0.170 | 1.42 to 2.01 | 48 | 1.1 |
| 100 keys, query: cycles | warm | 0.742 [0.708, 0.774] | 0.035 | 0.60 to 0.95 | 47, 1 dropped | 0.5 |
| 100 keys, query: whole block wall median | beside commits | 1.622 [1.402, 1.760] | 0.084 | 1.35 to 1.84 | 96 | 1.1 |
| an absent key, query with proof: whole block wall median | beside commits | 1.609 [1.404, 1.751] | 0.153 | 1.48 to 1.81 | 48 | 1.1 |
| a range of 100, query: whole block wall median | beside commits | 1.606 [1.336, 1.972] | 0.099 | 1.10 to 2.20 | 48 | 1.1 |
| an owner's 100, query: cycles | warm | 0.724 [0.696, 0.754] | 0.049 | 0.59 to 0.92 | 45, 3 dropped | 0.5 |
| an owner's 100, query with proof: cycles | larger than memory | 0.722 [0.661, 0.773] | 0.131 | 0.55 to 0.88 | 48 | 0.5 |
| an owner's 100, query: wall median | warm | 0.719 [0.672, 0.851] | 0.068 | 0.58 to 0.94 | 45, 3 dropped | 0.5 |
| an absent key, query: instructions | warm | 0.719 [0.710, 0.728] | 0.025 | 0.61 to 0.89 | 45, 3 dropped | 0.5 |
| an absent key, query with proof: instructions | right after writes | 0.711 [0.705, 0.716] | 0.008 | 0.62 to 0.84 | 48 | 0.5 |
| an owner's 100 by time, query: cycles | larger than memory | 0.708 [0.662, 0.774] | 0.120 | 0.59 to 0.79 | 48 | 0.5 |
| an owner's 100, query with proof: cycles | beside commits | 0.707 [0.674, 0.743] | 0.081 | 0.58 to 0.91 | 48 | 0.5 |
| one document, query: whole block wall median | beside commits | 1.552 [1.447, 1.643] | 0.101 | 1.50 to 1.58 | 47, 1 dropped | 1.1 |
| an owner's 100, query with proof: wall median | beside commits | 0.703 [0.654, 0.743] | 0.072 | 0.57 to 0.92 | 48 | 0.5 |
| 100 keys, query: instructions | beside commits | 0.697 [0.692, 0.703] | 0.024 | 0.58 to 0.87 | 96 | 0.5 |
| an owner's 100, query: whole block wall median | beside commits | 1.523 [1.318, 1.668] | 0.101 | 1.35 to 1.78 | 48 | 1.1 |
| an owner's 100 by time, query with proof: commit wall median | beside commits | 1.512 [1.331, 1.824] | 0.176 | 1.33 to 1.70 | 48 | 1.1 |
| one document, query: cycles | beside commits | 0.684 [0.667, 0.710] | 0.030 | 0.57 to 0.86 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: instructions | larger than memory | 0.681 [0.674, 0.693] | 0.015 | 0.60 to 0.80 | 48 | 0.5 |
| an absent key, query with proof: cycles | right after writes | 0.680 [0.646, 0.738] | 0.096 | 0.59 to 0.85 | 48 | 0.5 |
| an absent key, query: bytes read | larger than memory | 0.678 [0.633, 0.733] | 0.081 | 0.58 to 0.75 | 48 | 0.5 |
| one document, query: wall median | beside commits | 0.677 [0.658, 0.692] | 0.026 | 0.56 to 0.86 | 47, 1 dropped | 0.5 |
| a range of 100, query with proof: instructions | cold | 0.676 [0.665, 0.691] | 0.022 | 0.51 to 0.96 | 24 | 0.5 |
| an owner's 100, query with proof: whole block wall median | beside commits | 1.472 [1.258, 1.702] | 0.107 | 1.38 to 1.53 | 48 | 1.1 |
| an absent key, query: cycles | warm | 0.667 [0.642, 0.681] | 0.054 | 0.53 to 0.82 | 45, 3 dropped | 0.5 |
| an owner's 100, query with proof: instructions | warm | 0.644 [0.639, 0.650] | 0.015 | 0.53 to 0.81 | 48 | 0.5 |
| one document, query: wall median | warm | 0.643 [0.617, 0.675] | 0.046 | 0.53 to 0.86 | 47, 1 dropped | 0.5 |
| an owner's 100, query with proof: cycles | warm | 0.640 [0.618, 0.673] | 0.081 | 0.55 to 0.81 | 48 | 0.5 |
| 100 keys, query with proof: instructions | larger than memory | 0.639 [0.625, 0.649] | 0.018 | 0.52 to 0.82 | 48 | 0.5 |
| an owner's 100, query with proof: instructions | beside commits | 0.637 [0.632, 0.643] | 0.011 | 0.52 to 0.81 | 48 | 0.5 |
| 100 keys, query with proof: instructions | right after writes | 0.637 [0.628, 0.652] | 0.034 | 0.52 to 0.82 | 48 | 0.5 |
| 100 keys, query with proof: cycles | larger than memory | 0.633 [0.588, 0.675] | 0.072 | 0.61 to 0.69 | 48 | 0.5 |
| one document, query: instructions | beside commits | 0.616 [0.609, 0.620] | 0.006 | 0.52 to 0.75 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: instructions | warm | 0.612 [0.608, 0.619] | 0.005 | 0.54 to 0.72 | 48 | 0.5 |
| an absent key, query with proof: cycles | warm | 0.593 [0.544, 0.636] | 0.036 | 0.52 to 0.76 | 48 | 0.5 |
| an absent key, query with proof: instructions | beside commits | 0.579 [0.572, 0.585] | 0.005 | 0.51 to 0.68 | 48 | 0.5 |
| an absent key, query: instructions | beside commits | 0.573 [0.566, 0.579] | 0.005 | 0.48 to 0.69 | 48 | 0.5 |
| the state by time, aged: size on disk | warm | 1.241 [1.232, 1.256] | 0.000 | 1.21 to 1.28 | 47, 1 dropped | 1.1 |

### Not resolved, and void

| Row | State | Ratio [interval] | Floor | At the four counts of files | Groups | Bar |
| --- | --- | --- | --- | --- | --- | --- |
| a range of 100, query with proof: CPU of every thread ‡ | warm | 1.789 [1.178, 2.387] | 0.643 | 1.42 to 2.37 | 47, 1 dropped | 0.5 |
| a range of 100, query with proof: CPU of every thread † ‡ | right after writes | 0.895 [0.803, 1.040] | 0.245 | 0.74 to 1.10 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: CPU of every thread ‡ | warm | 0.890 [0.743, 1.134] | 0.224 | 0.69 to 1.10 | 48 | 0.5 |
| 100 keys, query with proof: CPU of every thread † ‡ | right after writes | 0.880 [0.808, 0.954] | 0.097 | 0.77 to 1.00 | 48 | 0.5 |
| 100 keys, query with proof: CPU of every thread | warm | 0.873 [0.810, 1.106] | 0.441 | 0.71 to 1.11 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: wall 99th percentile | beside commits | 0.826 [0.566, 1.450] | 0.207 | 0.41 to 1.40 | 48 | 0.5 |
| an owner's 100, query: wall 99th percentile | beside commits | 0.794 [0.728, 0.916] | 0.383 | 0.74 to 0.98 | 48 | 0.5 |
| an owner's 100, query with proof: wall 99th percentile | beside commits | 0.778 [0.628, 0.951] | 0.238 | 0.57 to 1.05 | 48 | 0.5 |
| one document, query: cycles | larger than memory | 0.731 [0.677, 0.838] | 0.199 | 0.62 to 0.83 | 48 | 0.5 |
| a range of 100, query with proof: wall 99th percentile | beside commits | 0.717 [0.514, 0.847] | 0.301 | 0.42 to 1.30 | 48 | 0.5 |
| 100 keys, query with proof: cycles | right after writes | 0.654 [0.610, 0.706] | 0.116 | 0.57 to 0.73 | 48 | 0.5 |
| 100 keys, query with proof: wall 99th percentile | beside commits | 0.648 [0.534, 0.713] | 0.158 | 0.55 to 0.74 | 96 | 0.5 |
| an owner's 100, query with proof: wall median | warm | 0.639 [0.568, 0.689] | 0.099 | 0.53 to 0.87 | 48 | 0.5 |
| a range of 100, query with proof: cycles | larger than memory | 0.639 [0.573, 0.707] | 0.147 | 0.54 to 0.82 | 48 | 0.5 |
| an owner's 100 by time, query with proof: cycles | larger than memory | 0.633 [0.573, 0.678] | 0.135 | 0.55 to 0.77 | 48 | 0.5 |
| an absent key, query: wall 99th percentile | beside commits | 0.620 [0.544, 0.680] | 0.207 | 0.43 to 0.97 | 48 | 0.5 |
| a range of 100, query with proof: cycles | right after writes | 0.555 [0.508, 0.607] | 0.162 | 0.50 to 0.70 | 47, 1 dropped | 0.5 |
| 100 keys, query with proof: cycles | warm | 0.552 [0.510, 0.597] | 0.121 | 0.47 to 0.65 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: wall median | warm | 0.551 [0.503, 0.595] | 0.026 | 0.47 to 0.73 | 48 | 0.5 |
| an absent key, query with proof: cycles | beside commits | 0.551 [0.533, 0.561] | 0.045 | 0.49 to 0.65 | 48 | 0.5 |
| an absent key, query with proof: bytes read | larger than memory | 0.549 [0.508, 0.613] | 0.108 | 0.42 to 0.61 | 48 | 0.5 |
| an absent key, query: cycles | larger than memory | 0.547 [0.493, 0.593] | 0.109 | 0.45 to 0.68 | 48 | 0.5 |
| an absent key, query: wall median | warm | 0.545 [0.526, 0.563] | 0.050 | 0.42 to 0.67 | 45, 3 dropped | 0.5 |
| an absent key, query with proof: wall median | beside commits | 0.541 [0.525, 0.554] | 0.036 | 0.47 to 0.64 | 48 | 0.5 |
| an absent key, query: cycles | beside commits | 0.535 [0.524, 0.556] | 0.052 | 0.43 to 0.69 | 48 | 0.5 |
| 100 keys, query with proof: wall median | warm | 0.534 [0.487, 0.657] | 0.115 | 0.45 to 0.67 | 47, 1 dropped | 0.5 |
| an absent key, query: wall median | beside commits | 0.533 [0.522, 0.549] | 0.045 | 0.42 to 0.67 | 48 | 0.5 |
| 100 keys, query with proof: wall median | beside commits | 0.508 [0.471, 0.525] | 0.058 | 0.44 to 0.61 | 96 | 0.5 |
| a range of 100, query with proof: cycles | beside commits | 0.505 [0.487, 0.517] | 0.046 | 0.41 to 0.68 | 48 | 0.5 |
| 100 keys, query with proof: instructions | warm | 0.504 [0.498, 0.512] | 0.013 | 0.42 to 0.64 | 47, 1 dropped | 0.5 |
| 100 keys, query with proof: cycles | beside commits | 0.503 [0.473, 0.517] | 0.053 | 0.44 to 0.59 | 96 | 0.5 |
| a range of 100, query with proof: cycles | warm | 0.483 [0.462, 0.509] | 0.097 | 0.38 to 0.67 | 47, 1 dropped | 0.5 |
| an absent key, query with proof: cycles | larger than memory | 0.404 [0.369, 0.450] | 0.184 | 0.36 to 0.44 | 48 | 0.5 |

‡ Missed as sat, and [not resolved](#idle-turns-in-the-cpu-of-every-thread) since LigninDB's CPU has idle turns in it, whose share is not known well enough. Each cell is the ratio with its interval, the floor and the verdict that they would give; only the first was measured:

| Row | State | As sat | By the high reckoning | By the middle one |
| --- | --- | --- | --- | --- |
| a range of 100, query with proof | warm | 1.789 [1.178, 2.387], 0.643: missed | 0.471 [0.453, 0.499], 0.096: met | 0.521 [0.493, 0.592], 0.155: not resolved |
| a range of 100, query with proof † | right after writes | 0.895 [0.803, 1.040], 0.245: missed | 0.538 [0.497, 0.599], 0.114: not resolved | 0.615 [0.554, 0.700], 0.126: not resolved |
| an absent key, query with proof | warm | 0.890 [0.743, 1.134], 0.224: missed | 0.598 [0.537, 0.635], 0.048: not resolved | 0.631 [0.565, 0.684], 0.103: not resolved |
| 100 keys, query with proof † | right after writes | 0.880 [0.808, 0.954], 0.097: missed | 0.654 [0.611, 0.709], 0.114: not resolved | 0.697 [0.637, 0.749], 0.136: missed |

A control drifted by more than 0.03 in these, so they say nothing:

| Row | State | Ratio [interval] | Floor | At the four counts of files | Groups | Bar |
| --- | --- | --- | --- | --- | --- | --- |
| an absent key, query: CPU of every thread † | right after writes | 1.565 [1.358, 1.820] | 0.115 | 1.30 to 1.82 | 47, 1 dropped | 0.5 |
| an owner's 100 by time, query with proof: wall 99th percentile | beside commits | 1.164 [0.968, 1.476] | 0.534 | 0.78 to 1.68 | 48 | 0.5 |
| one document, query with proof: cycles | larger than memory | 0.523 [0.488, 0.575] | 0.187 | 0.48 to 0.60 | 48 | 0.272 |
| an owner's 100 by time, query: cycles | cold | 0.906 [0.831, 0.962] | 0.173 | 0.70 to 1.27 | 24 | 0.5 |
| an absent key, query: whole block wall median | beside commits | 1.668 [1.493, 1.807] | 0.153 | 1.50 to 1.75 | 48 | 1.1 |

### Met

| Row | State | Ratio [interval] | Floor | At the four counts of files | Groups | Bar |
| --- | --- | --- | --- | --- | --- | --- |
| a range of 100, query with proof: wall median | beside commits | 0.497 [0.481, 0.508] | 0.025 | 0.40 to 0.68 | 48 | 0.5 |
| 100 keys, query with proof: instructions | beside commits | 0.482 [0.476, 0.489] | 0.010 | 0.40 to 0.63 | 96 | 0.5 |
| a range of 100, query with proof: wall median | warm | 0.457 [0.432, 0.491] | 0.092 | 0.36 to 0.64 | 47, 1 dropped | 0.5 |
| a range of 100, query with proof: instructions | right after writes | 0.415 [0.412, 0.418] | 0.006 | 0.32 to 0.59 | 47, 1 dropped | 0.5 |
| a range of 100, query with proof: instructions | larger than memory | 0.406 [0.403, 0.410] | 0.013 | 0.31 to 0.57 | 48 | 0.5 |
| the reference state, aged: size on disk | warm | 0.876 [0.867, 0.883] | 0.000 | 0.85 to 0.90 | 47, 1 dropped | 1.1 |
| a range of 100, query with proof: instructions | beside commits | 0.394 [0.391, 0.397] | 0.006 | 0.30 to 0.56 | 48 | 0.5 |
| a range of 100, query with proof: instructions | warm | 0.393 [0.391, 0.396] | 0.008 | 0.30 to 0.56 | 47, 1 dropped | 0.5 |
| one document, query with proof: commit wall median | beside commits | 0.548 [0.474, 0.649] | 0.320 | 0.44 to 0.62 | 48 | 1.1 |
| an absent key, query: commit wall median | beside commits | 0.471 [0.396, 0.538] | 0.259 | 0.39 to 0.54 | 48 | 1.1 |
| an owner's 100, query with proof: commit wall median | beside commits | 0.467 [0.383, 0.518] | 0.132 | 0.43 to 0.55 | 48 | 1.1 |
| 100 keys, query with proof: commit wall median | beside commits | 0.459 [0.403, 0.504] | 0.112 | 0.40 to 0.50 | 96 | 1.1 |
| a range of 100, query with proof: commit wall median | beside commits | 0.455 [0.358, 0.592] | 0.280 | 0.31 to 0.64 | 48 | 1.1 |
| one document, query: commit wall median | beside commits | 0.453 [0.387, 0.517] | 0.171 | 0.39 to 0.56 | 47, 1 dropped | 1.1 |
| an owner's 100, query: commit wall median | beside commits | 0.427 [0.356, 0.459] | 0.099 | 0.38 to 0.53 | 48 | 1.1 |
| 100 keys, query: commit wall median | beside commits | 0.427 [0.376, 0.474] | 0.148 | 0.32 to 0.51 | 96 | 1.1 |
| an absent key, query with proof: commit wall median | beside commits | 0.413 [0.365, 0.487] | 0.306 | 0.34 to 0.48 | 48 | 1.1 |
| a range of 100, query: commit wall median | beside commits | 0.411 [0.348, 0.519] | 0.183 | 0.33 to 0.52 | 48 | 1.1 |

## The writes, scored

Sat on 24 December 2026 from 14:50 to 22:33 UTC on the machine of the queries, with the same engine, on the rule of [When a block begins](#when-a-block-begins). The bar of every row is 1.10. **41 rows are missed, 8 not resolved, none void and 31 met; 30 have no verdict, since an engine did not hold the pace.** The times stand in no table: the load was 80 to 230 on 32 threads through the evening. The CPU of every thread has [idle turns of LigninDB](#idle-turns-in-the-cpu-of-every-thread) in it, 2.8 to 14.8% of its CPU by the high reckoning, and no verdict here hangs on them.

- **The state by time** was not held at 250 ms: 11.0% of LigninDB's blocks began late and 3.3% of RocksDB's. The same steps back to back have their verdicts.
- **The state larger than memory** was held in the updates alone. RocksDB began 6.5% of the creates and 10.1% of the deletes late, LigninDB 2.4% and 5.1%. Its control with 4 GiB read about as much from storage, 149 to 184 KB a transition on RocksDB and 223 to 296 on LigninDB, though neither engine came near that limit. So the reads of storage are the machine's shortage and not the limit's, as in the baseline. The instructions of all three stand, create and delete too, though the rule gives those no verdict. **Times are not shown on this machine** for this state, for the reason of the control.
- **The physical bytes of the state by time** contain the end of every turn. LigninDB by itself, not scored, wrote 277 KB a step over 36,000 steps in one go, 282 on the state as loaded, and 365 cut into turns of 600 steps with the wait for the background work behind each. In the sittings it wrote 371 back to back and 386 on the schedule, and RocksDB 73 and 74. So the bytes of this state in the sittings above are no measure of a run in one go.
- **In one go**, 6 groups of 36,000 steps back to back with one counted wait at the end of each turn, LigninDB wrote 3.01 times RocksDB's bytes [2.87, 3.17], 220 KB a step against 73: **missed**. RocksDB's **73 KB [68 to 77 over its 12 turns] is what later cards hold the bytes of this state against.** The time a step took stands beside each figure, apply and commit without the waits, since LigninDB writes back by time. The first row is the sitting of the verdict and the last two are the sittings of the tables below. The three between them are not scored: each is one run of one engine by itself (`lignin-bench turns`, the same 36,000 steps), made to find what moves LigninDB's bytes:

| State by time | RocksDB: KB a step, ms a step | LigninDB: KB a step, ms a step |
| --- | --- | --- |
| 6 groups of 36,000 steps in one go | 73 at 0.95 (68 to 77 at 0.53 to 1.23) | 220 at 3.33 (203 to 241 at 1.61 to 5.42) |
| one engine alone, 36,000 steps in one go | 71 at 0.77 | 277 at 5.41 |
| the same on the state as loaded | not sat | 282 at 5.58 |
| the same in 60 turns of 600 steps, a wait behind each | not sat | 365 at 5.21 |
| turns of 600 steps, back to back | 73 at 1.46 | 371 at 5.66 |
| turns of 600 steps, one block every 250 ms | 74 at 2.14 | 386 at 5.04 |

  In the first row LigninDB's bytes rise with the time a step takes (the correlation over its 12 turns is 0.97) and RocksDB's do not. The time is not all of it: 241 and 277 KB were written at the same 5.4 ms. An earlier measurement with another driver gave 83 KB for RocksDB and 193 for LigninDB; what makes the difference is not known.

### Writes missed

| Row | Sitting | Ratio [interval] | Floor | Groups |
| --- | --- | --- | --- | --- |
| step: CPU of every thread | by time, back to back | 5.078 [4.677, 5.496] | 0.202 | 96 |
| step: physical bytes | by time, back to back | 5.057 [3.888, 6.849] | 1.091 | 96 |
| delete: CPU of every thread | paced, 250 ms | 3.837 [3.375, 4.301] | 0.258 | 47, 1 dropped |
| update: CPU of every thread | paced, 250 ms | 3.707 [3.243, 4.169] | 0.287 | 47, 1 dropped |
| create: CPU of every thread | paced, 250 ms | 3.653 [3.364, 3.960] | 0.253 | 96 |
| step: cycles | by time, back to back | 3.126 [3.010, 3.235] | 0.049 | 96 |
| update: CPU of every thread | larger than memory, 500 ms | 2.688 [2.229, 3.164] | 0.344 | 24 |
| step: whole block cycles | by time, back to back | 2.672 [2.580, 2.722] | 0.045 | 96 |
| step: instructions | by time, back to back | 2.599 [2.557, 2.735] | 0.006 | 96 |
| step: whole block instructions | by time, back to back | 2.545 [2.499, 2.653] | 0.004 | 96 |
| delete: CPU of every thread | back to back | 2.358 [2.033, 2.696] | 0.269 | 48 |
| step: commit instructions | by time, back to back | 2.227 [2.203, 2.251] | 0.023 | 96 |
| create: CPU of every thread | back to back | 2.220 [1.999, 2.461] | 0.339 | 96 |
| update: CPU of every thread | back to back | 2.165 [1.845, 2.525] | 0.553 | 48 |
| delete: cycles | back to back | 2.042 [1.967, 2.132] | 0.052 | 48 |
| create: cycles | back to back | 1.900 [1.867, 1.955] | 0.061 | 96 |
| delete: cycles | paced, 250 ms | 1.844 [1.771, 1.874] | 0.051 | 47, 1 dropped |
| update: cycles | back to back | 1.731 [1.700, 1.777] | 0.089 | 48 |
| create: cycles | paced, 250 ms | 1.725 [1.689, 1.756] | 0.035 | 96 |
| delete: instructions | paced, 250 ms | 1.682 [1.655, 1.751] | 0.009 | 47, 1 dropped |
| delete: whole block cycles | back to back | 1.679 [1.608, 1.739] | 0.058 | 48 |
| delete: instructions | back to back | 1.679 [1.654, 1.764] | 0.007 | 48 |
| create: instructions | paced, 250 ms | 1.643 [1.622, 1.696] | 0.005 | 96 |
| create: instructions | back to back | 1.640 [1.614, 1.696] | 0.007 | 96 |
| create: whole block cycles | back to back | 1.573 [1.535, 1.611] | 0.057 | 96 |
| delete: whole block cycles | paced, 250 ms | 1.528 [1.490, 1.556] | 0.049 | 47, 1 dropped |
| update: cycles | paced, 250 ms | 1.523 [1.489, 1.543] | 0.076 | 47, 1 dropped |
| delete: whole block instructions | back to back | 1.463 [1.433, 1.513] | 0.002 | 48 |
| delete: whole block instructions | paced, 250 ms | 1.460 [1.434, 1.504] | 0.004 | 47, 1 dropped |
| update: instructions | paced, 250 ms | 1.451 [1.407, 1.479] | 0.005 | 47, 1 dropped |
| update: whole block cycles | back to back | 1.447 [1.413, 1.483] | 0.100 | 48 |
| create: whole block cycles | paced, 250 ms | 1.443 [1.421, 1.479] | 0.036 | 96 |
| update: instructions | back to back | 1.435 [1.406, 1.481] | 0.005 | 48 |
| update: instructions | larger than memory, 500 ms | 1.430 [1.391, 1.486] | 0.014 | 24 |
| create: whole block instructions | paced, 250 ms | 1.430 [1.410, 1.463] | 0.004 | 96 |
| create: whole block instructions | back to back | 1.423 [1.405, 1.470] | 0.004 | 96 |
| update: whole block cycles | paced, 250 ms | 1.290 [1.271, 1.324] | 0.079 | 47, 1 dropped |
| update: whole block instructions | paced, 250 ms | 1.267 [1.230, 1.281] | 0.004 | 47, 1 dropped |
| update: whole block instructions | back to back | 1.254 [1.233, 1.280] | 0.006 | 48 |
| step: size on disk | by time, back to back | 1.246 [1.239, 1.252] | 0.012 | 96 |
| update: whole block instructions | larger than memory, 500 ms | 1.243 [1.220, 1.280] | 0.009 | 24 |

### Writes not resolved

| Row | Sitting | Ratio [interval] | Floor | Groups |
| --- | --- | --- | --- | --- |
| update: cycles | larger than memory, 500 ms | 1.007 [0.962, 1.054] | 0.054 | 24 |
| update: physical bytes | larger than memory, 500 ms | 0.651 [0.401, 1.261] | 2.148 | 24 |
| update: physical bytes | paced, 250 ms | 0.614 [0.398, 1.064] | 1.846 | 47, 1 dropped |
| create: physical bytes | back to back | 0.564 [0.419, 0.804] | 1.366 | 96 |
| create: physical bytes | paced, 250 ms | 0.563 [0.417, 0.804] | 1.366 | 96 |
| update: physical bytes | back to back | 0.535 [0.340, 0.956] | 2.691 | 48 |
| delete: physical bytes | back to back | 0.527 [0.340, 0.888] | 1.623 | 48 |
| delete: physical bytes | paced, 250 ms | 0.512 [0.334, 0.863] | 1.638 | 47, 1 dropped |

### Writes met

| Row | Sitting | Ratio [interval] | Floor | Groups |
| --- | --- | --- | --- | --- |
| step: commit cycles | by time, back to back | 0.984 [0.964, 1.014] | 0.049 | 96 |
| update: size on disk | back to back | 0.944 [0.935, 0.952] | 0.010 | 48 |
| create: size on disk | back to back | 0.942 [0.935, 0.947] | 0.011 | 96 |
| update: size on disk | paced, 250 ms | 0.940 [0.928, 0.951] | 0.010 | 47, 1 dropped |
| create: size on disk | paced, 250 ms | 0.939 [0.933, 0.946] | 0.011 | 96 |
| update: whole block cycles | larger than memory, 500 ms | 0.934 [0.894, 0.963] | 0.069 | 24 |
| update: size on disk | larger than memory, 500 ms | 0.917 [0.904, 0.929] | 0.011 | 24 |
| delete: size on disk | back to back | 0.914 [0.902, 0.922] | 0.010 | 48 |
| delete: size on disk | paced, 250 ms | 0.912 [0.902, 0.920] | 0.010 | 47, 1 dropped |
| update: commit cycles | back to back | 0.504 [0.486, 0.525] | 0.118 | 48 |
| create: commit cycles | back to back | 0.495 [0.484, 0.509] | 0.060 | 96 |
| delete: commit cycles | back to back | 0.460 [0.444, 0.489] | 0.070 | 48 |
| update: commit cycles | paced, 250 ms | 0.444 [0.432, 0.462] | 0.120 | 47, 1 dropped |
| create: commit cycles | paced, 250 ms | 0.444 [0.438, 0.455] | 0.051 | 96 |
| delete: commit cycles | paced, 250 ms | 0.414 [0.397, 0.440] | 0.082 | 47, 1 dropped |
| update: commit cycles | larger than memory, 500 ms | 0.387 [0.368, 0.412] | 0.106 | 24 |
| create: commit instructions | back to back | 0.371 [0.368, 0.375] | 0.036 | 96 |
| create: commit instructions | paced, 250 ms | 0.367 [0.362, 0.372] | 0.037 | 96 |
| update: commit instructions | back to back | 0.335 [0.330, 0.341] | 0.034 | 48 |
| update: commit instructions | paced, 250 ms | 0.330 [0.326, 0.335] | 0.025 | 47, 1 dropped |
| update: commit instructions | larger than memory, 500 ms | 0.324 [0.318, 0.334] | 0.054 | 24 |
| delete: commit instructions | back to back | 0.315 [0.312, 0.321] | 0.036 | 48 |
| delete: commit instructions | paced, 250 ms | 0.308 [0.303, 0.313] | 0.040 | 47, 1 dropped |
| create: bytes logged | back to back | 0.131 [0.129, 0.133] | 0.077 | 96 |
| create: bytes logged | paced, 250 ms | 0.130 [0.129, 0.132] | 0.076 | 96 |
| update: bytes logged | paced, 250 ms | 0.119 [0.116, 0.122] | 0.078 | 47, 1 dropped |
| update: bytes logged | larger than memory, 500 ms | 0.119 [0.115, 0.124] | 0.154 | 24 |
| update: bytes logged | back to back | 0.119 [0.116, 0.122] | 0.140 | 48 |
| step: bytes logged | by time, back to back | 0.112 [0.110, 0.113] | 0.069 | 96 |
| delete: bytes logged | back to back | 0.083 [0.079, 0.086] | 0.140 | 48 |
| delete: bytes logged | paced, 250 ms | 0.081 [0.078, 0.084] | 0.165 | 47, 1 dropped |

### Writes without a verdict

| Row | Sitting | Ratio [interval] | Floor | Groups |
| --- | --- | --- | --- | --- |
| step: CPU of every thread | by time, paced, 250 ms | 5.269 [4.892, 5.657] | 0.196 | 95, 1 dropped |
| step: physical bytes | by time, paced, 250 ms | 5.233 [3.997, 7.168] | 1.527 | 95, 1 dropped |
| delete: CPU of every thread | larger than memory, 500 ms | 2.826 [2.372, 3.363] | 0.382 | 24 |
| step: cycles | by time, paced, 250 ms | 2.687 [2.636, 2.727] | 0.044 | 95, 1 dropped |
| step: instructions | by time, paced, 250 ms | 2.647 [2.562, 2.729] | 0.005 | 95, 1 dropped |
| step: whole block instructions | by time, paced, 250 ms | 2.597 [2.516, 2.645] | 0.003 | 95, 1 dropped |
| step: whole block cycles | by time, paced, 250 ms | 2.345 [2.296, 2.397] | 0.041 | 95, 1 dropped |
| step: commit instructions | by time, paced, 250 ms | 2.221 [2.204, 2.240] | 0.020 | 95, 1 dropped |
| create: CPU of every thread | larger than memory, 500 ms | 2.098 [1.761, 2.481] | 0.383 | 24 |
| delete: instructions | larger than memory, 500 ms | 1.677 [1.602, 1.763] | 0.010 | 24 |
| create: instructions | larger than memory, 500 ms | 1.633 [1.575, 1.718] | 0.011 | 24 |
| delete: whole block instructions | larger than memory, 500 ms | 1.443 [1.403, 1.504] | 0.007 | 24 |
| create: whole block instructions | larger than memory, 500 ms | 1.414 [1.381, 1.473] | 0.008 | 24 |
| step: size on disk | by time, paced, 250 ms | 1.251 [1.245, 1.259] | 0.012 | 95, 1 dropped |
| delete: cycles | larger than memory, 500 ms | 1.217 [1.060, 1.320] | 0.122 | 24 |
| create: cycles | larger than memory, 500 ms | 1.151 [1.069, 1.224] | 0.197 | 24 |
| delete: whole block cycles | larger than memory, 500 ms | 1.101 [0.968, 1.193] | 0.110 | 24 |
| create: whole block cycles | larger than memory, 500 ms | 1.061 [0.983, 1.099] | 0.166 | 24 |
| step: commit cycles | by time, paced, 250 ms | 0.942 [0.916, 0.957] | 0.086 | 95, 1 dropped |
| create: size on disk | larger than memory, 500 ms | 0.916 [0.904, 0.932] | 0.013 | 24 |
| delete: size on disk | larger than memory, 500 ms | 0.896 [0.881, 0.908] | 0.012 | 24 |
| create: physical bytes | larger than memory, 500 ms | 0.555 [0.319, 1.286] | 1.242 | 24 |
| delete: physical bytes | larger than memory, 500 ms | 0.487 [0.278, 1.046] | 1.682 | 24 |
| create: commit cycles | larger than memory, 500 ms | 0.395 [0.388, 0.419] | 0.115 | 24 |
| delete: commit cycles | larger than memory, 500 ms | 0.364 [0.352, 0.388] | 0.104 | 24 |
| create: commit instructions | larger than memory, 500 ms | 0.364 [0.355, 0.369] | 0.047 | 24 |
| delete: commit instructions | larger than memory, 500 ms | 0.305 [0.298, 0.310] | 0.034 | 24 |
| create: bytes logged | larger than memory, 500 ms | 0.133 [0.129, 0.136] | 0.104 | 24 |
| step: bytes logged | by time, paced, 250 ms | 0.112 [0.111, 0.113] | 0.048 | 95, 1 dropped |
| delete: bytes logged | larger than memory, 500 ms | 0.083 [0.080, 0.087] | 0.150 | 24 |

## The whole runs, scored

Three runs of both engines each, from 24 December 2026, 17:30 UTC, to 25 December, 10:31 UTC, by the rule of [The rows of whole runs](#the-rows-of-whole-runs). **7 rows are missed, 9 not resolved and 14 met; the 9 of the paced phases have no verdict**, since in each of them LigninDB began more than one block in twenty late in at least one run. The physical bytes of the reference state are scored here, with one wait for the background work at the end of a phase.

- **One run was lost and made again.** The counters of the third run on disk were ended by a signal from outside, about three hours into it. It gave no figure, and none was taken from it.
- **LigninDB's bytes differ between the two series, and RocksDB's hardly.** Back to back on disk it wrote 24, 19 and 30 KB a create, update and delete, and 36, 32 and 31 KB where a block began every 250 ms, against RocksDB's 67, 58 and 61 KB and 66, 54 and 58 KB. The second series was on tmpfs besides, so this does not show which of the two makes the difference. A create, update and delete took LigninDB 2.2 to 4.9 ms on disk and 1.4 to 5.4 in the paced runs, and RocksDB 0.7 to 2.9 and 0.8 to 1.9.
- **A load over the index by time** costs LigninDB three times RocksDB's bytes, where over the reference state it costs a third: 138, 142 and 168 KB a document at 6.0, 6.0 and 10.1 ms, against 50 at 0.6 to 1.8, and 16 KB at 1.8 to 3.2 ms against 49 at 0.6 to 1.6.

| Row (RocksDB / LigninDB) | Runs | Ratio [interval] | Floor | Bar | Verdict |
| --- | --- | --- | --- | --- | --- |
| cold point get: bytes read (52,360 / 226,304) | reference, disk | 4.322 [2.080, 6.565] | 0.456 | 0.5 | missed |
| load: instructions (2,522,384 / 7,993,825) | by time, disk | 3.169 [3.129, 3.209] | 0.007 | 1.1 | missed |
| load: physical bytes (49,972 / 149,352) | by time, disk | 2.989 [2.175, 3.802] | 0.216 | 1.1 | missed |
| cold point proof: bytes read (125,372 / 362,598) | reference, disk | 2.891 [1.730, 4.053] | 0.332 | 0.5 | missed |
| cold 100 references: bytes read (3,161,156 / 7,934,532) | reference, disk | 2.510 [2.476, 2.544] | 0.023 | 0.5 | missed |
| load: instructions (2,181,202 / 3,757,528) | reference, disk | 1.723 [1.717, 1.729] | 0.002 | 1.1 | missed |
| size, flushed (1,303,803,642 / 1,786,519,790) | by time, disk | 1.370 [1.327, 1.414] | 0.012 | 1.1 | missed |
| load: cycles (2,234,886 / 8,817,453) | by time, disk | 4.125 [1.488, 6.761] | 0.589 | 1.1 | not resolved |
| load: whole block cycles (2,910,641,326,296 / 10,035,852,134,930) | by time, disk | 3.579 [1.461, 5.698] | 0.536 | 1.1 | not resolved |
| checkpoint: instructions (509,671 / 1,111,249) | reference, disk | 2.181 [1.318, 3.044] | 0.339 | 1.1 | not resolved |
| load: cycles (2,296,337 / 4,106,154) | reference, disk | 1.865 [0.806, 2.925] | 0.729 | 1.1 | not resolved |
| load: commit cycles (13,515,111 / 24,367,985) | by time, disk | 1.834 [1.114, 2.554] | 0.370 | 1.1 | not resolved |
| load: whole block cycles (2,986,787,050,812 / 4,478,039,780,347) | reference, disk | 1.565 [0.663, 2.467] | 0.711 | 1.1 | not resolved |
| size, right after the load (1,389,739,080 / 1,786,519,790) | by time, disk | 1.290 [1.062, 1.519] | 0.147 | 1.1 | not resolved |
| reopen: instructions (79,163,964 / 79,003,542) | reference, disk | 0.997 [0.831, 1.163] | 0.186 | 1.1 | not resolved |
| load: commit cycles (13,809,003 / 7,437,722) | reference, disk | 0.567 [0.185, 0.949] | 0.745 | 1.1 | not resolved |
| update: size at its end (1,284,945,186 / 1,258,298,295) | reference, disk | 0.979 [0.975, 0.984] | 0.008 | 1.1 | met |
| create: size at its end (1,301,872,291 / 1,253,571,709) | reference, disk | 0.963 [0.934, 0.992] | 0.034 | 1.1 | met |
| size, flushed (1,025,919,049 / 974,233,466) | reference, disk | 0.950 [0.945, 0.954] | 0.009 | 1.1 | met |
| size, right after the load (1,026,274,529 / 974,233,466) | reference, disk | 0.949 [0.945, 0.954] | 0.009 | 1.1 | met |
| delete: size at its end (1,236,755,694 / 1,091,330,344) | reference, disk | 0.883 [0.839, 0.926] | 0.028 | 1.1 | met |
| delete: physical bytes (60,938 / 30,091) | reference, disk | 0.494 [0.422, 0.565] | 0.116 | 1.1 | met |
| create: physical bytes (67,070 / 23,752) | reference, disk | 0.354 [0.237, 0.470] | 0.329 | 1.1 | met |
| update: physical bytes (57,840 / 19,142) | reference, disk | 0.331 [0.276, 0.386] | 0.127 | 1.1 | met |
| load: physical bytes (49,029 / 15,843) | reference, disk | 0.323 [0.310, 0.336] | 0.033 | 1.1 | met |
| load: bytes logged (20,715 / 4,615) | by time, disk | 0.223 [0.222, 0.224] | 0.003 | 1.1 | met |
| load: bytes logged (20,995 / 2,733) | reference, disk | 0.130 [0.129, 0.131] | 0.007 | 1.1 | met |
| create: bytes logged (22,828 / 2,948) | reference, disk | 0.129 [0.120, 0.138] | 0.052 | 1.1 | met |
| update: bytes logged (21,004 / 2,325) | reference, disk | 0.111 [0.106, 0.116] | 0.035 | 1.1 | met |
| delete: bytes logged (22,022 / 1,727) | reference, disk | 0.078 [0.075, 0.081] | 0.028 | 1.1 | met |
| create: size at its end (1,128,143,908 / 1,115,091,183) | reference, tmpfs, paced | 0.988 [0.985, 0.991] | 0.002 | 1.1 | no verdict |
| update: size at its end (1,196,201,399 / 1,109,262,791) | reference, tmpfs, paced | 0.927 [0.918, 0.936] | 0.007 | 1.1 | no verdict |
| delete: size at its end (1,221,453,592 / 1,028,395,088) | reference, tmpfs, paced | 0.842 [0.836, 0.848] | 0.005 | 1.1 | no verdict |
| update: physical bytes (53,722 / 32,309) | reference, tmpfs, paced | 0.601 [0.574, 0.629] | 0.037 | 1.1 | no verdict |
| create: physical bytes (65,957 / 35,662) | reference, tmpfs, paced | 0.541 [0.530, 0.551] | 0.015 | 1.1 | no verdict |
| delete: physical bytes (58,426 / 30,733) | reference, tmpfs, paced | 0.526 [0.517, 0.535] | 0.012 | 1.1 | no verdict |
| create: bytes logged (22,699 / 2,983) | reference, tmpfs, paced | 0.131 [0.131, 0.132] | 0.005 | 1.1 | no verdict |
| update: bytes logged (20,815 / 2,480) | reference, tmpfs, paced | 0.119 [0.119, 0.119] | 0.001 | 1.1 | no verdict |
| delete: bytes logged (21,896 / 1,757) | reference, tmpfs, paced | 0.080 [0.080, 0.080] | 0.002 | 1.1 | no verdict |

## What a filter in RocksDB would change

GroveDB sets no filter in RocksDB, so the rows of this card are against RocksDB without one. The sittings below are not scored. RocksDB had a **Bloom filter of 10 bits a key**, over whole keys, one for a table file (not the block-based one, not partitioned), on the column family of the nodes (`default`) alone and not on `aux`, `roots` and `meta`. The filter blocks were not put into the block cache (`cache_index_and_filter_blocks` is off, as RocksDB has it by default), so an open table holds them in memory. **They take 3.0 MiB on the reference state and 6.0 MiB on the state by time**, 10.0 bits for each of 2.5 and 5.0 million nodes, by the properties of the table files as the ageing left them. That memory is RocksDB's own and under the same limit of the process as everything else: at the middle of its turns the process held 2 to 3 MiB more of its own than without the filter, of some 315. No row makes the engines hold the same amount, only the same limit. So against a comparison at equal memory the filtered figures favour RocksDB by those 3 and 6 MiB. Nothing else differed. Both states were loaded and aged with the filter, 2,000,000 steps each, and end on the root hashes of the scored ones.

The owner's 100 by time was sat on the state by time, all others on the reference state, both aged. Each cell is a query and then the same with a proof. The last two columns are of RocksDB alone, both of its databases in one sitting.

| | LigninDB over RocksDB with the filter: warm, instructions | cold, bytes read | RocksDB with the filter over without: warm, instructions | cold, bytes read |
| --- | --- | --- | --- | --- |
| one document (reference) | 1.02 / 0.76 | 8.58 / 2.58 | 0.75 / 0.84 | 0.58 / 0.97 |
| an absent key (reference) | 1.18 / 0.75 | 12.96 / 2.18 | 0.61 / 0.82 | 0.36 / 0.98 |
| 100 keys (reference) | 1.04 / 0.67 | 9.19 / 1.54 | 0.75 / 0.75 | 0.34 / 0.94 |
| a range of 100 (reference) | 1.22 / 0.64 | 5.76 / 3.36 | 0.99 / 0.61 | 0.97 / 1.00 |
| an owner's 100 (reference) | 1.05 / 0.88 | 8.66 / 8.14 | 0.76 / 0.73 | 0.36 / 0.37 |
| an owner's 100 by time (by time) | 1.63 / 1.60 | 2.87 / 4.81 | 0.88 / 0.62 | 0.66 / 0.34 |
| one document, right after writes (reference) | 1.87 / 0.90 | | 0.75 / 0.85 | |

- **With the filter RocksDB's reads hardly depend on level 0 any more**, since a file that does not hold a key is not searched. A range without a proof gains nothing, and its proof does.
- **A transition does not pay for it.** Over 24 groups of 600 steps on the reference state it took 0.91 times the instructions with the filter, a whole block 0.92 times, and the same bytes logged. The databases differ by less than their compactions do: 1,030,610,862 bytes with the filter and 1,056,227,592 without, after the same steps.
- **LigninDB's cold bytes move between sittings.** For the proof of one document they were 332 KB in the scored sitting and 379 here, for the same documents over copies of the same database, while RocksDB without the filter read 152 KB in both of its sittings. The interval of the scored row, 4%, does not hold that. The [rule](#how-a-row-is-judged) for such rows follows from it. So the effect of the filter is to be taken from the last two columns, and not from two ratios to LigninDB.
- The times of these sittings were taken beside a run on disk for the most part, and are not given.

## The baseline

The quick card of 23 December 2026, 11:32 to 23:25 UTC, on a shared Linux machine of 32 threads (x86-64): the engine of `f91ba8b9`, with the state and the numbers of turns given above. LigninDB over RocksDB; where a row gives two numbers in brackets, they are RocksDB's and LigninDB's.

**Its warm reads are of RocksDB near its worst.** The state had been loaded and flushed and was not written to again, and level 0 held **3 files** throughout (`files[3 0 0 0 0 4 14]` in the log of the load), the most it holds before a compaction. So the ratios of the point get, the point proof and 100 references, warm, flatter LigninDB. They are left as they were measured. How many files there were during the cold reads of the whole runs was not recorded. The phases of writes went through all the counts.

**Its paced phases do not treat the engines alike.** `pace=block` holds the next block back until LigninDB's write-back has had a turn, and does nothing of the kind for RocksDB. So in the paced phases and in those of the state larger than memory, the cycles and the CPU of the writes are no verdict; their instructions are, and stand beside those of the phases back to back. The card was left on that rule because the measurements of November were made by it.

**Its CPU of every thread counts too little for RocksDB**, by an amount that nobody measured. The harness then ended a phase's CPU at the last look, one in 20 ms, that found a flush or a compaction at work, and left out what such a job still did up to the next look. For LigninDB a look that found work done moved that end. So these ratios are too high, and the rows are marked with †. Since then a look also moves that end on RocksDB where the number of flushes or compactions that began or ended has grown since the look before, so also where one began and ended between the two.

### Reads of the baseline

| Row | Sitting | Ratio [interval] | Floor | Read from | New bar | First rule |
| --- | --- | --- | --- | --- | --- | --- |
| cold point get: bytes read (52,497 / 179,371) | whole runs | 3.417 [3.222, 3.612] | 0.035 | 3 runs | missed | loss |
| cold 100 references: bytes read (3,160,815 / 8,027,921) | whole runs | 2.540 [2.421, 2.659] | 0.024 | 3 runs | missed | loss |
| point proof: CPU of every thread † | pool 162 MiB | 0.736 [0.722, 0.749] | 0.029 | 48 groups | missed | win |
| point proof: instructions | pool 162 MiB | 0.717 [0.716, 0.721] | 0.007 | 48 groups | missed | win |
| point proof: cycles | pool 162 MiB | 0.714 [0.705, 0.725] | 0.027 | 48 groups | missed | win |
| point get: instructions | pool 162 MiB | 1.198 [1.190, 1.207] | 0.022 | 48 groups | missed | loss |
| point proof: instructions | pool 256 MiB | 0.635 [0.635, 0.636] | 0.005 | 45 groups, 3 dropped | missed | win |
| point get: CPU of every thread † | pool 162 MiB | 1.159 [1.130, 1.189] | 0.046 | 48 groups | missed | loss |
| point proof: CPU of every thread † | pool 256 MiB | 0.626 [0.610, 0.644] | 0.056 | 45 groups, 3 dropped | missed | win |
| point get: cycles | pool 162 MiB | 1.106 [1.087, 1.121] | 0.039 | 48 groups | missed | loss |
| point proof: wall median | pool 256 MiB | 0.592 [0.579, 0.606] | 0.035 | 45 groups, 3 dropped | missed | win |
| point proof: cycles | pool 256 MiB | 0.592 [0.582, 0.612] | 0.047 | 45 groups, 3 dropped | missed | win |
| 100 references: instructions | pool 162 MiB | 1.005 [0.999, 1.006] | 0.008 | 46 groups, 2 dropped | missed | not resolved |
| 100 references: CPU of every thread † | pool 162 MiB | 0.931 [0.913, 0.949] | 0.037 | 46 groups, 2 dropped | missed | ahead, not clearly |
| 100 references: cycles | pool 162 MiB | 0.912 [0.899, 0.940] | 0.060 | 46 groups, 2 dropped | missed | not resolved |
| point get: CPU of every thread † | pool 256 MiB | 0.730 [0.715, 0.745] | 0.047 | 44 groups, 4 dropped | missed | win |
| point get: cycles | pool 256 MiB | 0.680 [0.661, 0.696] | 0.042 | 44 groups, 4 dropped | missed | win |
| 100 references: instructions | pool 256 MiB | 0.659 [0.658, 0.660] | 0.002 | 151 groups, 1 dropped | missed | win |
| 100 references: CPU of every thread † | pool 256 MiB | 0.651 [0.641, 0.661] | 0.030 | 151 groups, 1 dropped | missed | win |
| point get: wall median | pool 256 MiB | 0.648 [0.634, 0.659] | 0.032 | 44 groups, 4 dropped | missed | win |
| 100 references: cycles | pool 256 MiB | 0.637 [0.627, 0.650] | 0.034 | 151 groups, 1 dropped | missed | win |
| point get: instructions | pool 256 MiB | 0.631 [0.626, 0.643] | 0.004 | 44 groups, 4 dropped | missed | win |
| 100 references: wall median | pool 256 MiB | 0.631 [0.616, 0.646] | 0.037 | 151 groups, 1 dropped | missed | win |
| cold point proof: bytes read (125,064 / 361,984) | whole runs | 2.900 [0.492, 5.307] | 0.711 | 3 runs | not resolved | not resolved |

### Writes, bytes, size and the rest of the baseline

| Row | Sitting | Ratio [interval] | Floor | Read from | New bar | First rule |
| --- | --- | --- | --- | --- | --- | --- |
| update: CPU of every thread † | back to back | 3.516 [3.040, 4.015] | 0.294 | 47 groups, 1 dropped | missed | loss |
| create: CPU of every thread † | back to back | 3.196 [2.883, 3.528] | 0.318 | 96 groups | missed | loss |
| delete: CPU of every thread † | back to back | 3.181 [2.674, 3.747] | 0.342 | 48 groups | missed | loss |
| load: cycles (1,937,409 / 4,574,670) | whole runs | 2.370 [1.853, 2.887] | 0.210 | 3 runs | missed | loss |
| delete: cycles | back to back | 2.113 [2.036, 2.243] | 0.048 | 48 groups | missed | loss |
| update: cycles | back to back | 2.034 [1.936, 2.081] | 0.088 | 47 groups, 1 dropped | missed | loss |
| load: whole block cycles (2,529,075,657,918 / 4,997,130,191,477) | whole runs | 1.985 [1.518, 2.452] | 0.223 | 3 runs | missed | loss |
| create: cycles | back to back | 1.979 [1.948, 2.020] | 0.039 | 96 groups | missed | loss |
| load: instructions (2,231,925 / 4,236,612) | whole runs | 1.898 [1.883, 1.914] | 0.004 | 3 runs | missed | loss |
| update: instructions | paced | 1.872 [1.829, 1.928] | 0.008 | 46 groups, 2 dropped | missed | loss |
| update: instructions | larger than memory | 1.870 [1.831, 1.941] | 0.012 | 24 groups | missed | loss |
| update: instructions | back to back | 1.868 [1.836, 1.927] | 0.007 | 47 groups, 1 dropped | missed | loss |
| delete: instructions | back to back | 1.846 [1.808, 1.930] | 0.007 | 48 groups | missed | loss |
| delete: instructions | paced | 1.845 [1.817, 1.928] | 0.006 | 47 groups, 1 dropped | missed | loss |
| delete: instructions | larger than memory | 1.836 [1.766, 1.940] | 0.011 | 24 groups | missed | loss |
| create: instructions | paced | 1.823 [1.790, 1.883] | 0.006 | 92 groups, 4 dropped | missed | loss |
| create: instructions | larger than memory | 1.813 [1.753, 1.907] | 0.012 | 24 groups | missed | loss |
| create: instructions | back to back | 1.807 [1.791, 1.871] | 0.006 | 96 groups | missed | loss |
| delete: whole block cycles | back to back | 1.805 [1.700, 1.851] | 0.084 | 48 groups | missed | loss |
| update: whole block cycles | back to back | 1.707 [1.635, 1.720] | 0.098 | 47 groups, 1 dropped | missed | loss |
| create: whole block cycles | back to back | 1.662 [1.628, 1.700] | 0.044 | 96 groups | missed | loss |
| checkpoint: instructions (505,886 / 1,436,991) | whole runs | 2.841 [1.092, 4.589] | 0.544 | 3 runs | not resolved | not resolved |
| update: size at its end (1,285,052,982 / 1,294,620,776) | whole runs | 1.007 [0.842, 1.173] | 0.128 | 3 runs | not resolved | not resolved |
| delete: size at its end (1,237,183,320 / 1,182,610,098) | whole runs | 0.954 [0.630, 1.279] | 0.308 | 3 runs | not resolved | not resolved |
| delete: physical bytes (60,936 / 45,006) | whole runs | 0.741 [-0.245, 1.726] | 1.419 | 3 runs | not resolved | not resolved |
| reopen: instructions (94,861,250 / 68,851,472) | whole runs | 0.726 [0.457, 0.995] | 0.309 | 3 runs | not resolved | not resolved |
| load: commit cycles (11,833,335 / 8,449,207) | whole runs | 0.719 [0.540, 0.898] | 0.266 | 3 runs | not resolved | not resolved |
| update: physical bytes (57,840 / 29,198) | whole runs | 0.504 [0.059, 0.948] | 0.938 | 3 runs | not resolved | not resolved |
| create: physical bytes (67,069 / 32,793) | whole runs | 0.491 [0.003, 0.978] | 1.026 | 3 runs | not resolved | not resolved |
| update: CPU of every thread † | paced | 4.022 [3.500, 4.552] | 0.283 | 46 groups, 2 dropped | no verdict | loss |
| delete: CPU of every thread † | paced | 3.809 [3.319, 4.310] | 0.270 | 47 groups, 1 dropped | no verdict | loss |
| create: CPU of every thread † | paced | 3.607 [3.257, 3.972] | 0.298 | 92 groups, 4 dropped | no verdict | loss |
| update: CPU of every thread † | larger than memory | 3.079 [2.667, 3.520] | 0.412 | 24 groups | no verdict | loss |
| delete: CPU of every thread † | larger than memory | 2.709 [2.321, 3.139] | 0.366 | 24 groups | no verdict | loss |
| create: CPU of every thread † | larger than memory | 2.490 [2.138, 2.902] | 0.471 | 24 groups | no verdict | loss |
| delete: cycles | paced | 2.170 [2.066, 2.247] | 0.042 | 47 groups, 1 dropped | no verdict | loss |
| update: cycles | paced | 2.098 [2.031, 2.138] | 0.073 | 46 groups, 2 dropped | no verdict | loss |
| create: cycles | paced | 2.074 [2.032, 2.138] | 0.041 | 92 groups, 4 dropped | no verdict | loss |
| delete: whole block cycles | paced | 1.755 [1.707, 1.861] | 0.060 | 47 groups, 1 dropped | no verdict | loss |
| update: whole block cycles | paced | 1.753 [1.672, 1.792] | 0.056 | 46 groups, 2 dropped | no verdict | loss |
| create: whole block cycles | paced | 1.714 [1.664, 1.753] | 0.031 | 92 groups, 4 dropped | no verdict | loss |
| update: cycles | larger than memory | 1.517 [1.454, 1.624] | 0.106 | 24 groups | no verdict | loss |
| delete: cycles | larger than memory | 1.486 [1.376, 1.535] | 0.166 | 24 groups | no verdict | loss |
| create: cycles | larger than memory | 1.480 [1.407, 1.549] | 0.146 | 24 groups | no verdict | loss |
| update: whole block cycles | larger than memory | 1.363 [1.307, 1.441] | 0.092 | 24 groups | no verdict | loss |
| create: whole block cycles | larger than memory | 1.327 [1.261, 1.368] | 0.146 | 24 groups | no verdict | loss |
| delete: whole block cycles | larger than memory | 1.318 [1.239, 1.337] | 0.132 | 24 groups | no verdict | loss |
| update: commit cycles | paced | 0.497 [0.480, 0.519] | 0.074 | 46 groups, 2 dropped | no verdict | win |
| create: commit cycles | paced | 0.496 [0.483, 0.510] | 0.053 | 92 groups, 4 dropped | no verdict | win |
| delete: commit cycles | paced | 0.474 [0.462, 0.497] | 0.112 | 47 groups, 1 dropped | no verdict | win |
| create: commit cycles | larger than memory | 0.450 [0.426, 0.462] | 0.096 | 24 groups | no verdict | win |
| update: commit cycles | larger than memory | 0.442 [0.426, 0.459] | 0.132 | 24 groups | no verdict | win |
| delete: commit cycles | larger than memory | 0.403 [0.388, 0.425] | 0.107 | 24 groups | no verdict | win |
| update: size at its end (1,280,082,732 / 1,257,502,843) | whole paced phases | 0.982 [0.982, 0.983] | 0.000 | 3 runs | met | ahead, not clearly |
| create: size at its end (1,302,007,353 / 1,265,468,828) | whole runs | 0.972 [0.921, 1.024] | 0.034 | 3 runs | met | not resolved |
| create: size at its end (1,322,278,511 / 1,263,308,790) | whole paced phases | 0.955 [0.947, 0.964] | 0.006 | 3 runs | met | ahead, not clearly |
| size, right after the load (1,026,263,259 / 963,062,499) | whole runs | 0.938 [0.930, 0.947] | 0.016 | 3 runs | met | ahead, not clearly |
| size, flushed (1,025,906,733 / 962,070,663) | whole runs | 0.938 [0.933, 0.943] | 0.013 | 3 runs | met | ahead, not clearly |
| delete: size at its end (1,251,423,357 / 1,079,388,915) | whole paced phases | 0.863 [0.860, 0.865] | 0.002 | 3 runs | met | win |
| update: physical bytes (58,558 / 43,437) | whole paced phases | 0.742 [0.716, 0.768] | 0.028 | 3 runs | met | win |
| delete: physical bytes (60,347 / 41,469) | whole paced phases | 0.687 [0.664, 0.711] | 0.025 | 3 runs | met | win |
| create: physical bytes (66,054 / 44,893) | whole paced phases | 0.680 [0.655, 0.705] | 0.027 | 3 runs | met | win |
| create: commit cycles | back to back | 0.571 [0.539, 0.584] | 0.060 | 96 groups | met | win |
| update: commit cycles | back to back | 0.563 [0.536, 0.604] | 0.130 | 47 groups, 1 dropped | met | win |
| delete: commit cycles | back to back | 0.540 [0.507, 0.553] | 0.109 | 48 groups | met | win |
| create: commit instructions | back to back | 0.411 [0.408, 0.416] | 0.042 | 96 groups | met | win |
| create: commit instructions | paced | 0.408 [0.403, 0.413] | 0.042 | 92 groups, 4 dropped | met | win |
| create: commit instructions | larger than memory | 0.397 [0.390, 0.407] | 0.042 | 24 groups | met | win |
| load: physical bytes (49,029 / 19,361) | whole runs | 0.395 [0.261, 0.529] | 0.274 | 3 runs | met | win |
| update: commit instructions | back to back | 0.380 [0.373, 0.386] | 0.032 | 47 groups, 1 dropped | met | win |
| update: commit instructions | paced | 0.379 [0.371, 0.382] | 0.029 | 46 groups, 2 dropped | met | win |
| update: commit instructions | larger than memory | 0.372 [0.365, 0.383] | 0.053 | 24 groups | met | win |
| delete: commit instructions | back to back | 0.349 [0.344, 0.355] | 0.039 | 48 groups | met | win |
| delete: commit instructions | paced | 0.346 [0.342, 0.351] | 0.041 | 47 groups, 1 dropped | met | win |
| delete: commit instructions | larger than memory | 0.345 [0.340, 0.349] | 0.029 | 24 groups | met | win |
| load: bytes logged (20,995 / 3,730) | whole runs | 0.178 [0.174, 0.182] | 0.018 | 3 runs | met | win |
| create: bytes logged | larger than memory | 0.176 [0.172, 0.180] | 0.102 | 24 groups | met | win |
| create: bytes logged (22,828 / 3,963) | whole runs | 0.174 [0.164, 0.184] | 0.047 | 3 runs | met | win |
| create: bytes logged | paced | 0.173 [0.170, 0.175] | 0.056 | 92 groups, 4 dropped | met | win |
| create: bytes logged | back to back | 0.173 [0.171, 0.176] | 0.044 | 96 groups | met | win |
| create: bytes logged (22,828 / 3,953) | whole paced phases | 0.173 [0.173, 0.173] | 0.001 | 3 runs | met | win |
| update: bytes logged (21,004 / 3,259) | whole paced phases | 0.155 [0.155, 0.156] | 0.003 | 3 runs | met | win |
| update: bytes logged | paced | 0.154 [0.151, 0.157] | 0.057 | 46 groups, 2 dropped | met | win |
| update: bytes logged | back to back | 0.154 [0.151, 0.157] | 0.095 | 47 groups, 1 dropped | met | win |
| update: bytes logged (21,004 / 3,233) | whole runs | 0.154 [0.129, 0.179] | 0.131 | 3 runs | met | win |
| update: bytes logged | larger than memory | 0.153 [0.148, 0.157] | 0.122 | 24 groups | met | win |
| delete: bytes logged (22,022 / 3,072) | whole runs | 0.139 [0.021, 0.258] | 0.787 | 3 runs | met | not resolved |
| delete: bytes logged | larger than memory | 0.117 [0.114, 0.120] | 0.149 | 24 groups | met | win |
| delete: bytes logged | paced | 0.114 [0.111, 0.117] | 0.097 | 47 groups, 1 dropped | met | win |
| delete: bytes logged | back to back | 0.114 [0.111, 0.117] | 0.074 | 48 groups | met | win |
| delete: bytes logged (22,022 / 2,430) | whole paced phases | 0.110 [0.110, 0.110] | 0.001 | 3 runs | met | win |

### What the baseline does not show

- **The physical bytes of phases back to back** follow how much LigninDB's cleaner copied: 6 to 47 KB a transition over the three runs, and where it copied least, up to 2,357 page versions stood waiting to be written back. A run that leaves that work behind has written fewer bytes. The bytes of the paced phases are steady (floor 0.03 at most). The bytes of the load may be flattered in the same way.
- **The CPU of every thread** includes what a process used between its turns, which the rows of later cards leave out. Without that part it is 2.3 to 2.4 back to back.
- **The instructions of the reopening and of the checkpoint** count the threads that an engine started in them, since the counter then followed them. Both rows are not resolved. It counts the measured thread alone now, which matters for the cold reads and the reads beside commits of later cards.
- **The bytes of a cold point proof** did not repeat on LigninDB: 291, 297 and 498 KB, where RocksDB read 126, 126 and 124 KB. They were counted for the whole process and as one sum over 40 reads, so this row is **not explained**, and what the third run read more of cannot be told any more. In later sittings of cold reads no other thread than the reading one read anything.
- **The reads of storage of the state larger than memory**, which no interval was taken of: LigninDB 286, 279 and 278 KB a create, update and delete in about 25 reads, RocksDB 182, 147 and 197 KB in 44, 35 and 47. In the control with 4 GiB RocksDB still made 11, 4 and 5 reads, and LigninDB 1.0, 0.03 and 1.6, so part of RocksDB's are the neighbours' doing.
- **Replays of the chains**, one run each and so no verdict: at the end RocksDB's store was 4.10 times as large as LigninDB's on testnet (3,165 and 771 MB) and 1.66 times on mainnet (208 and 125 MB). A copy of RocksDB's testnet store that was compacted by hand came down to 848 MB before a time limit ended it. The instructions of the whole process were 1.22 and 1.23 times RocksDB's, with the node's own work, which is the same on both, in them.
