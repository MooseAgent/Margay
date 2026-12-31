#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: a network in more domains than there are threads, which take
# domains from each other. DOMAINS: how many for each thread
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
clos=$(cargo bench --locked --features mimalloc --bench clos --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1)
cargo build --release --locked --features mimalloc --example ue_1_1 2>/dev/null
ue=target/release/examples/ue_1_1
# hosts of the network, those of a job, which send to each other, and bytes of a flow
job() { echo "Nodes $1"; echo "Connections $2"; for ((i = 0; i < $2; i++)); do echo "$i->$(((i + $2 / 2) % $2)) id $((i + 1)) start 0 size $3"; done; }
job 1024 1024 4000000 >/tmp/1024.cm
job 8192 8192 1000000 >/tmp/8192.cm
job 1024 256 16000000 >/tmp/1024.quarter.cm
job 8192 2048 4000000 >/tmp/8192.quarter.cm
least() { sort -n | head -1; }
once() {
    case $1 in
    clos*) # shellcheck disable=SC2086
        "$clos" ${1#clos } "$2" 2>/tmp/clocks | awk '{ print $(NF-3) }' ;;
    ue*) # shellcheck disable=SC2086
        "$ue" ${1#ue } threads="$2" gbps=400 >/dev/null 2>/tmp/clocks
        awk '/^thread/ { split($6 "/" $8, t, "/"); s = 0; for (i in t) s += t[i]; if (s > most) most = s } END { print most }' /tmp/clocks ;;
    esac
}
for what in 'clos 16 16 10000' 'clos 64 32 1500' 'clos 256 32 300' 'ue 16 /tmp/1024.cm' 'ue 32 /tmp/8192.cm' 'ue 16 /tmp/1024.quarter.cm' 'ue 32 /tmp/8192.quarter.cm'; do
    for turn in 1 2 3; do
        for variant in 1/1 2/1 2/2 2/4 2/8 3/1 3/2 3/4 3/8 4/1 4/2 4/4 4/8; do
            export DOMAINS=${variant#*/}
            echo "$(once "$what" "${variant%/*}") $(tr '\n' ';' </tmp/clocks)" >>"/tmp/r.${variant/\//.}"
        done
    done
    for variant in 1/1 2/1 2/2 2/4 2/8 3/1 3/2 3/4 3/8 4/1 4/2 4/4 4/8; do
        echo "@$what threads/domains=$variant: $(least <"/tmp/r.${variant/\//.}")"
    done
    rm /tmp/r.*
done
