# Perf hillclimb: keyed lookups per transition (PERF-03)

Target: 0 keyed lookups per transition, accept 0 (plan #1052, "Performance
targets"). The row is `keyed_lookups_per_transition` of `lignin-bench`: the
store's searches by key that went on below the root of a Merk
(`lignindb::txn::pages::find`), per transition of each write phase.

Branch `perf/lignindb-hillclimb-keyed-lookups`, from
`perf/lignindb-hillclimb` at `42ef7f684`.

## Host

Benchmarks and profiles ran on the shared Mac Studio (Apple M4 Max, 16
cores, 64 GiB, APFS on the internal SSD), rustc 1.100.0, with other agents'
work beside them. The load average is noted with each row. The row this
work moves is a count, the same in every run of one binary, so the load
moves only the time rows.

Two states are used:

- **Small**: `lignin-bench run --engine lignindb --keep --documents 50000
  --owners 500 --set pace=block` with no measured phase, then `lignin-bench
  writes` over a copy of it with 1,000 transitions a phase. Its counts are
  those of the reference state to within 0.01 lookup (3.079 / 1.080 / 1.084
  against 3.10 / 1.10 / 1.10 at the scoring run), and a call takes a
  minute, so it is where call sites are attributed and changes are first
  measured.
- **Reference**: the reference state of `scoring-run.md` section 11, both
  engines in one call, for the numbers that count.

## Where the lookups are, at the base (`42ef7f684`)

Attributed by call site: a temporary build that tags every counted search
with `#[track_caller]` and a backtrace (not committed), small state, 1,000
transitions a phase.

| Phase | Lookups / transition | Call site | What it is |
| --- | --- | --- | --- |
| create | 1.90 | `Frames::sought` from `held` in `merk/src/store/lignin/access.rs` (`apply_batch`) | the comparison of a written node's value with what the transaction holds under its key, for a node that is new to its Merk: the search finds nothing. Two a create, the document and its reference |
| create | 0.10 | `WriteTxn::node_in`, committed pages (no frames yet) | the same, in the first transition of a block |
| all | 0.92 | `Frames::sought` from `Element::get_from_storage` in `open_batch_transactional_merk_at_path` (`grovedb/src/batch/mod.rs`) | the first read in a transaction of the element that hosts a Merk the batch opens: the owner's tree under the owner index |
| all | 0.15 | `WriteTxn::node_in`, committed pages | the same, in the first transition of a block |

## Iterations

| # | Hypothesis | Change | Before (create / update / delete) | After | Kept | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Before a batch is applied, Merk's walk to where a new node goes reads, through the transaction's child reads, every cell from the root of the Merk to the node with no child on the side of the new key. The comparison in `held` then searches the same cells again by key. A memo of the cells the frames showed since a tree page last changed answers that search with no page read. | `TreePages` keeps the key and both links of each cell it shows a reader (`pages::Walked`), forgets them on every write, create and free of a page, on a discard and on a new lease. `Frames::sought` asks the memo before `find`, and takes its answer only where every cell of the way from the root is in it. A test build holds each such answer to the search (`places_held::to_the_search`). | small: 3.079 / 1.080 / 1.084 | small: 1.179 / 1.080 / 1.084 | yes | Call sites above: the 1.90 of `held` are gone, and seeks and hashes per transition are unchanged (93.4 / 87.0 / 95.5 seeks, 147 / 139 / 123 hashes). Load 5 to 20. |
