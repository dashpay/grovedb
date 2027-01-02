# CI for the LigninDB crates and the engine matrix

LigninDB task OPS-06 ([plan](https://github.com/dashpay/grovedb/issues/1052), [task register 3](https://github.com/dashpay/grovedb/issues/1052#issuecomment-6960583786)).

GroveDB's CI runs on pull requests into `develop`, `master` and the `vX.Y-dev` branches, and into `feat/LigninDB` while that branch takes pull requests, from the workflow files of the pull request's head. This document says which jobs check the LigninDB crates and the two engines, on which platforms, and how to run each by hand. The commands of the LigninDB jobs are those of `.github/scripts/lignin-ci.sh`, which runs from any directory of a checkout; the table gives each job's. The engine matrix is [`test-engines.md`](test-engines.md)'s; the crates a release publishes are [`publishing.md`](publishing.md)'s.

## What a pull request runs

`.github/workflows/grovedb.yml`. The jobs below wait for Detect Changes and run when the pull request changes code (Formatting and Linting on any change of code, the tests unless the change is of doc comments alone): Rust sources, a manifest, the toolchain file, a registry of test engines, the golden corpus, the cost model's directory, the fuzz crate of `lignin-format`, the file by which `lignin-ci.sh test` builds the crates of the engine optimized, the workflow, its action or its scripts.

| Job | Runner | What it runs | By hand |
| --- | --- | --- | --- |
| Test Ubuntu (1/3 to 3/3) | Linux x86_64 | the workspace but the two imported crates `grovedb-bincode` and `grovedb-bincode-derive` (the job Bincode tests them when they change), with every feature, in three shards, with coverage (`cargo llvm-cov nextest`): every suite on its first engine, the LigninDB crates' tests among them, the golden corpus replayed (`lignin-testkit --test golden`), the corpus's streams on RocksDB and on LigninDB side by side (`--test pair_replay`), the differential fuzzer's acceptance test (`--test diff`), the short form of the store crash campaign with its planted defects (`--test crash`) and the short form of the engine crash campaign (`--test engine_crash`, `--test engine_restore_mark`, `--test engine_thread_panic`) | `cargo test --workspace --exclude grovedb-bincode --exclude grovedb-bincode-derive --all-features`, which runs the doc tests too |
| Test *package* on *engine* | Linux x86_64 | each suite on each engine of its registry but the first ([`test-engines.md`](test-engines.md)) | `.github/scripts/engine-suites.sh run` |
| LigninDB on Linux aarch64 | `ubuntu-24.04-arm` | the LigninDB crates' tests, then the tests of Merk's node store and of GroveDB's engine on LigninDB, with the crates of the engine optimized ("The engine optimized where the suites run"), then the check that the two parts below are all of them ("The two parts on macOS") | `.github/scripts/lignin-ci.sh test`, then `lignin-ci.sh test-parts` |
| LigninDB on macOS aarch64, part 1 of 2 and part 2 of 2 | `macos-15` | the same tests, in two jobs beside each other | `lignin-ci.sh test --part 1/2`, `lignin-ci.sh test --part 2/2` |
| LigninDB loom models | Linux x86_64 | the loom models of the buffer pool (`lignin-store` `cache::tests::races`), the write scopes and the snapshots (`lignindb` `scope::tests::model`, `snapshot::tests::loom`), and the pool and the page ids under the real versions, with a page that is freed while write-back holds it (`lignindb` `models`), at the bounds the models set | `lignin-ci.sh loom` |
| | | the library tests of `lignindb` and `lignin-tree` as a release build has them: optimized, with no debug assertions | `lignin-ci.sh release-libs` |
| LigninDB Miri and fuzz targets | `ubuntu-latest` | Miri over `lignin-io` under Stacked Borrows, the ring of its direct I/O path and the buffer pool under both borrow models, and the checksum's software path; a build of the fuzz targets of `lignin-format` | `lignin-ci.sh miri`, `lignin-ci.sh fuzz-targets` |
| Cost model replay | Linux x86_64 | the golden corpus replayed on the cost model ([`cost-model.md`](cost-model.md)) | `lignin-ci.sh cost-model` |
| Golden corpus on LigninDB | Linux x86_64 | the golden corpus of the standard scale replayed on LigninDB and compared with its files ("The corpus gate") | `lignin-ci.sh corpus --engine lignindb` |
| Operator documents | Linux x86_64 | the documents of [`operator/`](operator/) held to the code, and the book's chapters to the documents ("The operator's documents") | `cargo test -p lignin-tools --test operator_docs`, `cargo test -p lignin-testkit --test runbook_rehearsal` |
| Linting | Linux x86_64 | clippy, every target type-checked, and three steps below | |
| | | the feature sets that must build apart | `lignin-ci.sh features` |
| | | the LigninDB crates' documentation with warnings denied, but `lignin-testkit`'s | `lignin-ci.sh docs` |
| | | the order of the crates a release publishes | `.github/scripts/release-crates.sh check` |

"Linux x86_64" is the organisation's self-hosted runners for a pull request from the repository itself and `ubuntu-latest` for one from a fork (the comment at the top of `grovedb.yml`). A self-hosted runner takes its tools from its image and installs none, so the jobs that install a nightly toolchain (Miri) run on `ubuntu-latest` always.

### Both engines on every pull request

A pull request that changes either engine runs the suites of both. Detect Changes does not look at which crate changed: a change of code other than doc comments runs every job above. The RocksDB side is GroveDB's, Merk's and the storage crate's suites (the shards and the per-engine jobs); the LigninDB side is the LigninDB crates' tests, which include the corpus replayed through the LigninDB node store (`lignin-testkit/tests/merk_store.rs`), on all three platforms. LigninDB is registered as an engine of Merk's suite (MERK-08) and of GroveDB's (GROVE-10), so the per-engine jobs run both suites on it: the matrix of `test-engines` is read from the registries, and `Test grovedb on lignin` is one more job of the size of `Test grovedb on pinned-reads` ([test-engines.md](test-engines.md#grovedb-on-lignindb)).

### The corpus gate

The golden corpus is what RocksDB answered at the commit it is pinned to (`lignin-testkit/corpus/README.md`). A replay runs each trace again on a fresh database and compares every step with the file: the cost, the result, the name of an error, the root hash and the bytes of each proof. A file holds the BLAKE3 digest of the whole bytes of every step, taken over the trace (`TraceDigest`), so a difference in any byte of any step fails the replay. Beside it, a trace of the standard scale has a short line for each step, which names the parts of a step that differ, and the million-document stream of a trace of the reference scale has a digest of the steps so far every 1,000 steps, so that the first digest that differs names the interval of the first step that differs. A trace whose file is missing or unreadable fails the replay too, and a replay of a whole scale fails on a file of a trace the plan no longer has.

| Job | Engine | Traces | Fails on |
| --- | --- | --- | --- |
| Test Ubuntu, `--test golden` | RocksDB | the standard scale | a step that differs from the file |
| Golden corpus on LigninDB | LigninDB | the standard scale | a step that differs from the file |
| Test Ubuntu, `--test pair_replay` | both | the streams of the standard scale | a step that LigninDB answers differently from RocksDB, what the two store at the end, and an unsound store at the close |
| Cost model replay | the cost model | the standard scale | a step that differs from the file |
| Corpus of the reference scale (nightly) | RocksDB and LigninDB, a job each | the reference scale, with the two named proofs | a step that differs from the file |
| Corpus from its pinned engine (nightly) | the pinned RocksDB | the standard scale | a file that the pinned engine does not record again as committed |

The job on LigninDB runs `lignin-golden replay --engine lignindb` in a release build. For each trace that differs, the report lists its first five differences. On the standard scale a step whose short line differs is named with the parts that differ, and the first such step is printed in full as LigninDB gave it; on the reference scale a checkpoint that differs names an interval of the stream. A difference in the operation stream or in the digest at the end of the trace names no step of its own. The trace's lines end with the `lignin-golden dump --engine lignindb` command that writes the trace on LigninDB with its steps in full (on the reference scale, the steps of a range), to compare with the same dump on RocksDB.

### The platforms of DEC-06

| Platform | Where the LigninDB crates' tests run |
| --- | --- |
| Linux x86_64 | the three test shards |
| Linux aarch64 | LigninDB on Linux aarch64 |
| macOS aarch64 | LigninDB on macOS aarch64, parts 1 and 2 of 2 |

The LigninDB code outside those crates is Merk's node store on LigninDB (`merk/src/store/lignin`, in `grovedb-merk` behind the feature `lignin_storage`). The shards build with every feature and run its tests on Linux x86_64. On the two aarch64 platforms, `lignin-ci.sh test` runs them after the crates' tests, as a command of their own: `cargo --config .cargo/lignin-suites.toml test -p grovedb-merk --features lignin_storage --lib store::lignin`. It runs whether or not the crates' tests passed, and fails when its tests do not build or the filter matches no test. So does GroveDB's LigninDB engine after it (`cargo --config .cargo/lignin-suites.toml test -p grovedb --features lignin_storage --lib engine::lignin`). Arguments given to `lignin-ci.sh test` (a test name, for example) go to the crates' run only.

### The two parts on macOS

On macOS the tests of `lignin-ci.sh test` took 154, 185 and 175 minutes as one job, 142 of the 175 in the tests themselves, so they run as two jobs beside each other: `lignin-ci.sh test --part 1/2` and `lignin-ci.sh test --part 2/2`. What a part holds is a rule of the script, not a list:

- part 2 is the integration tests of `lignin-testkit` (its `tests/*.rs`), by name: `--test NAME` for each;
- part 1 is everything else that `test` runs: the unit tests of the libraries (`--lib`); by name, the binaries, the other crates' integration tests, and the examples and benches that `cargo test` runs (`--bin`, `--test`, `--example`, `--bench NAME`); the doc tests in a run of their own (`--doc`); the examples that `cargo test` builds without testing them (`test = false`), built as it builds them, in the test profile and without `cfg(test)` (`cargo --config .cargo/lignin-suites.toml build --profile test --example NAME`; with ARGS given, which are `cargo test`'s, they are not built); then the runs of Merk's node store and of GroveDB's engine.

A target is named to cargo only where its `test` flag is true, as `cargo test` with no target runs it only then, and cargo tests a target it is given by name whatever the flag says. So a target added later is in a part without an edit: in part 2 when it is an integration test of the test kit, in part 1 when it is any other target that `cargo test` runs, and in neither when `cargo test` does not run it. A library with `test = false` is the exception: `--lib` takes it, and `test-parts` fails on it (no LigninDB crate has one). Both parts name the same crates with `--all-features` as `test` does and select targets alone, so every crate is built with the features it has in `test`, and the executables are the same.

From the log of the job on `26abc23c9`: the test kit's integration tests took 87 minutes, the other tests of the crates 37, and the runs of Merk's node store and of GroveDB's engine 7 and 30 with their builds. With the build of the crates (10 minutes for all of them there) and the job's start, part 1 is expected to take about 85 minutes and part 2 about 97. Those are expectations from the one job, not times of the parts. Each part has a cache of its own (the `key` of `Swatinem/rust-cache`, `part-1` and `part-2`), so neither overwrites what the other built. The first run of each finds none and builds for about half an hour more.

`lignin-ci.sh test-parts` checks that the two parts are all of `test`. It lists the tests of `test`, of part 1 and of part 2 with `cargo test ... -- --list`, the doc tests and the two runs beside the crates included, each test after the executable it is in. It fails where a test is in both parts or twice in one, where a test of `test` is in neither, and where a part lists a test that `test` does not. `test` and `test-parts` go through one function of the script for each part, so the check lists what the run runs. LigninDB on Linux aarch64 runs it after its tests, whether or not they passed: every test is built there, so the lists rebuild no crate. A part holds a target by its name, which is the same on macOS, so a check on Linux holds for the parts there; a test that one platform alone compiles is in the part of its target.

The two aarch64 runners take the paths that x86_64 never does: `crc32c` uses the CRC instructions of aarch64 there, and on macOS `lignin-io` runs on its own system calls (the conformance suite of IO-01 had been run on macOS by hand only). The checksum's table-driven path, which neither platform takes, runs under Miri on a big-endian target.

The direct I/O path of the file layer (`lignin_io::linux`, feature `direct_io`) is built and tested where a run builds every feature: in the three shards on Linux x86_64 and in LigninDB on Linux aarch64. Its tests open files in the temporary directory with `O_DIRECT`, so they need a file system under `TMPDIR` that takes the flag. Some of them make io_uring instances ("rings"), which a runner can be refused: the organisation's self-hosted runners are containers whose seccomp profile answers `io_uring_setup` with `EPERM`. So each of those jobs asks its runner before the tests: `lignin-ci.sh rings`, a step of its own in the shards and the first thing `lignin-ci.sh test` does. A small program in C makes the system call, so the answer is not that of the code the tests are of. The command prints the answer in one line that begins `== io_uring:` and sets `LIGNIN_IO_URING` for the tests, which hold the runner to it:

- `present`, where the runner gave an instance: a test of a ring fails where it gets none. The variable not being set says the same, which is how a run by hand without the command goes.
- `absent`, where the runner refused: a test of a ring checks that the system does refuse one and ends there, and fails if it gives one. The rest of the path runs on single reads.

A value the variable has before the command runs is kept, so a job's environment can hold a runner to either.

| Job | Rings in it |
| --- | --- |
| Test Ubuntu on the self-hosted runners (a pull request from the repository) | none of the system: the runners refuse them, the tests of a ring check the refusal, and batches run on single reads |
| Test Ubuntu on `ubuntu-latest` (a pull request from a fork), LigninDB on Linux aarch64 | rings of the system where the job's line says `given`; these runners are virtual machines, with no container around the job |
| LigninDB on macOS aarch64, both parts | none: the path is not built there, and the line says so |
| LigninDB Miri and fuzz targets, and the nightly Miri | the queue code on a model of the system's side, which is where the path's unsafe code runs under Miri (below); no ring of the system |

For a pull request from the repository, then, LigninDB on Linux aarch64 is the one job that can make a ring of the system, and no job makes one on x86_64 ("What CI does not run").

### The engine optimized where the suites run

`lignin-ci.sh test` and `lignin-ci.sh test-parts` give cargo the file `.cargo/lignin-suites.toml` in each call that builds, runs or lists tests (`cargo --config .cargo/lignin-suites.toml test ...`): the crates' tests, the doc tests, the examples, and the runs of Merk's node store and of GroveDB's engine. `cargo metadata`, which the script asks for the crates and their targets, builds nothing and is called without it. The file sets `opt-level = 2` for the five crates of the engine in the dev profile (`lignin-format`, `lignin-io`, `lignin-store`, `lignin-tree`, `lignindb`), their own tests with them. The tables set the level alone: debug assertions and overflow checks stay on in those crates at level 2 as the profile has them (the compiler is given `-C opt-level=2 -C debug-assertions=on` for each), so a `debug_assert!` that does not hold and an addition that overflows stop a test there as in a plain build. No other crate's profile changes: the test kit, Merk and GroveDB are compiled at level 0 as before, against the five.

Why: the tests run the engine's code, which is slower unoptimized. On a virtual machine of 8 cores (x86_64, Xeon E5-2696 v4), one build tree and the same sources, one run of each, the five crates at level 0 as a plain build has them and at level 2:

| | Level 0 | Level 2 |
| --- | --- | --- |
| the library tests of `lignindb`, run | 952 s | 147 s |
| the test kit's `v2_reader`, run | 432 s | 297 s |
| `cargo test -p lignindb --no-run` after one more line in `lignindb/src/writer/session.rs`, twice | 24 s, 26 s | 66 s, 57 s |

The library tests of `lignindb` are the engine's code alone, and took 6.5 times as long at level 0; `v2_reader` runs GroveDB on RocksDB beside it, and took 1.5 times as long. The two runs passed and ignored the same tests at both levels. The build after a change is what someone at work on the engine waits for many times a day, and it is longer at level 2, so the setting is not in the workspace's dev profile: a plain `cargo test` does not read the file and builds as it did. Where a suite is run whole with a cargo call of one's own, the file is passed the same way, from the root of the checkout:

```
cargo --config .cargo/lignin-suites.toml test -p lignin-testkit --test merk_store
```

A tree that is built with the file and without it keeps two sets of objects in `target` for the five crates and for what is compiled against them, their test executables among them; what does not depend on the five is built once. With nothing else changed, a build of either kind finds its own objects again and leaves the other's: shown with the tests of `lignin-store` and the two crates under it (cargo 1.99.1), each built twice over in one target directory. So the disk of whoever builds both ways holds both. On the virtual machine above, a build of the test kit's tests at one more level took 17 to 19 GB more of the disk, with line tables for debug information.

The jobs that do not go through `lignin-ci.sh test` build as before: the three test shards, the jobs of a suite on each engine, and everything that builds for release (the loom models, `release-libs`, the crash campaigns, the benchmarks). The shards run the unit and integration tests of the LigninDB crates unoptimized on Linux x86_64, so on a pull request that runs the tests, those of them that are not ignored run at both levels, the ones that count allocations, bound the stack or wait for time among them. The doc tests, which the shards do not run, and what only aarch64 or macOS compiles run with the file alone.

### The feature sets

`lignin-ci.sh features` builds what must build without the rest:

- **GroveDB with no engine** (SEAM-07, `engine.md`, "Features and engines"): no crate of RocksDB and no LigninDB crate among the crates of `grovedb --no-default-features --features estimated_costs`, its normal, build and dev dependencies; no gate in `grovedb` that says `minimal`; `engine_generic` alone type-checks; the tests of GroveDB and Merk that open no database pass.
- **GroveDB on LigninDB alone**: `grovedb --no-default-features --features lignin_storage` builds with no RocksDB crate, its library and its tests type-check, and it is linted with warnings denied on every target (`cargo clippy -p grovedb --no-default-features --features lignin_storage --all-targets -- -D warnings`, GROVE-10). The workspace lint has every feature on, where a line that is compiled for LigninDB alone is left out, so no other job lints this feature set. In that build the suite has no engine unless one is selected, so its tests are also type-checked with LigninDB selected (`GROVEDB_TEST_ENGINE=lignin cargo check -p grovedb --no-default-features --features lignin_storage,estimated_costs --lib --tests`).
- **No planted feature in a build that ships**: no crate among those of `grovedb` and of `grovedb-merk` on LigninDB alone, nor among those of `lignindb`, is built with a feature `planted`. The page store and the writer each have one, off by default, by which a test takes a rule out; the test kit turns the page store's on, and nothing that ships does.
- **GroveDB on RocksDB alone**: `--features rocksdb_storage` has no LigninDB crate.
- **The engine chosen at the open as GroveDB's default** (OPS-03, `engine.md`, "The default engine"): the step sets `GROVEDB_DEFAULT_ENGINE=either` for four checks of `grovedb` without both engines and for the integration tests and the doc tests of `grovedb` with both. The four: `verify` alone and `engine_generic` alone type-check, and `grovedb/tests/default_engine.rs` passes on each engine alone, where the default is that engine; none of the four names the cfg in its output. With both engines the integration tests and the doc tests are built with `EitherEngine` as the default engine (`cargo test -p grovedb --features lignin_storage --test '*'`, and `--doc`). The step then unsets the variable and runs `default_engine.rs` with both engines, which holds the default to `RocksDbEngine` where no cfg is handed to the compiler either. Before each of the two runs with both engines it asks the test binary for a test that is compiled only for the default it expects. Last, the cfg handed to the compiler by `RUSTFLAGS` type-checks `verify` alone with no word of it in the output, and the value `other` fails the build by the variable and by `RUSTFLAGS`.
- **Merk on LigninDB alone**: `grovedb-merk --no-default-features --features lignin_storage` builds with no RocksDB crate.
- **Merk on RocksDB alone**: `--features rocksdb_storage` has no LigninDB crate (D-082: neither engine is in a build that did not ask for it).
- **The LigninDB crates with features** (today `lignindb` with `testing`): each type-checks with none and with all of them.

### The operator's documents

`lignin-tools`' test `operator_docs` reads [`operator/`](operator/) and the chapters of `docs/book/src/lignindb`, which it writes from them. It fails on a command the workspace does not have, on a quoted message or a default that is not the code's, on a link that leads to no heading, and on a chapter that is not its document. `lignin-testkit`'s test `runbook_rehearsal` gives every `lignin-bench` command of the documents to the benchmark's own parser, without running the workload. The test shards run both with the other tests, when code changes; they build `lignin-tools` with all its features, and with `migrate` `operator_docs` also runs the blocks of steps 5 to 7 and 11 of the runbook with the tool on a GroveDB on RocksDB. A pull request that changes a document alone changes no code, so the job Operator documents runs both tests whenever a file under `docs/lignindb`, a chapter, the book's `SUMMARY.md`, either test, what they share (`lignin-tools/tests/document_text`) or the workflow changes. The first builds no RocksDB; the second builds `lignin-testkit`, and with it GroveDB on RocksDB. `LIGNIN_OPERATOR_DOCS=write cargo test -p lignin-tools --test operator_docs` writes the chapters again from the documents.

### Documentation

`lignin-ci.sh docs` builds the documentation of six LigninDB crates with `-D warnings`, which fails on a broken intra-doc link. `lignin-testkit` is not in it: its documentation had two ambiguous links (in `diff`) when the step was added. Nor are the older crates: `grovedb-merk` had 33 errors in older code. A crate is added to the step when its documentation builds clean.

### The writer's libraries as a release build has them

Every other job builds its tests with debug assertions, and the writer of `lignindb` (`lignindb::writer`) and the layer under it (`lignin_tree::layer`) hold much of what they do to assertions of such a build. A rule that only an assertion keeps would pass every one of those jobs and fail where the code ships. So the job of the loom models, which builds for release already, runs the library tests of the two crates once more as a release build has them: optimized, and with no debug assertion whatever a profile of the workspace says (`lignin-ci.sh release-libs`). A test of those libraries that can hold only with debug assertions says so by the build (`cfg!(debug_assertions)`), and takes its other half there.

### Loom and Miri

The loom models run on every pull request that runs the tests: with their bounds they take minutes (seven on a loaded machine of the project). `loom` is a dependency of `lignin-store` and `lignindb` under `cfg(loom)` only (D-059 item 3); `cargo audit` reads the lock file, which lists it, and passes, so the models stay where they are. The models build in `target/loom`, because the cfg changes every crate they compile.

Miri runs on the toolchain `nightly-2026-02-24` (`$LIGNIN_NIGHTLY`), the newest the project's machines have with Miri, so that a run in CI and one on a machine of the project interpret the same way. The unsafe audit (VER-06) owns what Miri is run over. A pull request runs the pool and the ring of the file layer's direct I/O path, which have the unsafe code, under both borrow models, and the file layer without that feature, which has none of its own, under Stacked Borrows: one pass over `lignin-io` took 27 minutes on a loaded machine of the project. The checksum runs its published vectors and random lengths there. The nightly run adds the file layer under Tree Borrows and the checksum test that walks 128 MiB (`lignin-ci.sh miri --full`), and the races under 64 of Miri's schedules (`lignin-ci.sh miri-schedules 64`). `lignin-ci.sh miri` goes on to its next set after a set that failed, and within a set to the next test target, and fails at the end, so one run shows the failures of every set. A test binary that Miri aborts, as it does where it finds undefined behaviour, does not run the tests that were left in it.

### Test scratch

The tests make their databases in the temporary directory, which `TMPDIR` names. On a self-hosted runner it is the job's own directory, which the runner empties around every job (`.github/actions/persistent-runner`); `/dev/shm` there is small and shared, and no test may count on it (D-114).

### Open files

`lignin-ci.sh test` raises the soft limit of open files to the hard limit, at most 65,536, before it runs the tests, and so do `stress` and `tsan`. macOS starts a process with 256, and the test kit's tests hold more RocksDB files than that at once: without the raise, 32 of them fail on a Mac with "Too many open files". The engine's stress test (`lignindb` `db::tests::stress`) wants more than 256 too: it holds a database and a checkpoint of it open at once, both in small files, and a run that may not open as many files as it wants fails at its start and says so. Someone who runs these tests on a Mac by hand, without the script, raises the soft limit first, within the hard one: `ulimit -Sn 65536`.

### Hosted runners

The jobs on GitHub's hosted runners (`ubuntu-24.04-arm`, `macos-15`) build the LigninDB crates' tests with `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, so a panic still names its file and line.

Why: the arm job died three runs in a row ("The runner has received a shutdown signal", exit code 143) about two minutes into the last phase of the build, while the test executables were linked, with no test run; its log shows no "No space left on device" and no killed compiler. The likely cause is that phase's disk or memory. A reproduction of the job's first command on the project's Linux box (x86_64, four build jobs as on the arm runner, a cap of 16 GiB of memory with no swap, no compiler cache) gave:

| Debug info | Executables (38) | All artifacts | RocksDB's objects, besides | Peak memory, page cache included |
| --- | --- | --- | --- | --- |
| full, Cargo's default | 9.3 GiB | 11.7 GiB | 1.9 GiB | 14.9 GB |
| line tables | 5.3 GiB | 7.2 GiB | 1.9 GiB | 11.0 GB |

The 38 executables are the 35 test binaries and the programs `lignin-diff`, `lignin-bench` and `lignin-golden`. In all, line tables take about a third less disk (9.1 GiB against 13.6) and a quarter less memory. GitHub gives its standard arm runner 4 cores, 16 GB of memory and a 14 GB SSD. The arm build was not measured.

Each of those jobs prints the runner's cores, memory, swap and free disk at its start (`lignin-ci.sh machine`), and again every minute while the tests build and run, so a runner that dies leaves its last sample in the log. On macOS the memory printed is what is installed, and the swap what is in use.

### The link of the engine suites

The jobs that run a suite on each engine of its registry (`Test grovedb on …`, `Test grovedb-merk on …`) build with `CARGO_PROFILE_DEV_DEBUG=line-tables-only` as well.

Why: the unit tests of `grovedb` with every feature and every engine are one executable, and with full debug info its debug sections grew past 4 GiB on Linux x86_64. A 32-bit offset from one debug section into another does not reach that far, and the link failed with `relocation R_X86_64_32 out of range: 4355514543 is not in [0, 4294967295]`, named for RocksDB's objects, with no test run. It was first seen on the pull request that added the tests of stop points (GROVE-11, #1092), on `either-rocksdb` and on `either-lignin`, about 60 MB past the limit, where the base it was cut from linked. The test shards build the same tests instrumented for coverage, in a target directory of their own, and linked then.

They passed the limit in their turn on the pull request that added the tests of the estimates of a batch (GROVE-11, #1097): `relocation R_X86_64_32 out of range: 4309443726 is not in [0, 4294967295]`, about 14 MB past it, in the shard that came to the link first. The shards (`Test Ubuntu (n/3)`) build with `CARGO_PROFILE_DEV_DEBUG=line-tables-only` since. Coverage is read from the instrumentation that `cargo llvm-cov` adds, and not from the debug info.

The job `LigninDB on Linux aarch64` links with `lld`. On aarch64 a call reaches 128 MiB, and the debug test executable of `grovedb` with both engines has 255 MiB of code. The runner's default linker, GNU `ld`, ended there with `relocation truncated to fit: R_AARCH64_CALL26`, named for zstd's objects, with every test before it passed. `lld` links it. Whoever builds that executable on Linux aarch64 by hand sets the same: `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=lld"`.

## Nightly

`.github/workflows/lignindb-nightly.yml`, at 02:17 UTC, and by hand from the Actions tab. GitHub runs a scheduled workflow from the default branch only, so these start once the workflow is on `develop`. A pull request that changes the workflow or `lignin-ci.sh` runs every job briefly instead, to show that its commands work.

| Job | Nightly | On such a pull request | By hand |
| --- | --- | --- | --- |
| Differential fuzzer | one hour, RocksDB against the engine that stands in for LigninDB (VER-01, D-113 item 7), from a seed of its own each night (the run's id, which the log names). Then three rules of what a commit states to the log of a store on a file, each taken out of the writer: with a rule out, the engines have to differ within two minutes on a case whose comparison with the rule in finds no divergence, is not cut short and goes past that step. Then ten minutes from the night's seed against LigninDB over such a store, which is closed and opened again behind commits that a case draws, with the writer's trial of the open behind the commits it takes, in the shape that seldom comes to a commit such a store refuses yet and, for now, without the scene of an indexed tree, without the scene of a first touch behind an open and without readers beside an open block ([`test-engines.md`](test-engines.md)) | two minutes, seed 1; then the three rules, and one minute over a store | `lignin-ci.sh diff-fuzz 3600 --seed N`, `lignin-ci.sh diff-planted 120`, `lignin-ci.sh diff-fuzz 600 --seed N --over-a-store --seldom-refused --no-indexed-scene --looks-every 0 --no-first-touch-scene` |
| Corpus of the reference scale | the five traces of a million documents, on RocksDB and on LigninDB, a job each | grove version 5 on each | `lignin-ci.sh corpus-reference --engine rocksdb`, `--engine lignindb` |
| Corpus from its pinned engine | the corpus recorded again from the commit of `develop` its traces name, through `record-at-pin.sh`, and compared with the committed one byte for byte (D-107) | grove version 5 | `lignin-ci.sh corpus-at-pin` |
| Hosts of the groves of the corpus | the pages of the new design made of every grove of the corpus of the standard scale, held to the grove on RocksDB: the walk over their hosts whole and in pieces, the Merks by their prefixes, and what lies beside each subtree, with RocksDB's own cursor stepped off the root Merk, the first two subtrees and one in eight of the others, drawn from a seed of its own each night (the run's id, which the test's last line names; [`v2-reader.md`](v2-reader.md), sections 10, 11 and 13) | the walk of every grove, and the rest of one grove in 32, seed 1 | `lignin-ci.sh hosts N` |
| Decoder fuzzing | five minutes for each fuzz target of `lignin-format` (FMT-08), from its seeds. The targets run beside each other, half the machine's processors at a time (`LIGNIN_FUZZ_JOBS` says another count), and each still gets its five minutes | 20 seconds each | `lignin-ci.sh fuzz-decoders 300` |
| Miri | the file layer under both borrow models and every checksum test; the pool's races under 64 of Miri's schedules, both borrow models | the races under 4 | `lignin-ci.sh miri --full`, `lignin-ci.sh miri-schedules 64` |
| Store crash campaign | the planted defects the campaign has to find, then five million distinct crash states of the page store, each recovered and held to the model (VER-03, [`crash-tests.md`](crash-tests.md)), from seeds of its own each night (the run's id on, which the log names) | the planted defects, then the runs of seeds 1 to 4 | `lignin-ci.sh crash --points 5000000 --jobs 4 --seed N` |
| Crash campaign of the new page store | a step of the job above, with its binary: the 40 defects the campaign has to find, which are each rule of `lignin_store::v2` that a test can take out and each sync that the file layer can report and not make, then a million distinct crash states of the page store of the new design, each recovered and held to the model ([`v2-store.md`](v2-store.md), section 7), from the night's seeds | the planted defects, then the runs of seeds 1 to 4 | `lignin-ci.sh crash-v2 --points 1000000 --jobs 4 --seed N` |
| Engine crash campaign | the planted defects the campaign has to find, then lineages that wipe their database again and again, then twelve runs of one lineage that take the scene of trees that keep flat records, then a million distinct crash states of GroveDB on the LigninDB engine with its three threads at work, each opened and held to the blocks that were committed (VER-04, [`crash-tests.md`](crash-tests.md)), from seeds of its own each night (the run's id on, which the log names); the files of a state in which a violation is found are kept with the run | the planted defects, the wipes, the twelve runs with the scene from seed 110, then the runs of seeds 1 and 2 | `lignin-ci.sh crash-engine --points 1000000 --jobs 4 --seed N --save DIR` |
| Engine crash campaign over a page store | the defects the campaign has to find in a build without the writer's faults (a reader that the open block answers, and fourteen of the page store), from seed 1 on, then sixteen runs with four writes of a write-back in flight, sixteen with failed syncs in the store, six with faults of every kind planted in it (those of seeds 32 to 37 every night, until the writer's hand-over behind a failed append to the journal of its store is mended), sixteen with no reader beside the open block, then a million distinct crash states of the page store under GroveDB on the engine that writes into it, each opened, which is its recovery, and held to the blocks that were committed ([`crash-tests.md`](crash-tests.md), "The engine crash campaign over a page store"), from seeds of its own each night (the run's id on, which the log names); then the faults of the engine's writer that the campaign has to find, planted by a build of the kit with its feature `planted`: those that its runs find within a few seeds, and those that only its runs with the scene find so; the files of a state in which the campaign, one of the four kinds of runs before it (each in a directory of its own under the campaign's) or a run of the planted defects that has no defect finds a violation are kept with the run, where the command is given a directory for them (the step of the writer's faults is given none) | the defects, sixteen runs with four writes in flight and sixteen with no reader from seed 1, sixteen with failed syncs and six with faults of every kind from seed 32, then the runs of seeds 1 to 32 | `lignin-ci.sh crash-engine-store --points 1000000 --jobs 4 --seed N --save DIR`, `lignin-ci.sh crash-engine-store-planted --jobs 4` |
| Engine schedules | each step of the engine's background work, a reader and an open of a checkpoint, against commits let in at one of its points, each sweep at every point, and the schedules that run write-back and the cleaner inside a commit (`lignindb` `db::tests::schedules`, VER-05) | each sweep at 4 points at most, but the one whose points are few, which tries them all; the schedules inside a commit, which have no points to choose | `lignin-ci.sh schedules`, `lignin-ci.sh schedules 4` |
| Engine stress | an hour of readers, writers, write-back, the reclaimer, the cleaner and checkpoints at once (`db::tests::stress`), in an optimised build with the assertions of a debug build | one minute | `lignin-ci.sh stress 3600` |
| ThreadSanitizer | the threaded tests of the buffer pool and of the engine, the schedules among them, and half an hour of the stress test, with the standard library built under the sanitizer | half a minute of the stress test | `lignin-ci.sh tsan 1800` |

The corpus from its pinned engine is what a sync with `develop` runs first (D-107): done every night, a recipe that has rotted is found the day it rots.

The tests of a pull request run the engine's schedules too, as tests of `lignindb`: each sweep at twelve of its points at most, evenly spread (`LIGNIN_SCHEDULE_POINTS=all` runs every point, `=N` at most `N`; one sweep, whose points are few, always tries them all), and the short form of the stress test. The sanitizer's job runs the schedules as tests too, so there each sweep tries the points it tries with the crate's tests, whatever the job of the schedules is given.

The tests of a pull request run the test of the groves of the corpus too, as a test of `lignin-testkit` (`v2_hosts`): the walk of every grove, and the rest of one grove in eight, drawn from the seed 1 (`LIGNIN_HOSTS_GROVES=all` holds all of it of every grove, `=N` of one in `N`; `LIGNIN_HOSTS_SEED=N` is the seed of the draws).

## Crash simulation

Crashes are simulated on the file layer of IO-02 (`lignin_io::sim`), which needs no disk.

- **With the crates' tests, on all three platforms:** every state a crash can leave of the log (`lignin-format/tests/wal_crash.rs`), crashes during write-back and recovery at chosen points of scripted sessions (`lignin-store/src/flush/tests/crash.rs`, the recovery tests), and the short form of the store crash campaign (`lignin-testkit/tests/crash.rs`): twelve runs of random workloads with every kind of injected faults, some sixteen thousand crash states, and the eight planted defects, each of which the campaign has to find.
- **Every night:** the campaign itself, `lignin-crash` ([`crash-tests.md`](crash-tests.md)). A run that finds a violation names its seed, and `lignin-crash seed --seed N` makes that run again on any machine.
- **The page store of the new design, with the crates' tests, on all three platforms:** a crash at every change of a making, of commits and loads, of write-backs, of bases, of cuts of the log, of an open, of a pin and its release, of holes and of the making of a checkpoint, each state opened and held to what was durable (`lignin-store`, `v2::store::tests` and `v2::write::tests`), and the short form of its campaign (`lignin-testkit/tests/crash_v2.rs`): runs with every kind of injected faults, runs that make pins and holes, runs with four writes in flight, a run made twice from one seed, and four planted defects found.
- **The page store of the new design, every night:** `lignin-crash v2` ([`v2-store.md`](v2-store.md), section 7), behind the campaign of today's store. A run that finds a violation names its seed, and `lignin-crash v2 seed --seed N` makes that run again on any machine.
- **The engine, with the crates' tests, on all three platforms:** the short form of the engine crash campaign (`lignin-testkit/tests/engine_crash.rs`): GroveDB on the LigninDB engine with its three threads at work, four short runs with every kind of injected faults, lineages that wipe, and three of the planted defects; how a restore that did not finish leaves its mark where a commit fails or the process stops (`lignin-testkit/tests/engine_restore_mark.rs`); and that a background thread of the engine that panics is reported (`lignin-testkit/tests/engine_thread_panic.rs`).
- **The engine, every night:** `lignin-crash engine` ([`crash-tests.md`](crash-tests.md), "The engine crash campaign"). A seed gives the streams of a run there, and not its crash states, so the job keeps, as an artifact, what the commands saved of the crash states in which the campaign, the wipes or a run with no defect planted found a violation.
- **The engine over a page store, with the crates' tests, on all three platforms:** the short form of its campaign (`lignin-testkit/tests/engine_crash_store.rs`): twelve runs whose crashes fall in every place of a store that the campaign names but four (none in the making of a store and none in a close; in the cut of the log by a commit that finds no file ready and in a change of the database in the directory there may be some or none), each state opened and held to its block and to its own second open; runs with four writes of a write-back in flight; runs with faults in the store; and the defect of a reader that the open block answers, found.
- **The engine over a page store, every night:** `lignin-crash engine run --over-a-store` ([`crash-tests.md`](crash-tests.md), "The engine crash campaign over a page store"), in a job of its own. The states of such a run are told apart by the files of the store alone, and the job keeps what its commands saved of the states in which they found a violation.

Gate M2 asks for one million crash points: `lignin-crash run --seed 1 --points 1000000` is that run, on any machine. The nightly run is five times that, from other seeds each night.

## What CI does not run

- The 24 hours of differential fuzzing of gate M5: a run of its task, on the project's machines.
- The benchmarks: their numbers depend on the machine (`benchmarks.md`).
- A ring of the system on Linux x86_64, for a pull request from the repository: the self-hosted runners refuse io_uring ("The platforms of DEC-06"). `cargo test -p lignin-io --features direct_io` on a machine that gives rings runs those tests, and fails where it gets none.

## Adding to it

- A new LigninDB crate (a workspace member whose name begins with `lignin`) is in `lignin-ci.sh test` and `docs` with no change: the script lists the members.
- A new test target of a LigninDB crate is in one of the two parts on macOS with no change: an integration test of `lignin-testkit` in part 2, any other in part 1 ("The two parts on macOS"). A test that neither part runs, or one that a part runs and `test` does not, fails `lignin-ci.sh test-parts`.
- A new loom model is in `lignin-ci.sh loom` when its module is: the script names the modules of the models, because under `--cfg loom` the other tests of a library compile too and fail outside a model.
- A new engine of a test suite is one registry line ([`test-engines.md`](test-engines.md)).
