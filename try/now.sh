#!/bin/bash
# SPDX-License-Identifier: MIT
#
# the experiment of this commit: what the runners are, and margay on them with 1 to 4 threads
set -euo pipefail
cd "$(dirname "$0")/.."
try/machine.sh
rustc -O -o /tmp/memory try/memory.rs
echo "@chase, 4 KiB pages: $(/tmp/memory)"
echo "@chase, 2 MiB pages: $(GLIBC_TUNABLES=glibc.malloc.hugetlb=1 /tmp/memory)"
cpus=$(nproc)
for other in $(seq 1 $((cpus - 1))); do echo "@line between cpu 0 and $other: $(taskset -c 0,"$other" /tmp/memory ping)"; done
bench() { cargo bench --locked --features mimalloc --bench "$1" --no-run --message-format json 2>/dev/null | jq -r 'select(.executable != null) | .executable' | tail -1; }
clos=$(bench clos) ndp=$(bench ndp)
for size in '16 16 20000' '64 32 5000' '128 64 2000' '256 128 500'; do
    for threads in '' 1 2 3 4; do
        # shellcheck disable=SC2086
        for turn in 1 2 3; do "$clos" $size $threads; done | awk -v what="clos $size, threads '$threads'" '{ t = $(NF-3); if (!best || t < best) best = t } END { print "@" what ": " best " ns per packet-hop" }'
    done
done
for turn in 1 2 3; do "$ndp" 2000000; done | tail -1 | sed 's/^/@ndp /'
echo "@clos counted: $(benches/count.sh "$clos" '16 16 2000' '16 16 4000')"
echo "@ndp counted: $(benches/count.sh "$ndp" 500000 1000000)"
