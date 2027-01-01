#!/bin/bash
# shoal.sh beside NODES LOAD COUNT: the same flows here and in the simulator of Shoal's authors
# shoal.sh alone ARGS..: one run
set -euo pipefail
export CARGO_INCREMENTAL=0
cargo build --locked --release --features mimalloc --example shoal_2019 2>&1 | tail -1
run=target/release/examples/shoal_2019
lscpu | sed -n 's/^Model name: */cpu /p' | head -1
if [ "$1" = beside ]; then
    nodes=$2 load=$3 count=$4
    $run nodes="$nodes" load="$load" count="$count" seed=7 write=flows.txt >/dev/null
    /usr/bin/time -f "@time $* ours %e s %M kB" $run nodes="$nodes" flows=flows.txt each=1 >ours.txt
    /usr/bin/time -f "@time $* theirs %e s %M kB" reproductions/shoal-2019/shoal.sh flows.txt "$nodes" >theirs.txt
    four='^[0-9]+ [0-9]+ [0-9]+ [0-9]+$'
    grep -E "$four" ours.txt | sort >a; grep -E "$four" theirs.txt | sort >b
    echo "@beside $* | flows $(wc -l <a) $(wc -l <b) same $(comm -12 a b | wc -l) | $(tail -1 ours.txt) | $(tail -1 theirs.txt)"
    grep -vE "$four" ours.txt | sed "s/^/@ours $* | /"
else
    shift
    /usr/bin/time -f "@time $* %e s %M kB" $run "$@" | sed "s/^/@alone $* | /"
fi
