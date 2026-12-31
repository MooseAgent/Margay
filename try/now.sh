#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: what each thread does with its time as a run gets more of them,
# beside as many runs of 1 thread at once, which share nothing but the machine
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=perf
export CARGO_PROFILE_BENCH_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none
clos=$(cargo bench --locked --features mimalloc --bench clos --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1)
cargo build --release --locked --features mimalloc --example ue_1_1 2>/dev/null
ue=target/release/examples/ue_1_1
permutation() { echo "Nodes $1"; echo "Connections $1"; for ((i = 0; i < $1; i++)); do echo "$i->$(((i + $1 / 2) % $1)) id $((i + 1)) start 0 size $2"; done; }
permutation 1024 4000000 >/tmp/1024.cm
permutation 8192 1000000 >/tmp/8192.cm
least() { sort -n | head -1; }
for size in '16 16 10000' '64 32 1500' '256 32 300'; do
    for turn in 1 2 3; do
        for threads in 1 2 3 4; do
            # shellcheck disable=SC2086
            "$clos" $size "$threads" 2>/tmp/clocks | awk '{ print $(NF-3) }' >/tmp/ns
            echo "$(cat /tmp/ns) $(tr '\n' ';' </tmp/clocks)" >>"/tmp/clos.$threads"
        done
        for copies in 2 4; do
            for ((i = 0; i < copies; i++)); do
                # shellcheck disable=SC2086
                "$clos" $size 1 2>/dev/null | awk '{ print $(NF-3) }' >"/tmp/copy.$i" &
            done
            wait
            cat /tmp/copy.? | awk '{ s += $1; n++ } END { print s / n }' >>"/tmp/copies.$copies"
            rm /tmp/copy.?
        done
    done
    for threads in 1 2 3 4; do echo "@clos $size threads=$threads ns: $(least <"/tmp/clos.$threads")"; done
    for copies in 2 4; do echo "@clos $size copies=$copies ns of each: $(least <"/tmp/copies.$copies")"; done
    rm /tmp/clos.? /tmp/copies.?
done
for run in '16 /tmp/1024.cm' '32 /tmp/8192.cm'; do
    for turn in 1 2 3; do
        for threads in 1 2 3 4; do
            # shellcheck disable=SC2086
            /usr/bin/time -f %e -o /tmp/s "$ue" $run threads="$threads" 2>/tmp/clocks | tail -1 >/tmp/last
            echo "$(cat /tmp/s) $(tail -1 /tmp/last | grep -o 'events.*') $(tr '\n' ';' </tmp/clocks)" >>"/tmp/ue.$threads"
        done
    done
    for threads in 1 2 3 4; do echo "@ue $run threads=$threads s: $(least <"/tmp/ue.$threads")"; done
    rm /tmp/ue.?
done
# which code waits for memory: the same work per event in a small and a large network
permutation 128 4000000 >/tmp/128.cm
for run in '8 /tmp/128.cm' '32 /tmp/8192.cm'; do
    # shellcheck disable=SC2086
    "$perf" stat -x, -e cycles:u,instructions:u,branch-misses:u "$ue" $run 2>&1 >/dev/null | awk -F, 'NF > 3 { print "@ue", $3, $1 }'
    # shellcheck disable=SC2086
    "$perf" record -q -e cycles:u -o /tmp/record "$ue" $run >/dev/null 2>&1 || continue
    "$perf" report -i /tmp/record --stdio --percent-limit 1 -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | head -30 | cut -c1-170 | sed "s/^/@top ${run%% *}: /"
done
