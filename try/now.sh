#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: which thread has which part of the network, with even and uneven
# traffic. try/versions: a name, a commit in the history of this branch, and domains per thread
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
export CARGO_TARGET_DIR=/tmp/target
names=() commits=() each=()
while read -r name commit domains; do
    names+=("$name") commits+=("$commit") each+=("$domains")
    [ ! -e "/tmp/$commit.ue" ] || continue
    git worktree add -f -q --detach "/tmp/$commit" "$commit"
    (cd "/tmp/$commit"
        cargo build --release --locked --features mimalloc --example ue_1_1 2>/dev/null
        cp /tmp/target/release/examples/ue_1_1 "/tmp/$commit.ue"
        clos=$(cargo bench --locked --features mimalloc --bench clos --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1)
        cp "$clos" "/tmp/$commit.clos")
    rm -rf /tmp/target
done <try/versions
# a job in a network: hosts, hosts per rack, racks of the job, its nth rack is n times STEP, and
# bytes of the flow that each host sends to the one half the job away
job() {
    local n=$(($2 * $3)) i j
    echo "Nodes $1"; echo "Connections $n"
    for ((i = 0; i < n; i++)); do
        j=$(((i + n / 2) % n))
        echo "$(((i / $2 * $4 * $2) % $1 + i % $2))->$(((j / $2 * $4 * $2) % $1 + j % $2)) id $((i + 1)) start 0 size $5"
    done
}
job 1024 8 128 1 8000000 >/tmp/1024.cm
job 8192 16 512 1 2000000 >/tmp/8192.cm
job 1024 8 32 1 16000000 >/tmp/1024.quarter.cm
job 8192 16 128 1 4000000 >/tmp/8192.quarter.cm
job 1024 8 32 37 16000000 >/tmp/1024.scattered.cm
job 8192 16 128 197 4000000 >/tmp/8192.scattered.cm
job 1024 8 6 37 32000000 >/tmp/1024.small.cm
now() { date +%s%N; }
# ms of the whole program, or ns per packet-hop of the benchmark
once() {
    local commit=${commits[$1]}
    export DOMAINS=${each[$1]}
    case $2 in
    clos*) # shellcheck disable=SC2086
        "/tmp/$commit.clos" ${2#clos } "$3" 2>/dev/null | awk '{ print $(NF-3) }' ;;
    ue*) local start; start=$(now) # shellcheck disable=SC2086
        "/tmp/$commit.ue" ${2#ue } threads="$3" gbps=400 >/dev/null 2>&1
        echo $((($(now) - start) / 1000000)) ;;
    esac
}
turns=${TURNS:-7}
for what in 'clos 16 16 20000' 'clos 64 32 2500' 'clos 256 32 500' 'ue 16 /tmp/1024.cm' 'ue 32 /tmp/8192.cm' 'ue 16 /tmp/1024.quarter.cm' 'ue 32 /tmp/8192.quarter.cm' 'ue 16 /tmp/1024.scattered.cm' 'ue 32 /tmp/8192.scattered.cm' 'ue 16 /tmp/1024.small.cm'; do
    for threads in 2 3 4; do
        for ((turn = 0; turn < turns; turn++)); do
            for ((i = 0; i < ${#names[@]}; i++)); do
                # each version comes at every place
                version=$(((i + turn) % ${#names[@]}))
                once "$version" "$what" "$threads" >>"/tmp/r.$version"
            done
        done
        line="@$what threads=$threads"
        for ((i = 0; i < ${#names[@]}; i++)); do
            line+=" | ${names[i]} $(sort -n "/tmp/r.$i" | awk '{ v[NR] = $1 } END { print v[1], v[int((NR + 1) / 2)] }')"
        done
        echo "$line"
        rm /tmp/r.*
    done
done
