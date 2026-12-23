# The scorecard against RocksDB

LigninDB task PERF-09-F2 ([plan](https://github.com/dashpay/grovedb/issues/1052)): every performance row, LigninDB over RocksDB, like with like, against one bar. It is the ruler of the rounds that tune the engine, so it is fixed before they begin. **No row has been scored yet.** This section says how a row is measured and judged; the rows follow it.

## How a time row is measured

The machines are shared with other work, so no row divides a time of one sitting by a time of another. `lignin-bench pair` (`lignin-testkit::bench::pair`) measures both engines in one sitting:

- **Each engine has a process of its own**, in a cgroup of its own with the same memory limit, on the same cores, over a copy of the same state, which is read into memory before the engine opens it.
- **The engines take short turns**, one at a time: RocksDB, LigninDB, LigninDB, RocksDB, then the other way about. Four turns are a group.
- **A turn ends when its own engine's background work is idle**, by what the engine tells of it. That wait is in no time row. The CPU of the engine's other threads in it, and what the process used between its turns, are in the row of the engine's CPU.
- **A row is the median of the ratios** of turns side by side. Work that comes seldom and much at once (the CPU of every thread, the bytes logged and written) is the ratio of the sums instead. The 95% interval is from drawing whole groups again.
- **The controls** are each engine against itself in the same rotation: the ratio of its two turns in a group.
- **The drop rule** is given before the sitting. It reads the machine's load and steal and never a result, drops a group whole, and the table says how many it dropped.

## How a row is judged

The rule is the same for every row, and was fixed before the first scored sitting. The sittings before it were made to choose the length of the turns and the number of the groups, and none of them is scored.

1. **The noise floor** of a row is the largest distance from 1.0 of any bound of its controls' 95% intervals, both engines' controls, in that sitting.
2. **Win:** the upper bound of the ratio's interval plus the floor is at most 0.90. **Ahead, not clearly:** the two together are below 1.0. **Loss:** the lower bound less the floor is above 1.0. **Everything else is not resolved**, which is no win; so is a row of fewer than six groups.
3. **A row is void in a sitting** where the whole interval of a control lies more than 0.03 from 1.0. That is a drift or an effect of the order, not noise: its cause is looked for and the row is measured again, and nothing is widened for it.
4. The table prints the floor and both controls beside every ratio, also where the row wins.

A ratio that was measured under load is not the ratio of an idle machine and need not favour either engine, so the cycles and the instructions of the measuring thread, the load, the pressure and the steal stand beside every time row.
