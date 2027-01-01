#!/bin/bash
# SPDX-License-Identifier: MIT
#
# functions.sh BEFORE AFTER: instructions by function of the example ue_1_1 in two commits
set -euo pipefail
root=$(pwd) work=/tmp/functions
mkdir -p "$work"
sudo apt-get update -q >"$work/apt" 2>&1 || true
sudo apt-get install -y -q valgrind >>"$work/apt" 2>&1
for name in before after; do
    source=$work/$name
    git worktree add -f -q --detach "$source" "$1"
    shift
    (cd "$source" && CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_TARGET_DIR=$work/target-$name \
        cargo build -q --locked --release --features mimalloc --example ue_1_1)
done
cd "$work"
for size in 4000000; do
    awk -v s=$size 'BEGIN { n = 128; print "Nodes " n; print "Connections " n; for (i = 0; i < n; i++) printf "%d->%d id %d start 0 size %d\n", i, (i + n / 2) % n, i + 1, s }' >$size.cm
    for name in before after; do
        valgrind --tool=callgrind --callgrind-out-file=$name.$size "target-$name/release/examples/ue_1_1" 8 $size.cm gbps=800 >/dev/null 2>$name.log &
    done
    wait
    python3 -I "$root/try/cgfn.py" before.$size after.$size 8
    python3 -I "$root/try/cgdiff.py" before.$size after.$size 40
    python3 -I "$root/try/cgdiff.py" before.$size after.$size 120 by=line | grep -v "src/model/uet"
done
