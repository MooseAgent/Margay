#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: what a packet-hop costs by what the switches do and how busy the
# network is, in time and in events of the processor
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=perf
export CARGO_PROFILE_BENCH_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none
bench() { cargo bench --locked --features mimalloc --bench "$1" --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1; }
programs=$(bench programs)
if [ "$(uname -m)" = x86_64 ]; then
    events=cycles:u,instructions:u,branch-misses:u,L1-dcache-load-misses:u,dTLB-load-misses:u,mem_load_retired.l2_miss:u,mem_load_retired.l3_miss:u
else
    events=cycles:u,instructions:u,branch-misses:u,L1-dcache-load-misses:u,l2d_cache_refill:u,stall_backend:u,stall_frontend:u
fi
# counts of a run with twice the traffic less those of a run, for each packet-hop
counts() {
    local size=$1; shift
    for packets in "$size" $((2 * size)); do
        "$perf" stat -x, -e "$events" -o /tmp/stat "$programs" "$@" packets="$packets" | awk '{ print "hops " $1 }'
        awk -F, 'NF > 3 { print $3, $1 }' /tmp/stat
    done | awk '{ if ($1 in first) { d[$1] = $2 - first[$1] } else { first[$1] = $2; order[++n] = $1 } }
        END { for (i = 2; i <= n; i++) printf "%s %.3f  ", order[i], d[order[i]] / d["hops"]; print "" }'
}
variants=('program=none' 'program=csig' 'program=pass' 'program=tables' 'program=drill' 'program=none credits=1'
    'program=none bytes=256 credits=0' 'program=none bytes=256 credits=1' 'program=none busy=4' 'program=none busy=16' 'program=none busy=64' 'program=csig busy=16')
for size in 'leaves=16 each=16' 'leaves=64 each=32'; do
    declare -A times=()
    for turn in 1 2 3 4 5; do
        for variant in "${variants[@]}"; do
            packets=10000
            case $variant in *busy=4*) packets=20000 ;; *busy=16* | *busy=64*) packets=40000 ;; esac
            [ "$size" = 'leaves=16 each=16' ] || packets=$((packets / 4))
            # shellcheck disable=SC2086
            times[$variant]+="$("$programs" $size $variant packets=$packets | awk '{ print $(NF-3) }') "
        done
    done
    for variant in "${variants[@]}"; do
        packets=5000
        case $variant in *busy=4*) packets=10000 ;; *busy=16* | *busy=64*) packets=20000 ;; esac
        [ "$size" = 'leaves=16 each=16' ] || packets=$((packets / 4))
        # shellcheck disable=SC2086
        echo "@$size $variant: $(echo "${times[$variant]}" | tr ' ' '\n' | grep . | sort -n | tr '\n' ' ')ns | $(counts $packets $size $variant)"
    done
    unset times
done
# where the time goes
for variant in 'program=none' 'program=csig' 'program=pass' 'program=none bytes=256 credits=1' 'program=none busy=64'; do
    # shellcheck disable=SC2086
    "$perf" record -q -e cycles:u -o /tmp/record "$programs" leaves=16 each=16 $variant packets=20000 >/dev/null 2>&1
    "$perf" report -i /tmp/record --stdio --percent-limit 1.5 -F overhead,symbol 2>/dev/null | grep -v '^#' | grep . | head -22 | cut -c1-170 | sed "s/^/@top $variant: /"
done
