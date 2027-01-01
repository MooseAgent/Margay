#!/bin/bash
# SPDX-License-Identifier: MIT
#
# arm.sh NAME COMMIT: the instructions in user mode that a version takes for the cases below, each at
# two lengths: their difference leaves the set-up out
set -euo pipefail
name=$1 commit=$2 root=$(pwd) work=/tmp/arm
mkdir -p "$work"
sudo apt-get update -q >"$work/apt" 2>&1 || true
sudo apt-get install -y -q linux-tools-common "linux-tools-$(uname -r)" >>"$work/apt" 2>&1 || true
sudo sysctl -q -w kernel.perf_event_paranoid=-1
perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=$(command -v perf || true)
lscpu | sed -nE 's/^ *(Model name): +/@cpu \1: /p'
"$root/try/inputs.sh" "$work"
awk 'BEGIN { n = 128; print "Nodes " n; print "Connections " n; for (i = 0; i < n; i++) printf "%d->%d id %d start 0 size %d\n", i, (i + n / 2) % n, i + 1, 600000 }' >"$work/small.cm"
source=$work/src
git worktree add -f -q --detach "$source" "$commit"
for program in clos programs pfabric_2013 ue_1_1; do
    what=(--example "$program" --release)
    [ ! -e "$source/benches/$program.rs" ] || what=(--bench "$program" --profile bench)
    (cd "$source" && CARGO_TARGET_DIR=$work/target cargo build --locked --features mimalloc "${what[@]}" \
        --message-format=json 2>"$work/log") >"$work/json" </dev/null || { tail -20 "$work/log"; exit 1; }
    cp "$(grep -o '"executable":"[^"]*"' "$work/json" | tail -1 | cut -d'"' -f4)" "$work/$program"
done
cd "$work"
# x86-64 machines of GitHub have no counters: cachegrind counts there, on shorter cases
if [ "$(uname -m)" = aarch64 ]; then scale=10; else scale=1; sudo apt-get install -y -q valgrind >>"$work/apt" 2>&1; fi
count() {
    local case=$1 length=$2 program=$3 out; shift 3
    out=$(mktemp)
    if [ $scale = 10 ]; then
        "$perf" stat -x, -e instructions:u -o "$out" "./$program" "$@" >/dev/null 2>&1 || { echo "$case failed"; return 1; }
        awk -F, -v c="$case" -v l="$length" -v n="$name" '/instructions/ { print "@count " c "|" l "|" n "|" $1 }' "$out"
    else
        valgrind --tool=cachegrind --cache-sim=no --cachegrind-out-file=/dev/null "./$program" "$@" 2>"$out" >/dev/null || { echo "$case failed"; return 1; }
        awk -v c="$case" -v l="$length" -v n="$name" '/I *refs/ { gsub(",", "", $NF); print "@count " c "|" l "|" n "|" $NF }' "$out"
    fi
}
export -f count; export perf name scale
for k in 1 2; do
    cat <<LIST
count 'forwarding, 256 hosts' $k clos 16 16 $((k * 200 * scale)) 1
count 'forwarding, 2048 hosts' $k clos 64 32 $((k * 30 * scale)) 1
count 'credits' $k programs leaves=4 each=16 packets=$((k * 200 * scale)) credits=1
count 'departures' $k programs leaves=4 each=16 packets=$((k * 400 * scale)) program=dequeued
count 'DCTCP' $k pfabric_2013 ms=$((k * 2 * scale)) scheme=dctcp
LIST
done | { cat; echo "count 'Ultra Ethernet' 1 ue_1_1 8 $([ $scale = 10 ] && echo 128.cm || echo small.cm) gbps=800"; } |
    tr '\n' '\0' | xargs -0 -P 4 -I{} bash -c '{}'
