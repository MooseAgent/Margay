#!/bin/bash
# stress.sh PART NETWORKS CASES: the tests over random networks and over losses, on seeds of its own for
# each part, with 1 to 4 threads. 4 tests at once, each on up to 4 threads: more threads than cores
set -euo pipefail
part=$1 networks=$2 cases=$3
lscpu | sed -n 's/^ *Model name: */@cpu /p'
from=$((1000000 * part)) to=$((1000000 * part + networks))
first=$((1000000 * part)) last=$((1000000 * part + cases))
sed -i 's/&\[1, 2, 3\]/\&[1, 2, 3, 4]/; s/many: \[1, 2, 3\]/many: [1, 2, 3, 4]/' tests/common/mod.rs
sed -i "s/for seed in (0\.\.300)/for seed in ($from..$to)/; s/for seed in 0\.\.400/for seed in $from..$to/" tests/port_by_port.rs
sed -i "s/for case in (0\.\.[0-9]*)/for case in ($first..$last)/" tests/liveness.rs
echo "@changed $(git diff --numstat -- tests | awk '{ print $3 ":" $1 }' | tr '\n' ' ')"
grep -c "$from\.\.$to" tests/port_by_port.rs | sed 's/^/@port_by_port tests /'
grep -c "$first\.\.$last" tests/liveness.rs | sed 's/^/@liveness tests /'
cargo test --locked --profile checked --features mimalloc --test port_by_port --test liveness --no-run
run() {
    SECONDS=0
    if cargo test --locked --profile checked --features mimalloc --test "$1" -- --test-threads=4 $2 >"$1.log" 2>&1; then
        echo "@$1 ok $SECONDS s: $(grep '^test result' "$1.log")"
    else
        echo "@$1 FAILED $SECONDS s"
        grep -v '^seed ' "$1.log" | tail -60
        grep '^seed ' "$1.log" | tail -4
        return 1
    fi
}
status=0
[ "$networks" -eq 0 ] || run port_by_port any_ || status=1
[ "$cases" -eq 0 ] || run liveness "" || status=1
exit $status
