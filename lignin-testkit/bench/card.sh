#!/usr/bin/env bash
# The sittings of the scorecard (docs/lignindb/scorecard.md), which fixes every number of turns,
# groups and runs that stands here.
#
#   card.sh quick BIN STATE OUT    cycles, instructions, bytes, pages, reads of storage and CPU of
#                                  every row, and the wall time of the warm reads
#   card.sh full  BIN STATE OUT    the wall time of the other rows, and the same again beside it
#   card.sh table OUT              the tables of what OUT holds, from the raw turns and reports
#
# BIN is a release build of lignin-bench. STATE holds the reference state of both engines
# (`run --keep --creates 0 --updates 0 --deletes 0`, LigninDB's with --set pace=block). OUT is a
# directory on the disk that is measured. CORES (default 0-3) are the CPUs of both engines, TMPFS
# (default /dev/shm) takes the copies of a state in memory. What OUT holds already is not sat again,
# so a card that was cut off goes on where it was; STEPS names the steps to sit, all by default.
# WORKLOAD (default empty) is the workload STATE was made with, where it is not the reference:
# "--seed 7 --sizes mixed" is the one held out of the tuning.
# It needs systemd with cgroup v2, and `perf` that counts for the caller.
set -euo pipefail

usage() { sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//' >&2; exit 2; }

mode=${1:-}
case $mode in
    quick | full) [ $# = 4 ] || usage; bin=$(realpath "$2") state=$(realpath "$3"); mkdir -p "$4"; out=$(realpath "$4") ;;
    table) [ $# = 2 ] || usage; out=$(realpath "$2") bin=${BIN:-$2/lignin-bench} ;;
    *) usage ;;
esac
cores=${CORES:-0-3}
ram=${TMPFS:-/dev/shm}/lignin-card
read -r -a workload <<< "${WORKLOAD:-}"
# What the quick card is judged on. Its sittings time every turn too, and those times are not shown.
counts='cycles,instructions,commit cycles,commit instructions,whole block cycles,CPU of every thread,bytes logged'
export LIGNIN_BENCH_PERF_EVENTS=cycles:u,cycles:k

wanted() { [ -z "${STEPS:-}" ] || [[ " $STEPS " == *" $1 "* ]]; }

# The machine beside a step, before and after it.
machine() { date -u; uptime; cat /proc/pressure/cpu /proc/pressure/memory /proc/pressure/io; }

# sit NAME LIMIT COPIES ARGS...: a sitting of both engines in turns.
sit() {
    local name=$1 limit=$2 copies=$3
    shift 3
    if ! wanted "$name" || [ -s "$out/$name.json" ]; then return 0; fi
    machine > "$out/$name.machine"
    "$bin" pair --scratch "$state" --copies "$copies" --out "$out/$name.json" --perf --warmup-reads 2000 \
        --drop-load 8 --drop-steal 0.2 \
        --wrap "systemd-run --user --scope -q -p MemoryMax=$limit -p MemorySwapMax=0 -p IOAccounting=yes taskset -c $cores" \
        ${workload[@]+"${workload[@]}"} "$@" > "$out/$name.first.txt" 2> "$out/$name.err" || { tail -3 "$out/$name.err" >&2; return 1; }
    machine >> "$out/$name.machine"
}

# whole NAME COMMAND ARGS...: three whole runs of both engines, one after another.
whole() {
    local name=$1 command=$2 run
    shift 2
    wanted "$name" || return 0
    for run in 1 2 3; do
        [ -s "$out/$name-$run.json" ] && continue
        machine > "$out/$name-$run.machine"
        systemd-run --user --scope -q -p MemoryMax=8G -p MemorySwapMax=0 -p IOAccounting=yes taskset -c "$cores" \
            "$bin" "$command" --engine rocksdb --engine lignindb --perf --out "$out/$name-$run.part" ${workload[@]+"${workload[@]}"} "$@" \
            > "$out/$name-$run.txt" 2> "$out/$name-$run.err" || { tail -3 "$out/$name-$run.err" >&2; return 1; }
        mv "$out/$name-$run.part" "$out/$name-$run.json"
        machine >> "$out/$name-$run.machine"
    done
}

tables() {
    local name
    echo "# lignin-bench $(sha256sum < "$bin" | cut -c1-16)"
    for name in reads-256 reads-162 paced back-to-back larger-than-memory larger-control full-paced full-disk; do
        [ -s "$out/$name.json" ] || continue
        case $name in
            reads-256 | full-*) "$bin" pair-table "$out/$name.json" ;;
            *) "$bin" pair-table --measures "$counts" "$out/$name.json" ;;
        esac
    done
    for name in runs writes-paced; do
        [ -s "$out/$name-3.json" ] && { echo "$name"; "$bin" repeats "$out/$name"-[123].json; }
    done
    return 0
}

if [ "$mode" != table ]; then
    cp "$bin" "$out/lignin-bench"
    bin=$out/lignin-bench
    paced=(--set pace=block)
    cold=(--drop-group cold)
    reads=(--plan point_get:1000:48 --plan point_query_proof:400:48)
    churn=(--plan churn:5000:10)
    trap 'rmdir "$ram" "$out/copies" 2>/dev/null || true' EXIT
fi
case $mode in
    quick)
        # The state in memory: the reads at both sizes of the pool, then the writes at steady state.
        sit reads-256 4G "$ram" "${cold[@]}" "${reads[@]}" --plan references_proof:40:152
        sit reads-162 4G "$ram" "${cold[@]}" "${reads[@]}" --plan references_proof:40:48 --set cache_mb=162
        writes=(--plan create:600:96 --plan update:600:48 --plan delete:600:48)
        sit paced 6G "$ram" "${cold[@]}" "${paced[@]}" "${churn[@]}" "${writes[@]}"
        sit back-to-back 6G "$ram" "${cold[@]}" "${churn[@]}" "${writes[@]}"
        # The state larger than the memory, on disk, and the same with room: what the machine takes
        # back by itself shows in the second.
        larger=(--plan create:600:24 --plan update:600:24 --plan delete:600:24)
        sit larger-than-memory 384M "$out/copies" "${paced[@]}" "${larger[@]}"
        sit larger-control 4G "$out/copies" "${paced[@]}" "${larger[@]}"
        # Whole runs: the load and long phases back to back with the size, the checkpoint, the reopen
        # and the cold reads, and long phases with write-back paced by the block.
        phases=(--churn 100000 --creates 200000 --updates 200000 --deletes 200000)
        whole runs run --scratch "$out/runs" "${phases[@]}"
        whole writes-paced writes --scratch "$state" --copies "$ram" "${phases[@]}" "${paced[@]}"
        ;;
    full)
        # The times of the writes on both file systems: a win has to hold in both.
        sit full-paced 6G "$ram" "${cold[@]}" "${paced[@]}" "${churn[@]}" \
            --plan create:600:96 --plan update:600:48 --plan delete:600:48
        sit full-disk 6G "$out/copies" "${cold[@]}" "${paced[@]}" "${churn[@]}" \
            --plan create:600:96 --plan update:600:48 --plan delete:600:48
        ;;
esac
tables | tee "$out/card.txt"
