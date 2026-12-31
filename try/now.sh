#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: versions of the kernel on several threads, built from the history
# of this branch. VERSIONS: name=commit
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
export CARGO_TARGET_DIR=/tmp/target
versions=()
while read -r name commit; do
    versions+=("$name")
    git worktree add -f -q --detach "/tmp/$name" "$commit"
    (cd "/tmp/$name"
        cargo build --release --locked --features mimalloc --example ue_1_1 2>/dev/null
        cp /tmp/target/release/examples/ue_1_1 "/tmp/$name.ue"
        clos=$(cargo bench --locked --features mimalloc --bench clos --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1)
        cp "$clos" "/tmp/$name.clos")
    rm -rf /tmp/target
done <try/versions
# hosts of the network, those of a job, which send to each other, and bytes of a flow
job() { echo "Nodes $1"; echo "Connections $2"; for ((i = 0; i < $2; i++)); do echo "$i->$(((i + $2 / 2) % $2)) id $((i + 1)) start 0 size $3"; done; }
job 1024 1024 8000000 >/tmp/1024.cm
job 8192 8192 2000000 >/tmp/8192.cm
job 1024 256 16000000 >/tmp/1024.quarter.cm
job 8192 2048 4000000 >/tmp/8192.quarter.cm
now() { date +%s%N; }
# ms of the whole program, or ns per packet-hop of the benchmark
once() {
    case $2 in
    clos*) # shellcheck disable=SC2086
        "/tmp/$1.clos" ${2#clos } "$3" 2>/dev/null | awk '{ print $(NF-3) }' ;;
    ue*) local start; start=$(now) # shellcheck disable=SC2086
        "/tmp/$1.ue" ${2#ue } threads="$3" gbps=400 >/dev/null 2>&1
        echo $((($(now) - start) / 1000000)) ;;
    esac
}
turns=${TURNS:-7}
for what in 'clos 16 16 20000' 'clos 64 32 2500' 'clos 256 32 500' 'ue 16 /tmp/1024.cm' 'ue 32 /tmp/8192.cm' 'ue 16 /tmp/1024.quarter.cm' 'ue 32 /tmp/8192.quarter.cm'; do
    for threads in 1 2 4; do
        for ((turn = 0; turn < turns; turn++)); do
            for ((i = 0; i < ${#versions[@]}; i++)); do
                # each version comes at every place
                version=${versions[(i + turn) % ${#versions[@]}]}
                once "$version" "$what" "$threads" >>"/tmp/r.$version"
            done
        done
        line="@$what threads=$threads"
        for version in "${versions[@]}"; do
            line+=" | $version $(sort -n "/tmp/r.$version" | awk '{ v[NR] = $1 } END { print v[1], v[int((NR + 1) / 2)] }')"
        done
        echo "$line"
        rm /tmp/r.*
    done
done
