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
| 2 | What is left is the first read in a transaction of the element that hosts a Merk (`open_batch_transactional_merk_at_path` reads it by key from the Merk above), searched once a transaction and found by a place after that (`txn::places`). A block is one transaction, and the next block's transaction begins over the version this one published: the cells of the frames are the pages of that version, so where the transaction saw its nodes is where they are at the version (PN8: a location is good until the next commit). | The commit hands the transaction's table of places, with the lease its frames were read under last, to the next transaction whose first operation reads the version it published with no write and no frames (`Commits::hand_over`, `take_handed`). That one lets the table under a lease of its own (`Places::relet`), so no handle of the transaction before is followed again, and a table of a lease that ended in that transaction is emptied. A place of a lease before in a page that the new lease makes anew, under an id a commit freed, is forgotten before the table is asked (`Places::forget_older_in`, `Frames::settle_places`). A test build holds every answer of the table to the search, as before. | small, churn 2,000 first: 1.171 / 1.076 / 1.076 | small, churn 2,000 first: 0.129 / 0.015 / 0.213 | yes | The holds caught a first version that let a table of an ended lease answer (9 tests: a move ends the lease); the lease is handed over with the table now. Seeks and hashes per transition unchanged. Load 20 to 60, no time row read. |
| 3 | Of a delete, the write names the removed node by its key alone, and where the handle that writes told no place of it, the layout of the write searches for it (`Resolver::cell`, 53 a thousand deletes). Merk's walk to the node showed every cell on the way, and no page changed between it and the layout. | `Resolver::cell`, which finds the cell of each written and each removed node with no good hint, asks the cells walked (`pages::Walked`) before it searches, as `Frames::sought` does. The tests of what the table of places and a told place spare hold a switch, in a test build only, that leaves the cells walked out (`pages::walked_off`), so they count the searches of the table's own cases. | small, churn 2,000 first: 0.129 / 0.015 / 0.213 | small, churn 2,000 first: 0.129 / 0.015 / 0.154 | yes | Delete phase by call site, by difference of two runs (churn alone, churn and 1,000 deletes): the 53 searches of `Resolver::cell` for removed keys are gone. Seeks and hashes per transition unchanged. Load 40 to 130. |
| 4 | The first transition of a block reads before its transaction has frames, on committed pages: the comparison in `held` searches there for each key new to its Merk (two a create, 0.10 a transition), over the committed cells that Merk's walk had just been shown. | The transaction keeps the committed cells it shows under its lease (`pages::Walked` in its state), forgotten whenever that lease changes; a read by key on committed pages asks them before it searches, and frames made under that lease take them while the frames have no copy. A test build holds each answer to the search. Three tests of the table's own cases on committed pages hold the test build's switch (`pages::walked_off`). | small, churn 2,000 first: 0.129 / 0.015 / 0.154 | small, churn 2,000 first: 0.029 / 0.015 / 0.150 | yes | Seeks and hashes per transition unchanged. `db::tests::stress::a_short_stress` failed once in the full run under load 50 to 130 with `forced_missed` 1, which is a 20-second wait for the other writer (`stress/mod.rs`, a timing bound), and passed 4 of 4 alone. |
| 5 | A place is followed only while its page's count of departures is the one its handle has (`tree-page.md` TP7). A write that takes any cell out of a page, as the removal of another Merk's node does, ends every place in that page, also of cells that stayed in their slots: the element that hosts the owner's Merks shares its page with that Merk's cells, and the next transition of the owner searches for it again (0.123 a delete). | The tree pages note, write by write, each page's count of departures before the first write and the slots that cells left it from (`pages::Departed`, from the `Remove` changes the page's sink is told). Before the table of places is asked again, a place that was good at that count, and whose slot no cell left, is taken with the handle of the cell now in its slot, read from the page, where that cell has the entry's key, and forgotten where it has not (`Places::refresh_in`, `Frames::settle_places`). The table finds the places of a page by an index of entries by page. A told place, the caller's word, is left as it is. | small, churn 2,000 first: 0.029 / 0.015 / 0.150 | small, churn 2,000 first: 0.007 / 0.002 / 0 | yes | A test build holds every answer of the table to the search. The test of a place that a write ended keeps its split (a cell carried out of its page); after the merges of its shrink no node is searched for. Seeks and hashes per transition unchanged. |
