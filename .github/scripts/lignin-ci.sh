#!/usr/bin/env bash
# The LigninDB jobs of CI, one command each, so that every job can be run by
# hand from any directory of a checkout. docs/lignindb/ci.md says which job
# runs which, where and when.
#
#   lignin-ci.sh crates              the LigninDB crates, one a line
#   lignin-ci.sh machine [--every S] the machine: cores, memory, swap, free disk;
#                                    with --every, again every S seconds (S a
#                                    whole number above 0)
#   lignin-ci.sh rings               whether the machine gives io_uring
#                                    instances, in one line, and
#                                    LIGNIN_IO_URING set to it for the tests
#                                    of the later steps of a job
#   lignin-ci.sh test [--part K/2] [ARGS]
#                                    `rings`, then the tests of every LigninDB
#                                    crate on this machine (ARGS follow
#                                    `cargo test`), then those of Merk's node
#                                    store on LigninDB and of GroveDB's
#                                    LigninDB engine; with --part 1/2 or 2/2
#                                    one of two parts of them, which together
#                                    are all of them: part 2 the integration
#                                    tests of lignin-testkit, part 1 the rest;
#                                    the crates of the engine are built
#                                    optimized (.cargo/lignin-suites.toml)
#   lignin-ci.sh test-parts          the check that the two parts of `test`
#                                    list each test `test` lists once, and
#                                    no other
#   lignin-ci.sh features            the feature sets that must build apart:
#                                    GroveDB with no engine and on each engine
#                                    alone, Merk on each engine alone, the
#                                    engine crates on their own; and the cfg
#                                    of GroveDB's default engine across
#                                    GroveDB's feature sets
#   lignin-ci.sh docs                rustdoc with warnings denied, for the
#                                    crates whose documentation builds clean
#   lignin-ci.sh loom                the loom models
#   lignin-ci.sh release-libs        the library tests of lignindb and
#                                    lignin-tree as a release build has them:
#                                    optimized, with no debug assertions
#   lignin-ci.sh miri [--full]       Miri over the file layer, the ring of its
#                                    direct I/O path, the buffer pool and the
#                                    software path of the checksum; --full
#                                    adds the file layer under Tree Borrows
#                                    and every test of the checksum
#   lignin-ci.sh fuzz-targets        build the fuzz targets of lignin-format
#   lignin-ci.sh cost-model          the golden corpus replayed on the cost model
#   lignin-ci.sh corpus [ARGS]       the golden corpus of the standard scale
#                                    replayed and compared with its files;
#                                    ARGS follow `lignin-golden replay`
#                                    (`--engine lignindb` replays it on
#                                    LigninDB)
#
# The nightly runs, which take longer:
#
#   lignin-ci.sh diff-fuzz SECONDS [ARGS] the differential fuzzer; ARGS
#                                         follow `lignin-diff fuzz`
#   lignin-ci.sh diff-planted SECONDS     three rules taken out of the writer
#                                         over a store on a file: with each
#                                         out, the engines have to differ
#                                         within SECONDS on a case whose
#                                         comparison with it in finds no
#                                         divergence, is not cut short
#                                         and goes past that step
#   lignin-ci.sh corpus-reference [ARGS]  the corpus of the reference scale;
#                                         ARGS follow `lignin-golden replay`
#                                         (`--engine lignindb` as above)
#   lignin-ci.sh corpus-at-pin [ARGS]     the corpus recorded again from the
#                                         engine it is pinned to, compared
#                                         with the committed one; ARGS follow
#                                         `lignin-golden record`
#   lignin-ci.sh fuzz-decoders SECONDS    each fuzz target of lignin-format
#                                         for SECONDS, LIGNIN_FUZZ_JOBS of
#                                         them beside each other (half the
#                                         processors where it is not set)
#   lignin-ci.sh miri-schedules SEEDS     the pool's races under SEEDS of
#                                         Miri's schedules
#   lignin-ci.sh crash [ARGS]             the store crash campaign: the
#                                         defects it must find, then the
#                                         campaign; ARGS follow
#                                         `lignin-crash run`
#   lignin-ci.sh crash-v2 [ARGS]          the crash campaign of the page
#                                         store of the new design: the
#                                         defects it must find, then the
#                                         campaign; ARGS follow
#                                         `lignin-crash v2 run`
#   lignin-ci.sh crash-engine [ARGS]      the engine crash campaign: the
#                                         defects it must find, lineages that
#                                         wipe again and again, runs that
#                                         take the scene of trees that keep
#                                         flat records, then the campaign;
#                                         ARGS follow
#                                         `lignin-crash engine run`; a
#                                         `--save DIR` among them is given to
#                                         all four, and a `--seed N` to the
#                                         runs with the scene too
#   lignin-ci.sh crash-engine-store [ARGS]
#                                         the engine crash campaign over a
#                                         page store: the defects it must
#                                         find, runs with four writes of a
#                                         write-back in flight, runs with
#                                         faults in the store, runs with no
#                                         reader beside the open block, then
#                                         the campaign; ARGS follow
#                                         `lignin-crash engine run
#                                         --over-a-store`; a `--save DIR`
#                                         among them is the campaign's,
#                                         and the others keep their files
#                                         in a directory of their own
#                                         under DIR; a `--seed N` is given
#                                         to the runs before the campaign
#                                         too, but those with faults of
#                                         every kind; the defects are
#                                         looked for from seed 1 on
#   lignin-ci.sh crash-engine-store-planted [ARGS]
#                                         the faults of the engine's writer
#                                         that the campaign over a page
#                                         store has to find, by a build of
#                                         the kit that has them; ARGS follow
#                                         `lignin-crash engine planted
#                                         --over-a-store`
#   lignin-ci.sh schedules [POINTS]       one step of the engine's background
#                                         work, a reader or an open of a
#                                         checkpoint against commits let in at
#                                         one of its points: each sweep at
#                                         every point, or at no more than
#                                         POINTS where it samples them
#   lignin-ci.sh hosts [SEED]             the pages of the new design, made of
#                                         every grove of the golden corpus of
#                                         the standard scale: the walk over
#                                         their hosts whole and in pieces, the
#                                         Merks by their prefixes and what
#                                         lies beside each subtree, held to
#                                         the grove on RocksDB. The subtrees
#                                         that RocksDB's own cursor is stepped
#                                         off are drawn from SEED, and from 1
#                                         where none is given
#   lignin-ci.sh stress SECONDS           the engine's stress test: readers,
#                                         writers, write-back, the reclaimer,
#                                         the cleaner and checkpoints at once
#   lignin-ci.sh tsan SECONDS             the same under ThreadSanitizer, with
#                                         the threaded tests of the buffer
#                                         pool and of the engine
#
# Miri, cargo-fuzz and ThreadSanitizer run on the toolchain $LIGNIN_NIGHTLY
# (default nightly-2026-02-24), everything else on the one
# rust-toolchain.toml names.
# Test databases go to the temporary directory: TMPDIR says where. `test`,
# `stress` and `tsan` raise the limit of open files, whose default of 256 on
# macOS is less than the RocksDB databases of the test kit's tests hold at
# once, and less than the engine's stress test does.
set -euo pipefail
shopt -s inherit_errexit 2>/dev/null || true

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$repo"
nightly=${LIGNIN_NIGHTLY:-nightly-2026-02-24}
# Where the suites run whole, the crates of the engine are built optimized:
# `test` and `test-parts` give cargo the file that says so in each call that
# builds, runs or lists tests, and a plain `cargo test` does not read it
# (docs/lignindb/ci.md, "The engine optimized where the suites run"). `cargo
# metadata`, which they ask for the crates and their targets, builds nothing
# and is called without it. The path is from the checkout's root, where
# this script runs.
suites=(--config .cargo/lignin-suites.toml)

say() { printf '== %s\n' "$*"; }
# Raises the soft limit of open files to the hard limit, at most 65536.
raise_open_files() {
    local limit
    limit=$(ulimit -Hn)
    if [ "$limit" = unlimited ] || [ "$limit" -gt 65536 ]; then
        limit=65536
    fi
    ulimit -n "$limit"
}
fail() {
    printf 'lignin-ci: %s\n' "$*" >&2
    exit 1
}

# The LigninDB crates (the members whose name begins with lignin), or those
# of them for which the jq condition $1 holds.
crates() {
    cargo metadata --no-deps --format-version 1 |
        jq -r ".packages[] | select((.name | startswith(\"lignin\")) and (${1:-true})) | .name" |
        sort
}

# The lines command "$@" prints. It fails when the command fails or prints
# nothing, so that a list is never taken as empty.
listed() {
    local lines
    lines=$("$@") || fail "$* failed"
    [ -n "$lines" ] || fail "$* lists nothing"
    echo "$lines"
}

# The targets of kind $1 (bin, test, example, bench) of the LigninDB crates,
# or of those of them for which the jq condition $3 holds, whose `test` flag
# is $2 (true: `cargo test` tests them), by name, one a line.
targets_of() {
    cargo metadata --no-deps --format-version 1 |
        jq -r ".packages[] | select((.name | startswith(\"lignin\")) and (${3:-true})) | .targets[] | select((.kind | index(\"$1\")) and .test == $2) | .name" |
        sort -u
}

# `-p CRATE` for each LigninDB crate but those named, into the array packages.
package_args() {
    local names crate
    names=$(listed crates)
    packages=()
    for crate in $names; do
        [[ " $* " == *" $crate "* ]] || packages+=(-p "$crate")
    done
}

# The crates of the build of package $2 with the arguments that follow,
# through the dependency kinds $1.
build_of() {
    local edges=$1 package=$2
    shift 2
    cargo tree -p "$package" "$@" -e "$edges" --prefix none --format '{p}' |
        awk '{ print $1 }' | sort -u
}

# Fails when a crate whose name matches $1 is among the crates on stdin.
refuse() {
    local pattern=$1 what=$2 found
    found=$(grep -E "$pattern" || true)
    [ -z "$found" ] || fail "$what:"$'\n'"$found"
}

# What command "$@" prints, or `unreadable` when it fails or prints nothing.
probe() {
    local out
    if out=$("$@" 2>/dev/null) && [ -n "$out" ]; then
        echo "$out"
    else
        echo unreadable
    fi
}

linux_memory() {
    LC_ALL=C free -m | awk '
        /^Mem:/ { memory = sprintf("memory %d of %d MiB used", $3, $2) }
        /^Swap:/ { swap = sprintf(", swap %d of %d MiB", $3, $2) }
        END { if (memory != "") print memory swap }'
}

macos_memory() {
    local bytes
    bytes=$(sysctl -n hw.memsize) && [[ $bytes =~ ^[0-9]+$ ]] &&
        echo "memory $((bytes / 1048576)) MiB installed"
}

disk_free() {
    df -Pm "$1" | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { print $4 " MiB" }'
}

# Cores, memory and swap (on Linux used of total; on macOS the memory
# installed and the swap in use), and the disk free under the checkout and
# the temporary directory. A value that cannot be read is printed as such.
machine() {
    local cores memory
    if [ -r /proc/meminfo ]; then
        cores=$(probe nproc)
        memory=$(probe linux_memory)
    else
        cores=$(probe sysctl -n hw.ncpu)
        memory="$(probe macos_memory), swap $(probe sysctl -n vm.swapusage)"
    fi
    memory=${memory/#unreadable/memory unreadable}
    printf '== %s machine: %s cores, %s; free disk: %s here, %s in %s\n' "$(date -u +%H:%M:%S)" \
        "$cores" "$memory" "$(probe disk_free .)" "$(probe disk_free "${TMPDIR:-/tmp}")" "${TMPDIR:-/tmp}"
}

# What the system answers when it is asked for an io_uring instance of the
# size the file layer asks for: `given`, or `refused: ` and the error. A
# program in C makes the call, so the answer is not that of the code the
# tests are of.
ring_answer() {
    local dir compiler answer=""
    dir=$(mktemp -d)
    cat >"$dir/probe.c" <<'PROBE'
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef __NR_io_uring_setup
#define __NR_io_uring_setup 425
#endif

int main(void) {
    /* struct io_uring_params is 120 bytes: all zero asks for no flag. */
    unsigned long long params[15];
    long ring;

    memset(params, 0, sizeof params);
    ring = syscall(__NR_io_uring_setup, 32, params);
    if (ring < 0) {
        printf("refused: %s\n", strerror(errno));
        return 0;
    }
    close((int)ring);
    puts("given");
    return 0;
}
PROBE
    for compiler in "${CC:-cc}" clang gcc; do
        if "$compiler" -o "$dir/probe" "$dir/probe.c" >/dev/null 2>&1; then
            answer=$("$dir/probe") || answer=""
            break
        fi
    done
    rm -rf "$dir"
    echo "$answer"
}

# Says in one line whether this machine gives io_uring instances, which the
# tests of the file layer's direct I/O path make, and sets LIGNIN_IO_URING
# to what it found: for the tests this script runs, and in $GITHUB_ENV for
# the later steps of a job. The tests hold the machine to the variable:
# with `present` those of a ring fail without one, with `absent` they fail
# with one. A value the variable has already is kept.
rings() {
    local answer found
    if [ "$(uname -s)" != Linux ]; then
        say "io_uring: this is not Linux, the direct I/O path is not built and no test makes a ring"
        return
    fi
    answer=$(ring_answer)
    case $answer in
    given) found=present ;;
    "refused: "*) found=absent ;;
    *) fail "no answer to a request for an io_uring instance (is there a C compiler?): $answer" ;;
    esac
    if [ -n "${LIGNIN_IO_URING+set}" ]; then
        case $LIGNIN_IO_URING in
        present | absent) ;;
        *) fail "LIGNIN_IO_URING is present, absent or not set: $LIGNIN_IO_URING" ;;
        esac
        say "io_uring: $answer. LIGNIN_IO_URING=$LIGNIN_IO_URING was set before, and the tests hold the machine to it"
        return
    fi
    export LIGNIN_IO_URING=$found
    [ -z "${GITHUB_ENV:-}" ] || echo "LIGNIN_IO_URING=$found" >>"$GITHUB_ENV"
    if [ "$found" = present ]; then
        say "io_uring: given. LIGNIN_IO_URING=present: the tests of a ring run on rings of this machine"
    else
        say "io_uring: $answer. LIGNIN_IO_URING=absent: the tests of a ring check that the machine refuses one and end there, the rest of the direct I/O path runs on single reads"
    fi
}

# The targets of part $1 of `test`, as `cargo test` selects them, into the
# array part_args. Part 2 is the integration tests of lignin-testkit, by name:
# every integration test of a LigninDB crate whose name is that of one of
# them. Part 1 is every other target that `cargo test` runs: the libraries'
# unit tests, and by name the binaries, the other integration tests, the
# examples and the benches that `cargo test` tests (`test = true`; a target
# named to cargo is tested whatever its flag says); the doc tests run apart.
# A target added later is in part 2 when it is an integration test of the
# test kit and in part 1 when it is anything else. The runs of Merk's node
# store and of GroveDB's engine are part 1's.
part_targets() {
    local kit kind name
    kit=$(listed targets_of test true '.name == "lignin-testkit"')
    part_args=()
    if [ "$1" = 2 ]; then
        for name in $kit; do
            part_args+=(--test "$name")
        done
        return
    fi
    part_args=(--lib)
    for kind in bin test example bench; do
        for name in $(targets_of "$kind" true); do
            [ "$kind" = test ] && grep -qxF "$name" <<<"$kit" && continue
            part_args+=("--$kind" "$name")
        done
    done
}

# `cargo test` with the arguments after $1. With $1 `list`, what it would run
# instead, one test a line after the executable it is in and a tab: the file
# name of the executable, or `doc-tests CRATE`.
cargo_test() {
    local mode=$1 out
    shift
    if [ "$mode" = run ]; then
        say "cargo ${suites[*]} test $* (open files: $(ulimit -n))"
        cargo "${suites[@]}" test "$@"
        return
    fi
    out=$(CARGO_TERM_COLOR=never cargo "${suites[@]}" test "$@" -- --list --format terse 2>&1) || {
        printf '%s\n' "$out" >&2
        fail "cargo ${suites[*]} test $* -- --list failed"
    }
    awk '
        /^ +Running / { n = split($NF, part, "/"); executable = part[n]; sub(/\)$/, "", executable); next }
        /^ +Doc-tests / { executable = "doc-tests " $2; next }
        executable != "" && /: test$/ { sub(/: test$/, ""); print executable "\t" $0 }
    ' <<<"$out"
}

# `cargo test` builds the examples it does not test (`test = false`) to see
# that they compile: in the test profile, without cfg(test). So does part 1,
# where no ARGS are given: ARGS are those of `cargo test`, which `cargo build`
# does not take. A build that fails sets status.
untested_examples() {
    local names name examples=()
    names=$(targets_of example false)
    [ -n "$names" ] || return 0
    if [ $# -gt 0 ]; then
        say "the examples are not built: ARGS are given, and they are those of cargo test"
        return 0
    fi
    for name in $names; do
        examples+=(--example "$name")
    done
    say "cargo ${suites[*]} build --profile test ${packages[*]} --all-features ${examples[*]}"
    cargo "${suites[@]}" build --profile test "${packages[@]}" --all-features "${examples[@]}" || status=$?
}

# The crates' tests of part $2 of `test` (all of them where $2 is empty), run
# with the arguments after $2, or with $1 `list` listed. A run that fails sets
# status.
crate_tests() {
    local mode=$1 part=$2
    shift 2
    local crates=("${packages[@]}" --all-features --no-fail-fast)
    case "$part" in
    "") cargo_test "$mode" "${crates[@]}" "$@" || status=$? ;;
    1)
        part_targets 1
        cargo_test "$mode" "${crates[@]}" "${part_args[@]}" "$@" || status=$?
        cargo_test "$mode" "${crates[@]}" --doc "$@" || status=$?
        if [ "$mode" = run ]; then
            untested_examples "$@"
        fi
        ;;
    2)
        part_targets 2
        cargo_test "$mode" "${crates[@]}" "${part_args[@]}" "$@" || status=$?
        ;;
    esac
}

# Merk's node store on LigninDB and GroveDB's LigninDB engine are LigninDB
# code in grovedb-merk and in grovedb, each behind the feature lignin_storage
# of its crate. They run whether or not the crates passed, or with $1 `list`
# are listed. A run that fails sets status.
beside_tests() {
    local mode=$1 package filter found
    while read -r package filter; do
        beside=(-p "$package" --features lignin_storage --lib "$filter")
        if [ "$mode" = list ]; then
            cargo_test list "${beside[@]}"
            continue
        fi
        say "cargo ${suites[*]} test ${beside[*]}"
        if ! found=$(cargo "${suites[@]}" test "${beside[@]}" -- --list); then
            printf 'lignin-ci: the tests of %s with lignin_storage do not build\n' "$package" >&2
            status=1
        elif grep -q ': test$' <<<"$found"; then
            cargo "${suites[@]}" test "${beside[@]}" || status=$?
        else
            printf 'lignin-ci: no test of %s matches %s\n' "$package" "$filter" >&2
            status=1
        fi
    done <<'BESIDE'
grovedb-merk store::lignin
grovedb engine::lignin
BESIDE
}

# Part $2 of `test` (all of it where $2 is empty), run with the arguments
# after $2 for the crates, or with $1 `list` listed: what `test` runs and what
# `test-parts` checks.
part_of_test() {
    local mode=$1 part=$2
    shift 2
    crate_tests "$mode" "$part" "$@"
    [ "$part" = 2 ] || beside_tests "$mode"
}

case "${1:-}" in
crates)
    listed crates
    ;;

rings)
    [ $# -eq 1 ] || fail "usage: lignin-ci.sh rings"
    rings
    ;;

machine)
    case "$#:${2:-}" in
    1:) machine ;;
    3:--every)
        [[ $3 =~ ^[1-9][0-9]*$ ]] || fail "usage: lignin-ci.sh machine [--every SECONDS]"
        while machine; do sleep "$3" >/dev/null 2>&1; done
        ;;
    *) fail "usage: lignin-ci.sh machine [--every SECONDS]" ;;
    esac
    ;;

test)
    shift
    part=
    if [ "${1:-}" = --part ]; then
        case "${2:-}" in
        1/2) part=1 ;;
        2/2) part=2 ;;
        *) fail "usage: lignin-ci.sh test [--part 1/2|2/2] [ARGS]" ;;
        esac
        shift 2
    fi
    package_args
    raise_open_files
    rings
    status=0
    part_of_test run "$part" "$@"
    exit "$status"
    ;;

test-parts)
    [ $# -eq 1 ] || fail "usage: lignin-ci.sh test-parts"
    package_args
    say "the tests of test, and of each of its two parts"
    all=$(part_of_test list "") || fail "the tests of test cannot be listed"
    one=$(part_of_test list 1) || fail "the tests of part 1 cannot be listed"
    two=$(part_of_test list 2) || fail "the tests of part 2 cannot be listed"
    [ -n "$all" ] && [ -n "$one" ] && [ -n "$two" ] || fail "a list of tests is empty"
    twice=$(printf '%s\n' "$all" | sort | uniq -d)
    [ -z "$twice" ] || fail "test lists a test twice by its executable and name, so the parts cannot be held to it:"$'\n'"$twice"
    twice=$(printf '%s\n%s\n' "$one" "$two" | sort | uniq -d)
    [ -z "$twice" ] || fail "tests in both parts, or twice in one:"$'\n'"$twice"
    left=$(comm -23 <(printf '%s\n' "$all" | sort) <(printf '%s\n%s\n' "$one" "$two" | sort))
    [ -z "$left" ] || fail "tests of test in neither part:"$'\n'"$left"
    more=$(comm -13 <(printf '%s\n' "$all" | sort) <(printf '%s\n%s\n' "$one" "$two" | sort))
    [ -z "$more" ] || fail "tests of a part that test does not list:"$'\n'"$more"
    count() { printf '%s\n' "$1" | wc -l | tr -d ' '; }
    executables() { printf '%s\n' "$1" | cut -f1 | sort -u | wc -l | tr -d ' '; }
    say "test lists $(count "$all") tests in $(executables "$all") executables; part 1 $(count "$one") in $(executables "$one"), part 2 $(count "$two") in $(executables "$two"): each in one part, none left out"
    ;;

features)
    say "GroveDB with no engine: no RocksDB and no LigninDB among its crates"
    build_of normal,build,dev grovedb --no-default-features --features estimated_costs |
        refuse 'rocksdb|^lignin' \
            "an engine is among the crates of grovedb with no engine"
    if grep -rn 'feature = "minimal"' grovedb/src grovedb/benches grovedb/tests; then
        fail "a gate in grovedb says minimal: it is engine_generic or rocksdb_storage (docs/lignindb/engine.md)"
    fi
    cargo check -p grovedb --no-default-features --features engine_generic
    cargo test -p grovedb --no-default-features --features estimated_costs --lib --tests
    cargo test -p grovedb-merk --no-default-features --features minimal --lib

    say "GroveDB on LigninDB alone: no RocksDB among its crates"
    build_of normal,build grovedb --no-default-features --features lignin_storage |
        refuse 'rocksdb' "RocksDB is among the crates of GroveDB on LigninDB"
    cargo check -p grovedb --no-default-features --features lignin_storage
    cargo check -p grovedb --no-default-features --features lignin_storage --lib --tests
    # No other job lints this feature set: the workspace lint has every
    # feature on, where a line that is compiled for LigninDB alone is left
    # out.
    cargo clippy -p grovedb --no-default-features --features lignin_storage --all-targets -- -D warnings
    # The suite has no engine in that build unless one is selected: with
    # LigninDB selected its tests are type-checked for LigninDB alone.
    GROVEDB_TEST_ENGINE=lignin cargo check -p grovedb --no-default-features --features lignin_storage,estimated_costs --lib --tests

    say "No build that ships has a planted feature on"
    for build in \
        "grovedb --no-default-features --features lignin_storage" \
        "grovedb-merk --no-default-features --features lignin_storage" \
        "lignindb"; do
        # The words of a build are its arguments.
        # shellcheck disable=SC2086
        cargo tree -p $build -e normal,build --prefix none --format '{p} [{f}]' |
            refuse '\[([^]]*,)?planted(,[^]]*)?\]' \
                "a crate of $build is built with the feature planted"
    done

    say "GroveDB on RocksDB alone: no LigninDB among its crates"
    build_of normal,build grovedb --no-default-features --features rocksdb_storage |
        refuse '^lignin' "LigninDB is among the crates of GroveDB on RocksDB"
    cargo check -p grovedb --no-default-features --features rocksdb_storage

    say "Merk on LigninDB alone: no RocksDB among its crates"
    build_of normal,build grovedb-merk --no-default-features --features lignin_storage |
        refuse 'rocksdb' "RocksDB is among the crates of Merk on LigninDB"
    cargo check -p grovedb-merk --no-default-features --features lignin_storage

    say "Merk on RocksDB alone: no LigninDB among its crates"
    build_of normal,build grovedb-merk --no-default-features --features rocksdb_storage |
        refuse '^lignin' "LigninDB is among the crates of Merk on RocksDB"
    cargo check -p grovedb-merk --no-default-features --features rocksdb_storage

    say "The engine chosen at the open as GroveDB's default: by the cfg, and only with both engines"
    # The cfg is to change nothing and warn of nothing where the two engines
    # are not both compiled in. `default_engine` asserts which engine a
    # `GroveDb` that names none is on in the build it is compiled in.
    the_cfg_is_silent() {
        local said
        said=$("$@" 2>&1) || fail "$* failed:"$'\n'"$said"
        if grep -q 'grovedb_default_engine' <<<"$said"; then
            fail "$* names the cfg in its output:"$'\n'"$(grep -B2 -A8 'grovedb_default_engine' <<<"$said")"
        fi
    }
    export GROVEDB_DEFAULT_ENGINE=either
    the_cfg_is_silent cargo check -p grovedb --no-default-features --features verify
    the_cfg_is_silent cargo check -p grovedb --no-default-features --features engine_generic
    the_cfg_is_silent cargo test -p grovedb --no-default-features --features rocksdb_storage --test default_engine
    the_cfg_is_silent cargo test -p grovedb --no-default-features --features lignin_storage --test default_engine
    # Which default the test of the default engine was built for is asked
    # of the names of its tests, apart from the cfg they are compiled under.
    # The list is taken whole before it is searched: `grep -q` leaves at
    # its first match, and the writer of a pipe it has left fails.
    built_for() {
        local names
        names=$(cargo test -p grovedb --features lignin_storage --test default_engine -- --list) ||
            fail "default_engine does not list its tests in this build"
        grep -q "^$1: test\$" <<<"$names" || fail "default_engine has no test $1 in this build"
    }
    # With both engines it is in force: the integration tests and the doc
    # tests are built with the engine chosen at the open as the default.
    built_for chosen_at_the_open::with_no_engine_named_a_database_is_on_the_engine_that_is_chosen_at_the_open
    cargo test -p grovedb --features lignin_storage --test '*'
    cargo test -p grovedb --features lignin_storage --doc
    unset GROVEDB_DEFAULT_ENGINE
    # With neither the variable nor a cfg handed to the compiler, the
    # default engine of a build with both engines is RocksDB.
    built_for with_no_engine_named_a_database_is_on_rocksdb
    cargo test -p grovedb --features lignin_storage --test default_engine
    # The cfg handed to the compiler reaches every crate of a build, which
    # none but grovedb reads.
    RUSTFLAGS="${RUSTFLAGS:-} --cfg grovedb_default_engine=\"either\"" \
        the_cfg_is_silent cargo check -p grovedb --no-default-features --features verify
    # The value `other`, of the variable and of the cfg among the flags
    # of the build, is an error of the build and not silence.
    if GROVEDB_DEFAULT_ENGINE=other cargo check -p grovedb --no-default-features --features verify 2>/dev/null; then
        fail "GROVEDB_DEFAULT_ENGINE=other built: the variable is either, empty or not set"
    fi
    if RUSTFLAGS="${RUSTFLAGS:-} --cfg grovedb_default_engine=\"other\"" \
        cargo check -p grovedb --no-default-features --features verify 2>/dev/null; then
        fail "--cfg grovedb_default_engine=\"other\" built: the one value of the cfg is either"
    fi

    say "The LigninDB crates that have features, with none and with every one"
    names=$(listed crates '.features | length > 0')
    for crate in $names; do
        cargo check -p "$crate" --no-default-features
        cargo check -p "$crate" --all-features
    done
    ;;

docs)
    # Not lignin-testkit, whose documentation had warnings when this step was
    # added (two ambiguous links in `diff`), nor the older crates
    # (grovedb-merk had 33 errors). A crate joins when its documentation
    # builds clean.
    package_args lignin-testkit
    say "RUSTDOCFLAGS=-D warnings cargo doc ${packages[*]} --all-features --no-deps"
    RUSTDOCFLAGS="${RUSTDOCFLAGS:-} -D warnings" \
        cargo doc "${packages[@]}" --all-features --no-deps
    ;;

release-libs)
    [ $# -eq 1 ] || fail "usage: lignin-ci.sh release-libs"
    # Every other job builds its tests with debug assertions, and the writer
    # of lignindb holds much of what it does to assertions of such a build.
    # A rule that only an assertion keeps would pass them all and fail where
    # the code ships. Here the library tests of the writer and of the layer
    # under it run as a release build has them: optimized, and with no debug
    # assertion, whatever a profile of the workspace says.
    raise_open_files
    say "cargo test --release -p lignindb -p lignin-tree --lib, with no debug assertions"
    CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=false \
        cargo test --release -p lignindb -p lignin-tree --lib
    ;;

loom)
    # A build of its own: the cfg changes every crate it compiles. Under it
    # every test of the library compiles, and only the models run in loom,
    # so each run names the modules of the models.
    export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target}/loom
    export RUSTFLAGS="${RUSTFLAGS:-} --cfg loom"
    while read -r crate models; do
        say "loom: cargo test -p $crate --release --lib $models"
        found=$(cargo test -p "$crate" --release --lib "$models" -- --list)
        grep -q ': test$' <<<"$found" || fail "no test of $crate matches $models"
        cargo test -p "$crate" --release --lib "$models"
    done <<'MODELS'
lignin-store cache::tests::races
lignindb scope::tests::model
lignindb snapshot::tests::loom
lignindb models::
MODELS
    ;;

miri)
    # Without its feature direct_io the file layer has no unsafe code of its
    # own, so a pull request runs it under one borrow model and the night
    # under both. The unsafe code of that feature is the ring's, and runs
    # on a model of the system's side under both on every run, as the
    # pool's does.
    case "$#:${2:-}" in
    1:) file_layer=("") checksum=checksum::tests::crc32c_matches ;;
    2:--full) file_layer=("" -Zmiri-tree-borrows) checksum=checksum:: ;;
    *) fail "usage: lignin-ci.sh miri [--full]" ;;
    esac
    # Every set runs, and every test target of a set, whatever failed
    # before it: one run shows the failures of every set.
    status=0
    for borrows in "${file_layer[@]}"; do
        say "Miri: the file layer ${borrows:-(Stacked Borrows)}"
        MIRIFLAGS="${MIRIFLAGS:-} -Zmiri-disable-isolation $borrows" \
            cargo "+$nightly" miri test -p lignin-io --no-fail-fast || status=$?
    done
    for borrows in "" -Zmiri-tree-borrows; do
        say "Miri: the ring of the direct I/O path ${borrows:-(Stacked Borrows)}, on a model of the system's side: no ring of the system is made"
        MIRIFLAGS="${MIRIFLAGS:-} $borrows" \
            cargo "+$nightly" miri test -p lignin-io --features direct_io --lib --no-fail-fast linux:: ||
            status=$?
    done
    for borrows in "" -Zmiri-tree-borrows; do
        say "Miri: the buffer pool ${borrows:-(Stacked Borrows)}"
        MIRIFLAGS="${MIRIFLAGS:-} $borrows" \
            cargo "+$nightly" miri test -p lignin-store --lib --no-fail-fast cache:: ||
            status=$?
    done
    # crc32c takes the instructions of the machine where it finds them
    # (x86_64, aarch64) and its tables elsewhere. A big-endian target has
    # neither, so this runs the tables, on the other byte order. A pull
    # request runs the published vectors and the random lengths; the night
    # adds the test that walks 128 MiB.
    say "Miri: the checksum's software path, big-endian ($checksum)"
    cargo "+$nightly" miri test -p lignin-format --lib --no-fail-fast \
        --target s390x-unknown-linux-gnu "$checksum" || status=$?
    exit "$status"
    ;;

fuzz-targets)
    manifest=lignin-format/fuzz/Cargo.toml
    if [ ! -e "$manifest" ]; then
        say "no $manifest: nothing to build"
        exit 0
    fi
    say "cargo check --manifest-path $manifest --bins"
    cargo "+$nightly" check --manifest-path "$manifest" --bins
    ;;

cost-model)
    # check.sh keeps the lock file it copied once; dependencies are resolved
    # afresh for each run, as for every other job.
    rm -f "${LIGNIN_COST_MODEL_WORK:-$repo/target/cost-model}/workspace/Cargo.lock"
    say "lignin-testkit/cost-model-storage/check.sh"
    lignin-testkit/cost-model-storage/check.sh
    ;;

diff-fuzz)
    seconds=${2:?"usage: lignin-ci.sh diff-fuzz SECONDS [ARGS]"}
    shift 2
    say "lignin-diff fuzz --duration $seconds $*"
    cargo run --release -p lignin-testkit --bin lignin-diff -- fuzz --duration "$seconds" "$@"
    ;;

diff-planted)
    seconds=${2:?"usage: lignin-ci.sh diff-planted SECONDS"}
    # A fuzzer that cannot find a rule taken out of the writer has shown
    # nothing by finding nothing. These three are rules of what a commit
    # states to the log of a store: with one out, the engines have to
    # differ in time on a case whose comparison with the rule in finds no
    # divergence, is not cut short and goes past the step at which they
    # differed. The test kit is built with its feature `planted` for
    # them, which no build that ships has. The cases are of the shape of
    # the nightly run over a store, which for now is without the scene of
    # an indexed tree, without the scene of a first touch behind an open
    # and without readers beside an open block.
    for rule in EntryLeftOut DropRecordLeftOut SaidOtherwiseToTheLog:Removal; do
        say "lignin-diff seeded --over-a-store --seldom-refused --plant $rule"
        cargo run --release -p lignin-testkit --features planted --bin lignin-diff -- \
            seeded --seed 1 --duration "$seconds" --no-shrink \
            --over-a-store --seldom-refused --no-indexed-scene \
            --looks-every 0 --no-first-touch-scene --plant "$rule"
    done
    ;;

corpus)
    shift
    say "lignin-golden replay $*"
    cargo run --release -p lignin-testkit --bin lignin-golden -- replay "$@"
    ;;

corpus-reference)
    shift
    say "lignin-golden replay --reference $*"
    cargo run --release -p lignin-testkit --bin lignin-golden -- replay --reference "$@"
    ;;

corpus-at-pin)
    shift
    # The script gives the pinned build this checkout's lock file, which is
    # not committed.
    [ -e Cargo.lock ] || cargo generate-lockfile
    into=$(mktemp -d)
    trap 'rm -rf "$into"' EXIT
    say "record-at-pin.sh into $into $*"
    lignin-testkit/corpus/record-at-pin.sh "$into" "$@"
    say "the recording against lignin-testkit/corpus"
    recorded=$(cd "$into" && find . -name '*.trace' | sort)
    [ -n "$recorded" ] || fail "nothing was recorded"
    differ=0
    for name in $recorded; do
        if ! cmp -s "$into/$name" "lignin-testkit/corpus/$name"; then
            echo "differs from the committed corpus: $name"
            differ=1
        fi
    done
    # The whole standard scale, one grove version of it, or the reference
    # scale records every committed trace of it and nothing else. Other selections are checked
    # trace by trace only.
    expected=
    if [ $# -eq 0 ]; then
        expected=$(cd lignin-testkit/corpus && find . -path ./reference -prune -o -name '*.trace' -print | sort)
    elif [ $# -eq 2 ] && [ "$1" = --grove-version ]; then
        expected=$(cd lignin-testkit/corpus && find "./v$2" -name '*.trace' | sort)
    elif [ $# -eq 1 ] && [ "$1" = --reference ]; then
        expected=$(cd lignin-testkit/corpus && find ./reference -name '*.trace' | sort)
    fi
    if [ -n "$expected" ] && [ "$expected" != "$recorded" ]; then
        echo "the traces recorded are not those committed:"
        diff <(echo "$expected") <(echo "$recorded") || true
        differ=1
    fi
    [ "$differ" = 0 ] || fail "the corpus does not come out of its pinned engine as committed"
    echo "$(wc -l <<<"$recorded") traces recorded, all as committed"
    ;;

fuzz-decoders)
    seconds=${2:?"usage: lignin-ci.sh fuzz-decoders SECONDS"}
    if [ ! -e lignin-format/fuzz/Cargo.toml ]; then
        say "no lignin-format/fuzz/Cargo.toml: nothing to fuzz"
        exit 0
    fi
    # The targets run beside each other, LIGNIN_FUZZ_JOBS at a time: half
    # the processors where it is not set, so that each target has a core
    # of its own where two processors share one. A target runs for SECONDS
    # however many run beside it. What it prints is kept and shown when
    # the targets that ran with it have ended.
    processors=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN)
    jobs=${LIGNIN_FUZZ_JOBS:-$(((processors + 1) / 2))}
    case $jobs in
    '' | 0 | *[!0-9]*) fail "LIGNIN_FUZZ_JOBS is no count above 0: $jobs" ;;
    esac
    seeds=$(mktemp -d)
    output=$(mktemp -d)
    trap 'rm -rf "$seeds" "$output"' EXIT
    cd lignin-format/fuzz
    ./seed.sh "$seeds"
    cargo "+$nightly" fuzz build -s none --debug-assertions
    targets=$(listed cargo "+$nightly" fuzz list)
    # shellcheck disable=SC2086
    set -- $targets
    failed=
    while [ $# -gt 0 ]; do
        together=("${@:1:$jobs}")
        shift "${#together[@]}"
        say "cargo fuzz run ${together[*]}, each for $seconds s"
        pids=()
        for target in "${together[@]}"; do
            mkdir -p "corpus/$target" "$seeds/$target"
            cargo "+$nightly" fuzz run -s none --debug-assertions "$target" \
                "corpus/$target" "$seeds/$target" -- -max_total_time="$seconds" -rss_limit_mb=2048 \
                >"$output/$target" 2>&1 &
            pids+=("$!")
        done
        for at in "${!together[@]}"; do
            target=${together[$at]}
            wait "${pids[$at]}" || failed="$failed $target"
            say "$target"
            cat "$output/$target"
        done
    done
    [ -z "$failed" ] || fail "fuzz targets that failed:$failed"
    ;;

crash)
    shift
    # The campaign's own acceptance test first: a campaign that does not
    # find a planted defect has shown nothing by finding none.
    say "lignin-crash planted"
    cargo run --release -p lignin-testkit --bin lignin-crash -- planted
    say "lignin-crash run $*"
    cargo run --release -p lignin-testkit --bin lignin-crash -- run "$@"
    ;;

crash-v2)
    shift
    # As above, for the page store of the new design: every rule of it that
    # can be taken out, and every sync the file layer can report and not
    # make, is found before a campaign that finds nothing counts.
    say "lignin-crash v2 planted"
    cargo run --release -p lignin-testkit --bin lignin-crash -- v2 planted
    say "lignin-crash v2 run $*"
    cargo run --release -p lignin-testkit --bin lignin-crash -- v2 run "$@"
    ;;

crash-engine)
    shift
    # A seed gives the streams of a run of this campaign, and not its crash
    # states, so each of the four commands is told where to keep the files
    # of a crash state in which it finds a violation: a directory of its own
    # under the one the caller names. `planted` keeps only those of a run
    # that has a violation with no defect planted.
    # (An empty array is unset to the bash of macOS under `set -u`, hence
    # the `+` forms below.)
    kept=
    seed=
    for ((at = 1; at <= $#; at++)); do
        next=$((at + 1))
        if [ "${!at}" = --save ]; then
            kept=${!next:?"lignin-ci.sh crash-engine: --save needs a directory"}
        fi
        if [ "${!at}" = --seed ]; then
            seed=${!next:?"lignin-ci.sh crash-engine: --seed needs a number"}
        fi
    done
    planted=()
    wiped=()
    scene=(--flat-records --lineages 1 --runs 12 --jobs 4 --quiet)
    if [ -n "$kept" ]; then
        planted=(--save "$kept/planted")
        wiped=(--save "$kept/wipe")
        scene+=(--save "$kept/flat-records")
    fi
    scene+=(--seed "${seed:-110}")
    # As for the store's campaign: what is planted has to be found first.
    # Then the second sentence of the campaign's acceptance test by itself:
    # a crash at any point during a wipe leaves the database as it was or
    # empty.
    say "lignin-crash engine planted"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine planted --jobs 4 ${planted[@]+"${planted[@]}"}
    say "lignin-crash engine wipe"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine wipe --runs 4 --jobs 4 --quiet ${wiped[@]+"${wiped[@]}"}
    # Then runs that take the scene of trees that keep flat records, each
    # with one lineage. The campaign gives the scene to the runs whose seeds
    # draw it, one in four, and the two runs of a pull request draw none.
    # They begin at the seed the caller names, so a night has its own, and
    # at seed 110 where it names none: of the twelve runs from there, a
    # crash falls inside every act of the scene that writes.
    say "lignin-crash engine run ${scene[*]}"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "${scene[@]}"
    say "lignin-crash engine run $*"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "$@"
    ;;

crash-engine-store)
    shift
    # The engine that writes into a page store. As for the other
    # campaigns, what is planted has to be found first. Then runs with four
    # writes of a write-back in flight, runs with failed syncs in the
    # store, runs with faults of every kind planted in it, runs with no
    # reader beside the open block, and the campaign. Each is told where
    # to keep the files of a crash state in which it finds a violation:
    # the campaign the directory the caller names, and each of the
    # others a directory of its own under it. Of the planted defects
    # that is a violation of a run with no defect; the runs of a defect
    # keep nothing. The runs before the campaign begin at the seed the
    # caller names, so a night has its own, but those with faults of
    # every kind (below); the planted defects are looked for from seed 1
    # on.
    # The runs with failed syncs begin at seed 32 where the caller names
    # no seed: some lower ones come to what another change of the writer
    # mends.
    # The runs with faults of every kind are the six of seeds 32 to 37,
    # whatever seed the caller names: behind a failed append to the
    # journal of its page store the writer makes the write-back of a
    # hand-over again and again, which the campaign stops at by name in
    # about one such run in two, and in none of these six. The mend of
    # that fault takes the fixed range out: these runs are then sixteen
    # from the caller's seed, as the others are.
    kept=
    seed=
    for ((at = 1; at <= $#; at++)); do
        next=$((at + 1))
        if [ "${!at}" = --save ]; then
            kept=${!next:?"lignin-ci.sh crash-engine-store: --save needs a directory"}
        fi
        if [ "${!at}" = --seed ]; then
            seed=${!next:?"lignin-ci.sh crash-engine-store: --seed needs a number"}
        fi
    done
    planted=()
    flight=(--over-a-store --writes-in-flight 4 --runs 16 --jobs 4 --quiet)
    syncs=(--over-a-store --faults syncs --runs 16 --jobs 4 --quiet)
    faults=(--over-a-store --faults all --runs 6 --jobs 4 --quiet)
    alone=(--over-a-store --no-readers-beside --runs 16 --jobs 4 --quiet)
    if [ -n "$kept" ]; then
        planted=(--save "$kept/planted")
        flight+=(--save "$kept/four-in-flight")
        syncs+=(--save "$kept/failed-syncs")
        faults+=(--save "$kept/faults")
        alone+=(--save "$kept/no-readers")
    fi
    flight+=(--seed "${seed:-1}")
    syncs+=(--seed "${seed:-32}")
    faults+=(--seed 32)
    alone+=(--seed "${seed:-1}")
    say "lignin-crash engine planted --over-a-store"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine planted --over-a-store --jobs 4 ${planted[@]+"${planted[@]}"}
    say "lignin-crash engine run ${flight[*]}"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "${flight[@]}"
    say "lignin-crash engine run ${syncs[*]}"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "${syncs[@]}"
    say "lignin-crash engine run ${faults[*]}"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "${faults[@]}"
    # The commit of a block beside which a reader has read the grove
    # appends another group than the commit of that block with no reader:
    # runs with no such reader are runs of their own.
    say "lignin-crash engine run ${alone[*]}"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run "${alone[@]}"
    say "lignin-crash engine run --over-a-store $*"
    cargo run --release -p lignin-testkit --bin lignin-crash -- engine run --over-a-store "$@"
    ;;

crash-engine-store-planted)
    shift
    # The faults of the engine's writer that the campaign over a page store
    # has to find, each planted in turn. Only a build of the kit with its
    # feature `planted` has them, and the campaign itself is run by a
    # build without it: with it every writer of the build asks at each
    # of its rules whether a fault is planted.
    say "lignin-crash engine planted --over-a-store $*, with the faults of the writer"
    cargo run --release -p lignin-testkit --features planted --bin lignin-crash -- engine planted --over-a-store "$@"
    # Those that only the runs find which take the scene of trees that
    # keep flat records and have keyed children.
    say "lignin-crash engine planted --over-a-store --flat-records $*"
    cargo run --release -p lignin-testkit --features planted --bin lignin-crash -- engine planted --over-a-store --flat-records "$@"
    ;;

miri-schedules)
    seeds=${2:?"usage: lignin-ci.sh miri-schedules SEEDS"}
    for borrows in "" -Zmiri-tree-borrows; do
        say "Miri: the pool's races under $seeds schedules ${borrows:-(Stacked Borrows)}"
        MIRIFLAGS="${MIRIFLAGS:-} -Zmiri-many-seeds=0..$seeds $borrows" \
            cargo "+$nightly" miri test -p lignin-store --lib cache::tests::races
    done
    ;;

schedules)
    points=${2:-all}
    [[ $points == all || $points =~ ^[1-9][0-9]*$ ]] ||
        fail "usage: lignin-ci.sh schedules [POINTS]"
    export LIGNIN_SCHEDULE_POINTS=$points
    say "the schedules of the engine, $points points of each step"
    sweeps=(cargo test -p lignindb --lib db::tests::schedules::)
    found=$("${sweeps[@]}" -- --list)
    grep -q ': test$' <<<"$found" || fail "no test of lignindb is a schedule"
    "${sweeps[@]}" -- --nocapture
    ;;

hosts)
    seed=${2:-1}
    [[ $seed =~ ^[0-9]+$ ]] || fail "usage: lignin-ci.sh hosts [SEED]"
    # The groves of eight traces are open on RocksDB at once.
    raise_open_files
    export LIGNIN_HOSTS_SEED=$seed
    # The test kit's own tests hold one grove in eight whole. This command
    # holds every grove, unless its caller names another share: the nightly
    # workflow names one grove in 32 on a pull request that changes it.
    export LIGNIN_HOSTS_GROVES=${LIGNIN_HOSTS_GROVES:-all}
    say "the hosts of the pages in the groves of the corpus, seed $seed, LIGNIN_HOSTS_GROVES=$LIGNIN_HOSTS_GROVES"
    groves=(cargo test -p lignin-testkit --test v2_hosts the_groves_of_the_corpus_are_walked_as_rocksdb_has_them)
    found=$("${groves[@]}" -- --list)
    grep -q ': test$' <<<"$found" || fail "no test of v2_hosts is the one of the groves of the corpus"
    "${groves[@]}" -- --nocapture
    ;;

stress | tsan)
    seconds=${2:-}
    [[ $seconds =~ ^[1-9][0-9]*$ ]] || fail "usage: lignin-ci.sh $1 SECONDS"
    # The stress test holds a database and a checkpoint of it open at
    # once, both in small files.
    raise_open_files
    # An optimised build with the assertions of a debug build, in a
    # directory of its own: the profile is not the one of a release.
    export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true
    export CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
    export LIGNIN_STRESS_SECONDS=$seconds
    export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target}/$1
    long=(-p lignindb --release --lib db::tests::stress::an_hour_of_stress)
    runner=(cargo test)
    under=
    if [ "$1" = tsan ]; then
        # ThreadSanitizer needs the standard library built with it, which
        # asks for a target by name. A test binary in which it reported a
        # data race ends with a failure, whatever its tests said.
        host=$(rustc "+$nightly" -vV | sed -n 's/^host: //p')
        [ -n "$host" ] || fail "the toolchain $nightly names no host"
        export RUSTFLAGS="${RUSTFLAGS:-} -Zsanitizer=thread"
        runner=(cargo "+$nightly" test -Zbuild-std --target "$host")
        under="ThreadSanitizer: "
        while read -r crate tests; do
            say "ThreadSanitizer: cargo test -p $crate --release --lib $tests"
            found=$("${runner[@]}" -p "$crate" --release --lib "$tests" -- --list)
            grep -q ': test$' <<<"$found" || fail "no test of $crate matches $tests"
            "${runner[@]}" -p "$crate" --release --lib "$tests"
        done <<'THREADED'
lignin-store cache::tests::
lignindb snapshot::tests::
lignindb scope::tests::
lignindb models::
lignindb db::tests::schedules::
lignindb db::tests::reclaim::
lignindb db::tests::kept::
lignindb commit::tests::cleaner::the_cleaner_runs_beside
THREADED
    fi
    say "${under}the stress test of the engine for $seconds s"
    found=$("${runner[@]}" "${long[@]}" -- --ignored --list)
    grep -q ': test$' <<<"$found" || fail "no test of lignindb is the long stress test"
    "${runner[@]}" "${long[@]}" -- --ignored --nocapture
    ;;

*)
    awk 'NR > 1 && /^set -euo/ { exit } NR > 1' "${BASH_SOURCE[0]}" >&2
    exit 2
    ;;
esac
