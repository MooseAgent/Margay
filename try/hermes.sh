#!/bin/bash
# hermes.sh LOAD SCHEME CONDITIONS SEEDS WORKLOAD MS UNTIL: figures of the paper on Hermes, on 128 hosts
set -euo pipefail
export load=$1 scheme=$2 conditions=$3 seeds=$4 workload=$5 ms=$6 until=$7
# the same with a receiver that acknowledges a segment that arrives again (RFC 9293)
sed 's/^        handshake,$/        handshake,\n        ack_duplicates: true,/' examples/conga_2014.rs >examples/conga_dup.rs
cargo build --release --features mimalloc --example conga_2014 --example conga_dup
cmp -s target/release/examples/conga_2014 target/release/examples/conga_dup && exit 1
one() {
    local condition=$1 seed=$2 example=conga_2014 words=()
    case $condition in
    none) ;;
    slow) words=(slow=20) ;;
    dup) words=(fault=drops) example=conga_dup ;;
    *) words=("fault=$condition") ;;
    esac
    local out
    out=$("target/release/examples/$example" load="$load" ms="$ms" until="$until" workload="$workload" lb="$scheme" gap=150 rto=10 acks=first leaves=8 spines=8 hosts=16 seed="$seed" "${words[@]}")
    echo "@row $load $scheme $workload $condition $seed | $out"
}
export -f one
for condition in $conditions; do
    for seed in $(seq "$seeds"); do echo "$condition $seed"; done
done | xargs -P 4 -L 1 bash -c 'one "$0" "$1" || { echo "@failed $0 $1"; exit 255; }'
