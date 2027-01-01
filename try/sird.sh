#!/bin/bash
# sird.sh MACHINE COPY: its share of the cases, and a line for each
set -euo pipefail
cargo build --release --locked --features mimalloc --example sird_2025
git clone -q --filter=blob:none --no-checkout https://github.com/epfl-dcsl/SIRD-Simulator sizes
git -C sizes checkout -q c5f80e5 -- scripts/r2p2/coord/config/homa-size-distributions
export SIZES=$PWD/sizes/scripts/r2p2/coord/config/homa-size-distributions
mine=$2
[ "$1" = ubuntu-26.04 ] || mine=$(($2 + 6))
one() {
    local began=$SECONDS out
    out=$(target/release/examples/sird_2025 "$SIZES" "$@" 2>&1) || out="failed: $out"
    printf '@case %s | %s | %s s\n' "$*" "$(tr '\n' ';' <<<"$out")" $((SECONDS - began))
}
export -f one
awk -v mine="$mine" 'NR % 12 == mine % 12' try/cases | xargs -P 4 -d '\n' -I{} bash -c 'one {}'
