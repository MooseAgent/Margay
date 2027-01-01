#!/bin/bash
# SPDX-License-Identifier: MIT
#
# seeds.sh MACHINE COPY: random networks on both executors, for so many MINUTES. every runner has a
# million seeds of its own. result lines start with @
set -euo pipefail
cd "$(dirname "$0")/.."
lscpu | sed -nE 's/^ *(Model name|CPU\(s\)):? +/@cpu \1: /p'
python3 -I try/pbpseeds.py .
cargo build --locked --features mimalloc --profile checked --test port_by_port
bin=$(find target/checked -name 'port_by_port-*' -type f -perm -u+x | head -1)
number=$((10 + $2))
[[ $1 != *-arm ]] || number=$((20 + $2))
export FROM=$((number * 1000000)) TO=$((number * 1000000 + 1000000))
timeout "${MINUTES:-25}m" "$bin" any_ --test-threads 4 --nocapture 2>/dev/null | grep -E --line-buffered 'FAILS|DONE' >seeds.txt || true
grep FAILS seeds.txt | sed 's/^/@/' || true
grep DONE seeds.txt | sort -k1,1 -k3,3n | awk '{ last[$1] = $3 } END { for (name in last) print "@done", name, last[name] }'
