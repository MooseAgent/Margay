#!/bin/sh
# SPDX-License-Identifier: MIT
#
# build ns3-datacenter, the simulator of the PowerTCP and ABM authors, at one commit, and run
# one of its programs.
#
#   reproductions/ns3-datacenter.sh <program> [arguments of the program]
#
# program: PowerTCP/powertcp-evaluation-burst, which takes --conf=FILE in the format of the
# HPCC authors, or another of simulator/ns-3.39/examples. first run fetches the simulator into
# target/ns3-datacenter. ns3-datacenter.patch is applied to it. NS3_DATACENTER names another
# place. the program runs here, in the directory of the caller.
set -eu

commit=4dd55d89a46e742e505a92dc7873f82ded6db638
modules="core;network;internet;applications;point-to-point;traffic-control;flow-monitor;stats;mobility;csma;point-to-point-layout"

[ $# -ge 1 ] || { sed -n '7p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/.." && pwd)
tree=${NS3_DATACENTER:-$root/target/ns3-datacenter}
patch=$root/reproductions/ns3-datacenter.patch
directory=$(dirname "$1") program=$(basename "$1")
shift

"$root/reproductions/fetch.sh" "$tree" https://github.com/inet-tub/ns3-datacenter "$commit" \
    "$patch"

ns3=$tree/simulator/ns-3.39
if [ ! -e "$tree/build/build.ninja" ]; then
    CXXFLAGS="-w -ffp-contract=off" cmake -S "$ns3" -B "$tree/build" -G Ninja -DCMAKE_BUILD_TYPE=release \
        -DNS3_ASSERT=OFF -DNS3_LOG=OFF -DNS3_EXAMPLES=ON -DNS3_NATIVE_OPTIMIZATIONS=ON \
        -DNS3_WARNINGS_AS_ERRORS=OFF -DNS3_ENABLED_MODULES="$modules" >"$tree/configure.log" 2>&1 ||
        { echo "cmake failed: $tree/configure.log" >&2; exit 1; }
fi
ninja -C "$tree/build" "$program" >"$tree/build.log" 2>&1 || { echo "ninja failed: $tree/build.log" >&2; exit 1; }

LD_LIBRARY_PATH=$ns3/build/lib exec "$ns3/build/examples/$directory/ns3.39-$program-optimized" "$@"
