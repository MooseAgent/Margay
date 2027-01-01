#!/bin/bash
# SPDX-License-Identifier: MIT
#
# count.sh NAME=COMMIT ..: the instructions that each of these versions needs for the cases below, by
# cachegrind, and their ratio to the first version. they do not depend on the machine's caches or
# neighbors, and differ between x86-64 and Arm
set -euo pipefail
root=$(pwd) work=/tmp/count
mkdir -p "$work"
sudo apt-get update -q >"$work/apt" 2>&1 && sudo apt-get install -y -q valgrind >>"$work/apt" 2>&1 || { tail -5 "$work/apt"; exit 1; }
valgrind --version
"$root/try/inputs.sh" "$work"
awk 'BEGIN { n = 128; print "Nodes " n; print "Connections " n; for (i = 0; i < n; i++) printf "%d->%d id %d start 0 size %d\n", i, (i + n / 2) % n, i + 1, 600000 }' >"$work/small.cm"
cases=(
    "forwarding, 256 hosts|clos|16 16 400 1"
    "forwarding, 2048 hosts|clos|64 32 60 1"
    "credits|programs|leaves=4 each=16 packets=300 credits=1"
    "departures|programs|leaves=4 each=16 packets=600 program=dequeued"
    "DCTCP|pfabric_2013|ms=4 scheme=dctcp"
    "Ultra Ethernet|ue_1_1|8 small.cm gbps=800"
)
for version in "$@"; do
    name=${version%%=*} source=$work/src-${version%%=*}
    git worktree add -f -q --detach "$source" "${version#*=}"
    for program in clos programs pfabric_2013 ue_1_1; do
        what=(--example "$program" --release)
        [ ! -e "$source/benches/$program.rs" ] || what=(--bench "$program" --profile bench)
        # valgrind does not know every instruction of a new machine
        (cd "$source" && CARGO_TARGET_DIR=$work/target-$name cargo build --locked --features mimalloc \
            "${what[@]}" --message-format=json 2>"$work/log") >"$work/json" </dev/null || { tail -20 "$work/log"; exit 1; }
        cp "$(grep -o '"executable":"[^"]*"' "$work/json" | tail -1 | cut -d'"' -f4)" "$work/$name.$program"
    done
done
cd "$work"
one() {
    local name=$1 case=$2 program=$3; shift 3
    valgrind --tool=cachegrind --cache-sim=no --cachegrind-out-file=/dev/null "./$name.$program" "$@" 2>&1 >/dev/null |
        awk -v n="$name" -v c="$case" '/I *refs/ { gsub(",", "", $NF); print "@count " c "|" n "|" $NF }'
}
export -f one
for entry in "${cases[@]}"; do
    IFS='|' read -r case program args <<<"$entry"
    for version in "$@"; do printf '%s\0' "one '${version%%=*}' '$case' $program $args"; done
done | xargs -0 -P 4 -I{} bash -c '{}' | sort | tee counts
awk -F'|' -v first="${1%%=*}" '{ sub("@count ", "", $1); n[$1, $2] = $3; if (!($1 in seen)) { seen[$1]; order[++k] = $1 } if (!($2 in known)) { known[$2]; names[++m] = $2 } }
    END { for (i = 1; i <= k; i++) for (j = 1; j <= m; j++) if (names[j] != first) printf "@ratio %s | %s | %.4f\n", order[i], names[j], n[order[i], names[j]] / n[order[i], first] }' counts
