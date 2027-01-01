#!/bin/bash
# SPDX-License-Identifier: MIT
#
# now.sh JOB: what this commit is for. result lines start with @. a run gives the same output on
# every machine, so each job runs on both instruction sets, and its outputs have to be the same
set -euo pipefail
cd "$(dirname "$0")/.."
lscpu | sed -nE 's/^ *(Model name|CPU\(s\)):? +/@cpu \1: /p'

example() {
    cargo build --release --locked --features mimalloc --example "$1"
    PATH=$PWD/target/release/examples:$PATH
}

# one command, its output behind its name
named() {
    local name=$1 out
    shift
    out=$("$@" 2>&1) || out+=$'\nFAILED'
    while IFS= read -r line; do printf '@%s | %s\n' "$name" "$line"; done <<<"$out"
}
export -f named

# lines of standard input: a name, and a command. so many at a time
several() {
    xargs -P "$1" -L 1 bash -c 'named "$@"' several
}

# from 32 bytes up to $1, 4 times as much each
sizes() {
    local size=32 all=
    while [ "$size" -le "$1" ]; do
        all+=,$size
        size=$((size * 4))
    done
    echo "${all#,}"
}

swing() {
    local shape algorithm all
    for shape in 8x8 8x8x8 64x16 128x8 256x4 64x64 8x8x8x8; do
        for algorithm in swing mirrored doubling bucket rings; do
            all=$(sizes 536870912)
            case $shape.$algorithm in
            256x4.mirrored | 256x4.doubling | 8x8x8*.rings) continue ;;
            8x8.*) all=$(sizes 2147483648) ;;
            64x64.doubling | 8x8x8x8.doubling) all=$(sizes 134217728) ;;
            64x64.rings) all=32,131072,2097152,33554432,134217728,536870912 ;;
            esac
            echo "$shape.$algorithm.bandwidth swing_2024 $shape $algorithm variant=bandwidth bytes=$all"
            case $algorithm in
            swing | mirrored | doubling) echo "$shape.$algorithm.latency swing_2024 $shape $algorithm variant=latency bytes=$(sizes 131072)" ;;
            esac
        done
    done
}

ucmp() {
    local seed scheme
    for seed in 1 2 3; do
        for scheme in 'ucmp sizes=known' ucmp vlb ksp 'ucmp transport=dctcp sizes=known' \
            'ucmp transport=dctcp' 'ksp transport=dctcp' paths; do
            echo "${scheme// /,}.$seed ucmp_2024 scheme=$scheme seed=$seed"
        done
        [ "$seed" = 3 ] || echo "opera.$seed ucmp_2024 scheme=opera seed=$seed"
    done
}

tests() {
    cargo test --locked --features mimalloc --no-fail-fast "$@" 2>&1 |
        grep -E "^test .*FAILED|panicked|^test result|^error" | sed 's/^/@/'
}

case $1 in
debug) tests ;;
release)
    CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 tests --release
    reproductions/check.sh 2>&1 | sed 's/^/@short: /'
    ;;
ucmp)
    example ucmp_2024
    ucmp | several 4
    ;;
swing)
    example swing_2024
    swing | several 3
    ;;
esac
