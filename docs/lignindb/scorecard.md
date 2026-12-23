# The scorecard against RocksDB

LigninDB task PERF-09-F2 ([plan](https://github.com/dashpay/grovedb/issues/1052)): every performance row, LigninDB over RocksDB, like with like, against one bar. It is the ruler of the rounds that tune the engine, so it is fixed before they begin. **No row has been scored yet.** This section says how a row is measured and judged; the rows follow it.

## How a time row is measured

The machines are shared with other work, so no row divides a time of one sitting by a time of another. `lignin-bench pair` (`lignin-testkit::bench::pair`) measures both engines in one sitting:

- **Each engine has a process of its own**, in a cgroup of its own with the same memory limit, on the same cores, over a copy of the same state, which is read into memory before the engine opens it.
- **The engines take short turns**, one at a time: RocksDB, LigninDB, LigninDB, RocksDB, then the other way about. Four turns are a group.
- **A turn ends when its own engine's background work is idle**, by what the engine tells of it. That wait is in no time row. The CPU of the engine's other threads in it, and what the process used between its turns, are in the row of the engine's CPU.
- **A row is the median of the ratios** of turns side by side. Work that comes seldom and much at once (the CPU of every thread, the bytes logged and written) is the ratio of the sums instead. The 95% interval is from drawing whole groups again.
- **The controls** are each engine against itself in the same rotation: the ratio of its two turns in a group, the later over the earlier in half of the groups and the other way about in the rest. Which half is drawn and no pattern: RocksDB flushes about every fifth of its turns of a write phase, and a control that was swapped in a fixed cycle could fall in step with that.
- **The drop rule** is given before the sitting. It reads the machine's load and steal and never a result, drops a group whole, and the table says how many it dropped.

## Where the state is

A machine that is short of memory takes file cache back from every process, also from one far below its own limit. RocksDB reads its files through that cache, and LigninDB has its pool in memory of its own, which cannot be taken where no swap is allowed. So the same shortage slows one engine and hardly the other, and a "warm" row can be won by it: in a sitting that is not scored, a proof of 100 references made 498 reads of storage on RocksDB and 1 on LigninDB. Every sitting therefore prints each engine's reads of storage by phase, and each row says where its state was.

- **The warm reads** (point get, point proof, 100 references) are measured with the state in tmpfs and are labelled **state in memory (tmpfs)**. Each engine's copy is charged to that engine's own memory limit, without swap, so neither can lose it. The limit is the same for both and holds the copy, the process and room to spare, and the table prints the most each engine held.
- **What tmpfs leaves out.** It is not the file system of a node. A read of a file there passes no file system on disk and no cache that could miss, and a sync costs nothing. So these rows say what the engines do with a state that is in memory, and not how well either keeps it there.
- **The check against disk.** The same rows are measured once with the state on disk, by the drop rule below, however few groups it leaves. Where the two ratios differ by more than their two floors together, nothing is scored until that is explained. Where no group is left, this document says that the check could not be made. **It could not be made** on 23 December 2026: of 20 groups of each read none was left, on either engine. RocksDB made 3.6 reads of storage a point get, 12.6 a point proof and 648 a proof of 100 references, LigninDB 0.36, 1.3 and 188. Other runs of this task began just before that sitting and may have added to the shortage; an earlier sitting without them had read storage too, on RocksDB. So nothing here shows that the ratios in tmpfs are those of a warm state on disk.
- **A transition, the whole block and the load** are measured on both. Their instructions and cycles may be those of tmpfs. A win in wall time has to hold on disk and on tmpfs; where the two verdicts differ, the row is not resolved. tmpfs alone wins none of them, since it hides what write-back and compaction do to a device.
- **The commit's wall time, the checkpoint, the reopen, the cold reads and the state larger than memory** are measured on disk. For the last the shortage is part of the row: both engines have the same limit, the reads of storage and their bytes are printed, and a control shows what the machine took back by itself, so that the limit is the cause and not the neighbours.

**The drop rule of a warm row.** A group is dropped whole where a turn of either engine

- read storage more often than 0.001 times a point get, 0.01 times a point proof, 0.3 times a proof of 100 references or 0.05 times a transition. A read of storage takes some 0.1 ms, so at these counts it adds about a hundredth to the operation's time; or
- has no count of its reads; or
- had an engine that held more than 0.9 of its memory limit. On tmpfs that is the peak of its cgroup. On disk it is the memory that cannot be taken back, since the peak there has file cache in it, and a loss of that cache shows as reads of storage.

It is a rule of counts, and never of a ratio. The table gives the groups dropped for each engine.

## The rows of whole runs

The load, the bytes of long write phases, the size, the checkpoint, the reopen and the cold reads cannot be taken in short turns: a compaction that comes once in some dozens of turns decides the bytes of the turn it falls in. They are measured in three whole runs of both engines, each a run of `lignin-bench` with one engine behind the other, and read with `lignin-bench repeats`:

- the row is the mean of the three ratios, with Student's 95% interval of that mean;
- the noise floor is the most that two runs of one engine are apart, as a share of the smaller, the wider engine's;
- the verdict is that of the rule below. There is no drift to void a row by, since a run is not in turns with another: what drifts between the runs is in the floor.

The runs are refused as repeats where they differ in the workload or the method, or where the two engines of one do not end on the same root hash. Their times are of a loaded machine with the engines one behind the other, so the quick card does not show them.

## The sittings, and their numbers

`lignin-testkit/bench/card.sh` sits a card: `quick` for the cycles, the instructions, the bytes, the pages, the reads of storage and the CPU of every row with the wall time of the warm reads, `full` for the other times. The numbers below were fixed from sittings that are not scored, before the first that is. A row that is not resolved may be sat once more at the same size; the two are then printed and read as one (`pair-table --pool`), and what is not resolved then stays so.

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

The rule is the same for every row, and was fixed before the first scored sitting. The sittings before it were made to choose the length of the turns and the number of the groups, and none of them is scored.

1. **The noise floor** of a row is the largest distance from 1.0 of any bound of its controls' 95% intervals, both engines' controls, in that sitting.
2. **Win:** the upper bound of the ratio's interval plus the floor is at most 0.90. **Ahead, not clearly:** the two together are below 1.0. **Loss:** the lower bound less the floor is above 1.0. **Everything else is not resolved**, which is no win; so is a row of fewer than six groups.
3. **A row is void in a sitting** where the whole interval of a control lies more than 0.03 from 1.0. That is a drift or an effect of the order, not noise: its cause is looked for and the row is measured again, and nothing is widened for it.
4. The table prints the floor and both controls beside every ratio, also where the row wins.

A ratio that was measured under load is not the ratio of an idle machine and need not favour either engine, so the cycles and the instructions of the measuring thread, the load, the pressure and the steal stand beside every time row.
