#!/bin/bash
# SPDX-License-Identifier: MIT
#
# arm.sh NAME COMMIT: the instructions in user mode that a version takes for the cases below, by the
# counters of the processor, each at two lengths: their difference leaves the set-up out
set -euo pipefail
name=$1 commit=$2 root=$(pwd) work=/tmp/arm
mkdir -p "$work"
sudo apt-get update -q >"$work/apt" 2>&1 || true
sudo apt-get install -y -q linux-tools-common "linux-tools-$(uname -r)" >>"$work/apt" 2>&1 || { tail -5 "$work/apt"; exit 1; }
sudo sysctl -q -w kernel.perf_event_paranoid=-1
perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=$(command -v perf)
lscpu | sed -nE 's/^ *(Model name): +/@cpu \1: /p'
"$root/try/inputs.sh" "$work"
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
count() {
    local case=$1 length=$2 program=$3; shift 3
    "$perf" stat -x, -e instructions:u -o out "./$program" "$@" >/dev/null 2>&1 || { echo "$case failed"; exit 1; }
    awk -F, -v c="$case" -v l="$length" -v n="$name" '/instructions/ { print "@count " c "|" l "|" n "|" $1 }' out
}
for k in 1 2; do
    count "forwarding, 256 hosts" $k clos 16 16 $((k * 2000)) 1
    count "forwarding, 2048 hosts" $k clos 64 32 $((k * 300)) 1
    count "credits" $k programs leaves=4 each=16 packets=$((k * 3000)) credits=1
    count "departures" $k programs leaves=4 each=16 packets=$((k * 6000)) program=dequeued
    count "DCTCP" $k pfabric_2013 ms=$((k * 15)) scheme=dctcp
done
count "Ultra Ethernet" 1 ue_1_1 8 128.cm gbps=800
