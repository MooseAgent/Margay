#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Shoal in its authors' simulator, on flows that examples/shoal_2019.rs has written.
#
#   reproductions/shoal-2019/shoal.sh <flows> [nodes]
#
# prints a line `from to cells slots` for each flow, as that does with each=1, and the longest
# queue. the first run fetches the simulator into target/shoal. how many nodes it has is fixed as it
# is built, so each number, 512 if none is given, has a copy of its own in target/shoal-<nodes>.
set -eu

commit=908485894ded7b67653facf633193c6b0a35998e
[ $# -ge 1 ] && [ $# -le 2 ] || { sed -n '6p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
flows=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
nodes=${2:-512}
built=$root/target/shoal-$nodes
"$root/reproductions/fetch.sh" "$root/target/shoal" https://github.com/vishal1303/shoal "$commit"
if [ ! -x "$built/bin/driver" ]; then
    rm -rf "$built"
    cp -R "$root/target/shoal/simulator" "$built"
    # 1 thread. and each pair of nodes has lists for 255 flows, which take 12 GB with 512 nodes
    sed -i.as-shipped -e "s/^\(#define NUM_OF_NODES\) .*/\1 $nodes/" \
        -e 's/^\(#define NUM_OF_THREADS\) .*/\1 1/' \
        -e 's/^\(#define MAX_FLOW_ID\) .*/\1 32/' "$built/include/params.h"
    mkdir "$built/bin" "$built/obj"
    make -C "$built" >"$built/build.log" 2>&1 ||
        { echo "build failed: $built/build.log" >&2; exit 1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$flows" "$work/flows"
# it ends by itself once all flows have. 0: the flows come as in the file
"$built/bin/driver" -f "$work/flows" -w 0 >"$work/log"
sed -nE 's/^\(([0-9]+)->([0-9]+)\) ([0-9]+)pkt, .* ([0-9]+)\/[0-9.]+us\/[0-9.]+Gbps$/\1 \2 \3 \4/p' \
    "$work/flows.out" >"$work/ends"
[ "$(wc -l <"$work/ends")" -eq "$(wc -l <"$flows")" ] ||
    { echo "only $(wc -l <"$work/ends") flows have ended" >&2; exit 1; }
cat "$work/ends"
sed -n 's/^Maximum = /longest queue /p' "$work/log"
