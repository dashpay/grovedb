#!/usr/bin/env bash
# The sittings of the scorecard (docs/lignindb/scorecard.md), which fixes every number of turns,
# groups and runs that stands here.
#
#   card.sh quick BIN STATE OUT    cycles, instructions, bytes, pages, reads of storage and CPU of
#                                  every row, and the wall time of the warm reads
#   card.sh full  BIN STATE OUT    the wall time of the other rows, and the same again beside it
#   card.sh queries BIN STATE OUT  the queries of Drive, each without a proof and with one: warm,
#                                  right after writes, cold, on a state larger than memory, and
#                                  beside commits
#   card.sh table OUT              the tables of what OUT holds, from the raw turns and reports
#
# BIN is a release build of lignin-bench. STATE holds the reference state of both engines
# (`run --keep --creates 0 --updates 0 --deletes 0`). Its reads are of a state that was aged after that,
# in AGED (`age --steps 2000000` over a copy of STATE). OUT is a
# directory on the disk that is measured. CORES (default 0-3) are the CPUs of both engines, TMPFS
# (default /dev/shm) takes the copies of a state in memory. What OUT holds already is not sat again,
# so a card that was cut off goes on where it was; STEPS names the steps to sit, all by default.
# WORKLOAD (default empty) is the workload STATE was made with, where it is not the reference:
# "--seed 7 --sizes mixed" is the one held out of the tuning.
# `queries` needs READ_SEED, which the documents and owners it asks for are drawn from, and in
# STATE_BY_TIME a state loaded and aged so, with --index owner-created beside those options.
# It needs systemd with cgroup v2, and `perf` that counts for the caller.
set -euo pipefail

usage() { sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//' >&2; exit 2; }

mode=${1:-}
case $mode in
    quick | full | queries) [ $# = 4 ] || usage; bin=$(realpath "$2") state=$(realpath "$3") by_time=$(realpath "${STATE_BY_TIME:-$3}") aged=$(realpath "${AGED:-$3}"); mkdir -p "$4"; out=$(realpath "$4") ;;
    table) [ $# = 2 ] || usage; out=$(realpath "$2") bin=${BIN:-$2/lignin-bench} ;;
    *) usage ;;
esac
cores=${CORES:-0-3}
ram=${TMPFS:-/dev/shm}/lignin-card
read -r -a workload <<< "${WORKLOAD:-}"
# What the quick card is judged on. Its sittings time every turn too, and those times are not shown.
counts='cycles,instructions,bytes read,size on disk,commit cycles,commit instructions,whole block cycles,whole block instructions,CPU of every thread,bytes logged'
# And the queries beside commits, whose times are rows of their own.
beside='wall median,wall 99th percentile,cycles,instructions,commit wall median,whole block wall median'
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
    local name shape
    echo "# lignin-bench $(sha256sum < "$bin" | cut -c1-16)"
    for name in reads-256 reads-162 paced back-to-back larger-than-memory larger-control paced-by-time back-to-back-by-time bytes-by-time full-paced full-disk; do
        [ -s "$out/$name.json" ] || continue
        case $name in
            reads-256 | full-*) "$bin" pair-table "$out/$name.json" ;;
            bytes-by-time) "$bin" pair-table --measures "physical bytes,bytes logged" "$out/$name.json" ;;
            *) "$bin" pair-table --measures "$counts" "$out/$name.json" ;;
        esac
    done
    for name in warm after warm-512 after-512 cold larger larger-control beside; do
        for shape in 0 1 2 3 4 5; do
            [ -s "$out/$name-$shape.json" ] || continue
            [ "$name-$shape" = larger-0 ] && echo "limit 512 MiB, the state about twice that; at 384 RocksDB is killed: it keeps 128 MiB of flushed writes beside the 64 it fills"
            case $name in
                warm) "$bin" pair-table --scored "wall median,$counts" "$out/$name-$shape.json" ;;
                after) "$bin" pair-table --scored "$counts" "$out/$name-$shape.json" ;;
                *-512) "$bin" pair-table --scored none "$out/$name-$shape.json" ;;
                beside) "$bin" pair-table --measures "$beside" "$out/$name-$shape.json" ;;
                *) "$bin" pair-table --measures "$counts" "$out/$name-$shape.json" ;;
            esac
        done
    done
    for name in runs writes-paced loads-by-time; do
        [ -s "$out/$name-3.json" ] && { echo "$name"; "$bin" repeats "$out/$name"-[123].json; }
    done
    return 0
}

if [ "$mode" != table ]; then
    # The program runs from memory: on a busy machine its own pages leave the file cache, and to read
    # them back is a read of storage in a turn whose state is in memory.
    cp "$bin" "$out/lignin-bench"
    mkdir -p "$ram"
    cp "$bin" "$ram/lignin-bench"
    bin=$ram/lignin-bench
    # Both engines start a block at the same times: where the state is in memory, and where not.
    paced=(--every-ms 250)
    paced_larger=(--every-ms 500)
    # So has the state by time, where a block costs several times as much.
    paced_by_time=(--every-ms 500)
    # Before each group of reads both engines age their state by 1,500 steps. They flush by themselves,
    # about every other time, so 48 groups see RocksDB some twelve times each with 0, 1, 2 and 3 files
    # in level 0. Then they make 600 untimed reads.
    between=(--between 1500 --unflushed --rewarm 600)
    cold=(--drop-group cold)
    reads=("${between[@]}" --plan point_get:1000:48 --plan point_query_proof:400:48)
    churn=(--plan churn:5000:10)
    trap 'rm -f "$ram/lignin-bench"; rmdir "$ram" "$out/copies" 2>/dev/null || true' EXIT
fi
# queries NAME LIMIT COPIES PREFIX GROUPS SIZES ARGS...: the twelve queries, the last two over the
# state by time. SIZES are the units of a turn, of each query and then of each proof.
queries() {
    local name=$1 limit=$2 copies=$3 prefix=$4 groups=$5 sizes=$6 index=0 shape half plan=()
    shift 6
    local -a size
    read -r -a size <<< "$sizes"
    for half in query proof; do
        for shape in document absent keys range owner dated; do
            plan[index]=$prefix${shape}_$half:${size[index]}:$groups
            index=$((index + 1))
        done
    done
    local seed=(--read-seed "${READ_SEED:?names no seed}")
    for shape in ${shapes:-0 1 2 3 4 5}; do
        [ "$shape" = 5 ] && continue
        state=$aged sit "$name-$shape" "$limit" "$copies" "$@" "${seed[@]}" --plan "${plan[shape]}" --plan "${plan[shape + 6]}"
    done
    [[ " ${shapes:-5} " == *" 5 "* ]] || return 0
    state=$by_time sit "$name-5" "$limit" "$copies" "$@" "${seed[@]}" --index owner-created --plan "${plan[5]}" --plan "${plan[11]}"
}

case $mode in
    quick)
        # The state in memory: the reads at both sizes of the pool, then the writes at steady state.
        state=$aged sit reads-256 6G "$ram" "${cold[@]}" "${reads[@]}" --plan references_proof:40:48
        state=$aged sit reads-162 6G "$ram" "${cold[@]}" "${reads[@]}" --plan references_proof:40:48 --set cache_mb=162
        writes=(--plan create:600:96 --plan update:600:48 --plan delete:600:48)
        sit paced 6G "$ram" "${cold[@]}" "${paced[@]}" "${churn[@]}" "${writes[@]}"
        sit back-to-back 6G "$ram" "${cold[@]}" "${churn[@]}" "${writes[@]}"
        # The state larger than the memory, on disk, and the same with room: what the machine takes
        # back by itself shows in the second.
        larger=(--plan create:600:24 --plan update:600:24 --plan delete:600:24)
        sit larger-than-memory 384M "$out/copies" "${paced_larger[@]}" "${larger[@]}"
        sit larger-control 4G "$out/copies" "${paced_larger[@]}" "${larger[@]}"
        # The state by time, whose writes are the next steps of its ageing: creates, deletes and
        # replaces of documents that live, two, two and one of five.
        by_steps=(--index owner-created --plan step:600:96)
        state=$by_time sit paced-by-time 6G "$ram" "${cold[@]}" "${paced_by_time[@]}" "${by_steps[@]}"
        state=$by_time sit back-to-back-by-time 6G "$ram" "${cold[@]}" "${by_steps[@]}"
        # Its physical bytes: turns so long that the wait for the background work at the end of each,
        # which is counted, is a small part of them. Those of the reference state are in the whole runs.
        state=$by_time sit bytes-by-time 6G "$ram" --index owner-created --plan step:36000:6
        # Whole runs: the load and long phases back to back with the size, the checkpoint, the reopen
        # and the cold reads, and long phases on the schedule.
        phases=(--churn 100000 --creates 200000 --updates 200000 --deletes 200000)
        whole runs run --scratch "$out/runs" "${phases[@]}"
        phases=(--churn 50000 --creates 100000 --updates 100000 --deletes 100000)
        whole writes-paced writes --scratch "$state" --copies "$ram" "${phases[@]}" "${paced[@]}"
        ;;
    queries)
        sizes="2000 2000 40 100 40 20 400 400 20 40 40 20"
        # Right after writes a read costs less from one to the next, so the number of them is part of
        # the row: each engine makes two turns behind the steps.
        first="1000 1000 40 100 40 20 400 400 20 40 40 20"
        few="100 100 5 20 5 5 100 100 5 20 5 5"
        after=(--between 1500 --unflushed --rewarm 0)
        queries warm 6G "$ram" "" 48 "$sizes" "${cold[@]}" "${between[@]}"
        queries after 6G "$ram" "" 48 "$first" "${cold[@]}" "${after[@]}"
        # The same two with a pool that holds the state: shown beside them, and not scored.
        queries warm-512 6G "$ram" "" 48 "$sizes" "${cold[@]}" "${between[@]}" --set cache_mb=512
        queries after-512 6G "$ram" "" 48 "$first" "${cold[@]}" "${after[@]}" --set cache_mb=512
        # A database that was just opened has written nothing yet, so here a flush follows the steps.
        # RocksDB's process grows with every opening, and a cold read finds nothing in memory anyway.
        queries cold 1G "$out/copies" cold_ 24 "6 6 4 6 4 4 6 6 4 6 4 4" --between 1500 --rewarm 0
        # RocksDB keeps 128 MiB of what it has flushed for its transactions, and was killed at 384.
        small=(--between 1500 --unflushed --rewarm 60)
        queries larger 512M "$out/copies" "" 48 "$few" "${small[@]}"
        # What the machine takes back by itself: of two shapes, one document and an owner's.
        shapes="0 4" queries larger-control 4G "$out/copies" "" 48 "$few" "${small[@]}"
        # The size of the state by time after its load, three times; aged, it is in every sitting above.
        whole loads-by-time run --scratch "$out/runs" --index owner-created --creates 0 --updates 0 --deletes 0 \
            --point-reads 20 --reference-reads 5 --warmup-reads 30 --cold-reads 0 --checkpoints 0 --reopens 0
        queries beside 6G "$ram" beside_ 48 "8 8 8 8 8 8 8 8 8 8 8 8" "${cold[@]}" "${between[@]}"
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
