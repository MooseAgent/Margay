#!/bin/bash
# SPDX-License-Identifier: MIT
#
# lines.sh NAME COMMIT: what cachegrind counts on each line, for the cases below, in /tmp/lines/out
set -euo pipefail
name=$1 commit=$2 root=$(pwd) work=/tmp/lines
mkdir -p "$work/out"
sudo apt-get update -q >"$work/apt" 2>&1 || true
sudo apt-get install -y -q valgrind >>"$work/apt" 2>&1 || { tail -5 "$work/apt"; exit 1; }
"$root/try/inputs.sh" "$work"
awk 'BEGIN { n = 128; print "Nodes " n; print "Connections " n; for (i = 0; i < n; i++) printf "%d->%d id %d start 0 size %d\n", i, (i + n / 2) % n, i + 1, 600000 }' >"$work/small.cm"
source=$work/src-$name
git worktree add -f -q --detach "$source" "$commit"
export CARGO_PROFILE_BENCH_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
export CARGO_PROFILE_BENCH_STRIP=false CARGO_PROFILE_RELEASE_STRIP=false
for program in clos programs pfabric_2013 ue_1_1; do
    what=(--example "$program" --release)
    [ ! -e "$source/benches/$program.rs" ] || what=(--bench "$program" --profile bench)
    (cd "$source" && CARGO_TARGET_DIR=$work/target cargo build --locked --features mimalloc "${what[@]}" \
        --message-format=json 2>"$work/log") >"$work/json" </dev/null || { tail -20 "$work/log"; exit 1; }
    cp "$(grep -o '"executable":"[^"]*"' "$work/json" | tail -1 | cut -d'"' -f4)" "$work/$program"
done
cd "$work"
one() {
    local case=$1; shift
    valgrind --tool=cachegrind --cache-sim=no --cachegrind-out-file="out/$case" "$@" >"out/$case.out" 2>"out/$case.err"
    awk -v c="$case" '/I *refs/ { gsub(",", "", $NF); print "@count " c " " $NF }' "out/$case.err"
}
export -f one
printf '%s\0' "one clos ./clos 16 16 400 1" "one dctcp ./pfabric_2013 ms=4 scheme=dctcp" "one uet ./ue_1_1 8 small.cm gbps=800" \
    "one departures ./programs leaves=4 each=16 packets=600 program=dequeued" |
    xargs -0 -P 4 -I{} bash -c '{}'
