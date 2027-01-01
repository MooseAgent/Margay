#!/bin/sh
# SPDX-License-Identifier: MIT
#
# run load balancing in a leaf-spine fabric on ns3-load-balance, the ns-3 of the Hermes authors.
#
#   reproductions/conga-2014/ns-3.sh <ECMP|LetFlow|Conga|DRILL|FlowBender|TLB> <load> [--option=value ..]
#
# load: of the links between leaves and spines, such as 0.4. TLB is Hermes. the options are those of
# its conga-simulation-large.cc: --asymCapacity2=true gives the link of leaf 0 and spine 0 a fifth
# of the speed, and flows start until --FlowLaunchEndTime=0.3 in a run until --EndTime=0.8, in
# seconds. the patch adds --draws=<n>, which runs the same flows with other random numbers. prints
# the slow link and a line for each flow, as examples/conga_2014.rs reads and prints them. first run
# fetches ns3-load-balance into target/ns3-load-balance, applies ns3-load-balance.patch and builds it.
set -eu

commit=41a13506775b86cb300ee11cc8374a23e05aae1e
[ $# -ge 2 ] || { sed -n '6p' "$0" >&2; exit 2; }
scheme=$1 load=$2
shift 2
root=$(cd "$(dirname "$0")/../.." && pwd)
here=$root/reproductions/conga-2014
tree=${NS3_LOAD_BALANCE:-$root/target/ns3-load-balance}

"$root/reproductions/fetch.sh" "$tree" https://github.com/snowzjx/ns3-load-balance "$commit" \
    "$here/ns3-load-balance.patch"
make -j "$(nproc)" -f "$here/ns-3.mk" TREE="$tree" OUT="$tree/out" >"$tree/make.log" 2>&1 ||
    { echo "make failed: $tree/make.log" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
"$tree/out/conga" --runMode="$scheme" --transportProt=DcTcp --randomSeed=1 --load="$load" \
    --cdfFileName="$tree/examples/load-balance/DCTCP_CDF.txt" --FlowLaunchEndTime=0.3 --EndTime=0.8 "$@" \
    >"$work/out" 2>"$work/log" || { tail -5 "$work/log" >&2; exit 1; }
grep -E '^(SLOW|FLOW)' "$work/out"
