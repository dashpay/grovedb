# Store crash tests

LigninDB task VER-03 ([plan](https://github.com/dashpay/grovedb/issues/1052), [task register 3](https://github.com/dashpay/grovedb/issues/1052#issuecomment-6960583786)). Gate M2 asks that the page store survives one million simulated crash points with zero violations: the recovered state is always some committed version.

The campaign is `lignin-testkit::crash`, and its module documentation is the contract: what is run, what "the recovered state" and "committed" mean, what a violation is, and what is not in it. This page says how to run it and what a run is made of.

## Running it

```text
cargo run --release -p lignin-testkit --bin lignin-crash -- run --points 1000000 --jobs 4
cargo run --release -p lignin-testkit --bin lignin-crash -- seed --seed 4711
cargo run --release -p lignin-testkit --bin lignin-crash -- planted
```

| Command | What it does | Exit code |
| --- | --- | --- |
| `run` | The runs of the seeds from `--seed` on, until `--runs`, `--points` or `--duration` is reached, or a violation is found. | 0 when nothing was found, 1 when a violation was |
| `seed` | The run of one seed again. | the same |
| `planted` | Plants each of ten defects and requires the campaign to find it, in a run in which the defect acted: the campaign's own acceptance test. | 0 when every defect was found |

`lignin-ci.sh crash ARGS` is `planted` and then `run ARGS`, and is the nightly job ([`ci.md`](ci.md)). `lignin-crash` with no arguments prints every option.

A run is a function of its seed and of the options that shape it (`--faults`, `--write-backs`, `--ops`, `--lineages`, `--depth`, `--again`), on every machine: the workload, the faults, the crash states and the order they are recovered in. A campaign that found a violation prints the `seed` command that makes its run again. A campaign is a function of its options but for `--duration`. Runs are taken in in the order of their seeds whatever number of them is made at once (`--jobs`), and a campaign that is given `--points` ends with the first run that reaches them. A report has a digest of what was done, which two campaigns that did the same have in common.

The file layer is the simulated one of `lignin_io::sim`, so a campaign needs no disk and no scratch directory. A campaign of *n* crash states holds a hash set of their *n* fingerprints of 8 bytes, and each run a few megabytes beside what its lineages have seen.

## What a run is made of

| | |
| --- | --- |
| The store | `lignin-store` through its public API, with pages of 8 KiB, log files of 1.5 kB, segments of 24 KiB, value-log files of 6 kB, chains of zero to five runs, a table checkpoint that is due every 5 kB of log, and a cleaner that has a file closed at 1 KiB, moves 16 KiB in a pass and leaves none, a tenth or four tenths of the blocks dead, so that every kind of file is turned many times in sixty operations. |
| A lineage | One file system, and sixty operations of a workload on the store in it, over as many sessions as the workload's kills and closes make. |
| A run | Up to five lineages: the first begins with an empty directory, and each of the others with a state that a crash of an earlier one left, up to two crashes deep. |
| The faults of a run | By its seed: none for two seeds in four, failing syncs for one, and for one every kind of failure, torn appends, a write or a removal of a file that fails when the workload says so and a device that is full for a while. |
| A write-back that fails | In the runs of the odd seeds, which are one of the two with no fault and the one with every kind (`--write-backs on` and `off` say otherwise): now and then, after a write to a file, the system's own write of that file fails (`lignin_io::sim`, "A write-back that fails"). The file layer tells the handles that made the changes the write-back was to write, each by its next sync, and no other handle (`Told::Writers`), and reads go on returning what was written. A store that syncs a file through another handle than the one that wrote it can be answered `Ok` there over bytes that storage has lost. A crash state shows it where a manifest or a page has come to rest on those bytes: the two planted defects of a handle are found so. |
| Which handle syncs | In the sessions of every lineage, with or without a write-back that fails, a sync that is asked through a handle of a file to which another handle has written since its last sync is a violation (`docs/lignindb/sync-handles.md`, section 2; `Observer::take_foreign_sync` says what counts as writing). The recoveries of crash states run on the simulator with nothing between, and are not held to this. |
| What a failed sync leaves, and a write-back that failed | By the seed as well: lost, kept, or drawn (`SimConfig::unknown`), by turns. |
| The sector size | 512 bytes for two runs in four, then 4096 and 128, by turns of twelve seeds. |
| A crash image | The file system after one operation that changed what a crash can leave. A lineage has some seven hundred. |
| A crash state | What one crash plan leaves of an image: every plan where there are at most 48. Of an image with more, a choice: the two ends, the plans of a file system that writes in order with the first lost write cut short after each number of its leading sectors, each change lost alone, each change applied late, and three drawn from the seed. After every operation the states of a crash at that moment are gone through once more, and held to what the operation left expected. |
| A recovery | `lignin_store::recovery::recover` on the state, with the buffer pool, the window of the log reader and the number of pages a replay keeps by turns. Then every page, with the commit it was born at and the count of the cells that left it, every value, page id and count is read and held to the model, the engine's physical invariant checker (`lignindb::verify`) is run over the store, and the store's directories hold no file that its manifest does not name. |
| Again | One state in eight is recovered a second time with another tuning, goes on until a table checkpoint covers everything, is closed and opened again. In the runs with faults, one state in four is recovered once more on a copy of its own with the faults injected into the recovery: it returns the same store, or fails and is followed by a recovery with no fault that does. |
| The floor | No state is before the last point at which a sync of the log or a recovery returned `Ok`, nor before the last commit the log had reported durable, nor before the point that the durable part of the same or an earlier image recovered to. |
| A crash that loses nothing | The state with every unsynced change, which is what a killed process leaves absent a failed write-back (`lignin_io::vfs`, "Durability"), is at the last point or at the item that is being appended. Of an image that was taken after a write-back failed, and before a recovery with no write-back failing under it has returned the store again, that state is held to this only where it is what the session saw at that moment (`SimVfs::fingerprint`). Elsewhere it is held to the floor as every other is. |

## What it costs

On the project's Linux machine (28 threads, shared with other work), four threads recover 2,000 to 11,000 distinct crash states a second between them, by how busy the machine is, and a run of the default shape has forty to sixty thousand: a quarter of a minute to a minute and a half of one thread. A million crash states are some twenty-five runs. The short form that runs with the crates' tests (`lignin-testkit/tests/crash.rs`) is twelve runs of two lineages of ten operations, some sixteen thousand states.

## Reading a violation

```text
VIOLATION: seed 4711, lineage 2, after operation 17, a crash at write boundary 212: the recovered state is no committed version: landed on version 9, below version 11, which was durable
  the crash kept: CrashPlan { names: [], changes: [Survivor { change: 0, tear: None }] }
  the last operations: commit (3 new), checkpoint, hold [page#3], pass, kill, sync log
```

The seed makes the run again, and the report ends with the command for it:

```text
to make that run again: lignin-crash seed --seed 4711
```

The lineage says how many stores of the run came before this one, the operation and the write boundary where in its life the crash came, and the plan which of the unsynced changes the crash kept, as `lignin_io::sim` names them. A violation with no boundary was found in a store that was not crashed. A panic of the store is a violation of its own kind: one over a crash state is reported with its boundary and plan, and one anywhere else in a lineage with the lineage and its last operations. The panic's own message and place are on standard error.

## What the campaign leaves to others

- The engine above the store, with transactions, savepoints, database checkpoints and GroveDB's root hashes: the engine crash campaign below (VER-04), which builds on this one.
- The owners of values that the tree layer has. The cleaner of `lignin-store` is run as two operations of the workload, a pass over the segments and a pass over the value log, and the pass over the value log is given the session's own owners of values, which know the cells and entries the workload wrote. The owners of `lignin-tree`, which find the cell of a value through a tree, are in the engine crash campaign, whose databases run the cleaner on its own thread.
- Write-back on a thread beside a committer: a run is one thread, so that a seed gives one run. The stress tests and loom models of VER-05 are for what two threads do to each other.
- One rule of replay is reached only where a table checkpoint covers less than the log holds of a page that was freed and trimmed away (`page-table.md` K11). A single thread reaches it only after an injected fault has kept a page from being written; the campaign counts how often ("changes dropped for a lost page"), and the scripted tests of `lignin-store`'s recovery hold the rule by hand.

## The engine crash campaign

LigninDB task VER-04. Gate M5 asks that after any crash the database opens and its root hash equals that of some committed block, and that a crash at any point during a wipe leaves a database that opens, either unchanged or empty.

The campaign is `lignin-testkit::crash::engine`, and its module documentation is the contract: what a committed block is and where the campaign takes it from, what a state that a crash left is held to, what a seed gives and what it does not, which faults are planted, and what is not in it. It is the store's campaign one level up: GroveDB on the LigninDB engine (`GroveDb<LigninEngine>` on `lignindb::Db`), opened as a node opens it, with the three threads of each database at work.

### Running it

```text
cargo run --release -p lignin-testkit --bin lignin-crash -- engine run --points 1000000 --jobs 4 --save /tmp/states
cargo run --release -p lignin-testkit --bin lignin-crash -- engine wipe --runs 8 --jobs 4 --save /tmp/states
cargo run --release -p lignin-testkit --bin lignin-crash -- engine planted --jobs 4
```

| Command | What it does | Exit code |
| --- | --- | --- |
| `engine run` | The runs of the seeds from `--seed` on, until `--runs`, `--points` or `--duration` is reached, or a violation is found. One run in four, by its seed, takes the scene of trees that keep flat records (below), and its line in the report names `--flat-records`; with that option every run takes it. | 0 when nothing was found, 1 when a violation was |
| `engine seed` | The run of one seed again: its streams, and not its crash states. A run that took the scene of trees that keep flat records is made again with `--flat-records`, as the line that reported it says. | the same |
| `engine wipe` | The same campaign with lineages that wipe their database again and again, each time after a write that leaves something in it, and with no fault. | 0 when nothing was found and, of the crashes during the wipe of a grove that held something, some left the database as it was and some left it empty |
| `engine planted` | Plants each of nine defects and requires the campaign to find it: by the first violation of its campaign that fits the defect (of a kind it makes, in a lineage in which it acted, and as its act there asks), where the run of that violation's seed with no defect planted finds no violation. For a sync that was not made the act asks for a crash state of an image taken after the first such sync, other than the state of that image in which every unsynced change is kept. That a violation fits is evidence that the defect made it, and no proof. The campaign's own acceptance test. | 0 when every defect was found |

`lignin-ci.sh crash-engine ARGS` is `engine planted`, `engine wipe`, twelve runs of one lineage that take the scene (`engine run --flat-records --lineages 1 --runs 12`, from the seed that `ARGS` names, and from seed 110 where they name none: the crashes of the runs of seeds 110 to 121 fall inside every act of the scene that writes, which is every act but the dump) and then `engine run ARGS`, and is a nightly job ([`ci.md`](ci.md)). `lignin-crash engine` with no arguments prints every option.

**A seed gives the streams of a run, and not its crash states.** The streams of a run are a function of the seed and of the options that shape a run, on every machine. In the first lineage of a run with no faults that finds no violation, the operations, their order and every block they commit follow from the seed, the command and those options alone: the report has a digest of those blocks. A database has three threads beside the one that calls it, and where their changes to the files fall among the caller's is the machine's to say. So two runs of one seed can recover other crash states and count other numbers of them; a fault fails whichever thread makes the next call of its kind, so the operations after it can be others; and a later lineage begins with a state that a crash left. `engine run`, `engine seed` and `engine wipe` therefore report a violation that is found in a crash state with what a second run need not give: what was expected when its image was taken; the thread that made the change; the crash plan; the last steps of the lineage; and, where `--save` names a directory, the directory with the files of its state, which `lignin verify` and the engine open, or the reason why they could not be written. A violation of a session, which is found in a database that was not crashed, has no crash state and no files. `engine planted` prints, for a defect that is found, one line with the kind and the text of the violation that counted, and for one that is not found, a line that says so with a violation of its campaign in full where it has one; it reports in full, and keeps the files of, a run that has a violation with no defect planted.

The file layer is the simulated one of `lignin_io::sim`, so a campaign needs no disk but for the states it saves.

### What a run is made of

| | |
| --- | --- |
| The database | `GroveDb<LigninEngine>`, with pages of 8 KiB (of 32 KiB in one run in eight), a pool of 128 KiB to 2 MiB, log files of 6 or 20 kB, segments of 48 KiB, chains of zero to five runs, a table checkpoint that is due every 12 kB of log, a cleaner for which a file can be closed once it holds 2 KiB, which copies 32 KiB of blocks in a pass, leaves none, a tenth or four tenths of the blocks dead and cleans a value-log file of which a fifth, or any byte, is dead, and three loops that sleep a millisecond when nobody wakes them (write-back longer after turns that failed). One session in four syncs the log with every commit. |
| The workload | The streams of the workload generators (`lignin-testkit::workload`), sixty operations of each, on a grove version drawn from the seed: every element and tree type, batches, deletes, flat drops, blocks that are committed, rolled back and abandoned, savepoints, reads through the block and through a snapshot, and on the grove versions that have them a move in a batch and the conversion of a tree in place, made in the transaction of its block. A conversion that GroveDB commits in a transaction of its own is left out of a stream, since the campaign makes every commit itself. |
| The scene | A run of `engine run` whose seed draws it, one in four, takes as its first stream the scene of trees that keep flat records and have keyed children, which no workload makes (`lignin-testkit::diff::flat_scene`, [`test-engines.md`](test-engines.md)): rounds of the scene in an order drawn from the seed, each that fits whole into the sixty operations, each a tree with its children and one act on it (an append, a clear, a move, a flat drop, an element or a tree written over it, a delete, a dump, a load of its dump), with the campaign's undo scopes around stretches of its writes. A round stands there without the reads that the fuzzer's stream has after its set-up and its act: the set-up, the act with its own reads, and every write and commit after it stay, in their order. The campaign holds a read to no more than that both databases answer it alike, and without those reads more rounds, and so more acts, stand in the sixty operations. The draw is apart from every other draw of the run: a run that does not take the scene is the run that its seed gave before there was one, and the streams of the workloads of a run that takes it are those of the run without it, after the scene's. `engine wipe` and `engine planted` have no run with the scene. A block of the scene is a block like any other. A report counts the runs that took the scene, the blocks committed in which the act of a round wrote (a dump writes nothing), and the crash states recovered of a crash while such a block was being committed ("states of a crash inside an act of the scene", and those of them that are at the block of the act), of a crash during a flush of the pending drops that the stream of the scene asks for, and of a crash while such a block is the last one. Each act has four counts under its name ("the scene's flat drop: ..."): its rounds in the streams of the runs, its operations that the database took, the blocks committed with it, and the states of a crash inside it. |
| The steps between | A flush, a checkpoint of the database (through GroveDB's `create_checkpoint`, or through the engine's `Db::checkpoint` with write-back catching up before it always or never) and the deletion of the oldest, a wipe, a write with no transaction beside the open block, which the block's commit is then refused for where the two conflict (the engine can refuse as the same conflict the read by which the campaign looks at the block before its commit, as it does for a block that holds a move: the campaign then expects no block, both databases have to refuse the commit and make no version, and the report counts it), a pause of a few milliseconds, a close and a kill; in a run with faults, a planted fault. Fewer of them inside a block than between two. |
| A lineage | One database, and sixty steps on it, over as many sessions as its closes, its kills and its faults make. |
| A run | Up to four lineages: the first begins with no database, and each of the others with a state that a crash of an earlier one left, up to two crashes deep. |
| A burst | One to six steps, during which the three threads of the database work beside the workload. Between two bursts every thread that is about to change a file waits, and the crash images of the burst are gone through. |
| The faults of a run | By its seed: none for two seeds in four, failing syncs for one, and for one a fault of every kind: a sync, a write, an operation on a name, or a device that is full for three writes. A fault fails the next call of its kind, whichever of the four threads makes it. |
| A crash image | The file system after one operation, of any of the four threads, that changed what a crash can leave, with the thread that made it. And the file system as it is when the campaign has the answer of a call that changes what is expected of a crash: a commit, a write beside a block or a wipe that published or was refused, a flush, a flush of the pending drops that committed, the creation or the deletion of a checkpoint, an open, a close. The first is held to what was expected while its call ran, the second to what is expected from the answer on. A change that another thread of the database makes between the return of the call and that image is in it: where it made good what the call had answered for and not done, the files as the call left them are held only to what was expected before the answer. |
| A crash state | What one crash plan leaves of an image. The plans are those the store's campaign picks, where they are at most twenty-four. Of more: the state with no unsynced change and the one with every change; the eight plans of a file system that writes in order that are nearest to the image as it stands, which have its newest change lost or cut short; and fourteen of the others, at even distances. An image here can have hundreds of unsynced changes, of four threads, and the store's choice grows with the square of their number (`--plans N` takes another number, and `--plans 0` the store's choice whole). After every burst, and when a session is killed, the states of a crash at that moment are gone through once more, and held to what is expected then. A state that was recovered before in its lineage is not opened again: what it held is held to what is expected then, and it is opened again where the lineage has reached subtrees since. |
| A recovery | The engine's open and GroveDB on it, as a node opens its database. The version it is at is that of a block; the root hash and every record a walk from the root tree reaches are that block's (a record that the walk lists as one it reached and again as left behind is one record: the walk is told the subtrees of later blocks too, and lists the keyed children of a tree that keeps flat records so once a later block has written a tree of nodes over the tree; the report counts them); the engine's physical invariant checker finds it sound, beside the threads of the open database and again after a close and a second open, with the stored hashes of the nodes held to Merk's rules for a check (each made again and compared, but for the value hashes that those rules take as they are stored). In a run on grove versions 1 to 3 the rules name the value hash that the delete of a tree with elements can leave there ([engine.md](engine.md#the-value-hash-that-a-delete-leaves-on-grove-versions-1-to-3)): it is no violation, and the report of the campaign counts how often a check named one ("value hashes a delete left, as the checks named them", which is not printed where it is none). In a run on a later version it is a violation. Inside a flush of the pending drops, which commits more than once, it holds what a copy of the files of the database that is never crashed held at that version of its flush. |
| The checkpoints | In every state, each checkpoint that was made opens as a database of its own, at the version of its block and with that block's root hash and records, and is sound. One whose creation had not returned is whole in that way or not there, one that is being deleted is whole, marked as being removed, or gone, and one whose deletion has returned has no directory. A lineage that begins with a state that a crash left has the checkpoints of that state, and what the crash left of one that it cut short (no directory, one that holds no database, one that is marked) stays what it was. |
| Again | One state in sixteen goes on: it takes a block and a flush with the thresholds of a session, is closed and opened again, and is at the version after the one it recovered to. So does each of its checkpoints, with a block of its own, and each is found as it was recovered when its turn comes: none changes another. |
| The floor | No state is at a block before the last that a flush, the creation of a checkpoint, a commit of a session that syncs with every commit, a close or an open made durable, nor below the version that the durable part of the same or an earlier image of the same file system recovered to, which can be that of the block being made. Inside a flush of the pending drops in a session that syncs with every commit, the state with no unsynced change is one version behind the state with every change at most. |
| A crash that loses nothing | The state with every unsynced change, which is what a killed process leaves, is at the last block or at the one that is being made, and not below the version the database had reached. A session that is killed is followed by an open, which finds the database there. The kill makes nothing durable: the file system stays as the process left it, and a crash before that open has returned may leave any block from the floor on. |
| A close | The drop of GroveDB's handle, as a node closes its database: it answers nothing. A close that a fault can have failed raises no floor. A panic of a background thread of the engine is known by the panic hook of the process and is a violation of the session that was open. |

### The threads, and the cleaner's turns

Every crash image is taken with the thread whose operation made it: the caller's, write-back's, the reclaimer's or the cleaner's. A report counts the write boundaries that each of the four made and the crash states recovered at a change of each, for example "write boundaries made by the cleaner's thread" and "states of a crash at a change of the cleaner's thread", beside what the engine says its background work did ("passes of the cleaner", "blocks moved by the cleaner", "values moved by the cleaner", "segments deleted by the cleaner", "table checkpoints", "dropped subtrees reclaimed"). It counts them by what the workload was doing as well: "states of a crash during the commit of a block", "during a flush", "during the making of a checkpoint", "during a wipe" and so on. The images taken when a call had answered are counted apart from the write boundaries. These counts are of one campaign and are not the same in a second one from the same seeds.

### A database with the mark of a restore that did not finish

No workload of the campaign restores a database by state sync, so no block holds the mark of a restore that did not finish (`GroveDb::has_incomplete_restore`). The mark is part of what a state is compared by: a crash state that held it would be at no block, and is a violation before the checker is asked. The checker is never run over a database that holds the mark, in which it reports value hashes by design.

How the mark is left where a commit fails or a process stops is held on the campaign's databases by the tests of `lignin-testkit/tests/engine_restore_mark.rs`: a later commit of a session that fails, a process that stops during a session, and a commit of a session that is published and answered with an error. A database that is left with the mark says that it holds a restore that did not finish, starts no session, and has nothing for the checker to find but those value hashes. Where the process stops, what the killed process leaves has the mark, and a machine that stops then leaves a database with the mark or the database as it was before the session.

### What it costs

A crash state costs an open of the database, a walk of its grove, the physical checker twice and a second open, and the same for each checkpoint it has. One state in sixteen goes on, which costs a block, a flush and two opens more for the database and for each checkpoint that is whole. A lineage pays this once for each distinct state it recovers, and once more for a state that a later crash leaves again after the lineage has reached more subtrees. A state that was recovered before costs the making of its files from the image, to see that it is the same, and a comparison with what is expected then. A flush of the pending drops costs one open more for each change that a copy of the files makes during it.

### Reading a violation

```text
VIOLATION: seed 1, lineage 0, after step 25, a crash at write boundary 102 of session 1: the recovered state is no committed version: the database opened, and it is at point 3 (version 5): expected is a block from point 4 (version 6) to point 4 (version 6), or the one being made (version 7)
  when the image was taken: points 4 to 4 or the block being made (version 7), during a wipe, at a change by the caller's thread
  the crash kept: CrashPlan { names: [], changes: [Survivor { change: 0, tear: None }] }
  the files of the state: /tmp/states/seed-1-lineage-0-session-1-boundary-102-violation-0
  the last steps: Write(Insert), commit, Batch, flush, wipe
to make the workload of that run again: lignin-crash engine seed --seed 1
```

A point is a block of the lineage, by its place in the model's list, and the version is the engine's. The first line says where in the lineage the crash came and what was found; the second what the model expected when the image was taken, what the workload was doing then, whether the image is of a change or of no change (the moment a call had answered, or the end of a burst), and which thread made the change or the last one before; the third which of the unsynced changes the crash kept, as `lignin_io::sim` names them. The directory is a new one (a name that is taken gets `-2`, `-3` and so on). It holds the files of the state, as the crash left them and before any open, under the paths the campaign uses (`db`, `checkpoints/N`), two names of one file as hard links of one file, and a file `VIOLATION.txt` with these lines but for the last: `lignin verify` and the engine open them. Where the files could not be written, the report says why in their place. The last command makes the streams of the run again, and not its crash states. A violation with no boundary was found in a database that was not crashed. A panic of the engine is a violation of its own kind, and its own message and place are on standard error.

### What the engine campaign leaves to others

The module documentation has the list ("What is not in it"). In short: no state is recovered with faults injected into the recovery; a flush of the pending drops is made only in a session into which no fault was injected, after a kill and an open where one was; a database is closed by the drop of GroveDB's handle, which answers nothing; the streams have no conversion of a tree in a transaction of its own, and on grove versions 1 to 3 none that appends to a tree; no lineage restores by state sync; one thread commits; of the crash plans of an image twenty-four are taken unless a run is told another number; and no durable byte is damaged.

## The engine crash campaign over a page store

The same campaign, with `--over-a-store`, holds the engine that writes into a page store (`LigninEngine::open_over_a_store`): GroveDB on the engine's writer, which keeps nothing in the database and writes into a page store in the directory `pages` under the database's. The module documentation of `lignin-testkit::crash::engine` has the contract ("Over a page store"); this is how it is run and read.

A commit of such an engine appends one group to the store's log and makes nothing durable. A flush syncs the log. A hand-over makes the commits since the last one into pages by one write-back and cuts the log behind it. A close writes nothing. An open of a store that is there is its recovery, which makes the commits of the log into pages.

### Running it

```text
cargo run --release -p lignin-testkit --bin lignin-crash -- engine run --over-a-store --points 1000000 --jobs 4 --save /tmp/states
cargo run --release -p lignin-testkit --bin lignin-crash -- engine run --over-a-store --writes-in-flight 4 --runs 100 --jobs 4
cargo run --release -p lignin-testkit --bin lignin-crash -- engine run --over-a-store --faults all --runs 100 --jobs 4
cargo run --release -p lignin-testkit --bin lignin-crash -- engine seed --over-a-store --seed 7 --calls
cargo run --release -p lignin-testkit --bin lignin-crash -- engine planted --over-a-store --jobs 4
cargo run --release -p lignin-testkit --features planted --bin lignin-crash -- engine planted --over-a-store --defect writer --jobs 4
```

| Option | What it does |
| --- | --- |
| `--over-a-store` | `run`, `seed`, `planted`: the engine of every database of a run writes into a page store. |
| `--writes-in-flight N` | How many writes of a write-back are in flight at once; one without it. |
| `--log-file-bytes N` | The bytes at which a file of the store's log is full. Without it the sessions of a lineage take by turns the megabyte of the store's own, two kilobytes and eight. |
| `--hand-over-at N` | The bytes of groups at which the commit that brings them there hands the commits over, or `never`. Without it the sessions take by turns every commit, four kilobytes, and never. |
| `--faults KIND` | The faults of the run, `syncs` or `all`, planted in the store. A run over a page store plants none unless it is asked. |
| `--past-violations` | A run that finds a violation does not end the campaign: the report lists the seeds of such runs by what the first violation of each says. |
| `--digests` | Two digests of the first lineage of every run, behind the report and behind the line of each defect of `planted`: of its blocks, and of the fingerprints of its store in the images that the campaign takes where it says what is expected of a crash from then on (`Watcher::acknowledge`); the images that it takes of the file system as it is behind a burst are not among them. Two runs of one seed with no fault and no violation have both in common, so a run with a defect planted that has the digests of the run without it has the digests of that run's first lineage: of the blocks that the first lineage committed and of what its store held in those images. They say nothing of the lineages behind the first. |
| `--calls` | Every write boundary of a run that has an image, on a line, the first 4000: the lineage, the session, what the workload was doing, the call, the part of the store it was made on, and where a crash there falls. The last steps of a violation are then the whole history of its lineage, each operation in full. |
| `--no-readers-beside` | No reader reads beside the open block. A run draws the same steps with and without the readers, and its first lineage commits the same blocks; it does not write the same bytes into its store: the commit of a block beside which a reader has read the grove appends another group than the commit of that block with no reader. A campaign is to have runs of both kinds: `lignin-ci.sh crash-engine-store` makes sixteen without the readers. |
| `--no-hand-over-in-a-block` | A lineage hands over only while the open block has written nothing. Without it a lineage hands over also between a block's write and its commit, by a step of its own and by a write beside the block that brings the commits to the size at which they are handed over. |
| `--crash-in-the-create` | The first lineage of a run begins with no database, so that the open which makes the database and its store is crashed like every other. Off without it. |

### What differs in a run

| | |
| --- | --- |
| The databases | Both write into a page store: the one that is crashed and the one that is not, which hands over at the same size so that the two logs hold the same commits. The database in the directory is opened beside the store with its three threads and holds nothing of what the engine wrote. |
| The steps | Such an engine refuses a wipe and a checkpoint by name. A lineage hands over in their place and in the place of the deletion of a checkpoint, also while the open block has written: a hand-over then falls between a block's write and its commit, by such a step or by a write beside the block that brings the commits to the size at which they are handed over. A lineage ends with its stream, where another wipes its database. |
| Left out of a stream | A flush of the pending drops, whose drop records such an engine does not drain, and a read of a chunk that names its subtree by the prefix alone. A report counts both. |
| The first lineage | Begins with a store that was made, with every change of its making durable. The engine's own making of a store is not what a node runs: `--crash-in-the-create` is a switch for the lineage that begins with no database, and is off. |
| What is durable | No commit. A block is durable once a flush or a hand-over that was called behind it has answered `Ok`, or an open has returned. |
| A distinct state | Two crash states are one where the files of their stores hold the same: the same names from `pages` down, with the same bytes. The files of the database in the directory are left out: the engine reads nothing there of what it wrote, and the three threads of that database change them at moments that are the machine's, so that with them one state of a store would be counted as many. |
| A recovery | The open, which makes the commits of the log into pages. The version of the writer is that of a block that may be there, and the root hash and the records are that block's. The engine's checker finds the database in the directory sound, beside its threads and after a close. The engine is then opened once more and closed: what that second open holds is what the first held, and the store that the close left is held to its own check (`lignin_store::v2::Store::verify`) and walked from the entry of the root Merk through every Merk that an element hosts and through the flat tree. The record of an element names each Merk that the element hosts with the tree type that the element gives it. Every page of the store's table is reached by that walk or by the Merk of a drop record: the delete of a tree leaves a drop record in the flat tree, which names the root of the tree's Merk, and the pages that held nothing but the tree stay in the table until the record is drained. A report counts them ("pages of recovered stores that only the Merk of a drop record reaches"), and a page that neither reaches is a violation. |
| The images between two looks | The campaign looks at the crash images after every burst, and where a session ends or does not open. Between two looks there are those of 1,024 changes at most, and beside them the images of no change, which the campaign asks for itself where it says what is expected of a crash from then on. A change that is made while the images of that many changes are held has none, so a database that writes its pages over and over in one call does not fill the memory of the run with images. A look that finds such changes is a violation by name, and its lineage ends; a report counts the changes that have no image ("write boundaries with no crash image: more than are kept between two looks") and the looks at the images of more changes than a quarter of the bound ("looks at the crash images of more changes than a quarter of the most that are kept"). |
| The trials | Behind every commit of a session the database tries an open and a hand-over of what it holds. A trial that is refused is the error of that commit, which was published, and is a violation. A report counts the trials ("trials of an open behind a commit"). |
| Again | One state in sixteen goes on beside RocksDB. The commits of its lineage up to its version are made in a RocksDB grove, each with the rule of the flat drops around its operations, and the two hold the same root hash and records. Both then take one block: an item under the root, under a plain tree that the pages of the store held when the state was opened, and under one that only its log held, where there is one. The engine commits, hands over, is closed and opened, and the two hold the same again. |
| A commit refused by name | The writer refuses a commit whose group its log does not take yet, by one of four names (`Rows`, `Unlinked`, `Unhosted`, `Host`). Such a commit has not happened: the block ends, the stream goes on behind it, the other database has to refuse its commit by the same name, and a report counts the blocks by the name. Every other error of a commit with no fault injected is a violation. |
| Readers beside the open block | At one step in four while the open block has written, and behind one rollback in two of such a block, two readers read the whole state in both databases and are held to the block that was last published: one with no transaction and, in one block in three, one on a transaction that was begun before the block's and takes no write. Nothing that an open transaction wrote, or that one wrote which was rolled back, is in what they are answered. |
| The faults | The first call of the file layer on each of the two newest files of one part of the store fails, in a call of the database that is made with the fault armed, a flush and a hand-over behind one commit that is neither synced nor handed over: a write to the log in a commit; the sync of a flush; in a hand-over the sync of the log, a write and the sync of a page file, and a write to the journal and its sync. A call in which a sync failed answers an error, or it is a violation, and behind it the database takes no commit: a write with no transaction is refused and makes no version, or it is a violation, and the session is left. A call in which the write failed that it answers for, the append of a commit's group or of a hand-over's record, answers an error. Where a later write of the same file failed, the turn of the log behind the group or what the cut of the log writes behind the hand-over, the call answers `Ok`, which a report counts, and what it answered for stands. Behind a write that failed the store may take the next commit or refuse it. The next open of the lineage finds the last block that was published, and so nothing of a commit that was refused, and no state is below what was durable before the fault. |

### Where a crash falls

A report has, for each of these, the write boundaries and the states that were recovered for the first time ("over a page store: write boundaries at ..." and "over a page store: states of a crash at ...").

| Where | What the call is |
| --- | --- |
| The append of a commit | The group of a commit is appended to the store's log. |
| A turn of the log inside a commit | The group that fills the file which takes groups turns the log to the next file by one append to it. |
| The cut of the log by a commit that finds no file ready | The commit cuts the log first, and its group is appended then. |
| The sync of the log by a flush | The sync behind the commits. |
| A hand-over | Five places, in the order of a write-back: the sync of the log before its pages; a write of pages; the sync of a page file; the append of its record to the journal; the sync that puts the record in force. |
| The cut of the log behind a hand-over | |
| An open of a store that is there | By what it changes: its log, its journal, its pages (the commits of the log made into pages), its manifest, another name of it. |
| The making of a store | Only with `--crash-in-the-create`. |
| A close | A close of such an engine writes nothing to the store: the count says so. |
| A change of the database in the directory | Of the database that is opened beside the store. |

### The planted defects

`engine planted --over-a-store` plants the defect of such a run and requires the campaign to find it: `open-answer`, a reader with no transaction beside the open block that is answered by the transaction of that block. Behind it the command plants the defects of the page store and, in a build of the kit that has them, the faults of the engine's writer that the campaign finds within a few seeds.

In a build of the kit with the feature `planted`, a run can have one rule of the engine's writer taken out (`lignindb::writer::Fault`): `--defect writer:NAME` plants the fault `NAME`, and `--defect writer` each of them in turn. The fault is planted for the thread of the run, so in both databases and in every open of a state that a crash left, and every violation of a run in which the writer came to a place of the rule fits it; the control, the run of the same seed with no fault, has to find nothing. A line of the command says of a fault that was not found in how many of its runs the writer came to the rule. The feature is off by default: with it every writer of the build asks at each of its rules whether a fault is planted, and the kit is built beside binaries that are measured.

Two lists of those faults are required in such a build, and `lignin-ci.sh crash-engine-store-planted` runs both: `planted --over-a-store` plants, behind `open-answer`, the faults that the campaign finds within a few seeds (`cli::REQUIRED_OF_THE_WRITER`), and `planted --over-a-store --flat-records` those that it finds so only where its runs take the scene of trees that keep flat records and have keyed children (`cli::REQUIRED_WITH_THE_SCENE`).

### The plants of the page store

The store's own campaign takes each rule of the store out in turn and makes each sync of its files lie (`lignin-crash v2 planted`, above). Here the same forty defects are planted under GroveDB and the engine's writer: `--defect store:NAME` plants the rule or the sync `NAME`, and `--defect store` each of them in turn. A rule is out in every store of a run, from its first open on: in the database's, in that of the database which is not crashed, and in each open of a state that a crash left. So every violation of such a run fits the defect, the control has to find nothing, and the command cannot say whether a store came to the rule.

`planted --over-a-store` requires the fourteen that the campaign finds within three seeds (`cli::REQUIRED_OF_THE_STORE`): the rules `reserved`, `free-places`, `log-first`, `pages-first`, `file-named-first`, `above-covered`, `ready-named`, `before-first` and `start-goes-on`, and the five syncs `log-sync`, `journal-sync`, `pages-sync`, `manifest-sync` and `dir-sync`.

The other twenty-six are found by the store's own campaign, which makes what they are of. An engine over a page store does not, or its runs do not come to it:

| What the rule is of | Rules |
| --- | --- |
| A load: the commits of such an engine adopt no pages | `load-first` |
| A base: its writer makes write-backs and cuts the log, and no base; nor does it make holes | `base-as-recorded`, `clean-free-map`, `base-pages-first`, `base-kept`, `journal-cut`, `punch-free` |
| A pin or a checkpoint: such an engine refuses a checkpoint by name | `pinned-kept`, `taken-back`, `release-alone`, `pin-pages-first`, `pin-log-first`, `release-durable`, `marker-first`, `names-last`, `one-name`, `guard-asked`, `released-first`, `markers-hold`, `groups-copied`, `copy-synced` |
| The making of a store, which a lineage crashes only with `--crash-in-the-create` | `manifest-last` |
| A record of a kind that this version does not give: nothing here writes one | `known-kinds` |
| A cut of the log that leaves a file which no durable record covers: the writer cuts behind a hand-over, whose record covers every commit, and twenty-four runs with files of a kilobyte and no hand-over but those of the steps did not come to another | `log-cut`, `closed-once-durable` |
| A reader that holds a state of the table while two hand-overs free and give out its places: forty runs did not come to it | `held-tables` |

### The faults of the writer that are not required

A survey plants every fault of the writer in turn: `planted --over-a-store --defect writer --digests`, and the same with `--flat-records`, twelve runs each. With `--digests` a line has the two digests of each run's first lineage, which are held to those of the run of the same seed with no fault; with `--report` it has the counts of the runs. The survey is in no CI job. When the writer lifts one of its refusals by name, the whole survey is made again, and a fault that it then finds within a few seeds is required from then on. The lists below are of a survey whose runs kept a hand-over out of an open block (`--no-hand-over-in-a-block`), but for the faults of a transaction that goes onto the pages of another epoch, which only a hand-over inside a block comes to.

Every fault is planted and found by a test of the writer itself, which is named beside it here, by its file under `lignindb/src/` and its name.

**Found, but not within a few seeds.** `RewindKeepsDates` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`) by the usual draw; with the scene `DroppedMerkNamedStill` (`writer/tests/fold_model/driven.rs`, `the_histories_that_showed_a_rule_missing_are_held`), `NoNodeBesideFlatRecords` (`writer/tests.rs`, `the_data_column_may_hold_a_node_from_the_first_write_of_one_on`), `RemovalLeavesFlatRecord` (`writer/tests.rs`, `a_key_removed_under_a_tree_that_keeps_flat_records_takes_the_flat_record_under_it`).

**The writer came to the rule, and the run has both digests of the run with no fault** (68 faults, in twenty-four runs each; to the rule of `HostInPartToTheLog` and of `HostOfItsCellInPart` it came in none of those, and in one run more whose digests were not taken):

| The writer's test | Faults |
| --- | --- |
| `writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map` | `ApplicationKeepsStamp`, `CommittedReadShowsItsWrites`, `CursorReadsTheNewestView`, `KeepTakesWhatIsThere`, `KeptValueUndated`, `LengthOfThisWriteAlone`, `LengthUnnoted`, `MadeWhateverCameBefore`, `MadeWhateverTheStamp`, `OwnWriteNotAskedByKey`, `RewindKeepsStamp`, `StampIgnored` |
| `writer/tests/fold_model/driven.rs`, `the_histories_that_showed_a_rule_missing_are_held` | `BelowADropByTheGroupAlone`, `DropBesideTheRecordThatNamesIt`, `LeftMerkLookedThroughAsThePagesTakeIt`, `RootByThePrefixOfTheRecord`, `RowsLeftWhereAnotherMerkStands`, `RowsOfAMoveBackLeft`, `UnlinkedAsItWasLeft`, `UnreachedBelowADropStays`, `UnreachedOfAHostedMerkLeft` |
| `writer/tests/disk.rs`, `a_node_under_a_drop_for_one_alone_and_a_drop_record_of_one_alone_are_named` | `NoMerkUnderADropForTheViews`, `UnderADropForTheOpenAlone` |
| `writer/tests/hand_over.rs`, `a_host_that_names_its_merks_in_another_order_is_told_to_the_new_pages` | `HostsToldOnce`, `StatedAnewUnnamed` |
| `writer/tests/hand_over.rs`, `a_host_whose_own_entry_a_commit_makes_whole_is_stated_once` | `NodeStatedTwice`, `TieBeforeTheHosts` |
| `writer/tests/hand_over.rs`, `a_merk_that_a_move_lets_go_below_the_moved_one_is_named_by_no_page_after_it` | `LetGoBelowAMoveUnstated`, `PagesSayWhatIsEntered` |
| `writer/tests.rs`, `a_flat_record_written_under_the_key_of_a_node_takes_the_node` | `FlatRecordLeavesNode` |
| `writer/tests.rs`, `a_node_put_under_a_tree_that_keeps_flat_records_takes_the_flat_record_under_its_key` | `NodeLeavesFlatRecord` |
| `writer/tests/disk.rs`, `a_batch_behind_a_hand_over_states_a_host_again_with_what_it_hosts` | `PagesOfAnotherEpochUnasked` |
| `writer/tests/disk.rs`, `a_batch_that_no_merk_stages_is_named_by_the_dry_run_and_refused_by_each_open` | `UnstagedToTheLog` |
| `writer/tests/disk.rs`, `a_commit_that_a_log_does_not_take_is_refused` | `NoTie` |
| `writer/tests/disk.rs`, `a_group_that_states_a_node_and_not_the_record_over_it_is_refused_by_an_open` | `NoWayToTheLog` |
| `writer/tests/disk.rs`, `a_host_that_keeps_its_cell_over_a_root_that_moves` | `HostOfItsCellInPart` |
| `writer/tests/disk.rs`, `a_rewind_behind_a_hand_over_puts_back_entries_with_the_places_of_its_pages` | `UndoOfThePagesBefore` |
| `writer/tests/disk.rs`, `the_dry_run_of_the_open_names_the_groups_in_part_that_an_open_does_not_tell` | `HostInPartToTheLog` |
| `writer/tests/disk.rs`, `without_the_way` | `WayNotBroughtToTheLog` |
| `writer/tests/fold_model/driven.rs`, `a_move_that_leaves_a_merk_with_no_host_under_another_prefix_is_refused_at_the_commit` | `MerkWithNoHostMoved` |
| `writer/tests/fold_model/driven.rs`, `a_tree_above_a_merk_with_no_host_is_dropped_only_behind_the_hand_over_of_its_letting_go` | `TreeAboveAMerkWithNoHostTaken` |
| `writer/tests/fold_model/driven.rs`, `each_statement_of_a_node_that_a_batch_does_not_write_is_found_through_the_writer` | `RootOfTheCellStated` |
| `writer/tests/gens.rs`, `a_merk_that_is_written_by_handle_beside_a_drop_keeps_its_tight_state` | `ByKeyBesideWhatWasTaken` |
| `writer/tests/gens.rs`, `random_histories_of_subtrees_read_as_the_map_and_end_as_the_conflict_rule_has_them` | `StandingKeptOverACommit` |
| `writer/tests/hand_over.rs`, `a_change_set_that_leaves_a_node_which_hosts_a_merk_is_refused_before_its_commit` | `LeftHostTaken` |
| `writer/tests/hand_over.rs`, `a_clear_whose_commit_states_no_host_is_handed_over_with_the_way_to_the_host` | `WayNotBrought` |
| `writer/tests/hand_over.rs`, `a_drop_by_its_prefix_alone_of_a_merk_whose_node_stays_is_refused_at_the_commit` | `DropLeavesItsHost` |
| `writer/tests/hand_over.rs`, `a_host_of_a_merk_below_a_moved_one_is_stated_behind_a_hand_over_as_the_pages_have_it` | `MovedMerkByThePrefixOfItsRecord` |
| `writer/tests/hand_over.rs`, `a_merk_that_a_hand_over_wrote_is_known_to_hold_its_nodes` | `NoNodeOfAMadeMerk` |
| `writer/tests/hand_over.rs`, `a_merk_that_is_moved_and_then_dropped_keeps_a_node_that_a_commit_stated_alone` | `DroppedWhereItsRecordSays` |
| `writer/tests/hand_over.rs`, `a_merk_that_is_stated_anew_has_its_tree_type_in_the_new_pages` | `MadeMerkUnnamed` |
| `writer/tests/hand_over.rs`, `a_merk_whose_commit_states_nothing_of_its_host_is_handed_over_with_the_way_to_the_host` | `HostLeftOutUnowed` |
| `writer/tests/hand_over.rs`, `a_merk_with_nothing_in_it_that_the_record_of_its_host_names_no_more_leaves_with_the_commit` | `GoneHostKeepsItsMerk` |
| `writer/tests/hand_over.rs`, `a_new_root_in_one_of_two_merks_of_a_node_that_its_batch_does_not_write_is_handed_over` | `PutNamesOneMerkOverItsCell` |
| `writer/tests/hand_over.rs`, `a_node_that_is_left_with_a_link_to_a_host_that_the_tree_keeps_is_taken` | `LeftWithWhatTheTreeKeeps` |
| `writer/tests/hand_over.rs`, `a_node_that_its_change_set_links_nowhere_marks_its_merk_and_is_handed_over_as_a_flat_row` | `MadeUnlinkedUnmarked` |
| `writer/tests/hand_over.rs`, `a_record_that_no_node_links_is_handed_over_as_a_flat_row` | `UnlinkedLeftAsEntries` |
| `writer/tests/hand_over.rs`, `a_refused_commit_leaves_a_merk_that_it_would_let_go_as_the_transaction_entered_it` | `LetGoKeptOverARefusal` |
| `writer/tests/hand_over.rs`, `a_root_that_does_not_link_the_root_of_the_pages_is_refused_at_the_hand_over` | `RootOfThePagesLeft` |
| `writer/tests/hand_over.rs`, `the_record_that_a_commit_makes_of_a_host_is_the_newest_one_whatever_is_noted_of_its_key` | `HostByTheNoteOfItsKey` |
| `writer/tests/hosts.rs`, `each_rule_of_the_open_through_the_host_that_is_taken_out_fails` | `NamespacesLeftOut` |
| `writer/tests/left_out.rs`, `a_mark_under_an_element_that_has_the_place_is_not_passed_over` | `PlaceUnasked` |
| `writer/tests/left_out.rs`, `a_marked_merk_that_its_host_leaves_out_while_it_is_emptied_is_named_with_no_root` | `LeftOutUnnamed` |
| `writer/tests/looks.rs`, `a_first_mark_of_a_merk_under_an_element_is_stated_by_its_commit` | `HostNotBrought` |
| `writer/tests/looks.rs`, `a_removal_of_the_node_of_the_root_leaves_its_merk_with_no_root` | `RemovalOfTheRootSaysNothing` |
| `writer/tests/looks.rs`, `a_value_stated_over_a_node_that_hosts_is_dated_at_the_read_of_its_batch` | `StatedOverAHostUndated` |
| `writer/tests/moves.rs`, `a_move_states_the_merk_under_an_element_that_names_none` | `MoveSaysNothingOfWhatHangs` |
| `writer/tests/moves.rs`, `every_merk_is_as_the_map_has_it_where_trees_are_moved` | `HostedByThePrefixOfTheRecord` |

**The run wrote other bytes or committed other blocks, and broke no rule of the campaign** (five faults):

- `StandingKeptOverAnEnter` (`writer/tests/gens.rs`, `random_histories_of_subtrees_read_as_the_map_and_end_as_the_conflict_rule_has_them`), `MetReadsByIdentity` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`): operations of a block are refused that the run with no fault takes, in both databases alike. What an operation answers is held to no reference here ("What it leaves to others").
- `AnewUnsaidToTheLog` (`writer/tests/disk.rs`, `a_merk_that_is_stated_anew_has_its_tree_type`), `SaidOtherwiseToTheLog(RowTreeType)` (`writer/tests/disk.rs`, `of_many_pages`), `SaidOtherwiseToTheLog(RowMark)` (`writer/tests/disk.rs`, `of_many_pages`): the log or the pages hold another tree type or another mark, and no answer of the grove depends on it in these runs.

**No run came to the rule** (28 faults). Two are of the writer's page store in memory, which the engine over a store on a file does not run: `TrialIntoTheStore` (`writer/tests/hand_over.rs`, `a_hand_over_that_is_tried_answers_as_the_hand_over_and_changes_nothing`), `WriteBackIntoTheStore` (`writer/tests/hand_over.rs`, `a_hand_over_that_fails_in_its_write_back_leaves_the_store_as_it_was`). The others stand behind a commit that the writer refuses by name for now, and are the first to look at when that refusal is lifted, or need what the runs seldom have:

| What stands before the rule | Faults, each with the writer's test |
| --- | --- |
| The refusal `Rows`: a move or a clear of a subtree. A move is refused before that, where it asks the pages what is entered below a subtree | `MoveKeepsWhatStoodThere` (`writer/tests/moves.rs`, `every_merk_is_as_the_map_has_it_where_trees_are_moved`), `MoveLeavesFlatRecords` (`writer/tests/moves.rs`, `every_merk_is_as_the_map_has_it_where_trees_are_moved`), `MoveLeavesOwnWrites` (`writer/tests/moves.rs`, `every_merk_is_as_the_map_has_it_where_trees_are_moved`), `OldHostKeepsItsCell` (`writer/tests/hand_over.rs`, `a_node_that_a_move_takes_its_merk_from_and_that_is_put_again_names_it_no_more`), `OldHostUnstated` (`writer/tests/fold_model.rs`, `reached`), `AsReadWhateverWasTaken` (`writer/tests/gens.rs`, `random_histories_of_subtrees_read_as_the_map_and_end_as_the_conflict_rule_has_them`), `RemovedBelowADropLeaves` (`writer/tests/fold_model/driven.rs`, `the_histories_that_showed_a_rule_missing_are_held`), `StandingsOfThePagesBefore` (`writer/tests/hand_over.rs`, `a_merk_that_a_commit_cleared_and_a_transaction_moved_keeps_its_flat_records_over_a_hand_over`) |
| The refusal `Unlinked`: a record that no node links | `NodeOfThePagesUnasked` (`writer/tests/fold_model/driven.rs`, `the_histories_that_showed_a_rule_missing_are_held`), `LeftHostCommitted` (`writer/tests/hand_over.rs`, `a_change_set_that_leaves_a_host_is_refused_at_the_commit_where_the_scope_that_was_met_is_rolled_back`), `LeftHostBeforeAConflict` (`writer/tests/hand_over.rs`, `a_change_set_that_leaves_a_host_behind_a_commit_outside_is_answered_as_a_conflict`), `MarkLeftAtCommit` (`writer/tests/pending.rs`, `no_commit_is_taken_while_a_pending_mark_stands`), `RewindKeepsMarks` (`writer/tests/pending.rs`, `a_rewind_takes_back_what_was_done_to_the_marks_behind_it`), `MergeForgetsItsWrites` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`) |
| The refusal `UnderNoTree` and `Unhosted`: a Merk that no element hosts | `NodeBehindTheHandOverOfAMerkWithNoHost` (`writer/tests/hand_over.rs`, `a_hand_over_that_is_tried_answers_as_the_hand_over_and_changes_nothing`), `TakenHostKeepsItsMerk` (`writer/tests/hand_over.rs`, `a_merk_whose_host_a_record_took_is_named_among_the_namespaces_at_the_hand_over`) |
| Two transactions, one of which a commit of the other has met | `FoundEnterForgotten` (`writer/tests/gens.rs`, `random_histories_of_subtrees_read_as_the_map_and_end_as_the_conflict_rule_has_them`), `RemovedChildLinked` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`), `NoChildLaid` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`), `RemovalOfNothingUndated` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`) |
| A cursor that steps from no key into the subtrees beside its own | `BesideAsksThePagesAlone` (`writer/tests/model.rs`, `each_rule_that_is_taken_out_fails_against_the_map`), `BesideCountsNodesAlone` (`writer/tests/cursors.rs`, `each_kind_of_record_is_counted_beside_a_subtree_on_each_side`) |
| A flat record under the key of the root node of its Merk | `RecordOverTheRootSaysNothing` (`writer/tests.rs`, `a_flat_record_that_takes_the_node_of_the_root_leaves_its_merk_with_no_root`) |
| The hand-over of a deleted tree that holds nodes which a commit of the same group stated | `HostOfADroppedMerkAsItsPage` (`writer/tests/hand_over.rs`, `a_host_in_a_dropped_merk_is_given_with_what_the_commits_said_it_hosts`), `WayFromTheRootOfThePagesAlone` (`writer/tests/hand_over.rs`, `a_host_in_a_dropped_merk_is_given_with_what_the_commits_said_it_hosts`), `UnderNothingStays` (`writer/tests/fold_model/driven.rs`, `the_histories_that_showed_a_rule_missing_are_held`) |

Two faults are means of the writer's tests and take no rule out: `CommitFailsInItsLay` (`writer/tests.rs`, `a_commit_that_fails_in_its_lay_leaves_the_published_view_as_it_was`) ends a commit by a panic, at which a run stops; `PagesOfAHandOverGivenLate` (`writer/tests/disk.rs`, `a_transaction_that_comes_to_a_view_before_it_is_given_its_pages_lacks_nothing`) gives the pages of a hand-over to no open transaction.

### What it leaves to others

- The making of a store by the engine, a wipe, a checkpoint and the drain of the drop records: the engine over a page store has none of them yet. Until it drains, its store grows by the pages of every tree that is deleted. Once it does, a store in which a drain has run to its end has no page that only the Merk of a drop record reaches: that count is then held to zero behind a drain.
- What an operation of a block answers: the two databases of a run answer alike, and a state that goes on beside RocksDB replays the operations that the database took. The comparison of the two engines over a store holds every answer to RocksDB's ([`test-engines.md`](test-engines.md), "The candidate over a store on a file").
- What no answer of the grove depends on: a record in a spine page that no link leads to, which the store's own check does not read and the walk does not come to; and the tree type and the mark in the row of a Merk that no element hosts and in a drop record.
- A recovery with faults injected, as in the campaign without a store.
- The store alone, with no engine above it: the store's own crash campaign (`lignin-crash v2`).
