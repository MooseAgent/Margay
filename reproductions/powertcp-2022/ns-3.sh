#!/bin/sh
# SPDX-License-Identifier: MIT
#
# the incast of figure 4 on the simulator of the PowerTCP authors, with their configuration.
#
#   reproductions/powertcp-2022/ns-3.sh <algorithm> [senders] [phase]
#
# algorithm: hpcc, powertcp, theta-powertcp, timely, dcqcn or dctcp. prints what
# examples/powertcp_2022.rs prints: time since the burst in microseconds, throughput of the
# receiver's port in Gb/s, and its queue in bytes. phase: ns by which the first flow starts later.
# KEEP_HOPS=1 leaves the memory that PowerTCP and theta-PowerTCP read first as it is found.
set -eu

[ $# -ge 1 ] || { sed -n '6p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
algorithm=$1 senders=${2:-10} phase=${3:-0}

power=false delay=false
case $algorithm in
hpcc) mode=3 ;;
powertcp) mode=3 power=true ;;
theta-powertcp) mode=3 power=true delay=true ;;
timely) mode=7 ;;
dcqcn) mode=1 ;;
dctcp) mode=8 ;;
*) echo "no algorithm $algorithm" >&2; exit 2 ;;
esac

# asks for nothing, and so only fetches and builds
program=PowerTCP/powertcp-evaluation-burst
tree=${NS3_DATACENTER:-$root/target/ns3-datacenter}
"$root/reproductions/ns3-datacenter.sh" $program --PrintHelp >/dev/null 2>&1 || true
theirs=$tree/simulator/ns-3.39/examples/PowerTCP
[ -e "$theirs/config-burst.txt" ] || { echo "no simulator at $tree" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/mix"
cp "$theirs/topology-256.txt" "$work/topology"
sed -e 's#^TOPOLOGY_FILE.*#TOPOLOGY_FILE topology#' -e 's#^FLOW_FILE.*#FLOW_FILE flows#' \
    -e 's#^SIMULATOR_STOP_TIME.*#SIMULATOR_STOP_TIME 0.008#' "$theirs/config-burst.txt" >"$work/config"
# host 0 sends to host 16 from 1 ms on, the others from 3 ms on
awk -v n="$senders" -v phase="$phase" 'BEGIN {
    print n + 1
    for (i = 0; i <= n; i++)
        printf "%d 16 3 %d 1000000000000 %.9f\n", i, 10000 + i, i ? 0.003 : 0.001 + phase * 1e-9
}' >"$work/flows"
(cd "$work" && "$root/reproductions/ns3-datacenter.sh" $program --conf=config --algorithm=$mode \
    --windowCheck=1 --wien=$power --delayWien=$delay >log 2>&1) || { tail -5 "$work/log" >&2; exit 1; }
awk 'BEGIN { print "us,gbps,queue" }
    /^ToR 0 Port 16 / { us = $12 * 1e6 - 3000; if (us > -20 && us <= 2000) printf "%.2f,%.2f,%d\n", us, $6 / 1e9, $10 }' "$work/log"
