#!/bin/bash
# beside.sh SCHEME US OPTIONS...: the same messages in margay and in the authors' ns-2
set -euo pipefail
scheme=$1 us=$2; shift 2
words="workload=b core=400"
for word in "$@"; do
    case $word in
    workload=*) words="${words/workload=b/$word}" ;;
    fabric=core) words="${words/core=400/core=200}" ;;
    esac
done
cargo build --release --locked --features mimalloc --example sird_2025
tree=$PWD/target/sird-simulator
"$PWD/reproductions/fetch.sh" "$tree" https://github.com/epfl-dcsl/SIRD-Simulator \
    c5f80e5c26d64ece607a036446336f570eae7908 "$PWD/reproductions/sird-2025/sird-simulator.patch"
margay="target/release/examples/sird_2025 $tree/scripts/r2p2/coord/config/homa-size-distributions scheme=$scheme $* warm=0"
$margay us="$us" write=messages >/dev/null
until=$((us * 6 / 5))
began=$(date +%s%N)
$margay flows=messages us=$until each=1 >margay.txt
middle=$(date +%s%N)
# shellcheck disable=SC2086
reproductions/sird-2025/ns-2.sh messages "$(awk "BEGIN { print $until / 1e6 }")" scheme="$scheme" $words >ns-2.txt || {
    (cd "$tree/ns2.34/ns-2.34" && make -k ns CCOPT="-O2 -w -fpermissive -DUSE_INTERP_RESULT" 2>&1) | grep -E "error|undefined" | head -n 40 | cut -c1-300
    exit 1
}
echo "@beside $scheme $us $* | margay $(((middle - began) / 1000000)) ms, ns-2 with its build $((($(date +%s%N) - middle) / 1000000)) ms"
for one in margay ns-2; do echo "@holds $scheme $us $* $one: $(tail -n 1 $one.txt)"; done
for from in 0 $((us / 2)); do
    python3 -I try/beside.py ns-2.txt margay.txt "$us" "$from" | sed "s/^/@$scheme $us $* from $from | /"
done
[[ " $* " != *incast* ]] || python3 -I try/beside.py ns-2.txt margay.txt "$us" 0 x | sed "s/^/@$scheme $us $* without incasts | /"
