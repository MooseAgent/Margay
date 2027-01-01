#!/bin/bash
# SPDX-License-Identifier: MIT
#
# hermes.sh LOAD SCHEME [GAP]: 10 seeds of each condition of the paper on Hermes, on 128 hosts
set -euo pipefail
load=$1 scheme=$2 gap=${3:-150}
cargo build --release --locked --features mimalloc --example conga_2014 2>&1 | tail -1
export load scheme gap program=$PWD/target/release/examples/conga_2014
one() {
    local condition=$1 seed=$2 options=
    case $condition in
    none) ;;
    slow) options=slow=20 ;;
    *) options=fault=$condition ;;
    esac
    "$program" "load=$load" ms=2000 until=4000 "lb=$scheme" "gap=$gap" rto=10 acks=first leaves=8 spines=8 hosts=16 \
        "seed=$seed" $options | sed "s/^/@row $load $scheme $gap $condition $seed | /"
}
export -f one
for condition in none drops pairs slow; do for seed in 1 2 3 4 5 6 7 8 9 10; do echo "$condition $seed"; done; done |
    xargs -P 4 -L 1 bash -c 'one "$@"' one
